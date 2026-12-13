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
    // On a server where another platform's proxy still holds 80/443, Caddy
    // waits on SIDE_PORT until Settings > Proxy hands the ports over.
    let bind = crate::proxy::handoff::caddy_binds_web(engine).await?;
    if !bind {
        tracing::warn!(
            "{} holds ports 80/443: reach the panel through `ssh -L {SIDE_PORT}:127.0.0.1:{SIDE_PORT}` at http://localhost:{SIDE_PORT} until Settings > Proxy hands them over",
            crate::proxy::handoff::FALLBACK
        );
    }
    engine.run(&caddy_spec(&caddy_dir, bind)).await?;
    wait_for_socket(Path::new(ADMIN_SOCKET), Duration::from_secs(10)).await
}

/// The network and Caddy on the server `deps` are aimed at, then that
/// Caddy's routes. Caddy's bootstrap config comes in through the
/// environment: nothing on the panel's disk is bound. Safe to run again.
/// While another platform's proxy holds 80/443 there, Caddy runs without
/// host ports and the returned note says who holds them.
///
/// # Errors
/// Docker failure, or Caddy not taking its routes within 20 s.
pub async fn ensure_remote_runtime(deps: &crate::deploy::Deps) -> Result<Option<String>> {
    let engine = deps.engine.as_ref();
    engine.ensure_network(NETWORK).await?;
    match engine.image_of(CADDY_NAME).await? {
        Some(image) if image == CADDY_IMAGE => {}
        existing => {
            if existing.is_some() {
                engine.remove(CADDY_NAME).await?;
            }
            engine.pull(CADDY_IMAGE, None, &|_| {}).await?;
        }
    }
    let bind = crate::proxy::handoff::caddy_binds_web(engine).await?;
    engine.run(&remote_caddy_spec(bind)).await?;
    sync_when_ready(deps).await?;
    Ok((!bind).then(|| {
        format!(
            "Ports 80 and 443 are held by {}: Roolify's Caddy runs without them until Settings > Proxy hands them over.",
            crate::proxy::handoff::FALLBACK
        )
    }))
}

/// Load the routes of the Caddy `deps` reach, retrying for 20 s while it
/// starts.
///
/// # Errors
/// Caddy not taking its routes within 20 s.
pub async fn sync_when_ready(deps: &crate::deploy::Deps) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        match deps.sync_proxy(&deps.db).await {
            Ok(()) => return Ok(()),
            Err(e) if tokio::time::Instant::now() >= deadline => {
                return Err(Error::string(&format!(
                    "caddy on the server did not take its routes ({e}); \
                     see `docker logs {CADDY_NAME}` there"
                )))
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

/// Caddy on a server: the bootstrap config from an env var, written inside
/// the container, and its admin socket in the server's own run dir. It
/// publishes 80/443 when `bind`, else no host port.
#[must_use]
pub fn remote_caddy_spec(bind: bool) -> ContainerSpec {
    ContainerSpec {
        name: CADDY_NAME.into(),
        image: CADDY_IMAGE.into(),
        network: NETWORK.into(),
        ports: if bind { vec![80, 443] } else { Vec::new() },
        env: vec![("ROOLIFY_CADDY_BOOTSTRAP".into(), BOOTSTRAP.into())],
        binds: vec![
            "roolify-caddy-data:/data".into(),
            "roolify-caddy-config:/config".into(),
            format!("{RUN_DIR}:{RUN_DIR}"),
        ],
        cmd: Some(
            [
                "sh",
                "-c",
                "printf '%s' \"$ROOLIFY_CADDY_BOOTSTRAP\" > /etc/caddy/bootstrap.json \
                 && exec caddy run --config /etc/caddy/bootstrap.json --resume",
            ]
            .map(String::from)
            .to_vec(),
        ),
        ..ContainerSpec::default()
    }
}

/// The port Caddy's HTTP side publishes on 127.0.0.1 while another
/// platform's proxy holds 80/443, so an Admin reaches the panel through an
/// SSH tunnel to hand them over. Never public: it is plain HTTP.
pub const SIDE_PORT: u16 = 8880;

/// The Caddy container: on `roolify` with the Apps, and on the tunnel
/// network with `cloudflared`. It publishes 80/443 when `bind`, else only
/// its HTTP side on 127.0.0.1:[`SIDE_PORT`].
#[must_use]
pub fn caddy_spec(caddy_dir: &Path, bind: bool) -> ContainerSpec {
    ContainerSpec {
        name: CADDY_NAME.into(),
        image: CADDY_IMAGE.into(),
        network: NETWORK.into(),
        extra_networks: vec![(crate::tunnel::NETWORK.into(), vec![])],
        ports: if bind { vec![80, 443] } else { Vec::new() },
        local_ports: if bind {
            Vec::new()
        } else {
            vec![(SIDE_PORT, 80)]
        },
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
