//! API tokens and the JSON API: list apps, deploy, read a deploy.
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{api_tokens, apps, deployments},
        deployment_logs,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::support::{config, signed_in};

/// Create a token through the Settings page and return it.
async fn token(server: &axum_test::TestServer, t: &str, name: &str) -> String {
    let res = server
        .post("/settings/api/tokens")
        .form(&[("authenticity_token", t), ("name", name)])
        .await;
    res.assert_status_ok();
    assert_eq!(res.header("cache-control"), "no-store");
    let html = res.text();
    let start = html.find("rlf_").expect("token shown once");
    html[start..]
        .split(['<', '"', ' '])
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
#[serial]
async fn a_token_drives_the_api_until_it_is_revoked() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "ci").await;
        assert!(tok.len() > 40, "{tok}");

        // The database keeps a hash, and the page never shows the token again.
        let rows = api_tokens::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].token_hash, tok);
        assert!(!server.get("/settings/api").await.text().contains(&tok));

        // The API ignores the admin session: no token, no access.
        let anon = server.get("/api/apps").await;
        assert_eq!(anon.status_code(), 401);
        let bad = server
            .get("/api/apps")
            .authorization_bearer("rlf_nope")
            .await;
        assert_eq!(bad.status_code(), 401);

        let list = server.get("/api/apps").authorization_bearer(&tok).await;
        list.assert_status_ok();
        let body: serde_json::Value = list.json();
        assert_eq!(body["apps"][0]["slug"], "blog");

        let queued = server
            .post("/api/apps/blog/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(queued.status_code(), 202);
        let id = queued.json::<serde_json::Value>()["deployment"]["id"]
            .as_i64()
            .unwrap();
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d.app_id, app.id);
        deployment_logs::append(&ctx.db, id, "pulling img:1")
            .await
            .unwrap();

        let read = server
            .get(&format!("/api/deployments/{id}"))
            .authorization_bearer(&tok)
            .await;
        read.assert_status_ok();
        let d: serde_json::Value = read.json();
        assert_eq!(d["deployment"]["app"], "blog");
        assert_eq!(d["deployment"]["status"], "queued");
        assert_eq!(d["logs"][0], "pulling img:1");
        assert_eq!(
            server
                .post("/api/apps/nope/deploy")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            404
        );
        let used = api_tokens::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(used.last_used_at.is_some());

        // Revoke it from the page: the next call is refused.
        server
            .post(&format!("/settings/api/tokens/{}/delete", used.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert_eq!(
            server
                .get("/api/apps")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            401
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_slug_deploys_every_component() {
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
        // The component slug and the App slug are the same here; give the
        // App a slug of its own to reach the App path.
        let mut g: roolify::models::_entities::app_groups::ActiveModel =
            roolify::models::_entities::app_groups::Entity::find_by_id(shop.group_id.unwrap())
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
                .into();
        g.slug = Set("store".into());
        g.update(&ctx.db).await.unwrap();
        let tok = token(&server, &t, "ci").await;

        let res = server
            .post("/api/apps/store/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(res.status_code(), 202);
        let body: serde_json::Value = res.json();
        assert!(body["app_deployment"]["id"].as_i64().is_some(), "{body}");
        assert_eq!(
            body["app_deployment"]["deployments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let all = server
            .post("/api/apps/shop-w/deploy?all=true")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(all.status_code(), 202);
        assert_eq!(
            all.json::<serde_json::Value>()["app_deployment"]["deployments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // A component slug keeps today's answer.
        let one = server
            .post("/api/apps/shop-w/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(one.status_code(), 202);
        assert!(one.json::<serde_json::Value>()["deployment"]["id"]
            .as_i64()
            .is_some());
    })
    .await;
}
