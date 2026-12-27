//! Alerts open once a threshold holds for 5 minutes and resolve once it does not.
mod support;
use std::collections::HashSet;
use support::alone::Alone;

use loco_rs::testing::prelude::*;
use roolify::{
    alerts::{self, Transition},
    app::App,
    models::_entities::{alerts as rows, metrics},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait};
use serial_test::serial;

#[test]
fn breach_needs_five_full_minutes_over_the_threshold() {
    let now = 1000;
    let full: Vec<(i64, f64)> = (0..20).map(|i| (now - i * 15, 95.0)).collect();
    assert!(alerts::breach(&full, 90.0, now));
    // Too few samples: the sampler has not run 5 minutes yet.
    assert!(!alerts::breach(&full[..10], 90.0, now));
    // One dip below resets it.
    let mut dip = full.clone();
    dip[7].1 = 50.0;
    assert!(!alerts::breach(&dip, 90.0, now));
    // Samples older than the window do not count.
    let old: Vec<(i64, f64)> = (0..20).map(|i| (now - 400 - i * 15, 95.0)).collect();
    assert!(!alerts::breach(&old, 90.0, now));
}

async fn cpu(db: &DatabaseConnection, now: i64, value: f64, ticks: i64) {
    for i in 0..ticks {
        metrics::ActiveModel {
            at: Set(now - i * 15),
            cpu: Set(value),
            mem: Set(1),
            mem_pct: Set(10.0),
            disk_pct: Set(Some(10.0)),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }
}

#[tokio::test]
#[serial]
async fn evaluate_opens_once_then_resolves() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let now = 10_000;
    cpu(&db, now, 97.0, 20).await;

    let first = alerts::evaluate(&db, now, &HashSet::new()).await.unwrap();
    assert_eq!(
        first,
        vec![Transition {
            opened: true,
            app_id: None,
            metric: "cpu".into(),
            value: 97.0,
            threshold: 90.0,
        }]
    );
    // Still over: no second notification.
    cpu(&db, now + 15, 97.0, 1).await;
    assert!(alerts::evaluate(&db, now + 15, &HashSet::new())
        .await
        .unwrap()
        .is_empty());
    assert_eq!(rows::Entity::find().all(&db).await.unwrap().len(), 1);

    // The latest sample is under the threshold: resolved.
    cpu(&db, now + 30, 20.0, 1).await;
    let done = alerts::evaluate(&db, now + 30, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert!(!done[0].opened);
    let row = rows::Entity::find().one(&db).await.unwrap().unwrap();
    assert!(row.resolved_at.is_some());
}

#[tokio::test]
#[serial]
async fn a_disabled_rule_never_opens() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    alerts::save_rule(&db, "cpu", 90.0, false).await.unwrap();
    cpu(&db, 10_000, 99.0, 20).await;
    assert!(alerts::evaluate(&db, 10_000, &HashSet::new())
        .await
        .unwrap()
        .is_empty());
}

async fn series(db: &DatabaseConnection, app_id: Option<i64>, now: i64, value: f64, ticks: i64) {
    for i in 0..ticks {
        metrics::ActiveModel {
            at: Set(now - i * 15),
            app_id: Set(app_id),
            cpu: Set(value),
            mem: Set(1),
            mem_pct: Set(10.0),
            disk_pct: Set(app_id.is_none().then_some(10.0)),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }
}

#[tokio::test]
#[serial]
async fn a_panel_outage_does_not_resolve_alerts() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    cpu(&db, 10_000, 97.0, 20).await;
    assert_eq!(
        alerts::evaluate(&db, 10_000, &HashSet::new())
            .await
            .unwrap()
            .len(),
        1
    );
    // The panel was down an hour: no series has samples, so nothing is known.
    assert!(alerts::evaluate(&db, 13_600, &HashSet::new())
        .await
        .unwrap()
        .is_empty());
    let row = rows::Entity::find().one(&db).await.unwrap().unwrap();
    assert!(row.resolved_at.is_none());
}

#[tokio::test]
#[serial]
async fn a_series_that_stops_while_the_host_reports_resolves_without_a_value() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    series(&db, Some(7), 10_000, 97.0, 20).await;
    series(&db, None, 10_000, 5.0, 20).await;
    assert_eq!(
        alerts::evaluate(&db, 10_000, &HashSet::new())
            .await
            .unwrap()
            .len(),
        1
    );
    // Five minutes later the app reports nothing; the host still does.
    series(&db, None, 10_400, 5.0, 20).await;
    let done = alerts::evaluate(&db, 10_400, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert!(!done[0].opened);
    let row = rows::Entity::find().one(&db).await.unwrap().unwrap();
    assert_eq!(row.resolved_value, None);
}

#[tokio::test]
#[serial]
async fn an_app_whose_server_could_not_be_read_keeps_its_alert() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    series(&db, Some(7), 10_000, 97.0, 20).await;
    series(&db, None, 10_000, 5.0, 20).await;
    assert_eq!(
        alerts::evaluate(&db, 10_000, &HashSet::new())
            .await
            .unwrap()
            .len(),
        1
    );
    // The app's server went dark: its silence is unknown, not quiet.
    series(&db, None, 10_400, 5.0, 20).await;
    let unread = HashSet::from([7]);
    assert!(alerts::evaluate(&db, 10_400, &unread)
        .await
        .unwrap()
        .is_empty());
    let row = rows::Entity::find().one(&db).await.unwrap().unwrap();
    assert!(row.resolved_at.is_none());
}

#[tokio::test]
#[serial]
async fn each_transition_is_sent_once_even_after_a_failed_send() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    use std::sync::Arc;
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let settings = roolify::settings::Settings::default();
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
    let n: Arc<dyn Notifier> = Arc::new(fake.clone());

    cpu(&ctx.db, 10_000, 97.0, 20).await;
    alerts::evaluate(&ctx.db, 10_000, &HashSet::new())
        .await
        .unwrap();
    // Opened and resolved before anything was sent, as after a crash.
    cpu(&ctx.db, 10_015, 20.0, 1).await;
    alerts::evaluate(&ctx.db, 10_015, &HashSet::new())
        .await
        .unwrap();

    alerts::deliver(&ctx.db, &settings, &key, n.as_ref())
        .await
        .unwrap();
    assert_eq!(
        fake.sent(),
        vec![
            ("webhook".into(), "alert.opened".into()),
            ("webhook".into(), "alert.resolved".into())
        ]
    );
    alerts::deliver(&ctx.db, &settings, &key, n.as_ref())
        .await
        .unwrap();
    assert_eq!(fake.sent().len(), 2);
}

#[tokio::test]
#[serial]
async fn an_uploaded_certificate_warns_14_days_before_it_expires() {
    use roolify::{
        models::_entities::apps,
        notify::{self, ChannelConfig},
    };
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let db = ctx.db.clone();
    let now = 1_000_000;
    let day = 86_400;
    let app = |slug: &str, not_after: i64| apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        tls_not_after: Set(Some(not_after)),
        ..Default::default()
    };
    let shop = app("shop", now + 10 * day).insert_alone(&db).await.unwrap();
    let blog = app("blog", now + 15 * day).insert_alone(&db).await.unwrap();

    let opened = alerts::evaluate(&db, now, &HashSet::new()).await.unwrap();
    assert_eq!(
        opened,
        vec![Transition {
            opened: true,
            app_id: Some(shop.id),
            metric: "cert".into(),
            value: 10.0,
            threshold: 14.0,
        }]
    );
    assert!(alerts::evaluate(&db, now + 15, &HashSet::new())
        .await
        .unwrap()
        .is_empty());
    // Out of the way of the clock moving below.
    apps::Entity::delete_by_id(blog.id).exec(&db).await.unwrap();
    // Out of the way of the clock moving below.
    apps::Entity::delete_by_id(blog.id).exec(&db).await.unwrap();
    let open = alerts::open(&db).await.unwrap();
    assert_eq!(open[0].title, "shop: TLS certificate expires in 10 days");
    assert_eq!(open[0].href, "/apps/shop/settings#routing");

    // It reaches the channels like any alert.
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    notify::create(
        &db,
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
    alerts::deliver(&db, &roolify::settings::Settings::default(), &key, &fake)
        .await
        .unwrap();
    assert_eq!(fake.sent(), vec![("webhook".into(), "alert.opened".into())]);

    // The days left follow the clock.
    assert!(alerts::evaluate(&db, now + 3 * day, &HashSet::new())
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        alerts::open(&db).await.unwrap()[0].title,
        "shop: TLS certificate expires in 7 days"
    );
    // Expiring is news: the channels hear it once more.
    let expired = alerts::evaluate(&db, now + 11 * day, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(expired.len(), 1);
    assert!(expired[0].opened && expired[0].value < 0.0);
    let open = alerts::open(&db).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].title, "shop: TLS certificate expired");
    alerts::deliver(&db, &roolify::settings::Settings::default(), &key, &fake)
        .await
        .unwrap();
    assert_eq!(fake.sent().len(), 2, "{:?}", fake.sent());
    assert!(alerts::evaluate(&db, now + 12 * day, &HashSet::new())
        .await
        .unwrap()
        .is_empty());

    // A new certificate resolves it.
    let mut row: apps::ActiveModel = shop.into();
    row.tls_not_after = Set(Some(now + 90 * day));
    row.update(&db).await.unwrap();
    let done = alerts::evaluate(&db, now + 12 * day + 30, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(done.len(), 1);
    assert!(!done[0].opened);
    assert!(alerts::open(&db).await.unwrap().is_empty());
}
