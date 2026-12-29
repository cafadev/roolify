//! Settings > Proxy: taking 80/443 from Coolify's proxy, routing what is
//! not moved yet to it, moving domains one by one, and putting it back.
use super::fakes::alone::Alone;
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

/// The route Caddy's last config has for `host`.
fn route_of(proxy: &FakeProxy, host: &str) -> Option<Value> {
    let cfg = proxy.configs().pop()?;
    cfg["apps"]["http"]["servers"]
        .as_object()?
        .values()
        .flat_map(|s| s["routes"].as_array().cloned().unwrap_or_default())
        .find(|r| r["match"][0]["host"][0] == host)
}

/// The dials Caddy's last config sends `host` to.
fn dial_of(proxy: &FakeProxy, host: &str) -> Option<String> {
    route_of(proxy, host).map(|r| {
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
        // The response leaves before Caddy, which carries it, is touched.
        assert!(
            !engine
                .calls()
                .iter()
                .any(|c| c.starts_with("remove roolify-caddy")),
            "{:?}",
            engine.calls()
        );
        let page = server.get("/settings/proxy").await.text();
        assert!(page.contains("Handing over: "), "{page}");
        assert!(page.contains("http-equiv=\"refresh\""), "{page}");
        roolify::proxy::handoff::settle().await;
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
        // Over TLS Caddy would send Host: coolify-proxy:443; Traefik needs
        // the visitor's.
        assert_eq!(
            route_of(&proxy, "shop.example.com").unwrap()["handle"][0]["headers"]["request"]["set"]
                ["Host"],
            json!(["{http.request.host}"])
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
        roolify::proxy::handoff::settle().await;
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
async fn a_failed_recreate_leaves_coolify_serving_and_resumes() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        engine.fail_run("conflict: network coolify");
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        let page = server.get("/settings/proxy").await.text();
        assert!(page.contains("Hand over again to resume"), "{page}");
        // Coolify's proxy is as it was, with its ports.
        assert_eq!(engine.record_of("coolify-proxy").unwrap(), coolify_proxy());
        assert!(engine.container("roolify-caddy").is_none());
        assert!(roolify::proxy::handoff::current(&ctx.db, None)
            .await
            .unwrap()
            .is_some());

        // Docker works again: the same button finishes from the record.
        engine.clear_fail_run();
        let drawer = server.get("/settings/proxy/handoff").await.text();
        assert!(drawer.contains("Finish the handoff"), "{drawer}");
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        assert!(roolify::proxy::handoff::status(&ctx)
            .await
            .unwrap()
            .is_active());
        assert_eq!(engine.container("roolify-caddy").unwrap().ports, [80, 443]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn caddy_gone_after_a_handoff_is_broken_not_active() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        Engine::remove(&engine, "roolify-caddy").await.unwrap();
        let page = server.get("/settings/proxy").await.text();
        assert!(
            page.contains("Caddy is missing or not on the coolify network"),
            "{page}"
        );
        assert!(!roolify::proxy::handoff::status(&ctx)
            .await
            .unwrap()
            .is_active());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_preview_warns_when_no_domain_is_listed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let _ = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        let drawer = server.get("/settings/proxy/handoff").await.text();
        assert!(drawer.contains("No domains are listed"), "{drawer}");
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
        roolify::proxy::handoff::settle().await;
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
async fn a_plain_http_domain_stays_plain_when_roolify_serves_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        use roolify::models::_entities::{apps, deployments};
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        let t = signed_in(&mut server, &ctx).await;
        let (engine, proxy) = fakes(&ctx);
        engine.set_record("coolify-proxy", coolify_proxy());
        // Two live Apps: one behind a TLS-ending tunnel, one not.
        for (slug, domain) in [("old", "old.example.com"), ("shop", "shop.example.com")] {
            let app = apps::ActiveModel {
                slug: Set(slug.into()),
                image: Set("img".into()),
                port: Set(80),
                domain: Set(Some(domain.into())),
                ..Default::default()
            }
            .insert_alone(&ctx.db)
            .await
            .unwrap();
            let d = deployments::ActiveModel {
                app_id: Set(app.id),
                status: Set("succeeded".into()),
                image: Set("img".into()),
                container_name: Set(Some(format!("roolify-{slug}-1"))),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            let mut a: apps::ActiveModel = app.into();
            a.current_deployment_id = Set(Some(d.id));
            a.update(&ctx.db).await.unwrap();
        }
        server
            .post("/settings/proxy/domains")
            .form(&form(
                &t,
                &[("domain", "old.example.com"), ("plain_http", "1")],
            ))
            .await
            .assert_status_see_other();
        server
            .post("/settings/proxy/domains")
            .form(&form(&t, &[("domain", "shop.example.com")]))
            .await
            .assert_status_see_other();
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        for d in ["old.example.com", "shop.example.com"] {
            server
                .post(&format!("/settings/proxy/domains/{d}/serve"))
                .form(&form(&t, &[]))
                .await
                .assert_status_see_other();
        }

        let cfg = proxy.configs().pop().unwrap();
        let servers = &cfg["apps"]["http"]["servers"];
        let hosts = |name: &str| -> Vec<String> {
            servers[name]["routes"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|r| {
                    r["match"][0]["host"][0]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        };
        // Port 80 answers with the App, with no redirect and no certificate.
        assert!(
            hosts("http").contains(&"old.example.com".to_string()),
            "{servers}"
        );
        assert!(
            !hosts("https").contains(&"old.example.com".to_string()),
            "{servers}"
        );
        let skip = servers["http"]["automatic_https"]["skip"].to_string();
        assert!(skip.contains("old.example.com"), "{skip}");
        assert!(
            !cfg["apps"]["tls"].to_string().contains("old.example.com"),
            "{cfg}"
        );
        assert_eq!(
            dial_of(&proxy, "old.example.com").as_deref(),
            Some("roolify-old-1:80")
        );
        // A domain not marked plain keeps HTTPS.
        assert!(
            hosts("https").contains(&"shop.example.com".to_string()),
            "{servers}"
        );
        assert!(!skip.contains("shop.example.com"), "{skip}");

        let page = server.get("/settings/proxy").await.text();
        assert!(page.contains("stays on plain HTTP"), "{page}");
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

/// A managed server whose Docker and Caddy are fakes.
async fn managed(
    ctx: &AppContext,
) -> (
    super::fakes::fake_connector::FakeConnector,
    roolify::models::servers::Model,
) {
    let connector = super::fakes::fake_connector::FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn roolify::servers::Connector>>(Arc::new(connector.clone()));
    let key: roolify::secrets::SecretKey = ctx.shared_store.get().unwrap();
    let s = roolify::models::servers::create(
        &ctx.db,
        &key,
        &roolify::models::servers::NewServer {
            name: "apps".into(),
            host: "198.51.100.9".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nk\n",
        "ssh-ed25519 AAAA",
    )
    .await
    .unwrap();
    (connector, s)
}

#[tokio::test]
#[serial]
async fn check_on_a_coolify_server_starts_caddy_without_ports_and_says_why() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let _ = fakes(&ctx);
        let (connector, s) = managed(&ctx).await;
        connector
            .engine(s.id)
            .set_record("coolify-proxy", coolify_proxy());
        server
            .post(&format!("/settings/servers/{}/check", s.id))
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        let caddy = connector.engine(s.id).container("roolify-caddy").unwrap();
        assert!(caddy.ports.is_empty(), "{:?}", caddy.ports);
        let page = server.get("/settings/servers").await.text();
        assert!(page.contains("Reachable"), "{page}");
        assert!(
            page.contains("Ports 80 and 443 are held by coolify-proxy"),
            "{page}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_managed_server_hands_over_serves_a_domain_and_restores() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (panel, panel_proxy) = fakes(&ctx);
        let (connector, s) = managed(&ctx).await;
        let id = s.id.to_string();
        let remote = connector.engine(s.id);
        let remote_proxy = connector.proxy(s.id);
        remote.set_record("coolify-proxy", coolify_proxy());

        let page = server
            .get(&format!("/settings/proxy?server={id}"))
            .await
            .text();
        assert!(page.contains("on apps"), "{page}");
        assert!(
            page.contains(&format!(
                "href=\"/settings/proxy/handoff?server={id}\" data-drawer"
            )),
            "{page}"
        );
        let drawer = server
            .get(&format!("/settings/proxy/handoff?server={id}"))
            .await
            .text();
        assert!(drawer.contains("traefik:v3.1"), "{drawer}");

        server
            .post("/settings/proxy/domains")
            .form(&form(
                &t,
                &[("domain", "shop.example.com"), ("server", &id)],
            ))
            .await
            .assert_status_see_other();
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[("server", &id)]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;

        // Everything happened on that server's Docker, nothing on the panel's.
        assert!(panel.calls().is_empty(), "{:?}", panel.calls());
        let moved = remote.record_of("coolify-proxy").unwrap();
        let ports = moved["HostConfig"]["PortBindings"].as_object().unwrap();
        assert_eq!(ports.keys().collect::<Vec<_>>(), ["8080/tcp"]);
        let caddy = remote.container("roolify-caddy").unwrap();
        assert_eq!(caddy.ports, [80, 443]);
        assert!(caddy
            .env
            .iter()
            .any(|(k, _)| k == "ROOLIFY_CADDY_BOOTSTRAP"));
        assert!(remote
            .calls()
            .contains(&"connect roolify-caddy coolify ".to_string()));
        // That server's Caddy forwards the domain with the visitor's Host;
        // the panel's does not route it.
        assert_eq!(
            dial_of(&remote_proxy, "shop.example.com").as_deref(),
            Some("coolify-proxy:443")
        );
        assert_eq!(
            route_of(&remote_proxy, "shop.example.com").unwrap()["handle"][0]["headers"]["request"]
                ["set"]["Host"],
            json!(["{http.request.host}"])
        );
        assert_eq!(dial_of(&panel_proxy, "shop.example.com"), None);
        assert!(roolify::proxy::handoff::status_for(&ctx, Some(s.id))
            .await
            .unwrap()
            .is_active());
        assert_eq!(
            roolify::proxy::handoff::status_for(&ctx, None)
                .await
                .unwrap(),
            roolify::proxy::handoff::HandoffStatus::None
        );
        let page = server
            .get(&format!("/settings/proxy?server={id}"))
            .await
            .text();
        assert!(page.contains("Handed over from coolify-proxy"), "{page}");
        // The panel host's page is its own.
        let here = server.get("/settings/proxy").await.text();
        assert!(!here.contains("shop.example.com"), "{here}");

        // Serving needs an App deployed on that server.
        let res = server
            .post("/settings/proxy/domains/shop.example.com/serve")
            .form(&form(&t, &[]))
            .await;
        res.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(res
            .text()
            .contains("No App deployed in Roolify answers on shop.example.com"));

        // A second run on the same server is refused while one runs; done
        // here, so a second handoff is refused as already done.
        let again = server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[("server", &id)]))
            .await;
        again.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);

        server
            .post("/settings/proxy/handoff/restore")
            .form(&form(&t, &[("server", &id)]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        assert_eq!(
            remote.record_of("coolify-proxy").unwrap()["HostConfig"]["PortBindings"],
            coolify_proxy()["HostConfig"]["PortBindings"]
        );
        assert!(remote.container("roolify-caddy").unwrap().ports.is_empty());
        assert_eq!(dial_of(&remote_proxy, "shop.example.com"), None);
        assert!(roolify::proxy::handoff::current(&ctx.db, Some(s.id))
            .await
            .unwrap()
            .is_none());
        assert!(panel.calls().is_empty(), "{:?}", panel.calls());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_server_with_a_handoff_cannot_be_deleted() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let _ = fakes(&ctx);
        let (connector, s) = managed(&ctx).await;
        let id = s.id.to_string();
        let remote = connector.engine(s.id);
        remote.set_record("coolify-proxy", coolify_proxy());
        server
            .post("/settings/proxy/handoff")
            .form(&form(&t, &[("server", &id)]))
            .await
            .assert_status_see_other();
        roolify::proxy::handoff::settle().await;
        let refused = server
            .post(&format!("/settings/servers/{id}/delete"))
            .form(&form(&t, &[]))
            .await;
        refused.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            refused.text().contains("restore its proxy first"),
            "{}",
            refused.text()
        );
        assert!(remote.container("roolify-caddy").is_some());
        assert!(roolify::proxy::handoff::current(&ctx.db, Some(s.id))
            .await
            .unwrap()
            .is_some());
    })
    .await;
}
