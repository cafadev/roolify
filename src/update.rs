//! Self-update. Read the latest release, check its minisign signature
//! against the embedded key, snapshot roolify.db, keep the running binary
//! and config as `.prev`, swap in the new ones, and leave a marker. The
//! systemd unit restarts the panel; a boot that gets past migrations clears
//! the marker, and if the new version cannot start, the OnFailure unit
//! (installed by install.sh) puts `.prev` and the snapshot back.

use std::path::{Path, PathBuf};

use loco_rs::{Error, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection};
use serde::Deserialize;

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

fn numbers(v: &str) -> Option<Vec<u64>> {
    v.trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect()
}

/// Whether release `tag` (like `v0.2.0`) is newer than `current` (`0.1.0`).
#[must_use]
pub fn newer(tag: &str, current: &str) -> bool {
    matches!((numbers(tag), numbers(current)), (Some(t), Some(c)) if t > c)
}

/// A newer release, with the download URLs for this CPU.
#[derive(Debug, Clone)]
pub struct Available {
    pub tag: String,
    pub tarball: String,
    pub signature: String,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

/// The latest release at `api` (GitHub's releases/latest JSON), when it is
/// newer than `current` and has a signed tarball for this CPU.
///
/// # Errors
/// Network failure or an unexpected answer.
pub async fn check(api: &str, current: &str) -> Result<Option<Available>> {
    let res = crate::http::client()?
        .get(api)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| {
            Error::string(&format!(
                "could not read the latest release: {}",
                e.without_url()
            ))
        })?;
    if !res.status().is_success() {
        return Err(Error::string(&format!(
            "the release server answered HTTP {}",
            res.status().as_u16()
        )));
    }
    let body = res.bytes().await.map_err(|e| {
        Error::string(&format!(
            "could not read the latest release: {}",
            e.without_url()
        ))
    })?;
    let r: Release = serde_json::from_slice(&body)
        .map_err(|e| Error::string(&format!("unexpected release data: {e}")))?;
    if !newer(&r.tag_name, current) {
        return Ok(None);
    }
    let name = format!("roolify-{}-linux.tar.gz", arch());
    let url = |n: &str| {
        r.assets
            .iter()
            .find(|a| a.name == n)
            .map(|a| a.browser_download_url.clone())
    };
    match (url(&name), url(&format!("{name}.minisig"))) {
        (Some(tarball), Some(signature)) => Ok(Some(Available {
            tag: r.tag_name,
            tarball,
            signature,
        })),
        _ => Err(Error::string(&format!(
            "{} has no signed build for {}",
            r.tag_name,
            arch()
        ))),
    }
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
    let tarball = download(&a.tarball).await?;
    let signature = String::from_utf8(download(&a.signature).await?)
        .map_err(|_| Error::string("the release signature is not text"))?;
    verify(public_key, &tarball, &signature)?;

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
