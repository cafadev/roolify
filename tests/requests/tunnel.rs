//! The Cloudflare Tunnel card: an Admin turns a public component's tunnel
//! on and off; `cloudflared` and Caddy follow.
use super::fakes::alone::Alone;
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

const NAME: &str = "roolify_tunnel_shop";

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
    .insert_alone(&ctx.db)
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
        // Caddy is on the tunnel's network, even when it was created
        // before the network existed.
        let calls = engine.calls();
        assert!(calls.contains(&"ensure_network roolify-tunnel".to_string()));
        assert!(calls.contains(&"connect roolify-caddy roolify-tunnel ".to_string()));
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
        assert!(html.contains("Cloudflare Tunnel"), "the state is shown");
        assert!(!html.contains("name=\"token\""), "the controls are not");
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

async fn tunnel_on(server: &axum_test::TestServer, t: &str, engine: &FakeEngine) {
    save(server, t, &token("one"))
        .await
        .assert_status_see_other();
    assert!(engine.container(NAME).is_some());
}

fn running_token(engine: &FakeEngine) -> Option<String> {
    engine.container(NAME).map(|c| c.env[0].1.clone())
}

#[tokio::test]
#[serial]
async fn a_failed_pull_keeps_the_running_tunnel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        tunnel_on(&server, &t, &engine).await;
        engine.prune_image(roolify::tunnel::IMAGE);
        engine.fail_pull("registry down");
        let res = save(&server, &t, &token("two")).await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(running_token(&engine), Some(token("one")));
        let sealed = shop(&ctx).await.tunnel_token.unwrap();
        assert_eq!(key(&ctx).open(&sealed).unwrap(), token("one"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_failed_start_keeps_the_domain_private_and_the_card_says_so() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        tunnel_on(&server, &t, &engine).await;
        engine.fail_run("no space left on device");
        let res = save(&server, &t, &token("two")).await;
        assert_eq!(res.status_code(), 422);
        // The old token stays: turning the tunnel off on a failure would
        // put the domain back on the public ports.
        let sealed = shop(&ctx).await.tunnel_token.unwrap();
        assert_eq!(key(&ctx).open(&sealed).unwrap(), token("one"));
        assert_eq!(hosts(&proxy, "tunnel"), ["shop.example.com"]);
        let page = server.get("/apps/shop/settings").await.text();
        assert!(page.contains("cloudflared is not running"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn published_ports_and_a_tunnel_exclude_each_other() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        let edit = |advanced: &'static str| {
            vec![
                ("authenticity_token", t.clone()),
                ("slug", "shop".to_string()),
                ("image", "img".to_string()),
                ("port", "80".to_string()),
                ("domain", "shop.example.com".to_string()),
                ("advanced", advanced.to_string()),
            ]
        };
        server
            .post("/apps/shop/settings")
            .form(&edit("ports: ['8080:80']"))
            .await
            .assert_status_see_other();
        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("go around the tunnel"));
        assert!(engine.container(NAME).is_none());

        server
            .post("/apps/shop/settings")
            .form(&edit(""))
            .await
            .assert_status_see_other();
        tunnel_on(&server, &t, &engine).await;
        let res = server
            .post("/apps/shop/settings")
            .form(&edit("ports: ['8080:80']"))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("go around the tunnel"));
        assert_eq!(shop(&ctx).await.advanced, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_preview_cannot_have_a_tunnel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        use roolify::models::_entities::app_groups;
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        let group = |slug: &str, preview_of: Option<i64>| app_groups::ActiveModel {
            project_id: Set(roolify::models::projects::DEFAULT_ID),
            name: Set(slug.into()),
            slug: Set(slug.into()),
            previews: Set(false),
            preview_of: Set(preview_of),
            preview_number: Set(preview_of.map(|_| 5)),
            preview_closing: Set(false),
            ..Default::default()
        };
        let web = group("web", None).insert(&ctx.db).await.unwrap();
        let pr = group("web-pr-5", Some(web.id))
            .insert(&ctx.db)
            .await
            .unwrap();
        let mut a: apps::ActiveModel = shop(&ctx).await.into();
        a.group_id = Set(Some(pr.id));
        a.update(&ctx.db).await.unwrap();
        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("A preview cannot have a tunnel"));
        assert!(engine.container(NAME).is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_tunnel_that_cannot_be_removed_keeps_the_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        tunnel_on(&server, &t, &engine).await;
        engine.fail_remove("daemon busy");
        let res = server
            .post("/apps/shop/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(res.status_code().is_server_error());
        // Nothing is left holding the token with no row pointing at it.
        assert!(shop(&ctx).await.tunnel_token.is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_card_warns_when_cloudflared_keeps_restarting() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        tunnel_on(&server, &t, &engine).await;
        let page = server.get("/apps/shop/settings").await.text();
        assert!(page.contains("reached only through Cloudflare"));
        assert!(!page.contains("has restarted"));
        // A revoked or mistyped token: cloudflared exits and Docker
        // restarts it, so it shows as running.
        engine.set_restarts(NAME, 4);
        let page = server.get("/apps/shop/settings").await.text();
        assert!(!page.contains("reached only through Cloudflare"));
        assert!(page.contains("cloudflared has restarted 4 times"), "{page}");
        assert!(page.contains("docker logs roolify_tunnel_shop"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_card_says_a_tunnel_without_a_domain_routes_nothing() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        tunnel_on(&server, &t, &engine).await;
        let mut a: apps::ActiveModel = shop(&ctx).await.into();
        a.domain = Set(None);
        a.update(&ctx.db).await.unwrap();
        let page = server.get("/apps/shop/settings").await.text();
        assert!(
            page.contains("No route: set a domain, or turn the tunnel off."),
            "{page}"
        );
        assert!(!page.contains("reached only through Cloudflare"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_on_a_remote_server_cannot_have_a_tunnel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        use roolify::models::_entities::{app_groups, servers};
        let (engine, proxy) = live_shop(&ctx, Some("shop.example.com")).await;
        let t = signed_in(&mut server, &ctx).await;
        let remote = servers::ActiveModel {
            name: Set("edge".into()),
            host: Set("203.0.113.9".into()),
            port: Set(22),
            user: Set("root".into()),
            ssh_key: Set(vec![1, 2, 3]),
            ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
            status: Set("ok".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let g = app_groups::ActiveModel {
            project_id: Set(roolify::models::projects::DEFAULT_ID),
            name: Set("shop".into()),
            slug: Set("shop-app".into()),
            previews: Set(false),
            preview_closing: Set(false),
            server_id: Set(Some(remote.id)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let mut a: apps::ActiveModel = shop(&ctx).await.into();
        a.group_id = Set(Some(g.id));
        a.update(&ctx.db).await.unwrap();
        let configs = proxy.configs().len();

        let res = save(&server, &t, &token("one")).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("tunnels run on the panel host only"));
        // Nothing changes: no container, no token, no new Caddy config.
        assert!(engine.container(NAME).is_none());
        assert!(!engine.calls().iter().any(|c| c.contains(NAME)));
        assert!(shop(&ctx).await.tunnel_token.is_none());
        assert_eq!(proxy.configs().len(), configs);
    })
    .await;
}
