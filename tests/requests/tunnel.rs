//! The Cloudflare Tunnel card: an Admin turns a public component's tunnel
//! on and off; `cloudflared` and Caddy follow.
use std::{collections::BTreeMap, sync::Arc};

use base64::Engine as _;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{apps, deployments},
        users::{Model as User, RegisterParams, Role},
    },
    proxy::Proxy,
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

use super::{
    fakes::{fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

const NAME: &str = "roolify-tunnel-shop";

fn token(tunnel: &str) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(format!(r#"{{"a":"acc","t":"{tunnel}","s":"c2VjcmV0"}}"#))
}

/// `shop`, live, public, on `domain`, with a recording engine and proxy.
async fn live_shop(ctx: &AppContext, domain: Option<&str>) -> (FakeEngine, FakeProxy) {
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        domain: Set(domain.map(Into::into)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(shop.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some("roolify-shop-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = shop.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    (engine, proxy)
}

async fn shop(ctx: &AppContext) -> apps::Model {
    roolify::models::apps::Model::find_by_slug(&ctx.db, "shop")
        .await
        .unwrap()
        .unwrap()
}

fn key(ctx: &AppContext) -> SecretKey {
    ctx.shared_store.get::<SecretKey>().unwrap()
}

/// The hosts of the last config's `server` (http, https or tunnel).
fn hosts(proxy: &FakeProxy, server: &str) -> Vec<String> {
    let cfg = proxy.configs().pop().expect("a config");
    cfg["apps"]["http"]["servers"][server]["routes"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|r| r["match"][0]["host"][0].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

async fn save(server: &axum_test::TestServer, t: &str, token: &str) -> axum_test::TestResponse {
    server
        .post("/apps/shop/tunnel")
        .form(&[("authenticity_token", t), ("token", token)])
        .await
}

#[tokio::test]
#[serial]
async fn an_admin_turns_the_tunnel_on_and_the_domain_moves_to_the_tunnel_port() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/apps/shop/settings").await.text();
        assert!(page.contains("Cloudflare Tunnel"));
        assert!(
            page.contains("http://roolify-caddy:8080"),
            "the service to enter"
        );

        let one = token("one");
        let res = save(&server, &t, &format!("cloudflared service install {one}")).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/shop/settings#tunnel");

        let c = engine.container(NAME).expect("cloudflared runs");
        assert_eq!(c.env, vec![("TUNNEL_TOKEN".to_string(), one.clone())]);
        // Sealed at rest, never shown back.
        let sealed = shop(&ctx).await.tunnel_token.expect("saved");
        assert_eq!(key(&ctx).open(&sealed).unwrap(), one);
        assert!(!String::from_utf8_lossy(&sealed).contains(&one));
        let page = server.get("/apps/shop/settings").await.text();
        assert!(!page.contains(&one));
        assert!(page.contains("On."));

        assert_eq!(hosts(&proxy, "tunnel"), ["shop.example.com"]);
        assert!(!hosts(&proxy, "https").contains(&"shop.example.com".to_string()));
        assert!(!hosts(&proxy, "http").contains(&"shop.example.com".to_string()));

        // A new token replaces the container.
        let two = token("two");
        save(&server, &t, &two).await.assert_status_see_other();
        assert_eq!(
            engine.container(NAME).unwrap().env,
            vec![("TUNNEL_TOKEN".to_string(), two)]
        );

        // A redeploy's cleanup leaves it alone: it is not one of the App's.
        assert!(!engine
            .containers_for_app("shop")
            .await
            .unwrap()
            .contains(&NAME.to_string()));

        // Empty turns it off.
        save(&server, &t, "").await.assert_status_see_other();
        assert!(engine.container(NAME).is_none());
        assert!(shop(&ctx).await.tunnel_token.is_none());
        assert_eq!(hosts(&proxy, "https"), ["shop.example.com"]);
        assert!(hosts(&proxy, "tunnel").is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_cannot_change_the_tunnel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let dev = User::create_member(
            &ctx.db,
            &RegisterParams {
                email: "dev@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "dev".into(),
            },
            Role::Developer,
        )
        .await
        .unwrap();
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        let html = server.get("/apps/shop/settings").await.text();
        assert!(html.contains("Only an Admin can change it."));
        let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
        let t = html[start..].split('"').next().unwrap().to_string();
        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 403);
        assert!(engine.container(NAME).is_none());
        assert!(shop(&ctx).await.tunnel_token.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_bad_token_or_a_missing_domain_is_refused_on_the_card() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, None).await;
        let t = signed_in(&mut server, &ctx).await;
        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Set a domain first"));

        let mut a: apps::ActiveModel = shop(&ctx).await.into();
        a.domain = Set(Some("shop.example.com".into()));
        a.update(&ctx.db).await.unwrap();
        let res = save(&server, &t, "hunter2").await;
        assert_eq!(res.status_code(), 422);
        let html = res.text();
        assert!(html.contains("Paste the tunnel token from Cloudflare"));
        assert!(!html.contains("hunter2"), "what was typed is not echoed");
        assert!(engine.container(NAME).is_none());
        assert!(shop(&ctx).await.tunnel_token.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_docker_failure_saves_nothing() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        engine.fail_run("no space left on device");
        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Docker could not change the tunnel"));
        assert!(shop(&ctx).await.tunnel_token.is_none());
        assert!(proxy.configs().is_empty(), "Caddy keeps its routes");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_the_component_removes_its_tunnel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        save(&server, &t, &token("one"))
            .await
            .assert_status_see_other();
        engine.add(ContainerSpec {
            name: "roolify-shop-1".into(),
            labels: BTreeMap::from([("roolify.app".into(), "shop".into())]),
            ..ContainerSpec::default()
        });
        server
            .post("/apps/shop/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert!(engine.container(NAME).is_none());
        assert!(engine.container("roolify-shop-1").is_none());
    })
    .await;
}
