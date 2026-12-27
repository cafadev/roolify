//! The Routing card: redirects, basic auth and uploaded certificates reach
//! Caddy when saved.
use super::fakes::alone::Alone;
use loco_rs::{app::AppContext, testing::prelude::*};
use std::sync::Arc;

use roolify::{
    app::App,
    models::_entities::{apps, deployments},
    proxy::Proxy,
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    fakes::fake_proxy::FakeProxy,
    support::{config, signed_in},
};

const CERT: &str = include_str!("../support/tls/cert.pem");
const KEY: &str = include_str!("../support/tls/key.pem");
const OTHER_KEY: &str = include_str!("../support/tls/other-key.pem");

/// `shop` on shop.example.com, live, with a recording proxy.
async fn live_shop(ctx: &AppContext) -> FakeProxy {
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
    proxy
}

async fn shop(ctx: &AppContext) -> apps::Model {
    roolify::models::apps::Model::find_by_slug(&ctx.db, "shop")
        .await
        .unwrap()
        .unwrap()
}

/// The HTTPS route Caddy got last for `host`.
fn route(proxy: &FakeProxy, host: &str) -> Value {
    let cfg = proxy.configs().pop().expect("a config");
    cfg["apps"]["http"]["servers"]["https"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["match"][0]["host"][0] == host)
        .cloned()
        .unwrap_or(Value::Null)
}

fn form<'a>(token: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", token)];
    f.extend_from_slice(fields);
    f
}

#[tokio::test]
#[serial]
async fn www_redirects_to_the_apex_when_saved() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let proxy = live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        // The Routing card opens its form in the drawer, a page of its own.
        let settings = server.get("/apps/shop/settings").await.text();
        assert!(settings.contains("href=\"/apps/shop/routing\" data-drawer"));
        let page = server.get("/apps/shop/routing").await.text();
        assert!(page.contains("www to apex"), "the form offers the modes");

        let res = server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("redirect", "www_to_apex")]))
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/shop/settings#routing");
        assert_eq!(
            route(&proxy, "www.shop.example.com")["handle"][0]["headers"]["Location"],
            json!(["https://shop.example.com{http.request.uri}"])
        );
        assert_eq!(
            route(&proxy, "shop.example.com")["handle"][0]["handler"],
            "reverse_proxy"
        );

        // The other name is taken: no app can use it as its domain.
        super::support::app(&ctx, "blog").await;
        let res = server
            .post("/apps")
            .form(&form(
                &t,
                &[
                    ("group", "blog"),
                    ("name", "web"),
                    ("image", "img"),
                    ("port", "80"),
                    ("domain", "www.shop.example.com"),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("www.shop.example.com redirects to shop."));

        // apex to www needs the www name as the domain.
        let res = server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("redirect", "apex_to_www")]))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Set the domain to the www name"));

        // None takes the other name away.
        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("redirect", "")]))
            .await
            .assert_status_see_other();
        assert_eq!(route(&proxy, "www.shop.example.com"), Value::Null);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn basic_auth_is_hashed_and_turns_off() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let proxy = live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;

        let res = server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("auth_user", "staff")]))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Set a password."));

        server
            .post("/apps/shop/routing")
            .form(&form(
                &t,
                &[("auth_user", "staff"), ("auth_password", "open sesame")],
            ))
            .await
            .assert_status_see_other();
        let hash = shop(&ctx).await.basic_auth_hash.unwrap();
        assert!(bcrypt::verify("open sesame", &hash).unwrap());
        let auth = &route(&proxy, "shop.example.com")["handle"][0];
        assert_eq!(auth["handler"], "authentication");
        assert_eq!(
            auth["providers"]["http_basic"]["accounts"][0],
            json!({"username": "staff", "password": hash})
        );
        // Never shown again, not even hashed.
        let page = server.get("/apps/shop/routing").await.text();
        assert!(!page.contains("open sesame") && !page.contains(&hash));
        assert!(page.contains("value=\"staff\""));

        // An empty password keeps the current one.
        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("auth_user", "staff")]))
            .await
            .assert_status_see_other();
        assert_eq!(shop(&ctx).await.basic_auth_hash.as_deref(), Some(&*hash));

        // An empty user removes the prompt from the next routes.
        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("auth_user", "")]))
            .await
            .assert_status_see_other();
        let cfg = proxy.configs().pop().unwrap().to_string();
        assert!(!cfg.contains("authentication"), "{cfg}");
        assert_eq!(shop(&ctx).await.basic_auth_hash, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_uploaded_certificate_is_checked_sealed_and_loaded() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let proxy = live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;

        let res = server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("tls_cert", CERT), ("tls_key", OTHER_KEY)]))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("The private key does not match the certificate."));
        assert_eq!(shop(&ctx).await.tls_cert, None);

        // A certificate for another name is refused.
        let res = server
            .post("/apps/shop/routing")
            .form(&form(
                &t,
                &[
                    ("tls_cert", include_str!("../support/tls/other-cert.pem")),
                    ("tls_key", OTHER_KEY),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("The certificate does not name shop.example.com."));
        // It must name the redirect's other name too.
        let res = server
            .post("/apps/shop/routing")
            .form(&form(
                &t,
                &[
                    ("redirect", "www_to_apex"),
                    ("tls_cert", include_str!("../support/tls/cn-only-cert.pem")),
                    ("tls_key", OTHER_KEY),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("The certificate does not name www.shop.example.com."));

        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("tls_cert", CERT), ("tls_key", KEY)]))
            .await
            .assert_status_see_other();
        let row = shop(&ctx).await;
        let sealed = row.tls_key.clone().unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("PRIVATE KEY"));
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        assert_eq!(key.open(&sealed).unwrap(), KEY.trim());
        assert_eq!(row.tls_not_after, Some(2_111_791_760));
        assert_eq!(row.tls_cert.as_deref(), Some(CERT.trim()));
        let cfg = proxy.configs().pop().unwrap();
        assert_eq!(
            cfg["apps"]["tls"]["certificates"]["load_pem"][0]["key"],
            KEY.trim()
        );
        let page = server.get("/apps/shop/routing").await.text();
        assert!(!page.contains("PRIVATE KEY"));
        assert!(page.contains("Expires 2036-12-02."));

        // A renewal with the same key needs only the certificate.
        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("tls_cert", CERT)]))
            .await
            .assert_status_see_other();
        assert!(shop(&ctx).await.tls_key.is_some());

        // An empty certificate goes back to Let's Encrypt.
        server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("tls_cert", "")]))
            .await
            .assert_status_see_other();
        let row = shop(&ctx).await;
        assert_eq!((row.tls_cert, row.tls_key), (None, None));
        assert!(proxy.configs().pop().unwrap()["apps"].get("tls").is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_domain_change_keeps_the_redirect_off_other_apps() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let proxy = live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        super::support::app(&ctx, "blog").await;
        server
            .post("/apps")
            .form(&form(
                &t,
                &[
                    ("group", "blog"),
                    ("name", "web"),
                    ("image", "img"),
                    ("port", "80"),
                    ("domain", "www.blog.example.com"),
                ],
            ))
            .await
            .assert_status_see_other();
        server
            .post("/apps/shop/routing")
            .form(&form(
                &t,
                &[
                    ("redirect", "www_to_apex"),
                    ("tls_cert", CERT),
                    ("tls_key", KEY),
                ],
            ))
            .await
            .assert_status_see_other();
        let edit = |domain: &'static str| [("image", "img"), ("port", "80"), ("domain", domain)];

        // shop's www name would become blog's domain.
        let res = server
            .post("/apps/shop/settings")
            .form(&form(&t, &edit("blog.example.com")))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("Its redirect needs www.blog.example.com, already used by blog-web."));
        assert_eq!(shop(&ctx).await.domain.as_deref(), Some("shop.example.com"));

        // The mirrored mode fits the new domain: the redirect flips and says so.
        let res = server
            .post("/apps/shop/settings")
            .form(&form(&t, &edit("www.shop.example.com")))
            .await;
        res.assert_status_ok();
        let page = res.text();
        assert!(
            page.contains("The redirect now sends shop.example.com to www.shop.example.com."),
            "{page}"
        );
        // The certificate names both: it stays.
        assert!(!page.contains("The uploaded certificate was removed"));
        let row = shop(&ctx).await;
        assert_eq!(row.domain_redirect.as_deref(), Some("apex_to_www"));
        assert!(row.tls_cert.is_some() && row.tls_key.is_some());
        assert_eq!(
            route(&proxy, "shop.example.com")["handle"][0]["headers"]["Location"],
            json!(["https://www.shop.example.com{http.request.uri}"])
        );

        // Neither mode fits freely (www.blog.example.com is blog's): off, and it says so.
        let res = server
            .post("/apps/shop/settings")
            .form(&form(&t, &edit("blog.example.com")))
            .await;
        res.assert_status_ok();
        let page = res.text();
        assert!(page.contains("The redirect is off: it no longer fits blog.example.com."));
        // A name the certificate does not cover: it goes, and its alert with it.
        assert!(page.contains("The uploaded certificate was removed with the old domain."));
        let row = shop(&ctx).await;
        assert_eq!(row.domain_redirect, None);
        assert_eq!(
            (row.tls_cert, row.tls_key, row.tls_not_after),
            (None, None, None)
        );
        assert_eq!(
            route(&proxy, "www.blog.example.com")["handle"][0]["handler"],
            Value::Null
        );

        // An edit that keeps the domain says nothing and redirects as before.
        server
            .post("/apps/shop/settings")
            .form(&form(&t, &edit("blog.example.com")))
            .await
            .assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_key_pasted_into_the_certificate_field_is_never_stored() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        live_shop(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        let bundle = format!("{CERT}{KEY}");
        let res = server
            .post("/apps/shop/routing")
            .form(&form(&t, &[("tls_cert", &bundle), ("tls_key", KEY)]))
            .await;
        assert_eq!(res.status_code(), 422);
        let page = res.text();
        assert!(page.contains("Paste the private key in its own field"));
        // Not even echoed back into the form.
        assert!(!page.contains("PRIVATE KEY"));
        assert_eq!(shop(&ctx).await.tls_cert, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_runs_the_same_redirect_checks_as_the_form() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        live_shop(&ctx).await;
        let mut a: apps::ActiveModel = shop(&ctx).await.into();
        a.domain_redirect = Set(Some("www_to_apex".into()));
        a.update(&ctx.db).await.unwrap();
        for (slug, domain) in [("blog", Some("www.blog.example.com")), ("news", None)] {
            apps::ActiveModel {
                slug: Set(slug.into()),
                image: Set("img".into()),
                port: Set(80),
                domain: Set(domain.map(String::from)),
                ..Default::default()
            }
            .insert_alone(&ctx.db)
            .await
            .unwrap();
        }
        let owner = roolify::models::users::Model::create_admin_with_password(
            &ctx.db,
            &roolify::models::users::RegisterParams {
                email: "ops@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "admin".into(),
            },
        )
        .await
        .unwrap();
        let (_, tok) = roolify::models::api_tokens::issue(&ctx.db, "ci", "admin", owner.id)
            .await
            .unwrap();
        let put = |slug: &'static str, domain: &'static str| {
            server
                .put(&format!("/api/apps/{slug}/domain"))
                .authorization_bearer(&tok)
                .json(&json!({ "domain": domain }))
        };

        // shop's www name redirects to shop: no one else takes it.
        let res = put("news", "www.shop.example.com").await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        // shop's www name would become blog's domain.
        let res = put("shop", "blog.example.com").await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert!(res
            .text()
            .contains("Its redirect needs www.blog.example.com, already used by blog."));
        assert_eq!(shop(&ctx).await.domain.as_deref(), Some("shop.example.com"));

        // The mirrored mode fits: the redirect follows the domain, and the
        // reply says so, as the form does.
        let res = put("shop", "www.shop.example.com").await;
        res.assert_status_ok();
        let body: Value = res.json();
        assert_eq!(
            body["notices"],
            json!(["The redirect now sends shop.example.com to www.shop.example.com."]),
            "{body}"
        );
        let row = shop(&ctx).await;
        assert_eq!(row.domain_redirect.as_deref(), Some("apex_to_www"));
    })
    .await;
}
