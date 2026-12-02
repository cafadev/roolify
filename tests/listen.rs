use roolify::listen::Listen;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn raw_get_over_unix(path: &Path, uri: &str) -> String {
    for _ in 0..50 {
        if let Ok(mut s) = tokio::net::UnixStream::connect(path).await {
            let req = format!("GET {uri} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            return out;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("socket never accepted a connection");
}

#[test]
fn parses_unix_and_tcp() {
    assert_eq!(
        "unix:/run/roolify/web.sock".parse::<Listen>().unwrap(),
        Listen::Unix("/run/roolify/web.sock".into())
    );
    assert_eq!(
        "tcp:127.0.0.1:8000".parse::<Listen>().unwrap(),
        Listen::Tcp("127.0.0.1:8000".parse().unwrap())
    );
}

#[test]
fn rejects_unknown_scheme_and_relative_socket_path() {
    assert!("http://x".parse::<Listen>().is_err());
    assert!("unix:web.sock".parse::<Listen>().is_err());
    assert!("tcp:not-an-addr".parse::<Listen>().is_err());
}

#[tokio::test]
async fn serves_over_unix_socket_with_mode_0600_and_replaces_stale_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("web.sock");
    std::fs::write(&path, b"stale").unwrap();
    let router = axum::Router::new().route("/_ping", axum::routing::get(|| async { "ok" }));
    let listen = Listen::Unix(path.clone());
    tokio::spawn(
        async move { roolify::listen::serve(router, &listen, std::future::pending()).await },
    );
    let body = raw_get_over_unix(&path, "/_ping").await;
    assert!(body.starts_with("HTTP/1.1 200"), "{body}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
