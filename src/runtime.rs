//! A component's running containers: what they print, and start, stop and
//! restart without a deploy. Every call goes to the Docker of the server
//! the App runs on, through [`Deps::for_app`].

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use loco_rs::{Error, Result};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
};

use crate::{
    deploy::Deps,
    engine::{LogLine, Logs},
    models::{
        _entities::{apps, deployments},
        apps::Role,
        deployments::Status,
    },
};

/// Lines shown when no count is asked for, and the most one read gives.
pub const TAIL: usize = 200;
pub const MAX_TAIL: usize = 1000;
/// How often the live tail asks Docker for new lines.
pub const POLL: Duration = Duration::from_secs(2);
/// How long one Docker call may take before the read gives up.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// What a stop past its grace period, or a remove, may take while it holds
/// a component's lock before it is given up, so a hung Docker cannot keep
/// deploys out for good. A start is never given up: see [`patient`].
pub const ENGINE_SLACK: Duration = Duration::from_secs(10);

pub const JOB: &str = "A job runs once: each run keeps its log under Deployments.";
pub const NOT_DEPLOYED: &str = "Nothing runs yet: deploy it first.";
pub const SWARM: &str =
    "It runs as a Swarm service: logs and start/stop cover containers only. Redeploy to restart it.";
pub const BUSY: &str =
    "A deploy, or another start, stop or restart, is under way: wait for it to finish.";
/// How long the Overview shows a failed start, stop or restart.
pub const FAILURE_SHOWN: Duration = Duration::from_secs(600);

/// One container of a component, and the Compose service that leads its
/// lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub container: String,
    pub service: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "restart" => Some(Self::Restart),
            _ => None,
        }
    }

    /// What the header says while it runs.
    #[must_use]
    pub const fn busy_label(self) -> &'static str {
        match self {
            Self::Start => "Starting…",
            Self::Stop => "Stopping…",
            Self::Restart => "Restarting…",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// One component's lock, which a deploy and a start, stop or restart take
/// for their whole run so they never overlap, the action holding it, and
/// the last action that failed.
#[derive(Default)]
struct Slot {
    lock: Arc<tokio::sync::Mutex<()>>,
    action: Option<Action>,
    failed: Option<(Instant, String)>,
}

// ponytail: one process-wide map, entries never removed (a few bytes per
// component ever acted on); prune on delete if that ever matters.
static SLOTS: LazyLock<Mutex<HashMap<i64, Slot>>> = LazyLock::new(Mutex::default);

fn slots() -> std::sync::MutexGuard<'static, HashMap<i64, Slot>> {
    SLOTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_of(id: i64) -> Arc<tokio::sync::Mutex<()>> {
    slots().entry(id).or_default().lock.clone()
}

/// Whether a deploy, or a start, stop or restart, holds component `id`.
#[must_use]
pub fn held(id: i64) -> bool {
    lock_of(id).try_lock().is_err()
}

/// Take the locks of components `ids` for a deploy, waiting for any start,
/// stop or restart of theirs to end. In id order, so two deploys never
/// wait on each other crosswise. The deploy holds them until it drops them.
pub async fn hold(ids: &[i64]) -> Vec<tokio::sync::OwnedMutexGuard<()>> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut held = Vec::with_capacity(ids.len());
    for id in ids {
        held.push(lock_of(id).lock_owned().await);
    }
    held
}

/// The start, stop or restart under way on component `id`, if any.
#[must_use]
pub fn in_progress(id: i64) -> Option<Action> {
    slots().get(&id).and_then(|s| s.action)
}

/// Why the last start, stop or restart of component `id` failed, for
/// [`FAILURE_SHOWN`] after it did.
#[must_use]
pub fn last_failure(id: i64) -> Option<String> {
    slots()
        .get(&id)
        .and_then(|s| s.failed.clone())
        .filter(|(at, _)| at.elapsed() < FAILURE_SHOWN)
        .map(|(_, why)| why)
}

/// Whether component `app_id` has a deploy queued or running.
///
/// # Errors
/// Database failure.
pub async fn deploying(db: &DatabaseConnection, app_id: i64) -> Result<bool> {
    let n = deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(app_id))
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .count(db)
        .await?;
    Ok(n > 0)
}

/// What the header shows instead of Start, Stop and Restart while a deploy
/// or one of them runs.
///
/// # Errors
/// Database failure.
pub async fn busy(db: &DatabaseConnection, app: &apps::Model) -> Result<Option<&'static str>> {
    if let Some(a) = in_progress(app.id) {
        return Ok(Some(a.busy_label()));
    }
    Ok(deploying(db, app.id).await?.then_some("Deploying…"))
}

/// The container the live deployment started, if any.
async fn live_container(db: &DatabaseConnection, app: &apps::Model) -> Result<Option<String>> {
    Ok(match app.current_deployment_id {
        Some(id) => deployments::Entity::find_by_id(id)
            .one(db)
            .await?
            .and_then(|d| d.container_name),
        None => None,
    })
}

/// Whether the component runs as a Swarm service: the service is named
/// after the component, a container never is.
///
/// # Errors
/// Database failure.
pub async fn is_service(db: &DatabaseConnection, app: &apps::Model) -> Result<bool> {
    Ok(live_container(db, app).await?.as_deref() == Some(app.slug.as_str()))
}

fn refuse(why: &str) -> Error {
    Error::BadRequest(why.into())
}

async fn timed<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    within(TIMEOUT, f).await
}

/// `f` to its end, however long, with a warning in the log once it has
/// taken [`ENGINE_SLACK`]. For a container start under a component's lock:
/// a start given up on may still land after a deploy took over, and run a
/// second container on the same volume. Docker's client gives up after
/// 120 s anyway.
///
/// # Errors
/// `f` failed.
pub async fn patient<T>(what: &str, f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::pin!(f);
    tokio::select! {
        r = &mut f => return r,
        () = tokio::time::sleep(ENGINE_SLACK) => {}
    }
    tracing::warn!(
        container = what,
        "Docker has not answered a start for 10 s; still waiting"
    );
    f.await
}

/// `f`, or an error once `limit` passed.
///
/// # Errors
/// `f` failed, or Docker did not answer within `limit`.
pub async fn within<T>(
    limit: Duration,
    f: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(limit, f)
        .await
        .map_err(|_| Error::string("Docker did not answer in time"))?
}

/// The containers component `app` runs as now: a Compose project's, or the
/// one its live deployment started.
///
/// # Errors
/// `BadRequest` with the reason when there is nothing to act on (a job, a
/// Swarm service, never deployed); Docker or database failure.
pub async fn targets(deps: &Deps, app: &apps::Model) -> Result<Vec<Target>> {
    if app.role() == Role::Job {
        return Err(refuse(JOB));
    }
    if app.kind == "compose" {
        let project = format!("roolify-{}", app.slug);
        let mut found: Vec<Target> = timed(deps.engine.compose_containers(&project))
            .await?
            .into_iter()
            .map(|(container, service)| Target {
                container,
                service: Some(service),
            })
            .collect();
        found.sort_by(|a, b| a.container.cmp(&b.container));
        if found.is_empty() {
            return Err(refuse(NOT_DEPLOYED));
        }
        return Ok(found);
    }
    let Some(container) = live_container(&deps.db, app).await? else {
        return Err(refuse(NOT_DEPLOYED));
    };
    if container == app.slug {
        return Err(refuse(SWARM));
    }
    Ok(vec![Target {
        container,
        service: None,
    }])
}

fn labelled(t: &Target, mut line: LogLine) -> LogLine {
    if let Some(s) = &t.service {
        line.text = format!("{s} | {}", line.text);
    }
    line
}

/// The last `lines` lines of every target together, oldest first.
///
/// # Errors
/// Docker failure or no answer within [`TIMEOUT`].
pub async fn tail(deps: &Deps, targets: &[Target], lines: usize) -> Result<Vec<LogLine>> {
    let mut all = Vec::new();
    for t in targets {
        let got = timed(deps.engine.tail_logs(&t.container, lines)).await?;
        all.extend(got.into_iter().map(|l| labelled(t, l)));
    }
    all.sort_by_key(|l| l.at);
    let extra = all.len().saturating_sub(lines);
    all.drain(..extra);
    Ok(all)
}

/// What every target printed after its own cursor in `since` (one per
/// target, moved to the newest line read), oldest first. A read over the
/// drains' 1 MiB limit says what it skipped.
///
/// # Errors
/// Docker failure or no answer within [`TIMEOUT`].
pub async fn since(
    deps: &Deps,
    targets: &[Target],
    since: &mut [DateTime<Utc>],
) -> Result<Vec<LogLine>> {
    let mut all = Vec::new();
    for (t, cursor) in targets.iter().zip(since.iter_mut()) {
        let mut logs = Logs::default();
        timed(
            deps.engine
                .logs_since(&t.container, *cursor, crate::drains::MAX_READ, &mut logs),
        )
        .await?;
        let last = logs.last.unwrap_or(*cursor);
        *cursor = last;
        all.extend(logs.lines.into_iter().map(|l| labelled(t, l)));
        if logs.skipped > 0 {
            all.push(LogLine {
                at: last,
                stderr: true,
                text: format!(
                    "[roolify] skipped {} lines ({} KiB) over the 1 MiB read limit",
                    logs.skipped,
                    logs.skipped_bytes / 1024
                ),
            });
        }
    }
    all.sort_by_key(|l| l.at);
    Ok(all)
}

/// Whether any target runs.
///
/// # Errors
/// Docker failure or no answer within [`TIMEOUT`].
pub async fn running(deps: &Deps, targets: &[Target]) -> Result<bool> {
    for t in targets {
        if timed(deps.engine.is_running(&t.container)).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Start, stop or restart every container of `app`, all at once, in the
/// background: a stop waits the component's grace period, as a deploy
/// does, and must not hold a request that long. It holds the component's
/// lock to the end, so a deploy waits for it and it never runs during a
/// deploy (which may have stopped the old container on purpose: starting
/// it again would run two copies on one volume). [`in_progress`] names it
/// meanwhile, and [`last_failure`] says why it failed. Docker's restart
/// policy leaves a stopped container stopped until started or redeployed.
///
/// # Errors
/// `BadRequest` with [`BUSY`] while a deploy or another action holds the
/// lock, else see [`targets`].
pub async fn act(deps: &Deps, app: &apps::Model, action: Action) -> Result<()> {
    let Ok(held) = lock_of(app.id).try_lock_owned() else {
        return Err(refuse(BUSY));
    };
    let found = targets(deps, app).await?;
    // A Stop is deliberate: health checks leave the component alone until
    // a Start, a Restart or a deploy.
    apps::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(app.id),
        stopped_at: sea_orm::ActiveValue::Set((action == Action::Stop).then(|| Utc::now().into())),
        ..Default::default()
    }
    .update(&deps.db)
    .await?;
    if let Some(s) = slots().get_mut(&app.id) {
        s.action = Some(action);
        s.failed = None;
    }
    let grace = Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    let (engine, db, id, slug) = (
        deps.engine.clone(),
        deps.db.clone(),
        app.id,
        app.slug.clone(),
    );
    tokio::spawn(async move {
        let each = found.iter().map(|t| {
            let engine = engine.clone();
            async move {
                if matches!(action, Action::Stop | Action::Restart) {
                    within(
                        grace + ENGINE_SLACK,
                        engine.stop_graceful(&t.container, grace),
                    )
                    .await?;
                }
                if matches!(action, Action::Start | Action::Restart) {
                    patient(&t.container, engine.start(&t.container)).await?;
                }
                Ok::<_, Error>(())
            }
        });
        let failed = futures_util::future::join_all(each)
            .await
            .into_iter()
            .find_map(std::result::Result::err);
        if let Some(e) = &failed {
            tracing::warn!(component = slug, action = action.as_str(), error = %e, "runtime action failed");
            // A Stop that failed stopped nothing on purpose: health checks resume.
            if action == Action::Stop {
                let cleared = apps::ActiveModel {
                    id: sea_orm::ActiveValue::Unchanged(id),
                    stopped_at: sea_orm::ActiveValue::Set(None),
                    ..Default::default()
                }
                .update(&db)
                .await;
                if let Err(e) = cleared {
                    tracing::warn!(component = slug, error = %e, "could not clear stopped_at");
                }
            }
        }
        if let Some(s) = slots().get_mut(&id) {
            s.action = None;
            s.failed = failed.map(|e| {
                (
                    Instant::now(),
                    format!("The {} failed: {e}", action.as_str()),
                )
            });
        }
        drop(held);
    });
    Ok(())
}
