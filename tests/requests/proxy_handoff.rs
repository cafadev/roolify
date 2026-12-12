//! Settings > Proxy: taking 80/443 from Coolify's proxy, routing what is
//! not moved yet to it, moving domains one by one, and putting it back.
use std::sync::Arc;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{app::App, engine::Engine, proxy::Proxy};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    fakes::{fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

fn coolify_proxy() -> Value {
    json!({
        "Image": "traefik:v3.1",
        "Labels": {"com.docker.compose.project": "coolify-proxy"},
        "HostConfig": {
            "RestartPolicy": {"Name": "unless-stopped"},
            "PortBindings": {
                "80/tcp": [{"HostIp": "", "HostPort": "80"}],
                "443/tcp": [{"HostIp": "", "HostPort": "443"}],
                "443/udp": [{"HostIp": "", "HostPort": "443"}],
                "8080/tcp": [{"HostIp": "", "HostPort": "8080"}],
            },
        },
        "NetworkingConfig": {"EndpointsConfig": {"coolify": {"Aliases": ["coolify-proxy"]}}},
    })
}

fn fakes(ctx: &AppContext) -> (FakeEngine, FakeProxy) {
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    (engine, proxy)
}

fn form<'a>(token: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", token)];
    f.extend_from_slice(fields);
    f
}

/// The dials Caddy's last config sends `host` to.
fn dial_of(proxy: &FakeProxy, host: &str) -> Option<String> {
    let cfg = proxy.configs().pop()?;
    cfg["apps"]["http"]["servers"]
        .as_object()?
        .values()
        .flat_map(|s| s["routes"].as_array().cloned().unwrap_or_default())
        .find(|r| r["match"][0]["host"][0] == host)
        .map(|r| {
            r["handle"][0]["upstreams"][0]["dial"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
}

#[tokio::test]
#[serial]
async fn an_admin_hands_over_moves_a_domain_and_restores() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, proxy) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());

        let page = server.get("/settings/proxy").await.text();
        assert!(
            page.contains("href=\"/settings/proxy/handoff\" data-drawer"),
            "{page}"
        );
        let preview = server.get("/settings/proxy/handoff").await.text();
        assert!(
            preview.contains("traefik:v3.1") && preview.contains("80 -&gt; 80/tcp"),
            "{preview}"
        );
        // A preview changes nothing.
        assert!(engine.calls().is_empty(), "{:?}", engine.calls());

        server
            .post("/settings/proxy/domains")
            .form(&form(&t, &[("domain", "Shop.Example.com")]))
            .await
            .assert_status_see_other();
        // Before the handoff Coolify answers directly: Caddy routes nothing.
        assert_eq!(dial_of(&proxy, "shop.example.com"), None);

        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        let moved = engine.record_of("coolify-proxy").unwrap();
        let ports = moved["HostConfig"]["PortBindings"].as_object().unwrap();
        assert_eq!(ports.keys().collect::<Vec<_>>(), ["8080/tcp"]);
        assert_eq!(
            moved["HostConfig"]["RestartPolicy"],
            json!({"Name": "unless-stopped"})
        );
        assert_eq!(engine.container("roolify-caddy").unwrap().ports, [80, 443]);
        let calls = engine.calls();
        let at = |c: &str| calls.iter().position(|x| x.starts_with(c)).unwrap();
        // Coolify lets go of the ports before Caddy takes them.
        assert!(
            at("recreate coolify-proxy") < at("run roolify-caddy"),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"connect roolify-caddy coolify ".to_string()),
            "{calls:?}"
        );
        assert_eq!(
            dial_of(&proxy, "shop.example.com").as_deref(),
            Some("coolify-proxy:443")
        );
        assert!(roolify::proxy::handoff::status(&ctx)
            .await
            .unwrap()
            .is_active());

        // No Roolify App answers yet: refused, nothing changes.
        let res = server
            .post("/settings/proxy/domains/shop.example.com/serve")
            .form(&form(&t, &[]))
            .await;
        res.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(res
            .text()
            .contains("No App deployed in Roolify answers on shop.example.com"));
        assert_eq!(
            dial_of(&proxy, "shop.example.com").as_deref(),
            Some("coolify-proxy:443")
        );

        // A Coolify update re-creates its proxy with the ports: warned.
        engine.set_record("coolify-proxy", coolify_proxy());
        let page = server.get("/settings/proxy").await.text();
        assert!(page.contains("publishes ports 80/443 again"), "{page}");

        server
            .post("/settings/proxy/handoff/restore")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        assert_eq!(engine.record_of("coolify-proxy").unwrap(), coolify_proxy());
        assert!(engine.container("roolify-caddy").unwrap().ports.is_empty());
        assert_eq!(dial_of(&proxy, "shop.example.com"), None);
        assert_eq!(
            roolify::proxy::handoff::status(&ctx).await.unwrap(),
            roolify::proxy::handoff::HandoffStatus::None
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_failed_recreate_leaves_coolify_serving_and_restore_ready() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        engine.fail_run("conflict: network coolify");
        let res = server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await;
        res.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            res.text().contains("Restore puts the proxy back"),
            "{}",
            res.text()
        );
        // Coolify's proxy is as it was, with its ports.
        assert_eq!(engine.record_of("coolify-proxy").unwrap(), coolify_proxy());
        assert!(engine.container("roolify-caddy").is_none());
        assert!(roolify::proxy::handoff::current(&ctx.db)
            .await
            .unwrap()
            .is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_plain_http_domain_goes_to_coolifys_http_side() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, proxy) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        server
            .post("/settings/proxy/domains")
            .form(&form(
                &t,
                &[("domain", "old.example.com"), ("plain_http", "1")],
            ))
            .await
            .assert_status_see_other();
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        assert_eq!(
            dial_of(&proxy, "old.example.com").as_deref(),
            Some("coolify-proxy:80")
        );
        let cfg = proxy.configs().pop().unwrap();
        let skip = cfg["apps"]["http"]["servers"]["http"]["automatic_https"]["skip"].to_string();
        assert!(skip.contains("old.example.com"), "{skip}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_server_without_coolify_has_nothing_to_hand_over() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        let page = server.get("/settings/proxy").await.text();
        assert!(
            page.contains("No other proxy on this server holds them."),
            "{page}"
        );
        let res = server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await;
        res.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(res.text().contains("nothing to hand over"));
        assert!(engine.calls().is_empty(), "{:?}", engine.calls());
    })
    .await;
}
