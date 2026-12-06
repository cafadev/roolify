//! What must exist on the host before the panel can deploy: the `roolify`
//! network and the Caddy container, with Caddy's admin API on a Unix socket
//! only the host can reach.

use std::{path::Path, time::Duration};

use loco_rs::{Error, Result};

use crate::{
    deploy::NETWORK,
    engine::{ContainerSpec, Engine},
    proxy::ADMIN_SOCKET,
    settings::Settings,
};

pub const CADDY_IMAGE: &str = "caddy:2.11.9-alpine";
pub const CADDY_NAME: &str = "roolify-caddy";
pub const RUN_DIR: &str = "/run/roolify";
pub const BOOTSTRAP: &str = r#"{"admin":{"listen":"unix//run/roolify/caddy-admin.sock"}}"#;

/// Create the run dir, Caddy's bootstrap config, the network and the Caddy
/// container, then wait for Caddy's admin socket. Safe to run on every boot.
///
/// # Errors
/// File system or Docker failure, or Caddy not answering within 10 s.
pub async fn ensure_runtime(engine: &dyn Engine, settings: &Settings) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(RUN_DIR)?;
    std::fs::set_permissions(RUN_DIR, std::fs::Permissions::from_mode(0o700))?;
    let caddy_dir = settings.data_dir.join("caddy");
    std::fs::create_dir_all(&caddy_dir)?;
    std::fs::write(caddy_dir.join("bootstrap.json"), BOOTSTRAP)?;

    engine.ensure_network(NETWORK).await?;
    engine.ensure_network(crate::tunnel::NETWORK).await?;
    match engine.image_of(CADDY_NAME).await? {
        Some(image) if image == CADDY_IMAGE => {}
        existing => {
            if existing.is_some() {
                engine.remove(CADDY_NAME).await?;
            }
            engine.pull(CADDY_IMAGE, None, &|_| {}).await?;
        }
    }
    // A socket file nobody answers on is left from a stopped Caddy, and
    // would stop the new one from binding.
    if tokio::net::UnixStream::connect(ADMIN_SOCKET).await.is_err() {
        match std::fs::remove_file(ADMIN_SOCKET) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    engine.run(&caddy_spec(&caddy_dir)).await?;
    wait_for_socket(Path::new(ADMIN_SOCKET), Duration::from_secs(10)).await
}

/// The Caddy container: on `roolify` with the Apps, and on the tunnel
/// network with `cloudflared`.
#[must_use]
pub fn caddy_spec(caddy_dir: &Path) -> ContainerSpec {
    ContainerSpec {
        name: CADDY_NAME.into(),
        image: CADDY_IMAGE.into(),
        network: NETWORK.into(),
        extra_networks: vec![(crate::tunnel::NETWORK.into(), vec![])],
        ports: vec![80, 443],
        binds: vec![
            "roolify-caddy-data:/data".into(),
            "roolify-caddy-config:/config".into(),
            format!("{RUN_DIR}:{RUN_DIR}"),
            format!("{}:/etc/roolify-caddy:ro", caddy_dir.display()),
        ],
        cmd: Some(
            [
                "caddy",
                "run",
                "--config",
                "/etc/roolify-caddy/bootstrap.json",
                "--resume",
            ]
            .map(String::from)
            .to_vec(),
        ),
        ..ContainerSpec::default()
    }
}

async fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if tokio::net::UnixStream::connect(path).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(Error::string(&format!(
        "caddy did not open {} within {timeout:?}; see `docker logs {CADDY_NAME}`",
        path.display()
    )))
}
