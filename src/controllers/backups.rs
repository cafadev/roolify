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
    let drill = serde_json::json!({
        "every": job.drill_days,
        "state": job.drill_status.as_deref().unwrap_or("never"),
        "at": job.drilled_at.map(|t| t.format("%Y-%m-%d %H:%M").to_string()),
        "note": job.drill_note,
    });
    let has_backup = list.iter().any(|b| b.status == "done");
    let target = backup_targets::Entity::find().one(&ctx.db).await?;
    let has_target = target.is_some() || ctx.shared_store.contains::<backup::TestStore>();
    let in_clear = target.as_ref().is_some_and(|t| in_clear(&t.endpoint));
    Ok(serde_json::json!({
        "job": job,
        "time": format!("{:02}:{:02}", job.hour, job.minute),
        "list": rows,
        "drill": drill,
        "has_backup": has_backup,
        "has_target": has_target,
        "target": target,
        "in_clear": in_clear,
    }))
}

/// An `http://` endpoint not on this machine or a private network: its
/// password or key crosses the internet readable, and whoever reads it
/// can replace or delete every backup. A host name is not resolved, so it
/// counts as public.
#[must_use]
pub fn in_clear(endpoint: &str) -> bool {
    let endpoint = endpoint.trim();
    let Some(rest) = endpoint
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &endpoint[7..])
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    let private = match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    };
    !private
}

/// 1536 bytes reads "1.5 KB".
#[allow(clippy::cast_precision_loss)]
pub fn human_size(bytes: i64) -> String {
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
    /// `s3` (the default), `sftp` or `webdav`.
    #[serde(default)]
    pub kind: String,
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    /// The bucket for S3; the folder for SFTP and WebDAV.
    #[serde(default)]
    pub bucket: String,
    /// The access key for S3; the user for SFTP and WebDAV.
    pub access_key: String,
    /// The S3 secret key or the WebDAV password. Empty keeps the stored one.
    #[serde(default)]
    pub secret: String,
}

/// `host` or `host:port`, nothing `ssh` could take for an option.
fn sftp_host(endpoint: &str) -> bool {
    let (host, port) = endpoint.split_once(':').unwrap_or((endpoint, "22"));
    !host.is_empty()
        && !host.starts_with(['-', '.'])
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// A login name `ssh` takes as it is.
fn sftp_user(user: &str) -> bool {
    !user.is_empty()
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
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
    let kind = match form.kind.trim() {
        "" => "s3",
        k => k,
    };
    // A secret saved for another kind is no use to this one.
    let same_kind = existing.as_ref().is_some_and(|t| t.kind == kind);
    let endpoint = form.endpoint.trim();
    let user = form.access_key.trim();
    let mut errors = FormErrors::new();
    match kind {
        "s3" => {
            if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
                errors.insert(
                    "endpoint",
                    "Use the bucket service's URL, like https://s3.amazonaws.com.".into(),
                );
            }
            if user.is_empty() {
                errors.insert("access_key", "Access key is required.".into());
            }
            if form.secret.is_empty() && !same_kind {
                errors.insert("secret", "Secret key is required.".into());
            }
        }
        "sftp" => {
            if !sftp_host(endpoint) {
                errors.insert(
                    "endpoint",
                    "Use the SFTP server's host, with :port when it is not 22.".into(),
                );
            }
            if !sftp_user(user) {
                errors.insert(
                    "access_key",
                    "Use the SFTP user's name: letters, digits, dot, dash or underscore.".into(),
                );
            }
        }
        "webdav" => {
            if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
                errors.insert(
                    "endpoint",
                    "Use the WebDAV URL, like https://cloud.example.com/remote.php/dav/files/me."
                        .into(),
                );
            }
            if user.is_empty() {
                errors.insert("access_key", "User is required.".into());
            }
            if form.secret.is_empty() && !same_kind {
                errors.insert("secret", "Password is required.".into());
            }
        }
        _ => {
            errors.insert("kind", "Choose S3, SFTP or WebDAV.".into());
        }
    }
    if kind == "s3" && form.bucket.trim().is_empty() {
        errors.insert("bucket", "Bucket is required.".into());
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
    let region = match (kind, form.region.trim()) {
        ("s3", "") => "us-east-1",
        ("s3", r) => r,
        _ => "",
    };
    let mut row = match existing {
        Some(t) => t.into(),
        None => <backup_targets::ActiveModel as Default>::default(),
    };
    if kind == "sftp" {
        // The panel's own key pair: the private half never leaves it, and
        // the server keeps trusting the same key when the form is saved again.
        if !same_kind {
            let builder = ctx
                .shared_store
                .get::<std::sync::Arc<dyn crate::builder::Builder>>()
                .ok_or_else(|| Error::string("builder missing"))?;
            let (private, public) = builder.keygen("roolify-backups").await?;
            row.secret_sealed = Set(key.seal(&private));
            row.public_key = Set(Some(public.trim().to_string()));
        }
    } else {
        row.public_key = Set(None);
        if !form.secret.is_empty() {
            row.secret_sealed = Set(key.seal(&form.secret));
        }
    }
    row.kind = Set(kind.to_string());
    row.endpoint = Set(endpoint.to_string());
    row.region = Set(region.to_string());
    row.bucket = Set(form.bucket.trim().to_string());
    row.access_key = Set(user.to_string());
    row.save(&ctx.db).await?;
    super::navigate(&headers, "/settings#backups")
}

/// Write and delete a tiny object, so a wrong key shows up now, not at 3 am.
async fn check_target(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let notice = match backup::store(&ctx).await {
        Ok(Some(op)) => {
            let key = "roolify/.check";
            match op.write(key, "ok").await {
                Ok(_) => {
                    let _ = op.delete(key).await;
                    "The backup storage works: Roolify wrote and removed a test object.".to_string()
                }
                Err(e) => format!("The backup storage refused a test write: {e}"),
            }
        }
        Ok(None) => "Save the backup storage first.".to_string(),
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
    /// Days between restore drills, 0 for none; empty keeps the current.
    #[serde(default)]
    pub drill_days: String,
}

/// The app a form names (empty: the panel) and the page to go back to.
/// The component a backup form names, within the member's projects; none
/// for the panel's own backup, which needs every project in reach.
async fn owner(ctx: &AppContext, slug: &str) -> Result<(Option<apps::Model>, String)> {
    let access = crate::scope::current();
    if slug.is_empty() {
        if !access.allows(crate::scope::NO_PROJECT) {
            return Err(Error::NotFound);
        }
        return Ok((None, "/settings#backups".into()));
    }
    let app = crate::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .filter(|a| access.allows(a.project_id))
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
    let drill_days = match form.drill_days.trim() {
        "" => job.drill_days,
        d => d
            .parse::<i32>()
            .ok()
            .filter(|d| (0..=365).contains(d))
            .ok_or_else(|| Error::BadRequest("Drill every 0 (never) to 365 days.".into()))?,
    };
    backup_jobs::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(job.id),
        hour: Set(h),
        minute: Set(m),
        keep: Set(keep),
        drill_days: Set(drill_days),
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

/// Restore the newest backup into a throwaway container now; the page
/// shows the drill running until it ends.
async fn drill_now(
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
    crate::drill::start(&ctx, job)
        .await
        .map_err(|e| Error::BadRequest(e.to_string()))?;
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
        .add("/backups/drill", post(drill_now))
        .add("/backups/{id}/restore", post(restore))
}
