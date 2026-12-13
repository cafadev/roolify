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
        assert!(refused.text().contains("shop use it"), "{}", refused.text());

        let mut g: app_groups::ActiveModel = g.into();
        g.server_id = Set(None);
        g.update(&ctx.db).await.unwrap();
        // The host key SSH recorded goes with the server: a new machine at
        // that address later is trusted on first use again.
        let known = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap()
            .data_dir
            .join("known_hosts");
        std::fs::create_dir_all(known.parent().unwrap()).unwrap();
        let (_, host_key) = roolify::builder::CliBuilder::local(known.clone())
            .keygen("host")
            .await
            .unwrap();
        std::fs::write(&known, format!("198.51.100.9 {host_key}\n")).unwrap();
        assert!(roolify::servers::host_key(&known, &s).await.is_some());
        let deleted = delete().await;
        assert_eq!(deleted.status_code(), 200);
        // The panel cannot take its own key out of authorized_keys.
        assert!(
            deleted.text().contains("authorized_keys"),
            "{}",
            deleted.text()
        );
        assert_eq!(roolify::servers::host_key(&known, &s).await, None);
        // Roolify's Caddy and network leave the machine with it.
        let calls = connector.engine(s.id).calls();
        assert!(
            calls.contains(&"remove roolify-caddy".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"remove_network roolify".to_string()),
            "{calls:?}"
        );
        let _ = std::fs::remove_file(&known);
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

async fn app_on(ctx: &loco_rs::app::AppContext, slug: &str) -> (apps::Model, app_groups::Model) {
    let c = apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let g = app_groups::Entity::find_by_id(c.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    (c, g)
}

#[tokio::test]
#[serial]
async fn an_app_picks_its_server_before_its_first_deploy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = add_server(&ctx).await;
        let (c, g) = app_on(&ctx, "shop").await;
        let move_to = |to: String| {
            server
                .post("/groups/shop/server")
                .form(&[("authenticity_token", t.clone()), ("server", to)])
        };
        move_to(s.id.to_string()).await.assert_status_see_other();
        let after = app_groups::Entity::find_by_id(g.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.server_id, Some(s.id));
        let page = server.get("/groups/shop?view=app").await.text();
        assert!(page.contains("Runs on <strong>edge</strong>"), "{page}");

        assert_eq!(move_to("999".into()).await.status_code(), 422);

        // Deployed: it stays where it runs.
        let mut a: apps::ActiveModel = c.into();
        let d = roolify::models::_entities::deployments::ActiveModel {
            app_id: Set(*a.id.as_ref()),
            status: Set("succeeded".into()),
            image: Set("img:1".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        a.current_deployment_id = Set(Some(d.id));
        a.update(&ctx.db).await.unwrap();
        let refused = move_to(String::new()).await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused
            .text()
            .contains("moves only before its first deploy"));
        let page = server.get("/groups/shop?view=app").await.text();
        assert!(
            page.contains("Deployed Apps stay on their server"),
            "{page}"
        );

        // A Compose component never goes to a server.
        apps::ActiveModel {
            slug: Set("stack".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some("services:\n  web:\n    image: nginx\n".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let refused = server
            .post("/groups/stack/server")
            .form(&[
                ("authenticity_token", t.clone()),
                ("server", s.id.to_string()),
            ])
            .await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused
            .text()
            .contains("Compose Apps run on the panel host only"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_new_app_can_start_on_a_server_but_not_as_compose() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = add_server(&ctx).await;
        let page = server.get("/apps/new").await.text();
        assert!(page.contains("edge · 198.51.100.9"), "{page}");
        let sid = s.id.to_string();
        server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "web"),
                ("source", "image"),
                ("image", "nginx:1"),
                ("port", "80"),
                ("server", sid.as_str()),
            ])
            .await
            .assert_status_see_other();
        let g = roolify::models::groups::find_by_slug(&ctx.db, "web")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(g.server_id, Some(s.id));

        let refused = server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "stack"),
                ("source", "compose"),
                ("compose", "services:\n  web:\n    image: nginx\n"),
                ("server", sid.as_str()),
            ])
            .await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused
            .text()
            .contains("Compose Apps run on the panel host only"));
    })
    .await;
}

/// App "shop" on server edge, serving deployment `roolify-shop-1` that
/// runs on the server's Docker only.
async fn deployed_on_server(
    ctx: &loco_rs::app::AppContext,
    connector: &FakeConnector,
) -> (servers::Model, apps::Model) {
    let s = add_server(ctx).await;
    let (c, g) = app_on(ctx, "shop").await;
    let mut g: app_groups::ActiveModel = g.into();
    g.server_id = Set(Some(s.id));
    g.update(&ctx.db).await.unwrap();
    let d = roolify::models::_entities::deployments::ActiveModel {
        app_id: Set(c.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        container_name: Set(Some("roolify-shop-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = c.into();
    a.current_deployment_id = Set(Some(d.id));
    let c = a.update(&ctx.db).await.unwrap();
    connector.engine(s.id).add(roolify::engine::ContainerSpec {
        name: "roolify-shop-1".into(),
        ..Default::default()
    });
    (s, c)
}

#[tokio::test]
#[serial]
async fn status_terminal_and_backups_use_the_apps_server() {
    use super::fakes::fake_engine::FakeEngine;
    use roolify::{engine::Engine, status::AppState};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let local = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(local.clone()));
        signed_in(&mut server, &ctx).await;
        let (s, c) = deployed_on_server(&ctx, &connector).await;

        let deps = roolify::deploy::Deps::from_ctx(&ctx).unwrap();
        let states = roolify::status::states_everywhere(&deps, std::slice::from_ref(&c))
            .await
            .unwrap();
        assert_eq!(states[&c.id].state, AppState::Up);

        let page = server.get("/apps/shop/terminal").await.text();
        assert!(page.contains("A shell in the running container"), "{page}");
        let page = server.get("/apps/shop").await.text();
        assert!(page.contains("shop.198-51-100-9.sslip.io"), "{page}");
        // The panel host's Docker was never asked about the remote container.
        assert!(
            !local.calls().iter().any(|c| c.contains("roolify-shop-1")),
            "{:?}",
            local.calls()
        );
        assert!(connector
            .engine(s.id)
            .calls()
            .contains(&"is_running roolify-shop-1".to_string()));

        connector.unreachable(s.id, "down");
        let states = roolify::status::states_everywhere(&deps, std::slice::from_ref(&c))
            .await
            .unwrap();
        assert_eq!(states[&c.id].state, AppState::Unknown);

        let job = roolify::models::_entities::backup_jobs::ActiveModel {
            app_id: Set(Some(c.id)),
            hour: Set(2),
            minute: Set(0),
            keep: Set(7),
            enabled: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        ctx.shared_store.insert(roolify::backup::TestStore(
            opendal::Operator::new(opendal::services::Memory::default()).unwrap(),
        ));
        // Down, the server fails the backup; the panel host never stands in.
        let err = roolify::backup::run(&ctx, &job).await.unwrap_err();
        assert!(
            err.to_string().contains("could not reach server edge"),
            "{err}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn runtime_logs_and_restart_use_the_apps_server() {
    use super::fakes::fake_engine::FakeEngine;
    use roolify::engine::Engine;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let local = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(local.clone()));
        let t = signed_in(&mut server, &ctx).await;
        let (s, _) = deployed_on_server(&ctx, &connector).await;
        let remote = connector.engine(s.id);
        remote.print("roolify-shop-1", chrono::Utc::now(), "remote line");

        let page = server.get("/apps/shop/logs").await.text();
        assert!(page.contains("remote line"), "{page}");
        let res = server
            .post("/apps/shop/restart")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        for _ in 0..200 {
            if remote.calls().iter().any(|c| c == "start roolify-shop-1") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(remote.calls().contains(&"start roolify-shop-1".to_string()));
        assert!(
            !local.calls().iter().any(|c| c.contains("roolify-shop-1")),
            "{:?}",
            local.calls()
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_an_apps_last_component_removes_its_network_where_it_ran() {
    use super::fakes::fake_engine::FakeEngine;
    use roolify::engine::Engine;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let local = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(local.clone()));
        ctx.shared_store
            .insert::<Arc<dyn roolify::proxy::Proxy>>(Arc::new(
                super::fakes::fake_proxy::FakeProxy::default(),
            ));
        let t = signed_in(&mut server, &ctx).await;
        let delete = |slug: &str| {
            server
                .post(&format!("/apps/{slug}/delete"))
                .form(&[("authenticity_token", t.as_str())])
        };

        // On the panel host: "shop" with two components.
        let (web, g) = app_on(&ctx, "shop").await;
        apps::ActiveModel {
            slug: Set("shop-worker".into()),
            name: Set(Some("worker".into())),
            group_id: Set(Some(g.id)),
            image: Set("img:1".into()),
            port: Set(0),
            role: Set("worker".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let net = format!("roolify-app-{}", g.id);
        delete("shop-worker").await.assert_status_see_other();
        assert!(!local.calls().contains(&format!("remove_network {net}")));
        delete(&web.slug).await.assert_status_see_other();
        assert!(local.calls().contains(&format!("remove_network {net}")));

        // On a server: removed there, never on the panel host.
        let (s, c) = deployed_on_server(&ctx, &connector).await;
        let net = format!("roolify-app-{}", c.group_id.unwrap());
        delete(&c.slug).await.assert_status_see_other();
        assert!(connector
            .engine(s.id)
            .calls()
            .contains(&format!("remove_network {net}")));
        assert!(!local.calls().contains(&format!("remove_network {net}")));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_machine_is_added_once_and_never_as_the_panel_host() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let mut settings: roolify::settings::Settings = ctx.shared_store.get().unwrap();
        settings.public_ip = Some("203.0.113.5".parse().unwrap());
        settings.panel_domain = Some("panel.example.com".into());
        ctx.shared_store.insert(settings);
        let t = signed_in(&mut server, &ctx).await;
        let add = |name: &'static str, host: &'static str| {
            server.post("/settings/servers").form(&[
                ("authenticity_token", t.clone()),
                ("name", name.to_string()),
                ("host", host.to_string()),
            ])
        };
        add("edge", "198.51.100.9").await.assert_status_see_other();
        for host in ["198.51.100.9", "198.51.100.9."] {
            let again = add("edge-2", host).await;
            assert_eq!(again.status_code(), 422, "{host}");
            let text = again.text();
            assert!(text.contains("already added as edge"), "{host}");
            assert!(text.contains("would clash on published ports"), "{host}");
        }
        for host in [
            "203.0.113.5",
            "PANEL.example.com",
            "panel.example.com.",
            "localhost",
            "localhost.",
            "127.0.0.1",
            "127.1",
            "2130706433",
            "0.0.0.0",
            "::1",
            "::",
        ] {
            let res = add("self", host).await;
            assert_eq!(res.status_code(), 422, "{host}");
            assert!(res.text().contains("the panel host"), "{host}");
        }
        // Brackets never pass the host rule, panel host or not.
        assert_eq!(add("self", "[::1]").await.status_code(), 422);
        assert_eq!(servers::Entity::find().all(&ctx.db).await.unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_tunnelled_app_does_not_move_to_a_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = add_server(&ctx).await;
        let (c, g) = app_on(&ctx, "shop").await;
        // A tunnel needs a domain, not a deploy: an App can have one
        // before it ever runs.
        let mut a: apps::ActiveModel = c.into();
        a.tunnel_token = Set(Some(vec![1, 2, 3]));
        a.update(&ctx.db).await.unwrap();
        let refused = server
            .post("/groups/shop/server")
            .form(&[
                ("authenticity_token", t.clone()),
                ("server", s.id.to_string()),
            ])
            .await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused
            .text()
            .contains("Cloudflare tunnels run on the panel host only; turn the tunnel off first."));
        let after = app_groups::Entity::find_by_id(g.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.server_id, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_a_tunnelled_app_on_a_server_removes_cloudflared_on_the_panel_host() {
    use super::fakes::fake_engine::FakeEngine;
    use roolify::engine::{ContainerSpec, Engine};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = fakes(&ctx);
        let local = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(local.clone()));
        ctx.shared_store
            .insert::<Arc<dyn roolify::proxy::Proxy>>(Arc::new(
                super::fakes::fake_proxy::FakeProxy::default(),
            ));
        let t = signed_in(&mut server, &ctx).await;
        // Paired from before tunnels were refused on servers.
        let (s, c) = deployed_on_server(&ctx, &connector).await;
        let mut a: apps::ActiveModel = c.clone().into();
        a.tunnel_token = Set(Some(vec![1, 2, 3]));
        a.update(&ctx.db).await.unwrap();
        let name = roolify::tunnel::container_name("shop");
        local.add(ContainerSpec {
            name: name.clone(),
            ..ContainerSpec::default()
        });
        server
            .post(&format!("/apps/{}/delete", c.slug))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert!(local.container(&name).is_none(), "cloudflared runs here");
        assert!(!connector
            .engine(s.id)
            .calls()
            .contains(&format!("remove {name}")));
    })
    .await;
}
