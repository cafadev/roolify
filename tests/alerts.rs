//! Alerts open once a threshold holds for 5 minutes and resolve once it does not.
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

    let first = alerts::evaluate(&db, now).await.unwrap();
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
    assert!(alerts::evaluate(&db, now + 15).await.unwrap().is_empty());
    assert_eq!(rows::Entity::find().all(&db).await.unwrap().len(), 1);

    // The latest sample is under the threshold: resolved.
    cpu(&db, now + 30, 20.0, 1).await;
    let done = alerts::evaluate(&db, now + 30).await.unwrap();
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
    assert!(alerts::evaluate(&db, 10_000).await.unwrap().is_empty());
}
