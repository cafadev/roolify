//! One shared HTTPS client, built on first use. A host without CA
//! certificates must still boot: only the call that needs TLS fails.

use std::{sync::OnceLock, time::Duration};

use loco_rs::{Error, Result};

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// # Errors
/// When the TLS backend cannot start, for example with no CA certificates.
pub fn client() -> Result<&'static reqwest::Client> {
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let c = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| Error::string(&format!("HTTPS client: {}", e.without_url())))?;
    Ok(CLIENT.get_or_init(|| c))
}
