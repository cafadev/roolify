//! A deploy gets its image (pull it, or clone and build it from Git), then
//! walks start, health, switch and cleanup. Each step is idempotent, so a
//! deploy cut short by a crash is simply run again. Until the switch, the
//! previous version keeps serving.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::{app::AppContext, bgworker::BackgroundWorker, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, DatabaseConnection,
    EntityTrait, QueryFilter, QueryOrder, TransactionTrait,
};

use crate::{
    builder::{Builder, KEEP_IMAGES},
    engine::{ContainerSpec, Engine},
    localhttp::{self, Target},
    loghub::{LogEvent, LogHub},
    models::{
        _entities::{apps, deployments, env_vars},
        apps::Role,
        deployment_logs,
        deployments::{Status, Step},
        groups,
    },
    proxy::{self, Proxy},
    secrets::SecretKey,
    settings::Settings,
    workers::deploy::{DeployArgs, DeployWorker},
};

/// The Docker network shared by Caddy and every app.
pub const NETWORK: &str = "roolify";

#[derive(Clone)]
pub struct Deps {
    pub db: DatabaseConnection,
    pub engine: Arc<dyn Engine>,
    pub proxy: Arc<dyn Proxy>,
    pub builder: Arc<dyn Builder>,
    pub compose: Arc<dyn crate::compose::Compose>,
    pub key: SecretKey,
    pub hub: LogHub,
    pub settings: Settings,
    pub notifier: Arc<dyn crate::notify::Notifier>,
}

impl Deps {
    /// # Errors
    /// When boot did not put the engine, proxy, key, hub or settings in the
    /// shared store.
    pub fn from_ctx(ctx: &AppContext) -> Result<Self> {
        fn get<T: Clone + Send + Sync + 'static>(ctx: &AppContext, what: &str) -> Result<T> {
            ctx.shared_store
                .get::<T>()
                .ok_or_else(|| Error::string(&format!("{what} missing from the shared store")))
        }
        Ok(Self {
            db: ctx.db.clone(),
            engine: get(ctx, "engine")?,
            proxy: get(ctx, "proxy")?,
            builder: get(ctx, "builder")?,
            compose: get(ctx, "compose")?,
            key: get(ctx, "secret key")?,
            hub: get(ctx, "log hub")?,
            settings: get(ctx, "settings")?,
            notifier: get(ctx, "notifier")?,
        })
    }
}

/// Record a new deployment of the app and queue it: its image, or a build
/// of `commit` (the branch head when `None`) for a Git app.
///
/// # Errors
/// Unknown app, database or queue failure.
pub async fn enqueue(ctx: &AppContext, app_id: i64, commit: Option<String>) -> Result<i64> {
    let app = apps::Entity::find_by_id(app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let git = app.git_url.is_some();
    // Row and tag land together: a crash in between must not leave a git
    // deployment without its image tag.
    let txn = ctx.db.begin().await?;
    let mut d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set(Status::Queued.as_str().into()),
        image: Set(app.image.clone()),
        source: Set(match (git, app.kind.as_str()) {
            (_, "compose") => "compose",
            (true, _) => "git",
            _ => "image",
        }
        .into()),
        commit_sha: Set(commit),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    if git {
        // The tag names the deployment, so each build is its own image.
        let mut row: deployments::ActiveModel = d.into();
        row.image = Set(format!("roolify/{}:{}", app.slug, row.id.as_ref()));
        d = row.update(&txn).await?;
    }
    txn.commit().await?;
    queue(ctx, d.id).await
}

/// Queue an already recorded deployment.
///
/// # Errors
/// Queue failure.
pub async fn queue(ctx: &AppContext, id: i64) -> Result<i64> {
    let d = deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    DeployWorker::perform_later(
        ctx,
        DeployArgs {
            deployment_id: d.id,
        },
    )
    .await?;
    Ok(d.id)
}

/// Queue again every deployment a restart interrupted. Returns their ids.
///
/// # Errors
/// Database or queue failure.
pub async fn recover(ctx: &AppContext) -> Result<Vec<i64>> {
    let ids: Vec<i64> = deployments::Entity::find()
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .order_by_asc(deployments::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|d| d.id)
        .collect();
    for &id in &ids {
        DeployWorker::perform_later(ctx, DeployArgs { deployment_id: id }).await?;
    }
    Ok(ids)
}

async fn log(deps: &Deps, id: i64, text: &str) -> Result<()> {
    if let Some(seq) = deployment_logs::append(&deps.db, id, text).await? {
        deps.hub.publish(
            id,
            LogEvent::Line {
                seq,
                text: text.to_string(),
            },
        );
    }
    Ok(())
}

async fn set(deps: &Deps, id: i64, f: impl FnOnce(&mut deployments::ActiveModel)) -> Result<()> {
    let mut row = deployments::ActiveModel {
        id: Unchanged(id),
        ..Default::default()
    };
    f(&mut row);
    row.update(&deps.db).await?;
    Ok(())
}

/// Run deployment `id` to the end. A failed deploy is recorded on its row
/// and is not an error here.
///
/// # Errors
/// Unknown deployment or database failure.
pub async fn run(deps: &Deps, id: i64) -> Result<()> {
    let d = deployments::Entity::find_by_id(id)
        .one(&deps.db)
        .await?
        .ok_or(Error::NotFound)?;
    if Status::parse(&d.status).is_some_and(Status::is_finished) {
        return Ok(());
    }
    let app = apps::Entity::find_by_id(d.app_id)
        .one(&deps.db)
        .await?
        .ok_or(Error::NotFound)?;
    set(deps, id, |r| {
        r.status = Set(Status::Running.as_str().into())
    })
    .await?;
    deps.hub.publish(id, LogEvent::Status(Status::Running));

    let name = format!("roolify-{}-{id}", app.slug);
    let mut at = Step::for_source(&d.source)[0];
    let mut stopped = Vec::new();
    let outcome = steps(deps, &app, &d, &name, &mut at, &mut stopped).await;
    let _ = tokio::fs::remove_dir_all(work_dir(deps, id)).await;
    let status = match outcome {
        Ok(()) => {
            set(deps, id, |r| {
                r.status = Set(Status::Succeeded.as_str().into());
                r.finished_at = Set(Some(chrono::Utc::now().into()));
            })
            .await?;
            Status::Succeeded
        }
        Err(e) => {
            // The old version was only stopped: bring it back first.
            for old in &stopped {
                match deps.engine.start(old).await {
                    Ok(()) => log(deps, id, &format!("started {old} again")).await?,
                    Err(e) => log(deps, id, &format!("could not start {old}: {e}")).await?,
                }
            }
            fail(deps, id, &app, &name, at, &e.to_string()).await?;
            Status::Failed
        }
    };
    deps.hub.publish(id, LogEvent::Status(status));
    announce(deps, &app, id, status).await;
    Ok(())
}

/// Tell the channels how a deploy ended. Never fails the deploy.
async fn announce(deps: &Deps, app: &apps::Model, id: i64, status: Status) {
    let d = deployments::Entity::find_by_id(id).one(&deps.db).await;
    let Ok(Some(d)) = d else { return };
    let (event, word) = match status {
        Status::Succeeded => (crate::notify::Event::DeploySucceeded, "succeeded"),
        _ => (crate::notify::Event::DeployFailed, "failed"),
    };
    let text = match (status, &d.error, &d.commit_sha) {
        (Status::Succeeded, _, Some(sha)) => format!("Commit {}", &sha[..sha.len().min(7)]),
        (Status::Succeeded, _, None) => format!("Image {}", d.image),
        (_, err, _) => err.clone().unwrap_or_default().chars().take(500).collect(),
    };
    let m = crate::notify::Message {
        event,
        title: format!("Deploy #{id} of {} {word}", app.slug),
        text,
        url: crate::notify::panel_url(&deps.settings).map(|u| format!("{u}/deployments/{id}")),
    };
    if let Err(e) = crate::notify::send(&deps.db, &deps.key, deps.notifier.as_ref(), &m).await {
        tracing::warn!(error = %e, "could not record a deploy notification");
    }
}

/// Undo what a failed deploy left behind, then record the failure. Only
/// recording it may fail: a deploy must never stay `running`.
async fn fail(
    deps: &Deps,
    id: i64,
    app: &apps::Model,
    name: &str,
    at: Step,
    msg: &str,
) -> Result<()> {
    let _ = log(deps, id, &format!("error: {msg}")).await;
    if at == Step::Switch {
        // Caddy may have applied the config even though the call failed:
        // load it again from what the database committed.
        if let Err(e) = proxy::sync(&deps.db, &deps.settings, deps.proxy.as_ref()).await {
            let _ = log(
                deps,
                id,
                &format!("could not restore the proxy config: {e}"),
            )
            .await;
        }
    }
    let current = apps::Entity::find_by_id(app.id)
        .one(&deps.db)
        .await
        .ok()
        .flatten()
        .and_then(|a| a.current_deployment_id);
    if current != Some(id) {
        if let Err(e) = deps.engine.remove(name).await {
            let _ = log(deps, id, &format!("could not remove {name}: {e}")).await;
        }
    }
    mark_failed(&deps.db, id, msg).await
}

/// Mark a deployment failed unless it already finished.
///
/// # Errors
/// Database failure.
pub async fn mark_failed(db: &DatabaseConnection, id: i64, msg: &str) -> Result<()> {
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, Status::Failed.as_str().into())
        .col_expr(deployments::Column::Error, Some(msg.to_string()).into())
        .col_expr(
            deployments::Column::FinishedAt,
            Some(chrono::Utc::now()).into(),
        )
        .filter(deployments::Column::Id.eq(id))
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .exec(db)
        .await?;
    Ok(())
}

async fn step(deps: &Deps, id: i64, step: Step, line: &str) -> Result<()> {
    set(deps, id, |r| r.step = Set(Some(step.as_str().into()))).await?;
    deps.hub.publish(id, LogEvent::Step(step));
    log(deps, id, &format!("==> {line}")).await
}

async fn steps(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    name: &str,
    at: &mut Step,
    stopped: &mut Vec<String>,
) -> Result<()> {
    if d.source == "compose" {
        return compose_steps(deps, app, d, at).await;
    }

    prepare(deps, app, d, at).await?;
    swap(deps, app, d, name, at, stopped).await
}

/// Get the deployment's image: build it, pull it, or (rollback) reuse it.
async fn prepare(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    at: &mut Step,
) -> Result<()> {
    match d.source.as_str() {
        "git" => build(deps, app, d, at).await,
        "rollback" => Ok(()),
        _ => pull(deps, d, at).await,
    }
}

/// Start the new container, check it, give it its name on the App
/// network, switch the route, and stop the old one gracefully.
async fn swap(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    name: &str,
    at: &mut Step,
    stopped: &mut Vec<String>,
) -> Result<()> {
    let id = d.id;
    *at = Step::Start;
    step(deps, id, Step::Start, &format!("start {name}")).await?;
    deps.engine.ensure_network(NETWORK).await?;
    let app_net = groups::network(app.group_id.unwrap_or_default());
    deps.engine.ensure_network(&app_net).await?;
    let volumes = crate::models::app_volumes::for_app(&deps.db, app.id).await?;
    if app.stops_first(!volumes.is_empty()) {
        // Two containers must never write the same volume: stop the old
        // version first, at the cost of a few seconds of downtime. It is
        // only stopped: a failed deploy starts it again, cleanup removes it.
        for old in deps.engine.containers_for_app(&app.slug).await? {
            if old != name {
                deps.engine.stop(&old).await?;
                log(deps, id, &format!("stopped {old} before starting")).await?;
                stopped.push(old);
            }
        }
    }
    let spec = ContainerSpec {
        name: name.to_string(),
        image: d.image.clone(),
        env: env(deps, app.id).await?,
        labels: [
            ("roolify.app".to_string(), app.slug.clone()),
            ("roolify.deployment".to_string(), id.to_string()),
        ]
        .into(),
        network: NETWORK.into(),
        binds: volumes
            .iter()
            .map(|v| {
                format!(
                    "{}:{}",
                    crate::models::app_volumes::docker_name(&app.slug, &v.name),
                    v.mount_path
                )
            })
            .collect(),
        aliases: vec![app.slug.clone()],
        cmd: command(app)?,
        ..ContainerSpec::default()
    };
    deps.engine.run(&spec).await?;
    set(deps, id, |r| r.container_name = Set(Some(name.to_string()))).await?;

    *at = Step::Health;
    step(deps, id, Step::Health, "health").await?;
    match app.role() {
        Role::Worker | Role::Job => worker_check(deps, name).await?,
        Role::Public | Role::Internal => health(deps, app, name).await?,
    }
    // Siblings reach it by name only once it passed its check.
    let short = app.name.clone().unwrap_or_else(|| app.slug.clone());
    deps.engine.connect(name, &app_net, &[short]).await?;

    *at = Step::Switch;
    step(deps, id, Step::Switch, "switch").await?;
    // Caddy gets the new config before the switch is committed: if it
    // refuses, the database still points at the old version.
    switch(deps, app, id).await?;

    // The new version is live from here on: cleanup problems are logged,
    // never a failed deploy.
    *at = Step::Cleanup;
    step(deps, id, Step::Cleanup, "cleanup").await?;
    let old = match deps.engine.containers_for_app(&app.slug).await {
        Ok(names) => names,
        Err(e) => {
            log(deps, id, &format!("could not list old containers: {e}")).await?;
            Vec::new()
        }
    };
    let grace = Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    for old in old.into_iter().filter(|o| o != name) {
        // SIGTERM first: the old version finishes what it holds.
        if let Err(e) = deps.engine.stop_graceful(&old, grace).await {
            log(deps, id, &format!("could not stop {old}: {e}")).await?;
        }
        match deps.engine.remove(&old).await {
            Ok(()) => log(deps, id, &format!("removed {old}")).await?,
            Err(e) => log(deps, id, &format!("could not remove {old}: {e}")).await?,
        }
    }
    if d.source != "image" {
        prune(deps, app, d).await?;
    }
    Ok(())
}

/// Pull the deployment's image, logging Docker's progress lines once each.
async fn pull(deps: &Deps, d: &deployments::Model, at: &mut Step) -> Result<()> {
    let id = d.id;
    *at = Step::Pull;
    step(deps, id, Step::Pull, &format!("pull {}", d.image)).await?;
    let login = crate::registry::login_for(&deps.db, &deps.key, &d.image).await?;
    if let Some(l) = &login {
        log(
            deps,
            id,
            &format!("logging in to {} as {}", l.host, l.username),
        )
        .await?;
    }
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let pulled = deps
        .engine
        .pull(&d.image, login.as_ref(), &move |l| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(l)
        })
        .await;
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut last = None;
    for l in lines {
        if last.as_ref() != Some(&l) {
            log(deps, id, &l).await?;
            last = Some(l);
        }
    }
    pulled
}

/// Where a deployment clones and builds. Removed when the deployment ends.
fn work_dir(deps: &Deps, id: i64) -> std::path::PathBuf {
    deps.settings.data_dir.join("builds").join(id.to_string())
}

/// One build at a time on the node: builds are what the small droplet's
/// memory cannot run two of.
static BUILD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Run `f` with a line sink whose lines reach the deployment's log live.
async fn streamed<T, F, Fut>(deps: &Deps, id: i64, f: F) -> Result<T>
where
    F: FnOnce(Box<dyn Fn(String) + Send + Sync>) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let sink = deps.clone();
    let writer = tokio::spawn(async move {
        while let Some(l) = rx.recv().await {
            let _ = log(&sink, id, &l).await;
        }
    });
    let out = f(Box::new(move |l| {
        let _ = tx.send(l);
    }))
    .await;
    let _ = writer.await;
    out
}

/// Clone the app's repo at the deployment's commit and build its image.
async fn build(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    at: &mut Step,
) -> Result<()> {
    let id = d.id;
    let url = app
        .git_url
        .clone()
        .ok_or_else(|| Error::string("the app has no repository"))?;
    let branch = app.git_branch.clone().unwrap_or_else(|| "main".into());
    let key = match &app.deploy_key {
        Some(sealed) => Some(
            deps.key
                .open(sealed)
                .map_err(|_| Error::string("the deploy key could not be decrypted"))?,
        ),
        None => None,
    };
    let work = work_dir(deps, id);
    let _turn = BUILD.lock().await;

    *at = Step::Clone;
    let wanted = d.commit_sha.as_deref().unwrap_or(&branch);
    step(deps, id, Step::Clone, &format!("clone {url} at {wanted}")).await?;
    let builder = deps.builder.clone();
    let sha = streamed(deps, id, |on| {
        let (url, branch, work) = (url.clone(), branch.clone(), work.clone());
        let (commit, key) = (d.commit_sha.clone(), key.clone());
        async move {
            builder
                .checkout(
                    &url,
                    &branch,
                    commit.as_deref(),
                    key.as_deref(),
                    &work,
                    &*on,
                )
                .await
        }
    })
    .await?;
    set(deps, id, |r| r.commit_sha = Set(Some(sha.clone()))).await?;

    *at = Step::Build;
    step(
        deps,
        id,
        Step::Build,
        &format!("build {} from {sha}", d.image),
    )
    .await?;
    let builder = deps.builder.clone();
    streamed(deps, id, |on| {
        let (image, slug) = (d.image.clone(), app.slug.clone());
        async move { builder.build(&work, &image, &slug, &*on).await }
    })
    .await
}

/// Keep the newest built images, so a rollback needs no rebuild; drop the
/// rest and trim the build cache. Never fails a live deploy.
async fn prune(deps: &Deps, app: &apps::Model, d: &deployments::Model) -> Result<()> {
    let id = d.id;
    // This deploy is not marked succeeded yet, so its image goes first.
    let mut keep = vec![d.image.clone()];
    for d in deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(app.id))
        .filter(deployments::Column::Status.eq(Status::Succeeded.as_str()))
        .filter(deployments::Column::Source.is_in(["git", "rollback"]))
        .order_by_desc(deployments::Column::Id)
        .all(&deps.db)
        .await?
    {
        if keep.len() < KEEP_IMAGES && !keep.contains(&d.image) {
            keep.push(d.image);
        }
    }
    match deps.builder.prune(&app.slug, &keep).await {
        Ok(removed) => {
            for r in removed {
                log(deps, id, &format!("removed image {r}")).await?;
            }
        }
        Err(e) => log(deps, id, &format!("could not prune images: {e}")).await?,
    }
    Ok(())
}

/// Where a Compose app's files live; `compose down` needs them later.
#[must_use]
pub fn compose_dir(settings: &Settings, slug: &str) -> std::path::PathBuf {
    settings.data_dir.join("compose").join(slug)
}

/// Point the database at deployment `id` and give Caddy the new routes,
/// committing only once Caddy took them.
async fn switch(deps: &Deps, app: &apps::Model, id: i64) -> Result<()> {
    let txn = deps.db.begin().await?;
    apps::ActiveModel {
        id: Unchanged(app.id),
        current_deployment_id: Set(Some(id)),
        ..Default::default()
    }
    .update(&txn)
    .await?;
    proxy::sync(&txn, &deps.settings, deps.proxy.as_ref()).await?;
    txn.commit().await?;
    Ok(())
}

/// A Compose deploy: write the files, `compose up`, check the routed
/// service, switch. Compose replaces containers in place: no overlap.
async fn compose_steps(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    at: &mut Step,
) -> Result<()> {
    use crate::compose::{env_file, override_file, ENV, FILE, OVERRIDE};
    let id = d.id;
    let text = app
        .compose
        .clone()
        .ok_or_else(|| Error::string("the app has no Compose file"))?;
    let dir = compose_dir(&deps.settings, &app.slug);
    let project = format!("roolify-{}", app.slug);

    *at = Step::Start;
    step(deps, id, Step::Start, &format!("compose up {project}")).await?;
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(dir.join(FILE), &text).await?;
    tokio::fs::write(
        dir.join(OVERRIDE),
        override_file(&text, &app.slug, app.compose_service.as_deref())?,
    )
    .await?;
    // The URL variables are set from the address at deploy time, so a new
    // domain reaches the next deploy.
    let url = proxy::app_url(app, &deps.settings);
    let vars = crate::catalog::project_env(&text, url.as_deref(), env(deps, app.id).await?);
    write_private(&dir.join(ENV), &env_file(&vars)).await?;
    deps.engine.ensure_network(NETWORK).await?;
    let compose = deps.compose.clone();
    streamed(deps, id, |on| {
        let (project, dir) = (project.clone(), dir.clone());
        async move { compose.up(&project, &dir, &*on).await }
    })
    .await?;

    *at = Step::Health;
    step(deps, id, Step::Health, "health").await?;
    if let Some(service) = &app.compose_service {
        let container = format!("{project}-{service}-1");
        set(deps, id, |r| {
            r.container_name = Set(Some(container.clone()))
        })
        .await?;
        health(deps, app, &container).await?;
    }

    *at = Step::Switch;
    step(deps, id, Step::Switch, "switch").await?;
    switch(deps, app, id).await
}

async fn env(deps: &Deps, app_id: i64) -> Result<Vec<(String, String)>> {
    env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .order_by_asc(env_vars::Column::Key)
        .all(&deps.db)
        .await?
        .into_iter()
        .map(|v| {
            let value = deps
                .key
                .open(&v.value_sealed)
                .map_err(|_| Error::string(&format!("env var {} could not be decrypted", v.key)))?;
            Ok((v.key, value))
        })
        .collect()
}

/// The container's command: the component's own, split like a shell
/// would (no shell runs), or the Redis default.
fn command(app: &apps::Model) -> Result<Option<Vec<String>>> {
    if let Some(c) = app.command.as_deref().filter(|c| !c.trim().is_empty()) {
        return shlex::split(c)
            .map(Some)
            .ok_or_else(|| Error::string(&format!("command has unbalanced quotes: {c}")));
    }
    // The official Redis image takes no password variable: the server
    // reads it from its own environment, never from the panel's argv.
    Ok((app.kind == "redis").then(|| {
        vec![
            "sh".into(),
            "-c".into(),
            "exec redis-server --requirepass \"$REDIS_PASSWORD\" --appendonly yes".into(),
        ]
    }))
}

/// A worker passes when it is still up, never restarted, after the
/// settle time.
async fn worker_check(deps: &Deps, name: &str) -> Result<()> {
    let settle = deps.settings.worker_settle_secs;
    tokio::time::sleep(Duration::from_secs(settle)).await;
    if deps.engine.is_running(name).await? && deps.engine.restarts(name).await? == 0 {
        return Ok(());
    }
    Err(Error::string(&format!(
        "worker stopped or restarted during its first {settle}s"
    )))
}

/// Poll every second until the app answers or the timeout passes. With a
/// health path any status below 500 passes; without one a TCP connect does.
async fn health(deps: &Deps, app: &apps::Model, name: &str) -> Result<()> {
    let port = u16::try_from(app.port).map_err(|_| Error::string("port out of range"))?;
    let ip = deps.engine.ip(name, NETWORK).await?;
    let addr = SocketAddr::from((ip, port));
    let timeout = deps.settings.health_timeout_secs;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut last_status = None;
    loop {
        let ok = match &app.health_path {
            Some(path) => {
                let res = localhttp::request(
                    &Target::Tcp(addr),
                    hyper::Method::GET,
                    path,
                    &app.slug,
                    None,
                    Duration::from_secs(1),
                )
                .await;
                if let Ok((s, _)) = &res {
                    last_status = Some(*s);
                }
                res.is_ok_and(|(s, _)| s.as_u16() < 500)
            }
            None => {
                tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(addr))
                    .await
                    .is_ok_and(|r| r.is_ok())
            }
        };
        if ok {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let why = match (last_status, &app.health_path) {
                (Some(s), Some(p)) => format!("{p} answered {s}"),
                _ => format!("nothing answered on port {port}"),
            };
            return Err(Error::string(&format!(
                "health check failed: {why} after {timeout}s"
            )));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Write a file only its owner can read: it holds secrets.
async fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut f = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .await?;
    // An existing file keeps its old mode through open(); set it again.
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .await?;
    f.write_all(text.as_bytes()).await?;
    Ok(())
}
