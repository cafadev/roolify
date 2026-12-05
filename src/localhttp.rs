//! One HTTP/1 request over a Unix socket or a TCP stream. Used for Caddy's
//! admin API and for app health checks; no connection pooling.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use loco_rs::{Error, Result};
use tokio::io::{AsyncRead, AsyncWrite};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unix(p) => write!(f, "unix:{}", p.display()),
            Self::Tcp(a) => write!(f, "{a}"),
        }
    }
}

/// Send one request and return the status and body, all within `timeout`.
///
/// # Errors
/// Connect failure, protocol error, or the timeout elapsing.
pub async fn request(
    target: &Target,
    method: Method,
    path: &str,
    host: &str,
    json_body: Option<serde_json::Value>,
    timeout: Duration,
) -> Result<(StatusCode, String)> {
    let fut = async {
        match target {
            Target::Unix(p) => {
                send(
                    tokio::net::UnixStream::connect(p).await?,
                    method,
                    path,
                    host,
                    json_body,
                )
                .await
            }
            Target::Tcp(a) => {
                send(
                    tokio::net::TcpStream::connect(a).await?,
                    method,
                    path,
                    host,
                    json_body,
                )
                .await
            }
        }
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| Error::string(&format!("{target}: no answer within {timeout:?}")))?
}

/// Send one request over a stream `connect` opens, all within `timeout`.
///
/// # Errors
/// Connect failure, protocol error, or the timeout elapsing.
pub async fn request_over<F, Fut, S>(
    connect: F,
    method: Method,
    path: &str,
    host: &str,
    timeout: Duration,
) -> Result<(StatusCode, String)>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = std::io::Result<S>> + Send,
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let fut = async { send(connect().await?, method, path, host, None).await };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| Error::string(&format!("no answer within {timeout:?}")))?
}

async fn send<S>(
    stream: S,
    method: Method,
    path: &str,
    host: &str,
    json_body: Option<serde_json::Value>,
) -> Result<(StatusCode, String)>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(Error::wrap)?;
    tokio::spawn(conn);
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host);
    let body = match json_body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            Bytes::from(v.to_string())
        }
        None => Bytes::new(),
    };
    let req = req.body(Full::new(body)).map_err(Error::wrap)?;
    let res = sender.send_request(req).await.map_err(Error::wrap)?;
    let status = res.status();
    let bytes = res
        .into_body()
        .collect()
        .await
        .map_err(Error::wrap)?
        .to_bytes();
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
}
