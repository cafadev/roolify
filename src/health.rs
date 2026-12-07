//! Alerts no metric threshold catches: a component whose container stopped
//! or keeps restarting, a server the panel cannot reach, a backup job
//! with no good backup for a day, and a restore drill that failed. Checked every minute and kept in the
//! `alerts` table like threshold alerts, which also sends them.

use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

use loco_rs::{app::AppContext, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::{
    alerts::Transition,
    deploy::Deps,
    models::{
        _entities::{alerts, apps, backup_jobs, backups, deployments},
        apps::Role,
        servers,
    },
};

/// A container stopped, or Docker restarted it.
pub const CRASH: &str = "crash";
/// Docker restarted a container [`LOOP_RESTARTS`] times in [`QUIET_SECS`].
pub const RESTARTS: &str = "restarts";
/// The panel could not reach a server, or its Docker did not answer.
pub const UNREACHABLE: &str = "unreachable";
/// A backup job has had no good backup for [`BACKUP_LATE_HOURS`].
pub const BACKUP: &str = "backup";

pub const INTERVAL: Duration = Duration::from_secs(60);
/// A crash closes after this long without a restart.
pub const QUIET_SECS: i64 = 600;
pub const LOOP_RESTARTS: i64 = 3;
/// The newest restore drill of a backup job failed.
pub const DRILL: &str = "drill";
/// A backup job's drills were skipped [`DRILL_SKIPS`] times in a row: the
/// server never has room for one.
pub const DRILL_SKIPPED: &str = "drill_skipped";
pub const DRILL_SKIPS: i32 = 3;
/// Backups run daily: an hour of slack over a day.
pub const BACKUP_LATE_HOURS: i64 = 25;
/// Misses in a row before a stopped container or a server counts: a
/// deploy switching containers, or one dropped SSH login, is not news.
const MISSES: u32 = 2;
/// How long one server or container check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// What the checks remember between rounds. Kept in memory: after a panel
/// restart, restarts count from then on.
#[derive(Default)]
pub struct Watch {
    /// By component: its container, and its restart count at each check
    /// of the last [`QUIET_SECS`].
    restarts: HashMap<i64, (String, Vec<(i64, i64)>)>,
    /// Checks in a row a component's container was found stopped.
    stopped: HashMap<i64, u32>,
    /// Checks in a row a server could not be reached.
    missed: HashMap<i64, u32>,
}

/// What one check found: `open` is `None` when nothing is known.
#[derive(Debug, Clone, PartialEq)]
struct Finding {
    metric: &'static str,
    app_id: Option<i64>,
    subject_id: Option<i64>,
    open: Option<bool>,
    value: f64,
    threshold: f64,
}

fn finding(metric: &'static str, app_id: Option<i64>, subject_id: Option<i64>) -> Finding {
    Finding {
        metric,
        app_id,
        subject_id,
        open: None,
        value: 0.0,
        threshold: 0.0,
    }
}

#[allow(clippy::cast_precision_loss)]
const fn float(n: i64) -> f64 {
    n as f64
}

impl Watch {
    /// A server answered (`true`) or not; whether to open its alert.
    fn server(&mut self, id: i64, answered: bool) -> Option<bool> {
        let n = self.missed.entry(id).or_default();
        *n = if answered { 0 } else { *n + 1 };
        streak(*n)
    }

    /// What `running` and `count` (`None` when unread) say about component
    /// `id`'s container `name` at `now`: the crash and the loop findings.
    fn container(
        &mut self,
        id: i64,
        name: &str,
        running: bool,
        count: Option<i64>,
        now: i64,
    ) -> (Finding, Finding) {
        let mut crash = finding(CRASH, Some(id), None);
        let mut looping = finding(RESTARTS, Some(id), None);
        let (seen, history) = self
            .restarts
            .entry(id)
            .or_insert_with(|| (name.to_string(), Vec::new()));
        // A new container (a deploy) starts its own count.
        if seen != name {
            *seen = name.to_string();
            history.clear();
            self.stopped.remove(&id);
        }
        if let Some(c) = count {
            history.push((now, c));
        }
        // The oldest check inside the window is the baseline.
        history.retain(|(at, _)| *at >= now - QUIET_SECS);
        let recent = match (history.first(), history.last()) {
            (Some(a), Some(b)) => (b.1 - a.1).max(0),
            _ => 0,
        };
        let stopped = self.stopped.entry(id).or_default();
        *stopped = if running { 0 } else { *stopped + 1 };
        crash.open = if running {
            count.map(|_| recent > 0)
        } else {
            streak(*stopped)
        };
        crash.value = float(recent);
        if count.is_some() {
            looping.open = Some(recent >= LOOP_RESTARTS);
            looping.value = float(recent);
            looping.threshold = float(LOOP_RESTARTS);
        }
        (crash, looping)
    }
}

/// Component `id`'s findings while it is not watched, its stopped count
/// started over.
fn quiet(watch: &mut Watch, id: i64) -> (Finding, Finding) {
    watch.stopped.remove(&id);
    (
        finding(CRASH, Some(id), None),
        finding(RESTARTS, Some(id), None),
    )
}

/// Open after [`MISSES`] misses in a row, close on none, wait in between.
const fn streak(n: u32) -> Option<bool> {
    if n == 0 {
        Some(false)
    } else if n >= MISSES {
        Some(true)
    } else {
        None
    }
}

/// Check every server, every component's container and every backup job,
/// then open and resolve alerts to match.
///
/// # Errors
/// Database failure. A server or Docker that fails is a finding.
pub async fn round(deps: &Deps, watch: &mut Watch, now: i64) -> Result<Vec<Transition>> {
    let mut found = containers(deps, watch, now).await?;
    found.extend(late_backups(&deps.db, now).await?);
    found.extend(failed_drills(&deps.db).await?);
    apply(&deps.db, now, &found).await
}

/// Each component with a container serving, checked on its own server.
async fn containers(deps: &Deps, watch: &mut Watch, now: i64) -> Result<Vec<Finding>> {
    let placed = crate::status::placements(&deps.db).await?;
    let mut by_server: BTreeMap<Option<i64>, Vec<(apps::Model, String)>> = BTreeMap::new();
    for a in apps::Entity::find().all(&deps.db).await? {
        let Some(id) = a.current_deployment_id else {
            continue;
        };
        // A job serves nothing; a restore stops its component on purpose.
        if a.role() == Role::Job || crate::backup::restoring(a.id) {
            continue;
        }
        let Some(name) = deployments::Entity::find_by_id(id)
            .one(&deps.db)
            .await?
            .and_then(|d| d.container_name)
        else {
            continue;
        };
        let server = crate::status::server_of(&placed, &a).map(|s| s.id);
        by_server.entry(server).or_default().push((a, name));
    }
    let all: HashMap<i64, servers::Model> = servers::all(&deps.db)
        .await?
        .into_iter()
        .map(|s| (s.id, s))
        .collect();
    // Every server is checked, the panel host too, components or not.
    by_server.entry(None).or_default();
    for id in all.keys() {
        by_server.entry(Some(*id)).or_default();
    }
    let mut out = Vec::new();
    for (server, members) in by_server {
        let target = server.and_then(|id| all.get(&id).cloned());
        let reached = tokio::time::timeout(CHECK_TIMEOUT, async {
            let on = deps.on(target.clone()).await?;
            on.engine.version().await?;
            Ok::<Deps, loco_rs::Error>(on)
        })
        .await
        .ok()
        .and_then(Result::ok);
        // The panel host is server 0 in the miss count.
        let mut f = finding(UNREACHABLE, None, server);
        f.open = watch.server(server.unwrap_or(0), reached.is_some());
        out.push(f);
        for (a, name) in members {
            // Stopped by a user: nothing to report, and an open alert closes.
            if a.stopped_at.is_some() {
                let (mut crash, mut looping) = quiet(watch, a.id);
                crash.open = Some(false);
                looping.open = Some(false);
                out.extend([crash, looping]);
                continue;
            }
            // A deploy, or a start, stop or restart, stops containers on
            // purpose: unknown until it ends.
            if crate::runtime::held(a.id) || crate::runtime::deploying(&deps.db, a.id).await? {
                let (crash, looping) = quiet(watch, a.id);
                out.extend([crash, looping]);
                continue;
            }
            let Some(on) = &reached else {
                // Unknown: the alert about the server says it all.
                out.push(finding(CRASH, Some(a.id), None));
                out.push(finding(RESTARTS, Some(a.id), None));
                continue;
            };
            let running = tokio::time::timeout(CHECK_TIMEOUT, on.engine.is_running(&name)).await;
            let Ok(Ok(running)) = running else {
                out.push(finding(CRASH, Some(a.id), None));
                out.push(finding(RESTARTS, Some(a.id), None));
                continue;
            };
            // A Swarm service has no container to count restarts of.
            let count = tokio::time::timeout(CHECK_TIMEOUT, on.engine.restarts(&name))
                .await
                .ok()
                .and_then(Result::ok);
            let (crash, looping) = watch.container(a.id, &name, running, count, now);
            out.push(crash);
            out.push(looping);
        }
    }
    Ok(out)
}

/// Each enabled backup job: late once its newest good backup (or the job
/// itself, before any) is [`BACKUP_LATE_HOURS`] old.
async fn late_backups(db: &DatabaseConnection, now: i64) -> Result<Vec<Finding>> {
    let mut out = Vec::new();
    for job in backup_jobs::Entity::find()
        .filter(backup_jobs::Column::Enabled.eq(true))
        .all(db)
        .await?
    {
        let good = backups::Entity::find()
            .filter(backups::Column::JobId.eq(job.id))
            .filter(backups::Column::Status.eq("done"))
            .order_by_desc(backups::Column::Id)
            .one(db)
            .await?
            .and_then(|b| b.finished_at);
        let since = good.unwrap_or(job.created_at).timestamp();
        let hours = (now - since) / 3600;
        let mut f = finding(BACKUP, job.app_id, Some(job.id));
        f.open = Some(hours >= BACKUP_LATE_HOURS);
        f.value = float(hours);
        f.threshold = float(BACKUP_LATE_HOURS);
        out.push(f);
    }
    Ok(out)
}

/// Each backup job's last restore drill: open when it failed, resolved
/// when it passed or drills were turned off, unknown while one runs. And
/// a warning once [`DRILL_SKIPS`] drills in a row found no room.
async fn failed_drills(db: &DatabaseConnection) -> Result<Vec<Finding>> {
    Ok(backup_jobs::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .flat_map(|job| {
            let mut skipped = finding(DRILL_SKIPPED, job.app_id, Some(job.id));
            skipped.open = Some(job.drill_days > 0 && job.drill_skips >= DRILL_SKIPS);
            skipped.value = float(job.drill_skips.into());
            skipped.threshold = float(DRILL_SKIPS.into());
            let mut f = finding(DRILL, job.app_id, Some(job.id));
            f.open = if job.drill_days == 0 {
                Some(false)
            } else {
                match job.drill_status.as_deref() {
                    Some(crate::drill::FAILED) => Some(true),
                    Some(crate::drill::PASSED) => Some(false),
                    // Running or skipped: nothing new is known.
                    _ => None,
                }
            };
            [f, skipped]
        })
        .collect())
}

/// Open what is found wrong and has no alert open; resolve what is found
/// fine. An open alert whose subject went (a deleted App, server or job)
/// closes without a message.
async fn apply(db: &DatabaseConnection, now: i64, found: &[Finding]) -> Result<Vec<Transition>> {
    let at: sea_orm::prelude::DateTimeWithTimeZone = chrono::DateTime::from_timestamp(now, 0)
        .unwrap_or_default()
        .into();
    let open = alerts::Entity::find()
        .filter(alerts::Column::ResolvedAt.is_null())
        .filter(alerts::Column::Metric.is_in([
            CRASH,
            RESTARTS,
            UNREACHABLE,
            BACKUP,
            DRILL,
            DRILL_SKIPPED,
        ]))
        .all(db)
        .await?;
    let mut out = Vec::new();
    for f in found {
        let current = open
            .iter()
            .find(|a| a.metric == f.metric && a.app_id == f.app_id && a.subject_id == f.subject_id);
        match (current, f.open) {
            (None, Some(true)) => {
                alerts::ActiveModel {
                    app_id: Set(f.app_id),
                    subject_id: Set(f.subject_id),
                    metric: Set(f.metric.into()),
                    value: Set(f.value),
                    threshold: Set(f.threshold),
                    open_sent: Set(false),
                    resolve_sent: Set(false),
                    ..Default::default()
                }
                .insert(db)
                .await?;
                out.push(transition(true, f));
            }
            (Some(a), Some(false)) => {
                let mut row: alerts::ActiveModel = a.clone().into();
                row.resolved_at = Set(Some(at));
                row.resolved_value = Set(Some(f.value));
                row.update(db).await?;
                out.push(transition(false, f));
            }
            _ => {}
        }
    }
    for a in open.iter().filter(|a| {
        !found
            .iter()
            .any(|f| a.metric == f.metric && a.app_id == f.app_id && a.subject_id == f.subject_id)
    }) {
        let mut row: alerts::ActiveModel = a.clone().into();
        row.resolved_at = Set(Some(at));
        row.resolve_sent = Set(true);
        row.update(db).await?;
    }
    Ok(out)
}

fn transition(opened: bool, f: &Finding) -> Transition {
    Transition {
        opened,
        app_id: f.app_id,
        metric: f.metric.into(),
        value: f.value,
        threshold: f.threshold,
    }
}

/// Check every [`INTERVAL`] for as long as the panel runs. The metrics
/// sampler sends what opened or resolved.
pub fn spawn(ctx: AppContext) {
    tokio::spawn(async move {
        let mut watch = Watch::default();
        let mut tick = tokio::time::interval(INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let outcome = match Deps::from_ctx(&ctx) {
                Ok(deps) => round(&deps, &mut watch, chrono::Utc::now().timestamp()).await,
                Err(e) => Err(e),
            };
            if let Err(e) = outcome {
                tracing::warn!(error = %e, "health check failed");
            }
        }
    });
}
