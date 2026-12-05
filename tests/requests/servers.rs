//! Settings > Servers: add a server, check it, delete it.
use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    builder::Builder,
    models::{
        _entities::{app_groups, apps},
        servers,
    },
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::{
    fakes::{fake_builder::FakeBuilder, fake_connector::FakeConnector},
    support::{config, signed_in},
};

fn fakes(ctx: &loco_rs::app::AppContext) -> FakeConnector {
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Builder>>(Arc::new(FakeBuilder::default()));
    connector
}

#[tokio::test]
#[serial]
async fn an_admin_adds_a_server_and_sees_only_its_public_key() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/settings/servers")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "edge"),
                ("host", "198.51.100.9"),
                ("port", ""),
                ("user", ""),
            ])
            .await
            .assert_status_see_other();
        let rows = servers::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        let s = &rows[0];
        assert_eq!(
            (s.port, s.user.as_str(), s.status.as_str()),
            (22, "root", "unknown")
        );
        assert!(!String::from_utf8_lossy(&s.ssh_key).contains("PRIVATE KEY"));

        let page = server.get("/settings/servers").await.text();
        assert!(page.contains("ssh-ed25519 AAAAfake roolify-edge"), "{page}");
        assert!(page.contains("root@198.51.100.9:22"));
        assert!(!page.contains("PRIVATE KEY"));
        assert!(page.contains("href=\"/settings/servers\""));

        for (host, port, user) in [
            ("-oProxyCommand=x", "22", "root"),
            ("198.51.100.9", "70000", "root"),
            ("198.51.100.9", "22", "Bad User"),
        ] {
            let bad = server
                .post("/settings/servers")
                .form(&[
                    ("authenticity_token", t.as_str()),
                    ("name", "other"),
                    ("host", host),
                    ("port", port),
                    ("user", user),
                ])
                .await;
            assert_eq!(bad.status_code(), 422, "{host} {port} {user}");
        }
        let taken = server
            .post("/settings/servers")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "edge"),
                ("host", "198.51.100.10"),
            ])
            .await;
        assert_eq!(taken.status_code(), 422);
    })
    .await;
}

async fn add_server(ctx: &loco_rs::app::AppContext) -> servers::Model {
    let key: roolify::secrets::SecretKey = ctx.shared_store.get().unwrap();
    servers::create(
        &ctx.db,
        &key,
        &servers::NewServer {
            name: "edge".into(),
            host: "198.51.100.9".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nk\n",
        "ssh-ed25519 AAAA",
    )
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn check_starts_caddy_on_the_server_and_records_the_outcome() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = add_server(&ctx).await;
        server
            .post(&format!("/settings/servers/{}/check", s.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let after = servers::Entity::find_by_id(s.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, "ok", "{:?}", after.last_error);
        assert!(after.checked_at.is_some());
        // A check logs in afresh.
        assert_eq!(connector.calls()[0], format!("forget {}", s.id));

        let remote = connector.engine(s.id);
        let calls = remote.calls();
        assert!(calls.contains(&"version".to_string()), "{calls:?}");
        assert!(calls.contains(&"ensure_network roolify".to_string()));
        let caddy = remote.container("roolify-caddy").expect("caddy runs there");
        assert_eq!(caddy.ports, [80, 443]);
        // Nothing from the panel's disk: the server cannot see it.
        let data_dir = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap()
            .data_dir;
        for b in &caddy.binds {
            let source = b.split(':').next().unwrap();
            assert!(
                !source.starts_with('/') || source == "/run/roolify",
                "panel path bound: {b}"
            );
            assert!(!b.contains(&data_dir.display().to_string()), "{b}");
        }
        assert!(caddy
            .env
            .iter()
            .any(|(k, v)| k == "ROOLIFY_CADDY_BOOTSTRAP" && v.contains("caddy-admin.sock")));
        // Its Caddy got routes, without the panel's own sites.
        let cfg = connector.proxy(s.id).configs().pop().unwrap().to_string();
        assert!(!cfg.contains("203-0-113-7.sslip.io"), "{cfg}");

        connector.unreachable(s.id, "SSH failed: Permission denied (publickey)");
        server
            .post(&format!("/settings/servers/{}/check", s.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let page = server.get("/settings/servers").await.text();
        assert!(page.contains("Failed"), "{page}");
        assert!(page.contains("Permission denied (publickey)"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_server_an_app_runs_on_cannot_be_deleted() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = add_server(&ctx).await;
        let c = apps::ActiveModel {
            slug: Set("shop".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(c.group_id.unwrap())
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        g.server_id = Set(Some(s.id));
        let g = g.update(&ctx.db).await.unwrap();

        let delete = || {
            server
                .post(&format!("/settings/servers/{}/delete", s.id))
                .form(&[("authenticity_token", t.as_str())])
        };
        let refused = delete().await;
        assert_eq!(refused.status_code(), 422);
        assert!(
            refused.text().contains("shop run there"),
            "{}",
            refused.text()
        );

        let mut g: app_groups::ActiveModel = g.into();
        g.server_id = Set(None);
        g.update(&ctx.db).await.unwrap();
        delete().await.assert_status_see_other();
        assert!(servers::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
        assert!(connector.calls().contains(&format!("forget {}", s.id)));
    })
    .await;
}

#[test]
fn servers_are_for_admins_only() {
    use roolify::{controllers::session::required_role, models::users::Role};
    for m in [axum::http::Method::GET, axum::http::Method::POST] {
        assert_eq!(required_role(&m, "/settings/servers"), Role::Admin);
        assert_eq!(required_role(&m, "/settings/servers/3/check"), Role::Admin);
    }
}
