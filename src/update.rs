//! Self-update. Read the latest release, check its minisign signature
//! against the embedded key, snapshot roolify.db, keep the running binary
//! and config as `.prev`, swap in the new ones, and leave a marker. The
//! systemd unit restarts the panel; a boot that gets past migrations clears
//! the marker, and if the new version cannot start, the OnFailure unit
//! (installed by install.sh) puts `.prev` and the snapshot back.
//!
//! The panel follows the stable or the edge channel, may update itself on a
//! timer when an Admin turns that on, and installs nothing until the
//! pre-flight checks pass.

use std::path::{Path, PathBuf};

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::{models::panel_secrets, secrets::SecretKey, settings::Settings};
use serde::{Deserialize, Serialize};

/// The release signing key; install.sh carries the same one.
pub const PUBLIC_KEY: &str = "RWTZip8h/zwl1W6+67qaAAIfkOb+MmFL1FgOf99cuAEqOsxZMqpRPqw8";

/// The CPU name in release tarball names: `roolify-<arch>-linux.tar.gz`.
#[must_use]
pub const fn arch() -> &'static str {
    std::env::consts::ARCH
}

/// # Errors
/// When the key or signature does not parse, or the data does not match.
pub fn verify(public_key: &str, data: &[u8], signature: &str) -> Result<()> {
    let bad = |e: minisign_verify::Error| {
        Error::string(&format!("the release signature does not verify: {e}"))
    };
    let pk = minisign_verify::PublicKey::from_base64(public_key).map_err(bad)?;
    let sig = minisign_verify::Signature::decode(signature).map_err(bad)?;
    pk.verify(data, &sig, false).map_err(bad)
}

/// The release workflow signs each tarball with the trusted comment
/// `roolify <tag> <file>`, inside what the signature covers. An older
/// signed release served under a newer tag says its own tag there.
///
/// # Errors
/// When the signature does not parse or names another release.
pub fn signed_for(signature: &str, tag: &str) -> Result<()> {
    let sig = minisign_verify::Signature::decode(signature)
        .map_err(|e| Error::string(&format!("the release signature does not verify: {e}")))?;
    let want = format!("roolify {tag} roolify-{}-linux.tar.gz", arch());
    if sig.trusted_comment().trim() == want {
        Ok(())
    } else {
        Err(Error::string(&format!(
            "the signature is for \"{}\", not {tag}",
            sig.trusted_comment().trim()
        )))
    }
}

fn version(tag: &str) -> Option<semver::Version> {
    semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// Whether release `tag` (like `v0.2.0` or `v0.3.0-rc.1`) is newer than
/// `current` (`0.1.0`), by semver: a pre-release sits below its release.
#[must_use]
pub fn newer(tag: &str, current: &str) -> bool {
    matches!((version(tag), version(current)), (Some(t), Some(c)) if t > c)
}

/// Which releases the panel follows. A release is edge when GitHub marks it
/// a pre-release, which the release workflow does for a tag with a hyphen
/// (`v0.4.0-rc.1`); stable sees only the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Edge,
}

impl Channel {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stable" => Some(Self::Stable),
            "edge" => Some(Self::Edge),
            _ => None,
        }
    }
}

/// One release's notes, for "what changed".
#[derive(Debug, Clone, Serialize)]
pub struct Note {
    pub tag: String,
    pub name: String,
    pub body: String,
    pub url: String,
    /// The day it was published, `YYYY-MM-DD`.
    pub date: String,
    pub prerelease: bool,
}

/// A newer release, with the download URLs for this CPU.
#[derive(Debug, Clone)]
pub struct Available {
    pub tag: String,
    pub tarball: String,
    pub signature: String,
    /// Every release on the channel after the running one up to `tag`,
    /// newest first.
    pub notes: Vec<Note>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    assets: Vec<Asset>,
}

/// The most releases read, over all pages; the oldest past it never show.
const MAX_RELEASES: usize = 300;

/// The `rel="next"` URL of a `Link` header, as GitHub pages its lists.
#[must_use]
pub fn next_page(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|p| p.trim() == r#"rel="next""#)
            .then(|| {
                url.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string()
            })
    })
}

/// Every release at `api`, following the pages up to [`MAX_RELEASES`].
async fn releases(api: &str) -> Result<Vec<Release>> {
    let failed = |e: reqwest::Error| {
        Error::string(&format!("could not read the releases: {}", e.without_url()))
    };
    let client = crate::http::client()?;
    let mut all = Vec::new();
    let mut url = Some(api.to_string());
    while let Some(u) = url.take() {
        let res = client
            .get(&u)
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(failed)?;
        if !res.status().is_success() {
            return Err(Error::string(&format!(
                "the release server answered HTTP {}",
                res.status().as_u16()
            )));
        }
        url = res
            .headers()
            .get(reqwest::header::LINK)
            .and_then(|v| v.to_str().ok())
            .and_then(next_page);
        let body = res.bytes().await.map_err(failed)?;
        let page: Vec<Release> = serde_json::from_slice(&body)
            .map_err(|e| Error::string(&format!("unexpected release data: {e}")))?;
        if page.is_empty() {
            break;
        }
        all.extend(page);
        if all.len() >= MAX_RELEASES {
            all.truncate(MAX_RELEASES);
            break;
        }
    }
    Ok(all)
}

/// The newest release on `channel` at `api` (GitHub's releases list JSON)
/// that is newer than `current` and has a signed tarball for this CPU. A
/// newer release still without that build is passed over until it has one.
///
/// # Errors
/// Network failure, an unexpected answer, or newer releases none of which
/// has a signed build for this CPU.
pub async fn check(api: &str, channel: Channel, current: &str) -> Result<Option<Available>> {
    let mut list: Vec<(semver::Version, Release)> = releases(api)
        .await?
        .into_iter()
        .filter(|r| !r.draft && (channel == Channel::Edge || !r.prerelease))
        .filter(|r| newer(&r.tag_name, current))
        .filter_map(|r| Some((version(&r.tag_name)?, r)))
        .collect();
    list.sort_by(|a, b| b.0.cmp(&a.0));
    let Some((_, newest)) = list.first() else {
        return Ok(None);
    };
    let name = format!("roolify-{}-linux.tar.gz", arch());
    let build = |r: &Release| {
        let url = |n: &str| {
            r.assets
                .iter()
                .find(|a| a.name == n)
                .map(|a| a.browser_download_url.clone())
        };
        Some((url(&name)?, url(&format!("{name}.minisig"))?))
    };
    let Some(at) = list.iter().position(|(_, r)| build(r).is_some()) else {
        return Err(Error::string(&format!(
            "{} has no signed build for {}",
            newest.tag_name,
            arch()
        )));
    };
    let (tarball, signature) = build(&list[at].1).unwrap_or_default();
    let tag = list[at].1.tag_name.clone();
    let notes = list
        .into_iter()
        .skip(at)
        .map(|(_, r)| Note {
            name: r
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| r.tag_name.clone()),
            tag: r.tag_name,
            body: r.body.unwrap_or_default().trim().to_string(),
            // A link the page shows: web addresses only, never `javascript:`.
            url: if r.html_url.starts_with("https://") || r.html_url.starts_with("http://") {
                r.html_url
            } else {
                String::new()
            },
            date: r
                .published_at
                .unwrap_or_default()
                .chars()
                .take(10)
                .collect(),
            prerelease: r.prerelease,
        })
        .collect();
    Ok(Some(Available {
        tag,
        tarball,
        signature,
        notes,
    }))
}

/// What an update replaces and where it keeps its state.
#[derive(Debug, Clone)]
pub struct Paths {
    pub exe: PathBuf,
    /// production.yaml, when the panel runs from LOCO_CONFIG_FOLDER.
    pub config: Option<PathBuf>,
    pub data_dir: PathBuf,
}

impl Paths {
    /// The running binary and its config.
    ///
    /// # Errors
    /// When the running binary's path is unknown.
    pub fn current(data_dir: &Path) -> Result<Self> {
        Ok(Self {
            exe: std::env::current_exe()?,
            config: std::env::var_os("LOCO_CONFIG_FOLDER")
                .map(|d| PathBuf::from(d).join("production.yaml")),
            data_dir: data_dir.to_path_buf(),
        })
    }
}

fn marker(data_dir: &Path) -> PathBuf {
    data_dir.join("updates").join("pending")
}

fn tried_file(data_dir: &Path) -> PathBuf {
    data_dir.join("updates").join("tried")
}

/// The last release whose files an update started to swap in. Running an
/// older version than this means it was rolled back.
#[must_use]
pub fn tried(data_dir: &Path) -> Option<String> {
    std::fs::read_to_string(tried_file(data_dir))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// A release tarball is about 15 MiB; refuse anything far larger.
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;

async fn download(url: &str) -> Result<Vec<u8>> {
    let res = crate::http::client()?
        .get(url)
        .timeout(std::time::Duration::from_secs(300))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| Error::string(&format!("download failed: {}", e.without_url())))?;
    if res.content_length().is_some_and(|n| n > MAX_DOWNLOAD) {
        return Err(Error::string(
            "the download is larger than a release can be",
        ));
    }
    Ok(res
        .bytes()
        .await
        .map_err(|e| Error::string(&format!("download failed: {}", e.without_url())))?
        .to_vec())
}

/// Copy `from` beside `to`, then rename it over `to`, so `to` is never half
/// written.
async fn replace(from: &Path, to: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let staged = to.with_extension("new");
    tokio::fs::copy(from, &staged).await?;
    tokio::fs::set_permissions(&staged, std::fs::Permissions::from_mode(mode)).await?;
    tokio::fs::rename(&staged, to).await?;
    Ok(())
}

fn prev(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".prev");
    PathBuf::from(s)
}

static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Install `a`: nothing changes until the signature verifies.
///
/// # Errors
/// Download, signature, unpack or file system failure.
pub async fn apply(
    db: &DatabaseConnection,
    public_key: &str,
    a: &Available,
    paths: &Paths,
    current: &str,
) -> Result<()> {
    // One update at a time, whether an Admin or the timer started it.
    let _one = BUSY
        .try_lock()
        .map_err(|_| Error::string("another update is already installing"))?;
    let tarball = download(&a.tarball).await?;
    let signature = String::from_utf8(download(&a.signature).await?)
        .map_err(|_| Error::string("the release signature is not text"))?;
    verify(public_key, &tarball, &signature)?;
    signed_for(&signature, &a.tag)?;

    let dir = paths.data_dir.join("updates");
    let unpacked = dir.join(&a.tag);
    let _ = tokio::fs::remove_dir_all(&unpacked).await;
    tokio::fs::create_dir_all(&unpacked).await?;
    let file = dir.join(format!("{}.tar.gz", a.tag));
    tokio::fs::write(&file, &tarball).await?;
    let out = tokio::process::Command::new("tar")
        .args(["--no-same-owner", "-xzf"])
        .arg(&file)
        .arg("-C")
        .arg(&unpacked)
        // Only the two files a release carries, whatever else it holds.
        .args(["roolify", "config/production.yaml"])
        .output()
        .await?;
    if !out.status.success() {
        return Err(Error::string(&format!(
            "could not unpack {}: {}",
            a.tag,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let new_exe = unpacked.join("roolify");
    if !new_exe.is_file() {
        return Err(Error::string(&format!("{} has no roolify binary", a.tag)));
    }

    // The database as it was before the new version migrates it.
    let snapshot = dir.join(format!("roolify-{current}.db"));
    let _ = tokio::fs::remove_file(&snapshot).await;
    let quoted = snapshot.display().to_string().replace('\'', "''");
    db.execute_unprepared(&format!("VACUUM INTO '{quoted}'"))
        .await?;

    tokio::fs::copy(&paths.exe, prev(&paths.exe)).await?;
    if let Some(config) = &paths.config {
        if config.is_file() {
            tokio::fs::copy(config, prev(config)).await?;
        }
    }
    // The marker goes first so a crash mid-swap still rolls back; a swap
    // that fails here puts the old files back and drops it.
    tokio::fs::write(marker(&paths.data_dir), snapshot.display().to_string()).await?;
    let new_config = unpacked.join("config/production.yaml");
    let swapped = async {
        // On disk, not in the database: a rollback restores the snapshot
        // but leaves this, so the panel knows the tag did not stay up.
        tokio::fs::write(tried_file(&paths.data_dir), &a.tag).await?;
        replace(&new_exe, &paths.exe, 0o755).await?;
        if let (Some(config), true) = (&paths.config, new_config.is_file()) {
            replace(&new_config, config, 0o644).await?;
        }
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = swapped {
        let _ = replace(&prev(&paths.exe), &paths.exe, 0o755).await;
        if let Some(config) = &paths.config {
            let _ = replace(&prev(config), config, 0o644).await;
        }
        let _ = tokio::fs::remove_file(marker(&paths.data_dir)).await;
        let _ = tokio::fs::remove_file(tried_file(&paths.data_dir)).await;
        return Err(e);
    }
    let _ = tokio::fs::remove_dir_all(&unpacked).await;
    let _ = tokio::fs::remove_file(&file).await;
    Ok(())
}

/// How long a new version must run before its update counts as done. A
/// crash loop inside this window trips systemd's start limit while the
/// marker is still there, so the rollback unit acts.
pub const SETTLE: std::time::Duration = std::time::Duration::from_secs(90);

/// The running version booted and stayed up: the update stands.
///
/// # Errors
/// When the marker exists and cannot be removed.
pub fn confirm(data_dir: &Path) -> Result<()> {
    match std::fs::remove_file(marker(data_dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// One pre-flight check, as Settings > Update lists it.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub label: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Room an update needs beside the database snapshot: the tarball, its
/// unpacked binary and the `.prev` and staged copies of the running one.
const ROOM: u64 = 256 * 1024 * 1024;

/// What must hold before an update installs. `service` is whether the
/// panel runs under the systemd unit install.sh writes.
///
/// # Errors
/// Database failure.
pub async fn preflight(
    db: &DatabaseConnection,
    paths: &Paths,
    service: bool,
) -> Result<Vec<Check>> {
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

    use crate::models::_entities::{backups, deployments};

    let mut checks = Vec::new();
    let mut add = |label, ok, detail: String| checks.push(Check { label, ok, detail });

    add(
        "Restart and rollback",
        service,
        if service {
            "systemd restarts the panel and puts this version back if the new one cannot start."
        } else {
            "Self-update needs the systemd service that install.sh sets up."
        }
        .into(),
    );

    let settling = marker(&paths.data_dir).exists();
    add(
        "No update settling",
        !settling,
        if settling {
            "The last update has not stayed up 90 seconds yet; try again in a moment.".into()
        } else {
            "The last update stands.".into()
        },
    );

    let deploys = deployments::Entity::find()
        .filter(deployments::Column::Status.is_in(["queued", "running"]))
        .count(db)
        .await?;
    let backups = backups::Entity::find()
        .filter(backups::Column::Status.eq("running"))
        .count(db)
        .await?;
    let busy = match (deploys, backups) {
        (0, 0) => "No deploy or backup in progress.".to_string(),
        (d, b) => format!(
            "{d} deploy(s) and {b} backup(s) in progress; the restart would cut them short. Wait for them to finish."
        ),
    };
    add("Nothing running", deploys == 0 && backups == 0, busy);

    let db_bytes = db
        .query_one_raw(sea_orm::Statement::from_string(
            db.get_database_backend(),
            "SELECT page_count * page_size AS n FROM pragma_page_count(), pragma_page_size()",
        ))
        .await?
        .and_then(|r| r.try_get::<i64>("", "n").ok())
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0);
    let need = db_bytes + ROOM;
    let free = paths
        .data_dir
        .ancestors()
        .find_map(|p| rustix::fs::statvfs(p).ok())
        .map(|s| s.f_bavail.saturating_mul(s.f_frsize));
    let mib = |b: u64| b / (1024 * 1024);
    add(
        "Disk space",
        free.is_some_and(|f| f >= need),
        match free {
            Some(f) => format!("{} MiB free, {} MiB needed.", mib(f), mib(need)),
            None => "Could not read the free space.".into(),
        },
    );

    let dir = paths.exe.parent().unwrap_or_else(|| Path::new("/"));
    let writable = rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok();
    add(
        "Binary replaceable",
        writable,
        if writable {
            format!("{} can be replaced.", paths.exe.display())
        } else {
            format!("{} is not writable.", dir.display())
        },
    );
    Ok(checks)
}

/// The first check that does not pass, as a sentence.
#[must_use]
pub fn blocker(checks: &[Check]) -> Option<String> {
    checks
        .iter()
        .find(|c| !c.ok)
        .map(|c| format!("{}: {}", c.label, c.detail))
}

/// How the panel updates, set in Settings > Update.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub channel: Channel,
    /// Install new releases on the channel by itself. Off by default.
    pub auto: bool,
}

const POLICY: &str = "update_policy";

/// # Errors
/// Database failure, or a saved policy the panel key cannot open.
pub async fn policy(db: &DatabaseConnection, key: &SecretKey) -> Result<Policy> {
    let Some(sealed) = panel_secrets::sealed(db, POLICY).await? else {
        return Ok(Policy::default());
    };
    let json = key
        .open(&sealed)
        .map_err(|_| Error::string("the update settings could not be decrypted"))?;
    serde_json::from_str(&json).map_err(|e| Error::string(&format!("invalid update settings: {e}")))
}

/// # Errors
/// Database failure.
pub async fn save_policy(db: &DatabaseConnection, key: &SecretKey, p: &Policy) -> Result<()> {
    let json = serde_json::to_string(p)?;
    Ok(panel_secrets::save(db, key, POLICY, &json).await?)
}

/// One pass of the automatic update: the tag installed, after which the
/// panel restarts, or `None` when it is off, up to date, or the newest
/// release is one that was rolled back.
///
/// # Errors
/// Release check, pre-flight or install failure.
pub async fn auto_update(
    db: &DatabaseConnection,
    key: &SecretKey,
    public_key: &str,
    api: &str,
    paths: &Paths,
    service: bool,
    current: &str,
) -> Result<Option<String>> {
    let p = policy(db, key).await?;
    if !p.auto {
        return Ok(None);
    }
    let Some(a) = check(api, p.channel, current).await? else {
        return Ok(None);
    };
    if tried(&paths.data_dir).as_deref() == Some(a.tag.as_str()) {
        tracing::info!(tag = %a.tag, "skipping a release that was rolled back");
        return Ok(None);
    }
    if let Some(why) = blocker(&preflight(db, paths, service).await?) {
        return Err(Error::string(&format!("{} waits: {why}", a.tag)));
    }
    apply(db, public_key, &a, paths, current).await?;
    Ok(Some(a.tag))
}

/// How often the timer looks for a release when automatic updates are on.
pub const AUTO_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Whether the panel runs under the unit install.sh writes, which restarts
/// it after the exit (Restart=always) and rolls it back; only it sets this.
/// INVOCATION_ID is not enough: any systemd service has it, CI runners too.
#[must_use]
pub fn under_service() -> bool {
    std::env::var_os("ROOLIFY_SELF_UPDATE").is_some()
}

/// Exit a second from now, so the answer reaches the browser first; systemd
/// starts the new binary.
pub fn restart_soon() {
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        std::process::exit(0);
    });
}

/// Look for a release every [`AUTO_EVERY`], the first time once a fresh
/// update has had time to settle.
pub fn spawn_auto(ctx: AppContext, current: &'static str) {
    if std::env::var_os("ROOLIFY_RELEASE_API").is_some() {
        tracing::warn!(
            "ROOLIFY_RELEASE_API is no longer read; set ROOLIFY_RELEASES_API to a releases list URL"
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(SETTLE * 2).await;
        loop {
            let pass = async {
                let s = ctx
                    .shared_store
                    .get::<Settings>()
                    .ok_or_else(|| Error::string("settings missing"))?;
                let key = ctx
                    .shared_store
                    .get::<SecretKey>()
                    .ok_or_else(|| Error::string("panel key missing"))?;
                let paths = Paths::current(&s.data_dir)?;
                auto_update(
                    &ctx.db,
                    &key,
                    PUBLIC_KEY,
                    &s.releases_api,
                    &paths,
                    under_service(),
                    current,
                )
                .await
            };
            match pass.await {
                Ok(Some(tag)) => {
                    tracing::info!(%tag, "updated automatically; restarting");
                    restart_soon();
                    return;
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "automatic update did not run"),
            }
            tokio::time::sleep(AUTO_EVERY).await;
        }
    });
}
