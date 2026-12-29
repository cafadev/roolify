use crate::requests::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{apps, deployments},
        deployment_logs,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection};
use serial_test::serial;

async fn deployment(db: &DatabaseConnection) -> i64 {
    let app = apps::ActiveModel {
        slug: Set("web".into()),
        image: Set("nginx:alpine".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap();
    deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("queued".into()),
        image: Set(app.image),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
#[serial]
async fn append_numbers_lines_and_truncates_after_5000() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let id = deployment(db).await;
    for i in 1..=5002 {
        deployment_logs::append(db, id, &format!("line {i}"))
            .await
            .unwrap();
    }
    let rows = deployment_logs::since(db, id, 0).await.unwrap();
    assert_eq!(rows.len(), 5001);
    assert_eq!(rows[4999].line, "line 5000");
    assert_eq!(rows[5000].line, "[log truncated]");
    let seqs: Vec<i64> = rows.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, (1..=5001).collect::<Vec<_>>());
}

#[tokio::test]
#[serial]
async fn since_returns_only_newer_lines() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let id = deployment(db).await;
    for l in ["a", "b", "c"] {
        deployment_logs::append(db, id, l).await.unwrap();
    }
    let lines: Vec<String> = deployment_logs::since(db, id, 1)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.line)
        .collect();
    assert_eq!(lines, ["b", "c"]);
}
