//! A server's Swarm page and a component's replicas.
use super::fakes::alone::Alone;
use std::{collections::BTreeMap, sync::Arc};

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{app_groups, apps, deployments},
        servers::{self, NewServer},
        users::{Model, RegisterParams, Role},
    },
    proxy::Proxy,
    secrets::SecretKey,
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::{
    fakes::{
        fake_connector::FakeConnector,
        fake_engine::{FakeEngine, FAKE_JOIN_TOKEN},
        fake_proxy::FakeProxy,
    },
    support::{config, signed_in},
};

fn form<'a>(token: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", token)];
    f.extend_from_slice(fields);
    f
}

/// A fake connector in the shared store and server "edge".
async fn edge(ctx: &AppContext) -> (FakeConnector, servers::Model) {
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(FakeEngine::default()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
    let key: SecretKey = ctx.shared_store.get().unwrap();
    let server = servers::create(
        &ctx.db,
        &key,
        &NewServer {
            name: "edge".into(),
            host: "203.0.113.7".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap();
    (connector, server)
}

/// Component `slug` in an App of its own on `server`.
async fn on_server(
    ctx: &AppContext,
    server: &servers::Model,
    slug: &str,
    git: bool,
) -> apps::Model {
    let app = apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("ghcr.io/acme/web:1".into()),
        git_url: Set(git.then(|| "https://github.com/acme/web.git".to_string())),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(server.id));
    g.update(&ctx.db).await.unwrap();
    app
}

#[tokio::test]
#[serial]
async fn an_admin_turns_on_swarm_and_gets_the_join_command_and_the_nodes() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (connector, edge) = edge(&ctx).await;
        let url = format!("/settings/servers/{}/swarm", edge.id);
        let page = server.get(&url).await.text();
        assert!(
            page.contains(&format!("href=\"{url}/on\" data-drawer")),
            "{page}"
        );
        assert!(!page.contains(FAKE_JOIN_TOKEN));
        let on = server.get(&format!("{url}/on")).await.text();
        assert!(on.contains("Turn on Swarm</button>"), "{on}");

        server
            .post(&url)
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        assert!(connector
            .engine(edge.id)
            .calls()
            .contains(&"swarm_init 203.0.113.7".to_string()));
        let res = server.get(&url).await;
        // The token must not stay in a browser or proxy cache.
        assert_eq!(res.header("cache-control"), "no-store");
        let page = res.text();
        assert!(
            page.contains(&format!(
                "docker swarm join --token {FAKE_JOIN_TOKEN} 203.0.113.7:2377"
            )),
            "{page}"
        );
        assert!(
            page.contains("manager-1") && page.contains("ready"),
            "{page}"
        );
        // A worker must not carry a Roolify server's leftovers.
        assert!(page.contains("Add only a clean Docker host"), "{page}");
        assert!(!page.contains("Turn on Swarm</button>"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_never_sees_the_join_token_or_turns_on_swarm() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (connector, edge) = edge(&ctx).await;
        let mut s: servers::ActiveModel = edge.clone().into();
        s.swarm = Set(true);
        s.update(&ctx.db).await.unwrap();
        connector
            .engine(edge.id)
            .set_swarm("203.0.113.7", Vec::new());
        let dev = Model::create_member(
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
        let url = format!("/settings/servers/{}/swarm", edge.id);
        let res = server.get(&url).await;
        assert_eq!(res.status_code(), 403);
        assert!(!res.text().contains(FAKE_JOIN_TOKEN));
        let res = server.post(&url).await;
        assert_eq!(res.status_code(), 403);
        assert!(connector.engine(edge.id).calls().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn swarm_is_refused_while_an_app_runs_on_the_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (connector, edge) = edge(&ctx).await;
        on_server(&ctx, &edge, "shop", false).await;
        let res = server
            .post(&format!("/settings/servers/{}/swarm", edge.id))
            .form(&form(&t, &[]))
            .await;
        assert_eq!(res.status_code(), 422);
        let text = res.text();
        assert!(
            text.contains("before the server runs any App") && text.contains("shop"),
            "{text}"
        );
        assert!(connector.engine(edge.id).calls().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_on_a_swarm_server_takes_replicas_or_says_why_it_cannot() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, edge) = edge(&ctx).await;
        let web = on_server(&ctx, &edge, "web", false).await;
        let built = on_server(&ctx, &edge, "built", true).await;
        // Before Swarm, nothing about it shows.
        let page = server.get("/apps/web/settings").await.text();
        assert!(!page.contains("name=\"replicas\""));
        let mut s: servers::ActiveModel = edge.into();
        s.swarm = Set(true);
        s.update(&ctx.db).await.unwrap();

        let page = server.get("/apps/web/settings").await.text();
        assert!(page.contains("Runs as a Swarm service"), "{page}");
        assert!(page.contains("name=\"replicas\""));
        let page = server.get("/apps/built/settings").await.text();
        assert!(page.contains("worker nodes cannot pull it"), "{page}");
        assert!(!page.contains("name=\"replicas\""));

        let fields = [
            ("slug", "web"),
            ("image", "ghcr.io/acme/web:1"),
            ("port", "80"),
        ];
        let mut bad = fields.to_vec();
        bad.push(("replicas", "0"));
        let res = server
            .post("/apps/web/settings")
            .form(&form(&t, &bad))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Replicas is 1 to 20"));
        let mut good = fields.to_vec();
        good.push(("replicas", "3"));
        server
            .post("/apps/web/settings")
            .form(&form(&t, &good))
            .await
            .assert_status_see_other();
        let saved = apps::Entity::find_by_id(web.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.replicas, 3);
        assert_eq!(built.replicas, 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_a_component_on_a_swarm_server_removes_its_service() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (connector, edge) = edge(&ctx).await;
        let mut s: servers::ActiveModel = edge.clone().into();
        s.swarm = Set(true);
        s.update(&ctx.db).await.unwrap();
        let web = on_server(&ctx, &edge, "web", false).await;
        let d = deployments::ActiveModel {
            app_id: Set(web.id),
            status: Set("succeeded".into()),
            image: Set("ghcr.io/acme/web:1".into()),
            container_name: Set(Some("web".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let mut a: apps::ActiveModel = web.into();
        a.current_deployment_id = Set(Some(d.id));
        a.update(&ctx.db).await.unwrap();
        let engine = connector.engine(edge.id);
        engine
            .run_service(
                &ContainerSpec {
                    name: "web".into(),
                    labels: BTreeMap::from([("roolify.app".into(), "web".into())]),
                    ..ContainerSpec::default()
                },
                2,
                1,
                None,
            )
            .await
            .unwrap();
        server
            .post("/apps/web/delete")
            .add_header("HX-Request", "true")
            .form(&form(&t, &[]))
            .await
            .assert_status_ok();
        assert!(engine.service("web").is_none());
        assert!(engine.calls().contains(&"remove_service web".to_string()));
    })
    .await;
}
