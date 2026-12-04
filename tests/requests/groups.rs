//! The App page: Deploy all, components, App env vars.
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, deployments, group_deployments},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn deploy_all_queues_every_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let shop = apps::ActiveModel {
            slug: Set("shop".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set("shop-w".into()),
            name: Set(Some("w".into())),
            image: Set("img:w".into()),
            port: Set(0),
            role: Set("worker".into()),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        server
            .post("/groups/shop/deploy")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let g = group_deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(g.len(), 1);
        let rows = deployments::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|d| d.group_deployment_id == Some(g[0].id)));
        assert_eq!(
            server
                .post("/groups/nope/deploy")
                .form(&[("authenticity_token", t.as_str())])
                .await
                .status_code(),
            404
        );
    })
    .await;
}
