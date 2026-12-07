//! A component's running containers: what they print, and start, stop and
//! restart without a deploy. Every call goes to the Docker of the server
//! the App runs on, through [`Deps::for_app`].

use std::time::Duration;

use chrono::{DateTime, Utc};
use loco_rs::{Error, Result};
use sea_orm::EntityTrait;

use crate::{
    deploy::Deps,
    engine::{LogLine, Logs},
    models::{
        _entities::{apps, deployments},
        apps::Role,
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
    let name = match app.current_deployment_id {
        Some(id) => deployments::Entity::find_by_id(id)
            .one(&deps.db)
            .await?
            .and_then(|d| d.container_name),
        None => None,
    };
    let Some(container) = name else {
        return Err(refuse(NOT_DEPLOYED));
    };
    // A Swarm service is named after the component; a container never is.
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

/// What every target printed after `since`, oldest first, and where the
/// next read starts. A read over the drains' 1 MiB limit says what it
/// skipped.
///
/// # Errors
/// Docker failure or no answer within [`TIMEOUT`].
pub async fn since(
    deps: &Deps,
    targets: &[Target],
    since: DateTime<Utc>,
) -> Result<(Vec<LogLine>, DateTime<Utc>)> {
    let mut all = Vec::new();
    let mut next = since;
    for t in targets {
        let mut logs = Logs::default();
        timed(
            deps.engine
                .logs_since(&t.container, since, crate::drains::MAX_READ, &mut logs),
        )
        .await?;
        let last = logs.last.unwrap_or(since);
        next = next.max(last);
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
    Ok((all, next))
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

/// Start, stop or restart every container of `app`. A stop gives each the
/// component's grace period, as a deploy does; Docker's restart policy
/// leaves a stopped container stopped until started again or redeployed.
///
/// Returns the containers it acted on.
///
/// # Errors
/// See [`targets`]; Docker failure.
pub async fn act(deps: &Deps, app: &apps::Model, action: Action) -> Result<Vec<Target>> {
    let grace = Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    let found = targets(deps, app).await?;
    for t in &found {
        if matches!(action, Action::Stop | Action::Restart) {
            deps.engine.stop_graceful(&t.container, grace).await?;
        }
        if matches!(action, Action::Start | Action::Restart) {
            deps.engine.start(&t.container).await?;
        }
    }
    Ok(found)
}
