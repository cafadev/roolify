//! Backups to an S3-compatible bucket, and restores from it.
//!
//! A backup is a folder in the bucket, `roolify/<app>/<id>/`, holding one
//! object per thing saved: a logical dump for Postgres, MySQL and MongoDB,
//! a tarball per named volume for everything else (Redis included), and
//! `roolify.db` for the panel itself. Files are written to disk first and
//! streamed to the bucket in parts, so a dump never sits in memory.
//!
//! The bucket can be S3, an SFTP server or a WebDAV server, all through
//! opendal. WebDAV takes one write per object, so there an object is
//! stored as numbered parts (`dump.000`, `dump.001`, ...). Every object is
//! encrypted in the panel before it leaves: the storage only ever holds
//! ciphertext (see [`BackupKey`]).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm,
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
        _entities::{apps, backup_jobs, backup_targets, backups, deployments, dump_imports},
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
pub(crate) const DUMPED: [&str; 4] = ["postgres", "mysql", "mariadb", "mongodb"];

#[async_trait]
pub trait Dumper: Send + Sync {
    /// This dumper aimed at the Docker at `docker_host` (a `DOCKER_HOST`
    /// value): a remote server's, through its SSH connection.
    fn on(&self, docker_host: &str) -> Arc<dyn Dumper>;
    /// Write the database running in `container` to `out`.
    async fn dump_db(&self, container: &str, kind: &str, out: &Path) -> Result<()>;
    /// Load `input` into the database running in `container`.
    async fn restore_db(&self, container: &str, kind: &str, input: &Path) -> Result<()>;
    /// Write the named volume to `out` as a tarball.
    async fn dump_volume(&self, volume: &str, out: &Path) -> Result<()>;
    /// Replace the named volume's contents with the tarball `input`.
    async fn restore_volume(&self, volume: &str, input: &Path) -> Result<()>;
    /// Pipe `input` into the shell snippet `script`, run inside `container`.
    async fn load(&self, container: &str, script: &str, input: &Path) -> Result<()>;
    async fn stop(&self, container: &str) -> Result<()>;
    async fn start(&self, container: &str) -> Result<()>;
    /// Load the dump `input` of `kind` into a throwaway container of
    /// `image` with no network, one CPU and `memory` bytes, check it, and
    /// remove the container. Returns what the check found, like "12 tables".
    async fn drill_db(&self, image: &str, kind: &str, input: &Path, memory: u64) -> Result<String>;
    /// Read the volume tarball `input` whole in a throwaway container with
    /// no network. Returns what it holds, like "1204 files".
    async fn drill_volume(&self, input: &Path) -> Result<String>;
    /// Remove the throwaway containers a stopped panel left behind.
    async fn sweep_drills(&self) -> Result<()>;
    /// Free disk under Docker's data and free memory on the server.
    async fn room(&self) -> Result<Room>;
    /// The running containers without a `roolify.app` label, as (name, image).
    async fn foreign(&self) -> Result<Vec<(String, String)>>;
    /// Pipe the stdout of `dump` run in container `from` into `load` run in
    /// container `to`, and stop past `cap` bytes. Returns the bytes copied.
    async fn pipe(&self, from: &str, dump: &str, to: &str, load: &str, cap: u64) -> Result<u64>;
    /// Run the shell snippet `script` in `container` and return its stdout.
    async fn probe(&self, container: &str, script: &str) -> Result<String>;
}

/// What a server has free, in bytes.
#[derive(Debug, Clone, Copy)]
pub struct Room {
    /// On the filesystem that holds Docker's containers and volumes.
    pub disk: u64,
    /// `MemAvailable`.
    pub memory: u64,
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

/// The master key backups are sealed with: the panel's secret key, so
/// whoever holds the recovery key can open them, and nobody else.
///
/// An object is a header, then the file in segments of [`CHUNK`] bytes. The
/// header is `MAGIC`, the format version, the id of the master key and a
/// random 32-byte salt. Each object has a key of its own, HKDF-SHA256 of the
/// master and the salt, so no two objects share a key and a nonce never
/// repeats. Each segment is sealed with AES-256-GCM under its number and a
/// last-segment flag (the STREAM construction), with the whole header and
/// the object's name as associated data. A changed byte (header included),
/// a reordered, dropped or added segment, or an object moved to another
/// name is refused.
#[derive(Clone)]
pub struct BackupKey(SecretKey);

/// What an encrypted backup object starts with.
const MAGIC: &[u8; 14] = b"roolify-backup";
/// The object format: the layout above.
const VERSION: u8 = 1;
/// Which master key sealed an object: 1 is the recovery key. A future key
/// rotation adds ids, so objects sealed under an older key still open.
const KEY_ID: u8 = 1;
const SALT: usize = 32;
const HEADER: usize = MAGIC.len() + 2 + SALT;
const TAG: usize = 16;
/// What HKDF expands an object's AES-256-GCM key for. Any other primitive
/// gets a label of its own: no key serves two.
const AES_LABEL: &str = "roolify backup v1 aes-256-gcm";

impl BackupKey {
    #[must_use]
    pub fn new(secret: &SecretKey) -> Self {
        Self(secret.clone())
    }

    /// The key of the object `name` that starts with `header`: derived from
    /// the header's salt, with the whole header and the name as associated
    /// data, so every header byte is authenticated.
    fn object(&self, header: &[u8], name: &str) -> ObjectKey {
        let key = self.0.hkdf(&header[MAGIC.len() + 2..], AES_LABEL);
        ObjectKey(
            Aes256Gcm::new_from_slice(&key).expect("a derived key is 32 bytes"),
            [header, name.as_bytes()].concat(),
        )
    }
}

/// One object's key: its nonces are only the segment number and the last
/// flag, unique within the object, and no other object uses this key. The
/// second field is the associated data: the header, then the name.
struct ObjectKey(Aes256Gcm, Vec<u8>);

impl ObjectKey {
    fn nonce(i: u32, last: bool) -> aes_gcm::aead::Nonce<Aes256Gcm> {
        let mut n = [0u8; 12];
        n[7..11].copy_from_slice(&i.to_be_bytes());
        n[11] = u8::from(last);
        n.into()
    }

    fn seal(&self, i: u32, last: bool, msg: &[u8]) -> Vec<u8> {
        self.0
            .encrypt(&Self::nonce(i, last), Payload { msg, aad: &self.1 })
            .expect("AES-GCM encryption of an in-memory buffer cannot fail")
    }

    fn open(&self, i: u32, last: bool, name: &str, msg: &[u8]) -> Result<Vec<u8>> {
        self.0
            .decrypt(&Self::nonce(i, last), Payload { msg, aad: &self.1 })
            .map_err(|_| {
                Error::string(&format!(
                    "{name} could not be decrypted: a different recovery key, or the object was changed"
                ))
            })
    }
}

/// The key the panel seals its backups with.
pub(crate) fn backup_key(ctx: &AppContext) -> Result<BackupKey> {
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    Ok(BackupKey::new(&key))
}

/// Where an SFTP private key sits while a run uses it, under the data dir.
/// Emptied at boot: a crash cannot leave a key behind for long.
pub const KEY_DIR: &str = "backup-keys";

/// A target opened for one backup or restore. For SFTP, the private key
/// sits on disk (mode 0600) only while this lives: ssh reads it from there.
pub struct Store {
    op: Operator,
    _key: Option<crate::servers::KeyFile>,
}

impl std::ops::Deref for Store {
    type Target = Operator;
    fn deref(&self) -> &Operator {
        &self.op
    }
}

/// The storage backups go to, if one is set up.
///
/// # Errors
/// Database failure or a target opendal refuses.
pub async fn store(ctx: &AppContext) -> Result<Option<Store>> {
    if let Some(TestStore(op)) = ctx.shared_store.get::<TestStore>() {
        return Ok(Some(Store { op, _key: None }));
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
        .map_err(|_| Error::string("the backup storage secret could not be decrypted"))?;
    if t.kind != "sftp" {
        return Ok(Some(Store {
            op: operator(&t, &secret)?,
            _key: None,
        }));
    }
    let dir = data_dir(ctx)?.join(KEY_DIR);
    let file = crate::servers::KeyFile::write(&dir, &secret).await?;
    let op = operator(&t, &file.path().display().to_string())?;
    Ok(Some(Store {
        op,
        _key: Some(file),
    }))
}

/// `secret` is the S3 secret key or the WebDAV password; for SFTP, the
/// path of the private key file.
///
/// # Errors
/// When opendal refuses the settings.
pub fn operator(t: &backup_targets::Model, secret: &str) -> Result<Operator> {
    let made = match t.kind.as_str() {
        "sftp" => Operator::new(
            opendal::services::Sftp::default()
                .endpoint(&format!("ssh://{}", t.endpoint))
                .user(&t.access_key)
                .key(secret)
                .root(&t.bucket)
                // Trusted on first use and remembered, as for servers.
                .known_hosts_strategy("add"),
        ),
        "webdav" => Operator::new(
            opendal::services::Webdav::default()
                .endpoint(&t.endpoint)
                .username(&t.access_key)
                .password(secret)
                .root(&t.bucket),
        ),
        _ => Operator::new(
            opendal::services::S3::default()
                .endpoint(&t.endpoint)
                .region(&t.region)
                .bucket(&t.bucket)
                .access_key_id(&t.access_key)
                .secret_access_key(secret),
        ),
    };
    made.map_err(|e| Error::string(&format!("backup storage settings: {e}")))
}

/// Seal a local file into the bucket as `name`, a segment at a time.
/// Returns the size of the file.
///
/// # Errors
/// I/O or the storage failing.
pub async fn put(op: &Operator, name: &str, path: &Path, seal: &BackupKey) -> Result<u64> {
    put_in(op, name, path, seal, CHUNK).await
}

async fn put_in(
    op: &Operator,
    name: &str,
    path: &Path,
    seal: &BackupKey,
    seg: usize,
) -> Result<u64> {
    let failed = |e: opendal::Error| Error::string(&format!("upload {name}: {e}"));
    let mut file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();
    let mut salt = [0u8; SALT];
    getrandom::fill(&mut salt).map_err(|e| Error::string(&format!("random bytes: {e}")))?;
    let header = [MAGIC.as_slice(), &[VERSION, KEY_ID], &salt].concat();
    let key = seal.object(&header, name);
    // A store that takes one write per object (WebDAV) gets numbered parts
    // of one write each: sending the object whole would hold it in memory.
    let mut w = if op.info().capability().write_can_multi {
        Some(op.writer_with(name).chunk(CHUNK).await.map_err(failed)?)
    } else {
        None
    };
    let mut out = header;
    let mut buf = vec![0u8; seg];
    let mut left = size;
    let mut i = 0u32;
    loop {
        let n = usize::try_from(left.min(seg as u64)).unwrap_or(seg);
        file.read_exact(&mut buf[..n]).await?;
        left -= n as u64;
        let last = left == 0;
        out.extend(key.seal(i, last, &buf[..n]));
        let bytes = std::mem::take(&mut out);
        match &mut w {
            Some(w) => w.write(bytes).await,
            None => op.write(&part(name, i), bytes).await.map(|_| ()),
        }
        .map_err(failed)?;
        if last {
            break;
        }
        i = i
            .checked_add(1)
            .ok_or_else(|| Error::string("the file is too large to back up"))?;
    }
    if let Some(mut w) = w {
        w.close().await.map_err(failed)?;
    }
    Ok(size)
}

/// Part `i` of the object `name` on a store that takes one write per
/// object. Part 0 holds the header and the first segment, each other part
/// one segment.
fn part(name: &str, i: u32) -> String {
    format!("{name}.{i:03}")
}

/// A stored object read as one run of bytes: the object itself, or its
/// numbered parts. A part missing from the end or the middle shifts or
/// cuts the segments, so an encrypted object then fails to open.
struct Stored<'a> {
    op: &'a Operator,
    name: &'a str,
    /// Each part's name and length; the object alone when it is whole.
    parts: Vec<(String, u64)>,
}

impl<'a> Stored<'a> {
    async fn open(op: &'a Operator, name: &'a str) -> Result<Self> {
        let failed = |e: opendal::Error| Error::string(&format!("download {name}: {e}"));
        let whole = match op.stat(name).await {
            Ok(m) => {
                return Ok(Self {
                    op,
                    name,
                    parts: vec![(name.to_string(), m.content_length())],
                })
            }
            Err(e) if e.kind() == opendal::ErrorKind::NotFound => e,
            Err(e) => return Err(failed(e)),
        };
        let mut parts = Vec::new();
        for i in 0u32.. {
            match op.stat(&part(name, i)).await {
                Ok(m) => parts.push((part(name, i), m.content_length())),
                Err(e) if e.kind() == opendal::ErrorKind::NotFound => break,
                Err(e) => return Err(failed(e)),
            }
        }
        if parts.is_empty() {
            return Err(failed(whole));
        }
        Ok(Self { op, name, parts })
    }

    fn size(&self) -> u64 {
        self.parts.iter().map(|p| p.1).sum()
    }

    /// The bytes in `range`, across parts.
    async fn read(&self, range: std::ops::Range<u64>) -> Result<Vec<u8>> {
        let failed = |e: opendal::Error| Error::string(&format!("download {}: {e}", self.name));
        let mut out = Vec::new();
        let mut start = 0u64;
        for (name, len) in &self.parts {
            let (from, to) = (range.start.max(start), range.end.min(start + len));
            if from < to {
                let bytes = self
                    .op
                    .read_with(name)
                    .range(from - start..to - start)
                    .await
                    .map_err(failed)?;
                bytes.for_each(|b| out.extend_from_slice(&b));
            }
            start += len;
        }
        Ok(out)
    }
}

/// Whether the object `name` is an encrypted backup.
pub(crate) async fn sealed(op: &Operator, name: &str) -> Result<bool> {
    let obj = Stored::open(op, name).await?;
    if obj.size() < MAGIC.len() as u64 {
        return Ok(false);
    }
    Ok(obj.read(0..MAGIC.len() as u64).await? == MAGIC)
}

/// Stream the object `name` into a local file: opened with `seal`, or
/// copied as it is for a backup made before encryption (`None`).
pub(crate) async fn download(
    op: &Operator,
    name: &str,
    path: &Path,
    seal: Option<&BackupKey>,
) -> Result<()> {
    match seal {
        Some(seal) => download_in(op, name, name, private(path, false)?, seal, CHUNK).await,
        None => copy_down(op, name, path).await,
    }
}

/// A file for decrypted data, readable by the panel's user only. `new`
/// refuses one that exists, a symlink included.
fn private(path: &Path, new: bool) -> std::io::Result<tokio::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).mode(0o600);
    if new {
        o.create_new(true);
    } else {
        o.create(true).truncate(true);
    }
    o.open(path).map(tokio::fs::File::from_std)
}

async fn copy_down(op: &Operator, name: &str, path: &Path) -> Result<()> {
    let obj = Stored::open(op, name).await?;
    let size = obj.size();
    let mut file = private(path, false)?;
    let mut at = 0u64;
    while at < size {
        let end = (at + CHUNK as u64).min(size);
        file.write_all(&obj.read(at..end).await?).await?;
        at = end;
    }
    file.flush().await?;
    Ok(())
}

/// Open the object stored as `name`, sealed under the name `sealed_as`
/// (the same, except for a copy outside the storage), into `file`.
async fn download_in(
    op: &Operator,
    name: &str,
    sealed_as: &str,
    mut file: tokio::fs::File,
    seal: &BackupKey,
    seg: usize,
) -> Result<()> {
    let obj = Stored::open(op, name).await?;
    let size = obj.size();
    let header = HEADER as u64;
    let head = if size >= header + TAG as u64 {
        obj.read(0..header).await?
    } else {
        Vec::new()
    };
    if !head.starts_with(MAGIC) {
        return Err(Error::string(&format!(
            "{name} is not an encrypted backup; it was replaced or changed"
        )));
    }
    let (version, key_id) = (head[MAGIC.len()], head[MAGIC.len() + 1]);
    if version != VERSION {
        return Err(Error::string(&format!(
            "{name} is in backup format {version}, which this version of Roolify cannot read"
        )));
    }
    if key_id != KEY_ID {
        return Err(Error::string(&format!(
            "{name} was sealed with key {key_id}, which this panel does not hold"
        )));
    }
    let key = seal.object(&head, sealed_as);
    let mut at = header;
    let mut i = 0u32;
    loop {
        let end = (at + (seg + TAG) as u64).min(size);
        let part = obj.read(at..end).await?;
        let last = end == size;
        file.write_all(&key.open(i, last, name, &part)?).await?;
        if last {
            break;
        }
        at = end;
        i = i
            .checked_add(1)
            .ok_or_else(|| Error::string(&format!("{name} has too many parts")))?;
    }
    file.flush().await?;
    Ok(())
}

/// The container serving an app now, if any.
pub(crate) async fn live_container(
    db: &DatabaseConnection,
    app: &apps::Model,
) -> Result<Option<String>> {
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
    for (v, docker) in volumes_of(ctx, app).await? {
        let name = format!("volume-{v}.tar.gz");
        let file = dir.join(&name);
        dumper.dump_volume(&docker, &file).await?;
        files.push((name, file));
    }
    if files.is_empty() {
        return Err(Error::string("nothing to back up: the app has no volumes"));
    }
    Ok(files)
}

/// An app's volumes as (name in the bucket, Docker volume). An adopted
/// container's is the volume mounted at its engine's data path.
async fn volumes_of(ctx: &AppContext, app: &apps::Model) -> Result<Vec<(String, String)>> {
    if let Some(c) = &app.adopted_container {
        let deps = crate::deploy::Deps::from_ctx(ctx)?.for_app(app).await?;
        let record = deps
            .engine
            .create_record(c)
            .await?
            .ok_or_else(|| Error::string("the adopted container is gone"))?;
        let path = crate::models::databases::find(&app.kind).map_or("/data", |k| k.data_path);
        return Ok(crate::adopt::data_volume(&record, path)
            .map(|v| vec![("data".to_string(), v)])
            .unwrap_or_default());
    }
    Ok(app_volumes::for_app(&ctx.db, app.id)
        .await?
        .into_iter()
        .map(|v| {
            let docker = app_volumes::docker_name(&app.slug, &v.name);
            (v.name, docker)
        })
        .collect())
}

pub(crate) fn dumper(ctx: &AppContext) -> Result<Arc<dyn Dumper>> {
    ctx.shared_store
        .get::<Arc<dyn Dumper>>()
        .ok_or_else(|| Error::string("dumper missing"))
}

pub(crate) fn data_dir(ctx: &AppContext) -> Result<PathBuf> {
    Ok(ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?
        .data_dir)
}

/// Drop an app's schedule, backup and import rows when the app goes. The objects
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
    dump_imports::Entity::delete_many()
        .filter(dump_imports::Column::AppId.eq(app_id))
        .exec(db)
        .await?;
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

/// The dumper for the server `app` runs on: the panel host's, or one aimed
/// at the server's Docker. A server it cannot reach is an error, never the
/// panel host's container of the same name.
pub(crate) async fn dumper_for(ctx: &AppContext, app: &apps::Model) -> Result<Arc<dyn Dumper>> {
    let server = crate::deploy::Deps::server_of(&ctx.db, app).await?;
    dumper_on(ctx, server.as_ref()).await
}

/// The dumper for `server`, or the panel host's for `None`.
pub(crate) async fn dumper_on(
    ctx: &AppContext,
    server: Option<&crate::models::servers::Model>,
) -> Result<Arc<dyn Dumper>> {
    let local = dumper(ctx)?;
    let Some(server) = server else {
        return Ok(local);
    };
    let deps = crate::deploy::Deps::from_ctx(ctx)?;
    let r = crate::servers::remote(&deps, server)
        .await
        .map_err(|e| Error::string(&format!("could not reach server {}: {e}", server.name)))?;
    Ok(local.on(&r.docker_host))
}

/// Run `job` now: dump, upload, record, then drop backups beyond `keep`.
/// A failure is recorded on the backup row; nothing failed counts toward
/// retention.
///
/// # Errors
/// No bucket set up, the App's server cannot be reached, or a database
/// failure.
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
    let seal = backup_key(ctx)?;
    let app = match job.app_id {
        Some(id) => Some(
            apps::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
                .ok_or(Error::NotFound)?,
        ),
        None => None,
    };
    let dumper = match &app {
        Some(a) => dumper_for(ctx, a).await?,
        None => dumper(ctx)?,
    };
    let folder = app
        .as_ref()
        .map_or("panel", |a| a.slug.as_str())
        .to_string();
    let row = backups::ActiveModel {
        job_id: Set(job.id),
        prefix: Set(String::new()),
        status: Set("running".into()),
        encrypted: Set(true),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    let prefix = format!("roolify/{folder}/{}/", row.id);

    let dir = data_dir(ctx)?.join("backups").join(row.id.to_string());
    let outcome = async {
        tokio::fs::create_dir_all(&dir).await?;
        let files = dump(ctx, dumper.as_ref(), app.as_ref(), &dir).await?;
        let mut size = 0;
        for (name, path) in files {
            // A tool that exits 0 with nothing written is not a backup.
            if tokio::fs::metadata(&path).await?.len() == 0 {
                return Err(Error::string(&format!("{name} came out empty")));
            }
            size += put(&op, &format!("{prefix}{name}"), &path, &seal).await?;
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
    let dumper = dumper_for(ctx, &app).await?;
    // A backup the panel sealed is only ever loaded sealed.
    let key = backup_key(ctx)?;
    let seal = b.encrypted.then_some(&key);
    let dir = data_dir(ctx)?.join("restores").join(id.to_string());
    tokio::fs::create_dir_all(&dir).await?;
    // Stopped, refilled and started again with no deploy in between: a
    // deploy would start a second container on the same volume.
    let held = crate::runtime::hold(&[app.id]).await;
    let outcome = async {
        let container = live_container(&ctx.db, &app).await?;
        if DUMPED.contains(&app.kind.as_str()) {
            let container =
                container.ok_or_else(|| Error::string("the database is not running"))?;
            let file = dir.join("dump");
            download(&op, &format!("{}dump", b.prefix), &file, seal).await?;
            return dumper.restore_db(&container, &app.kind, &file).await;
        }
        // Docker's own stop waits 10 s before it kills.
        let stop_limit = std::time::Duration::from_secs(10) + crate::runtime::ENGINE_SLACK;
        if let Some(c) = &container {
            crate::runtime::within(stop_limit, dumper.stop(c))
                .await
                .map_err(|e| {
                    Error::string(&format!(
                        "could not stop {c} ({e}); it may still stop later, and nothing \
                         will start it again: start the component from its Logs tab"
                    ))
                })?;
        }
        let mut result = Ok(());
        for (v, docker) in volumes_of(ctx, &app).await? {
            let name = format!("volume-{v}.tar.gz");
            let file = dir.join(&name);
            result = async {
                download(&op, &format!("{}{name}", b.prefix), &file, seal).await?;
                dumper.restore_volume(&docker, &file).await
            }
            .await;
            if result.is_err() {
                break;
            }
        }
        // The app comes back either way: a half restore beats an outage.
        if let Some(c) = &container {
            crate::runtime::patient(c, dumper.start(c)).await?;
        }
        result
    }
    .await;
    drop(held);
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
        crate::drill::recover(&ctx).await;
        loop {
            let now = Utc::now();
            let wait = 60 - u64::from(now.second());
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            run_due(&ctx, Utc::now()).await;
        }
    });
}

/// Run each job due at `now`, one after another, then the restore drills
/// those backups made due. A job that cannot even start (no bucket, a
/// server it cannot reach) is reported like a failed backup.
pub async fn run_due(ctx: &AppContext, now: DateTime<Utc>) {
    let Ok(jobs) = backup_jobs::Entity::find().all(&ctx.db).await else {
        return;
    };
    let mut drills = Vec::new();
    for job in jobs.iter().filter(|j| due(j, now)) {
        let e = match run(ctx, job).await {
            Ok(b) => {
                if b.status == "done" && crate::drill::due(job, now) {
                    drills.push(job);
                }
                continue;
            }
            Err(e) => e,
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
    // Each on a task of its own, so no restore delays a backup; the drill
    // lock still runs them one at a time.
    for job in drills {
        let (ctx, job) = (ctx.clone(), job.clone());
        tokio::spawn(async move {
            if let Err(e) = crate::drill::run(&ctx, &job).await {
                tracing::warn!(job = job.id, error = %e, "restore drill did not run");
            }
        });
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
#[derive(Clone, Default)]
pub struct CliDumper {
    /// `DOCKER_HOST` for a remote server; `None` is the panel host's.
    pub docker_host: Option<String>,
}

impl CliDumper {
    /// `docker args`, aimed at this dumper's host, killed when dropped.
    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new("docker");
        if let Some(h) = &self.docker_host {
            cmd.env("DOCKER_HOST", h);
        }
        cmd.kill_on_drop(true);
        cmd.args(args);
        cmd
    }

    async fn docker(
        &self,
        args: &[&str],
        stdin: Option<&Path>,
        stdout: Option<&Path>,
    ) -> Result<()> {
        use std::process::Stdio;
        let mut cmd = tokio::process::Command::new("docker");
        if let Some(h) = &self.docker_host {
            cmd.env("DOCKER_HOST", h);
        }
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
}

/// Shell snippets run inside the database container. Passwords come from
/// the container's own environment, never from the panel's argv.
fn dump_script(kind: &str) -> &'static str {
    match kind {
        // An adopted container keeps its own user and database.
        "postgres" => "pg_dump -Fc -U \"${POSTGRES_USER:-postgres}\" \"${POSTGRES_DB:-${POSTGRES_USER:-postgres}}\"",
        "mysql" => "mysqldump -uroot -p\"$MYSQL_ROOT_PASSWORD\" --single-transaction --all-databases",
        "mariadb" => "mariadb-dump -uroot -p\"$MARIADB_ROOT_PASSWORD\" --single-transaction --all-databases",
        _ => "mongodump --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive",
    }
}

fn restore_script(kind: &str) -> &'static str {
    match kind {
        "postgres" => "pg_restore --clean --if-exists -U \"${POSTGRES_USER:-postgres}\" -d \"${POSTGRES_DB:-${POSTGRES_USER:-postgres}}\"",
        "mysql" => "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        "mariadb" => "mariadb -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        _ => "mongorestore --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive --drop",
    }
}

#[async_trait]
impl Dumper for CliDumper {
    fn on(&self, docker_host: &str) -> Arc<dyn Dumper> {
        Arc::new(Self {
            docker_host: Some(docker_host.into()),
        })
    }

    async fn dump_db(&self, container: &str, kind: &str, out: &Path) -> Result<()> {
        self.docker(
            &["exec", container, "sh", "-c", dump_script(kind)],
            None,
            Some(out),
        )
        .await
    }

    async fn restore_db(&self, container: &str, kind: &str, input: &Path) -> Result<()> {
        self.docker(
            &["exec", "-i", container, "sh", "-c", restore_script(kind)],
            Some(input),
            None,
        )
        .await
    }

    async fn dump_volume(&self, volume: &str, out: &Path) -> Result<()> {
        let mount = format!("{volume}:/v:ro");
        self.docker(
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
        self.docker(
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

    async fn load(&self, container: &str, script: &str, input: &Path) -> Result<()> {
        self.docker(
            &["exec", "-i", container, "sh", "-c", script],
            Some(input),
            None,
        )
        .await
    }

    async fn stop(&self, container: &str) -> Result<()> {
        self.docker(&["stop", container], None, None).await
    }

    async fn foreign(&self) -> Result<Vec<(String, String)>> {
        let out = self
            .command(&[
                "ps",
                "--format",
                "{{.Names}}\t{{.Image}}\t{{.Label \"roolify.app\"}}",
            ])
            .output()
            .await
            .map_err(|e| Error::string(&format!("could not run docker: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(Error::string(
                err.lines().last().unwrap_or("docker ps failed").trim(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut f = l.split('\t');
                let (name, image) = (f.next()?, f.next()?);
                f.next()
                    .unwrap_or_default()
                    .is_empty()
                    .then(|| (name.into(), image.into()))
            })
            .collect())
    }

    async fn probe(&self, container: &str, script: &str) -> Result<String> {
        let out = self
            .command(&["exec", container, "sh", "-c", script])
            .output()
            .await
            .map_err(|e| Error::string(&format!("could not run docker: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(Error::string(err.lines().last().unwrap_or("failed").trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    async fn pipe(&self, from: &str, dump: &str, to: &str, load: &str, cap: u64) -> Result<u64> {
        use std::process::Stdio;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let spawn = |args: &[&str], stdin: Stdio, stdout: Stdio| {
            self.command(args)
                .stdin(stdin)
                .stdout(stdout)
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| Error::string(&format!("could not run docker: {e}")))
        };
        let mut src = spawn(
            &["exec", from, "sh", "-c", dump],
            Stdio::null(),
            Stdio::piped(),
        )?;
        let mut dst = spawn(
            &["exec", "-i", to, "sh", "-c", load],
            Stdio::piped(),
            Stdio::null(),
        )?;
        let mut out = src
            .stdout
            .take()
            .ok_or_else(|| Error::string("no stdout"))?;
        let mut inp = dst.stdin.take().ok_or_else(|| Error::string("no stdin"))?;
        let pump = async move {
            let mut buf = vec![0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = out.read(&mut buf).await?;
                if n == 0 {
                    return Ok::<_, Error>(total);
                }
                total += n as u64;
                if total > cap {
                    return Err(Error::BadRequest(format!(
                        "The copy passed the {} MB import limit (ROOLIFY_IMPORT_MAX_MB) and stopped.",
                        cap / (1024 * 1024)
                    )));
                }
                // The restore side quitting closes the pipe: its own error says why.
                if inp.write_all(&buf[..n]).await.is_err() {
                    return Ok(total);
                }
            }
        };
        let (pumped, s, d) = tokio::join!(pump, src.wait_with_output(), dst.wait_with_output());
        let why = |o: &std::process::Output, side: &str| {
            let err = String::from_utf8_lossy(&o.stderr);
            Error::string(&format!(
                "{side}: {}",
                err.lines().last().unwrap_or("failed").trim()
            ))
        };
        let total = pumped?;
        let s = s.map_err(|e| Error::string(&format!("docker: {e}")))?;
        let d = d.map_err(|e| Error::string(&format!("docker: {e}")))?;
        if !s.status.success() {
            return Err(why(&s, "dump"));
        }
        if !d.status.success() {
            return Err(why(&d, "restore"));
        }
        Ok(total)
    }

    async fn start(&self, container: &str) -> Result<()> {
        self.docker(&["start", container], None, None).await
    }

    async fn drill_db(&self, image: &str, kind: &str, input: &Path, memory: u64) -> Result<String> {
        let mut pw = [0u8; 16];
        getrandom::fill(&mut pw).map_err(|e| Error::string(&format!("random bytes: {e}")))?;
        let pw: String = pw.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!("roolify-drill-{}", &pw[..12]);
        let args = drill_run_args(&name, image, kind, &pw, memory);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.docker(&args, None, None).await?;
        let outcome = async {
            // Ready once it answers over TCP: the images' first-start setup
            // runs with networking off, then restarts the server.
            let ready = drill_ready_script(kind);
            let deadline = std::time::Instant::now() + DRILL_READY;
            while self
                .docker(&["exec", &name, "sh", "-c", ready], None, None)
                .await
                .is_err()
            {
                if std::time::Instant::now() > deadline {
                    return Err(Error::string(&format!(
                        "the {kind} container did not start within {} s",
                        DRILL_READY.as_secs()
                    )));
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            let out = input.with_extension("check");
            self.docker(
                &["exec", "-i", &name, "sh", "-c", drill_script(kind)],
                Some(input),
                Some(&out),
            )
            .await?;
            let found = tokio::fs::read_to_string(&out).await?;
            counted(
                &found,
                if kind == "mongodb" {
                    "databases"
                } else {
                    "tables"
                },
            )
        }
        .await;
        // With its anonymous volumes: the restored data goes too.
        let _ = self.docker(&["rm", "-f", "-v", &name], None, None).await;
        outcome
    }

    async fn drill_volume(&self, input: &Path) -> Result<String> {
        let out = input.with_extension("check");
        self.docker(
            &[
                "run",
                "--rm",
                "-i",
                "--network",
                "none",
                "--label",
                DRILL_LABEL,
                HELPER_IMAGE,
                "sh",
                "-c",
                "tar tzf - > /tmp/list && wc -l < /tmp/list",
            ],
            Some(input),
            Some(&out),
        )
        .await?;
        counted(&tokio::fs::read_to_string(&out).await?, "files")
    }

    async fn room(&self) -> Result<Room> {
        // A container's root is on Docker's data filesystem, and its
        // /proc/meminfo is the host's.
        let mut cmd = tokio::process::Command::new("docker");
        if let Some(h) = &self.docker_host {
            cmd.env("DOCKER_HOST", h);
        }
        let out = cmd
            .args(["run", "--rm", "--network", "none"])
            .args(crate::engine::log_flags())
            .args([
                HELPER_IMAGE,
                "sh",
                "-c",
                "df -Pk / | tail -n 1; grep MemAvailable /proc/meminfo",
            ])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| Error::string(&format!("could not run docker: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(Error::string(
                err.lines().last().unwrap_or("docker failed").trim(),
            ));
        }
        room_of(&String::from_utf8_lossy(&out.stdout))
    }

    async fn sweep_drills(&self) -> Result<()> {
        let mut cmd = tokio::process::Command::new("docker");
        if let Some(h) = &self.docker_host {
            cmd.env("DOCKER_HOST", h);
        }
        let filter = format!("label={DRILL_LABEL}");
        let out = cmd
            .args(["ps", "-aq", "--filter", &filter])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| Error::string(&format!("could not run docker: {e}")))?;
        for id in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            self.docker(&["rm", "-f", "-v", id], None, None).await?;
        }
        Ok(())
    }
}

/// Marks a restore drill's throwaway containers, so a crash leaves none.
const DRILL_LABEL: &str = "roolify.drill=1";
/// How long a drill's database may take to start.
const DRILL_READY: std::time::Duration = std::time::Duration::from_secs(180);

/// `docker run` for a drill's database: the component's image with a
/// password of its own and no network, so nothing reaches it and it
/// reaches nothing. MongoDB starts without its first-start setup (no
/// users, no auth), which would otherwise restart it under the restore.
fn drill_run_args(name: &str, image: &str, kind: &str, password: &str, memory: u64) -> Vec<String> {
    let mut args: Vec<String> = ["run", "-d", "--name", name, "--label", DRILL_LABEL]
        .iter()
        .chain(&["--network", "none", "--cpus", "1"])
        .map(ToString::to_string)
        .collect();
    args.extend(["--memory".to_string(), memory.to_string()]);
    if let Some(var) = crate::models::databases::find(kind)
        .filter(|k| k.kind != "mongodb")
        .map(|k| k.password_var)
    {
        args.extend(["-e".to_string(), format!("{var}={password}")]);
    }
    args.push(image.to_string());
    args
}

fn drill_ready_script(kind: &str) -> &'static str {
    match kind {
        "postgres" => "pg_isready -q -h 127.0.0.1 -U postgres",
        "mysql" => "mysqladmin ping --silent -h 127.0.0.1 -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        "mariadb" => "mariadb-admin ping --silent -h 127.0.0.1 -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        _ => "mongosh --quiet --eval 'db.runCommand({ping: 1}).ok'",
    }
}

/// Load the dump from stdin, then print how many tables (databases for
/// MongoDB) hold data. Postgres skips owners and grants: the roles they
/// name live outside the dump. MySQL and MariaDB load and count in one
/// session, since the dump replaces the users.
fn drill_script(kind: &str) -> &'static str {
    match kind {
        "postgres" => "pg_restore --no-owner --no-privileges -U postgres -d postgres && psql -U postgres -d postgres -tAc \"SELECT count(*) FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema')\"",
        "mysql" => "{ cat; echo \"SELECT count(*) FROM information_schema.tables WHERE table_schema NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys');\"; } | mysql -N -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        "mariadb" => "{ cat; echo \"SELECT count(*) FROM information_schema.tables WHERE table_schema NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys');\"; } | mariadb -N -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        _ => "mongorestore --quiet --archive --drop && mongosh --quiet --eval 'db.adminCommand({listDatabases: 1}).databases.filter(d => ![\"admin\", \"local\", \"config\"].includes(d.name)).length'",
    }
}

/// The free disk (`df -Pk`, KiB) and `MemAvailable` (kB) a helper printed.
fn room_of(out: &str) -> Result<Room> {
    let bad = || Error::string(&format!("could not read the free disk and memory: {out:?}"));
    let mut lines = out.lines();
    let disk = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|k| k.parse::<u64>().ok())
        .ok_or_else(bad)?;
    let memory = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|k| k.parse::<u64>().ok())
        .ok_or_else(bad)?;
    Ok(Room {
        disk: disk * 1024,
        memory: memory * 1024,
    })
}

/// "12 tables" from a check that printed 12 as its last line.
fn counted(out: &str, what: &str) -> Result<String> {
    let last = out
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    last.parse::<u64>()
        .map(|n| format!("{n} {what}"))
        .map_err(|_| Error::string(&format!("the check printed {last:?}, not a count")))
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
    /// Load a backup made before encryption. Off, a plaintext object put in
    /// the bucket in place of a sealed one is refused.
    pub allow_unencrypted: bool,
}

/// Put a panel backup and the recovery key in place, on a stopped panel.
/// Returns the backup id used.
///
/// # Errors
/// A bad key, no such backup, a panel with data and no `force`, or I/O.
pub async fn restore_panel(op: &Operator, p: &PanelRestore) -> Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let key = recovery_key(&p.recovery_key)?;
    if p.has_data && !p.force {
        return Err(Error::string(
            "this panel already has apps; add force:true to replace its database",
        ));
    }
    let ids: Vec<u64> = op
        .list("roolify/panel/")
        .await
        .map_err(|e| Error::string(&format!("list the bucket: {e}")))?
        .into_iter()
        .filter_map(|e| e.name().trim_end_matches('/').parse::<u64>().ok())
        .collect();
    let id = match &p.from {
        Some(id) => id.clone(),
        None => ids
            .iter()
            .max()
            .ok_or_else(|| Error::string("no panel backup in this bucket"))?
            .to_string(),
    };
    let name = format!("roolify/panel/{id}/roolify.db");
    let opener =
        BackupKey::new(&SecretKey::from_bytes(&key).map_err(|e| Error::string(&e.to_string()))?);
    let seal = if sealed(op, &name).await? {
        Some(&opener)
    } else if !p.allow_unencrypted {
        return Err(Error::string(&format!(
            "panel backup {id} is not encrypted. Roolify encrypts every backup since 0.4, so \
             a newer one that is not was put there by someone else. Only use \
             unencrypted:true for a backup you made before encryption existed: anyone with \
             write access to the storage could plant one"
        )));
    } else {
        // Backups are numbered in the order they were made: a plaintext one
        // after an encrypted one was not made by Roolify.
        let at = id.parse::<u64>().ok();
        for older in ids.iter().filter(|o| at.is_some_and(|at| **o < at)) {
            if sealed(op, &format!("roolify/panel/{older}/roolify.db"))
                .await
                .unwrap_or(false)
            {
                return Err(Error::string(&format!(
                    "panel backup {id} is not encrypted, but backup {older} before it is: \
                     Roolify did not make {id}, someone with write access to the storage put \
                     it there. Restore an encrypted backup instead"
                )));
            }
        }
        None
    };
    let staged = p.db_path.with_extension("restore");
    if let Err(e) = download(op, &name, &staged, seal).await {
        let _ = tokio::fs::remove_file(&staged).await;
        return Err(e);
    }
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

/// The 32 bytes of a recovery key as install.sh prints it (base64).
fn recovery_key(b64: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()
        .filter(|k| k.len() == 32)
        .ok_or_else(|| Error::string("the recovery key must be base64 of 32 bytes"))
}

/// `roolify backup decrypt`: open a backup object copied out of the
/// storage, with the recovery key alone and no panel. `file` is the object,
/// or the name its numbered parts share (`dump` for `dump.000`, ...).
/// `name` is its path in the storage, which was sealed with it; by default
/// the end of `file`'s path when that reads `roolify/<folder>/<id>/<file>`.
/// Returns the name it opened.
///
/// # Errors
/// A bad key, an unknown name, an `out` that exists, a changed or
/// truncated object, or I/O. Nothing is left at `out` on failure.
pub async fn decrypt(file: &Path, name: Option<&str>, out: &Path, key: &str) -> Result<String> {
    let seal = BackupKey::new(
        &SecretKey::from_bytes(&recovery_key(key)?).map_err(|e| Error::string(&e.to_string()))?,
    );
    let file = std::path::absolute(file)?;
    let (Some(dir), Some(local)) = (file.parent(), file.file_name().and_then(|f| f.to_str()))
    else {
        return Err(Error::string("name a backup file"));
    };
    let name =
        match name {
            Some(n) => n.trim_matches('/').to_string(),
            None => {
                let tail: Vec<&str> = file
                    .iter()
                    .rev()
                    .take(4)
                    .filter_map(|c| c.to_str())
                    .collect();
                match tail.as_slice() {
                    [f, id, folder, "roolify"] => format!("roolify/{folder}/{id}/{f}"),
                    _ => return Err(Error::string(
                        "pass --name roolify/<folder>/<backup id>/<file>, the object's path in \
                         the storage: it is sealed into the object",
                    )),
                }
            }
        };
    // A part of a WebDAV object is not an object on its own.
    if let Some((base, n)) = local.rsplit_once('.') {
        if n.len() >= 3 && n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::string(&format!(
                "{local} is one part of {base}: name {base}, with all its parts beside it"
            )));
        }
    }
    let file = private(out, true).map_err(|e| {
        Error::string(&if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{} exists; choose another --out", out.display())
        } else {
            format!("{}: {e}", out.display())
        })
    })?;
    let op = Operator::new(opendal::services::Fs::default().root(&dir.display().to_string()))
        .map_err(|e| Error::string(&e.to_string()))?;
    if let Err(e) = download_in(&op, local, &name, file, &seal, CHUNK).await {
        // What was opened before the failure is not trustworthy.
        let _ = tokio::fs::remove_file(out).await;
        return Err(e);
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An in-memory store that takes several writes into one object (as
    /// S3 and SFTP do), or only one (as WebDAV does).
    fn memory(multi: bool) -> Operator {
        Operator::new(opendal::services::Memory::default())
            .unwrap()
            .layer(opendal::layers::CapabilityOverrideLayer::new(
                move |mut c| {
                    c.write_can_multi = multi;
                    c
                },
            ))
    }

    /// A 10-byte file sealed in 4-byte segments: three segments.
    async fn sealed_three(dir: &Path) -> (Operator, BackupKey) {
        let op = memory(true);
        let seal = BackupKey::new(&SecretKey::from_bytes(&[1u8; 32]).unwrap());
        std::fs::write(dir.join("in"), b"0123456789").unwrap();
        put_in(&op, "a", &dir.join("in"), &seal, 4).await.unwrap();
        (op, seal)
    }

    async fn open(op: &Operator, name: &str, seal: &BackupKey, dir: &Path) -> Result<Vec<u8>> {
        download_in(op, name, name, private(&dir.join("out"), false)?, seal, 4).await?;
        Ok(std::fs::read(dir.join("out")).unwrap())
    }

    #[tokio::test]
    async fn segments_open_only_whole_in_order_and_under_their_name() {
        let dir = tempfile::tempdir().unwrap();
        let (op, seal) = sealed_three(dir.path()).await;
        let obj = op.read("a").await.unwrap().to_vec();
        assert_eq!(obj.len(), HEADER + 10 + 3 * TAG);
        assert_eq!(
            open(&op, "a", &seal, dir.path()).await.unwrap(),
            b"0123456789"
        );

        let seg = 4 + TAG;
        let cut = |bytes: Vec<u8>| async {
            op.write("b", bytes).await.unwrap();
            open(&op, "b", &seal, dir.path()).await.is_err()
        };
        // The last segment dropped: what is left ends on a middle one.
        assert!(cut(obj[..HEADER + 2 * seg].to_vec()).await, "truncated");
        // Something added after the last segment.
        assert!(cut([obj.as_slice(), b"x"].concat()).await, "extended");
        // The first two segments swapped.
        let mut swapped = obj[..HEADER].to_vec();
        swapped.extend_from_slice(&obj[HEADER + seg..HEADER + 2 * seg]);
        swapped.extend_from_slice(&obj[HEADER..HEADER + seg]);
        swapped.extend_from_slice(&obj[HEADER + 2 * seg..]);
        assert!(cut(swapped).await, "reordered");
        // The same bytes under another name.
        assert!(cut(obj.clone()).await, "moved");
        // Another key.
        let other = BackupKey::new(&SecretKey::from_bytes(&[2u8; 32]).unwrap());
        assert!(open(&op, "a", &other, dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn an_empty_file_and_a_whole_segment_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let op = memory(true);
        let seal = BackupKey::new(&SecretKey::from_bytes(&[1u8; 32]).unwrap());
        for body in [&b""[..], b"0123", b"01234567"] {
            std::fs::write(dir.path().join("in"), body).unwrap();
            put_in(&op, "a", &dir.path().join("in"), &seal, 4)
                .await
                .unwrap();
            assert_eq!(open(&op, "a", &seal, dir.path()).await.unwrap(), body);
        }
    }

    #[tokio::test]
    async fn the_header_pins_the_format_the_key_and_the_salt() {
        let dir = tempfile::tempdir().unwrap();
        let (op, seal) = sealed_three(dir.path()).await;
        let obj = op.read("a").await.unwrap().to_vec();
        let bad = |at: usize| {
            let mut b = obj.clone();
            b[at] ^= 1;
            b
        };
        for (what, at, says) in [
            ("version", MAGIC.len(), "backup format"),
            ("key id", MAGIC.len() + 1, "sealed with key"),
            ("salt", MAGIC.len() + 2, "could not be decrypted"),
        ] {
            op.write("a", bad(at)).await.unwrap();
            let err = open(&op, "a", &seal, dir.path())
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(says), "{what}: {err}");
        }
    }

    #[tokio::test]
    async fn the_same_file_never_seals_to_the_same_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (op, seal) = sealed_three(dir.path()).await;
        put_in(&op, "b", &dir.path().join("in"), &seal, 4)
            .await
            .unwrap();
        let (a, b) = (
            op.read("a").await.unwrap().to_vec(),
            op.read("b").await.unwrap().to_vec(),
        );
        // A salt of its own, so a key of its own: no segment repeats.
        assert_ne!(a[MAGIC.len() + 2..HEADER], b[MAGIC.len() + 2..HEADER]);
        assert_ne!(a[HEADER..HEADER + 4 + TAG], b[HEADER..HEADER + 4 + TAG]);
        assert_eq!(
            open(&op, "b", &seal, dir.path()).await.unwrap(),
            b"0123456789"
        );
    }

    #[tokio::test]
    async fn a_store_that_takes_one_write_gets_numbered_parts_that_open_only_all_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let op = memory(false);
        let seal = BackupKey::new(&SecretKey::from_bytes(&[1u8; 32]).unwrap());
        std::fs::write(dir.path().join("in"), b"0123456789").unwrap();
        put_in(&op, "a", &dir.path().join("in"), &seal, 4)
            .await
            .unwrap();
        // One write per part: the header rides with the first segment.
        assert!(!op.exists("a").await.unwrap());
        let mut parts = Vec::new();
        for i in 0..3 {
            parts.push(op.read(&part("a", i)).await.unwrap().to_vec());
        }
        assert_eq!(
            parts.iter().map(Vec::len).collect::<Vec<_>>(),
            [HEADER + 4 + TAG, 4 + TAG, 2 + TAG]
        );
        assert!(!op.exists(&part("a", 3)).await.unwrap());
        assert_eq!(
            open(&op, "a", &seal, dir.path()).await.unwrap(),
            b"0123456789"
        );

        // The last part gone: the middle one was not sealed as the last.
        op.delete(&part("a", 2)).await.unwrap();
        assert!(open(&op, "a", &seal, dir.path()).await.is_err(), "tail");
        // A middle part gone.
        op.write(&part("a", 2), parts[2].clone()).await.unwrap();
        op.delete(&part("a", 1)).await.unwrap();
        assert!(open(&op, "a", &seal, dir.path()).await.is_err(), "middle");
        // Two parts swapped.
        op.write(&part("a", 1), parts[2].clone()).await.unwrap();
        op.write(&part("a", 2), parts[1].clone()).await.unwrap();
        assert!(open(&op, "a", &seal, dir.path()).await.is_err(), "order");
        // Put back in order, it opens again.
        op.write(&part("a", 1), parts[1].clone()).await.unwrap();
        op.write(&part("a", 2), parts[2].clone()).await.unwrap();
        assert!(open(&op, "a", &seal, dir.path()).await.is_ok());
    }

    #[test]
    fn a_drill_container_has_no_network_a_password_of_its_own_and_a_label() {
        let args = drill_run_args(
            "roolify-drill-x",
            "postgres:17-alpine",
            "postgres",
            "pw",
            512 << 20,
        );
        let s = args.join(" ");
        assert!(s.contains("--network none"), "{s}");
        assert!(
            s.contains("--cpus 1") && s.contains("--memory 536870912"),
            "{s}"
        );
        assert!(s.contains("--label roolify.drill=1"), "{s}");
        assert!(s.contains("-e POSTGRES_PASSWORD=pw"), "{s}");
        assert!(s.ends_with("postgres:17-alpine"), "{s}");
        // MongoDB starts with no first-start setup, so no restart mid-load.
        let mongo = drill_run_args("x", "mongo:7", "mongodb", "pw", 1).join(" ");
        assert!(!mongo.contains("-e "), "{mongo}");
        assert!(drill_script("postgres").contains("--no-owner"));
        assert!(drill_ready_script("mysql").contains("-h 127.0.0.1"));
        assert_eq!(counted("note\n 12\n", "tables").unwrap(), "12 tables");
        assert!(counted("ERROR 1045", "tables").is_err());
        let room = room_of("overlay 61202244 4120332 54240660 8% /\nMemAvailable:    1536000 kB\n")
            .unwrap();
        assert_eq!(
            (room.disk, room.memory),
            (54_240_660 * 1024, 1_536_000 * 1024)
        );
        assert!(room_of("df: not found").is_err());
    }

    #[test]
    fn mariadb_uses_its_own_client_names() {
        // MariaDB 11 images no longer ship the mysqldump and mysql names.
        assert!(super::dump_script("mariadb").starts_with("mariadb-dump "));
        assert!(super::restore_script("mariadb").starts_with("mariadb "));
        assert!(super::dump_script("mariadb").contains("$MARIADB_ROOT_PASSWORD"));
    }
}
