//! Commit statuses on GitHub: a Git deploy of a GitHub repo marks its
//! commit pending, then success or failure, linked to the deploy. Only
//! with a token saved in Settings; a status that cannot be posted never
//! fails the deploy.

use std::time::Duration;

use loco_rs::{Error, Result};
use sea_orm::{
    sea_query::OnConflict, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait,
    QueryFilter,
};

use crate::{models::_entities::panel_secrets, secrets::SecretKey};

const TOKEN: &str = "github_token";
const TIMEOUT: Duration = Duration::from_secs(10);

/// The saved token, if any.
///
/// # Errors
/// Database failure, or a token the panel key cannot open.
pub async fn token(db: &DatabaseConnection, key: &SecretKey) -> Result<Option<String>> {
    let Some(row) = panel_secrets::Entity::find()
        .filter(panel_secrets::Column::Name.eq(TOKEN))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    key.open(&row.value_sealed)
        .map(Some)
        .map_err(|_| Error::string("the GitHub token could not be decrypted"))
}

/// Save the token, sealed, in place of any other.
///
/// # Errors
/// Database failure.
pub async fn save_token(db: &DatabaseConnection, key: &SecretKey, token: &str) -> Result<()> {
    // One statement: a deploy never reads "no token" mid-save, and two
    // saves never collide on the name.
    panel_secrets::Entity::insert(panel_secrets::ActiveModel {
        name: Set(TOKEN.into()),
        value_sealed: Set(key.seal(token)),
        updated_at: Set(chrono::Utc::now().into()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(panel_secrets::Column::Name)
            .update_columns([
                panel_secrets::Column::ValueSealed,
                panel_secrets::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec(db)
    .await?;
    Ok(())
}

/// # Errors
/// Database failure.
pub async fn delete_token(db: &DatabaseConnection) -> Result<()> {
    panel_secrets::Entity::delete_many()
        .filter(panel_secrets::Column::Name.eq(TOKEN))
        .exec(db)
        .await?;
    Ok(())
}

/// `owner/repo` of a github.com remote, SSH or HTTPS; `None` for any
/// other host.
#[must_use]
pub fn repo_of(git_url: &str) -> Option<String> {
    let url = git_url.trim();
    let path = [
        "git@github.com:",
        "https://github.com/",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|p| url.strip_prefix(p))?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    (ok(owner) && ok(repo)).then(|| format!("{owner}/{repo}"))
}

/// A commit status: `state` is pending, success or failure.
pub struct Status<'a> {
    pub repo: &'a str,
    pub sha: &'a str,
    pub state: &'a str,
    pub context: String,
    pub description: &'a str,
    pub target_url: Option<String>,
}

/// Post one commit status to `api` (GitHub's API root).
///
/// # Errors
/// A refused or failed call. The text holds no token.
pub async fn post(api: &str, token: &str, s: &Status<'_>) -> Result<()> {
    if s.sha.is_empty() || !s.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::string("the commit is not a commit id"));
    }
    let url = format!(
        "{}/repos/{}/statuses/{}",
        api.trim_end_matches('/'),
        s.repo,
        s.sha
    );
    let mut body = serde_json::json!({
        "state": s.state, "context": s.context, "description": s.description,
    });
    if let Some(u) = &s.target_url {
        body["target_url"] = u.as_str().into();
    }
    let res = crate::http::client()?
        .post(url)
        .timeout(TIMEOUT)
        .bearer_auth(token)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| Error::string(&e.without_url().to_string()))?;
    if !res.status().is_success() {
        return Err(Error::string(&format!("HTTP {}", res.status().as_u16())));
    }
    Ok(())
}
