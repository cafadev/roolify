//! Self-update: signature check, version compare, and the file swap with a
//! database snapshot and a marker the rollback unit reads.
#[path = "support/alone.rs"]
mod alone;
use alone::Alone;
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
    sign_as(kp, data, "v9.9.9")
}

/// Sign as the release workflow does, with `roolify <tag> <file>` as the
/// trusted comment.
fn sign_as(kp: &minisign::KeyPair, data: &[u8], tag: &str) -> String {
    let comment = format!("roolify {tag} roolify-{}-linux.tar.gz", update::arch());
    minisign::sign(
        Some(&kp.pk),
        &kp.sk,
        std::io::Cursor::new(data),
        Some(&comment),
        None,
    )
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
    // Pre-releases sit below their release and above the one before.
    assert!(update::newer("v0.4.0-rc.1", "0.3.0"));
    assert!(update::newer("v0.4.0", "0.4.0-rc.2"));
    assert!(update::newer("v0.4.0-rc.10", "0.4.0-rc.9"));
    assert!(!update::newer("v0.4.0-rc.1", "0.4.0"));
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

/// Serve a GitHub-like releases list whose newest release, v9.9.9, has
/// `tarball` as its build.
async fn release(tarball: Vec<u8>, sig: String) -> String {
    let base = serve(Some((tarball, sig)), &[("v9.9.9", false)]).await;
    format!("{base}/releases")
}

/// Serve `/releases` with `releases` (tag, pre-release), newest first; each
/// one links its build to `/t.tar.gz`, which serves `build` when given.
async fn serve(build: Option<(Vec<u8>, String)>, releases: &[(&str, bool)]) -> String {
    use axum::{routing::get, Router};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let arch = update::arch();
    let list: Vec<_> = releases
        .iter()
        .map(|(tag, pre)| {
            serde_json::json!({
                "tag_name": tag,
                "name": format!("Roolify {tag}"),
                "body": format!("* changes in {tag}"),
                "html_url": format!("{base}/r/{tag}"),
                "published_at": "2026-12-01T10:00:00Z",
                "prerelease": pre,
                "draft": false,
                "assets": [
                    {"name": format!("roolify-{arch}-linux.tar.gz"), "browser_download_url": format!("{base}/t.tar.gz")},
                    {"name": format!("roolify-{arch}-linux.tar.gz.minisig"), "browser_download_url": format!("{base}/t.tar.gz.minisig")},
                ]
            })
        })
        .collect();
    let json = serde_json::Value::Array(list);
    let mut router = Router::new().route("/releases", get(move || async move { axum::Json(json) }));
    if let Some((tarball, sig)) = build {
        let tarball = Arc::new(tarball);
        router = router
            .route("/t.tar.gz", get(move || async move { (*tarball).clone() }))
            .route("/t.tar.gz.minisig", get(move || async move { sig }));
    }
    tokio::spawn(async move { axum::serve(l, router).await });
    base
}

#[tokio::test]
async fn the_channel_picks_the_release_and_lists_what_changed() {
    let base = serve(
        None,
        &[
            ("v0.5.0-rc.1", true),
            ("v0.4.1", false),
            ("v0.4.0", false),
            ("v0.3.0", false),
        ],
    )
    .await;
    let api = format!("{base}/releases");
    let tags = |a: &update::Available| a.notes.iter().map(|n| n.tag.clone()).collect::<Vec<_>>();

    let stable = update::check(&api, update::Channel::Stable, "0.3.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stable.tag, "v0.4.1");
    assert_eq!(tags(&stable), ["v0.4.1", "v0.4.0"]);
    assert_eq!(stable.notes[0].body, "* changes in v0.4.1");
    assert!(stable.notes[0].url.ends_with("/r/v0.4.1"));

    let edge = update::check(&api, update::Channel::Edge, "0.4.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edge.tag, "v0.5.0-rc.1");
    assert_eq!(tags(&edge), ["v0.5.0-rc.1", "v0.4.1"]);

    // Stable never offers a pre-release, even to a panel that runs one.
    assert!(update::check(&api, update::Channel::Stable, "0.5.0-rc.1")
        .await
        .unwrap()
        .is_none());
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

    let available = update::check(&api, update::Channel::Stable, "0.1.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(available.tag, "v9.9.9");
    assert!(update::check(&api, update::Channel::Stable, "9.9.9")
        .await
        .unwrap()
        .is_none());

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
    assert_eq!(update::tried(&paths.data_dir).as_deref(), Some("v9.9.9"));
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
    let available = update::check(&api, update::Channel::Stable, "0.1.0")
        .await
        .unwrap()
        .unwrap();
    let err = update::apply(&db, &pk, &available, &paths, "0.1.0")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("signature"), "{err}");
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "old-binary");
    assert!(!paths.data_dir.join("updates/pending").exists());
    // Nothing was swapped: no rollback to report later.
    assert!(update::tried(&paths.data_dir).is_none());
}

async fn app(db: &sea_orm::DatabaseConnection) -> i64 {
    use roolify::models::_entities::apps;
    use sea_orm::ActiveValue::Set;
    apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
#[serial]
async fn the_pre_flight_holds_an_update_while_something_would_break() {
    use roolify::models::_entities::deployments;
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let dir = tempfile::tempdir().unwrap();
    let paths = update::Paths {
        exe: dir.path().join("roolify"),
        config: None,
        data_dir: dir.path().join("data"),
    };
    std::fs::write(&paths.exe, "old-binary").unwrap();
    let failing = |checks: &[update::Check]| {
        checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| c.label)
            .collect::<Vec<_>>()
    };

    let checks = update::preflight(&db, &paths, true).await.unwrap();
    assert!(failing(&checks).is_empty(), "{checks:?}");
    assert_eq!(checks.len(), 5);

    // Outside the systemd unit nothing brings the panel back.
    let checks = update::preflight(&db, &paths, false).await.unwrap();
    assert_eq!(failing(&checks), ["Restart and rollback"]);

    // A deploy in flight would be cut short.
    let app_id = app(&db).await;
    let running = deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set("running".into()),
        image: Set("img".into()),
        source: Set("image".into()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let checks = update::preflight(&db, &paths, true).await.unwrap();
    assert_eq!(failing(&checks), ["Nothing running"]);
    assert!(
        checks.iter().any(|c| c.detail.contains("1 deploy")),
        "{checks:?}"
    );
    let mut done: deployments::ActiveModel = running.into();
    done.status = Set("succeeded".into());
    done.update(&db).await.unwrap();

    // An update that has not settled yet.
    std::fs::create_dir_all(paths.data_dir.join("updates")).unwrap();
    std::fs::write(paths.data_dir.join("updates/pending"), "x").unwrap();
    let checks = update::preflight(&db, &paths, true).await.unwrap();
    assert_eq!(failing(&checks), ["No update settling"]);
}

#[tokio::test]
#[serial]
async fn automatic_updates_are_off_by_default_and_skip_a_rolled_back_release() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let db = ctx.db.clone();
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (kp, pk) = keypair();
    let body = tarball(dir.path());
    let api = release(body.clone(), sign(&kp, &body)).await;
    let paths = update::Paths {
        exe: dir.path().join("roolify"),
        config: None,
        data_dir: dir.path().join("data"),
    };
    std::fs::write(&paths.exe, "old-binary").unwrap();
    let auto = || update::auto_update(&db, &key, &pk, &api, &paths, true, "0.1.0");

    let policy = update::policy(&db, &key).await.unwrap();
    assert_eq!(policy.channel, update::Channel::Stable);
    assert!(!policy.auto);
    assert_eq!(auto().await.unwrap(), None);
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "old-binary");

    // A release that was installed and rolled back is not tried again.
    let on = update::Policy {
        auto: true,
        ..policy
    };
    update::save_policy(&db, &key, &on).await.unwrap();
    std::fs::create_dir_all(paths.data_dir.join("updates")).unwrap();
    std::fs::write(paths.data_dir.join("updates/tried"), "v9.9.9\n").unwrap();
    assert_eq!(auto().await.unwrap(), None);
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "old-binary");

    // A new one is, and the attempt is on disk, outside the database the
    // rollback restores.
    std::fs::write(paths.data_dir.join("updates/tried"), "v9.9.8").unwrap();
    assert_eq!(auto().await.unwrap().as_deref(), Some("v9.9.9"));
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "new-binary");
    assert_eq!(update::tried(&paths.data_dir).as_deref(), Some("v9.9.9"));
}

#[tokio::test]
#[serial]
async fn an_older_signed_release_under_a_newer_tag_changes_nothing() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let dir = tempfile::tempdir().unwrap();
    let (kp, pk) = keypair();
    let body = tarball(dir.path());
    // Signed for real, but as v0.0.1: served as v9.9.9 it is refused.
    let api = release(body.clone(), sign_as(&kp, &body, "v0.0.1")).await;
    let paths = update::Paths {
        exe: dir.path().join("roolify"),
        config: None,
        data_dir: dir.path().join("data"),
    };
    std::fs::write(&paths.exe, "old-binary").unwrap();
    let available = update::check(&api, update::Channel::Stable, "0.1.0")
        .await
        .unwrap()
        .unwrap();
    let err = update::apply(&db, &pk, &available, &paths, "0.1.0")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("not v9.9.9"), "{err}");
    assert_eq!(std::fs::read_to_string(&paths.exe).unwrap(), "old-binary");
    assert!(update::tried(&paths.data_dir).is_none());
}

#[tokio::test]
async fn the_check_reads_every_page_and_skips_a_release_without_a_build() {
    use axum::{http::header::LINK, routing::get, Router};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let arch = update::arch();
    let rel = |tag: &str, built: bool| {
        let assets = if built {
            serde_json::json!([
                {"name": format!("roolify-{arch}-linux.tar.gz"), "browser_download_url": format!("{base}/{tag}.tar.gz")},
                {"name": format!("roolify-{arch}-linux.tar.gz.minisig"), "browser_download_url": format!("{base}/{tag}.minisig")},
            ])
        } else {
            serde_json::json!([])
        };
        serde_json::json!({"tag_name": tag, "assets": assets})
    };
    // The newest has no build yet; the one it falls back to is on page 2.
    let one = serde_json::json!([rel("v0.6.0", false), rel("v0.5.1", false)]);
    let two = serde_json::json!([rel("v0.5.0", true), rel("v0.4.0", true)]);
    let next = format!("<{base}/p2>; rel=\"next\", <{base}/p2>; rel=\"last\"");
    let router = Router::new()
        .route(
            "/releases",
            get(move || async move { ([(LINK, next)], axum::Json(one)) }),
        )
        .route("/p2", get(move || async move { axum::Json(two) }));
    tokio::spawn(async move { axum::serve(l, router).await });

    let a = update::check(
        &format!("{base}/releases"),
        update::Channel::Stable,
        "0.4.0",
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(a.tag, "v0.5.0");
    assert!(a.tarball.ends_with("/v0.5.0.tar.gz"), "{}", a.tarball);
    let tags: Vec<_> = a.notes.iter().map(|n| n.tag.as_str()).collect();
    assert_eq!(tags, ["v0.5.0"]);
    // No newer release with a build at all: say which one lacks it.
    let err = update::check(
        &format!("{base}/releases"),
        update::Channel::Stable,
        "0.5.0",
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("v0.6.0 has no signed build"), "{err}");

    assert_eq!(
        update::next_page(r#"<https://x/r?page=2>; rel="next", <https://x/r?page=9>; rel="last""#)
            .as_deref(),
        Some("https://x/r?page=2")
    );
    assert_eq!(
        update::next_page(r#"<https://x/r?page=1>; rel="prev""#),
        None
    );
}
