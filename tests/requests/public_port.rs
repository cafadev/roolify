//! A database's public port: off by default, Admin only, behind a ticked
//! warning and a strong password.
use std::sync::Arc;

use axum_test::TestServer;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::Engine,
    models::{
        _entities::{apps, deployments, env_vars},
        users::Role,
    },
    proxy::Proxy,
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::{
    fakes::{fake_engine::FakeEngine, fake_proxy::FakeProxy},
    members::{as_member, member},
    support::config,
};

const STRONG: &str = "0f3a9c1d7e2b4a6f8c0d1e2f3a4b5c6d";

async fn admin_with_database(server: &mut TestServer, ctx: &AppContext, slug: &str) -> String {
    admin_with_database_on(server, ctx, slug, FakeEngine::default()).await
}

async fn admin_with_database_on(
    server: &mut TestServer,
    ctx: &AppContext,
    slug: &str,
    engine: FakeEngine,
) -> String {
    ctx.shared_store.insert::<Arc<dyn Engine>>(Arc::new(engine));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
    let admin = member(ctx, "admin@example.com", Role::Admin).await;
    let t = as_member(server, ctx, &admin).await;
    new_database(server, &t, slug).await;
    t
}

async fn new_database(server: &TestServer, t: &str, slug: &str) {
    server
        .post("/databases")
        .form(&[
            ("authenticity_token", t),
            ("slug", slug),
            ("kind", "postgres"),
            ("project_id", "1"),
        ])
        .await
        .assert_status_see_other();
}

async fn db(ctx: &AppContext, slug: &str) -> apps::Model {
    apps::Entity::find()
        .filter(apps::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

async fn deploy_count(ctx: &AppContext) -> usize {
    deployments::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .len()
}

async fn open(
    server: &TestServer,
    t: &str,
    slug: &str,
    port: &str,
    confirm: bool,
) -> axum_test::TestResponse {
    let mut f = vec![("authenticity_token", t), ("port", port)];
    if confirm {
        f.push(("confirm", "on"));
    }
    server
        .post(&format!("/apps/{slug}/public-port"))
        .form(&f)
        .await
}

async fn set_password(ctx: &AppContext, app_id: i64, value: &str) {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let mut v: env_vars::ActiveModel = env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .filter(env_vars::Column::Key.eq("POSTGRES_PASSWORD"))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    v.value_sealed = Set(key.seal(value));
    v.update(&ctx.db).await.unwrap();
}

#[tokio::test]
#[serial]
async fn an_admin_opens_and_closes_a_database_port_after_a_warning() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        let app = db(&ctx, "db").await;
        assert_eq!(app.public_port, None, "off by default");
        let page = server.get("/apps/db").await.text();
        assert!(page.contains("Public port") && page.contains("Anyone on the internet"));
        assert_eq!(deploy_count(&ctx).await, 1);

        // No tick, no port.
        let res = open(&server, &t, "db", "15432", false).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Tick the box"));
        // Ports below 1024 belong to the server.
        let res = open(&server, &t, "db", "80", true).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("between 1024 and 65535"));
        assert_eq!(db(&ctx, "db").await.public_port, None);
        assert_eq!(deploy_count(&ctx).await, 1);

        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        assert_eq!(db(&ctx, "db").await.public_port, Some(15432));
        assert_eq!(deploy_count(&ctx).await, 2, "a redeploy publishes it");
        assert!(server.get("/apps/db").await.text().contains(":15432"));

        // Another database cannot take the same port.
        new_database(&server, &t, "db2").await;
        let res = open(&server, &t, "db2", "15432", true).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("already published by db"));

        server
            .post("/apps/db/public-port/close")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert_eq!(db(&ctx, "db").await.public_port, None);
        assert_eq!(deploy_count(&ctx).await, 4, "a redeploy unpublishes it");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_weak_or_missing_password_keeps_the_port_closed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        let app = db(&ctx, "db").await;
        for weak in ["short-pw", "passwordpassword1", "aaaaaaaaaaaaaaaaaaaaaaaa"] {
            set_password(&ctx, app.id, weak).await;
            let res = open(&server, &t, "db", "15432", true).await;
            assert_eq!(res.status_code(), 422, "{weak}");
            let body = res.text();
            assert!(body.contains("password is too weak"), "{weak}");
            assert!(!body.contains(weak), "the password never shows");
        }
        env_vars::Entity::delete_many()
            .filter(env_vars::Column::AppId.eq(app.id))
            .exec(&ctx.db)
            .await
            .unwrap();
        let res = open(&server, &t, "db", "15432", true).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("has no POSTGRES_PASSWORD"));
        assert_eq!(db(&ctx, "db").await.public_port, None);

        set_password_row(&ctx, app.id, STRONG).await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        assert_eq!(db(&ctx, "db").await.public_port, Some(15432));
    })
    .await;
}

async fn set_password_row(ctx: &AppContext, app_id: i64, value: &str) {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::ActiveModel {
        app_id: Set(app_id),
        key: Set("POSTGRES_PASSWORD".into()),
        value_sealed: Set(key.seal(value)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn only_an_admin_opens_or_closes_a_database_port() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        for role in [Role::Developer, Role::Viewer] {
            let m = member(&ctx, &format!("{role:?}@example.com"), role).await;
            let t = as_member(&mut server, &ctx, &m).await;
            let res = open(&server, &t, "db", "15433", true).await;
            assert_eq!(res.status_code(), 403, "{role:?}");
            let res = server
                .post("/apps/db/public-port/close")
                .form(&[("authenticity_token", t.as_str())])
                .await;
            assert_eq!(res.status_code(), 403, "{role:?}");
        }
        assert_eq!(db(&ctx, "db").await.public_port, Some(15432));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_database_takes_no_ports_in_its_advanced_settings() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        let res = server
            .post("/apps/db/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "postgres:17-alpine"),
                ("port", "5432"),
                ("advanced", "ports: ['5432:5432']"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Public port on its Overview"));
        assert_eq!(db(&ctx, "db").await.advanced, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_database_with_a_custom_command_or_entrypoint_keeps_its_port_closed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "pg").await;
        server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "cache"),
                ("kind", "redis"),
                ("project_id", "1"),
            ])
            .await
            .assert_status_see_other();
        server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "kv"),
                ("kind", "keydb"),
                ("project_id", "1"),
            ])
            .await
            .assert_status_see_other();
        let cases = [
            ("cache", Some("redis-server"), None),
            ("kv", Some("keydb-server --protected-mode no"), None),
            ("pg", Some("postgres -c listen_addresses=*"), None),
            (
                "pg",
                None,
                Some("entrypoint: ['sh', '-c', 'exec postgres']"),
            ),
        ];
        for (slug, command, advanced) in cases {
            let mut row: apps::ActiveModel = db(&ctx, slug).await.into();
            row.command = Set(command.map(Into::into));
            row.advanced = Set(advanced.map(Into::into));
            row.update(&ctx.db).await.unwrap();
            let res = open(&server, &t, slug, "16379", true).await;
            assert_eq!(res.status_code(), 422, "{slug} {command:?} {advanced:?}");
            assert!(res.text().contains("custom command or entrypoint"));
            assert_eq!(db(&ctx, slug).await.public_port, None);
        }
    })
    .await;
}

/// Point the database's health check at a local listener, so a deploy
/// with the fake engine passes it. Keep the listener alive.
async fn answer_health_checks(ctx: &AppContext, slug: &str) -> tokio::net::TcpListener {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut row: apps::ActiveModel = db(ctx, slug).await.into();
    row.port = Set(i64::from(l.local_addr().unwrap().port()));
    row.update(&ctx.db).await.unwrap();
    l
}

/// The container a deploy left running for `slug`, with its host port.
fn published(engine: &FakeEngine, slug: &str) -> Vec<(String, Vec<u16>)> {
    engine
        .names()
        .into_iter()
        .filter_map(|n| engine.container(&n))
        .filter(|c| c.labels.get("roolify.app").map(String::as_str) == Some(slug))
        .map(|c| (c.name, c.advanced.ports.iter().map(|p| p.host).collect()))
        .collect()
}

#[tokio::test]
#[serial]
async fn closing_unpublishes_the_port_even_when_the_redeploy_fails() {
    for fail in ["pull", "run"] {
        request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
            let engine = FakeEngine::default();
            let t = admin_with_database_on(&mut server, &ctx, "db", engine.clone()).await;
            let _up = answer_health_checks(&ctx, "db").await;
            open(&server, &t, "db", "15432", true)
                .await
                .assert_status_see_other();
            // The open deploy ran: its container holds the host port.
            let deps = roolify::deploy::Deps::from_ctx(&ctx).unwrap();
            let last = |ctx: AppContext| async move {
                deployments::Entity::find()
                    .all(&ctx.db)
                    .await
                    .unwrap()
                    .last()
                    .unwrap()
                    .id
            };
            roolify::deploy::run(&deps, last(ctx.clone()).await)
                .await
                .unwrap();
            assert_eq!(
                published(&engine, "db")
                    .iter()
                    .map(|(_, p)| p.clone())
                    .collect::<Vec<_>>(),
                [vec![15432]],
                "{fail}"
            );

            match fail {
                "pull" => engine.fail_pull("registry down"),
                _ => engine.fail_run("no start"),
            }
            server
                .post("/apps/db/public-port/close")
                .form(&[("authenticity_token", t.as_str())])
                .await
                .assert_status_see_other();
            roolify::deploy::run(&deps, last(ctx.clone()).await)
                .await
                .unwrap();
            let d = deployments::Entity::find()
                .all(&ctx.db)
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(d.status, "failed", "{fail}");
            assert!(
                published(&engine, "db").iter().all(|(_, p)| p.is_empty()),
                "{fail}: {:?}",
                published(&engine, "db")
            );
            assert_eq!(db(&ctx, "db").await.public_port, None);
        })
        .await;
    }
}

#[tokio::test]
#[serial]
async fn the_card_stays_open_when_the_port_cannot_be_unpublished() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = FakeEngine::default();
        let t = admin_with_database_on(&mut server, &ctx, "db", engine.clone()).await;
        let _up = answer_health_checks(&ctx, "db").await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let deps = roolify::deploy::Deps::from_ctx(&ctx).unwrap();
        let id = deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .pop()
            .unwrap()
            .id;
        roolify::deploy::run(&deps, id).await.unwrap();
        engine.fail_remove("docker is down");
        let res = server
            .post("/apps/db/public-port/close")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(res.status_code().is_server_error(), "{}", res.status_code());
        assert_eq!(db(&ctx, "db").await.public_port, Some(15432));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn two_databases_cannot_hold_the_same_public_port() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        new_database(&server, &t, "db2").await;
        for (slug, ok) in [("db", true), ("db2", false)] {
            let mut row: apps::ActiveModel = db(&ctx, slug).await.into();
            row.public_port = Set(Some(15432));
            assert_eq!(row.update(&ctx.db).await.is_ok(), ok, "{slug}");
        }
    })
    .await;
}

/// Create an API token with `role` as the signed-in Admin.
async fn api_token(server: &TestServer, t: &str, role: &str) -> String {
    let html = server
        .post("/settings/api/tokens")
        .form(&[("authenticity_token", t), ("name", role), ("role", role)])
        .await
        .text();
    let start = html.find("rlf_").expect("token shown once");
    html[start..]
        .split(['<', '"', ' '])
        .next()
        .unwrap()
        .to_string()
}

/// Every way a Developer could change what reaches the database, each
/// returning its status.
async fn developer_changes(server: &TestServer, t: &str, token: &str) -> Vec<(&'static str, u16)> {
    let form = |extra: &[(&'static str, &'static str)]| {
        let mut f = vec![("authenticity_token", t.to_string())];
        f.extend(extra.iter().map(|(k, v)| (*k, (*v).to_string())));
        f
    };
    let auth = [("key", "POSTGRES_HOST_AUTH_METHOD"), ("value", "trust")];
    let mut out = Vec::new();
    let res = server
        .post("/apps/db/settings")
        .form(&form(&[
            ("image", "bitnami/postgresql:17"),
            ("port", "5432"),
        ]))
        .await;
    out.push(("image", res.status_code().as_u16()));
    let res = server
        .post("/apps/db/settings")
        .form(&form(&[
            ("image", "postgres:17-alpine"),
            ("port", "5432"),
            ("advanced", "tmpfs: ['/var/lib/postgresql/data']"),
        ]))
        .await;
    out.push(("tmpfs", res.status_code().as_u16()));
    let res = server
        .post("/apps/db/volumes")
        .form(&form(&[("name", "x"), ("mount_path", "/extra")]))
        .await;
    out.push(("volume", res.status_code().as_u16()));
    let res = server.post("/apps/db/env").form(&form(&auth)).await;
    out.push(("component variable", res.status_code().as_u16()));
    let res = server.post("/groups/db/env").form(&form(&auth)).await;
    out.push(("App variable", res.status_code().as_u16()));
    let res = server
        .post("/projects/default/environments/production/env")
        .form(&form(&auth))
        .await;
    out.push(("environment variable", res.status_code().as_u16()));
    let res = server
        .put("/api/apps/db/variables")
        .authorization_bearer(token)
        .json(&serde_json::json!({"key": "POSTGRES_HOST_AUTH_METHOD", "value": "trust"}))
        .await;
    out.push(("API variable", res.status_code().as_u16()));
    out
}

#[tokio::test]
#[serial]
async fn a_developer_changes_nothing_of_a_database_while_its_port_is_open() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        let token = api_token(&server, &t, "developer").await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let td = as_member(&mut server, &ctx, &dev).await;
        for (what, status) in developer_changes(&server, &td, &token).await {
            assert_eq!(status, 403, "{what}");
        }
        // Reveal is refused, and its button is gone.
        assert!(!server
            .get("/apps/db")
            .await
            .text()
            .contains("Reveal password"));
        let res = server.get("/apps/db/terminal").await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("The public port is open"));
        for path in ["/apps/db/delete", "/groups/db/clone"] {
            let res = server
                .post(path)
                .form(&[
                    ("authenticity_token", td.as_str()),
                    ("slug", "db2"),
                    ("environment", "production"),
                ])
                .await;
            assert_eq!(res.status_code(), 403, "{path}");
        }
        // Deploys, rollbacks and the password reveal need an Admin too.
        for path in [
            "/apps/db/deploy",
            "/apps/db/reveal",
            "/deployments/1/rollback",
        ] {
            let res = server
                .post(path)
                .form(&[("authenticity_token", td.as_str())])
                .await;
            assert_eq!(res.status_code(), 403, "{path}");
        }
        // Reading stays open.
        server.get("/apps/db").await.assert_status_ok();
        assert_eq!(db(&ctx, "db").await.image, "postgres:17-alpine");

        // Closed again, the same changes go through.
        let admin = roolify::models::users::Model::find_by_email(&ctx.db, "admin@example.com")
            .await
            .unwrap();
        let ta = as_member(&mut server, &ctx, &admin).await;
        server
            .post("/apps/db/public-port/close")
            .form(&[("authenticity_token", ta.as_str())])
            .await
            .assert_status_see_other();
        let td = as_member(&mut server, &ctx, &dev).await;
        assert!(server
            .get("/apps/db")
            .await
            .text()
            .contains("Reveal password"));
        for (what, status) in developer_changes(&server, &td, &token).await {
            assert!(status < 400, "{what}: {status}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_open_port_never_rolls_back_to_another_image() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        let app = db(&ctx, "db").await;
        // An earlier deploy ran a look-alike image.
        let old = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("succeeded".into()),
            image: Set("bitnami/postgresql:17".into()),
            container_name: Set(Some("roolify-db-0".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let before = deploy_count(&ctx).await;
        let res = server
            .post(&format!("/deployments/{}/rollback", old.id))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("only the official PostgreSQL image may run"));
        assert_eq!(deploy_count(&ctx).await, before);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_open_port_tells_the_admin_who_can_reach_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let page = server.get("/apps/db").await.text();
        assert!(page.contains(
            "Anyone who has seen this password can now reach the database from the internet. Change the password first if you are not sure who has."
        ));
        // A look-alike image is refused before the port opens.
        server
            .post("/apps/db/public-port/close")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let mut row: apps::ActiveModel = db(&ctx, "db").await.into();
        row.image = Set("bitnami/postgresql:17".into());
        row.update(&ctx.db).await.unwrap();
        let res = open(&server, &t, "db", "15432", true).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Only the official PostgreSQL image (postgres)"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn every_refusal_of_an_open_database_says_why() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db").await;
        // A refused open keeps the port the Admin typed.
        let res = open(&server, &t, "db", "16000", false).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("value=\"16000\""));
        let token = api_token(&server, &t, "developer").await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let td = as_member(&mut server, &ctx, &dev).await;
        let auth = [
            ("authenticity_token", td.as_str()),
            ("key", "POSTGRES_HOST_AUTH_METHOD"),
            ("value", "trust"),
        ];
        for path in [
            "/groups/db/env",
            "/projects/default/environments/production/env",
        ] {
            let res = server.post(path).form(&auth).await;
            assert_eq!(res.status_code(), 403, "{path}");
            assert!(res.text().contains("The public port is open"), "{path}");
        }
        let res = server
            .put("/api/apps/db/variables")
            .authorization_bearer(&token)
            .json(&serde_json::json!({"key": "X", "value": "y"}))
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("The public port is open"));
    })
    .await;
}

/// Server `edge` at 198.51.100.9, reached through a fake connector.
async fn edge(ctx: &AppContext) -> roolify::models::servers::Model {
    ctx.shared_store
        .insert::<Arc<dyn roolify::servers::Connector>>(Arc::new(
            super::fakes::fake_connector::FakeConnector::default(),
        ));
    let key: SecretKey = ctx.shared_store.get().unwrap();
    roolify::models::servers::create(
        &ctx.db,
        &key,
        &roolify::models::servers::NewServer {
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

/// A new database on server `s`, moved there before its first deploy.
async fn database_on(server: &TestServer, t: &str, slug: &str, s: i64) {
    new_database(server, t, slug).await;
    server
        .post(&format!("/groups/{slug}/server"))
        .form(&[("authenticity_token", t), ("server", &s.to_string())])
        .await
        .assert_status_see_other();
}

#[tokio::test]
#[serial]
async fn a_public_port_is_unique_on_its_server_only() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db-a").await;
        let s = edge(&ctx).await;
        database_on(&server, &t, "db-b", s.id).await;
        database_on(&server, &t, "db-c", s.id).await;
        open(&server, &t, "db-a", "15432", true)
            .await
            .assert_status_see_other();
        // Another server may use the same port.
        open(&server, &t, "db-b", "15432", true)
            .await
            .assert_status_see_other();
        assert_eq!(db(&ctx, "db-b").await.public_port, Some(15432));
        // The same server may not.
        let res = open(&server, &t, "db-c", "15432", true).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("already published by db-b"));
        // Nor behind the form's back.
        let mut row: apps::ActiveModel = db(&ctx, "db-c").await.into();
        row.public_port = Set(Some(15432));
        assert!(row.update(&ctx.db).await.is_err());
        // An App with an open port stays on its server.
        new_database(&server, &t, "db-d").await;
        open(&server, &t, "db-d", "15433", true)
            .await
            .assert_status_see_other();
        let res = server
            .post("/groups/db-d/server")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("server", &s.id.to_string()),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Close its public port"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_card_shows_the_address_of_the_apps_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db-a").await;
        let s = edge(&ctx).await;
        database_on(&server, &t, "db-b", s.id).await;
        open(&server, &t, "db-b", "15432", true)
            .await
            .assert_status_see_other();
        assert!(server
            .get("/apps/db-b")
            .await
            .text()
            .contains("198.51.100.9:15432"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_database_refusal_of_a_taken_port_reads_as_taken() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db-a").await;
        new_database(&server, &t, "db-b").await;
        // Past the form's own check, as when two Admins open it at once.
        let mut row: apps::ActiveModel = db(&ctx, "db-a").await.into();
        row.public_port = Set(Some(15432));
        row.update(&ctx.db).await.unwrap();
        let mut row: apps::ActiveModel = db(&ctx, "db-b").await.into();
        row.public_port = Set(Some(15432));
        let e = row.update(&ctx.db).await.unwrap_err();
        assert!(roolify::models::databases::port_taken(&e), "{e}");
        assert!(!roolify::models::databases::port_taken(
            &sea_orm::DbErr::Custom("public port".into())
        ));
    })
    .await;
}

/// Whether the schema has an object named `name` (index or trigger).
async fn has_object(ctx: &AppContext, name: &str) -> bool {
    use sea_orm::{ConnectionTrait, Statement};
    ctx.db
        .query_one_raw(Statement::from_string(
            ctx.db.get_database_backend(),
            format!("SELECT COUNT(*) AS n FROM sqlite_master WHERE name = '{name}'"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap()
        > 0
}

#[tokio::test]
#[serial]
async fn rolling_back_per_server_ports_keeps_them_while_two_servers_share_one() {
    use migration::{Migrator, MigratorTrait};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = admin_with_database(&mut server, &ctx, "db-a").await;
        let s = edge(&ctx).await;
        database_on(&server, &t, "db-b", s.id).await;
        for slug in ["db-a", "db-b"] {
            open(&server, &t, slug, "15432", true)
                .await
                .assert_status_see_other();
        }
        let steps = || async {
            let applied = Migrator::get_applied_migrations(&ctx.db).await.unwrap();
            let at = applied
                .iter()
                .position(|m| m.name() == "m20261212_000009_public_port_per_server")
                .unwrap();
            u32::try_from(applied.len() - at).unwrap()
        };
        // Two servers share 15432: a panel-wide index cannot come back.
        Migrator::down(&ctx.db, Some(steps().await)).await.unwrap();
        assert!(has_object(&ctx, "apps_public_port_per_server").await);
        assert!(!has_object(&ctx, "apps_public_port").await);
        Migrator::up(&ctx.db, None).await.unwrap();
        assert!(has_object(&ctx, "apps_public_port_per_server").await);
        // A full rollback goes past the column's own migration too.
        let applied = Migrator::get_applied_migrations(&ctx.db).await.unwrap();
        let at = applied
            .iter()
            .position(|m| m.name() == "m20261211_000009_public_db_port")
            .unwrap();
        Migrator::down(&ctx.db, Some(u32::try_from(applied.len() - at).unwrap()))
            .await
            .unwrap();
        assert!(!has_object(&ctx, "apps_public_port_per_server").await);
        Migrator::up(&ctx.db, None).await.unwrap();
        assert!(has_object(&ctx, "apps_public_port_per_server").await);
        for slug in ["db-a", "db-b"] {
            let mut row: apps::ActiveModel = db(&ctx, slug).await.into();
            row.public_port = Set(Some(15432));
            row.update(&ctx.db).await.unwrap();
        }

        // Once they no longer share it, the rollback is the old index.
        let mut row: apps::ActiveModel = db(&ctx, "db-b").await.into();
        row.public_port = Set(None);
        row.update(&ctx.db).await.unwrap();
        Migrator::down(&ctx.db, Some(steps().await)).await.unwrap();
        assert!(!has_object(&ctx, "apps_public_port_per_server").await);
        assert!(has_object(&ctx, "apps_public_port").await);
        Migrator::up(&ctx.db, None).await.unwrap();
        assert!(has_object(&ctx, "apps_public_port_per_server").await);
        assert!(!has_object(&ctx, "apps_public_port").await);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn closing_the_port_holds_the_component_so_a_deploy_waits() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = FakeEngine::default();
        let t = admin_with_database_on(&mut server, &ctx, "db", engine.clone()).await;
        open(&server, &t, "db", "15432", true)
            .await
            .assert_status_see_other();
        let id = db(&ctx, "db").await.id;
        engine.add(roolify::engine::ContainerSpec {
            name: "roolify-db-9".into(),
            labels: [("roolify.app".to_string(), "db".to_string())].into(),
            ..Default::default()
        });
        let gate = engine.hold_stop("roolify-db-9");
        let wait = std::time::Duration::from_millis(200);
        let close = async {
            server
                .post("/apps/db/public-port/close")
                .form(&[("authenticity_token", t.as_str())])
                .await
        };
        let check = async {
            for _ in 0..500 {
                if engine
                    .calls()
                    .iter()
                    .any(|c| c.starts_with("stop_graceful roolify-db-9"))
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(
                tokio::time::timeout(wait, roolify::runtime::hold(&[id]))
                    .await
                    .is_err(),
                "a deploy could start while the port was being closed"
            );
            gate.notify_one();
        };
        let (res, ()) = tokio::join!(close, check);
        res.assert_status_see_other();
        assert!(tokio::time::timeout(wait, roolify::runtime::hold(&[id]))
            .await
            .is_ok());
    })
    .await;
}
