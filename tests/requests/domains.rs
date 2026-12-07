//! More domains and path routing per component, and a server's base
//! domain: each reaches Caddy, and no two Apps answer on one name.
use std::sync::Arc;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{app_groups, apps, deployments},
        servers,
    },
    proxy::Proxy,
    secrets::SecretKey,
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    fakes::{fake_connector::FakeConnector, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

/// `shop` on shop.example.com, live, with a recording proxy.
async fn live_shop(ctx: &AppContext) -> (FakeProxy, apps::Model) {
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        domain: Set(Some("shop.example.com".into())),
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
    (proxy, a.update(&ctx.db).await.unwrap())
}

/// The routes Caddy got last on port 443.
fn https(proxy: &FakeProxy) -> Vec<Value> {
    let cfg = proxy.configs().pop().expect("a config");
    cfg["apps"]["http"]["servers"]["https"]["routes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The page text with the entities the templates escape turned back.
fn plain(html: &str) -> String {
    html.replace("&#x2F;", "/")
        .replace("&#47;", "/")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
}

fn form<'a>(token: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", token)];
    f.extend_from_slice(fields);
    f
}

#[tokio::test]
#[serial]
async fn more_domains_route_paths_and_stay_within_one_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (proxy, _) = live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/apps/shop/settings").await.text();
        assert!(
            page.contains("name=\"domains\""),
            "the field is on the form"
        );

        let edit = |domains: &'static str| {
            [
                ("image", "img"),
                ("port", "80"),
                ("domain", "shop.example.com"),
                ("domains", domains),
            ]
        };
        server
            .post("/apps/shop/settings")
            .form(&form(&t, &edit("example.com/shop/\nshop.example.org\n")))
            .await
            .assert_status_see_other();
        let routes = https(&proxy);
        let shop_path = routes
            .iter()
            .find(|r| r["match"][0]["host"] == json!(["example.com"]))
            .expect("a route for the path");
        assert_eq!(shop_path["match"][0]["path"], json!(["/shop", "/shop/*"]));
        assert_eq!(
            shop_path["handle"][0]["upstreams"][0]["dial"],
            "roolify-shop-1:80"
        );
        assert!(routes
            .iter()
            .any(|r| r["match"][0]["host"] == json!(["shop.example.org"])));

        let new = |fields: &[(&'static str, &'static str)]| {
            let mut f = vec![("source", "image"), ("image", "img"), ("port", "80")];
            f.extend_from_slice(fields);
            f
        };
        // Another App never takes a name of shop's, a path of its host included.
        for (field, value, why) in [
            (
                "domain",
                "shop.example.org",
                "shop.example.org is already used by shop.",
            ),
            (
                "domains",
                "example.com/shop",
                "example.com/shop is already used by shop.",
            ),
            (
                "domains",
                "example.com/blog",
                "example.com/blog is already used by shop.",
            ),
            (
                "domains",
                "a.example.net\na.example.net",
                "a.example.net is listed twice.",
            ),
            ("domains", "example.net/", "example.net is listed"),
        ] {
            let res = server
                .post("/apps")
                .form(&form(&t, &new(&[("slug", "blog"), (field, value)])))
                .await;
            if value == "example.net/" {
                // A trailing slash is the host itself: that one is free.
                res.assert_status_see_other();
                continue;
            }
            assert_eq!(res.status_code(), 422, "{value}");
            let text = plain(&res.text());
            assert!(text.contains(why), "{value}: {why}\n{text}");
        }
        // A component of shop's App takes another path of the same host,
        // never one shop has.
        server
            .post("/apps")
            .form(&form(
                &t,
                &new(&[
                    ("group", "shop"),
                    ("name", "api"),
                    ("domains", "example.com/api"),
                ]),
            ))
            .await
            .assert_status_see_other();
        let res = server
            .post("/apps")
            .form(&form(
                &t,
                &new(&[
                    ("group", "shop"),
                    ("name", "api2"),
                    ("domains", "example.com/shop"),
                ]),
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("example.com/shop is already used by shop."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_servers_base_domain_names_its_apps_and_is_kept_for_them() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = FakeConnector::default();
        ctx.shared_store
            .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        let mk = |name: &'static str| servers::ActiveModel {
            name: Set(name.into()),
            host: Set(format!("203.0.113.{}", name.len())),
            port: Set(22),
            user: Set("root".into()),
            ssh_key: Set(key.seal("PRIVATE KEY")),
            ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
            status: Set("ok".into()),
            ..Default::default()
        };
        let edge = mk("edge").insert(&ctx.db).await.unwrap();
        let other = mk("edge-two").insert(&ctx.db).await.unwrap();
        let (_, shop) = live_shop(&ctx).await;
        let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(shop.group_id.unwrap())
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        g.server_id = Set(Some(edge.id));
        g.update(&ctx.db).await.unwrap();
        let t = signed_in(&mut server, &ctx).await;

        let page = server.get("/settings/servers").await.text();
        assert!(page.contains(&format!(
            "href=\"/settings/servers/{}/domain\" data-drawer",
            edge.id
        )));
        server
            .post(&format!("/settings/servers/{}/domain", edge.id))
            .form(&form(&t, &[("base_domain", "*.Apps.example.com")]))
            .await
            .assert_status_see_other();
        let edge = servers::Entity::find_by_id(edge.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edge.base_domain.as_deref(), Some("apps.example.com"));
        // shop has a domain of its own; it answers on its base name too.
        assert!(https(&connector.proxy(edge.id))
            .iter()
            .any(|r| r["match"][0]["host"] == json!(["shop.apps.example.com"])));

        // Names one label under it are kept for the components there.
        let res = server
            .post("/apps")
            .form(&form(
                &t,
                &[
                    ("slug", "blog"),
                    ("image", "img"),
                    ("port", "80"),
                    ("domain", "blog.apps.example.com"),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("blog.apps.example.com is under the base domain apps.example.com."));

        // One server per base domain, and none over a name already in use.
        let base = |id: i64, b: &'static str| {
            server
                .post(&format!("/settings/servers/{id}/domain"))
                .form(&form(&t, &[("base_domain", b)]))
        };
        let res = base(other.id, "apps.example.com").await;
        assert_eq!(res.status_code(), 422);
        let text = plain(&res.text());
        assert!(
            text.contains("apps.example.com is already another server's base domain."),
            "{text}"
        );
        let res = base(other.id, "example.com").await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("shop.example.com is under example.com and used by shop"));

        // Without a domain of its own, the base name is its address.
        let settings = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap();
        let mut row: apps::ActiveModel = shop.into();
        row.domain = Set(None);
        let shop = row.update(&ctx.db).await.unwrap();
        assert_eq!(
            roolify::controllers::projects::address(&shop, &settings, Some(&edge)),
            Some("https://shop.apps.example.com".into())
        );
        // Empty turns it off.
        base(edge.id, "").await.assert_status_see_other();
        assert!(!https(&connector.proxy(edge.id))
            .iter()
            .any(|r| r["match"][0]["host"] == json!(["shop.apps.example.com"])));
    })
    .await;
}
