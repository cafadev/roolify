//! Backups against an in-memory bucket and a dumper that writes fixed bytes.

mod support;

use std::sync::Arc;
use support::alone::Alone;

use chrono::{TimeZone, Utc};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::{self, Dumper, TestStore},
    models::{
        _entities::{app_groups, app_volumes, apps, backup_jobs, backups, deployments},
        servers::{self, NewServer},
    },
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{fake_connector::FakeConnector, fake_dumper::FakeDumper};

struct World {
    ctx: AppContext,
    op: opendal::Operator,
    dumper: FakeDumper,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    // Several writes into one object, as S3 and SFTP take.
    let op = opendal::Operator::new(opendal::services::Memory::default())
        .unwrap()
        .layer(opendal::layers::CapabilityOverrideLayer::new(|mut c| {
            c.write_can_multi = true;
            c
        }));
    ctx.shared_store.insert(TestStore(op.clone()));
    let dumper = FakeDumper::default();
    ctx.shared_store
        .insert::<Arc<dyn Dumper>>(Arc::new(dumper.clone()));
    World { ctx, op, dumper }
}

/// A live app of `kind` named `slug`, served by container roolify-<slug>-1.
async fn live(ctx: &AppContext, slug: &str, kind: &str) -> apps::Model {
    let app = apps::ActiveModel {
        slug: Set(slug.into()),
        kind: Set(kind.into()),
        image: Set("img".into()),
        port: Set(5432),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some(format!("roolify-{slug}-1"))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap()
}

async fn job(ctx: &AppContext, app_id: Option<i64>, keep: i32) -> backup_jobs::Model {
    backup_jobs::ActiveModel {
        app_id: Set(app_id),
        hour: Set(3),
        minute: Set(0),
        keep: Set(keep),
        enabled: Set(true),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

async fn keys(op: &opendal::Operator) -> Vec<String> {
    let mut k: Vec<String> = op
        .list_with("roolify/")
        .recursive(true)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.path().to_string())
        .filter(|p| !p.ends_with('/'))
        .collect();
    k.sort();
    k
}

#[test]
fn a_job_is_due_once_a_day_after_its_time() {
    let at = |h, m| Utc.with_ymd_and_hms(2026, 12, 3, h, m, 0).unwrap();
    let mut j = backup_jobs::Model {
        created_at: at(0, 0).into(),
        updated_at: at(0, 0).into(),
        id: 1,
        app_id: None,
        hour: 3,
        minute: 30,
        keep: 7,
        enabled: true,
        last_run_at: None,
        drill_days: 30,
        drilled_at: None,
        drill_status: None,
        drill_note: None,
        drill_skips: 0,
    };
    assert!(!backup::due(&j, at(3, 29)));
    assert!(backup::due(&j, at(3, 30)));
    j.last_run_at = Some(at(3, 30).into());
    assert!(!backup::due(&j, at(23, 0)), "already ran today");
    j.last_run_at = Some(Utc.with_ymd_and_hms(2026, 12, 2, 3, 30, 0).unwrap().into());
    assert!(backup::due(&j, at(4, 0)), "ran yesterday");
    j.enabled = false;
    assert!(!backup::due(&j, at(4, 0)));
}

#[tokio::test]
#[serial]
async fn a_database_backup_uploads_its_dump_and_keeps_the_newest() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id), 2).await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let b = backup::run(&w.ctx, &j).await.unwrap();
        assert_eq!(b.status, "done", "{:?}", b.error);
        assert_eq!(b.size, Some(15));
        ids.push(b.id);
    }
    assert_eq!(
        keys(&w.op).await,
        [
            format!("roolify/db/{}/dump", ids[1]),
            format!("roolify/db/{}/dump", ids[2])
        ]
    );
    assert_eq!(
        backups::Entity::find().all(&w.ctx.db).await.unwrap().len(),
        2
    );
    assert!(w.dumper.calls()[0] == "dump_db roolify-db-1 postgres");
}

/// Put `app` on server edge, reached through `connector`.
async fn on_server(ctx: &AppContext, connector: &FakeConnector, app: &apps::Model) -> i64 {
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let s = servers::create(
        &ctx.db,
        &key,
        &NewServer {
            name: "edge".into(),
            host: "203.0.113.7".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap();
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(s.id));
    g.update(&ctx.db).await.unwrap();
    s.id
}

#[tokio::test]
#[serial]
async fn a_database_on_a_server_backs_up_and_restores_through_its_docker() {
    let w = world().await;
    let connector = FakeConnector::default();
    let db = live(&w.ctx, "db", "postgres").await;
    let s = on_server(&w.ctx, &connector, &db).await;
    let j = job(&w.ctx, Some(db.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    backup::restore(&w.ctx, b.id).await.unwrap();
    let on = format!("on fake://{s}");
    assert_eq!(
        w.dumper.calls(),
        [
            format!("dump_db roolify-db-1 postgres {on}"),
            format!("restore_db roolify-db-1 postgres PGDMP fake dump {on}"),
        ]
    );

    // A server the panel cannot reach is reported; the panel host's Docker
    // is never asked instead.
    connector.unreachable(s, "connection refused");
    let err = backup::run(&w.ctx, &j).await.unwrap_err().to_string();
    assert!(err.contains("could not reach server edge"), "{err}");
    let err = backup::restore(&w.ctx, b.id).await.unwrap_err().to_string();
    assert!(err.contains("could not reach server edge"), "{err}");
    assert_eq!(w.dumper.calls().len(), 2);
}

#[tokio::test]
#[serial]
async fn volumes_on_a_server_are_saved_and_refilled_there() {
    let w = world().await;
    let connector = FakeConnector::default();
    let app = live(&w.ctx, "web", "app").await;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let s = on_server(&w.ctx, &connector, &app).await;
    let j = job(&w.ctx, Some(app.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    backup::restore(&w.ctx, b.id).await.unwrap();
    let on = format!("on fake://{s}");
    assert_eq!(
        w.dumper.calls(),
        [
            format!("dump_volume roolify-web_data {on}"),
            format!("stop roolify-web-1 {on}"),
            format!("restore_volume roolify-web_data tar of roolify-web_data {on}"),
            format!("start roolify-web-1 {on}"),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_failed_dump_leaves_nothing_in_the_bucket() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id), 7).await;
    *w.dumper.fail.lock().unwrap() = true;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(b.status, "failed");
    assert!(b.error.unwrap().contains("connection refused"));
    assert!(keys(&w.op).await.is_empty());
}

#[tokio::test]
#[serial]
async fn restoring_volumes_stops_refills_and_starts_the_app() {
    let w = world().await;
    let app = live(&w.ctx, "web", "app").await;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let j = job(&w.ctx, Some(app.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(
        keys(&w.op).await,
        [format!("roolify/web/{}/volume-data.tar.gz", b.id)]
    );
    backup::restore(&w.ctx, b.id).await.unwrap();
    let calls = w.dumper.calls();
    assert_eq!(
        calls[1..],
        [
            "stop roolify-web-1".to_string(),
            "restore_volume roolify-web_data tar of roolify-web_data".to_string(),
            "start roolify-web-1".to_string(),
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_database_restore_loads_the_downloaded_dump() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    backup::restore(&w.ctx, b.id).await.unwrap();
    assert_eq!(
        w.dumper.calls().last().unwrap(),
        "restore_db roolify-db-1 postgres PGDMP fake dump"
    );
}

#[tokio::test]
#[serial]
async fn the_panel_backs_up_its_own_database() {
    let w = world().await;
    let j = job(&w.ctx, None, 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    assert_eq!(
        keys(&w.op).await,
        [format!("roolify/panel/{}/roolify.db", b.id)]
    );
    assert!(b.size.unwrap() > 1000, "a real SQLite file");
}

#[tokio::test]
#[serial]
async fn an_empty_dump_is_a_failed_backup() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id), 7).await;
    *w.dumper.empty.lock().unwrap() = true;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    assert_eq!(b.status, "failed");
    assert!(b.error.unwrap().contains("dump came out empty"));
    assert!(keys(&w.op).await.is_empty());
}

#[tokio::test]
#[serial]
async fn mariadb_backs_up_as_a_dump_and_clickhouse_as_its_volume() {
    let w = world().await;
    let maria = live(&w.ctx, "maria", "mariadb").await;
    let b = backup::run(&w.ctx, &job(&w.ctx, Some(maria.id), 2).await)
        .await
        .unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    assert_eq!(w.dumper.calls()[0], "dump_db roolify-maria-1 mariadb");
    let click = live(&w.ctx, "click", "clickhouse").await;
    app_volumes::ActiveModel {
        app_id: Set(click.id),
        name: Set("data".into()),
        mount_path: Set("/var/lib/clickhouse".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let b = backup::run(&w.ctx, &job(&w.ctx, Some(click.id), 2).await)
        .await
        .unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    assert!(
        w.dumper.calls()[1].starts_with("dump_volume "),
        "{:?}",
        w.dumper.calls()
    );
}

#[tokio::test]
#[serial]
async fn a_job_that_cannot_start_is_reported_like_a_failed_backup() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    // No bucket: the run stops before it makes a backup row.
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    notify::create(
        &ctx.db,
        &key,
        "ops",
        &ChannelConfig::Webhook {
            url: "https://a.example.com".into(),
        },
        false,
    )
    .await
    .unwrap();
    let fake = support::fake_notifier::FakeNotifier::default();
    ctx.shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    job(&ctx, None, 7).await;

    backup::run_due(&ctx, Utc.with_ymd_and_hms(2026, 12, 3, 4, 0, 0).unwrap()).await;
    assert_eq!(fake.titles(), vec!["Backup of panel failed".to_string()]);
    assert!(backups::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[serial]
async fn the_bucket_only_ever_holds_encrypted_backups() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let b = backup::run(&w.ctx, &job(&w.ctx, Some(db.id), 7).await)
        .await
        .unwrap();
    assert!(b.encrypted);
    let stored =
        w.op.read(&format!("roolify/db/{}/dump", b.id))
            .await
            .unwrap()
            .to_vec();
    assert!(stored.starts_with(b"roolify-backup\x01\x01"));
    assert!(!String::from_utf8_lossy(&stored).contains("PGDMP"));
    // The size is what was backed up, not what the bucket holds.
    assert_eq!(b.size, Some(15));
}

#[tokio::test]
#[serial]
async fn a_backup_made_before_encryption_still_restores() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id), 7).await;
    let old = backups::ActiveModel {
        job_id: Set(j.id),
        prefix: Set("roolify/db/1/".into()),
        status: Set("done".into()),
        encrypted: Set(false),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    w.op.write("roolify/db/1/dump", b"PGDMP old dump".to_vec())
        .await
        .unwrap();
    backup::restore(&w.ctx, old.id).await.unwrap();
    assert_eq!(
        w.dumper.calls().last().unwrap(),
        "restore_db roolify-db-1 postgres PGDMP old dump"
    );
}

#[tokio::test]
#[serial]
async fn a_changed_or_swapped_backup_is_refused() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let b = backup::run(&w.ctx, &job(&w.ctx, Some(db.id), 7).await)
        .await
        .unwrap();
    let key = format!("roolify/db/{}/dump", b.id);
    let mut stored = w.op.read(&key).await.unwrap().to_vec();
    let last = stored.len() - 1;
    stored[last] ^= 1;
    w.op.write(&key, stored).await.unwrap();
    let err = backup::restore(&w.ctx, b.id).await.unwrap_err().to_string();
    assert!(err.contains("could not be decrypted"), "{err}");

    // Plaintext put in place of an encrypted backup is not loaded either.
    w.op.write(&key, b"PGDMP planted".to_vec()).await.unwrap();
    let err = backup::restore(&w.ctx, b.id).await.unwrap_err().to_string();
    assert!(err.contains("not an encrypted"), "{err}");
    assert!(
        !w.dumper.calls().iter().any(|c| c.starts_with("restore_db")),
        "{:?}",
        w.dumper.calls()
    );
}

#[tokio::test]
#[serial]
async fn sftp_keys_a_crash_left_behind_go_when_the_server_starts() {
    let dir = std::path::Path::new("target/test-data").join(backup::KEY_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("stale"), "-----BEGIN OPENSSH PRIVATE KEY-----").unwrap();
    let _w = world().await;
    assert!(!dir.join("stale").exists());
}

#[tokio::test]
#[serial]
async fn a_task_never_removes_the_key_of_a_backup_the_server_runs() {
    use loco_rs::app::Hooks;
    let w = world().await;
    // `roolify task ...` builds its context through after_context alone.
    let dir = std::path::Path::new("target/test-data").join(backup::KEY_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("in-use"), "-----BEGIN OPENSSH PRIVATE KEY-----").unwrap();
    App::after_context(w.ctx.clone()).await.unwrap();
    assert!(dir.join("in-use").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
#[serial]
async fn a_deploy_waits_for_a_volume_restore_to_start_the_app_again() {
    let w = world().await;
    let app = live(&w.ctx, "web", "app").await;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let j = job(&w.ctx, Some(app.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *w.dumper.stop_hold.lock().unwrap() = Some(gate.clone());
    let restore = tokio::spawn({
        let ctx = w.ctx.clone();
        async move { backup::restore(&ctx, b.id).await }
    });
    for _ in 0..500 {
        if w.dumper.calls().iter().any(|c| c == "stop roolify-web-1") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // A deploy takes the component's lock before it touches containers:
    // it cannot get it while the restore has the app stopped.
    let wait = std::time::Duration::from_millis(200);
    assert!(
        tokio::time::timeout(wait, roolify::runtime::hold(&[app.id]))
            .await
            .is_err(),
        "a deploy could start while the restore had the app stopped"
    );
    gate.notify_one();
    restore.await.unwrap().unwrap();
    assert!(w
        .dumper
        .calls()
        .contains(&"start roolify-web-1".to_string()));
    assert!(
        tokio::time::timeout(wait, roolify::runtime::hold(&[app.id]))
            .await
            .is_ok(),
        "the restore let go of the component"
    );
}

#[tokio::test]
#[serial]
async fn a_restore_whose_stop_fails_says_the_app_may_stop_with_nothing_to_start_it() {
    let w = world().await;
    let app = live(&w.ctx, "web", "app").await;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let j = job(&w.ctx, Some(app.id), 7).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    *w.dumper.fail.lock().unwrap() = true;
    let err = backup::restore(&w.ctx, b.id).await.unwrap_err().to_string();
    assert!(err.contains("roolify-web-1"), "{err}");
    assert!(err.contains("nothing will start it again"), "{err}");
}

#[tokio::test]
#[serial]
async fn a_store_that_takes_one_write_per_object_gets_parts_that_restore() {
    let w = world().await;
    // Memory as it is takes one write per object, as WebDAV does.
    let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    assert!(!op.info().capability().write_can_multi);
    w.ctx.shared_store.insert(TestStore(op.clone()));
    let db = live(&w.ctx, "db", "postgres").await;
    let b = backup::run(&w.ctx, &job(&w.ctx, Some(db.id), 7).await)
        .await
        .unwrap();
    assert_eq!(b.status, "done", "{:?}", b.error);
    assert_eq!(keys(&op).await, [format!("roolify/db/{}/dump.000", b.id)]);
    backup::restore(&w.ctx, b.id).await.unwrap();
    assert_eq!(
        w.dumper.calls().last().unwrap(),
        "restore_db roolify-db-1 postgres PGDMP fake dump"
    );
}
