//! Restore drills against an in-memory bucket and a dumper that records
//! its calls in place of the throwaway containers.

mod support;

use std::sync::Arc;
use support::alone::Alone;

use chrono::{TimeZone, Utc};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::{self, Dumper, TestStore},
    drill,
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
    // Several writes into one object, as S3 and SFTP take: the tests read
    // and change the stored objects whole.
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

/// A live component of `kind` named `slug`, running the image `pg:16`.
async fn live(ctx: &AppContext, slug: &str, kind: &str) -> apps::Model {
    let app = apps::ActiveModel {
        slug: Set(slug.into()),
        kind: Set(kind.into()),
        image: Set("pg:16".into()),
        port: Set(5432),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("pg:16".into()),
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

async fn job(ctx: &AppContext, app_id: Option<i64>) -> backup_jobs::Model {
    backup_jobs::ActiveModel {
        app_id: Set(app_id),
        hour: Set(3),
        minute: Set(0),
        keep: Set(7),
        enabled: Set(true),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

async fn reload(ctx: &AppContext, j: &backup_jobs::Model) -> backup_jobs::Model {
    backup_jobs::Entity::find_by_id(j.id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

/// The job once its drill is no longer running.
async fn settled(ctx: &AppContext, j: &backup_jobs::Model) -> backup_jobs::Model {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let now = reload(ctx, j).await;
            if now.drill_status.as_deref().is_some_and(|s| s != "running") {
                return now;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the drill ends")
}

#[test]
fn a_drill_is_due_monthly_by_default_and_again_after_a_failure() {
    let at = |d| Utc.with_ymd_and_hms(2026, 12, d, 3, 0, 0).unwrap();
    let mut j = backup_jobs::Model {
        created_at: at(1).into(),
        updated_at: at(1).into(),
        id: 1,
        app_id: None,
        hour: 3,
        minute: 0,
        keep: 7,
        enabled: true,
        last_run_at: None,
        drill_days: 30,
        drilled_at: None,
        drill_status: None,
        drill_note: None,
        drill_skips: 0,
    };
    assert!(drill::due(&j, at(1)), "never drilled");
    j.drilled_at = Some(at(1).into());
    j.drill_status = Some("passed".into());
    assert!(!drill::due(&j, at(30)), "29 days");
    assert!(drill::due(&j, at(31)), "30 days");
    j.drill_status = Some("failed".into());
    assert!(
        drill::due(&j, at(2)),
        "a failed drill is tried after the next backup"
    );
    j.drill_days = 0;
    assert!(!drill::due(&j, at(31)), "drills off");
}

#[tokio::test]
#[serial]
async fn a_drill_restores_the_newest_backup_into_a_throwaway_container_and_records_it() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    backup::run(&w.ctx, &j).await.unwrap();
    let newest = backup::run(&w.ctx, &j).await.unwrap();

    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("passed"));
    assert_eq!(
        after.drill_note.as_deref(),
        Some(format!("Backup #{}: 3 tables", newest.id).as_str())
    );
    assert!(after.drilled_at.is_some());
    // Decrypted, then loaded into a container of the component's image; the
    // component's own container is not touched.
    assert_eq!(
        w.dumper.calls().last().unwrap(),
        "drill_db pg:16 postgres PGDMP fake dump memory=536870912"
    );
    assert!(!w
        .dumper
        .calls()
        .iter()
        .any(|c| c.contains("roolify-db-1") && !c.starts_with("dump_db")));
    // The decrypted copy does not stay on disk.
    let left = std::path::Path::new("target/test-data/drills").join(j.id.to_string());
    assert!(!left.exists());
    let _ = w.op;
}

#[tokio::test]
#[serial]
async fn a_drill_that_fails_is_recorded_with_why() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    *w.dumper.drill_fail.lock().unwrap() = true;
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("failed"));
    assert_eq!(
        after.drill_note.as_deref(),
        Some(format!("Backup #{}: pg_restore: input file is too short", b.id).as_str())
    );

    // A backup that no longer opens fails the drill before any container.
    *w.dumper.drill_fail.lock().unwrap() = false;
    let key = format!("roolify/db/{}/dump", b.id);
    let mut stored = w.op.read(&key).await.unwrap().to_vec();
    let last = stored.len() - 1;
    stored[last] ^= 1;
    w.op.write(&key, stored).await.unwrap();
    let calls = w.dumper.calls().len();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("failed"));
    assert!(
        after
            .drill_note
            .as_deref()
            .unwrap()
            .contains("could not be decrypted"),
        "{:?}",
        after.drill_note
    );
    // Only the sweep of earlier leftovers ran.
    assert_eq!(w.dumper.calls()[calls..], ["sweep_drills"]);
}

#[tokio::test]
#[serial]
async fn a_volume_drill_reads_each_volume_tarball() {
    let w = world().await;
    let app = live(&w.ctx, "web", "app").await;
    for name in ["data", "uploads"] {
        app_volumes::ActiveModel {
            app_id: Set(app.id),
            name: Set(name.into()),
            mount_path: Set(format!("/{name}")),
            ..Default::default()
        }
        .insert(&w.ctx.db)
        .await
        .unwrap();
    }
    let j = job(&w.ctx, Some(app.id)).await;
    backup::run(&w.ctx, &j).await.unwrap();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(
        after.drill_status.as_deref(),
        Some("passed"),
        "{:?}",
        after.drill_note
    );
    assert!(after
        .drill_note
        .unwrap()
        .ends_with("data: 2 files, uploads: 2 files"));
    let drills: Vec<String> = w
        .dumper
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("drill_volume"))
        .collect();
    assert_eq!(
        drills,
        [
            "drill_volume tar of roolify-web_data",
            "drill_volume tar of roolify-web_uploads"
        ]
    );
    // Nothing stopped or started: the component keeps running.
    assert!(!w
        .dumper
        .calls()
        .iter()
        .any(|c| c.starts_with("stop") || c.starts_with("start")));
}

#[tokio::test]
#[serial]
async fn the_panel_drill_opens_its_backup_as_a_sound_sqlite_database() {
    let w = world().await;
    let j = job(&w.ctx, None).await;
    backup::run(&w.ctx, &j).await.unwrap();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(
        after.drill_status.as_deref(),
        Some("passed"),
        "{:?}",
        after.drill_note
    );
    assert!(after.drill_note.unwrap().contains("tables, integrity ok"));

    // Something that is not a panel database fails it.
    let planted = backups::ActiveModel {
        job_id: Set(j.id),
        prefix: Set("roolify/panel/999/".into()),
        status: Set("done".into()),
        encrypted: Set(false),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    w.op.write("roolify/panel/999/roolify.db", b"not a database".to_vec())
        .await
        .unwrap();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("failed"));
    assert!(
        after
            .drill_note
            .as_deref()
            .unwrap()
            .starts_with(&format!("Backup #{}:", planted.id)),
        "{:?}",
        after.drill_note
    );
}

#[tokio::test]
#[serial]
async fn there_is_nothing_to_drill_before_a_backup() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let err = drill::run(&w.ctx, &j).await.unwrap_err().to_string();
    assert!(err.contains("no backup"), "{err}");
    assert_eq!(reload(&w.ctx, &j).await.drilled_at, None);
}

#[tokio::test]
#[serial]
async fn the_scheduler_drills_after_a_good_backup_once_a_month() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let day = |d| Utc.with_ymd_and_hms(2027, 1, d, 4, 0, 0).unwrap();
    let drills = |d: &FakeDumper| {
        d.calls()
            .iter()
            .filter(|c| c.starts_with("drill_db"))
            .count()
    };

    backup::run_due(&w.ctx, day(1)).await;
    settled(&w.ctx, &j).await;
    assert_eq!(drills(&w.dumper), 1, "{:?}", w.dumper.calls());
    assert_eq!(
        reload(&w.ctx, &j).await.drill_status.as_deref(),
        Some("passed")
    );

    // Passed on day 1: the next backups do not drill until 30 days on.
    let mut row: backup_jobs::ActiveModel = reload(&w.ctx, &j).await.into();
    row.drilled_at = Set(Some(day(1).into()));
    row.update(&w.ctx.db).await.unwrap();
    backup::run_due(&w.ctx, day(2)).await;
    assert_eq!(drills(&w.dumper), 1);
    let mut row: backup_jobs::ActiveModel = reload(&w.ctx, &j).await.into();
    row.drilled_at = Set(Some((day(3) - chrono::Duration::days(30)).into()));
    // Cleared, so `settled` waits for this drill rather than the last one.
    row.drill_status = Set(None);
    row.update(&w.ctx.db).await.unwrap();
    backup::run_due(&w.ctx, day(3)).await;
    settled(&w.ctx, &j).await;
    assert_eq!(drills(&w.dumper), 2);

    // Drills off: backups go on, drills do not.
    let mut row: backup_jobs::ActiveModel = reload(&w.ctx, &j).await.into();
    row.drill_days = Set(0);
    row.drill_status = Set(Some("failed".into()));
    row.update(&w.ctx.db).await.unwrap();
    backup::run_due(&w.ctx, day(4)).await;
    assert_eq!(drills(&w.dumper), 2);
    assert_eq!(
        w.dumper
            .calls()
            .iter()
            .filter(|c| c.starts_with("dump_db"))
            .count(),
        4
    );
}

#[tokio::test]
#[serial]
async fn a_drill_the_panel_stopped_in_the_middle_of_is_failed_at_boot() {
    let w = world().await;
    let j = job(&w.ctx, None).await;
    let mut row: backup_jobs::ActiveModel = j.clone().into();
    row.drilled_at = Set(Some(Utc::now().into()));
    row.drill_status = Set(Some("running".into()));
    row.update(&w.ctx.db).await.unwrap();
    drill::recover(&w.ctx).await;
    let after = reload(&w.ctx, &j).await;
    assert_eq!(after.drill_status.as_deref(), Some("failed"));
    assert_eq!(
        after.drill_note.as_deref(),
        Some("The panel stopped during the drill.")
    );
    assert!(w.dumper.calls().contains(&"sweep_drills".to_string()));
}

/// Component `db` runs on a new server "edge", reached through the
/// returned connector.
async fn on_server(w: &World, db: &apps::Model) -> (servers::Model, FakeConnector) {
    let connector = FakeConnector::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let key = w
        .ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let s = servers::create(
        &w.ctx.db,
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
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(db.group_id.unwrap())
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(s.id));
    g.update(&w.ctx.db).await.unwrap();
    (s, connector)
}

#[tokio::test]
#[serial]
async fn a_drill_of_an_app_on_a_server_runs_on_that_server() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let (s, connector) = on_server(&w, &db).await;

    let j = job(&w.ctx, Some(db.id)).await;
    backup::run(&w.ctx, &j).await.unwrap();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(
        after.drill_status.as_deref(),
        Some("passed"),
        "{:?}",
        after.drill_note
    );
    assert_eq!(
        w.dumper.calls().last().unwrap(),
        &format!(
            "drill_db pg:16 postgres PGDMP fake dump memory=536870912 on fake://{}",
            s.id
        )
    );

    // A server out of reach fails the drill; the panel host never stands in.
    connector.unreachable(s.id, "connection refused");
    let calls = w.dumper.calls().len();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("failed"));
    assert!(after
        .drill_note
        .unwrap()
        .contains("could not reach server edge"));
    assert_eq!(w.dumper.calls().len(), calls);
}

#[tokio::test]
#[serial]
async fn the_scheduler_does_not_wait_for_a_drill() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let day = Utc.with_ymd_and_hms(2027, 1, 1, 4, 0, 0).unwrap();
    // Another drill holds the one-at-a-time lock for now.
    let held = drill::hold().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backup::run_due(&w.ctx, day),
    )
    .await
    .expect("run_due returns while the drill waits");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while reload(&w.ctx, &j).await.drill_status.as_deref() != Some("running") {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the drill shows as running while it waits");
    drop(held);
    assert_eq!(
        settled(&w.ctx, &j).await.drill_status.as_deref(),
        Some("passed")
    );
}

#[tokio::test]
#[serial]
async fn a_drill_is_skipped_without_room_and_capped_to_the_free_memory() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    // The dump is 15 bytes: the drill needs 30 free on the server.
    *w.dumper.room.lock().unwrap() = Some((29, 8 << 30));
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("skipped"));
    let note = after.drill_note.unwrap();
    assert!(
        note.starts_with(&format!("Backup #{}: not enough free disk", b.id)),
        "{note}"
    );
    assert!(!w.dumper.calls().iter().any(|c| c.starts_with("drill_db")));

    // Half the free memory when that is under 512 MiB.
    *w.dumper.room.lock().unwrap() = Some((30, 600 << 20));
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("passed"));
    assert!(w
        .dumper
        .calls()
        .last()
        .unwrap()
        .ends_with(&format!("memory={}", 300u64 << 20)));
}

#[tokio::test]
#[serial]
async fn a_server_that_cannot_spare_128_mib_skips_the_drill() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    let b = backup::run(&w.ctx, &j).await.unwrap();
    // Half of 200 MiB is under the floor: never `--memory 0` or a starved
    // database.
    *w.dumper.room.lock().unwrap() = Some((1 << 30, 200 << 20));
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("skipped"));
    let note = after.drill_note.unwrap();
    assert!(
        note.starts_with(&format!("Backup #{}: not enough free memory", b.id)),
        "{note}"
    );
    assert!(!w.dumper.calls().iter().any(|c| c.starts_with("drill_db")));

    // Exactly the floor is enough.
    *w.dumper.room.lock().unwrap() = Some((1 << 30, 256 << 20));
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("passed"));
    assert!(w
        .dumper
        .calls()
        .last()
        .unwrap()
        .ends_with(&format!("memory={}", 128u64 << 20)));
}

#[tokio::test]
#[serial]
async fn skipped_drills_are_counted_until_one_runs() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let j = job(&w.ctx, Some(db.id)).await;
    backup::run(&w.ctx, &j).await.unwrap();
    *w.dumper.room.lock().unwrap() = Some((1, 8 << 30));
    for n in 1..=3 {
        assert_eq!(drill::run(&w.ctx, &j).await.unwrap().drill_skips, n);
    }
    *w.dumper.room.lock().unwrap() = None;
    assert_eq!(drill::run(&w.ctx, &j).await.unwrap().drill_skips, 0);
    *w.dumper.drill_fail.lock().unwrap() = true;
    *w.dumper.room.lock().unwrap() = Some((1, 8 << 30));
    drill::run(&w.ctx, &j).await.unwrap();
    *w.dumper.room.lock().unwrap() = None;
    let failed = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(failed.drill_status.as_deref(), Some("failed"));
    assert_eq!(
        failed.drill_skips, 0,
        "a drill that ran, even failed, resets it"
    );
}

#[tokio::test]
#[serial]
async fn a_drill_container_a_crash_left_on_a_server_is_removed_at_boot() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let (s, _connector) = on_server(&w, &db).await;
    let j = job(&w.ctx, Some(db.id)).await;
    let mut row: backup_jobs::ActiveModel = j.clone().into();
    row.drilled_at = Set(Some(Utc::now().into()));
    row.drill_status = Set(Some("running".into()));
    row.update(&w.ctx.db).await.unwrap();

    drill::recover(&w.ctx).await;
    let calls = w.dumper.calls();
    assert!(calls.contains(&"sweep_drills".to_string()), "{calls:?}");
    assert!(
        calls.contains(&format!("sweep_drills on fake://{}", s.id)),
        "{calls:?}"
    );
    assert_eq!(
        reload(&w.ctx, &j).await.drill_status.as_deref(),
        Some("failed")
    );
}

#[tokio::test]
#[serial]
async fn a_drill_on_a_server_first_removes_what_an_earlier_one_left_there() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let (s, connector) = on_server(&w, &db).await;
    let j = job(&w.ctx, Some(db.id)).await;
    backup::run(&w.ctx, &j).await.unwrap();
    let after = drill::run(&w.ctx, &j).await.unwrap();
    assert_eq!(after.drill_status.as_deref(), Some("passed"));
    let calls = w.dumper.calls();
    let sweep = calls
        .iter()
        .position(|c| c == &format!("sweep_drills on fake://{}", s.id));
    let drill = calls.iter().position(|c| c.starts_with("drill_db"));
    assert!(sweep.is_some() && sweep < drill, "{calls:?}");

    // A server out of reach at boot is swept by its next drill; boot does
    // not wait on it.
    connector.unreachable(s.id, "connection refused");
    let mut row: backup_jobs::ActiveModel = reload(&w.ctx, &j).await.into();
    row.drill_status = Set(Some("running".into()));
    row.update(&w.ctx.db).await.unwrap();
    drill::recover(&w.ctx).await;
    assert_eq!(
        reload(&w.ctx, &j).await.drill_status.as_deref(),
        Some("failed")
    );
}
