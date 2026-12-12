//! Database dump import: load a dump from an upload, an https URL or an
//! object in the backup storage into a running Postgres, MySQL, MariaDB or
//! MongoDB component.
//!
//! The dump goes to a file under the data dir first, a chunk at a time and
//! never past [`max_bytes`], gunzipped there when it is gzip, and is then
//! piped into the database's own client inside its container, as a restore
//! is, through the Docker of the server the component runs on. The load holds the component lock, and an import never runs beside a
//! restore or another import of the same component.

use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::Utc;
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect,
};
use tokio::io::AsyncWriteExt;

use crate::{
    backup::{self, Restoring},
    controllers::backups::human_size,
    models::_entities::{apps, dump_imports},
    settings::Settings,
};

/// Where a dump comes from.
#[derive(Debug, Clone)]
pub enum Source {
    /// Sent with the request, under this file name.
    Upload(String),
    /// An https URL, fetched only from the addresses checked when it was
    /// given.
    Url {
        url: reqwest::Url,
        addrs: Vec<SocketAddr>,
    },
    /// An object in the backup storage.
    Bucket(String),
    /// A database container on the same server, that Roolify does not
    /// manage, of the same engine: dumped and loaded through a pipe, never
    /// a file. Checked by [`crate::import::copy::begin`].
    Container(String),
}

impl Source {
    /// What the panel shows: never a URL's query or user info, which can
    /// hold a signature or a password.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Upload(name) => format!("upload {name}"),
            Self::Url { url, .. } => format!(
                "https://{}{}{}",
                url.host_str().unwrap_or_default(),
                url.port().map(|p| format!(":{p}")).unwrap_or_default(),
                url.path()
            ),
            Self::Bucket(key) => format!("storage {key}"),
            Self::Container(name) => format!("container {name}"),
        }
    }
}

/// Whether `ip` is an address on the public internet: not private,
/// loopback, link-local, shared (CGNAT), multicast, documentation or
/// otherwise reserved, also when written as an IPv4-mapped IPv6 address.
#[must_use]
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, ..] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_documentation()
                || a.is_multicast()
                || x == 0
                || (x == 100 && (64..128).contains(&y))
                || (x == 192 && y == 0 && a.octets()[2] == 0)
                || (x == 198 && (18..20).contains(&y))
                || x >= 240)
        }
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return public(IpAddr::V4(v4));
            }
            let s = a.segments();
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                // Site-local: deprecated, still routed inside some networks.
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                // NAT64 and IPv4-compatible addresses reach IPv4 ones.
                || (s[0] == 0x64 && s[1] == 0xff9b)
                || s[..6].iter().all(|x| *x == 0))
        }
    }
}

/// An https URL whose host resolves only to public addresses. The fetch
/// connects to these addresses, so a DNS answer that changes in between
/// cannot point it inside.
///
/// # Errors
/// `BadRequest` for anything else.
pub async fn url_source(raw: &str) -> Result<Source> {
    let bad = |why: &str| Error::BadRequest(why.into());
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| bad("Give a full https:// URL."))?;
    if url.scheme() != "https" {
        return Err(bad("The URL must start with https://."));
    }
    let host = url
        .host_str()
        .ok_or_else(|| bad("The URL names no host."))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| bad("The URL's host did not resolve in time."))?
        .map_err(|_| bad("The URL's host does not resolve."))?
        .collect(),
    };
    if addrs.is_empty() || !addrs.iter().all(|a| public(a.ip())) {
        return Err(bad(
            "The URL must point to a public address, not a private, loopback or link-local one.",
        ));
    }
    Ok(Source::Url { url, addrs })
}

/// An object name in the backup storage.
///
/// # Errors
/// `BadRequest` for an empty name or one that climbs out with `..`.
pub fn bucket_source(raw: &str) -> Result<Source> {
    let key = raw.trim().trim_start_matches('/');
    if key.is_empty()
        || key
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(Error::BadRequest(
            "Give the name of a file in the backup storage, like dumps/app.sql.gz.".into(),
        ));
    }
    // Roolify's own backups restore with Restore, which checks who may
    // restore what; an import never reads them, the panel's included.
    if key.split('/').next() == Some(ROOLIFY_PREFIX) {
        return Err(Error::BadRequest(USE_RESTORE.into()));
    }
    Ok(Source::Bucket(key.to_string()))
}

/// The folder Roolify keeps its backups under, in the backup storage.
const ROOLIFY_PREFIX: &str = "roolify";
const USE_RESTORE: &str = "Use Restore for Roolify backups: an import reads only dumps you put in the backup storage yourself, outside roolify/.";

/// The source a form or an API call names: a URL or a file in the backup
/// storage, not both.
///
/// # Errors
/// `BadRequest` for none, both, or one that is refused.
pub async fn named_source(url: &str, key: &str) -> Result<Source> {
    match (url.trim().is_empty(), key.trim().is_empty()) {
        (false, true) => url_source(url).await,
        (true, false) => bucket_source(key),
        (true, true) => Err(Error::BadRequest(
            "Give a file, a URL or the name of a file in the backup storage.".into(),
        )),
        (false, false) => Err(Error::BadRequest(
            "Give a URL or a file in the backup storage, not both.".into(),
        )),
    }
}

/// What a dump file is, from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Sql,
    PgCustom,
    MongoArchive,
    Gzip,
}

impl Format {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sql => "plain SQL",
            Self::PgCustom => "pg_dump custom format",
            Self::MongoArchive => "mongodump archive",
            Self::Gzip => "gzip",
        }
    }
}

/// How many bytes [`sniff`] reads: a tar header's magic is at 257.
pub const HEAD: usize = 262;

/// The format of a dump that starts with `head`.
///
/// # Errors
/// `BadRequest` for an archive this import does not unpack.
pub fn sniff(head: &[u8]) -> Result<Format> {
    let refuse = |what: &str| {
        Err(Error::BadRequest(format!(
            "This is a {what} file. Import a plain SQL dump, a pg_dump custom-format dump (-Fc) or a mongodump --archive, gzipped or not."
        )))
    };
    if head.starts_with(&[0x1f, 0x8b]) {
        return Ok(Format::Gzip);
    }
    if head.starts_with(b"PGDMP") {
        return Ok(Format::PgCustom);
    }
    if head.starts_with(&[0x6d, 0xe2, 0x99, 0x81]) {
        return Ok(Format::MongoArchive);
    }
    if head.starts_with(b"PK\x03\x04") {
        return refuse("zip");
    }
    if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        return refuse("xz");
    }
    if head.starts_with(b"BZh") {
        return refuse("bzip2");
    }
    if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return refuse("zstd");
    }
    if head.get(257..262) == Some(b"ustar") {
        return refuse("tar");
    }
    // A SQL dump is text: control bytes other than tab, newlines, form feed
    // and escape mean a binary file (or UTF-16), which psql or mysql would
    // only choke on, quoting its bytes into the log.
    if head
        .iter()
        .any(|b| *b < 0x20 && !matches!(*b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b))
    {
        return Err(Error::BadRequest(
            "This file is not a dump this import reads: a plain SQL dump is UTF-8 text. Import a plain SQL dump, a pg_dump custom-format dump (-Fc) or a mongodump --archive, gzipped or not.".into(),
        ));
    }
    Ok(Format::Sql)
}

/// The shell snippet that loads a `format` dump into a `kind` database,
/// run inside its container with the dump on stdin. Passwords come from the
/// container's own environment, as for backups. A Postgres load is one
/// transaction: it lands whole or not at all.
#[must_use]
pub fn script(kind: &str, format: Format) -> Option<&'static str> {
    Some(match (kind, format) {
        ("postgres", Format::Sql) => {
            "psql -q -v ON_ERROR_STOP=1 --single-transaction -U postgres -d postgres"
        }
        ("postgres", Format::PgCustom) => {
            "pg_restore --single-transaction --clean --if-exists --no-owner --no-privileges -U postgres -d postgres"
        }
        ("mysql", Format::Sql) => "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        ("mariadb", Format::Sql) => "mariadb -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        ("mongodb", Format::MongoArchive) => {
            "mongorestore --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive --drop"
        }
        _ => return None,
    })
}

const MIB: u64 = 1024 * 1024;

/// The largest dump an import takes, before and after gunzip.
#[must_use]
pub fn max_bytes(ctx: &AppContext) -> u64 {
    ctx.shared_store
        .get::<Settings>()
        .unwrap_or_default()
        .import_max_mb
        .saturating_mul(MIB)
}

fn too_large(cap: u64) -> Error {
    Error::BadRequest(format!(
        "The dump is larger than the {} MB import limit (ROOLIFY_IMPORT_MAX_MB).",
        cap / MIB
    ))
}

/// A file written a chunk at a time, refused past `cap` bytes.
struct Sink {
    file: tokio::fs::File,
    size: u64,
    cap: u64,
}

impl Sink {
    async fn create(path: &Path, cap: u64) -> Result<Self> {
        Ok(Self {
            file: tokio::fs::File::create(path).await?,
            size: 0,
            cap,
        })
    }

    async fn write(&mut self, chunk: &[u8]) -> Result<()> {
        self.size += chunk.len() as u64;
        if self.size > self.cap {
            return Err(too_large(self.cap));
        }
        self.file.write_all(chunk).await?;
        Ok(())
    }

    async fn finish(mut self) -> Result<u64> {
        self.file.flush().await?;
        Ok(self.size)
    }
}

/// Gunzip `from` into `to`, refused past `cap` bytes unpacked.
fn gunzip(from: &Path, to: &Path, cap: u64) -> Result<u64> {
    let input = std::io::BufReader::new(std::fs::File::open(from)?);
    let mut unpacked = flate2::read::MultiGzDecoder::new(input).take(cap + 1);
    let mut out = std::io::BufWriter::new(std::fs::File::create(to)?);
    let n = std::io::copy(&mut unpacked, &mut out)
        .map_err(|e| Error::BadRequest(format!("The gzip file is damaged: {e}")))?;
    if n > cap {
        return Err(too_large(cap));
    }
    std::io::Write::flush(&mut out)?;
    Ok(n)
}

async fn head_of(path: &Path) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::with_capacity(HEAD);
    tokio::fs::File::open(path)
        .await?
        .take(HEAD as u64)
        .read_to_end(&mut buf)
        .await?;
    Ok(buf)
}

/// Why a component cannot take a dump now, if it cannot.
const NOT_A_DUMPED_DATABASE: &str =
    "Only Postgres, MySQL, MariaDB and MongoDB components take a dump import.";
const NOT_RUNNING: &str = "The database is not running: deploy it first.";

/// One import under way. It holds the component's restore claim until it
/// ends, so no restore or second import runs beside it.
pub struct Import {
    row: dump_imports::Model,
    app: apps::Model,
    source: Source,
    dir: PathBuf,
    cap: u64,
    sink: Option<Sink>,
    log: String,
    _claim: Restoring,
}

impl Import {
    /// Check that `app` can take a dump now, claim it and record the import
    /// as running.
    ///
    /// # Errors
    /// `BadRequest` with why when it cannot; a database failure.
    pub async fn begin(ctx: &AppContext, app: &apps::Model, source: Source) -> Result<Self> {
        if !backup::DUMPED.contains(&app.kind.as_str()) {
            return Err(Error::BadRequest(NOT_A_DUMPED_DATABASE.into()));
        }
        if backup::live_container(&ctx.db, app).await?.is_none() {
            return Err(Error::BadRequest(NOT_RUNNING.into()));
        }
        if matches!(source, Source::Bucket(_)) && backup::store(ctx).await?.is_none() {
            return Err(Error::BadRequest(
                "Set up the backup storage on the Settings page first.".into(),
            ));
        }
        let claim = Restoring::begin(app.id).ok_or_else(|| {
            Error::BadRequest(format!(
                "A restore or import is already running for {}.",
                app.slug
            ))
        })?;
        let row = dump_imports::ActiveModel {
            app_id: Set(app.id),
            source: Set(source.label()),
            status: Set("running".into()),
            log: Set(String::new()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await?;
        let dir = dir(ctx).join(row.id.to_string());
        tokio::fs::create_dir_all(&dir).await?;
        let cap = max_bytes(ctx);
        let sink = match source {
            Source::Upload(_) => Some(Sink::create(&dir.join("dump"), cap).await?),
            _ => None,
        };
        Ok(Self {
            row,
            app: app.clone(),
            source,
            dir,
            cap,
            sink,
            log: String::new(),
            _claim: claim,
        })
    }

    #[must_use]
    pub const fn id(&self) -> i64 {
        self.row.id
    }

    /// Write the next chunk of an upload.
    ///
    /// # Errors
    /// Past the size limit, or I/O.
    pub async fn receive(&mut self, chunk: &[u8]) -> Result<()> {
        match &mut self.sink {
            Some(s) => s.write(chunk).await,
            None => Err(Error::string("only an upload receives chunks")),
        }
    }

    /// Finish the import in a task of its own: the request that started it
    /// can end, or be cut off, without stopping it. `received` is how the
    /// upload went (`Ok` for the other sources).
    pub fn spawn(self, ctx: &AppContext, received: Result<()>) {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let id = self.id();
            if let Err(e) = self.run(&ctx, received).await {
                tracing::warn!(import = id, error = %e, "could not record a dump import");
            }
        });
    }

    /// Fetch, unpack and load the dump, and record how it went.
    ///
    /// # Errors
    /// Only a database failure recording it: what fails on the way is
    /// recorded on the import.
    pub async fn run(
        mut self,
        ctx: &AppContext,
        received: Result<()>,
    ) -> Result<dump_imports::Model> {
        let outcome = match received {
            Ok(()) => self.steps(ctx).await,
            Err(e) => Err(e),
        };
        let _ = tokio::fs::remove_dir_all(&self.dir).await;
        let (status, error) = match outcome {
            Ok(()) => {
                self.note("Done.");
                ("done", None)
            }
            Err(e) => {
                let why = message(&e);
                self.note(&format!("Failed: {why}"));
                ("failed", Some(why))
            }
        };
        Ok(dump_imports::ActiveModel {
            id: Unchanged(self.row.id),
            status: Set(status.into()),
            error: Set(error),
            log: Set(self.log.clone()),
            finished_at: Set(Some(Utc::now().into())),
            ..Default::default()
        }
        .update(&ctx.db)
        .await?)
    }

    fn note(&mut self, line: &str) {
        self.log
            .push_str(&format!("{} {line}\n", Utc::now().format("%H:%M:%S")));
    }

    /// Add `line` to the log the panel shows while the import runs.
    async fn step(&mut self, ctx: &AppContext, line: &str) -> Result<()> {
        self.note(line);
        dump_imports::ActiveModel {
            id: Unchanged(self.row.id),
            log: Set(self.log.clone()),
            ..Default::default()
        }
        .update(&ctx.db)
        .await?;
        Ok(())
    }

    async fn steps(&mut self, ctx: &AppContext) -> Result<()> {
        if let Source::Container(from) = self.source.clone() {
            return self.copy(ctx, &from).await;
        }
        let file = self.dir.join("dump");
        match self.source.clone() {
            Source::Container(_) => unreachable!("copied above"),
            Source::Upload(_) => {
                let size = self
                    .sink
                    .take()
                    .ok_or_else(|| Error::string("the upload has no file"))?
                    .finish()
                    .await?;
                self.step(ctx, &format!("Received {}.", size_of(size)))
                    .await?;
            }
            Source::Url { url, addrs } => {
                let label = self.source.label();
                self.step(ctx, &format!("Downloading {label}…")).await?;
                let size = download(&url, &addrs, &file, self.cap).await?;
                self.step(ctx, &format!("Downloaded {}.", size_of(size)))
                    .await?;
            }
            Source::Bucket(key) => {
                self.step(ctx, &format!("Reading {key} from the backup storage…"))
                    .await?;
                let size = from_storage(ctx, &key, &file, self.cap).await?;
                self.step(ctx, &format!("Read {}.", size_of(size))).await?;
            }
        }
        if tokio::fs::metadata(&file).await?.len() == 0 {
            return Err(Error::BadRequest("The dump is empty.".into()));
        }
        let mut format = sniff(&head_of(&file).await?)?;
        let mut file = file;
        if format == Format::Gzip {
            self.step(ctx, "Unpacking gzip…").await?;
            let to = self.dir.join("unpacked");
            let (from, cap) = (file.clone(), self.cap);
            let size = tokio::task::spawn_blocking(move || gunzip(&from, &to, cap))
                .await
                .map_err(|e| Error::string(&format!("gunzip stopped: {e}")))??;
            let _ = tokio::fs::remove_file(&file).await;
            file = self.dir.join("unpacked");
            self.step(ctx, &format!("Unpacked {}.", size_of(size)))
                .await?;
            format = sniff(&head_of(&file).await?)?;
            if format == Format::Gzip {
                return Err(Error::BadRequest("The dump is gzipped twice.".into()));
            }
        }
        let kind = self.app.kind.clone();
        let label = crate::models::databases::find(&kind).map_or(kind.as_str(), |k| k.label);
        let script = script(&kind, format).ok_or_else(|| {
            Error::BadRequest(format!(
                "A {} dump does not load into {label}.",
                format.label()
            ))
        })?;
        let tool = script.split_whitespace().next().unwrap_or_default();
        // The Docker of the server the component runs on.
        let dumper = backup::dumper_for(ctx, &self.app).await?;
        // Under the lock, so the container cannot be replaced mid-load. The
        // load is never timed out: a large dump takes as long as it takes.
        let held = crate::runtime::hold(&[self.app.id]).await;
        let container = backup::live_container(&ctx.db, &self.app)
            .await?
            .ok_or_else(|| Error::BadRequest(NOT_RUNNING.into()))?;
        self.step(
            ctx,
            &format!(
                "Loading a {} dump into {container} with {tool}…",
                format.label()
            ),
        )
        .await?;
        let loaded = dumper.load(&container, script, &file).await;
        drop(held);
        loaded
    }

    /// Stream the dump of container `from` into this component's container.
    async fn copy(&mut self, ctx: &AppContext, from: &str) -> Result<()> {
        let kind = self.app.kind.clone();
        let (dump, load) = crate::import::copy::scripts(&kind)
            .ok_or_else(|| Error::BadRequest(NOT_A_DUMPED_DATABASE.into()))?;
        let dumper = backup::dumper_for(ctx, &self.app).await?;
        let held = crate::runtime::hold(&[self.app.id]).await;
        let container = backup::live_container(&ctx.db, &self.app)
            .await?
            .ok_or_else(|| Error::BadRequest(NOT_RUNNING.into()))?;
        let tool = dump.split_whitespace().next().unwrap_or_default();
        if kind == "postgres" {
            self.step(
                ctx,
                &format!("Only {from}'s POSTGRES_DB database is copied; its other databases stay behind."),
            )
            .await?;
        }
        self.step(
            ctx,
            &format!(
                "Copying {from} into {container} with {tool}, through a pipe; {from} is only read…"
            ),
        )
        .await?;
        let limit = crate::import::copy::LIMIT;
        let copied =
            tokio::time::timeout(limit, dumper.pipe(from, dump, &container, load, self.cap))
                .await
                .unwrap_or_else(|_| {
                    Err(Error::BadRequest(format!(
                        "The copy did not finish within {} minutes and was stopped.",
                        limit.as_secs() / 60
                    )))
                });
        drop(held);
        // Only a Postgres load is one transaction; the others keep what
        // they ran before the stream stopped.
        let n = copied.map_err(|e| {
            if kind == "postgres" {
                e
            } else {
                Error::BadRequest(format!(
                    "{} {} may now hold part of the copy: restore its last backup or copy again.",
                    message(&e),
                    self.app.slug
                ))
            }
        })?;
        if n == 0 {
            return Err(Error::BadRequest(format!("The dump of {from} was empty.")));
        }
        self.step(ctx, &format!("Copied {}.", size_of(n))).await
    }
}

fn size_of(bytes: u64) -> String {
    human_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

/// The words a failure shows: a refusal's own, else the error's.
#[must_use]
pub fn message(e: &Error) -> String {
    match e {
        Error::BadRequest(m) => m.clone(),
        e => e.to_string(),
    }
}

/// The longest a URL download may take, start to end.
/// ponytail: fixed; a setting if real dumps need longer.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(30 * 60);

/// Stream `url` into `path`, connecting only to `addrs` and following no
/// redirect.
async fn download(url: &reqwest::Url, addrs: &[SocketAddr], path: &Path, cap: u64) -> Result<u64> {
    let failed = |e: reqwest::Error| {
        Error::BadRequest(if e.is_timeout() {
            format!(
                "The download did not finish within {} minutes.",
                DOWNLOAD_LIMIT.as_secs() / 60
            )
        } else {
            format!("Download failed: {}", e.without_url())
        })
    };
    let host = url.host_str().unwrap_or_default();
    let client = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, addrs)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(60))
        // A slow drip must not hold the component's restore claim forever.
        .timeout(DOWNLOAD_LIMIT)
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(failed)?;
    let mut res = client.get(url.clone()).send().await.map_err(failed)?;
    if res.status().is_redirection() {
        return Err(Error::BadRequest(
            "The URL redirects. Give the address it redirects to.".into(),
        ));
    }
    if !res.status().is_success() {
        return Err(Error::BadRequest(format!(
            "The server answered {}.",
            res.status()
        )));
    }
    if res.content_length().is_some_and(|n| n > cap) {
        return Err(too_large(cap));
    }
    let mut sink = Sink::create(path, cap).await?;
    while let Some(chunk) = res.chunk().await.map_err(failed)? {
        sink.write(&chunk).await?;
    }
    sink.finish().await
}

/// Copy object `key` from the backup storage into `path`, as it is.
async fn from_storage(ctx: &AppContext, key: &str, path: &Path, cap: u64) -> Result<u64> {
    let op = backup::store(ctx)
        .await?
        .ok_or_else(|| Error::BadRequest("Set up the backup storage first.".into()))?;
    let size = op
        .stat(key)
        .await
        .map_err(|e| Error::BadRequest(format!("{key} could not be read: {}", e.kind())))?
        .content_length();
    if size > cap {
        return Err(too_large(cap));
    }
    // A sealed object is a Roolify backup moved out of roolify/: never
    // opened here.
    if backup::sealed(&op, key).await? {
        return Err(Error::BadRequest(USE_RESTORE.into()));
    }
    backup::download(&op, key, path, None).await?;
    Ok(tokio::fs::metadata(path).await?.len())
}

fn dir(ctx: &AppContext) -> PathBuf {
    ctx.shared_store
        .get::<Settings>()
        .unwrap_or_default()
        .data_dir
        .join("imports")
}

/// The newest imports of component `app_id`.
///
/// # Errors
/// Database failure.
pub async fn recent(ctx: &AppContext, app_id: i64) -> Result<Vec<dump_imports::Model>> {
    Ok(dump_imports::Entity::find()
        .filter(dump_imports::Column::AppId.eq(app_id))
        .order_by_desc(dump_imports::Column::Id)
        .limit(5)
        .all(&ctx.db)
        .await?)
}

/// At boot: an import the last run left half done is a failed one, and its
/// files go.
pub async fn sweep(ctx: &AppContext) {
    let _ = dump_imports::Entity::update_many()
        .col_expr(dump_imports::Column::Status, "failed".into())
        .col_expr(
            dump_imports::Column::Error,
            Some("the panel stopped during the import".to_string()).into(),
        )
        .filter(dump_imports::Column::Status.eq("running"))
        .exec(&ctx.db)
        .await;
    let _ = tokio::fs::remove_dir_all(dir(ctx)).await;
}
