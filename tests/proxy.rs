#[path = "support/alone.rs"]
mod alone;
use alone::Alone;
use roolify::{
    listen::Listen,
    localhttp::{request, Target},
    proxy::{build_config, sslip_host, Site, Upstream},
};
use serde_json::json;
use std::{path::Path, time::Duration};

#[test]
fn sslip_hosts() {
    let ip = "203.0.113.7".parse().unwrap();
    assert_eq!(sslip_host(None, ip), "203-0-113-7.sslip.io");
    assert_eq!(sslip_host(Some("blog"), ip), "blog.203-0-113-7.sslip.io");
}

#[test]
fn config_shape() {
    let sites = vec![
        Site {
            host: "panel.example.com".into(),
            upstream: Upstream::Unix("/run/roolify/web.sock".into()),
            tls: true,
            tunnel: false,
            path: None,
            auth: None,
            cert: None,
        },
        Site {
            host: "blog.203-0-113-7.sslip.io".into(),
            upstream: Upstream::Dial("roolify-blog-7:3000".into()),
            tls: false,
            tunnel: false,
            path: None,
            auth: None,
            cert: None,
        },
    ];
    let cfg = build_config(
        &sites,
        Some("ops@example.com"),
        Path::new("/run/roolify/caddy-admin.sock"),
    );
    assert_eq!(cfg["admin"]["listen"], "unix//run/roolify/caddy-admin.sock");
    // A reload must not wait for long-lived streams (the admin's own log
    // stream) to drain.
    assert_eq!(cfg["apps"]["http"]["grace_period"], "5s");
    // Port 80 serves the sslip hosts; port 443 only the hosts with TLS. A
    // plain-HTTP answer on 443 breaks browsers that try HTTPS first.
    let http = &cfg["apps"]["http"]["servers"]["http"];
    assert_eq!(http["listen"], json!([":80"]));
    assert_eq!(
        http["automatic_https"]["skip"],
        json!(["blog.203-0-113-7.sslip.io"])
    );
    let routes = http["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(
        routes[0]["match"][0]["host"][0],
        "blog.203-0-113-7.sslip.io"
    );
    assert_eq!(
        routes[0]["handle"][0]["upstreams"][0]["dial"],
        "roolify-blog-7:3000"
    );
    let https = &cfg["apps"]["http"]["servers"]["https"];
    assert_eq!(https["listen"], json!([":443"]));
    let routes = https["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0]["match"][0]["host"][0], "panel.example.com");
    assert_eq!(
        routes[0]["handle"][0]["upstreams"][0]["dial"],
        "unix//run/roolify/web.sock"
    );
    assert_eq!(
        cfg["apps"]["tls"]["automation"]["policies"][0]["issuers"][0]["email"],
        "ops@example.com"
    );
}

#[test]
fn no_email_means_no_tls_app() {
    let cfg = build_config(&[], None, Path::new("/s"));
    assert!(cfg["apps"].get("tls").is_none());
}

#[test]
fn no_tls_site_means_nothing_listens_on_443() {
    let site = Site {
        host: "203-0-113-7.sslip.io".into(),
        upstream: Upstream::Dial("x:1".into()),
        tls: false,
        tunnel: false,
        path: None,
        auth: None,
        cert: None,
    };
    let cfg = build_config(&[site], None, Path::new("/s"));
    assert!(cfg["apps"]["http"]["servers"].get("https").is_none());
}

#[test]
fn config_is_deterministic_whatever_the_input_order() {
    let a = Site {
        host: "a.example.com".into(),
        upstream: Upstream::Dial("x:1".into()),
        tls: true,
        tunnel: false,
        path: None,
        auth: None,
        cert: None,
    };
    let b = Site {
        host: "b.example.com".into(),
        upstream: Upstream::Dial("y:1".into()),
        tls: true,
        tunnel: false,
        path: None,
        auth: None,
        cert: None,
    };
    let p = Path::new("/s");
    assert_eq!(
        build_config(&[a.clone(), b.clone()], None, p),
        build_config(&[b, a], None, p)
    );
}

#[tokio::test]
async fn localhttp_posts_json_over_a_unix_socket() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admin.sock");
    let router = axum::Router::new().route(
        "/load",
        axum::routing::post(|body: String| async move { body }),
    );
    let listen = Listen::Unix(path.clone());
    tokio::spawn(
        async move { roolify::listen::serve(router, &listen, std::future::pending()).await },
    );
    for _ in 0..50 {
        if path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (status, body) = request(
        &Target::Unix(path),
        hyper::Method::POST,
        "/load",
        "localhost",
        Some(json!({"k": 1})),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(status, 200);
    assert!(body.contains("\"k\":1"), "{body}");
}

#[tokio::test]
async fn localhttp_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // accept and never answer
    tokio::spawn(async move {
        let _keep = listener.accept().await;
        std::future::pending::<()>().await;
    });
    let res = request(
        &Target::Tcp(addr),
        hyper::Method::GET,
        "/",
        "x",
        None,
        Duration::from_millis(200),
    )
    .await;
    assert!(res.is_err());
}

#[tokio::test]
#[serial_test::serial]
async fn sites_hold_the_panel_and_only_live_apps() {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::_entities::{apps, deployments},
        proxy::sites,
        settings::Settings,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let mk = |slug: &str, domain: Option<&str>| apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(3000),
        domain: Set(domain.map(Into::into)),
        ..Default::default()
    };
    let blog = mk("blog", Some("blog.example.com"))
        .insert_alone(db)
        .await
        .unwrap();
    mk("idle", None).insert_alone(db).await.unwrap();
    for name in ["roolify-blog-1", "roolify-blog-2"] {
        deployments::ActiveModel {
            app_id: Set(blog.id),
            status: Set("succeeded".into()),
            image: Set("img".into()),
            container_name: Set(Some(name.into())),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }
    let mut blog: apps::ActiveModel = blog.into();
    blog.current_deployment_id = Set(Some(2));
    blog.update(db).await.unwrap();

    let settings = Settings {
        listen: Listen::Unix("/run/roolify/web.sock".into()),
        public_ip: Some("203.0.113.7".parse().unwrap()),
        panel_domain: Some("panel.example.com".into()),
        ..Settings::default()
    };
    let mut got: Vec<(String, String, bool)> = sites(db, &settings, None)
        .await
        .unwrap()
        .into_iter()
        .map(|s| (s.host, format!("{:?}", s.upstream), s.tls))
        .collect();
    got.sort();
    let unix = format!("{:?}", Upstream::Unix("/run/roolify/web.sock".into()));
    let blog2 = format!("{:?}", Upstream::Dial("roolify-blog-2:3000".into()));
    assert_eq!(
        got,
        vec![
            ("203-0-113-7.sslip.io".into(), unix.clone(), false),
            ("blog.203-0-113-7.sslip.io".into(), blog2.clone(), false),
            ("blog.example.com".into(), blog2, true),
            // Through an SSH tunnel while Coolify holds 80/443.
            ("localhost".into(), unix.clone(), false),
            ("panel.example.com".into(), unix, true),
        ]
    );
}

#[tokio::test]
#[serial_test::serial]
async fn only_public_components_get_a_route() {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::_entities::{apps, deployments},
        proxy::sites,
        settings::Settings,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let api = apps::ActiveModel {
        slug: Set("api".into()),
        image: Set("img".into()),
        port: Set(3000),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(api.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some("roolify-api-1".into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = api.into();
    a.current_deployment_id = Set(Some(d.id));
    let api = a.update(db).await.unwrap();
    let settings = Settings {
        public_ip: Some("203.0.113.7".parse().unwrap()),
        ..Settings::default()
    };
    let hosts = |s: Vec<roolify::proxy::Site>| s.into_iter().map(|s| s.host).collect::<Vec<_>>();
    assert!(hosts(sites(db, &settings, None).await.unwrap())
        .contains(&"api.203-0-113-7.sslip.io".to_string()));

    let mut a: apps::ActiveModel = api.into();
    a.role = Set("internal".into());
    a.update(db).await.unwrap();
    assert_eq!(
        hosts(sites(db, &settings, None).await.unwrap()),
        ["localhost", "203-0-113-7.sslip.io"]
    );
}

fn https_routes(cfg: &serde_json::Value) -> Vec<serde_json::Value> {
    cfg["apps"]["http"]["servers"]["https"]["routes"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn a_redirect_site_answers_301_keeping_path_and_query() {
    use roolify::proxy::BasicAuth;
    let site = Site {
        host: "www.example.com".into(),
        upstream: Upstream::Redirect("https://example.com".into()),
        tls: true,
        tunnel: false,
        path: None,
        // A redirect never asks for a password: the target does.
        auth: Some(BasicAuth {
            user: "u".into(),
            hash: "$2b$10$x".into(),
        }),
        cert: None,
    };
    let routes = https_routes(&build_config(&[site], None, Path::new("/s")));
    assert_eq!(routes[0]["match"][0]["host"], json!(["www.example.com"]));
    assert_eq!(
        routes[0]["handle"],
        json!([{
            "handler": "static_response",
            "status_code": 301,
            "headers": {"Location": ["https://example.com{http.request.uri}"]},
        }])
    );
}

#[test]
fn basic_auth_runs_before_the_proxy() {
    use roolify::proxy::BasicAuth;
    let site = Site {
        host: "example.com".into(),
        upstream: Upstream::Dial("shop-1:80".into()),
        tls: true,
        tunnel: false,
        path: None,
        auth: Some(BasicAuth {
            user: "staff".into(),
            hash: "$2b$10$hash".into(),
        }),
        cert: None,
    };
    let routes = https_routes(&build_config(&[site], None, Path::new("/s")));
    let handle = routes[0]["handle"].as_array().unwrap();
    assert_eq!(
        handle[0],
        json!({
            "handler": "authentication",
            "providers": {"http_basic": {
                "accounts": [{"username": "staff", "password": "$2b$10$hash"}],
                "hash": {"algorithm": "bcrypt"},
            }},
        })
    );
    assert_eq!(handle[1]["handler"], "reverse_proxy");
}

#[test]
fn uploaded_certificates_are_loaded_even_without_acme() {
    use roolify::proxy::Cert;
    let site = Site {
        host: "example.com".into(),
        upstream: Upstream::Dial("shop-1:80".into()),
        tls: true,
        tunnel: false,
        path: None,
        auth: None,
        cert: Some(Cert {
            pem: "CERT".into(),
            key: "KEY".into(),
        }),
    };
    // The key never shows in a debug print.
    assert!(!format!("{site:?}").contains("KEY"));
    let cfg = build_config(&[site], None, Path::new("/s"));
    assert_eq!(
        cfg["apps"]["tls"],
        json!({"certificates": {"load_pem": [{"certificate": "CERT", "key": "KEY"}]}})
    );
}

#[tokio::test]
#[serial_test::serial]
async fn sites_carry_the_redirect_auth_and_uploaded_certificate() {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::_entities::{apps, deployments},
        proxy::{sites, BasicAuth},
        secrets::SecretKey,
        settings::Settings,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::load_or_create(&dir.path().join("secret.key")).unwrap();
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        domain: Set(Some("shop.example.com".into())),
        domain_redirect: Set(Some("www_to_apex".into())),
        basic_auth_user: Set(Some("staff".into())),
        basic_auth_hash: Set(Some("$2b$10$hash".into())),
        tls_cert: Set(Some("CERT".into())),
        tls_key: Set(Some(key.seal("KEY"))),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(shop.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some("roolify-shop-1".into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = shop.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(db).await.unwrap();
    let settings = Settings {
        public_ip: Some("203.0.113.7".parse().unwrap()),
        data_dir: dir.path().into(),
        ..Settings::default()
    };
    let got = sites(db, &settings, None).await.unwrap();
    let site = |h: &str| got.iter().find(|s| s.host == h).unwrap().clone();
    let auth = Some(BasicAuth {
        user: "staff".into(),
        hash: "$2b$10$hash".into(),
    });
    // The password guards every address of the app, the sslip one too.
    assert_eq!(site("shop.203-0-113-7.sslip.io").auth, auth);
    let apex = site("shop.example.com");
    assert_eq!(apex.auth, auth);
    let cert = apex.cert.unwrap();
    assert_eq!((cert.pem.as_str(), cert.key.as_str()), ("CERT", "KEY"));
    let www = site("www.shop.example.com");
    assert_eq!(
        www.upstream,
        Upstream::Redirect("https://shop.example.com".into())
    );
    assert!(www.tls, "both names get a certificate");
}

#[test]
fn a_tunnel_domain_is_served_only_on_the_unpublished_tunnel_port() {
    let site = |host: &str, tunnel: bool| Site {
        host: host.into(),
        upstream: Upstream::Dial("shop-1:80".into()),
        tls: !tunnel,
        tunnel,
        path: None,
        auth: None,
        cert: None,
    };
    let cfg = build_config(
        &[
            site("shop.example.com", true),
            site("blog.example.com", false),
        ],
        None,
        Path::new("/s"),
    );
    let servers = &cfg["apps"]["http"]["servers"];
    let hosts = |server: &str| -> Vec<String> {
        servers[server]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["match"][0]["host"][0].as_str().unwrap().to_string())
            .collect()
    };
    let tunnel = &servers["tunnel"];
    assert_eq!(tunnel["listen"], json!([":8080"]));
    assert_eq!(tunnel["automatic_https"], json!({"disable": true}));
    assert_eq!(hosts("tunnel"), ["shop.example.com"]);
    assert_eq!(hosts("https"), ["blog.example.com"]);
    assert!(hosts("http").is_empty());
    assert_eq!(servers["http"]["automatic_https"]["skip"], json!([]));
    // No tunnel, no third server.
    let cfg = build_config(&[site("blog.example.com", false)], None, Path::new("/s"));
    assert!(cfg["apps"]["http"]["servers"].get("tunnel").is_none());
}

#[tokio::test]
#[serial_test::serial]
async fn a_tunnelled_component_has_no_public_route_and_keeps_its_password() {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::_entities::{apps, deployments},
        proxy::{sites, BasicAuth},
        secrets::SecretKey,
        settings::Settings,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let dir = tempfile::tempdir().unwrap();
    let key = SecretKey::load_or_create(&dir.path().join("secret.key")).unwrap();
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        domain: Set(Some("shop.example.com".into())),
        domain_redirect: Set(Some("www_to_apex".into())),
        basic_auth_user: Set(Some("staff".into())),
        basic_auth_hash: Set(Some("$2b$10$hash".into())),
        tls_cert: Set(Some("CERT".into())),
        tls_key: Set(Some(key.seal("KEY"))),
        tunnel_token: Set(Some(key.seal("TOKEN"))),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(shop.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some("roolify-shop-1".into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = shop.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(db).await.unwrap();
    let settings = Settings {
        public_ip: Some("203.0.113.7".parse().unwrap()),
        data_dir: dir.path().into(),
        ..Settings::default()
    };
    let got = sites(db, &settings, None).await.unwrap();
    let hosts: Vec<(&str, bool, bool)> = got
        .iter()
        .map(|s| (s.host.as_str(), s.tls, s.tunnel))
        .collect();
    // No sslip address either: it would go around Cloudflare.
    assert_eq!(
        hosts,
        [
            ("localhost", false, false),
            ("203-0-113-7.sslip.io", false, false),
            ("www.shop.example.com", false, true),
            ("shop.example.com", false, true),
        ]
    );
    let apex = got.iter().find(|s| s.host == "shop.example.com").unwrap();
    assert_eq!(
        apex.auth,
        Some(BasicAuth {
            user: "staff".into(),
            hash: "$2b$10$hash".into(),
        })
    );
    assert!(apex.cert.is_none(), "Cloudflare serves the certificate");
}

#[tokio::test]
#[serial_test::serial]
async fn a_tunnelled_component_without_a_domain_has_no_route() {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::_entities::{apps, deployments},
        proxy::sites,
        settings::Settings,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    // The domain was cleared after the tunnel went on: still no way around
    // Cloudflare until an Admin turns the tunnel off.
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img".into()),
        port: Set(80),
        tunnel_token: Set(Some(vec![1, 2, 3])),
        ..Default::default()
    }
    .insert_alone(db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(shop.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some("roolify-shop-1".into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = shop.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(db).await.unwrap();
    let settings = Settings {
        public_ip: Some("203.0.113.7".parse().unwrap()),
        ..Settings::default()
    };
    let hosts: Vec<String> = sites(db, &settings, None)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.host)
        .collect();
    assert_eq!(hosts, ["localhost", "203-0-113-7.sslip.io"]);
}

fn site(host: &str, path: Option<&str>, dial: &str) -> Site {
    Site {
        host: host.into(),
        path: path.map(Into::into),
        upstream: Upstream::Dial(dial.into()),
        tls: true,
        tunnel: false,
        auth: None,
        cert: None,
    }
}

#[test]
fn on_one_host_the_longest_path_routes_first_and_the_bare_host_last() {
    let sites = [
        site("example.com", None, "web:80"),
        site("example.com", Some("/api"), "api:80"),
        site("example.com", Some("/api/admin"), "admin:80"),
    ];
    let cfg = build_config(&sites, None, Path::new("/s"));
    let routes = https_routes(&cfg);
    let got: Vec<(serde_json::Value, &str)> = routes
        .iter()
        .map(|r| {
            (
                r["match"][0]["path"].clone(),
                r["handle"][0]["upstreams"][0]["dial"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (json!(["/api/admin", "/api/admin/*"]), "admin:80"),
            (json!(["/api", "/api/*"]), "api:80"),
            (serde_json::Value::Null, "web:80"),
        ]
    );
    assert!(routes
        .iter()
        .all(|r| r["match"][0]["host"] == json!(["example.com"])));
}

/// A live public component `slug` with the given columns set.
async fn live(
    db: &sea_orm::DatabaseConnection,
    slug: &str,
    f: impl FnOnce(&mut roolify::models::_entities::apps::ActiveModel),
) -> roolify::models::_entities::apps::Model {
    use roolify::models::_entities::{apps, deployments};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    let mut a = apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    };
    f(&mut a);
    let a = a.insert_alone(db).await.unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(a.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some(format!("roolify-{slug}-1"))),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut row: apps::ActiveModel = a.into();
    row.current_deployment_id = Set(Some(d.id));
    row.update(db).await.unwrap()
}

#[tokio::test]
#[serial_test::serial]
async fn more_domains_and_the_base_domain_reach_caddy() {
    use loco_rs::testing::prelude::*;
    use roolify::{app::App, proxy::sites, settings::Settings};
    use sea_orm::ActiveValue::Set;

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    live(db, "shop", |a| {
        a.domain = Set(Some("shop.example.com".into()));
        a.domains = Set(Some("example.com/shop\nshop.example.org".into()));
        a.basic_auth_user = Set(Some("staff".into()));
        a.basic_auth_hash = Set(Some("$2b$10$hash".into()));
    })
    .await;
    // Its base name was typed as another component's domain: that wins.
    live(db, "blog", |a| {
        a.domain = Set(Some("taken.apps.example.com".into()));
    })
    .await;
    live(db, "taken", |_| {}).await;
    live(db, "vpn", |a| a.tunnel_token = Set(Some(vec![1]))).await;
    let settings = Settings {
        base_domain: Some("apps.example.com".into()),
        ..Settings::default()
    };
    let got = sites(db, &settings, None).await.unwrap();
    let find = |host: &str, path: Option<&str>| {
        got.iter()
            .filter(|s| s.host == host && s.path.as_deref() == path)
            .collect::<Vec<_>>()
    };
    let shop = find("example.com", Some("/shop"));
    assert_eq!(shop.len(), 1);
    assert!(shop[0].tls);
    assert_eq!(shop[0].upstream, Upstream::Dial("roolify-shop-1:80".into()));
    assert!(shop[0].auth.is_some(), "basic auth covers every route");
    assert_eq!(find("shop.example.org", None).len(), 1);
    let base = find("shop.apps.example.com", None);
    assert_eq!(base.len(), 1);
    assert!(base[0].tls);
    let taken = find("taken.apps.example.com", None);
    assert_eq!(taken.len(), 1);
    assert_eq!(
        taken[0].upstream,
        Upstream::Dial("roolify-blog-1:80".into())
    );
    // A tunnelled component gets no public name.
    assert!(find("vpn.apps.example.com", None).is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn a_path_on_a_tunnelled_host_is_served_through_the_tunnel_only() {
    use loco_rs::testing::prelude::*;
    use roolify::{app::App, proxy::sites, settings::Settings};
    use sea_orm::ActiveValue::Set;

    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    live(db, "web", |a| {
        a.domain = Set(Some("example.com".into()));
        a.tunnel_token = Set(Some(vec![1]));
    })
    .await;
    live(db, "api", |a| {
        a.domains = Set(Some("example.com/api".into()));
    })
    .await;
    let got = sites(db, &Settings::default(), None).await.unwrap();
    let on_host: Vec<_> = got.iter().filter(|s| s.host == "example.com").collect();
    assert_eq!(on_host.len(), 2);
    assert!(on_host.iter().all(|s| s.tunnel && !s.tls), "{on_host:?}");
}
