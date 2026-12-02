//! Metrics, alerts and notification channels as the admin sees them.
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, metrics},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

use super::support::{config, signed_in};

async fn sample(ctx: &loco_rs::app::AppContext, app_id: Option<i64>, cpu: f64) {
    metrics::ActiveModel {
        at: Set(chrono::Utc::now().timestamp() - 30),
        app_id: Set(app_id),
        cpu: Set(cpu),
        mem: Set(48 * 1024 * 1024),
        mem_pct: Set(9.4),
        disk_pct: Set(app_id.is_none().then_some(63.0)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn overviews_say_no_data_before_the_first_sample() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let home = server.get("/projects").await.text();
        assert!(home.contains("No data yet"), "{home}");
        let app = server.get("/apps/blog").await.text();
        assert!(app.contains("No data yet"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn overviews_show_the_latest_sample() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        sample(&ctx, None, 12.34).await;
        sample(&ctx, Some(app.id), 3.0).await;
        let home = server.get("/projects").await.text();
        assert!(home.contains("12.3 %"), "{home}");
        assert!(home.contains("63 %"));
        assert!(home.contains("<polyline points=\""));
        let page = server.get("/apps/blog").await.text();
        assert!(page.contains("3.0 %"));
        assert!(page.contains("48 MiB · 9 %"));
        assert!(!page.contains("Disk"));
    })
    .await;
}
