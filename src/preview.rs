//! Preview deploys: each open pull request of an App gets a copy of the
//! App, built from the pull request's branch, as an App of its own at
//! `<app>-pr-<number>`. It gets the App's variables and empty volumes of
//! its own, and goes away, volumes included, when the pull request closes.

use std::collections::HashMap;

use loco_rs::{app::AppContext, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, TransactionTrait,
};
use serde_json::Value;

use crate::{
    deploy::{self, Deps},
    models::{
        _entities::{
            app_volumes, apps, component_files, deployments, env_vars, group_deployments,
            group_env_vars,
        },
        deployments::Status,
        groups,
    },
};

/// Previews an App runs at once; the next one waits for one to close. A
/// preview whose deploy failed keeps its turn until its pull request
/// closes or it is removed.
pub const MAX_RUNNING: usize = 3;

/// One open, close or turn handout at a time, so two events at once never
/// copy one pull request twice or start a fourth preview.
// ponytail: one panel process, so a process-wide lock; a lock row if the
// panel ever runs twice.
static TURNS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a pull request event asks of its preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Opened or reopened: build and start it.
    Open,
    /// New commits: deploy it again.
    Update,
    /// Closed or merged: remove it.
    Close,
}

/// A pull request event, read from any of the four hosts' payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub number: i64,
    /// `None` for an event that changes nothing a preview runs, like an edit.
    pub action: Option<Action>,
    /// The branch with the changes.
    pub head: String,
    /// The branch it merges into.
    pub base: String,
    /// The changes live in another repository.
    pub fork: bool,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// The pull request in a webhook body, or `None` when it holds none.
/// GitHub, Gitea and Forgejo send `pull_request`; GitLab a
/// `merge_request` object.
#[must_use]
pub fn parse(body: &[u8]) -> Option<PullRequest> {
    let v: Value = serde_json::from_slice(body).ok()?;
    if let Some(pr) = v.get("pull_request").filter(|p| p.is_object()) {
        let action = match v["action"].as_str()? {
            "opened" | "reopened" => Some(Action::Open),
            "synchronize" | "synchronized" => Some(Action::Update),
            "closed" => Some(Action::Close),
            _ => None,
        };
        let head_repo = &pr["head"]["repo"]["id"];
        return Some(PullRequest {
            number: pr["number"].as_i64().or_else(|| v["number"].as_i64())?,
            action,
            head: text(&pr["head"]["ref"]),
            base: text(&pr["base"]["ref"]),
            fork: head_repo.is_null() || *head_repo != pr["base"]["repo"]["id"],
        });
    }
    if v["object_kind"] != "merge_request" {
        return None;
    }
    let mr = &v["object_attributes"];
    let action = match mr["action"].as_str().unwrap_or_default() {
        "open" | "reopen" => Some(Action::Open),
        // GitLab says update for a title edit too; oldrev means new commits.
        "update" if mr.get("oldrev").is_some_and(|o| !o.is_null()) => Some(Action::Update),
        "close" | "merge" => Some(Action::Close),
        _ => None,
    };
    Some(PullRequest {
        number: mr["iid"].as_i64()?,
        action,
        head: text(&mr["source_branch"]),
        base: text(&mr["target_branch"]),
        fork: mr["source_project_id"] != mr["target_project_id"],
    })
}

/// The slug of App `app`'s preview of pull request `number`.
#[must_use]
pub fn slug(app: &str, number: i64) -> String {
    format!("{app}-pr-{number}")
}

/// The slug of a component's copy in preview `preview` of App `app`:
/// `<preview>` plus what follows the App's slug in the component's, or
/// its name. Kept a valid host label of at most 63 characters.
#[must_use]
pub fn copy_slug(preview: &str, app: &str, component: &str, name: Option<&str>) -> String {
    let rest = component
        .strip_prefix(app)
        .filter(|r| r.is_empty() || r.starts_with('-'))
        .map_or_else(
            || format!("-{}", name.unwrap_or("component").replace('_', "-")),
            str::to_string,
        );
    let mut s = format!("{preview}{rest}");
    s.truncate(63);
    s.trim_end_matches('-').to_string()
}

/// The repository an App's previews follow: its first Git component's.
/// Pull request numbers are per repository, so an App follows one.
///
/// # Errors
/// Database failure.
pub async fn repository(db: &sea_orm::DatabaseConnection, group_id: i64) -> Result<Option<String>> {
    Ok(apps::Entity::find()
        .filter(apps::Column::GroupId.eq(group_id))
        .filter(apps::Column::GitUrl.is_not_null())
        .order_by_asc(apps::Column::Id)
        .one(db)
        .await?
        .and_then(|a| a.git_url))
}

/// An App's previews, oldest first.
///
/// # Errors
/// Database failure.
pub async fn of(db: &sea_orm::DatabaseConnection, group_id: i64) -> Result<Vec<groups::Model>> {
    Ok(groups::Entity::find()
        .filter(groups::Column::PreviewOf.eq(group_id))
        .order_by_asc(groups::Column::Id)
        .all(db)
        .await?)
}

/// The latest App deploy of a preview; none while it waits for a turn.
///
/// # Errors
/// Database failure.
pub async fn last_run(
    db: &sea_orm::DatabaseConnection,
    preview_id: i64,
) -> Result<Option<group_deployments::Model>> {
    Ok(group_deployments::Entity::find()
        .filter(group_deployments::Column::GroupId.eq(preview_id))
        .order_by_desc(group_deployments::Column::Id)
        .one(db)
        .await?)
}

async fn running(ctx: &AppContext, group_id: i64) -> Result<usize> {
    let mut n = 0;
    for p in of(&ctx.db, group_id).await? {
        if last_run(&ctx.db, p.id).await?.is_some() {
            n += 1;
        }
    }
    Ok(n)
}

/// What an open or update did with the preview.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    /// Queued an App deploy of it.
    Deployed { slug: String, run: i64 },
    /// Recorded, waiting for a running preview to close.
    Waiting { slug: String },
}

/// Open the preview of `pr` for App `app`, or deploy it again. `hooked` is
/// the component that got the event: components on its repository build
/// the pull request's branch.
///
/// # Errors
/// Database or queue failure.
pub async fn open(
    ctx: &AppContext,
    app: &groups::Model,
    hooked: &apps::Model,
    pr: &PullRequest,
) -> Result<Opened> {
    let _turn = TURNS.lock().await;
    let slug = slug(&app.slug, pr.number);
    let preview = match groups::find_by_slug(&ctx.db, &slug).await? {
        Some(p) if p.preview_of == Some(app.id) => {
            if p.preview_closing {
                // Reopened before its last deploy ended: it stays.
                let mut row: groups::ActiveModel = p.clone().into();
                row.preview_closing = Set(false);
                row.update(&ctx.db).await?;
            }
            p
        }
        Some(_) => {
            return Err(loco_rs::Error::BadRequest(format!(
                "{slug} is already taken"
            )))
        }
        None => copy(ctx, app, hooked, pr, &slug).await?,
    };
    if last_run(&ctx.db, preview.id).await?.is_none() && running(ctx, app.id).await? >= MAX_RUNNING
    {
        return Ok(Opened::Waiting { slug });
    }
    let (run, _) = deploy::enqueue_group(ctx, preview.id).await?;
    Ok(Opened::Deployed { slug, run })
}

/// Make the preview App: every component of `app` with its variables,
/// volumes and files, under the preview's slug.
async fn copy(
    ctx: &AppContext,
    app: &groups::Model,
    hooked: &apps::Model,
    pr: &PullRequest,
    slug: &str,
) -> Result<groups::Model> {
    let mut members = groups::components(&ctx.db, app.id).await?;
    if let Some(c) = members.iter().find(|c| c.adopted_container.is_some()) {
        return Err(loco_rs::Error::BadRequest(format!(
            "{} runs in an adopted container, which a preview cannot copy: release it on its Overview first, or move the database out of this App.",
            c.slug
        )));
    }
    // A component that runs another one's image needs that one's copy first.
    members.sort_by_key(|c| c.image_from.is_some());
    // Read everything first: SQLite holds the write lock until the commit.
    let shared = groups::env(&ctx.db, app.id).await?;
    let mut parts = Vec::new();
    for c in members {
        let vars = env_vars::Entity::find()
            .filter(env_vars::Column::AppId.eq(c.id))
            .all(&ctx.db)
            .await?;
        let volumes = crate::models::app_volumes::for_app(&ctx.db, c.id).await?;
        let files = component_files::Entity::find()
            .filter(component_files::Column::AppId.eq(c.id))
            .all(&ctx.db)
            .await?;
        parts.push((c, vars, volumes, files));
    }
    let txn = ctx.db.begin().await?;
    let preview = groups::ActiveModel {
        project_id: Set(app.project_id),
        // Beside its App, sharing that environment's variables.
        environment_id: Set(app.environment_id),
        name: Set(slug.to_string()),
        slug: Set(slug.to_string()),
        preview_of: Set(Some(app.id)),
        preview_number: Set(Some(pr.number)),
        // On its App's server.
        server_id: Set(app.server_id),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for v in shared {
        group_env_vars::ActiveModel {
            group_id: Set(preview.id),
            key: Set(v.key),
            value_sealed: Set(v.value_sealed),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    let mut ids: HashMap<i64, i64> = HashMap::new();
    for (c, vars, volumes, files) in parts {
        let branch = if c.git_url.is_some() && c.git_url == hooked.git_url {
            Some(pr.head.clone())
        } else {
            c.git_branch.clone()
        };
        let copy = apps::ActiveModel {
            slug: Set(copy_slug(slug, &app.slug, &c.slug, c.name.as_deref())),
            // A git component's image is the build of its own deploy.
            image: Set(if c.git_url.is_some() {
                String::new()
            } else {
                c.image.clone()
            }),
            port: Set(c.port),
            health_path: Set(c.health_path.clone()),
            project_id: Set(c.project_id),
            git_url: Set(c.git_url.clone()),
            git_branch: Set(branch),
            deploy_key: Set(c.deploy_key.clone()),
            deploy_key_pub: Set(c.deploy_key_pub.clone()),
            kind: Set(c.kind.clone()),
            compose: Set(c.compose.clone()),
            compose_service: Set(c.compose_service.clone()),
            group_id: Set(Some(preview.id)),
            name: Set(c.name.clone()),
            role: Set(c.role.clone()),
            command: Set(c.command.clone()),
            image_from: Set(c.image_from.and_then(|s| ids.get(&s).copied())),
            one_at_a_time: Set(c.one_at_a_time),
            grace_secs: Set(c.grace_secs),
            advanced: Set(c.advanced.clone()),
            cpu_limit: Set(c.cpu_limit.clone()),
            mem_limit: Set(c.mem_limit.clone()),
            // A protected App's preview stays behind the same login. No
            // schedule: a preview's jobs run with its deploys only.
            basic_auth_user: Set(c.basic_auth_user.clone()),
            basic_auth_hash: Set(c.basic_auth_hash.clone()),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        ids.insert(c.id, copy.id);
        for v in vars {
            env_vars::ActiveModel {
                app_id: Set(copy.id),
                key: Set(v.key),
                value_sealed: Set(v.value_sealed),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        // Same mounts; the slug names the Docker volume, so they start empty.
        for v in volumes {
            app_volumes::ActiveModel {
                app_id: Set(copy.id),
                name: Set(v.name),
                mount_path: Set(v.mount_path),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
        for f in files {
            component_files::ActiveModel {
                app_id: Set(copy.id),
                path: Set(f.path),
                content: Set(f.content),
                ..Default::default()
            }
            .insert(&txn)
            .await?;
        }
    }
    txn.commit().await?;
    Ok(preview)
}

/// Remove a preview: its containers, volumes, network, images, route
/// and rows. Docker goes first, so a failure leaves the rows to try again.
///
/// # Errors
/// Docker, Caddy or database failure.
pub async fn remove(ctx: &AppContext, preview: &groups::Model) -> Result<()> {
    let server = match preview.server_id {
        Some(id) => {
            crate::models::servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
        }
        None => None,
    };
    let deps = Deps::from_ctx(ctx)?.on(server).await?;
    let members = groups::components(&ctx.db, preview.id).await?;
    for c in &members {
        if c.kind == "compose" {
            let dir = deploy::compose_dir(&deps.settings, &c.slug);
            if dir.exists() {
                deps.compose
                    .down(&format!("roolify-{}", c.slug), &dir, true)
                    .await?;
                let _ = tokio::fs::remove_dir_all(&dir).await;
            }
        }
        for name in deps.engine.containers_for_app(&c.slug).await? {
            deps.engine.remove(&name).await?;
        }
        for v in crate::models::app_volumes::for_app(&ctx.db, c.id).await? {
            deps.engine
                .remove_volume(&crate::models::app_volumes::docker_name(&c.slug, &v.name))
                .await?;
        }
        let _ = tokio::fs::remove_dir_all(deploy::files_dir(&deps.settings, &c.slug)).await;
        if c.git_url.is_some() {
            if let Err(e) = deps.builder.prune(&c.image_prefix(), &[]).await {
                tracing::warn!(error = %e, slug = c.slug, "could not remove a preview's images");
            }
        }
    }
    deps.engine
        .remove_network(&groups::network(preview.id))
        .await?;
    let txn = ctx.db.begin().await?;
    for c in &members {
        crate::backup::forget_app(&txn, c.id).await?;
    }
    apps::Entity::delete_many()
        .filter(apps::Column::GroupId.eq(preview.id))
        .exec(&txn)
        .await?;
    groups::delete_if_empty(&txn, preview.id).await?;
    deps.sync_proxy(&txn).await?;
    txn.commit().await?;
    Ok(())
}

/// What closing a preview did.
#[derive(Debug, PartialEq, Eq)]
pub enum Closed {
    Removed,
    /// Its deploy is queued or running and owns its Docker objects: the
    /// deploy removes it when it ends.
    AfterDeploy,
    /// No such preview.
    None,
}

/// Whether a deploy of the preview, of the whole App or of one component,
/// is queued or running: it owns the preview's Docker objects meanwhile.
async fn busy(db: &sea_orm::DatabaseConnection, preview_id: i64) -> Result<bool> {
    let open = [Status::Queued.as_str(), Status::Running.as_str()];
    let runs = group_deployments::Entity::find()
        .filter(group_deployments::Column::GroupId.eq(preview_id))
        .filter(group_deployments::Column::Status.is_in(open))
        .count(db)
        .await?;
    let ids: Vec<i64> = groups::components(db, preview_id)
        .await?
        .into_iter()
        .map(|c| c.id)
        .collect();
    let deploys = deployments::Entity::find()
        .filter(deployments::Column::AppId.is_in(ids))
        .filter(deployments::Column::Status.is_in(open))
        .count(db)
        .await?;
    Ok(runs + deploys > 0)
}

/// Remove a preview now, or once its deploy ends, then let a waiting one
/// start.
///
/// # Errors
/// Docker, Caddy, database or queue failure.
pub async fn retire(ctx: &AppContext, preview: &groups::Model) -> Result<Closed> {
    {
        let _turn = TURNS.lock().await;
        if busy(&ctx.db, preview.id).await? {
            let mut row: groups::ActiveModel = preview.clone().into();
            row.preview_closing = Set(true);
            row.update(&ctx.db).await?;
            return Ok(Closed::AfterDeploy);
        }
        remove(ctx, preview).await?;
    }
    if let Some(parent) = preview.preview_of {
        start_waiting(ctx, parent).await?;
    }
    Ok(Closed::Removed)
}

/// The App a deploy belongs to: App deploy `run`, else deployment `id`.
///
/// # Errors
/// Database failure.
pub async fn group_of(
    db: &sea_orm::DatabaseConnection,
    run: Option<i64>,
    id: i64,
) -> Result<Option<i64>> {
    if let Some(run) = run {
        return Ok(group_deployments::Entity::find_by_id(run)
            .one(db)
            .await?
            .map(|gd| gd.group_id));
    }
    let Some(d) = deployments::Entity::find_by_id(id).one(db).await? else {
        return Ok(None);
    };
    Ok(apps::Entity::find_by_id(d.app_id)
        .one(db)
        .await?
        .and_then(|a| a.group_id))
}

/// Whether App `group_id` is a preview whose pull request closed.
///
/// # Errors
/// Database failure.
pub async fn is_closing(db: &sea_orm::DatabaseConnection, group_id: i64) -> Result<bool> {
    Ok(groups::Entity::find_by_id(group_id)
        .one(db)
        .await?
        .is_some_and(|g| g.preview_closing))
}

/// After a deploy of App `group_id`: if it is a preview whose pull request
/// closed meanwhile, end its unfinished deploys (so a failed removal can be
/// retried by hand) and remove it.
///
/// # Errors
/// Docker, Caddy, database or queue failure.
pub async fn after_run(ctx: &AppContext, group_id: i64) -> Result<()> {
    let parent = {
        let _turn = TURNS.lock().await;
        // Read again under the lock: a reopen may have cleared the flag.
        let Some(p) = groups::Entity::find_by_id(group_id)
            .one(&ctx.db)
            .await?
            .filter(|g| g.preview_closing)
        else {
            return Ok(());
        };
        let why = "pull request closed";
        group_deployments::Entity::update_many()
            .col_expr(
                group_deployments::Column::Status,
                Status::Failed.as_str().into(),
            )
            .col_expr(
                group_deployments::Column::Error,
                Some(why.to_string()).into(),
            )
            .filter(group_deployments::Column::GroupId.eq(p.id))
            .filter(
                group_deployments::Column::Status
                    .is_in([Status::Queued.as_str(), Status::Running.as_str()]),
            )
            .exec(&ctx.db)
            .await?;
        for c in groups::components(&ctx.db, p.id).await? {
            let open = deployments::Entity::find()
                .filter(deployments::Column::AppId.eq(c.id))
                .filter(
                    deployments::Column::Status
                        .is_in([Status::Queued.as_str(), Status::Running.as_str()]),
                )
                .all(&ctx.db)
                .await?;
            for d in open {
                deploy::mark_failed(&ctx.db, d.id, why).await?;
            }
        }
        remove(ctx, &p).await?;
        p.preview_of
    };
    if let Some(parent) = parent {
        start_waiting(ctx, parent).await?;
    }
    Ok(())
}

/// Start the oldest waiting preview of App `group_id` if a turn is free.
///
/// # Errors
/// Database or queue failure.
pub async fn start_waiting(ctx: &AppContext, group_id: i64) -> Result<()> {
    let _turn = TURNS.lock().await;
    if running(ctx, group_id).await? >= MAX_RUNNING {
        return Ok(());
    }
    for p in of(&ctx.db, group_id).await? {
        if last_run(&ctx.db, p.id).await?.is_none() {
            deploy::enqueue_group(ctx, p.id).await?;
            break;
        }
    }
    Ok(())
}

/// Close App `app`'s preview of pull request `number`.
///
/// # Errors
/// Docker, Caddy, database or queue failure.
pub async fn close(ctx: &AppContext, app: &groups::Model, number: i64) -> Result<Closed> {
    let found = groups::Entity::find()
        .filter(groups::Column::PreviewOf.eq(app.id))
        .filter(groups::Column::PreviewNumber.eq(number))
        .one(&ctx.db)
        .await?;
    match found {
        Some(p) => retire(ctx, &p).await,
        None => Ok(Closed::None),
    }
}
