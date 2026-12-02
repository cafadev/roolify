//! Self-update: signature check, version compare, and the file swap with a
//! database snapshot and a marker the rollback unit reads.
use std::{path::Path, sync::Arc};

use loco_rs::testing::prelude::*;
use roolify::{app::App, update};
use serial_test::serial;

fn keypair() -> (minisign::KeyPair, String) {
    let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    let pk = kp.pk.to_base64();
    (kp, pk)
}

fn sign(kp: &minisign::KeyPair, data: &[u8]) -> String {
    minisign::sign(Some(&kp.pk), &kp.sk, std::io::Cursor::new(data), None, None)
        .unwrap()
        .into_string()
}

#[test]
fn only_a_signature_from_the_key_verifies() {
    let (kp, pk) = keypair();
    let sig = sign(&kp, b"release");
    assert!(update::verify(&pk, b"release", &sig).is_ok());
    assert!(update::verify(&pk, b"tampered", &sig).is_err());
    let (_, other) = keypair();
    assert!(update::verify(&other, b"release", &sig).is_err());
    assert!(update::verify(&pk, b"release", "not a signature").is_err());
    // The embedded key parses.
    assert!(update::verify(update::PUBLIC_KEY, b"x", &sig).is_err());
}

#[test]
fn newer_compares_numeric_versions() {
    assert!(update::newer("v0.2.0", "0.1.0"));
    assert!(update::newer("v0.1.10", "0.1.9"));
    assert!(!update::newer("v0.1.0", "0.1.0"));
    assert!(!update::newer("v0.0.9", "0.1.0"));
    assert!(!update::newer("nightly", "0.1.0"));
}

fn tarball(dir: &Path) -> Vec<u8> {
    let stage = dir.join("stage");
    std::fs::create_dir_all(stage.join("config")).unwrap();
    std::fs::write(stage.join("roolify"), "new-binary").unwrap();
    std::fs::write(stage.join("config/production.yaml"), "new: 2\n").unwrap();
    let out = dir.join("t.tar.gz");
    let ok = std::process::Command::new("tar")
        .arg("-C")
        .arg(&stage)
        .arg("-czf")
        .arg(&out)
        .args(["roolify", "config"])
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::read(out).unwrap()
}

/// Serve a GitHub-like latest release whose tarball is `body`.
async fn release(tarball: Vec<u8>, sig: String) -> String {
    use axum::{routing::get, Router};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let arch = update::arch();
    let json = serde_json::json!({
        "tag_name": "v9.9.9",
        "assets": [
            {"name": format!("roolify-{arch}-linux.tar.gz"), "browser_download_url": format!("{base}/t.tar.gz")},
            {"name": format!("roolify-{arch}-linux.tar.gz.minisig"), "browser_download_url": format!("{base}/t.tar.gz.minisig")},
        ]
    });
    let tarball = Arc::new(tarball);
    let router = Router::new()
        .route("/latest", get(move || async move { axum::Json(json) }))
        .route("/t.tar.gz", get(move || async move { (*tarball).clone() }))
        .route("/t.tar.gz.minisig", get(move || async move { sig }));
    tokio::spawn(async move { axum::serve(l, router).await });
    format!("{base}/latest")
}

#[tokio::test]
#[serial]
async fn apply_swaps_the_files_and_leaves_a_snapshot_and_marker() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let dir = tempfile::tempdir().unwrap();
    let (kp, pk) = keypair();
    let body = tarball(dir.path());
    let api = release(body.clone(), sign(&kp, &body)).await;

    let paths = update::Paths {
        exe: dir.path().join("bin/roolify"),
        config: Some(dir.path().join("etc/production.yaml")),
        data_dir: dir.path().join("data"),
    };
    std::fs::create_dir_all(dir.path().join("bin")).unwrap();
    std::fs::create_dir_all(dir.path().join("etc")).unwrap();
    std::fs::write(&paths.exe, "old-binary").unwrap();
    std::fs::write(paths.config.as_ref().unwrap(), "old: 1\n").unwrap();

    let available = update::check(&api, "0.1.0").await.unwrap().unwrap();
    assert_eq!(available.tag, "v9.9.9");
    assert!(update::check(&api, "9.9.9").await.unwrap().is_none());

    update::apply(&db, &pk, &available, &paths, "0.1.0")
        .await
        .unwrap();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(&paths.exe), "new-binary");
    assert_eq!(read(&dir.path().join("bin/roolify.prev")), "old-binary");
    assert_eq!(read(paths.config.as_ref().unwrap()), "new: 2\n");
    assert_eq!(
        read(&dir.path().join("etc/production.yaml.prev")),
        "old: 1\n"
    );
    let marker = paths.data_dir.join("updates/pending");
    let snapshot = read(&marker);
    assert!(Path::new(snapshot.trim()).is_file(), "{snapshot}");
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&paths.exe).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);

    // The new version booted: the marker goes.
    update::confirm(&paths.data_dir).unwrap();
    assert!(!marker.exists());
}

#[tokio::test]
#[serial]
async fn a_tampered_release_changes_nothing() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let dir = tempfile::tempdir().unwrap();
    let (kp, pk) = keypair();
    let body = tarball(dir.path());
    let sig = sign(&kp, &body);
    let mut evil = body.clone();
    evil.push(0);
    let api = release(evil, sig).await;
    let paths = update::Paths {
        exe: dir.path().join("roolify"),
        config: None,
        data_dir: dir.path().join("data"),
    };
    std::fs::write(&paths.exe, "old-binary").unwrap();
    let available = update::check(&api, "0.1.0").await.unwrap().unwrap();
    let err = update::apply(&db, &pk, &available, &paths, "0.1.0")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("signature"), "{err}");
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "old-binary");
    assert!(!paths.data_dir.join("updates/pending").exists());
}
