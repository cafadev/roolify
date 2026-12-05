//! Push webhooks from Git hosts. Public: each request proves itself with
//! the app's secret, as an HMAC signature (GitHub, Gitea, Forgejo) or as
//! the secret itself in `X-Gitlab-Token` (GitLab). The same endpoint
//! takes pull request events, which open, update and remove previews.

use axum::{body::Bytes, http::HeaderMap, http::StatusCode};
use loco_rs::{controller::extractor::webhook, prelude::*};
use serde::Deserialize;

use crate::{
    deploy,
    models::{apps, groups},
    preview::{self, Action, Closed, Opened, PullRequest},
    secrets::SecretKey,
};

#[derive(Deserialize)]
struct Push {
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    after: String,
    /// All zeros for a new branch, on every host.
    #[serde(default)]
    before: String,
    /// Read loosely, like the counts: what this code cannot read means
    /// unknown files, never a refused push.
    #[serde(default)]
    commits: serde_json::Value,
    /// GitLab lists at most 20 commits; this counts them all.
    #[serde(default)]
    total_commits_count: serde_json::Value,
    /// Gitea and Forgejo's count.
    #[serde(default)]
    total_commits: serde_json::Value,
    /// A force push lists only its new commits, not what it dropped.
    #[serde(default)]
    forced: serde_json::Value,
    /// A new branch: its commits are compared to nothing.
    #[serde(default)]
    created: serde_json::Value,
}

/// GitHub lists at most this many commits and gives no total.
const GITHUB_MAX_COMMITS: usize = 2048;

impl Push {
    /// Every file the push changed, or `None` when the payload does not
    /// list them all.
    fn files(&self) -> Option<Vec<&str>> {
        let new_branch = !self.before.is_empty() && self.before.bytes().all(|b| b == b'0');
        if new_branch || self.forced.as_bool() == Some(true) || self.created.as_bool() == Some(true)
        {
            return None;
        }
        let commits = self.commits.as_array().filter(|c| !c.is_empty())?;
        let total = self
            .total_commits_count
            .as_u64()
            .or(self.total_commits.as_u64());
        if commits.len() >= GITHUB_MAX_COMMITS || total.is_some_and(|t| t > commits.len() as u64) {
            return None;
        }
        let mut files = Vec::new();
        for c in commits {
            let lists: Vec<&serde_json::Value> = ["added", "modified", "removed"]
                .iter()
                .filter_map(|k| c.get(k))
                .collect();
            if lists.is_empty() {
                return None;
            }
            for f in lists {
                for name in f.as_array()? {
                    files.push(name.as_str()?);
                }
            }
        }
        Some(files)
    }

    /// Whether the push leaves `app` alone: it has watch paths and the
    /// payload's full file list touches none of them. Unknown files deploy.
    fn misses(&self, app: &apps::Model) -> bool {
        let patterns = app.watch_paths.as_deref().unwrap_or_default();
        if crate::watch::lines(patterns).next().is_none() {
            return false;
        }
        match (crate::watch::parse(patterns), self.files()) {
            (Ok(set), Some(files)) => !crate::watch::touches(&set, files),
            _ => false,
        }
    }
}

/// Equal without leaking where they differ through timing.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn signed(headers: &HeaderMap, body: &[u8], secret: &str) -> bool {
    if let Some(token) = headers.get("x-gitlab-token") {
        return same(token.as_bytes(), secret.as_bytes());
    }
    let Ok(config) =
        serde_json::from_value::<loco_rs::config::Webhook>(serde_json::json!({"secret": secret}))
    else {
        return false;
    };
    webhook::verify(&config, headers, body, chrono::Utc::now().timestamp()).is_ok()
}

fn answer(status: StatusCode, body: serde_json::Value) -> Response {
    (status, Json(body)).into_response()
}

async fn push(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let app = apps::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .filter(apps::Model::is_git)
        .ok_or(Error::NotFound)?;
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let secret = app
        .webhook_secret
        .as_deref()
        .and_then(|s| key.open(s).ok())
        .filter(|s| !s.is_empty());
    if !secret.is_some_and(|s| signed(&headers, &body, &s)) {
        return Ok(answer(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({"error": "bad signature"}),
        ));
    }
    if headers
        .get("x-github-event")
        .is_some_and(|e| e.as_bytes() == b"ping")
    {
        return Ok(answer(StatusCode::OK, serde_json::json!({"ok": "pong"})));
    }
    if let Some(pr) = preview::parse(&body) {
        return pull_request(&ctx, &app, pr).await;
    }
    let Ok(push) = serde_json::from_slice::<Push>(&body) else {
        return Ok(answer(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "not a push payload"}),
        ));
    };
    // The commit ends up in git's argv: only a full hex object id passes.
    let hex = (40..=64).contains(&push.after.len())
        && push
            .after
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    if !hex {
        return Ok(answer(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "after is not a commit id"}),
        ));
    }
    let branch = app.git_branch.as_deref().unwrap_or("main");
    let deleted = push.after.bytes().all(|b| b == b'0');
    if push.git_ref != format!("refs/heads/{branch}") || deleted {
        return Ok(answer(
            StatusCode::ACCEPTED,
            serde_json::json!({"ignored": format!("not a push to {branch}")}),
        ));
    }
    if push.misses(&app) {
        let id = deploy::record_skipped(&ctx.db, &app, &push.after).await?;
        return Ok(answer(
            StatusCode::ACCEPTED,
            serde_json::json!({"skipped": id, "reason": deploy::SKIPPED_REASON}),
        ));
    }
    let id = deploy::enqueue(&ctx, app.id, Some(push.after)).await?;
    Ok(answer(
        StatusCode::ACCEPTED,
        serde_json::json!({"deployment": id}),
    ))
}

fn ignored(why: &str) -> Response {
    answer(StatusCode::ACCEPTED, serde_json::json!({"ignored": why}))
}

/// Open, deploy again or remove the preview of a pull request of the
/// App `app` belongs to.
async fn pull_request(ctx: &AppContext, app: &apps::Model, pr: PullRequest) -> Result<Response> {
    let Some(action) = pr.action else {
        return Ok(ignored("not an open, new commits or close"));
    };
    let group = match app.group_id {
        Some(g) => groups::Entity::find_by_id(g).one(&ctx.db).await?,
        None => None,
    }
    .ok_or(Error::NotFound)?;
    if !group.previews {
        return Ok(ignored("previews are off"));
    }
    // Pull request numbers are per repository: an App follows one.
    let followed = preview::repository(&ctx.db, group.id).await?;
    if followed != app.git_url {
        return Ok(ignored(&format!(
            "previews follow {}",
            followed.unwrap_or_default()
        )));
    }
    if action == Action::Close {
        let removed = match preview::close(ctx, &group, pr.number).await? {
            Closed::Removed => "now",
            Closed::AfterDeploy => "after its deploy ends",
            Closed::None => "nothing to remove",
        };
        return Ok(answer(
            StatusCode::ACCEPTED,
            serde_json::json!({"removed": removed}),
        ));
    }
    // Turned on by a non-admin, or before an admin's Compose file arrived:
    // a preview would run that file's host binds a second time.
    if !group.previews_admin && groups::admin_only(&ctx.db, group.id).await? {
        return Ok(ignored(
            "the App runs an admin's Compose file: an admin must turn previews on",
        ));
    }
    // A preview runs with the App's variables: never a stranger's code.
    if pr.fork {
        return Ok(ignored("pull request from a fork"));
    }
    let branch = app.git_branch.as_deref().unwrap_or("main");
    if pr.base != branch {
        return Ok(ignored(&format!("not a pull request into {branch}")));
    }
    // The branch ends up in git's argv.
    if pr.head.is_empty() || apps::validate_branch(&pr.head).is_err() {
        return Ok(answer(
            StatusCode::BAD_REQUEST,
            serde_json::json!({"error": "not a branch name"}),
        ));
    }
    Ok(match preview::open(ctx, &group, app, &pr).await? {
        Opened::Deployed { slug, run } => answer(
            StatusCode::ACCEPTED,
            serde_json::json!({"preview": slug, "deployment": run}),
        ),
        Opened::Waiting { slug } => answer(
            StatusCode::ACCEPTED,
            serde_json::json!({"preview": slug, "waiting": format!("{} previews already run", preview::MAX_RUNNING)}),
        ),
    })
}

pub fn routes() -> Routes {
    Routes::new().add("/hooks/{slug}", post(push))
}
