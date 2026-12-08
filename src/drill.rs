//! Restore drills: a backup is only proven once it restored. Every
//! `drill_days` (30 by default) after a backup, the newest backup of the
//! job is restored into a throwaway container with no network on the same
//! server, checked, and removed. The panel's own backup is opened and
//! checked as SQLite in the panel. The result is kept on the job; a failed
//! drill opens an alert (see `health`).

use std::path::Path;

use chrono::{DateTime, Utc};
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    EntityTrait, QueryFilter, QueryOrder,
};

use crate::{
    backup,
    models::{
        _entities::{apps, backup_jobs, backups},
        app_volumes,
    },
};

/// One drill at a time on the panel: each one starts a database.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub const RUNNING: &str = "running";
pub const PASSED: &str = "passed";
pub const FAILED: &str = "failed";
/// Not enough free disk on the server: tried again after the next backup,
/// and no alert.
pub const SKIPPED: &str = "skipped";
/// The most memory a drill's database gets, or half the server's free
/// memory when that is less.
const MEMORY: u64 = 512 << 20;
/// The least a drill's database gets: below it the drill is skipped, never
/// started with no limit (`--memory 0`) or starved.
const MIN_MEMORY: u64 = 128 << 20;

/// Wait for any running drill, then keep others from starting until the
/// guard is dropped.
pub async fn hold() -> tokio::sync::MutexGuard<'static, ()> {
    ONE.lock().await
}

/// After a panel restart: a drill that was running did not finish, and its
/// throwaway container may still be there, on the panel host or on the
/// server of the App it drilled. A server out of reach now is swept by its
/// next drill (see [`check`]).
pub async fn recover(ctx: &AppContext) {
    let _one = ONE.lock().await;
    if let Ok(d) = backup::dumper(ctx) {
        sweep(d.as_ref(), "the panel host").await;
    }
    let cut: Vec<i64> = backup_jobs::Entity::find()
        .filter(backup_jobs::Column::DrillStatus.eq(RUNNING))
        .all(&ctx.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|j| j.app_id)
        .collect();
    let cut = apps::Entity::find()
        .filter(apps::Column::Id.is_in(cut))
        .all(&ctx.db)
        .await
        .unwrap_or_default();
    let mut swept = Vec::new();
    for app in cut {
        let Ok(Some(server)) = crate::deploy::Deps::server_of(&ctx.db, &app).await else {
            continue;
        };
        if swept.contains(&server.id) {
            continue;
        }
        swept.push(server.id);
        match backup::dumper_for(ctx, &app).await {
            Ok(d) => sweep(d.as_ref(), &server.name).await,
            Err(e) => {
                tracing::warn!(server = server.name, error = %e, "could not remove leftover drill containers")
            }
        }
    }
    let _ = backup_jobs::Entity::update_many()
        .col_expr(
            backup_jobs::Column::DrillStatus,
            sea_orm::sea_query::Expr::value(Some(FAILED.to_string())),
        )
        .col_expr(
            backup_jobs::Column::DrillNote,
            sea_orm::sea_query::Expr::value(Some(STOPPED.to_string())),
        )
        .filter(backup_jobs::Column::DrillStatus.eq(RUNNING))
        .exec(&ctx.db)
        .await;
}

const STOPPED: &str = "The panel stopped during the drill.";

/// How long removing leftover drill containers from one server may take.
const SWEEP: std::time::Duration = std::time::Duration::from_secs(60);

/// Remove the drill containers `dumper`'s server holds. Only called while
/// no drill runs (at boot, or under [`ONE`]), so none of them is in use.
async fn sweep(dumper: &dyn backup::Dumper, server: &str) {
    if let Err(e) = crate::runtime::within(SWEEP, dumper.sweep_drills()).await {
        tracing::warn!(server, error = %e, "could not remove leftover drill containers");
    }
}

/// Due after a good backup when drills are on and the last one failed,
/// was skipped, never ran, or is `drill_days` old.
#[must_use]
pub fn due(job: &backup_jobs::Model, now: DateTime<Utc>) -> bool {
    job.drill_days > 0
        && match (job.drilled_at, job.drill_status.as_deref()) {
            (None, _) | (Some(_), Some(FAILED | SKIPPED)) => true,
            (Some(at), _) => {
                now - at.with_timezone(&Utc) >= chrono::Duration::days(job.drill_days.into())
            }
        }
}

/// Start a drill of `job` in the background, shown as running at once.
///
/// # Errors
/// No backup to drill yet, or a database failure.
pub async fn start(ctx: &AppContext, job: backup_jobs::Model) -> Result<()> {
    newest(ctx, job.id).await?;
    record(ctx, job.id, RUNNING, "").await?;
    let ctx = ctx.clone();
    tokio::spawn(async move {
        if let Err(e) = run(&ctx, &job).await {
            tracing::warn!(job = job.id, error = %e, "restore drill did not run");
        }
    });
    Ok(())
}

/// The newest good backup of job `job`.
async fn newest(ctx: &AppContext, job: i64) -> Result<backups::Model> {
    backups::Entity::find()
        .filter(backups::Column::JobId.eq(job))
        .filter(backups::Column::Status.eq("done"))
        .order_by_desc(backups::Column::Id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| Error::string("there is no backup to drill yet: back up first"))
}

/// Restore the newest good backup of `job` into a throwaway container,
/// check it, and record the outcome on the job.
///
/// # Errors
/// No backup to drill, or a database failure. A drill that fails is
/// recorded, not returned.
pub async fn run(ctx: &AppContext, job: &backup_jobs::Model) -> Result<backup_jobs::Model> {
    let b = newest(ctx, job.id).await?;
    // Shown as running while it waits for another drill to end.
    record(ctx, job.id, RUNNING, "").await?;
    let _one = ONE.lock().await;
    let dir = backup::data_dir(ctx)?
        .join("drills")
        .join(job.id.to_string());
    let outcome = async {
        tokio::fs::create_dir_all(&dir).await?;
        check(ctx, job, &b, &dir).await
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    let (status, note) = match outcome {
        Ok((status, found)) => (status, format!("Backup #{}: {found}", b.id)),
        Err(e) => {
            tracing::warn!(job = job.id, backup = b.id, error = %e, "restore drill failed");
            (FAILED, format!("Backup #{}: {e}", b.id))
        }
    };
    // Skips in a row: a server that never has room is reported (`health`).
    let skips = match status {
        SKIPPED => {
            backup_jobs::Entity::find_by_id(job.id)
                .one(&ctx.db)
                .await?
                .map_or(0, |j| j.drill_skips)
                + 1
        }
        _ => 0,
    };
    backup_jobs::ActiveModel {
        id: Unchanged(job.id),
        drill_skips: Set(skips),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    record(ctx, job.id, status, &note).await
}

async fn record(
    ctx: &AppContext,
    job: i64,
    status: &str,
    note: &str,
) -> Result<backup_jobs::Model> {
    Ok(backup_jobs::ActiveModel {
        id: Unchanged(job),
        drilled_at: Set(Some(Utc::now().into())),
        drill_status: Set(Some(status.to_string())),
        drill_note: Set((!note.is_empty()).then(|| note.chars().take(500).collect())),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?)
}

/// How the drill went and what the restored backup holds, e.g. (passed,
/// "12 tables"), or (skipped, why); an error when it does not restore.
async fn check(
    ctx: &AppContext,
    job: &backup_jobs::Model,
    b: &backups::Model,
    dir: &Path,
) -> Result<(&'static str, String)> {
    let op = backup::store(ctx)
        .await?
        .ok_or_else(|| Error::string("set up a bucket on the Settings page first"))?;
    let key = backup::backup_key(ctx)?;
    let seal = b.encrypted.then_some(&key);
    let Some(app_id) = job.app_id else {
        let file = dir.join("roolify.db");
        backup::download(&op, &format!("{}roolify.db", b.prefix), &file, seal).await?;
        return Ok((PASSED, sqlite(&file).await?));
    };
    let app = apps::Entity::find_by_id(app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    // The App's own server: its image is there, and so is the restore.
    let dumper = backup::dumper_for(ctx, &app).await?;
    // What a crash left from an earlier drill there goes first, and gives
    // back its disk and memory before they are measured.
    sweep(dumper.as_ref(), "the App's server").await;
    if backup::DUMPED.contains(&app.kind.as_str()) {
        // The restored database takes about the dump's size again on the
        // server, next to the live one: a small server is not filled up.
        let room = dumper.room().await?;
        let need = u64::try_from(b.size.unwrap_or(0))
            .unwrap_or(0)
            .saturating_mul(2);
        if room.disk < need {
            return Ok((
                SKIPPED,
                format!(
                    "not enough free disk on the server to drill it: {} free, {} needed \
                     (twice the backup)",
                    human(room.disk),
                    human(need)
                ),
            ));
        }
        let memory = MEMORY.min(room.memory / 2);
        if memory < MIN_MEMORY {
            return Ok((
                SKIPPED,
                format!(
                    "not enough free memory on the server to drill it: {} free, {} needed",
                    human(room.memory),
                    human(MIN_MEMORY * 2)
                ),
            ));
        }
        let file = dir.join("dump");
        backup::download(&op, &format!("{}dump", b.prefix), &file, seal).await?;
        let found = dumper
            .drill_db(&app.image, &app.kind, &file, memory)
            .await?;
        return Ok((PASSED, found));
    }
    let mut found = Vec::new();
    for v in app_volumes::for_app(&ctx.db, app.id).await? {
        let name = format!("volume-{}.tar.gz", v.name);
        let file = dir.join(&name);
        backup::download(&op, &format!("{}{name}", b.prefix), &file, seal).await?;
        found.push(format!("{}: {}", v.name, dumper.drill_volume(&file).await?));
        let _ = tokio::fs::remove_file(&file).await;
    }
    if found.is_empty() {
        return Err(Error::string("the app has no volumes to restore"));
    }
    Ok((PASSED, found.join(", ")))
}

fn human(bytes: u64) -> String {
    crate::controllers::backups::human_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

/// Open the panel's database read-only: it must pass SQLite's integrity
/// check and hold the panel's tables.
async fn sqlite(file: &Path) -> Result<String> {
    let url = format!("sqlite://{}?mode=ro", file.display());
    let db = sea_orm::Database::connect(&url).await?;
    let one = |sql: &str| {
        sea_orm::Statement::from_string(sea_orm::DatabaseBackend::Sqlite, sql.to_string())
    };
    let integrity: String = db
        .query_one_raw(one("PRAGMA integrity_check"))
        .await?
        .ok_or_else(|| Error::string("the integrity check gave no answer"))?
        .try_get_by_index(0)?;
    if integrity != "ok" {
        return Err(Error::string(&format!(
            "SQLite integrity check: {integrity}"
        )));
    }
    let tables: i64 = db
        .query_one_raw(one(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'users'",
        ))
        .await?
        .and_then(|r| r.try_get_by_index(0).ok())
        .unwrap_or(0);
    if tables == 0 {
        return Err(Error::string("it is not a Roolify panel database"));
    }
    let tables: i64 = db
        .query_one_raw(one(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
        ))
        .await?
        .and_then(|r| r.try_get_by_index(0).ok())
        .unwrap_or(0);
    let _ = db.close().await;
    Ok(format!("{tables} tables, integrity ok"))
}
