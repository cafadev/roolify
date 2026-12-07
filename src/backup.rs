//! Backups to an S3-compatible bucket, and restores from it.
//!
//! A backup is a folder in the bucket, `roolify/<app>/<id>/`, holding one
//! object per thing saved: a logical dump for Postgres, MySQL and MongoDB,
//! a tarball per named volume for everything else (Redis included), and
//! `roolify.db` for the panel itself. Files are written to disk first and
//! streamed to the bucket in parts, so a dump never sits in memory.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use chrono::{DateTime, Timelike, Utc};
use loco_rs::{app::AppContext, Error, Result};
use opendal::Operator;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{
    models::{
        _entities::{apps, backup_jobs, backup_targets, backups, deployments},
        app_volumes,
    },
    secrets::SecretKey,
    settings::Settings,
};

/// Parts of this size go up one at a time: memory stays flat.
const CHUNK: usize = 8 * 1024 * 1024;

/// Databases saved with their own dump tool; other kinds save volumes.
/// The image volume backups and restores run, kept by disk cleanup.
pub const HELPER_IMAGE: &str = "alpine:3.20";
const DUMPED: [&str; 4] = ["postgres", "mysql", "mariadb", "mongodb"];

#[async_trait]
pub trait Dumper: Send + Sync {
    /// Write the database running in `container` to `out`.
    async fn dump_db(&self, container: &str, kind: &str, out: &Path) -> Result<()>;
    /// Load `input` into the database running in `container`.
    async fn restore_db(&self, container: &str, kind: &str, input: &Path) -> Result<()>;
    /// Write the named volume to `out` as a tarball.
    async fn dump_volume(&self, volume: &str, out: &Path) -> Result<()>;
    /// Replace the named volume's contents with the tarball `input`.
    async fn restore_volume(&self, volume: &str, input: &Path) -> Result<()>;
    async fn stop(&self, container: &str) -> Result<()>;
    async fn start(&self, container: &str) -> Result<()>;
}

/// A store handed in by tests (an in-memory bucket).
#[derive(Clone)]
pub struct TestStore(pub Operator);

/// Due when today's scheduled time has passed and the job has not run
/// since it.
#[must_use]
pub fn due(job: &backup_jobs::Model, now: DateTime<Utc>) -> bool {
    let (Ok(h), Ok(m)) = (u32::try_from(job.hour), u32::try_from(job.minute)) else {
        return false;
    };
    let Some(at) = now
        .with_hour(h)
        .and_then(|t| t.with_minute(m))
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
    else {
        return false;
    };
    job.enabled
        && now >= at
        && job
            .last_run_at
            .is_none_or(|last| last.with_timezone(&Utc) < at)
}

/// The bucket backups go to, if one is set up.
///
/// # Errors
/// Database failure or a target opendal refuses.
pub async fn store(ctx: &AppContext) -> Result<Option<Operator>> {
    if let Some(TestStore(op)) = ctx.shared_store.get::<TestStore>() {
        return Ok(Some(op));
    }
    let Some(t) = backup_targets::Entity::find().one(&ctx.db).await? else {
        return Ok(None);
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let secret = key
        .open(&t.secret_sealed)
        .map_err(|_| Error::string("the bucket secret could not be decrypted"))?;
    operator(&t, &secret).map(Some)
}

/// # Errors
/// When opendal refuses the settings.
pub fn operator(t: &backup_targets::Model, secret: &str) -> Result<Operator> {
    let builder = opendal::services::S3::default()
        .endpoint(&t.endpoint)
        .region(&t.region)
        .bucket(&t.bucket)
        .access_key_id(&t.access_key)
        .secret_access_key(secret);
    Operator::new(builder).map_err(|e| Error::string(&format!("S3 settings: {e}")))
}

/// Stream a local file into the bucket. Returns its size.
async fn upload(op: &Operator, key: &str, path: &Path) -> Result<u64> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut w = op
        .writer_with(key)
        .chunk(CHUNK)
        .await
        .map_err(|e| Error::string(&format!("upload {key}: {e}")))?;
    let mut buf = vec![0u8; CHUNK];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        size += n as u64;
        w.write(buf[..n].to_vec())
            .await
            .map_err(|e| Error::string(&format!("upload {key}: {e}")))?;
    }
    w.close()
        .await
        .map_err(|e| Error::string(&format!("upload {key}: {e}")))?;
    Ok(size)
}

/// Stream an object from the bucket into a local file.
async fn download(op: &Operator, key: &str, path: &Path) -> Result<()> {
    let size = op
        .stat(key)
        .await
        .map_err(|e| Error::string(&format!("download {key}: {e}")))?
        .content_length();
    let mut file = tokio::fs::File::create(path).await?;
    let mut at = 0u64;
    while at < size {
        let end = (at + CHUNK as u64).min(size);
        let part = op
            .read_with(key)
            .range(at..end)
            .await
            .map_err(|e| Error::string(&format!("download {key}: {e}")))?;
        file.write_all(&part.to_bytes()).await?;
        at = end;
    }
    file.flush().await?;
    Ok(())
}

/// The container serving an app now, if any.
async fn live_container(db: &DatabaseConnection, app: &apps::Model) -> Result<Option<String>> {
    let Some(id) = app.current_deployment_id else {
        return Ok(None);
    };
    Ok(deployments::Entity::find_by_id(id)
        .one(db)
        .await?
        .and_then(|d| d.container_name))
}

/// The local files one backup of `app` (or of the panel) is made of, as
/// (object name, path).
async fn dump(
    ctx: &AppContext,
    dumper: &dyn Dumper,
    app: Option<&apps::Model>,
    dir: &Path,
) -> Result<Vec<(String, PathBuf)>> {
    let Some(app) = app else {
        let file = dir.join("roolify.db");
        let path = file.display().to_string().replace('\'', "''");
        ctx.db
            .execute_unprepared(&format!("VACUUM INTO '{path}'"))
            .await?;
        return Ok(vec![("roolify.db".into(), file)]);
    };
    if DUMPED.contains(&app.kind.as_str()) {
        let container = live_container(&ctx.db, app)
            .await?
            .ok_or_else(|| Error::string("the database is not running"))?;
        let file = dir.join("dump");
        dumper.dump_db(&container, &app.kind, &file).await?;
        return Ok(vec![("dump".into(), file)]);
    }
    let mut files = Vec::new();
    for v in app_volumes::for_app(&ctx.db, app.id).await? {
        let name = format!("volume-{}.tar.gz", v.name);
        let file = dir.join(&name);
        dumper
            .dump_volume(&app_volumes::docker_name(&app.slug, &v.name), &file)
            .await?;
        files.push((name, file));
    }
    if files.is_empty() {
        return Err(Error::string("nothing to back up: the app has no volumes"));
    }
    Ok(files)
}

fn dumper(ctx: &AppContext) -> Result<Arc<dyn Dumper>> {
    ctx.shared_store
        .get::<Arc<dyn Dumper>>()
        .ok_or_else(|| Error::string("dumper missing"))
}

fn data_dir(ctx: &AppContext) -> Result<PathBuf> {
    Ok(ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?
        .data_dir)
}

/// Drop an app's schedule and backup rows when the app goes. The objects
/// stay in the bucket: the admin removes them there if they want.
///
/// # Errors
/// Database failure.
pub async fn forget_app<C: ConnectionTrait>(db: &C, app_id: i64) -> Result<()> {
    let jobs: Vec<i64> = backup_jobs::Entity::find()
        .filter(backup_jobs::Column::AppId.eq(app_id))
        .all(db)
        .await?
        .into_iter()
        .map(|j| j.id)
        .collect();
    backups::Entity::delete_many()
        .filter(backups::Column::JobId.is_in(jobs.clone()))
        .exec(db)
        .await?;
    backup_jobs::Entity::delete_many()
        .filter(backup_jobs::Column::Id.is_in(jobs))
        .exec(db)
        .await?;
    Ok(())
}

/// Run `job` now: dump, upload, record, then drop backups beyond `keep`.
/// A failure is recorded on the backup row; nothing failed counts toward
/// retention.
///
/// # Errors
/// No bucket set up, or a database failure.
/// Why backups refuse a component on another server.
pub const REMOTE_BACKUP: &str =
    "Backups work on the panel host only: this App runs on another server.";

/// Backups reach containers and volumes through the panel host's Docker:
/// a component on another server is refused, never confused with a local
/// container of the same name.
async fn on_panel_host(ctx: &AppContext, app: &apps::Model) -> Result<()> {
    match crate::deploy::Deps::server_of(&ctx.db, app).await? {
        Some(_) => Err(Error::BadRequest(REMOTE_BACKUP.into())),
        None => Ok(()),
    }
}

pub async fn run(ctx: &AppContext, job: &backup_jobs::Model) -> Result<backups::Model> {
    // Counted as a run even when it cannot start: a missing bucket is
    // reported once a day, not every minute.
    backup_jobs::ActiveModel {
        id: Unchanged(job.id),
        last_run_at: Set(Some(Utc::now().into())),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    let op = store(ctx)
        .await?
        .ok_or_else(|| Error::string("set up a bucket on the Settings page first"))?;
    let app = match job.app_id {
        Some(id) => Some(
            apps::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
                .ok_or(Error::NotFound)?,
        ),
        None => None,
    };
    if let Some(a) = &app {
        on_panel_host(ctx, a).await?;
    }
    let folder = app
        .as_ref()
        .map_or("panel", |a| a.slug.as_str())
        .to_string();
    let row = backups::ActiveModel {
        job_id: Set(job.id),
        prefix: Set(String::new()),
        status: Set("running".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    let prefix = format!("roolify/{folder}/{}/", row.id);

    let dir = data_dir(ctx)?.join("backups").join(row.id.to_string());
    let outcome = async {
        tokio::fs::create_dir_all(&dir).await?;
        let files = dump(ctx, dumper(ctx)?.as_ref(), app.as_ref(), &dir).await?;
        let mut size = 0;
        for (name, path) in files {
            // A tool that exits 0 with nothing written is not a backup.
            if tokio::fs::metadata(&path).await?.len() == 0 {
                return Err(Error::string(&format!("{name} came out empty")));
            }
            size += upload(&op, &format!("{prefix}{name}"), &path).await?;
        }
        Ok::<u64, Error>(size)
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;

    let mut done = backups::ActiveModel {
        id: Unchanged(row.id),
        prefix: Set(prefix.clone()),
        finished_at: Set(Some(Utc::now().into())),
        ..Default::default()
    };
    match outcome {
        Ok(size) => {
            done.status = Set("done".into());
            done.size = Set(Some(i64::try_from(size).unwrap_or(i64::MAX)));
        }
        Err(e) => {
            // Whatever made it up is not a backup: take it away again.
            let _ = op.delete_with(&prefix).recursive(true).await;
            done.status = Set("failed".into());
            done.error = Set(Some(e.to_string()));
        }
    }
    let saved = done.update(&ctx.db).await?;
    if saved.status == "done" {
        prune(ctx, &op, job).await?;
    } else {
        failed(
            ctx,
            app.as_ref(),
            saved.error.as_deref().unwrap_or_default(),
        )
        .await;
    }
    Ok(saved)
}

/// Keep the newest `keep` finished backups of `job`; remove the rest,
/// object first, so a row never points at nothing.
async fn prune(ctx: &AppContext, op: &Operator, job: &backup_jobs::Model) -> Result<()> {
    let keep = usize::try_from(job.keep.max(1)).unwrap_or(1);
    let old = backups::Entity::find()
        .filter(backups::Column::JobId.eq(job.id))
        .filter(backups::Column::Status.eq("done"))
        .order_by_desc(backups::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .skip(keep);
    for b in old {
        op.delete_with(&b.prefix)
            .recursive(true)
            .await
            .map_err(|e| Error::string(&format!("remove {}: {e}", b.prefix)))?;
        backups::Entity::delete_by_id(b.id).exec(&ctx.db).await?;
    }
    Ok(())
}

/// Components with a restore under way. A second restore of the same one
/// would write over the first while it runs.
static RESTORING: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<i64>>> =
    std::sync::LazyLock::new(Default::default);

/// Held while a component's restore runs; dropping it frees the component.
#[derive(Debug)]
pub struct Restoring(i64);

/// Whether a restore of component `app_id` runs now: it may be stopped.
#[must_use]
pub fn restoring(app_id: i64) -> bool {
    RESTORING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&app_id)
}

impl Restoring {
    /// Claims `app_id` for a restore; `None` while another one runs.
    #[must_use]
    pub fn begin(app_id: i64) -> Option<Self> {
        let claimed = RESTORING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(app_id);
        // Built only once claimed: dropping a Restoring frees its component.
        claimed.then(|| Self(app_id))
    }
}

impl Drop for Restoring {
    fn drop(&mut self) {
        RESTORING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Restore backup `id` in a task of its own that holds `claim` until the
/// work ends, and wait for it. A cancelled request (Stop, reload) drops only
/// the wait: the restore still finishes, restarts the App, and only then
/// frees the component for another restore.
///
/// # Errors
/// What [`restore`] returns, or the task failing.
pub async fn restore_detached(ctx: &AppContext, id: i64, claim: Restoring) -> Result<()> {
    let ctx = ctx.clone();
    tokio::spawn(async move {
        let _claim = claim;
        restore(&ctx, id).await
    })
    .await
    .map_err(|e| Error::string(&format!("the restore stopped: {e}")))?
}

/// Put backup `id` back into its app: load the dump into the running
/// database, or stop the app, refill its volumes and start it again.
///
/// # Errors
/// No bucket, an unknown backup, or any step failing.
pub async fn restore(ctx: &AppContext, id: i64) -> Result<()> {
    let op = store(ctx)
        .await?
        .ok_or_else(|| Error::string("set up a bucket on the Settings page first"))?;
    let b = backups::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .filter(|b| b.status == "done")
        .ok_or(Error::NotFound)?;
    let job = backup_jobs::Entity::find_by_id(b.job_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let app = apps::Entity::find_by_id(job.app_id.ok_or_else(|| {
        Error::string("the panel's own database cannot be restored from the panel itself yet")
    })?)
    .one(&ctx.db)
    .await?
    .ok_or(Error::NotFound)?;
    on_panel_host(ctx, &app).await?;
    let dumper = dumper(ctx)?;
    let dir = data_dir(ctx)?.join("restores").join(id.to_string());
    tokio::fs::create_dir_all(&dir).await?;
    let outcome = async {
        let container = live_container(&ctx.db, &app).await?;
        if DUMPED.contains(&app.kind.as_str()) {
            let container =
                container.ok_or_else(|| Error::string("the database is not running"))?;
            let file = dir.join("dump");
            download(&op, &format!("{}dump", b.prefix), &file).await?;
            return dumper.restore_db(&container, &app.kind, &file).await;
        }
        if let Some(c) = &container {
            dumper.stop(c).await?;
        }
        let mut result = Ok(());
        for v in app_volumes::for_app(&ctx.db, app.id).await? {
            let name = format!("volume-{}.tar.gz", v.name);
            let file = dir.join(&name);
            result = async {
                download(&op, &format!("{}{name}", b.prefix), &file).await?;
                dumper
                    .restore_volume(&app_volumes::docker_name(&app.slug, &v.name), &file)
                    .await
            }
            .await;
            if result.is_err() {
                break;
            }
        }
        // The app comes back either way: a half restore beats an outage.
        if let Some(c) = &container {
            dumper.start(c).await?;
        }
        result
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    outcome
}

/// Every minute, run the jobs that are due, one after another.
pub fn spawn_scheduler(ctx: AppContext) {
    tokio::spawn(async move {
        // A backup the last run of the panel left half done is not one.
        let _ = backups::Entity::update_many()
            .col_expr(backups::Column::Status, "failed".into())
            .col_expr(
                backups::Column::Error,
                Some("the panel stopped during the backup".to_string()).into(),
            )
            .filter(backups::Column::Status.eq("running"))
            .exec(&ctx.db)
            .await;
        loop {
            let now = Utc::now();
            let wait = 60 - u64::from(now.second());
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            run_due(&ctx, Utc::now()).await;
        }
    });
}

/// Run each job due at `now`, one after another. A job that cannot even
/// start (no bucket, a component on another server) is reported like a
/// failed backup.
pub async fn run_due(ctx: &AppContext, now: DateTime<Utc>) {
    let Ok(jobs) = backup_jobs::Entity::find().all(&ctx.db).await else {
        return;
    };
    for job in jobs.iter().filter(|j| due(j, now)) {
        let Err(e) = run(ctx, job).await else {
            continue;
        };
        tracing::warn!(job = job.id, error = %e, "backup did not run");
        let app = match job.app_id {
            Some(id) => apps::Entity::find_by_id(id)
                .one(&ctx.db)
                .await
                .ok()
                .flatten(),
            None => None,
        };
        failed(ctx, app.as_ref(), &e.to_string()).await;
    }
}

/// Tell the channels a backup of `app` (the panel for `None`) failed.
async fn failed(ctx: &AppContext, app: Option<&apps::Model>, why: &str) {
    let folder = app.map_or("panel", |a| a.slug.as_str());
    let page = app.map_or_else(
        || "/settings".to_string(),
        |a| format!("/apps/{}/settings", a.slug),
    );
    let url = crate::settings::Settings::from_ctx(ctx)
        .ok()
        .and_then(|s| crate::notify::panel_url(&s))
        .map(|u| format!("{u}{page}"));
    crate::notify::notify(
        ctx,
        crate::notify::Message {
            event: crate::notify::Event::BackupFailed,
            title: format!("Backup of {folder} failed"),
            text: why.chars().take(500).collect(),
            url,
        },
    )
    .await;
}

/// The real dumper: the docker CLI, with stdout and stdin on files.
pub struct CliDumper;

async fn docker(args: &[&str], stdin: Option<&Path>, stdout: Option<&Path>) -> Result<()> {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new("docker");
    // A child never outlives what waits on it, a panel shutdown included.
    cmd.kill_on_drop(true);
    // A dump's output also passes through the log driver: cap it too.
    match args.split_first() {
        Some((&"run", rest)) => cmd.arg("run").args(crate::engine::log_flags()).args(rest),
        _ => cmd.args(args),
    };
    cmd.stderr(Stdio::piped());
    cmd.stdin(match stdin {
        Some(p) => Stdio::from(std::fs::File::open(p)?),
        None => Stdio::null(),
    });
    cmd.stdout(match stdout {
        Some(p) => Stdio::from(std::fs::File::create(p)?),
        None => Stdio::null(),
    });
    // spawn + wait_with_output, not output(): output() would replace the
    // file handed in as stdout with a pipe.
    let out = cmd
        .spawn()
        .map_err(|e| Error::string(&format!("could not run docker: {e}")))?
        .wait_with_output()
        .await
        .map_err(|e| Error::string(&format!("docker: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(Error::string(
            err.lines().last().unwrap_or("docker failed").trim(),
        ))
    }
}

/// Shell snippets run inside the database container. Passwords come from
/// the container's own environment, never from the panel's argv.
fn dump_script(kind: &str) -> &'static str {
    match kind {
        "postgres" => "pg_dump -Fc -U postgres postgres",
        "mysql" => "mysqldump -uroot -p\"$MYSQL_ROOT_PASSWORD\" --single-transaction --all-databases",
        "mariadb" => "mariadb-dump -uroot -p\"$MARIADB_ROOT_PASSWORD\" --single-transaction --all-databases",
        _ => "mongodump --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive",
    }
}

fn restore_script(kind: &str) -> &'static str {
    match kind {
        "postgres" => "pg_restore --clean --if-exists -U postgres -d postgres",
        "mysql" => "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        "mariadb" => "mariadb -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        _ => "mongorestore --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive --drop",
    }
}

#[async_trait]
impl Dumper for CliDumper {
    async fn dump_db(&self, container: &str, kind: &str, out: &Path) -> Result<()> {
        docker(
            &["exec", container, "sh", "-c", dump_script(kind)],
            None,
            Some(out),
        )
        .await
    }

    async fn restore_db(&self, container: &str, kind: &str, input: &Path) -> Result<()> {
        docker(
            &["exec", "-i", container, "sh", "-c", restore_script(kind)],
            Some(input),
            None,
        )
        .await
    }

    async fn dump_volume(&self, volume: &str, out: &Path) -> Result<()> {
        let mount = format!("{volume}:/v:ro");
        docker(
            &[
                "run",
                "--rm",
                "-v",
                &mount,
                HELPER_IMAGE,
                "tar",
                "czf",
                "-",
                "-C",
                "/v",
                ".",
            ],
            None,
            Some(out),
        )
        .await
    }

    async fn restore_volume(&self, volume: &str, input: &Path) -> Result<()> {
        let mount = format!("{volume}:/v");
        docker(
            &[
                "run",
                "--rm",
                "-i",
                "-v",
                &mount,
                HELPER_IMAGE,
                "sh",
                "-c",
                "find /v -mindepth 1 -delete && tar xzf - -C /v",
            ],
            Some(input),
            None,
        )
        .await
    }

    async fn stop(&self, container: &str) -> Result<()> {
        docker(&["stop", container], None, None).await
    }

    async fn start(&self, container: &str) -> Result<()> {
        docker(&["start", container], None, None).await
    }
}

/// What `restore_panel` puts back, and where.
#[derive(Debug, Clone)]
pub struct PanelRestore {
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
    /// The recovery key install.sh printed: base64 of secret.key.
    pub recovery_key: String,
    /// A backup id; the newest when `None`.
    pub from: Option<String>,
    /// The current database already holds apps.
    pub has_data: bool,
    pub force: bool,
}

/// Put a panel backup and the recovery key in place, on a stopped panel.
/// Returns the backup id used.
///
/// # Errors
/// A bad key, no such backup, a panel with data and no `force`, or I/O.
pub async fn restore_panel(op: &Operator, p: &PanelRestore) -> Result<String> {
    use base64::Engine as _;
    use std::os::unix::fs::OpenOptionsExt;
    let key = base64::engine::general_purpose::STANDARD
        .decode(p.recovery_key.trim())
        .ok()
        .filter(|k| k.len() == 32)
        .ok_or_else(|| Error::string("the recovery key must be base64 of 32 bytes"))?;
    if p.has_data && !p.force {
        return Err(Error::string(
            "this panel already has apps; add force:true to replace its database",
        ));
    }
    let id = match &p.from {
        Some(id) => id.clone(),
        None => op
            .list("roolify/panel/")
            .await
            .map_err(|e| Error::string(&format!("list the bucket: {e}")))?
            .into_iter()
            .filter_map(|e| e.name().trim_end_matches('/').parse::<u64>().ok())
            .max()
            .ok_or_else(|| Error::string("no panel backup in this bucket"))?
            .to_string(),
    };
    let staged = p.db_path.with_extension("restore");
    download(op, &format!("roolify/panel/{id}/roolify.db"), &staged).await?;
    for ext in ["db-wal", "db-shm"] {
        let _ = tokio::fs::remove_file(p.db_path.with_extension(ext)).await;
    }
    // What was here stays beside it as .old, in case the key was wrong.
    if p.db_path.exists() {
        tokio::fs::rename(&p.db_path, p.db_path.with_extension("db.old")).await?;
    }
    tokio::fs::rename(&staged, &p.db_path).await?;
    let key_path = p.data_dir.join("secret.key");
    if key_path.exists() {
        std::fs::rename(&key_path, p.data_dir.join("secret.key.old"))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key_path)?;
    std::io::Write::write_all(&mut f, &key)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn mariadb_uses_its_own_client_names() {
        // MariaDB 11 images no longer ship the mysqldump and mysql names.
        assert!(super::dump_script("mariadb").starts_with("mariadb-dump "));
        assert!(super::restore_script("mariadb").starts_with("mariadb "));
        assert!(super::dump_script("mariadb").contains("$MARIADB_ROOT_PASSWORD"));
    }
}
