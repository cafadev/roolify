//! Roolify's own settings, read from the `settings:` block of Loco's config.

use std::{net::Ipv4Addr, path::PathBuf};

use loco_rs::{app::AppContext, Error, Result};
use serde::Deserialize;

use crate::listen::Listen;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub listen: Listen,
    pub data_dir: PathBuf,
    pub public_ip: Option<Ipv4Addr>,
    pub panel_domain: Option<String>,
    pub acme_email: Option<String>,
    pub health_timeout_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            listen: Listen::Tcp(([127, 0, 0, 1], 8000).into()),
            data_dir: PathBuf::from("/var/lib/roolify"),
            public_ip: None,
            panel_domain: None,
            acme_email: None,
            health_timeout_secs: 60,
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
