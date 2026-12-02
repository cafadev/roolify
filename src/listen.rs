//! Where the panel listens: a Unix socket in production, TCP for local development.

use std::{future::Future, net::SocketAddr, path::PathBuf, str::FromStr};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listen {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

#[derive(Debug, thiserror::Error)]
#[error("invalid listen value {0:?}: use unix:/absolute/path or tcp:host:port")]
pub struct ListenError(String);

impl FromStr for Listen {
    type Err = ListenError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ListenError(s.to_string());
        if let Some(path) = s.strip_prefix("unix:") {
            let path = PathBuf::from(path);
            return if path.is_absolute() {
                Ok(Self::Unix(path))
            } else {
                Err(err())
            };
        }
        s.strip_prefix("tcp:")
            .and_then(|a| a.parse().ok())
            .map(Self::Tcp)
            .ok_or_else(err)
    }
}

impl<'de> serde::Deserialize<'de> for Listen {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Serve `router` until `shutdown` resolves. A Unix socket replaces any stale
/// file at its path and is readable and writable by its owner only.
pub async fn serve(
    router: axum::Router,
    listen: &Listen,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    match listen {
        Listen::Tcp(addr) => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown)
            .await
        }
        Listen::Unix(path) => {
            use std::os::unix::fs::PermissionsExt;
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let listener = tokio::net::UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            axum::serve(listener, router.into_make_service())
                .with_graceful_shutdown(shutdown)
                .await
        }
    }
}
