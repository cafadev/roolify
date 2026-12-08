//! Roolify's own settings, read from the `settings:` block of Loco's config.

use std::{fmt::Display, net::Ipv4Addr, path::PathBuf, str::FromStr};

use loco_rs::{app::AppContext, Error, Result};
use serde::{Deserialize, Deserializer};

use crate::listen::Listen;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub listen: Listen,
    pub data_dir: PathBuf,
    #[serde(deserialize_with = "empty_none")]
    pub public_ip: Option<Ipv4Addr>,
    #[serde(deserialize_with = "empty_none")]
    pub panel_domain: Option<String>,
    #[serde(deserialize_with = "empty_none")]
    pub acme_email: Option<String>,
    /// The panel host's base domain: its public components answer on
    /// `<slug>.<base_domain>`. A wildcard DNS record points it here.
    #[serde(deserialize_with = "empty_none")]
    pub base_domain: Option<String>,
    pub health_timeout_secs: u64,
    /// How long a worker must stay up, with no restart, to pass its check.
    pub worker_settle_secs: u64,
    /// How long a deploy's image pull may go without a progress line from
    /// Docker before it is given up, so a stalled registry cannot keep the
    /// component locked.
    pub pull_idle_secs: u64,
    /// Start Caddy and the `roolify` network at boot. On in production.
    pub manage_runtime: bool,
    /// Where cgroup v2 is mounted; the dev stack points it at the host's.
    pub cgroup_root: PathBuf,
    /// Where the host's /proc is mounted.
    pub proc_root: PathBuf,
    /// GitHub's releases list JSON for self-update; the panel picks the
    /// newest on its channel.
    pub releases_api: String,
    /// GitHub's API root, for commit statuses.
    pub github_api: String,
    /// The largest database dump an import takes, in MiB, before and after
    /// gunzip. The file sits in the data dir while it loads.
    pub import_max_mb: u64,
}

/// Env-templated config yields `""` for an unset variable: treat it as none.
fn empty_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: Display,
{
    match Option::<String>::deserialize(d)?.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => v.parse().map(Some).map_err(serde::de::Error::custom),
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: Listen::Tcp(([127, 0, 0, 1], 8000).into()),
            data_dir: PathBuf::from("/var/lib/roolify"),
            public_ip: None,
            panel_domain: None,
            acme_email: None,
            base_domain: None,
            health_timeout_secs: 60,
            worker_settle_secs: 10,
            pull_idle_secs: 120,
            manage_runtime: false,
            cgroup_root: PathBuf::from("/sys/fs/cgroup"),
            proc_root: PathBuf::from("/proc"),
            releases_api: "https://api.github.com/repos/cafadev/roolify/releases?per_page=30"
                .into(),
            github_api: "https://api.github.com".into(),
            import_max_mb: 10_240,
        }
    }
}

impl Settings {
    /// # Errors
    /// When the `settings:` block does not match this struct.
    pub fn from_ctx(ctx: &AppContext) -> Result<Self> {
        match &ctx.config.settings {
            None => Ok(Self::default()),
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| Error::string(&format!("invalid settings: {e}"))),
        }
    }
}
