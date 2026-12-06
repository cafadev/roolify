//! Backup pages: the bucket on the panel's Settings, and a schedule, a
//! "back up now" and restores for the panel and for each app with data.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;

use crate::views::Views;
use sea_orm::{QueryOrder, QuerySelect};
use serde::Deserialize;

use crate::{
    backup,
    models::{
        _entities::{apps, backup_jobs, backup_targets, backups},
        apps::FormErrors,
    },
    secrets::SecretKey,
};

/// An app's backup schedule (or the panel's, for `None`), made on first
/// use: off, daily at 03:00 UTC, keeping 7.
///
/// # Errors
/// Database failure.
pub async fn job_for(db: &DatabaseConnection, app_id: Option<i64>) -> Result<backup_jobs::Model> {
    let found = backup_jobs::Entity::find()
        .filter(match app_id {
            Some(id) => backup_jobs::Column::AppId.eq(id),
            None => backup_jobs::Column::AppId.is_null(),
        })
        .one(db)
        .await?;
    if let Some(j) = found {
        return Ok(j);
    }
    Ok(backup_jobs::ActiveModel {
        app_id: Set(app_id),
        hour: Set(3),
        minute: Set(0),
        keep: Set(7),
        enabled: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// What the backup section of a page shows.
///
/// # Errors
/// Database failure.
pub async fn section(ctx: &AppContext, app_id: Option<i64>) -> Result<serde_json::Value> {
    let job = job_for(&ctx.db, app_id).await?;
    let list = backups::Entity::find()
        .filter(backups::Column::JobId.eq(job.id))
        .order_by_desc(backups::Column::Id)
        .limit(10)
        .all(&ctx.db)
        .await?;
    let rows: Vec<_> = list
        .iter()
        .map(|b| {
            serde_json::json!({
                "id": b.id, "status": b.status, "error": b.error,
                "size": b.size.map(human_size),
                "at": b.created_at.format("%Y-%m-%d %H:%M").to_string(),
            })
        })
        .collect();
    let target = backup_targets::Entity::find().one(&ctx.db).await?;
    let has_target = target.is_some() || ctx.shared_store.contains::<backup::TestStore>();
    Ok(serde_json::json!({
        "job": job,
        "time": format!("{:02}:{:02}", job.hour, job.minute),
        "list": rows,
        "has_target": has_target,
        "target": target,
    }))
}

/// 1536 bytes reads "1.5 KB".
#[allow(clippy::cast_precision_loss)]
fn human_size(bytes: i64) -> String {
    let units = ["B", "KB", "MB", "GB"];
    let mut n = bytes as f64;
    let mut u = 0;
    while n >= 1024.0 && u < units.len() - 1 {
        n /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{n:.1} {}", units[u])
    }
}

#[derive(Deserialize)]
pub struct TargetForm {
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    /// Empty keeps the stored secret.
    #[serde(default)]
    pub secret: String,
}

async fn save_target(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Form(form): Form<TargetForm>,
) -> Result<Response> {
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let existing = backup_targets::Entity::find().one(&ctx.db).await?;
    let mut errors = FormErrors::new();
    let endpoint = form.endpoint.trim();
    if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
        errors.insert(
            "endpoint",
            "Use the bucket service's URL, like https://s3.amazonaws.com.".into(),
        );
    }
    if form.bucket.trim().is_empty() {
        errors.insert("bucket", "Bucket is required.".into());
    }
    if form.access_key.trim().is_empty() {
        errors.insert("access_key", "Access key is required.".into());
    }
    if form.secret.is_empty() && existing.is_none() {
        errors.insert("secret", "Secret key is required.".into());
    }
    if !errors.is_empty() {
        let first = errors.values().next().cloned().unwrap_or_default();
        return super::settings::bucket_form(
            &ctx,
            &v,
            Some(&first),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let region = match form.region.trim() {
        "" => "us-east-1",
        r => r,
    };
    let mut row = match existing {
        Some(t) => t.into(),
        None => <backup_targets::ActiveModel as Default>::default(),
    };
    row.endpoint = Set(endpoint.to_string());
    row.region = Set(region.to_string());
    row.bucket = Set(form.bucket.trim().to_string());
    row.access_key = Set(form.access_key.trim().to_string());
    if !form.secret.is_empty() {
        row.secret_sealed = Set(key.seal(&form.secret));
    }
    row.save(&ctx.db).await?;
    super::navigate(&headers, "/settings#backups")
}

/// Write and delete a tiny object, so a wrong key shows up now, not at 3 am.
async fn check_target(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let notice = match backup::store(&ctx).await {
        Ok(Some(op)) => {
            let key = "roolify/.check";
            match op.write(key, "ok").await {
                Ok(_) => {
                    let _ = op.delete(key).await;
                    "The bucket works: Roolify wrote and removed a test object.".to_string()
                }
                Err(e) => format!("The bucket refused a test write: {e}"),
            }
        }
        Ok(None) => "Save a bucket first.".to_string(),
        Err(e) => e.to_string(),
    };
    super::settings::view(&ctx, &v, Some(&notice), StatusCode::OK).await
}

#[derive(Deserialize)]
pub struct ScheduleForm {
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub keep: String,
    #[serde(default)]
    pub enabled: Option<String>,
}

/// The app a form names (empty: the panel) and the page to go back to.
async fn owner(ctx: &AppContext, slug: &str) -> Result<(Option<apps::Model>, String)> {
    if slug.is_empty() {
        return Ok((None, "/settings#backups".into()));
    }
    let app = crate::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)?;
    let back = format!("/apps/{}/settings#backups", app.slug);
    Ok((Some(app), back))
}

async fn schedule(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    headers: HeaderMap,
    Form(form): Form<ScheduleForm>,
) -> Result<Response> {
    let (app, back) = owner(&ctx, form.app.trim()).await?;
    if let Some(r) = app
        .as_ref()
        .and_then(|a| super::session::locked(member.0.role(), a))
    {
        return Ok(r);
    }
    let job = job_for(&ctx.db, app.as_ref().map(|a| a.id)).await?;
    let (h, m) = form
        .time
        .split_once(':')
        .and_then(|(h, m)| Some((h.parse::<i32>().ok()?, m.parse::<i32>().ok()?)))
        .filter(|(h, m)| (0..24).contains(h) && (0..60).contains(m))
        .ok_or_else(|| Error::BadRequest("Use a time like 03:00.".into()))?;
    let keep = form
        .keep
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|k| (1..=90).contains(k))
        .ok_or_else(|| Error::BadRequest("Keep between 1 and 90 backups.".into()))?;
    backup_jobs::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(job.id),
        hour: Set(h),
        minute: Set(m),
        keep: Set(keep),
        enabled: Set(form.enabled.is_some()),
        // The first run is the next slot to come, not a catch-up right now.
        last_run_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    super::navigate(&headers, &back)
}

#[derive(Deserialize)]
pub struct NowForm {
    #[serde(default)]
    pub app: String,
}

/// Start a backup and go back to the list, where it shows as running.
async fn now(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    headers: HeaderMap,
    Form(form): Form<NowForm>,
) -> Result<Response> {
    let (app, back) = owner(&ctx, form.app.trim()).await?;
    if let Some(r) = app
        .as_ref()
        .and_then(|a| super::session::locked(member.0.role(), a))
    {
        return Ok(r);
    }
    let job = job_for(&ctx.db, app.as_ref().map(|a| a.id)).await?;
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        if let Err(e) = backup::run(&ctx2, &job).await {
            tracing::warn!(job = job.id, error = %e, "backup did not run");
        }
    });
    super::navigate(&headers, &back)
}

#[derive(Deserialize)]
pub struct RestoreForm {
    #[serde(default)]
    pub confirm: String,
}

/// Restore after the admin typed the app's name.
async fn restore(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
    member: super::session::Member,
    headers: HeaderMap,
    Form(form): Form<RestoreForm>,
) -> Result<Response> {
    let b = backups::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let job = backup_jobs::Entity::find_by_id(b.job_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let app = apps::Entity::find_by_id(job.app_id.ok_or(Error::NotFound)?)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let notice = if form.confirm.trim() != app.slug {
        Some(format!("Type {} to restore this backup.", app.slug))
    } else if let Some(claim) = backup::Restoring::begin(app.id) {
        match backup::restore_detached(&ctx, id, claim).await {
            Ok(()) => None,
            Err(e) => Some(format!("The restore failed: {e}")),
        }
    } else {
        Some(format!("A restore is already running for {}.", app.slug))
    };
    match notice {
        None => super::navigate(&headers, &format!("/apps/{}/settings#backups", app.slug)),
        Some(n) => super::apps::settings_page(&ctx, &v, &app, Some(&n)).await,
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/backups/target", post(save_target))
        .add("/settings/backups/check", post(check_target))
        .add("/backups/schedule", post(schedule))
        .add("/backups/now", post(now))
        .add("/backups/{id}/restore", post(restore))
}
