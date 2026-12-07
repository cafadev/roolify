//! A component's running containers: what they print, and start, stop and
//! restart without a deploy. Every call goes to the Docker of the server
//! the App runs on, through [`Deps::for_app`].

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use chrono::{DateTime, Utc};
use loco_rs::{Error, Result};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter};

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

pub const JOB: &str = "A job runs once: each run keeps its log under Deployments.";
pub const NOT_DEPLOYED: &str = "Nothing runs yet: deploy it first.";
pub const SWARM: &str =
    "It runs as a Swarm service: logs and start/stop cover containers only. Redeploy to restart it.";
pub const DEPLOYING: &str = "A deploy is in progress: wait for it to finish.";
pub const BUSY: &str = "It is already starting or stopping: wait for that to finish.";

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

/// The start, stop or restart under way, per component id.
// ponytail: one process-wide map; per-server locks if actions ever queue.
static IN_PROGRESS: LazyLock<Mutex<HashMap<i64, Action>>> = LazyLock::new(Mutex::default);

fn in_progress_map() -> std::sync::MutexGuard<'static, HashMap<i64, Action>> {
    IN_PROGRESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The action under way on component `id`, if any.
#[must_use]
pub fn in_progress(id: i64) -> Option<Action> {
    in_progress_map().get(&id).copied()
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
    tokio::time::timeout(TIMEOUT, f)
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
/// does, and must not hold a request that long. [`in_progress`] says it
/// runs until it ends. Docker's restart policy leaves a stopped container
/// stopped until started again or redeployed.
///
/// # Errors
/// `BadRequest` while a deploy or another action runs, else see
/// [`targets`].
pub async fn act(deps: &Deps, app: &apps::Model, action: Action) -> Result<()> {
    // A stop-first deploy has stopped the live container on purpose:
    // starting it again would run two copies on one volume.
    if deploying(&deps.db, app.id).await? {
        return Err(refuse(DEPLOYING));
    }
    let found = targets(deps, app).await?;
    {
        let mut busy = in_progress_map();
        if busy.contains_key(&app.id) {
            return Err(refuse(BUSY));
        }
        busy.insert(app.id, action);
    }
    let grace = Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    let (engine, id, slug) = (deps.engine.clone(), app.id, app.slug.clone());
    tokio::spawn(async move {
        let each = found.iter().map(|t| {
            let engine = engine.clone();
            async move {
                if matches!(action, Action::Stop | Action::Restart) {
                    engine.stop_graceful(&t.container, grace).await?;
                }
                if matches!(action, Action::Start | Action::Restart) {
                    engine.start(&t.container).await?;
                }
                Ok::<_, Error>(())
            }
        });
        for r in futures_util::future::join_all(each).await {
            if let Err(e) = r {
                tracing::warn!(component = slug, action = action.as_str(), error = %e, "runtime action failed");
            }
        }
        in_progress_map().remove(&id);
    });
    Ok(())
}
