//! Settings > Disk: Docker's usage on each server, and a cleanup that
//! keeps every image a deployment names.
use super::fakes::alone::Alone;
use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    builder::Builder,
    disk::DiskRow,
    models::{
        _entities::{apps, deployments},
        users::{Model, RegisterParams, Role},
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

use super::{
    fakes::fake_builder::FakeBuilder,
    support::{config, signed_in},
};

#[tokio::test]
#[serial]
async fn the_disk_page_shows_usage_and_cleans_up_keeping_deployed_images() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let fake = FakeBuilder::default();
        fake.set_usage(vec![DiskRow {
            kind: "Build Cache".into(),
            total: "12".into(),
            active: "0".into(),
            size: "3.1GB".into(),
            reclaimable: "3.1GB".into(),
        }]);
        ctx.shared_store
            .insert::<Arc<dyn Builder>>(Arc::new(fake.clone()));
        let t = signed_in(&mut server, &ctx).await;
        // The page answers at once; Docker is asked only by the fragment.
        let page = server.get("/settings/disk").await;
        assert_eq!(page.status_code(), 200, "{}", page.text());
        let page = page.text();
        assert!(!fake.calls().contains(&"disk_usage".to_string()));
        assert!(!page.contains("Build Cache"));
        assert!(page.contains(r#"hx-get="/settings/disk/usage""#), "{page}");
        assert!(page.contains(r#"aria-busy="true""#));
        assert!(page.contains("Reading disk usage"));
        let usage = server.get("/settings/disk/usage").await;
        assert_eq!(usage.status_code(), 200);
        let usage = usage.text();
        assert!(usage.contains("Build Cache"));
        assert!(usage.contains("3.1GB"));
        assert!(!usage.contains("<html"));
        assert!(fake.calls().contains(&"disk_usage".to_string()));

        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("nginx:1.27".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let d = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("running".into()),
            image: Set("roolify/blog:7".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let busy = server
            .post("/settings/disk/clean")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(busy.status_code(), 409);
        assert!(busy.text().contains("A deploy is running"));
        assert!(!fake.calls().iter().any(|c| c.starts_with("clean")));

        let mut done: deployments::ActiveModel = d.into();
        done.status = Set("succeeded".into());
        done.update(&ctx.db).await.unwrap();
        let cleaned = server
            .post("/settings/disk/clean")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .text();
        assert!(cleaned.contains("Removed 1 image"), "{cleaned}");
        assert!(fake
            .calls()
            .contains(&"clean keep=alpine:3.20,nginx:1.27,roolify/blog:7".to_string()));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn developers_and_viewers_cannot_see_or_clean_the_disk() {
    for role in [Role::Developer, Role::Viewer] {
        request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
            let m = Model::create_member(
                &ctx.db,
                &RegisterParams {
                    email: "m@example.com".into(),
                    password: "correct-horse-battery".into(),
                    name: "member".into(),
                },
                role,
            )
            .await
            .unwrap();
            sign_in(&mut server, &ctx, m.pid.to_string()).await.unwrap();
            assert_eq!(server.get("/settings/disk").await.status_code(), 403);
            assert_eq!(server.get("/settings/disk/usage").await.status_code(), 403);
            assert_eq!(server.post("/settings/disk/clean").await.status_code(), 403);
        })
        .await;
    }
}
