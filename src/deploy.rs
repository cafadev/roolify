//! A deploy gets its image (pull it, or clone and build it from Git), then
//! walks start, health, switch and cleanup. Each step is idempotent, so a
//! deploy cut short by a crash is simply run again. Until the switch, the
//! previous version keeps serving.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::{app::AppContext, bgworker::BackgroundWorker, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, TransactionTrait,
};

use crate::{
    advanced::Advanced,
    builder::{Builder, KEEP_IMAGES},
    engine::{ContainerSpec, Engine},
    localhttp,
    loghub::{LogEvent, LogHub},
    models::{
        _entities::{
            app_groups, apps, deployments, env_vars, environment_env_vars, environments,
            group_deployments, group_env_vars,
        },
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
    pub connector: Arc<dyn crate::servers::Connector>,
    /// Reaches container ports for health checks.
    pub dialer: Arc<dyn crate::servers::Dialer>,
    /// The server `engine`, `proxy`, `builder` and `dialer` work on;
    /// `None` is the panel host.
    pub server: Option<crate::models::servers::Model>,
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
            connector: get(ctx, "server connector")?,
            dialer: Arc::new(crate::servers::TcpDialer),
            server: None,
        })
    }

    /// Rebuild and load the config of the Caddy these deps reach.
    ///
    /// # Errors
    /// Database failure or Caddy refusing the config.
    pub async fn sync_proxy<C: ConnectionTrait>(&self, db: &C) -> Result<()> {
        proxy::sync(
            db,
            &self.settings,
            self.proxy.as_ref(),
            self.server.as_ref(),
        )
        .await
    }

    /// The server a component runs on, `None` for the panel host.
    ///
    /// # Errors
    /// Database failure.
    pub async fn server_of<C: ConnectionTrait>(
        db: &C,
        app: &apps::Model,
    ) -> Result<Option<crate::models::servers::Model>> {
        match app.server_id {
            None => Ok(None),
            Some(id) => Ok(crate::models::servers::Entity::find_by_id(id)
                .one(db)
                .await?),
        }
    }

    /// These deps aimed at each of `servers` (`None`: the panel host), by
    /// id. Call it on the panel's deps, before touching any of them: one
    /// server out of reach stops the whole.
    ///
    /// # Errors
    /// As [`Self::for_app`].
    pub async fn for_each(
        &self,
        servers: std::collections::BTreeSet<Option<i64>>,
    ) -> Result<BTreeMap<Option<i64>, Self>> {
        let all = crate::status::servers_by_id(&self.db).await?;
        let mut out = BTreeMap::new();
        for id in servers {
            let server = id.and_then(|id| all.get(&id).cloned());
            out.insert(id, self.on(server).await?);
        }
        Ok(out)
    }

    /// These deps aimed at the server `app` runs on: its Docker, its
    /// Caddy, its builds and its container ports. Call it on the panel's
    /// deps, at the start of anything that touches the App's containers.
    ///
    /// # Errors
    /// Database failure, the server cannot be reached, or these deps are
    /// already aimed at another server.
    pub async fn for_app(&self, app: &apps::Model) -> Result<Self> {
        let server = Self::server_of(&self.db, app).await?;
        self.on(server).await
    }

    /// These deps aimed at `server`, `None` being the panel host. See
    /// [`Self::for_app`].
    ///
    /// # Errors
    /// The server cannot be reached, or these deps are already aimed at
    /// another server.
    pub async fn on(&self, server: Option<crate::models::servers::Model>) -> Result<Self> {
        if server.as_ref().map(|s| s.id) == self.server.as_ref().map(|s| s.id) {
            return Ok(self.clone());
        }
        if self.server.is_some() {
            return Err(Error::string(
                "deps already aimed at another server: start from the panel's",
            ));
        }
        let Some(server) = server else {
            return Ok(self.clone());
        };
        let r = crate::servers::remote(self, &server)
            .await
            .map_err(|e| Error::string(&format!("could not reach server {}: {e}", server.name)))?;
        Ok(Self {
            engine: r.engine,
            proxy: r.proxy,
            builder: r.builder,
            dialer: r.dialer,
            server: Some(server),
            ..self.clone()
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
    if let Some(c) = &app.adopted_container {
        return Err(Error::BadRequest(crate::adopt::refusal(c)));
    }
    if app.role() == Role::Job {
        return Err(Error::BadRequest(
            "A job runs when the component whose image it uses deploys.".into(),
        ));
    }
    // A component that runs another one's image takes that one's live image.
    if let Some(src) = app.image_from {
        let source = apps::Entity::find_by_id(src)
            .one(&ctx.db)
            .await?
            .ok_or(Error::NotFound)?;
        let live = match source.current_deployment_id {
            Some(id) => deployments::Entity::find_by_id(id).one(&ctx.db).await?,
            None => None,
        };
        let Some(live) = live else {
            return Err(Error::BadRequest(format!(
                "Deploy {} first: {} runs its image.",
                source.slug, app.slug
            )));
        };
        let d = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set(Status::Queued.as_str().into()),
            image: Set(live.image),
            source: Set("dependent".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await?;
        return queue(ctx, d.id).await;
    }
    // Row and tag land together: a crash in between must not leave a git
    // deployment without its image tag.
    let txn = ctx.db.begin().await?;
    let d = new_row(&txn, &app, commit, None).await?;
    txn.commit().await?;
    queue(ctx, d.id).await
}

/// Why a push did not deploy, on its skipped deployment.
pub const SKIPPED_REASON: &str = "No change under the watch paths.";

/// Record that a push of `commit` did not deploy `app`: a finished
/// deployment that never ran. Returns its id.
///
/// # Errors
/// Database failure.
pub async fn record_skipped(
    db: &DatabaseConnection,
    app: &apps::Model,
    commit: &str,
) -> Result<i64> {
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set(Status::Skipped.as_str().into()),
        image: Set(String::new()),
        source: Set("git".into()),
        commit_sha: Set(Some(commit.into())),
        error: Set(Some(SKIPPED_REASON.into())),
        finished_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(d.id)
}

/// A queued deployment of a component with a source of its own: its
/// image, a build tag for a Git app, or a Compose project.
async fn new_row<C: ConnectionTrait>(
    db: &C,
    app: &apps::Model,
    commit: Option<String>,
    group_deployment: Option<i64>,
) -> Result<deployments::Model> {
    let git = app.git_url.is_some();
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
        group_deployment_id: Set(group_deployment),
        ..Default::default()
    }
    .insert(db)
    .await?;
    if git {
        // The tag names the deployment, so each build is its own image.
        let mut row: deployments::ActiveModel = d.into();
        row.image = Set(app.build_tag(*row.id.as_ref()));
        d = row.update(db).await?;
    }
    Ok(d)
}

/// The order a whole App swaps in, as indexes into `items` of `(name,
/// role, depends_on)`: a component after the ones it depends on; among
/// the ready ones, what others call first and what users reach last. A
/// name no item has is ignored; a cycle falls back to role order.
#[must_use]
pub fn deploy_order(items: &[(String, Role, Vec<String>)]) -> Vec<usize> {
    let rank = |r: Role| match r {
        Role::Internal => 0u8,
        Role::Worker => 1,
        Role::Public => 2,
        Role::Job => 3,
    };
    let key = |i: usize| (rank(items[i].1), items[i].0.as_str());
    let deps: Vec<Vec<usize>> = items
        .iter()
        .enumerate()
        .map(|(i, (_, _, d))| {
            d.iter()
                .filter_map(|n| items.iter().position(|(m, _, _)| m == n))
                .filter(|j| *j != i)
                .collect()
        })
        .collect();
    let mut placed = vec![false; items.len()];
    let mut out = Vec::with_capacity(items.len());
    while out.len() < items.len() {
        let pending = || (0..items.len()).filter(|i| !placed[*i]);
        let next = pending()
            .filter(|i| deps[*i].iter().all(|d| placed[*d]))
            .min_by_key(|i| key(*i))
            .or_else(|| pending().min_by_key(|i| key(*i)))
            .expect("an unplaced item");
        placed[next] = true;
        out.push(next);
    }
    out
}

/// Sort `items` in deploy order by the component each one holds.
fn in_deploy_order<T>(items: Vec<T>, app: impl Fn(&T) -> &apps::Model) -> Vec<T> {
    let keys: Vec<(String, Role, Vec<String>)> = items
        .iter()
        .map(|t| {
            let a = app(t);
            let depends = crate::advanced::parse(a.advanced.as_deref().unwrap_or_default())
                .map(|adv| adv.depends_on)
                .unwrap_or_default();
            (
                a.name.clone().unwrap_or_else(|| a.slug.clone()),
                a.role(),
                depends,
            )
        })
        .collect();
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    deploy_order(&keys)
        .into_iter()
        .filter_map(|i| slots[i].take())
        .collect()
}

/// Queue the first deploy of `added`, services that just joined an App, in
/// deploy order, and return the deployments. The App's other services keep
/// running untouched.
///
/// # Errors
/// Database or queue failure.
pub async fn enqueue_added(ctx: &AppContext, added: Vec<apps::Model>) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    for a in in_deploy_order(added, |a| a) {
        ids.push(enqueue(ctx, a.id, None).await?);
    }
    Ok(ids)
}

/// Record a deploy of every component of an App and queue it. Returns
/// the App deploy's id and its component deployments, in swap order.
///
/// # Errors
/// Database or queue failure.
pub async fn enqueue_group(ctx: &AppContext, group_id: i64) -> Result<(i64, Vec<i64>)> {
    if groups::components(&ctx.db, group_id).await?.is_empty() {
        return Err(Error::BadRequest(
            "This App has no services yet: add one, then deploy.".into(),
        ));
    }
    let members = in_deploy_order(
        groups::components(&ctx.db, group_id)
            .await?
            .into_iter()
            // An adopted database keeps running as it is.
            .filter(|a| a.role() != Role::Job && a.adopted_container.is_none())
            .collect(),
        |a| a,
    );
    let txn = ctx.db.begin().await?;
    let gd = group_deployments::ActiveModel {
        group_id: Set(group_id),
        status: Set(Status::Queued.as_str().into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut rows = std::collections::BTreeMap::new();
    for a in members.iter().filter(|a| a.image_from.is_none()) {
        rows.insert(a.id, new_row(&txn, a, None, Some(gd.id)).await?);
    }
    for a in members.iter().filter(|a| a.image_from.is_some()) {
        let image = a
            .image_from
            .and_then(|src| rows.get(&src))
            .map(|d| d.image.clone())
            // The caller can fix it: say so, not as an internal failure.
            .ok_or_else(|| {
                Error::BadRequest(format!("{} runs the image of a missing component", a.slug))
            })?;
        let d = deployments::ActiveModel {
            app_id: Set(a.id),
            status: Set(Status::Queued.as_str().into()),
            image: Set(image),
            source: Set("dependent".into()),
            group_deployment_id: Set(Some(gd.id)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
        rows.insert(a.id, d);
    }
    txn.commit().await?;
    let ids = members
        .iter()
        .filter_map(|a| rows.get(&a.id).map(|d| d.id))
        .collect();
    DeployWorker::perform_later(
        ctx,
        DeployArgs {
            deployment_id: 0,
            group_deployment_id: Some(gd.id),
        },
    )
    .await?;
    Ok((gd.id, ids))
}

/// Run an App deploy: every image, then every job, then each component
/// in swap order. One notification for the whole App.
///
/// # Errors
/// Unknown App deploy or database failure. A failed deploy is recorded,
/// not returned.
pub async fn run_group(deps: &Deps, id: i64) -> Result<()> {
    let gd = group_deployments::Entity::find_by_id(id)
        .one(&deps.db)
        .await?
        .ok_or(Error::NotFound)?;
    if Status::parse(&gd.status).is_some_and(Status::is_finished) {
        return Ok(());
    }
    set_group(deps, id, Status::Running, None).await?;
    let rows = deployments::Entity::find()
        .filter(deployments::Column::GroupDeploymentId.eq(id))
        .find_also_related(apps::Entity)
        .all(&deps.db)
        .await?;
    let open: Vec<(deployments::Model, apps::Model)> = in_deploy_order(
        rows.into_iter()
            .filter_map(|(d, a)| Some((d, a?)))
            .filter(|(d, _)| !Status::parse(&d.status).is_some_and(Status::is_finished))
            .collect(),
        |(_, a)| a,
    );
    // Each component deploys on its own server. All are reached before the
    // first one changes, so a server that is down leaves the App as it was.
    let on = match deps
        .for_each(open.iter().map(|(_, a)| a.server_id).collect())
        .await
    {
        Ok(on) => on,
        Err(e) => {
            let msg = e.to_string();
            for (d, _) in &open {
                mark_failed(&deps.db, d.id, &msg).await?;
                deps.hub.publish(d.id, LogEvent::Status(Status::Failed));
            }
            set_group(deps, id, Status::Failed, Some(msg.clone())).await?;
            announce_group(deps, gd.group_id, id, Status::Failed, Some(msg)).await;
            return Ok(());
        }
    };
    let legs: Vec<Leg> = open
        .into_iter()
        .map(|(d, a)| Leg::new(&on[&a.server_id], d, a))
        .collect();
    let sources: Vec<i64> = legs.iter().map(|l| l.app.id).collect();
    let jobs = groups::components(&deps.db, gd.group_id)
        .await?
        .into_iter()
        .filter(|a| a.role() == Role::Job && a.image_from.is_some_and(|s| sources.contains(&s)))
        .collect();
    let failure = execute(deps, Run { legs, jobs }, false).await?;
    let status = match failure.as_deref() {
        None => Status::Succeeded,
        Some(CANCELLED) => Status::Cancelled,
        Some(_) => Status::Failed,
    };
    set_group(deps, id, status, failure.clone()).await?;
    if status != Status::Cancelled {
        announce_group(deps, gd.group_id, id, status, failure).await;
    }
    Ok(())
}

async fn set_group(deps: &Deps, id: i64, status: Status, error: Option<String>) -> Result<()> {
    group_deployments::ActiveModel {
        id: Unchanged(id),
        status: Set(status.as_str().into()),
        error: Set(error),
        finished_at: Set(status.is_finished().then(|| chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(&deps.db)
    .await?;
    Ok(())
}

/// Tell the channels how an App deploy ended. Never fails the deploy.
async fn announce_group(
    deps: &Deps,
    group_id: i64,
    id: i64,
    status: Status,
    error: Option<String>,
) {
    let Ok(Some(g)) = groups::Entity::find_by_id(group_id).one(&deps.db).await else {
        return;
    };
    let (event, word) = match status {
        Status::Succeeded => (crate::notify::Event::DeploySucceeded, "succeeded"),
        _ => (crate::notify::Event::DeployFailed, "failed"),
    };
    let m = crate::notify::Message {
        event,
        title: format!("Deploy of App {} {word}", g.slug),
        text: error.unwrap_or_default().chars().take(500).collect(),
        url: crate::notify::panel_url(&deps.settings)
            .map(|u| format!("{u}/groups/{}?deploy={id}", g.slug)),
    };
    if let Err(e) = crate::notify::send(&deps.db, &deps.key, deps.notifier.as_ref(), &m).await {
        tracing::warn!(error = %e, "could not record an App deploy notification");
    }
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
            group_deployment_id: None,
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
    let open = [Status::Queued.as_str(), Status::Running.as_str()];
    // A job run is never run again: it may have done half its work. Its
    // container goes, so it never runs beside the next one. The job's
    // next scheduled time runs as usual.
    let cut = deployments::Entity::find()
        .filter(deployments::Column::Source.is_in(RUN_SOURCES))
        .filter(deployments::Column::Status.is_in(open))
        .find_also_related(apps::Entity)
        .all(&ctx.db)
        .await?;
    if let Some(engine) = ctx.shared_store.get::<Arc<dyn Engine>>() {
        for (d, job) in &cut {
            let Some(job) = job else { continue };
            let name = job_container(&job.slug, d.id);
            if let Err(e) = engine.remove(&name).await {
                tracing::warn!(container = name, error = %e, "could not remove a cut-short run");
            }
        }
    }
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, Status::Failed.as_str().into())
        .col_expr(
            deployments::Column::Error,
            Some("the panel stopped during the run".to_string()).into(),
        )
        .col_expr(
            deployments::Column::FinishedAt,
            Some(chrono::Utc::now()).into(),
        )
        .filter(deployments::Column::Source.is_in(RUN_SOURCES))
        .filter(deployments::Column::Status.is_in(open))
        .exec(&ctx.db)
        .await?;
    // An App deploy picks up its own unfinished component rows.
    for gd in group_deployments::Entity::find()
        .filter(group_deployments::Column::Status.is_in(open))
        .all(&ctx.db)
        .await?
    {
        DeployWorker::perform_later(
            ctx,
            DeployArgs {
                deployment_id: 0,
                group_deployment_id: Some(gd.id),
            },
        )
        .await?;
    }
    let ids: Vec<i64> = deployments::Entity::find()
        .filter(deployments::Column::GroupDeploymentId.is_null())
        .filter(deployments::Column::Status.is_in(open))
        .order_by_asc(deployments::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|d| d.id)
        .collect();
    for &id in &ids {
        DeployWorker::perform_later(
            ctx,
            DeployArgs {
                deployment_id: id,
                group_deployment_id: None,
            },
        )
        .await?;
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
    let deps = &match deps.for_app(&app).await {
        Ok(d) => d,
        Err(e) => {
            // Recorded like any failed deploy, so nobody waits on it.
            let _ = log(deps, id, &format!("error: {e}")).await;
            mark_failed(&deps.db, id, &e.to_string()).await?;
            deps.hub.publish(id, LogEvent::Status(Status::Failed));
            announce(deps, &app, id, Status::Failed).await;
            return Ok(());
        }
    };
    if app.role() == Role::Job {
        return run_alone(deps, d, app).await;
    }
    let run = plan_component(deps, d, app).await?;
    execute(deps, run, true).await.map(|_| ())
}

/// How long a job may run before it is killed and the deploy fails.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(600);

/// Where a run of a job on its own comes from: its schedule, or the panel.
pub const RUN_SOURCES: [&str; 2] = ["schedule", "manual"];

/// Record a run of job `job_id`, from `source`, with the image its source
/// component serves now. While the job is still going, as an earlier run
/// or in a deploy of its source, the run is recorded as skipped and `None`
/// comes back.
///
/// # Errors
/// Not a job, its source not deployed yet, Docker or database failure.
pub async fn record_run(deps: &Deps, job_id: i64, source: &str) -> Result<Option<i64>> {
    let db = &deps.db;
    let job = apps::Entity::find_by_id(job_id)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let src = job
        .image_from
        .filter(|_| job.role() == Role::Job)
        .ok_or_else(|| Error::BadRequest(format!("{} is not a job.", job.slug)))?;
    let from = apps::Entity::find_by_id(src)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    let live = match from.current_deployment_id {
        Some(id) => deployments::Entity::find_by_id(id).one(db).await?,
        None => None,
    };
    let Some(live) = live else {
        return Err(Error::BadRequest(format!(
            "Deploy {} first: {} runs its image.",
            from.slug, job.slug
        )));
    };
    // A deploy-time run of the job has no row of its own: a running
    // container is the sign. A wedged Docker must not stall the tick.
    // On the job's server; reaching it counts against the same wait.
    let check = async { running_container(&deps.for_app(&job).await?, &job.slug).await };
    let busy = match tokio::time::timeout(DOCKER_TIMEOUT, check).await {
        Ok(Ok(busy)) => busy,
        Ok(Err(e)) => return failed_run(deps, &job, &live.image, source, &e.to_string()).await,
        Err(_) => {
            let why = format!("Docker did not answer in {}s", DOCKER_TIMEOUT.as_secs());
            return failed_run(deps, &job, &live.image, source, &why).await;
        }
    };
    // Two starts in the same instant: the one that loses the write gets
    // SQLite's busy error. Once more, and it sees the winner's run.
    match insert_run(db, &job, &live.image, source, busy.as_deref()).await {
        Err(e) => {
            tracing::debug!(job = job.slug, error = %e, "recording the run again");
            insert_run(db, &job, &live.image, source, busy.as_deref()).await
        }
        ok => ok,
    }
}

/// How long the checks before a run may wait on Docker.
pub const DOCKER_TIMEOUT: Duration = Duration::from_secs(10);

/// A container of job `slug` that is still running, if any. Exited ones
/// left behind do not count.
async fn running_container(deps: &Deps, slug: &str) -> Result<Option<String>> {
    for name in deps.engine.containers_for_app(slug).await? {
        if deps.engine.is_running(&name).await? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Record a run that could not start as failed, and tell the channels.
async fn failed_run(
    deps: &Deps,
    job: &apps::Model,
    image: &str,
    source: &str,
    why: &str,
) -> Result<Option<i64>> {
    let row = deployments::ActiveModel {
        app_id: Set(job.id),
        status: Set(Status::Failed.as_str().into()),
        image: Set(image.into()),
        source: Set(source.into()),
        error: Set(Some(format!("could not start: {why}"))),
        finished_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .insert(&deps.db)
    .await?;
    announce_run_failure(deps, job, row.id, why).await;
    Ok(None)
}

/// Tell the channels a job's run failed. Never fails the run.
async fn announce_run_failure(deps: &Deps, job: &apps::Model, id: i64, why: &str) {
    let m = crate::notify::Message {
        event: crate::notify::Event::JobFailed,
        title: format!("Run #{id} of job {} failed", job.slug),
        text: why.chars().take(500).collect(),
        url: crate::notify::panel_url(&deps.settings).map(|u| format!("{u}/deployments/{id}")),
    };
    if let Err(e) = crate::notify::send(&deps.db, &deps.key, deps.notifier.as_ref(), &m).await {
        tracing::warn!(error = %e, "could not record a job notification");
    }
}

/// Check for a run still going and record this one, together, so two
/// starts never both see none.
async fn insert_run(
    db: &DatabaseConnection,
    job: &apps::Model,
    image: &str,
    source: &str,
    busy: Option<&str>,
) -> Result<Option<i64>> {
    let txn = db.begin().await?;
    let going = deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(job.id))
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .one(&txn)
        .await?;
    let skipped = match (going, busy) {
        (Some(g), _) => Some(format!("skipped: run #{} is still going", g.id)),
        (None, Some(name)) => Some(format!("skipped: {name} is still running")),
        (None, None) => None,
    };
    let status = if skipped.is_some() {
        Status::Skipped
    } else {
        Status::Queued
    };
    let row = deployments::ActiveModel {
        app_id: Set(job.id),
        status: Set(status.as_str().into()),
        image: Set(image.into()),
        source: Set(source.into()),
        finished_at: Set(skipped.as_ref().map(|_| chrono::Utc::now().into())),
        error: Set(skipped),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok((status == Status::Queued).then_some(row.id))
}

/// The container of job `slug`'s run inside deployment or run `id`.
#[must_use]
pub fn job_container(slug: &str, id: i64) -> String {
    format!("roolify-{slug}-job-{id}")
}

/// A run of a job on its own: one container to the end, with the image
/// recorded on the run and the App's variables. A failure reaches the
/// channels; a success says nothing.
async fn run_alone(deps: &Deps, d: deployments::Model, job: apps::Model) -> Result<()> {
    let short = job.name.clone().unwrap_or_else(|| job.slug.clone());
    let mut leg = Leg::new(deps, d, job.clone());
    begin(deps, &mut leg).await?;
    let outcome = match run_job(&mut leg, &job, &short).await {
        Ok(0) => Ok(()),
        Ok(code) => Err(format!("job {short} exited {code}")),
        Err(e) => Err(format!("job {short}: {e}")),
    };
    let failure = outcome.as_ref().err().cloned();
    finish(&mut leg, outcome, false).await?;
    if let Some(e) = failure {
        announce_run_failure(deps, &job, leg.d.id, &e).await;
    }
    Ok(())
}

/// One deployment on its way through a run.
struct Leg {
    /// Aimed at the server its component runs on.
    deps: Deps,
    d: deployments::Model,
    app: apps::Model,
    name: String,
    at: Step,
    stopped: Vec<String>,
    begun: bool,
}

impl Leg {
    fn new(deps: &Deps, d: deployments::Model, app: apps::Model) -> Self {
        Self {
            deps: deps.clone(),
            name: format!("roolify-{}-{}", app.slug, d.id),
            at: Step::for_source(&d.source)[0],
            stopped: Vec::new(),
            begun: false,
            d,
            app,
        }
    }

    fn short(&self) -> String {
        self.app
            .name
            .clone()
            .unwrap_or_else(|| self.app.slug.clone())
    }
}

/// The deployments one run swaps, in order, and the jobs that run after
/// every image is ready and before the first swap.
struct Run {
    legs: Vec<Leg>,
    jobs: Vec<apps::Model>,
}

/// A component's run: it, then the components that run its image. The
/// jobs that use its image run before it swaps. A rollback, a Compose
/// app or a dependent runs alone.
async fn plan_component(deps: &Deps, d: deployments::Model, app: apps::Model) -> Result<Run> {
    let alone = matches!(d.source.as_str(), "rollback" | "compose" | "dependent");
    let users = if alone {
        Vec::new()
    } else {
        apps::Entity::find()
            .filter(apps::Column::ImageFrom.eq(app.id))
            .order_by_asc(apps::Column::Name)
            .all(&deps.db)
            .await?
    };
    let (jobs, dependents): (Vec<_>, Vec<_>) =
        users.into_iter().partition(|a| a.role() == Role::Job);
    // They run its image, so they are on its server.
    let mut legs = vec![Leg::new(deps, d.clone(), app)];
    for dep in dependents {
        legs.push(Leg::new(
            deps,
            dependent_row(deps, &dep, &d.image, None).await?,
            dep,
        ));
    }
    Ok(Run { legs, jobs })
}

/// The queued deployment of `dep` with `image`, made once: a run that
/// restarts after a crash finds the row it made before.
async fn dependent_row(
    deps: &Deps,
    dep: &apps::Model,
    image: &str,
    group_deployment: Option<i64>,
) -> Result<deployments::Model> {
    let open = deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(dep.id))
        .filter(deployments::Column::Image.eq(image))
        .filter(deployments::Column::Source.eq("dependent"))
        .filter(deployments::Column::GroupDeploymentId.eq(group_deployment))
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .one(&deps.db)
        .await?;
    if let Some(row) = open {
        return Ok(row);
    }
    Ok(deployments::ActiveModel {
        app_id: Set(dep.id),
        status: Set(Status::Queued.as_str().into()),
        image: Set(image.into()),
        source: Set("dependent".into()),
        group_deployment_id: Set(group_deployment),
        ..Default::default()
    }
    .insert(&deps.db)
    .await?)
}

/// Walk a run, see [`walk`]. A run that ends in an error, not a recorded
/// failure, still marks the Git commits it had not finished failed: never
/// left pending. One that finished keeps its own outcome.
async fn execute(deps: &Deps, run: Run, announce_each: bool) -> Result<Option<String>> {
    let git: Vec<(apps::Model, i64)> = run
        .legs
        .iter()
        .filter(|l| l.d.source == "git")
        .map(|l| (l.app.clone(), l.d.id))
        .collect();
    // No start, stop or restart of these components while the deploy
    // stops, starts and switches their containers; it waits for one under way.
    let ids: Vec<i64> = run.legs.iter().map(|l| l.app.id).collect();
    let held = crate::runtime::hold(&ids).await;
    let out = walk(deps, run, announce_each).await;
    drop(held);
    if out.is_err() {
        for (app, id) in &git {
            report_end(deps, app, *id, Some(Status::Failed)).await;
        }
    }
    out
}

/// Get every image, run the jobs, then swap each deployment in order. The
/// first failure fails its deployment and skips the rest, so nothing
/// after it switches.
async fn walk(deps: &Deps, run: Run, announce_each: bool) -> Result<Option<String>> {
    let Run { mut legs, jobs } = run;
    let mut failed: Option<(usize, String)> = None;
    let mut done = vec![false; legs.len()];

    for (i, leg) in legs.iter_mut().enumerate() {
        if leg.d.source == "dependent" {
            continue;
        }
        if !begin(deps, leg).await? {
            failed = Some((i, CANCELLED.into()));
            break;
        }
        if leg.d.source == "compose" {
            continue;
        }
        if let Err(e) = prepare(&leg.deps, &leg.app, &leg.d, &mut leg.at).await {
            failed = Some((i, e.to_string()));
            break;
        }
    }
    if failed.is_none() {
        if let Err((i, e)) = run_jobs(&mut legs, &jobs).await {
            failed = Some((i, e));
        }
    }
    if failed.is_none() {
        for (i, leg) in legs.iter_mut().enumerate() {
            // A deploy cancelled once its image was ready never swaps.
            let go = if leg.begun {
                !is_cancelled(deps, leg.d.id).await
            } else {
                begin(deps, leg).await?
            };
            if !go {
                failed = Some((i, CANCELLED.into()));
                break;
            }
            let swapped = if leg.d.source == "compose" {
                compose_steps(&leg.deps, &leg.app, &leg.d, &mut leg.at).await
            } else {
                swap(
                    &leg.deps,
                    &leg.app,
                    &leg.d,
                    &leg.name,
                    &mut leg.at,
                    &mut leg.stopped,
                )
                .await
            };
            match swapped {
                Ok(()) => {
                    finish(leg, Ok(()), announce_each).await?;
                    done[i] = true;
                }
                Err(e) => {
                    failed = Some((i, e.to_string()));
                    break;
                }
            }
        }
    }
    for leg in &legs {
        let _ = tokio::fs::remove_dir_all(work_dir(deps, leg.d.id)).await;
    }
    let Some((i, msg)) = failed else {
        report_ends(deps, &legs).await;
        return Ok(None);
    };
    let ended = finish(&mut legs[i], Err(msg.clone()), announce_each).await?;
    let (why, status) = if ended == Status::Cancelled {
        (
            format!("skipped: {} was cancelled", legs[i].short()),
            Status::Cancelled,
        )
    } else {
        (
            format!("skipped: {} failed", legs[i].short()),
            Status::Failed,
        )
    };
    // Every other unfinished deployment of the run ends here too: one that
    // was only prepared, or a dependent still queued, never swaps.
    for (_, leg) in legs
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != i && !done[*j])
    {
        end_open(&deps.db, leg.d.id, status, &why).await?;
        deps.hub.publish(leg.d.id, LogEvent::Status(status));
    }
    report_ends(deps, &legs).await;
    // The App deploy's own status follows: a cancel is no failure.
    Ok(Some(if ended == Status::Cancelled {
        CANCELLED.into()
    } else {
        msg
    }))
}

/// Post how each Git build of a run ended to its commit.
async fn report_ends(deps: &Deps, legs: &[Leg]) {
    for leg in legs.iter().filter(|l| l.d.source == "git") {
        report_end(deps, &leg.app, leg.d.id, None).await;
    }
}

/// Post deployment `id`'s outcome to the commit its clone resolved;
/// `unfinished` stands in while the row is still queued or running.
/// Nothing before the clone.
async fn report_end(deps: &Deps, app: &apps::Model, id: i64, unfinished: Option<Status>) {
    let Ok(Some(d)) = deployments::Entity::find_by_id(id).one(&deps.db).await else {
        return;
    };
    let status = match Status::parse(&d.status) {
        Some(s) if s.is_finished() => Some(s),
        s => unfinished.or(s),
    };
    if let (Some(sha), Some(status)) = (&d.commit_sha, status) {
        report(deps, app, id, sha, status).await;
    }
}

/// Post a commit status for deployment `id` of `app` when its repo is on
/// GitHub and a token is saved. A failure is logged, never raised.
async fn report(deps: &Deps, app: &apps::Model, id: i64, sha: &str, status: Status) {
    let Some(repo) = app.git_url.as_deref().and_then(crate::github::repo_of) else {
        return;
    };
    let (state, description) = match status {
        Status::Succeeded => ("success", "Deployed"),
        Status::Failed => ("failure", "Deploy failed"),
        Status::Cancelled => ("error", "Deploy cancelled"),
        _ => ("pending", "Deploying"),
    };
    let posted = async {
        let Some(token) = crate::github::token(&deps.db, &deps.key).await? else {
            return Ok(());
        };
        let s = crate::github::Status {
            repo: &repo,
            sha,
            state,
            context: format!("roolify/{}", app.slug),
            description,
            target_url: crate::notify::panel_url(&deps.settings)
                .map(|u| format!("{u}/deployments/{id}")),
        };
        crate::github::post(&deps.settings.github_api, &token, &s).await
    }
    .await;
    if let Err(e) = posted {
        tracing::warn!(error = %e, deployment = id, "could not post a GitHub commit status");
        let _ = log(
            deps,
            id,
            &format!("could not post the GitHub commit status ({state}): {e}"),
        )
        .await;
    }
}

/// Run every job with its source's new image. A failure belongs to the
/// source's deployment, by index.
async fn run_jobs(
    legs: &mut [Leg],
    jobs: &[apps::Model],
) -> std::result::Result<(), (usize, String)> {
    for job in jobs {
        let Some(i) = legs.iter().position(|l| Some(l.app.id) == job.image_from) else {
            continue;
        };
        let short = job.name.clone().unwrap_or_else(|| job.slug.clone());
        let ran = run_job(&mut legs[i], job, &short).await;
        match ran {
            Ok(0) => {}
            Ok(code) => return Err((i, format!("job {short} exited {code}"))),
            Err(e) => return Err((i, format!("job {short}: {e}"))),
        }
    }
    Ok(())
}

async fn run_job(leg: &mut Leg, job: &apps::Model, short: &str) -> Result<i64> {
    let deps = &leg.deps;
    let id = leg.d.id;
    leg.at = Step::Job;
    step(deps, id, Step::Job, &format!("job {short}")).await?;
    let app_net = groups::network(job.group_id.unwrap_or_default());
    bounded(deps.engine.ensure_network(NETWORK)).await?;
    bounded(deps.engine.ensure_network(&app_net)).await?;
    let env = env(deps, job, Some(id)).await?;
    let vars: BTreeMap<String, String> = env.iter().cloned().collect();
    let spec = ContainerSpec {
        name: job_container(&job.slug, id),
        image: leg.d.image.clone(),
        env,
        labels: [
            ("roolify.app".to_string(), job.slug.clone()),
            ("roolify.deployment".to_string(), id.to_string()),
        ]
        .into(),
        network: NETWORK.into(),
        extra_networks: vec![(app_net, Vec::new())],
        cmd: command(job, &vars)?,
        one_shot: true,
        advanced: {
            let (nano_cpus, mem_limit) = limits(job);
            Advanced {
                nano_cpus,
                mem_limit,
                ..Advanced::default()
            }
        },
        ..ContainerSpec::default()
    };
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let code = deps
        .engine
        .run_job(&spec, JOB_TIMEOUT, &move |l| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(l);
        })
        .await;
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    for l in lines {
        log(deps, id, &l).await?;
    }
    code
}

/// Mark a deployment running; false when it was cancelled meanwhile.
async fn begin(deps: &Deps, leg: &mut Leg) -> Result<bool> {
    let open = [Status::Queued.as_str(), Status::Running.as_str()];
    let changed = deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, Status::Running.as_str().into())
        .col_expr(
            deployments::Column::UpdatedAt,
            Some(chrono::Utc::now()).into(),
        )
        .filter(deployments::Column::Id.eq(leg.d.id))
        .filter(deployments::Column::Status.is_in(open))
        .exec(&deps.db)
        .await?
        .rows_affected;
    if changed == 0 {
        return Ok(false);
    }
    deps.hub
        .publish(leg.d.id, LogEvent::Status(Status::Running));
    leg.begun = true;
    Ok(true)
}

/// Why a cancelled deploy stopped, on its row and its run's.
pub const CANCELLED: &str = "Cancelled.";

/// How often a running build checks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_secs(1);

/// Whether deployment `id` was cancelled.
async fn is_cancelled(deps: &Deps, id: i64) -> bool {
    deployments::Entity::find_by_id(id)
        .one(&deps.db)
        .await
        .ok()
        .flatten()
        .is_some_and(|d| d.status == Status::Cancelled.as_str())
}

/// Run `work` until it ends or deployment `id` is cancelled. A cancel
/// drops it, which kills the git and docker processes it started
/// (`kill_on_drop`); a build on another Docker stops with its client.
async fn stoppable<T>(
    deps: &Deps,
    id: i64,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    // ponytail: polls the row once a second, which also reaches a cancel
    // made by another panel process; a channel if builds ever need it faster.
    let cancelled = async {
        loop {
            tokio::time::sleep(CANCEL_POLL).await;
            if is_cancelled(deps, id).await {
                return;
            }
        }
    };
    tokio::select! {
        out = work => out,
        () = cancelled => Err(Error::string(CANCELLED)),
    }
}

/// Cancel deployment `id` if [`deployments::Model::cancellable`]: a
/// queued one never runs, a running clone or build stops within
/// [`CANCEL_POLL`]. Returns whether it was cancelled.
///
/// # Errors
/// Unknown deployment or database failure.
pub async fn cancel(db: &DatabaseConnection, hub: &LogHub, id: i64) -> Result<bool> {
    let d = deployments::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(Error::NotFound)?;
    if !d.cancellable() {
        return Ok(false);
    }
    // Only if it has not moved on since it was read.
    let step = match &d.step {
        Some(s) => deployments::Column::Step.eq(s.as_str()),
        None => deployments::Column::Step.is_null(),
    };
    let changed = deployments::Entity::update_many()
        .col_expr(
            deployments::Column::Status,
            Status::Cancelled.as_str().into(),
        )
        .col_expr(
            deployments::Column::Error,
            Some(CANCELLED.to_string()).into(),
        )
        .col_expr(
            deployments::Column::FinishedAt,
            Some(chrono::Utc::now()).into(),
        )
        .filter(deployments::Column::Id.eq(id))
        .filter(deployments::Column::Status.eq(d.status.as_str()))
        .filter(step)
        .exec(db)
        .await?
        .rows_affected;
    if changed == 0 {
        return Ok(false);
    }
    if let Some(seq) = deployment_logs::append(db, id, "==> cancelled").await? {
        hub.publish(
            id,
            LogEvent::Line {
                seq,
                text: "==> cancelled".into(),
            },
        );
    }
    hub.publish(id, LogEvent::Status(Status::Cancelled));
    Ok(true)
}

/// Record how a deployment ended, and return it. A failure starts again
/// what it stopped and removes what it started; so does a cancel, which
/// is announced to nobody.
async fn finish(
    leg: &mut Leg,
    outcome: std::result::Result<(), String>,
    announce_it: bool,
) -> Result<Status> {
    let deps = &leg.deps;
    let id = leg.d.id;
    let status = match outcome {
        Ok(()) => {
            set(deps, id, |r| {
                r.status = Set(Status::Succeeded.as_str().into());
                r.finished_at = Set(Some(chrono::Utc::now().into()));
                // A cancel that came too late leaves no "Cancelled." behind.
                r.error = Set(None);
            })
            .await?;
            Status::Succeeded
        }
        Err(e) => {
            // The old version was only stopped: bring it back first.
            for old in &leg.stopped {
                match crate::runtime::patient(old, deps.engine.start(old)).await {
                    Ok(()) => log(deps, id, &format!("started {old} again")).await?,
                    Err(e) => log(deps, id, &format!("could not start {old}: {e}")).await?,
                }
            }
            fail(deps, id, &leg.app, &leg.name, leg.at, &e).await?;
            if is_cancelled(deps, id).await {
                Status::Cancelled
            } else {
                Status::Failed
            }
        }
    };
    deps.hub.publish(id, LogEvent::Status(status));
    if announce_it && status != Status::Cancelled {
        announce(deps, &leg.app, id, status).await;
    }
    Ok(status)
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
        if let Err(e) = deps.sync_proxy(&deps.db).await {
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
        if let Err(e) = bounded(deps.engine.remove(name)).await {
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
    end_open(db, id, Status::Failed, msg).await
}

/// End a deployment with `status` and `msg` unless it already finished.
async fn end_open(db: &DatabaseConnection, id: i64, status: Status, msg: &str) -> Result<()> {
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, status.as_str().into())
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

/// A Docker call a deploy makes while it holds its components' locks,
/// given up after [`ENGINE_SLACK`](crate::runtime::ENGINE_SLACK) so a hung
/// Docker fails the deploy instead of keeping the component locked. Never
/// a start: see [`crate::runtime::patient`].
async fn bounded<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    crate::runtime::within(crate::runtime::ENGINE_SLACK, f).await
}

/// Stop `name` gracefully, given up once its grace period and
/// [`ENGINE_SLACK`](crate::runtime::ENGINE_SLACK) passed. A stop that lands
/// late only stops the old version, which the deploy does anyway.
async fn stop(deps: &Deps, name: &str, grace: Duration) -> Result<()> {
    crate::runtime::within(
        grace + crate::runtime::ENGINE_SLACK,
        deps.engine.stop_graceful(name, grace),
    )
    .await
}

/// Get the deployment's image: build it, pull it, or (rollback) reuse it.
async fn prepare(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    at: &mut Step,
) -> Result<()> {
    match d.source.as_str() {
        "git" => stoppable(deps, d.id, build(deps, app, d, at)).await,
        // An open database port runs only what the registry has under the
        // official name, so even a rollback pulls it again.
        "rollback" if app.public_port.is_none() => Ok(()),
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
    bounded(deps.engine.ensure_network(NETWORK)).await?;
    let app_net = groups::network(app.group_id.unwrap_or_default());
    bounded(deps.engine.ensure_network(&app_net)).await?;
    let volumes = crate::models::app_volumes::for_app(&deps.db, app.id).await?;
    let env = env(deps, app, Some(id)).await?;
    let vars: BTreeMap<String, String> = env.iter().cloned().collect();
    let mut advanced = resolved_advanced(app, &vars)?;
    // A database's public port is checked again on every deploy: a
    // password weakened after it was opened keeps it closed.
    // When it stays closed, the old container (which may hold it) is
    // removed, never stopped: a failed deploy must not start it again.
    let mut image = d.image.clone();
    let public = match crate::models::databases::public_port(app, &d.image, &vars) {
        Ok(Some(p)) => pinned(deps, app, &d.image).await?.map(|at| Some((p, at))),
        other => other.map(|_| None),
    };
    let closing = match public {
        Ok(Some((p, at))) => {
            log(deps, id, &format!("public port {} open", p.host)).await?;
            advanced.ports.push(p);
            // By ID: a build that takes the name later changes nothing.
            image = at;
            false
        }
        Ok(None) => false,
        Err(why) => {
            log(deps, id, &format!("public port stays closed: {why}")).await?;
            true
        }
    };
    let files = write_files(deps, app, &vars).await?;
    let short = app.name.clone().unwrap_or_else(|| app.slug.clone());
    let names: Vec<String> = std::iter::once(short)
        .chain(advanced.aliases.iter().cloned())
        .collect();
    let grace = Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    let service = deps.server.as_ref().is_some_and(|s| s.swarm)
        && crate::swarm::container_reason(
            app,
            crate::swarm::built_here(&d.image),
            !volumes.is_empty() || !files.is_empty(),
            &advanced,
        )
        .is_none();
    // A published host port, like a volume, cannot be held by two
    // containers at once.
    if !service && app.stops_first(!volumes.is_empty() || !advanced.ports.is_empty()) {
        // Two containers must never write the same volume: stop the old
        // version first, at the cost of a few seconds of downtime. It is
        // only stopped: a failed deploy starts it again, cleanup removes it.
        for old in bounded(deps.engine.containers_for_app(&app.slug)).await? {
            if old != name {
                // A stop given up on may still land: nothing would start
                // the old version again then.
                stop(deps, &old, grace).await.map_err(|e| {
                    Error::string(&format!(
                        "could not stop {old}: {e}. It may still stop later: \
                         start the component from its Logs tab if it does"
                    ))
                })?;
                if closing {
                    bounded(deps.engine.remove(&old)).await?;
                    log(deps, id, &format!("removed {old}: its public port closes")).await?;
                } else {
                    log(deps, id, &format!("stopped {old} before starting")).await?;
                    stopped.push(old);
                }
            }
        }
    }
    let spec = ContainerSpec {
        name: name.to_string(),
        image,
        env,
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
            .chain(advanced.host_files.iter().cloned())
            .chain(files)
            .collect(),
        aliases: vec![app.slug.clone()],
        // It joins its App under its name before it starts, so it can
        // reach its siblings while it boots. Docker cannot add a name to a
        // container already on a network, so the name comes now: during
        // the check, siblings may reach the old or the new container.
        extra_networks: vec![(app_net.clone(), names.clone())],
        cmd: command(app, &vars)?,
        advanced: advanced.clone(),
        ..ContainerSpec::default()
    };
    if service {
        let spec = ContainerSpec {
            name: app.slug.clone(),
            ..spec
        };
        return service_swap(deps, app, d, &spec, at).await;
    }
    if deps.server.as_ref().is_some_and(|s| s.swarm) {
        // It may have run as a service before: its name must not answer
        // from two versions at once.
        bounded(deps.engine.remove_service(&app.slug)).await?;
    }
    // Under the lock: a start given up on could land after the next deploy.
    crate::runtime::patient(name, deps.engine.run(&spec)).await?;
    set(deps, id, |r| r.container_name = Set(Some(name.to_string()))).await?;

    *at = Step::Health;
    step(deps, id, Step::Health, "health").await?;
    match (&advanced.healthcheck, app.role()) {
        (Some(h), _) => docker_health(deps, name, h).await?,
        (None, Role::Worker | Role::Job) => worker_check(deps, name).await?,
        // Nothing to probe: staying up is the check.
        (None, _) if app.port == 0 => worker_check(deps, name).await?,
        (None, Role::Public | Role::Internal) => health(deps, app, name).await?,
    }

    *at = Step::Switch;
    step(deps, id, Step::Switch, "switch").await?;
    // Caddy gets the new config before the switch is committed: if it
    // refuses, the database still points at the old version.
    switch(deps, app, id).await?;

    // The new version is live from here on: cleanup problems are logged,
    // never a failed deploy.
    *at = Step::Cleanup;
    step(deps, id, Step::Cleanup, "cleanup").await?;
    let old = match bounded(deps.engine.containers_for_app(&app.slug)).await {
        Ok(names) => names,
        Err(e) => {
            log(deps, id, &format!("could not list old containers: {e}")).await?;
            Vec::new()
        }
    };
    for old in old.into_iter().filter(|o| o != name) {
        // SIGTERM first: the old version finishes what it holds.
        if let Err(e) = stop(deps, &old, grace).await {
            log(deps, id, &format!("could not stop {old}: {e}")).await?;
        }
        match bounded(deps.engine.remove(&old)).await {
            Ok(()) => log(deps, id, &format!("removed {old}")).await?,
            Err(e) => log(deps, id, &format!("could not remove {old}: {e}")).await?,
        }
    }
    if matches!(d.source.as_str(), "git" | "rollback") {
        prune(deps, app, d).await?;
    }
    Ok(())
}

/// A component on a Swarm manager: create or update its service, wait
/// until every replica of this deploy runs, switch, then remove the
/// containers it ran as before. When that fails, a service this deploy
/// created goes; an older one goes back to its previous version, unless
/// Swarm already took it back.
async fn service_swap(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    spec: &ContainerSpec,
    at: &mut Step,
) -> Result<()> {
    let id = d.id;
    let name = &spec.name;
    let replicas = u32::try_from(app.replicas).unwrap_or(1).max(1);
    let grace = u64::try_from(app.grace_secs).unwrap_or(30);
    let spec = ContainerSpec {
        stop_grace_secs: Some(grace),
        ..spec.clone()
    };
    // The deployment id: every deploy replaces the tasks, even of the
    // same tag, and only this deploy's tasks count as ready.
    let generation = u64::try_from(id).unwrap_or_default();
    let login = crate::registry::login_for(&deps.db, &deps.key, &d.image).await?;
    // Swarm starts its tasks: never given up on, like a start.
    let created = crate::runtime::patient(
        name,
        deps.engine
            .run_service(&spec, replicas, generation, login.as_ref()),
    )
    .await?;
    log(
        deps,
        id,
        &format!("Swarm service {name}, {replicas} replicas"),
    )
    .await?;
    set(deps, id, |r| r.container_name = Set(Some(name.clone()))).await?;
    let mut swarm_went_back = false;
    let live = async {
        *at = Step::Health;
        step(deps, id, Step::Health, "health").await?;
        if let Some(why) = service_ready(deps, name, generation, replicas).await? {
            swarm_went_back = true;
            return Err(Error::string(&format!(
                "Swarm stopped the update and went back to the previous version: {why}"
            )));
        }
        *at = Step::Switch;
        step(deps, id, Step::Switch, "switch").await?;
        switch(deps, app, id).await
    }
    .await;
    if let Err(e) = live {
        let undone = if created {
            bounded(deps.engine.remove_service(name)).await
        } else if swarm_went_back {
            Ok(())
        } else {
            bounded(deps.engine.undo_service(name)).await
        };
        if let Err(u) = undone {
            log(deps, id, &format!("could not put the service back: {u}")).await?;
        }
        return Err(e);
    }
    *at = Step::Cleanup;
    step(deps, id, Step::Cleanup, "cleanup").await?;
    // Containers from before the component ran as a service. Its tasks
    // carry no roolify.app label, so they are not listed.
    let grace = Duration::from_secs(grace);
    for old in bounded(deps.engine.containers_for_app(&app.slug))
        .await
        .unwrap_or_default()
    {
        if let Err(e) = stop(deps, &old, grace).await {
            log(deps, id, &format!("could not stop {old}: {e}")).await?;
        }
        match bounded(deps.engine.remove(&old)).await {
            Ok(()) => log(deps, id, &format!("removed {old}")).await?,
            Err(e) => log(deps, id, &format!("could not remove {old}: {e}")).await?,
        }
    }
    Ok(())
}

/// Wait until Swarm finished the update and `replicas` tasks of
/// `generation` run (healthy, when the image has a healthcheck: Swarm
/// counts a task as running only then). `Some(why)` when Swarm gave up on
/// the update and rolls back by itself.
async fn service_ready(
    deps: &Deps,
    name: &str,
    generation: u64,
    replicas: u32,
) -> Result<Option<String>> {
    let timeout = deps.settings.health_timeout_secs;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        let s = bounded(deps.engine.service_state(name, generation)).await?;
        if s.failed.is_some() {
            return Ok(s.failed);
        }
        // A node that refuses a replica fails the deploy, even when Swarm
        // could place it on another one.
        if let Some(why) = s.rejected {
            return Err(Error::string(&format!("a node rejected a replica: {why}")));
        }
        if s.settled && s.running >= replicas {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            let waiting = s.waiting.map(|w| format!(" ({w})")).unwrap_or_default();
            return Err(Error::string(&format!(
                "health check failed: {} of {replicas} replicas running after {timeout}s{waiting}",
                s.running
            )));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// How often a pull checks that Docker still reports progress.
const PULL_POLL: Duration = Duration::from_millis(500);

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
    let heard = Arc::new(Mutex::new(Instant::now()));
    let last = heard.clone();
    let on_line = move |l| {
        *last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(l);
    };
    let work = deps.engine.pull(&d.image, login.as_ref(), &on_line);
    // A pull may take long, but not long without progress: a stalled
    // registry must not keep the component locked.
    // 0 would fail every pull before Docker's first line: 1 s is the least.
    let idle = Duration::from_secs(deps.settings.pull_idle_secs.max(1));
    tokio::pin!(work);
    let pulled = loop {
        tokio::select! {
            r = &mut work => break r,
            () = tokio::time::sleep(PULL_POLL) => {
                let quiet = heard
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .elapsed();
                if quiet >= idle {
                    break Err(Error::string(&format!(
                        "the pull made no progress for {}s",
                        idle.as_secs()
                    )));
                }
            }
        }
    };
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
    let opts = Arc::new(
        app.build_options(&deps.key)
            .map_err(|e| Error::string(&e))?,
    );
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
    report(deps, app, id, &sha, Status::Running).await;

    *at = Step::Build;
    step(
        deps,
        id,
        Step::Build,
        &format!("build {} from {sha}", d.image),
    )
    .await?;
    // Where to build was fixed with the tag when the deploy was queued.
    if d.image.starts_with(&format!("roolify/{}:", app.slug)) {
        let builder = deps.builder.clone();
        return streamed(deps, id, |on| {
            let (image, slug) = (d.image.clone(), app.slug.clone());
            async move {
                let on = |l: String| on(opts.redact(&l));
                // The error is the build's last line: masked like the log.
                builder
                    .build(&work, &image, &slug, &opts, &on)
                    .await
                    .map_err(|e| Error::string(&opts.redact(&e.to_string())))
            }
        })
        .await;
    }
    // On a build server: build there, push to the registry, and the
    // server the component runs on pulls it like any image.
    let server_id = app.build_server_id.ok_or_else(|| {
        Error::string("the build server was removed after this deploy was queued: deploy again")
    })?;
    let server = crate::models::servers::Entity::find_by_id(server_id)
        .one(&deps.db)
        .await?
        .ok_or_else(|| Error::string("the build server is gone"))?;
    let login = crate::registry::login_for(&deps.db, &deps.key, &d.image)
        .await?
        .ok_or_else(|| {
            Error::string(&format!(
                "no login for {}: save one in Settings > Registries",
                crate::registry::host_of(&d.image)
            ))
        })?;
    log(deps, id, &format!("on build server {}", server.name)).await?;
    let builder = crate::servers::remote(deps, &server)
        .await
        .map_err(|e| {
            Error::string(&format!(
                "could not reach build server {}: {e}",
                server.name
            ))
        })?
        .builder;
    let remote = builder.clone();
    streamed(deps, id, |on| {
        let (image, slug) = (d.image.clone(), app.slug.clone());
        async move {
            let on = |l: String| on(opts.redact(&l));
            remote
                .build(&work, &image, &slug, &opts, &on)
                .await
                .map_err(|e| Error::string(&opts.redact(&e.to_string())))
        }
    })
    .await?;
    log(
        deps,
        id,
        &format!("==> push {} as {}", d.image, login.username),
    )
    .await?;
    streamed(deps, id, |on| {
        let image = d.image.clone();
        async move { builder.push(&image, &login, &*on).await }
    })
    .await?;
    pull(deps, d, at).await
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
    // Components that run this image keep theirs, even when they lag.
    for user in apps::Entity::find()
        .filter(apps::Column::ImageFrom.eq(app.id))
        .find_also_related(deployments::Entity)
        .all(&deps.db)
        .await?
    {
        if let (u, Some(dep)) = user {
            if Some(dep.id) == u.current_deployment_id && !keep.contains(&dep.image) {
                keep.push(dep.image);
            }
        }
    }
    // The prefix this deploy's image was built under, whatever the
    // component says now: the tag ends in the deployment id.
    let prefix = d.image.trim_end_matches(|c: char| c.is_ascii_digit());
    match deps.builder.prune(prefix, &keep).await {
        Ok(removed) => {
            for r in removed {
                log(deps, id, &format!("removed image {r}")).await?;
            }
        }
        Err(e) => log(deps, id, &format!("could not prune images: {e}")).await?,
    }
    Ok(())
}

/// Why a Compose App cannot run on a server: its files live on the panel.
pub const REMOTE_COMPOSE: &str =
    "Compose Apps run on the panel host only: a server cannot read their files yet.";

/// Why config files cannot reach a component on a server.
pub const REMOTE_FILES: &str =
    "Config files work on the panel host only: a server cannot mount them yet.";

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
        stopped_at: Set(None),
        ..Default::default()
    }
    .update(&txn)
    .await?;
    // Caddy routes only public components: reloading it for the others
    // changes nothing and only risks a hiccup for live traffic.
    if app.role() == Role::Public {
        deps.sync_proxy(&txn).await?;
    }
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
    if deps.server.is_some() {
        return Err(Error::string(REMOTE_COMPOSE));
    }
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
    tokio::fs::write(dir.join(OVERRIDE), override_file(&text, &app.slug)?).await?;
    // The URL variables are set from the address at deploy time, so a new
    // domain reaches the next deploy.
    let url = proxy::app_url(app, &deps.settings, deps.server.as_ref());
    let vars =
        crate::catalog::project_env(&text, url.as_deref(), raw_env(deps, app, Some(id)).await?);
    write_private(&dir.join(ENV), &env_file(&vars)).await?;
    bounded(deps.engine.ensure_network(NETWORK)).await?;
    let compose = deps.compose.clone();
    streamed(deps, id, |on| {
        let (project, dir, compose) = (project.clone(), dir.clone(), compose.clone());
        async move { compose.create(&project, &dir, &*on).await }
    })
    .await?;
    // Joined here rather than in the override, where Compose would add the
    // bare service name as an alias: two Apps' `web` would answer as one.
    // Before the start, so a service reaches other Apps as it boots; Compose
    // recreates for a missing network it expects, never for an extra one.
    for (container, service) in bounded(deps.engine.compose_containers(&project)).await? {
        bounded(
            deps.engine
                .connect(&container, NETWORK, &[format!("{}-{service}", app.slug)]),
        )
        .await?;
    }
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

/// A component's environment: the deploy context (see [`context_vars`]),
/// its environment's vars, its App's on top, then its own. As Compose
/// resolves from `.env`, every reference reads the shared variables, so a
/// component's `X=${X}` takes the App's X. `deployment` is the one
/// starting it, if any.
///
/// # Errors
/// Database failure, or a value that cannot be opened.
pub async fn env(
    deps: &Deps,
    app: &apps::Model,
    deployment: Option<i64>,
) -> Result<Vec<(String, String)>> {
    let (group, own) = sealed_vars(deps, app, deployment).await?;
    let resolved: BTreeMap<String, String> = group
        .iter()
        .map(|(k, v)| (k.clone(), crate::vars::interpolate(v, &group)))
        .collect();
    let mut out = resolved.clone();
    for (k, v) in own {
        out.insert(k, crate::vars::interpolate(&v, &resolved));
    }
    Ok(out.into_iter().collect())
}

/// The shared variables, then the component's own on top, as stored.
async fn raw_env(
    deps: &Deps,
    app: &apps::Model,
    deployment: Option<i64>,
) -> Result<Vec<(String, String)>> {
    let (mut vars, own) = sealed_vars(deps, app, deployment).await?;
    vars.extend(own);
    Ok(vars.into_iter().collect())
}

/// What every container learns about its deploy: `ROOLIFY_URL` (a public
/// component's address), `ROOLIFY_COMMIT_SHA` (a Git build's commit),
/// `ROOLIFY_ENVIRONMENT` (its environment's name) and `ROOLIFY_PREVIEW`
/// (`true` in a pull request's preview). A variable of the same name wins.
///
/// # Errors
/// Database failure.
pub async fn context_vars(
    deps: &Deps,
    app: &apps::Model,
    deployment: Option<i64>,
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    if app.role() == Role::Public {
        if let Some(url) = proxy::app_url(app, &deps.settings, deps.server.as_ref()) {
            out.insert("ROOLIFY_URL".into(), url);
        }
    }
    // Read again: the build records the commit it resolved.
    if let Some(id) = deployment {
        if let Some(sha) = deployments::Entity::find_by_id(id)
            .one(&deps.db)
            .await?
            .and_then(|d| d.commit_sha)
        {
            out.insert("ROOLIFY_COMMIT_SHA".into(), sha);
        }
    }
    let group = match app.group_id {
        Some(g) => app_groups::Entity::find_by_id(g).one(&deps.db).await?,
        None => None,
    };
    if let Some(env) = group.as_ref().and_then(|g| g.environment_id) {
        if let Some(e) = environments::Entity::find_by_id(env).one(&deps.db).await? {
            out.insert("ROOLIFY_ENVIRONMENT".into(), e.name);
        }
    }
    let preview = group.is_some_and(|g| g.preview_of.is_some());
    out.insert("ROOLIFY_PREVIEW".into(), preview.to_string());
    Ok(out)
}

/// The shared variables (the deploy context, the environment's, then the
/// App's) and the component's own, opened.
async fn sealed_vars(
    deps: &Deps,
    app: &apps::Model,
    deployment: Option<i64>,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let open = |key: &str, sealed: &[u8]| {
        deps.key
            .open(sealed)
            .map_err(|_| Error::string(&format!("env var {key} could not be decrypted")))
    };
    let mut group = context_vars(deps, app, deployment).await?;
    if let Some(g) = app.group_id {
        // The environment's variables first; the App's own win.
        let env_id = app_groups::Entity::find_by_id(g)
            .one(&deps.db)
            .await?
            .and_then(|g| g.environment_id);
        for v in environment_env_vars::Entity::find()
            .filter(environment_env_vars::Column::EnvironmentId.eq(env_id))
            .all(&deps.db)
            .await?
        {
            group.insert(v.key.clone(), open(&v.key, &v.value_sealed)?);
        }
        for v in group_env_vars::Entity::find()
            .filter(group_env_vars::Column::GroupId.eq(g))
            .all(&deps.db)
            .await?
        {
            group.insert(v.key.clone(), open(&v.key, &v.value_sealed)?);
        }
    }
    let mut own = BTreeMap::new();
    for v in env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app.id))
        .all(&deps.db)
        .await?
    {
        own.insert(v.key.clone(), open(&v.key, &v.value_sealed)?);
    }
    Ok((group, own))
}

/// The ID of `image` when the registry's official image of the database's
/// kind is what this host has under that name; otherwise why its public
/// port stays closed. A local build that took the name has no registry
/// digest.
async fn pinned(
    deps: &Deps,
    app: &apps::Model,
    image: &str,
) -> Result<std::result::Result<String, String>> {
    let Some(kind) = crate::models::databases::find(&app.kind) else {
        return Ok(Err("only a database has a public port".into()));
    };
    Ok(match bounded(deps.engine.image_digests(image)).await? {
        Some((at, digests)) if kind.has_official_digest(&digests) => Ok(at),
        _ => Err(format!(
            "{image} on this host is not the official image from the registry"
        )),
    })
}

/// The container's command: the component's own, split like a shell
/// would (no shell runs), or its database's default.
fn command(app: &apps::Model, vars: &BTreeMap<String, String>) -> Result<Option<Vec<String>>> {
    if let Some(c) = app.command.as_deref().filter(|c| !c.trim().is_empty()) {
        // Split as typed, then resolve each word: a value with a quote in
        // it stays one word, and an error never shows a resolved secret.
        return shlex::split(c)
            .map(|words| {
                Some(
                    words
                        .iter()
                        .map(|w| crate::vars::interpolate(w, vars))
                        .collect(),
                )
            })
            .ok_or_else(|| Error::string(&format!("command has unbalanced quotes: {c}")));
    }
    // Images that take no password variable: the server reads it from its
    // own environment, never from the panel's argv.
    Ok(crate::models::databases::find(&app.kind)
        .and_then(|k| k.command)
        .map(|line| vec!["sh".into(), "-c".into(), line.into()]))
}

/// The component's advanced settings with variable references resolved
/// in the entrypoint and the healthcheck.
fn resolved_advanced(app: &apps::Model, vars: &BTreeMap<String, String>) -> Result<Advanced> {
    let mut a = crate::advanced::parse(app.advanced.as_deref().unwrap_or_default())
        .map_err(|e| Error::string(&format!("advanced settings: {e}")))?;
    let resolve = |v: &mut Vec<String>| {
        for s in v.iter_mut() {
            *s = crate::vars::interpolate(s, vars);
        }
    };
    if let Some(e) = a.entrypoint.as_mut() {
        resolve(e);
    }
    if let Some(h) = a.healthcheck.as_mut() {
        resolve(&mut h.test);
    }
    apply_limits(app, &mut a);
    Ok(a)
}

/// The CPU (billionths of a core) and memory (bytes) limits a component
/// runs with: its fields, else the same keys in Advanced.
#[must_use]
pub fn limits(app: &apps::Model) -> (Option<i64>, Option<i64>) {
    let mut a =
        crate::advanced::parse(app.advanced.as_deref().unwrap_or_default()).unwrap_or_default();
    apply_limits(app, &mut a);
    (a.nano_cpus, a.mem_limit)
}

/// The component's limit fields win over the same keys in Advanced. The
/// form checked them on save.
fn apply_limits(app: &apps::Model, a: &mut Advanced) {
    if let Some(n) = app
        .cpu_limit
        .as_deref()
        .and_then(crate::advanced::nano_cpus)
    {
        a.nano_cpus = Some(n);
    }
    if let Some(b) = app.mem_limit.as_deref().and_then(crate::advanced::sizes) {
        a.mem_limit = Some(b);
    }
}

/// Where a component's config files are written.
#[must_use]
pub fn files_dir(settings: &Settings, slug: &str) -> std::path::PathBuf {
    settings.data_dir.join("files").join(slug)
}

/// Write the component's config files, variables resolved, and return
/// their `host:container` binds.
async fn write_files(
    deps: &Deps,
    app: &apps::Model,
    vars: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let files = crate::models::component_files::for_app(&deps.db, app.id).await?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    if deps.server.is_some() {
        return Err(Error::string(REMOTE_FILES));
    }
    let dir = std::path::absolute(files_dir(&deps.settings, &app.slug))?;
    tokio::fs::create_dir_all(&dir).await?;
    let mut binds = Vec::with_capacity(files.len());
    for f in files {
        let host = dir.join(f.id.to_string());
        tokio::fs::write(&host, crate::vars::interpolate(&f.content, vars)).await?;
        binds.push(format!("{}:{}", host.display(), f.path));
    }
    Ok(binds)
}

/// Wait for Docker to call the container healthy. The budget covers the
/// healthcheck's own start period and retries, never less than the
/// panel's health timeout.
async fn docker_health(deps: &Deps, name: &str, h: &crate::advanced::Health) -> Result<()> {
    let own = h.start_secs + (h.interval_secs + h.timeout_secs) * u64::from(h.retries.max(1));
    let budget = own.max(deps.settings.health_timeout_secs);
    let deadline = Instant::now() + Duration::from_secs(budget);
    loop {
        match bounded(deps.engine.health_status(name)).await?.as_deref() {
            Some("healthy") => return Ok(()),
            Some("unhealthy") => {
                return Err(Error::string("health check reported unhealthy"));
            }
            status => {
                if !bounded(deps.engine.is_running(name)).await? {
                    return Err(Error::string("stopped before its health check passed"));
                }
                if Instant::now() >= deadline {
                    return Err(Error::string(&format!(
                        "health check did not pass after {budget}s ({})",
                        status.unwrap_or("no status")
                    )));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// A worker passes when it is still up, never restarted, after the
/// settle time.
async fn worker_check(deps: &Deps, name: &str) -> Result<()> {
    let settle = deps.settings.worker_settle_secs;
    tokio::time::sleep(Duration::from_secs(settle)).await;
    if bounded(deps.engine.is_running(name)).await?
        && bounded(deps.engine.restarts(name)).await? == 0
    {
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
    let ip = bounded(deps.engine.ip(name, NETWORK)).await?;
    let addr = SocketAddr::from((ip, port));
    let timeout = deps.settings.health_timeout_secs;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut last_status = None;
    loop {
        let ok = match &app.health_path {
            Some(path) => {
                let res = localhttp::request_over(
                    || deps.dialer.dial(addr),
                    hyper::Method::GET,
                    path,
                    &app.slug,
                    Duration::from_secs(1),
                )
                .await;
                if let Ok((s, _)) = &res {
                    last_status = Some(*s);
                }
                res.is_ok_and(|(s, _)| s.as_u16() < 500)
            }
            None => tokio::time::timeout(Duration::from_secs(1), deps.dialer.dial(addr))
                .await
                .is_ok_and(|r| r.is_ok()),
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
    // tokio hands the write to a background thread; without a flush the
    // file can still be empty when Compose reads it a moment later.
    f.flush().await?;
    Ok(())
}
