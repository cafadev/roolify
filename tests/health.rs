//! Health alerts: a container that stopped or keeps restarting, a server
//! the panel cannot reach, and a backup that has not succeeded for a day.
mod support;

use std::{collections::BTreeMap, sync::Arc};
use support::alone::Alone;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    deploy::Deps,
    engine::{ContainerSpec, Engine},
    health::{self, Watch},
    models::{
        _entities::{alerts as rows, app_groups, apps, backup_jobs, backups, deployments},
        servers::{self, NewServer},
    },
    notify::{self, ChannelConfig, Notifier},
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{fake_connector::FakeConnector, fake_engine::FakeEngine};

struct World {
    ctx: AppContext,
    engine: FakeEngine,
    connector: FakeConnector,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let engine = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn roolify::engine::Engine>>(Arc::new(engine.clone()));
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    World {
        ctx,
        engine,
        connector,
    }
}

/// Component `slug`, serving from container roolify-<slug>-1 on `engine`.
async fn live(ctx: &AppContext, engine: &FakeEngine, slug: &str) -> apps::Model {
    let app = apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let name = format!("roolify-{slug}-1");
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some(name.clone())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    engine.add(ContainerSpec {
        name,
        labels: BTreeMap::from([("roolify.app".into(), slug.into())]),
        ..ContainerSpec::default()
    });
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap()
}

async fn open(ctx: &AppContext) -> Vec<rows::Model> {
    rows::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.resolved_at.is_none())
        .collect()
}

fn metrics(open: &[rows::Model]) -> Vec<String> {
    open.iter().map(|a| a.metric.clone()).collect()
}

const T: i64 = 1_800_000_000;

#[tokio::test]
#[serial]
async fn a_stopped_container_alerts_after_two_checks_and_resolves_once_back() {
    let w = world().await;
    let app = live(&w.ctx, &w.engine, "blog").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    health::round(&deps, &mut watch, T).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "running: nothing to say");

    w.engine.exit("roolify-blog-1");
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "one check is not enough");
    health::round(&deps, &mut watch, T + 120).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::CRASH]);
    assert_eq!(now[0].app_id, Some(app.id));
    // Still down: no second alert.
    health::round(&deps, &mut watch, T + 180).await.unwrap();
    assert_eq!(rows::Entity::find().all(&w.ctx.db).await.unwrap().len(), 1);

    w.engine.start("roolify-blog-1").await.unwrap();
    health::round(&deps, &mut watch, T + 240).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "running again: resolved");
}

#[tokio::test]
#[serial]
async fn a_restart_is_a_crash_and_three_in_ten_minutes_a_loop() {
    let w = world().await;
    live(&w.ctx, &w.engine, "api").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    // Restarts from before the panel watched do not count.
    w.engine.set_restarts("roolify-api-1", 7);
    health::round(&deps, &mut watch, T).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());

    w.engine.set_restarts("roolify-api-1", 8);
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    assert_eq!(metrics(&open(&w.ctx).await), vec![health::CRASH]);

    w.engine.set_restarts("roolify-api-1", 11);
    health::round(&deps, &mut watch, T + 120).await.unwrap();
    let mut now = metrics(&open(&w.ctx).await);
    now.sort();
    assert_eq!(now, vec![health::CRASH, health::RESTARTS]);
    let looping = open(&w.ctx)
        .await
        .into_iter()
        .find(|a| a.metric == health::RESTARTS)
        .unwrap();
    assert!((looping.value - 4.0).abs() < f64::EPSILON, "4 restarts");

    // Ten quiet minutes close both.
    for i in 1..=10 {
        health::round(&deps, &mut watch, T + 120 + i * 60)
            .await
            .unwrap();
    }
    assert!(open(&w.ctx).await.is_empty());
}

async fn remote(ctx: &AppContext, app: &apps::Model) -> servers::Model {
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
    s
}

#[tokio::test]
#[serial]
async fn a_server_out_of_reach_for_two_checks_alerts_and_its_apps_stay_quiet() {
    let w = world().await;
    let app = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&w.ctx.db)
    .await
    .unwrap();
    let server = remote(&w.ctx, &app).await;
    let there = w.connector.engine(server.id);
    let app = live_on(&w.ctx, &there, app).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    health::round(&deps, &mut watch, T).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());
    assert!(
        there
            .calls()
            .iter()
            .any(|c| c == "is_running roolify-shop-1"),
        "the component is checked on its own server"
    );

    w.connector.unreachable(server.id, "connection refused");
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "one miss is not enough");
    health::round(&deps, &mut watch, T + 120).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::UNREACHABLE]);
    assert_eq!(now[0].subject_id, Some(server.id));
    assert_eq!(now[0].app_id, None);
    let _ = app;

    w.connector.reachable(server.id);
    health::round(&deps, &mut watch, T + 180).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());
}

/// `app`, serving from container roolify-<slug>-1 on `engine`.
async fn live_on(ctx: &AppContext, engine: &FakeEngine, app: apps::Model) -> apps::Model {
    let name = format!("roolify-{}-1", app.slug);
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some(name.clone())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    engine.add(ContainerSpec {
        name,
        ..ContainerSpec::default()
    });
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap()
}

fn at(unix: i64) -> sea_orm::prelude::DateTimeWithTimeZone {
    chrono::DateTime::from_timestamp(unix, 0).unwrap().into()
}

async fn backup_job(ctx: &AppContext, created: i64) -> backup_jobs::Model {
    backup_jobs::ActiveModel {
        app_id: Set(None),
        hour: Set(3),
        minute: Set(0),
        keep: Set(7),
        enabled: Set(true),
        created_at: Set(at(created)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn a_backup_job_without_a_good_backup_for_25_hours_alerts() {
    let w = world().await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    // A new job has a day to make its first backup.
    let fresh = backup_job(&w.ctx, T - 3600).await;
    let late = backup_job(&w.ctx, T - 30 * 3600).await;
    // A failed run is not a backup.
    backups::ActiveModel {
        job_id: Set(late.id),
        prefix: Set("roolify/panel/1/".into()),
        status: Set("failed".into()),
        finished_at: Set(Some(at(T - 3600))),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    health::round(&deps, &mut watch, T).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::BACKUP]);
    assert_eq!(now[0].subject_id, Some(late.id));
    assert!((now[0].value - 30.0).abs() < f64::EPSILON, "30 hours");
    let _ = fresh;

    backups::ActiveModel {
        job_id: Set(late.id),
        prefix: Set("roolify/panel/2/".into()),
        status: Set("done".into()),
        finished_at: Set(Some(at(T + 30))),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "a good backup resolves it");
}

#[tokio::test]
#[serial]
async fn health_alerts_reach_the_channels_in_words() {
    let w = world().await;
    let key = w
        .ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    notify::create(
        &w.ctx.db,
        &key,
        "ops",
        &ChannelConfig::Webhook {
            url: "https://a.example.com".into(),
        },
        false,
    )
    .await
    .unwrap();
    live(&w.ctx, &w.engine, "blog").await;
    backup_job(&w.ctx, T - 49 * 3600).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    w.engine.set_restarts("roolify-blog-1", 1);
    health::round(&deps, &mut watch, T).await.unwrap();
    w.engine.set_restarts("roolify-blog-1", 5);
    health::round(&deps, &mut watch, T + 60).await.unwrap();

    let fake = support::fake_notifier::FakeNotifier::default();
    let n: Arc<dyn Notifier> = Arc::new(fake.clone());
    roolify::alerts::deliver(&w.ctx.db, &deps.settings, &key, n.as_ref())
        .await
        .unwrap();
    assert_eq!(
        fake.titles(),
        vec![
            "Panel backup: no good backup for 2 days".to_string(),
            "blog: container crashed and was restarted".to_string(),
            "blog: restarting over and over (4 restarts in 10 minutes)".to_string(),
        ]
    );
    let page = roolify::alerts::open(&w.ctx.db).await.unwrap();
    assert!(page
        .iter()
        .any(|a| a.title == "Panel backup: no good backup for 2 days" && a.href == "/settings"));
}

#[tokio::test]
#[serial]
async fn a_deploy_under_way_raises_no_stopped_alert() {
    let w = world().await;
    let app = live(&w.ctx, &w.engine, "db").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    // A stop-first deploy: the old container is down through a slow
    // health step of the new one.
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("running".into()),
        image: Set("img".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    w.engine.exit("roolify-db-1");
    for i in 0..3 {
        health::round(&deps, &mut watch, T + i * 60).await.unwrap();
    }
    assert!(open(&w.ctx).await.is_empty(), "a deploy row: quiet");

    // Its components' lock held (the deploy runs, or a start/stop/restart).
    let mut done: deployments::ActiveModel = d.into();
    done.status = Set("succeeded".into());
    done.update(&w.ctx.db).await.unwrap();
    let held = roolify::runtime::hold(&[app.id]).await;
    for i in 3..6 {
        health::round(&deps, &mut watch, T + i * 60).await.unwrap();
    }
    assert!(open(&w.ctx).await.is_empty(), "lock held: quiet");
    drop(held);

    // A crash still alerts after two misses.
    health::round(&deps, &mut watch, T + 360).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "one miss is not enough");
    health::round(&deps, &mut watch, T + 420).await.unwrap();
    assert_eq!(metrics(&open(&w.ctx).await), vec![health::CRASH]);
}

#[tokio::test]
#[serial]
async fn a_user_stop_raises_no_alert_until_start() {
    use roolify::runtime::{self, Action};
    let w = world().await;
    let app = live(&w.ctx, &w.engine, "web").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    runtime::act(&deps, &app, Action::Stop).await.unwrap();
    drop(runtime::hold(&[app.id]).await);
    let app = apps::Entity::find_by_id(app.id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert!(app.stopped_at.is_some(), "Stop records itself");
    for i in 0..3 {
        health::round(&deps, &mut watch, T + i * 60).await.unwrap();
    }
    assert!(open(&w.ctx).await.is_empty(), "stopped on purpose: quiet");

    runtime::act(&deps, &app, Action::Start).await.unwrap();
    drop(runtime::hold(&[app.id]).await);
    let app = apps::Entity::find_by_id(app.id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert!(app.stopped_at.is_none(), "Start clears it");
}

#[tokio::test]
#[serial]
async fn the_panel_hosts_own_docker_out_of_reach_alerts_after_two_checks() {
    let w = world().await;
    live(&w.ctx, &w.engine, "blog").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    w.engine.fail_inspect("Cannot connect to the Docker daemon");
    health::round(&deps, &mut watch, T).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "one miss is not enough");
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::UNREACHABLE]);
    assert_eq!((now[0].app_id, now[0].subject_id), (None, None));
}

#[tokio::test]
#[serial]
async fn a_failed_restore_drill_alerts_until_one_passes_or_drills_are_off() {
    let w = world().await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    let job = backup_job(&w.ctx, T - 3600).await;
    let set = |status: Option<&'static str>, days: i32| {
        let ctx = w.ctx.clone();
        let job = job.clone();
        async move {
            let mut row: backup_jobs::ActiveModel = job.into();
            row.drilled_at = Set(Some(at(T)));
            row.drill_status = Set(status.map(Into::into));
            row.drill_days = Set(days);
            row.update(&ctx.db).await.unwrap();
        }
    };
    // A drill skipped for want of disk space is no failure.
    set(Some("skipped"), 30).await;
    health::round(&deps, &mut watch, T - 60).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());
    set(Some("failed"), 30).await;
    health::round(&deps, &mut watch, T).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::DRILL]);
    assert_eq!(now[0].subject_id, Some(job.id));
    let page = roolify::alerts::open(&w.ctx.db).await.unwrap();
    assert!(page
        .iter()
        .any(|a| a.title == "Panel backup: restore drill failed" && a.href == "/settings"));

    // While the next drill runs nothing changes; a pass resolves it.
    set(Some("running"), 30).await;
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    assert_eq!(metrics(&open(&w.ctx).await), vec![health::DRILL]);
    set(Some("passed"), 30).await;
    health::round(&deps, &mut watch, T + 120).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());

    // Turning drills off resolves a failed one too.
    set(Some("failed"), 30).await;
    health::round(&deps, &mut watch, T + 180).await.unwrap();
    assert_eq!(metrics(&open(&w.ctx).await), vec![health::DRILL]);
    set(Some("failed"), 0).await;
    health::round(&deps, &mut watch, T + 240).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());
}

#[tokio::test]
#[serial]
async fn three_skipped_drills_in_a_row_open_a_warning() {
    let w = world().await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut watch = Watch::default();
    let job = backup_job(&w.ctx, T - 3600).await;
    let skips = |n: i32| {
        let ctx = w.ctx.clone();
        let job = job.clone();
        async move {
            let mut row: backup_jobs::ActiveModel = job.into();
            row.drilled_at = Set(Some(at(T)));
            row.drill_status = Set(Some("skipped".into()));
            row.drill_skips = Set(n);
            row.update(&ctx.db).await.unwrap();
        }
    };
    skips(2).await;
    health::round(&deps, &mut watch, T).await.unwrap();
    assert!(open(&w.ctx).await.is_empty(), "two are not a pattern yet");
    skips(3).await;
    health::round(&deps, &mut watch, T + 60).await.unwrap();
    let now = open(&w.ctx).await;
    assert_eq!(metrics(&now), vec![health::DRILL_SKIPPED]);
    assert_eq!(now[0].subject_id, Some(job.id));
    let page = roolify::alerts::open(&w.ctx.db).await.unwrap();
    assert!(page.iter().any(|a| a.title
        == "Panel backup: no restore drill for 3 tries, not enough room on the server"
        && a.href == "/settings"));
    // A drill that runs resolves it.
    skips(0).await;
    health::round(&deps, &mut watch, T + 120).await.unwrap();
    assert!(open(&w.ctx).await.is_empty());
}
