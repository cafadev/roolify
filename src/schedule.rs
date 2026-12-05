//! Job schedules: five-field cron expressions read in UTC, and the
//! scheduler that starts each job in its minute. Runs start outside the
//! deploy queue, so a build in progress never delays them.

use chrono::{DateTime, Timelike, Utc};
use croner::{
    parser::{CronParser, Seconds, Year},
    Cron,
};
use loco_rs::{app::AppContext, Result};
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
    parse(expr)
        .ok()
        .map(|c| format!("{} (UTC)", c.describe().trim_end_matches('.')))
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

/// Record a run of every job due in `now`'s minute and return the runs to
/// start. A job still going gets a skipped run. Only the minutes the
/// running panel ticks count: times missed while it was down are not
/// replayed.
///
/// # Errors
/// Database failure.
pub async fn tick(deps: &Deps, now: DateTime<Utc>) -> Result<Vec<i64>> {
    let jobs = apps::Entity::find()
        .filter(apps::Column::Role.eq(Role::Job.as_str()))
        .filter(apps::Column::Schedule.is_not_null())
        .all(&deps.db)
        .await?;
    let mut ids = Vec::new();
    for job in jobs
        .iter()
        .filter(|j| j.schedule.as_deref().is_some_and(|s| due_at(s, now)))
    {
        match deploy::record_run(deps, job.id, "schedule").await {
            Ok(Some(id)) => ids.push(id),
            Ok(None) => {}
            Err(e) => tracing::warn!(job = job.slug, error = %e, "scheduled run did not start"),
        }
    }
    Ok(ids)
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
    // Five minutes of catch-up at most; older minutes are dropped.
    if last + 1 < now - 4 {
        tracing::warn!(
            skipped = now - 4 - (last + 1),
            "scheduler fell behind: older minutes are not run"
        );
    }
    ((last + 1).max(now - 4)..=now)
        .filter_map(|m| DateTime::from_timestamp(m * 60, 0))
        .collect()
}

/// Every minute, start the jobs that are due. The minute the panel starts
/// in is not ticked: its time may already be past.
pub fn spawn_scheduler(ctx: AppContext) {
    tokio::spawn(async move {
        let mut last = Utc::now();
        loop {
            // Wake at the start of the minute after the last one ticked.
            let next = (last.timestamp().div_euclid(60) + 1) * 60;
            let wait = u64::try_from(next - Utc::now().timestamp()).unwrap_or(0);
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let now = Utc::now();
            let minutes = minutes_to_tick(last, now);
            let Some(newest) = minutes.last().copied() else {
                continue;
            };
            last = newest;
            let deps = match Deps::from_ctx(&ctx) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "scheduler cannot run jobs");
                    continue;
                }
            };
            for minute in minutes {
                match tick(&deps, minute).await {
                    Ok(ids) => ids.into_iter().for_each(|id| start(deps.clone(), id)),
                    Err(e) => tracing::warn!(error = %e, "scheduler tick failed"),
                }
            }
        }
    });
}
