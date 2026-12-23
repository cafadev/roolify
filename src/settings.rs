//! Roolify's own settings, read from the `settings:` block of Loco's config.

use std::{fmt::Display, net::Ipv4Addr, path::PathBuf, str::FromStr};

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{listen::Listen, models::panel_secrets, secrets::SecretKey};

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

/// What an admin saved in Settings. A value set here wins over the
/// environment's; `None` leaves the environment's in place.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overrides {
    pub panel_domain: Option<String>,
    pub public_ip: Option<Ipv4Addr>,
    pub acme_email: Option<String>,
    pub base_domain: Option<String>,
    pub health_timeout_secs: Option<u64>,
}

/// The Settings form as typed; an empty field saves nothing for its value.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct OverridesForm {
    pub panel_domain: String,
    pub public_ip: String,
    pub acme_email: String,
    pub base_domain: String,
    pub health_timeout_secs: String,
}

const SAVED: &str = "panel_settings";
/// A health check that never ends would keep a component locked.
const MAX_HEALTH_SECS: u64 = 3600;

fn typed(v: &str) -> Option<&str> {
    Some(v.trim()).filter(|v| !v.is_empty())
}

fn domain(v: &str) -> Result<String, &'static str> {
    let d = v.trim_start_matches("*.").to_ascii_lowercase();
    crate::models::apps::validate_domain(&d)
        .map(|()| d)
        .map_err(|e| e.0)
}

impl Overrides {
    /// # Errors
    /// The reason a typed value is not a domain, an email, an IPv4 address
    /// or a number of seconds, for the form.
    pub fn parse(f: &OverridesForm) -> Result<Self, &'static str> {
        const EMAIL: &str = "Use an email like you@example.com.";
        let acme_email = typed(&f.acme_email)
            .map(|e| match e.split_once('@') {
                Some((who, host))
                    if !who.is_empty()
                        && !who.contains(char::is_whitespace)
                        && domain(host).is_ok_and(|d| d == host) =>
                {
                    Ok(e.to_string())
                }
                _ => Err(EMAIL),
            })
            .transpose()?;
        Ok(Self {
            panel_domain: typed(&f.panel_domain).map(domain).transpose()?,
            public_ip: typed(&f.public_ip)
                .map(|ip| {
                    ip.parse()
                        .map_err(|_| "Use an IPv4 address like 203.0.113.7.")
                })
                .transpose()?,
            acme_email,
            base_domain: typed(&f.base_domain).map(domain).transpose()?,
            health_timeout_secs: typed(&f.health_timeout_secs)
                .map(|n| {
                    n.parse()
                        .ok()
                        .filter(|n| (1..=MAX_HEALTH_SECS).contains(n))
                        .ok_or("Use a number of seconds between 1 and 3600.")
                })
                .transpose()?,
        })
    }

    /// The form that would save these values again.
    #[must_use]
    pub fn form(&self) -> OverridesForm {
        fn s<T: ToString>(v: Option<&T>) -> String {
            v.map(ToString::to_string).unwrap_or_default()
        }
        OverridesForm {
            panel_domain: s(self.panel_domain.as_ref()),
            public_ip: s(self.public_ip.as_ref()),
            acme_email: s(self.acme_email.as_ref()),
            base_domain: s(self.base_domain.as_ref()),
            health_timeout_secs: s(self.health_timeout_secs.as_ref()),
        }
    }

    /// What was saved; nothing saved is every value from the environment.
    ///
    /// # Errors
    /// Database failure, or saved values the panel key cannot open.
    pub async fn load(db: &DatabaseConnection, key: &SecretKey) -> Result<Self> {
        let Some(sealed) = panel_secrets::sealed(db, SAVED).await? else {
            return Ok(Self::default());
        };
        key.open(&sealed)
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
            .ok_or_else(|| Error::string("the saved settings could not be read"))
    }

    /// # Errors
    /// Database failure.
    pub async fn save(&self, db: &DatabaseConnection, key: &SecretKey) -> Result<()> {
        let json = serde_json::to_string(self).map_err(|e| Error::string(&e.to_string()))?;
        Ok(panel_secrets::save(db, key, SAVED, &json).await?)
    }
}

impl Settings {
    /// These settings with every saved value in place of its own.
    #[must_use]
    pub fn with(mut self, o: &Overrides) -> Self {
        self.panel_domain = o.panel_domain.clone().or(self.panel_domain);
        self.public_ip = o.public_ip.or(self.public_ip);
        self.acme_email = o.acme_email.clone().or(self.acme_email);
        self.base_domain = o.base_domain.clone().or(self.base_domain);
        self.health_timeout_secs = o.health_timeout_secs.unwrap_or(self.health_timeout_secs);
        self
    }
}
