//! Job schedules: five-field cron expressions read in UTC, and the
//! scheduler that starts each job in its minute. Runs start outside the
//! deploy queue, so a build in progress never delays them.

use chrono::{DateTime, Timelike, Utc};
use croner::{
    parser::{CronParser, Seconds, Year},
    Cron,
};
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::{
    deploy::{self, Deps},
    models::{_entities::apps, apps::Role, FieldError},
};

/// What the Schedule field says when it cannot read an expression.
pub const INVALID: &str =
    "Not a valid schedule. Use five fields in UTC: minute hour day month weekday.";

/// Read a five-field cron expression: minute, hour, day of month, month,
/// day of week.
///
/// # Errors
/// [`INVALID`] for anything else.
pub fn parse(expr: &str) -> Result<Cron, FieldError> {
    CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        .build()
        .parse(expr.trim())
        .map_err(|_| FieldError(INVALID))
}

/// The schedule in words, as in "At 02:00 (UTC)".
#[must_use]
pub fn describe(expr: &str) -> Option<String> {
    parse(expr).ok().map(|c| c.describe()).map(|d| {
        // croner says "At every 2 minutes".
        let d = d
            .strip_prefix("At every ")
            .map_or(d.clone(), |r| format!("Every {r}"));
        format!("{} (UTC)", d.trim_end_matches('.'))
    })
}

/// The first time the schedule matches after `now`.
#[must_use]
pub fn next_after(expr: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    parse(expr).ok()?.find_next_occurrence(&now, false).ok()
}

/// Whether the schedule matches the minute `now` falls in.
#[must_use]
pub fn due_at(expr: &str, now: DateTime<Utc>) -> bool {
    let Some(minute) = now.with_second(0).and_then(|t| t.with_nanosecond(0)) else {
        return false;
    };
    parse(expr)
        .ok()
        .is_some_and(|c| c.is_time_matching(&minute).unwrap_or(false))
}

/// Every job with a schedule.
async fn scheduled_jobs(db: &sea_orm::DatabaseConnection) -> Result<Vec<apps::Model>> {
    Ok(apps::Entity::find()
        .filter(apps::Column::Role.eq(Role::Job.as_str()))
        .filter(apps::Column::Schedule.is_not_null())
        .all(db)
        .await?)
}

/// Record a run of every job due in `now`'s minute and return the runs to
/// start. A job still going gets a skipped run.
///
/// # Errors
/// Database failure.
pub async fn tick(deps: &Deps, now: DateTime<Utc>) -> Result<Vec<i64>> {
    let mut runs = Vec::new();
    tick_into(deps, now, &mut Vec::new(), &mut runs).await?;
    Ok(runs)
}

/// [`tick`] for the jobs not in `done`, adding each job recorded to `done`
/// and each run to start to `runs`, so a minute cut short by a database
/// error can be finished later without running a job twice.
async fn tick_into(
    deps: &Deps,
    now: DateTime<Utc>,
    done: &mut Vec<i64>,
    runs: &mut Vec<i64>,
) -> Result<()> {
    let due: Vec<apps::Model> = scheduled_jobs(&deps.db)
        .await?
        .into_iter()
        .filter(|j| !done.contains(&j.id) && j.schedule.as_deref().is_some_and(|s| due_at(s, now)))
        .collect();
    for job in &due {
        // Docker failures come back as a failed run, never as an error.
        match deploy::record_run(deps, job.id, "schedule").await {
            Ok(Some(id)) => runs.push(id),
            Ok(None) => {}
            // Nothing a retry would change: gone, or its source never deployed.
            Err(e @ (Error::BadRequest(_) | Error::NotFound)) => {
                tracing::warn!(job = job.slug, error = %e, "scheduled run did not start");
            }
            Err(e) => return Err(e),
        }
        done.push(job.id);
    }
    Ok(())
}

/// How many minutes a tick catches up: a minute stays due this long.
const CATCH_UP: i64 = 5;

/// What the scheduler remembers between steps: the last minute it
/// recorded in full, and the jobs already recorded for the one after it.
/// Only the minutes the running panel steps through count: times missed
/// while it was down are not replayed.
pub struct Scheduler {
    last: DateTime<Utc>,
    done: Vec<i64>,
}

impl Scheduler {
    /// A scheduler that starts after `now`'s minute: its time may be past.
    #[must_use]
    pub const fn new(now: DateTime<Utc>) -> Self {
        Self {
            last: now,
            done: Vec::new(),
        }
    }

    /// Record the runs due in every minute after the last one recorded, up
    /// to `now`, and return the runs to start. A minute the database could
    /// not record is tried again at the next step; one that falls out of
    /// the catch-up is reported to the channels.
    pub async fn step(&mut self, deps: &Deps, now: DateTime<Utc>) -> Vec<i64> {
        let (last, current) = (
            self.last.timestamp().div_euclid(60),
            now.timestamp().div_euclid(60),
        );
        let missed: Vec<DateTime<Utc>> = ((last + 1).max(current - 1440)..=current - CATCH_UP)
            .filter_map(|m| DateTime::from_timestamp(m * 60, 0))
            .collect();
        if let Some(&latest) = missed.last() {
            report_missed(deps, &missed, &self.done).await;
            // Reported once: those minutes are over, recorded or not.
            self.last = latest;
            self.done.clear();
        }
        let mut runs = Vec::new();
        for minute in minutes_to_tick(self.last, now) {
            match tick_into(deps, minute, &mut self.done, &mut runs).await {
                Ok(()) => {
                    self.last = minute;
                    self.done.clear();
                }
                Err(e) => {
                    tracing::warn!(%minute, error = %e, "could not record due runs; trying again next minute");
                    break;
                }
            }
        }
        runs
    }
}

/// Tell the channels which jobs were due in `minutes`, which the panel
/// could not record in time. Best effort: the database may still fail.
async fn report_missed(deps: &Deps, minutes: &[DateTime<Utc>], done: &[i64]) {
    tracing::error!(
        minutes = minutes.len(),
        from = %minutes[0],
        "scheduler could not record due runs in time"
    );
    let Ok(jobs) = scheduled_jobs(&deps.db).await else {
        return;
    };
    for job in jobs.iter().filter(|j| !done.contains(&j.id)) {
        let Some(at) = minutes
            .iter()
            .find(|m| job.schedule.as_deref().is_some_and(|s| due_at(s, **m)))
        else {
            continue;
        };
        let m = crate::notify::Message {
            event: crate::notify::Event::JobFailed,
            title: format!(
                "Job {} did not run at {} UTC",
                job.slug,
                at.format("%Y-%m-%d %H:%M")
            ),
            text: "The panel could not record the run in time.".into(),
            url: crate::notify::panel_url(&deps.settings).map(|u| format!("{u}/apps/{}", job.slug)),
        };
        if let Err(e) = crate::notify::send(&deps.db, &deps.key, deps.notifier.as_ref(), &m).await {
            tracing::warn!(error = %e, "could not send a missed-run notification");
        }
    }
}

/// Run a recorded run in the background: a long run never holds up the
/// next one, nor a deploy.
pub fn start(deps: Deps, id: i64) {
    tokio::spawn(async move {
        if let Err(e) = deploy::run(&deps, id).await {
            tracing::error!(run = id, error = %e, "job run crashed");
            let _ = deploy::mark_failed(&deps.db, id, &e.to_string()).await;
        }
    });
}

/// The minutes to tick after ticking `last`'s minute, up to `now`'s: one
/// as a rule, more when a tick overran its minute, at most the last five.
#[must_use]
pub fn minutes_to_tick(last: DateTime<Utc>, now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    let (last, now) = (
        last.timestamp().div_euclid(60),
        now.timestamp().div_euclid(60),
    );
    // Five minutes of catch-up at most; the scheduler reports older ones.
    ((last + 1).max(now - (CATCH_UP - 1))..=now)
        .filter_map(|m| DateTime::from_timestamp(m * 60, 0))
        .collect()
}

/// Every minute, start the jobs that are due.
pub fn spawn_scheduler(ctx: AppContext) {
    tokio::spawn(async move {
        let mut scheduler = Scheduler::new(Utc::now());
        loop {
            // Wake at the start of the next minute, or of the one after the
            // last recorded when the clock went back.
            let now = Utc::now().timestamp().div_euclid(60);
            let next = (now.max(scheduler.last.timestamp().div_euclid(60)) + 1) * 60;
            let wait = u64::try_from(next - Utc::now().timestamp()).unwrap_or(0);
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let deps = match Deps::from_ctx(&ctx) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "scheduler cannot run jobs");
                    continue;
                }
            };
            for id in scheduler.step(&deps, Utc::now()).await {
                start(deps.clone(), id);
            }
        }
    });
}
