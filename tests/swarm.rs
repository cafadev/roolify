//! Docker Swarm: which components run as services, the service Docker
//! gets, the deploy that waits for its replicas, and turning Swarm on.
mod support;

use std::{collections::BTreeMap, sync::Arc};
use support::alone::Alone;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    advanced::Advanced,
    app::App,
    deploy::{self, Deps},
    engine::{
        network_fix, network_request, service_spec, ContainerSpec, Engine, NetworkFix,
        ServiceState, SwarmState,
    },
    models::{
        _entities::{app_groups, apps, deployments},
        deployment_logs,
        servers::{self, NewServer},
    },
    proxy::Proxy,
    secrets::SecretKey,
    servers::Connector,
    swarm,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{
    fake_connector::FakeConnector,
    fake_engine::{FakeEngine, FAKE_JOIN_TOKEN},
    fake_proxy::FakeProxy,
};

/// A saved component of `kind` and `role`.
async fn component(ctx: &AppContext, slug: &str, kind: &str, role: &str) -> apps::Model {
    apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img:1".into()),
        kind: Set(kind.into()),
        role: Set(role.into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn an_image_component_runs_as_a_service_and_the_rest_say_why_not() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let none = Advanced::default();
    for role in ["public", "internal", "worker"] {
        let c = component(&ctx, role, "app", role).await;
        assert_eq!(
            swarm::container_reason(&c, false, false, &none),
            None,
            "{role}"
        );
    }
    let reason = |app: &apps::Model, built: bool, binds: bool, a: &Advanced| {
        swarm::container_reason(app, built, binds, a).expect("stays a container")
    };
    let web = component(&ctx, "web", "app", "public").await;
    let stack = component(&ctx, "stack", "compose", "public").await;
    let db = component(&ctx, "db", "postgres", "internal").await;
    let job = component(&ctx, "job", "app", "job").await;
    assert!(reason(&stack, false, false, &none).contains("Compose"));
    assert!(reason(&db, false, false, &none).contains("database"));
    assert!(reason(&job, false, false, &none).contains("job"));
    assert!(reason(&web, true, false, &none).contains("built"));
    assert!(reason(&web, false, true, &none).contains("volumes"));
    let ports = Advanced {
        ports: vec![roolify::advanced::PortMap {
            host: 5432,
            container: 5432,
            udp: false,
        }],
        ..Advanced::default()
    };
    assert!(reason(&web, false, false, &ports).contains("ports"));
    let one = apps::Model {
        one_at_a_time: true,
        ..web.clone()
    };
    assert!(reason(&one, false, false, &none).contains("One at a time"));
    let tmpfs = Advanced {
        tmpfs: vec!["/tmp".into()],
        ..Advanced::default()
    };
    assert!(reason(&web, false, false, &tmpfs).contains("tmpfs"));
}

#[test]
fn a_git_build_is_built_here_and_a_registry_image_is_not() {
    assert!(swarm::built_here("roolify/shop:42"));
    assert!(!swarm::built_here("ghcr.io/acme/shop:1"));
    assert!(!swarm::built_here("nginx"));
}

#[test]
fn the_join_command_names_the_token_and_the_manager() {
    let s = SwarmState {
        token: "SWMTKN-1-abc".into(),
        addr: "203.0.113.7:2377".into(),
        nodes: Vec::new(),
    };
    assert_eq!(
        swarm::join_command(&s),
        "docker swarm join --token SWMTKN-1-abc 203.0.113.7:2377"
    );
}

#[test]
fn a_swarm_manager_makes_attachable_overlays_and_others_bridges() {
    let o = network_request("roolify", true);
    assert_eq!(o.driver.as_deref(), Some("overlay"));
    assert_eq!(o.attachable, Some(true));
    // Nodes often talk over the internet: VXLAN between them is encrypted.
    assert!(o.options.unwrap().contains_key("encrypted"));
    let b = network_request("roolify", false);
    assert_eq!(b.driver.as_deref(), Some("bridge"));
    assert_eq!(b.attachable, None);
}

#[test]
fn a_local_network_with_a_panel_name_is_replaced_on_a_swarm_server_or_refused() {
    let none: Vec<String> = Vec::new();
    // Missing: made. Found off Swarm: kept, as always.
    assert_eq!(network_fix("roolify-app-5", true, None), NetworkFix::Create);
    assert_eq!(
        network_fix("roolify-app-5", false, Some(("bridge", "local", &none))),
        NetworkFix::Keep
    );
    // On a Swarm server an overlay is what services need.
    assert_eq!(
        network_fix("roolify-app-5", true, Some(("overlay", "swarm", &none))),
        NetworkFix::Keep
    );
    // A leftover bridge nobody uses is replaced by an overlay.
    assert_eq!(
        network_fix("roolify-app-5", true, Some(("bridge", "local", &none))),
        NetworkFix::Replace
    );
    // One in use is not touched: the deploy fails and says why.
    let used = vec!["roolify-caddy".to_string()];
    match network_fix("roolify", true, Some(("bridge", "local", &used))) {
        NetworkFix::Refuse(why) => {
            assert!(
                why.contains("roolify") && why.contains("roolify-caddy"),
                "{why}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_service_starts_new_tasks_first_rolls_back_and_leaves_its_tasks_to_swarm() {
    use bollard::models::{
        ServiceSpecUpdateConfigFailureActionEnum as Failure,
        ServiceSpecUpdateConfigOrderEnum as Order,
    };
    let spec = ContainerSpec {
        name: "shop-web".into(),
        image: "ghcr.io/acme/shop:1".into(),
        env: vec![("PORT".into(), "8080".into())],
        labels: BTreeMap::from([("roolify.app".into(), "shop-web".into())]),
        network: "roolify".into(),
        aliases: vec!["shop-web".into()],
        extra_networks: vec![("roolify-app-3".into(), vec!["web".into()])],
        cmd: Some(vec!["serve".into()]),
        advanced: Advanced {
            entrypoint: Some(vec!["/bin/app".into()]),
            mem_limit: Some(256 << 20),
            nano_cpus: Some(500_000_000),
            healthcheck: Some(roolify::advanced::Health {
                test: vec!["CMD".into(), "true".into()],
                interval_secs: 5,
                timeout_secs: 2,
                retries: 3,
                start_secs: 1,
            }),
            ..Advanced::default()
        },
        ..ContainerSpec::default()
    };
    let spec = ContainerSpec {
        stop_grace_secs: Some(45),
        ..spec
    };
    let s = service_spec(&spec, 3, 7);
    assert_eq!(s.name.as_deref(), Some("shop-web"));
    assert_eq!(
        s.mode.unwrap().replicated.unwrap().replicas,
        Some(3),
        "replicas"
    );
    let u = s.update_config.unwrap();
    assert_eq!(u.order, Some(Order::START_FIRST));
    assert_eq!(u.failure_action, Some(Failure::ROLLBACK));
    assert_eq!(
        s.labels.unwrap().get("roolify.app").map(String::as_str),
        Some("shop-web")
    );
    let t = s.task_template.unwrap();
    assert_eq!(t.force_update, Some(7));
    // Logs are capped like every container's.
    let logs = t.log_driver.clone().unwrap();
    assert_eq!(logs.name.as_deref(), Some("json-file"));
    let opts = logs.options.unwrap();
    for (k, v) in roolify::engine::LOG_OPTS {
        assert_eq!(opts.get(k).map(String::as_str), Some(v), "{k}");
    }
    let c = t.container_spec.unwrap();
    assert_eq!(c.stop_grace_period, Some(45_000_000_000));
    let labels = c.labels.unwrap();
    assert!(!labels.contains_key("roolify.app"), "{labels:?}");
    assert_eq!(
        labels.get("roolify.service").map(String::as_str),
        Some("shop-web")
    );
    assert_eq!(c.image.as_deref(), Some("ghcr.io/acme/shop:1"));
    assert_eq!(c.command, Some(vec!["/bin/app".to_string()]));
    assert_eq!(c.args, Some(vec!["serve".to_string()]));
    assert_eq!(c.env, Some(vec!["PORT=8080".to_string()]));
    assert!(c.healthcheck.is_some());
    let limits = t.resources.unwrap().limits.unwrap();
    assert_eq!(limits.memory_bytes, Some(256 << 20));
    assert_eq!(limits.nano_cpus, Some(500_000_000));
    let nets: Vec<_> = t
        .networks
        .unwrap()
        .into_iter()
        .map(|n| (n.target.unwrap(), n.aliases.unwrap_or_default()))
        .collect();
    assert_eq!(
        nets,
        vec![
            ("roolify".to_string(), vec!["shop-web".to_string()]),
            ("roolify-app-3".to_string(), vec!["web".to_string()]),
        ]
    );
}

struct World {
    ctx: AppContext,
    engine: FakeEngine,
    proxy: FakeProxy,
    connector: FakeConnector,
    server: servers::Model,
    app_id: i64,
}

async fn new_server(ctx: &AppContext, name: &str) -> servers::Model {
    let key: SecretKey = ctx.shared_store.get().unwrap();
    servers::create(
        &ctx.db,
        &key,
        &NewServer {
            name: name.into(),
            host: "203.0.113.7".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap()
}

async fn place(ctx: &AppContext, app: &apps::Model, server: &servers::Model) {
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(server.id));
    g.update(&ctx.db).await.unwrap();
}

/// Component "blog" (image `img:1`, 3 replicas) on server "edge", serving
/// deployment 1 as container roolify-blog-1, from before Swarm.
async fn world(swarm_on: bool) -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let mut server = new_server(&ctx, "edge").await;
    if swarm_on {
        let mut s: servers::ActiveModel = server.into();
        s.swarm = Set(true);
        server = s.update(&ctx.db).await.unwrap();
    }
    let engine = connector.engine(server.id);
    let proxy = connector.proxy(server.id);
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(8080),
        replicas: Set(3),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    place(&ctx, &app, &server).await;
    let d1 = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img:0".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.clone().into();
    a.current_deployment_id = Set(Some(d1.id));
    a.update(&ctx.db).await.unwrap();
    engine.add(ContainerSpec {
        name: "roolify-blog-1".into(),
        image: "img:0".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog".into())]),
        network: "roolify".into(),
        ..ContainerSpec::default()
    });
    World {
        ctx,
        engine,
        proxy,
        connector,
        server,
        app_id: app.id,
    }
}

/// The panel's deps aimed at the server, as a deploy gets them.
fn deps(w: &World) -> Deps {
    Deps {
        engine: Arc::new(w.engine.clone()),
        proxy: Arc::new(w.proxy.clone()) as Arc<dyn Proxy>,
        server: Some(w.server.clone()),
        ..Deps::from_ctx(&w.ctx).unwrap()
    }
}

async fn deployment(ctx: &AppContext, id: i64) -> deployments::Model {
    deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

async fn current(ctx: &AppContext, id: i64) -> Option<i64> {
    apps::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .current_deployment_id
}

async fn logs(ctx: &AppContext, id: i64) -> String {
    deployment_logs::since(&ctx.db, id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
#[serial]
async fn on_a_swarm_server_an_image_component_deploys_as_a_service_with_its_replicas() {
    let w = world(true).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    // From the panel's deps, as the deploy worker starts: the deploy
    // aims them at the App's server itself.
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(d.container_name.as_deref(), Some("blog"));
    assert_eq!(current(&w.ctx, w.app_id).await, Some(id));
    let (spec, replicas) = w.engine.service("blog").expect("a service");
    assert_eq!(replicas, 3);
    assert_eq!(spec.image, "img:1");
    assert_eq!(spec.network, "roolify");
    // Caddy dials the service name: Swarm spreads it over the replicas.
    assert!(w
        .proxy
        .configs()
        .last()
        .unwrap()
        .to_string()
        .contains("blog:8080"));
    let calls = w.engine.calls();
    assert!(!calls.iter().any(|c| c.starts_with("run ")), "{calls:?}");
    // The container it ran as before is gone; the service stays.
    assert!(w.engine.container("roolify-blog-1").is_none(), "{calls:?}");
    assert!(!logs(&w.ctx, id).await.contains(FAKE_JOIN_TOKEN));
}

#[tokio::test]
#[serial]
async fn a_new_service_whose_replicas_never_all_run_is_removed() {
    let w = world(true).await;
    w.engine.set_service_states(&[ServiceState {
        running: 1,
        settled: false,
        failed: None,
        ..ServiceState::default()
    }]);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let _ = deploy::run(&deps(&w), id).await;

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert!(
        d.error
            .as_deref()
            .unwrap_or_default()
            .contains("1 of 3 replicas"),
        "{:?}",
        d.error
    );
    // This deploy made the service: it goes, and the container from
    // before keeps serving.
    let calls = w.engine.calls();
    assert!(
        calls.contains(&"remove_service blog".to_string()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"undo_service blog".to_string()),
        "{calls:?}"
    );
    assert!(w.engine.service("blog").is_none());
    assert_ne!(current(&w.ctx, w.app_id).await, Some(id));
    assert!(w.engine.container("roolify-blog-1").is_some());
}

#[tokio::test]
#[serial]
async fn a_rejected_replica_fails_the_deploy_with_dockers_reason() {
    let w = world(true).await;
    w.engine.set_service_states(&[ServiceState {
        running: 2,
        settled: false,
        rejected: Some(
            "invalid config for network roolify: no configured subnet contains IP address".into(),
        ),
        ..ServiceState::default()
    }]);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let _ = deploy::run(&deps(&w), id).await;

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    let error = d.error.unwrap_or_default();
    assert!(
        error.contains("rejected") && error.contains("no configured subnet"),
        "{error}"
    );
    assert_ne!(current(&w.ctx, w.app_id).await, Some(id));
}

#[tokio::test]
#[serial]
async fn replicas_swarm_cannot_place_fail_the_deploy_with_swarms_reason() {
    let w = world(true).await;
    w.engine.set_service_states(&[ServiceState {
        running: 1,
        settled: false,
        waiting: Some("no suitable node (1 node not available for new tasks)".into()),
        ..ServiceState::default()
    }]);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let _ = deploy::run(&deps(&w), id).await;

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    let error = d.error.unwrap_or_default();
    assert!(
        error.contains("1 of 3") && error.contains("no suitable node"),
        "{error}"
    );
}

#[tokio::test]
#[serial]
async fn an_existing_service_whose_replicas_never_all_run_goes_back_to_its_previous_version() {
    let w = world(true).await;
    w.engine.add_service(&ContainerSpec {
        name: "blog".into(),
        image: "img:0".into(),
        ..ContainerSpec::default()
    });
    w.engine.set_service_states(&[ServiceState {
        running: 1,
        settled: false,
        failed: None,
        ..ServiceState::default()
    }]);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let _ = deploy::run(&deps(&w), id).await;

    assert_eq!(deployment(&w.ctx, id).await.status, "failed");
    let calls = w.engine.calls();
    assert!(
        calls.contains(&"undo_service blog".to_string()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"remove_service blog".to_string()),
        "{calls:?}"
    );
    assert!(w.engine.service("blog").is_some());
}

#[tokio::test]
#[serial]
async fn an_update_swarm_rolls_back_fails_the_deploy_and_leaves_the_service_to_swarm() {
    let w = world(true).await;
    w.engine.add_service(&ContainerSpec {
        name: "blog".into(),
        image: "img:0".into(),
        ..ContainerSpec::default()
    });
    w.engine.set_service_states(&[ServiceState {
        running: 0,
        settled: false,
        failed: Some("update paused due to failure".into()),
        ..ServiceState::default()
    }]);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let _ = deploy::run(&deps(&w), id).await;

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert!(
        d.error
            .as_deref()
            .unwrap_or_default()
            .contains("update paused"),
        "{:?}",
        d.error
    );
    // Swarm already went back to the version that served: the panel
    // neither rolls back again nor removes anything.
    let calls = w.engine.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c == "undo_service blog" || c == "remove_service blog"),
        "{calls:?}"
    );
    assert!(w.engine.service("blog").is_some());
}

#[tokio::test]
#[serial]
async fn every_deploy_of_the_same_image_starts_new_tasks() {
    let w = world(true).await;
    let first = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), first).await.unwrap();
    let second = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), second).await.unwrap();

    let runs: Vec<String> = w
        .engine
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("run_service blog"))
        .collect();
    assert_eq!(
        runs,
        vec![
            format!("run_service blog x3 gen {first}"),
            format!("run_service blog x3 gen {second}"),
        ]
    );
    // The component's grace period reaches Swarm.
    assert_eq!(
        w.engine.service("blog").unwrap().0.stop_grace_secs,
        Some(30)
    );
    // And its logs are capped like every container's.
    let logs = w.engine.service_log_driver("blog").unwrap();
    assert_eq!(logs.name.as_deref(), Some("json-file"));
    assert_eq!(
        logs.options.unwrap().get("max-size").map(String::as_str),
        Some("10m")
    );
}

#[tokio::test]
#[serial]
async fn a_rollback_puts_the_previous_image_back_on_the_service() {
    let w = world(true).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), id).await.unwrap();
    let back = deployments::ActiveModel {
        app_id: Set(w.app_id),
        status: Set("queued".into()),
        image: Set("img:0".into()),
        source: Set("rollback".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    deploy::run(&deps(&w), back.id).await.unwrap();

    assert_eq!(deployment(&w.ctx, back.id).await.status, "succeeded");
    assert_eq!(w.engine.service("blog").unwrap().0.image, "img:0");
    assert_eq!(current(&w.ctx, w.app_id).await, Some(back.id));
}

#[tokio::test]
#[serial]
async fn a_component_that_cannot_be_a_service_stays_a_container_on_the_manager() {
    let w = world(true).await;
    let mut a: apps::ActiveModel = apps::Entity::find_by_id(w.app_id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    a.one_at_a_time = Set(true);
    a.port = Set(0);
    a.update(&w.ctx.db).await.unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), id).await.unwrap();

    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(w.engine.service("blog").is_none());
    assert!(w
        .engine
        .calls()
        .iter()
        .any(|c| c.starts_with("run roolify-blog-")));
}

#[tokio::test]
#[serial]
async fn a_component_that_stops_being_a_service_loses_its_service_before_its_container_starts() {
    let w = world(true).await;
    w.engine.add_service(&ContainerSpec {
        name: "blog".into(),
        image: "img:0".into(),
        ..ContainerSpec::default()
    });
    let mut a: apps::ActiveModel = apps::Entity::find_by_id(w.app_id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    a.one_at_a_time = Set(true);
    a.port = Set(0);
    a.update(&w.ctx.db).await.unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), id).await.unwrap();

    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(w.engine.service("blog").is_none());
    let calls = w.engine.calls();
    let removed = calls.iter().position(|c| c == "remove_service blog");
    let ran = calls
        .iter()
        .position(|c| c.starts_with("run roolify-blog-"));
    assert!(removed.is_some() && removed < ran, "{calls:?}");
}

#[tokio::test]
#[serial]
async fn a_server_without_swarm_deploys_containers_as_before() {
    let w = world(false).await;
    let mut a: apps::ActiveModel = apps::Entity::find_by_id(w.app_id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    a.port = Set(0);
    a.update(&w.ctx.db).await.unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&deps(&w), id).await.unwrap();

    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(w.engine.service("blog").is_none());
    assert!(!w.engine.calls().iter().any(|c| c.contains("service")));
}

#[tokio::test]
#[serial]
async fn turning_on_swarm_makes_a_manager_and_rebuilds_caddy_on_an_overlay() {
    let w = world(false).await;
    let idle = new_server(&w.ctx, "idle").await;
    let panel = Deps::from_ctx(&w.ctx).unwrap();
    swarm::turn_on(&panel, &idle).await.unwrap();

    let engine = w.connector.engine(idle.id);
    let calls = engine.calls();
    assert_eq!(calls[0], "swarm_init 203.0.113.7", "{calls:?}");
    // Leftover per-App bridges from before go: services cannot join them.
    assert!(
        calls.contains(&"remove_unused_networks roolify-app-".to_string()),
        "{calls:?}"
    );
    // Caddy goes, then comes back on the network made again.
    let removed = calls.iter().position(|c| c == "remove roolify-caddy");
    let ran = calls.iter().rposition(|c| c == "run roolify-caddy");
    assert!(removed.is_some() && removed < ran, "{calls:?}");
    assert!(
        calls.contains(&"ensure_network roolify".to_string()),
        "{calls:?}"
    );
    let s = servers::Entity::find_by_id(idle.id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert!(s.swarm);
    let state = engine.swarm().await.unwrap().unwrap();
    assert_eq!(state.nodes[0].role, "manager");
    // Running it again is harmless.
    swarm::turn_on(&panel, &s).await.unwrap();
}

#[tokio::test]
#[serial]
async fn swarm_needs_a_server_saved_by_its_ip_address() {
    let w = world(false).await;
    let mut named: servers::ActiveModel = new_server(&w.ctx, "named").await.into();
    named.host = Set("box.example.com".into());
    let named = named.update(&w.ctx.db).await.unwrap();
    let panel = Deps::from_ctx(&w.ctx).unwrap();
    let err = swarm::turn_on(&panel, &named).await.unwrap_err();
    assert!(err.to_string().contains("IP address"), "{err}");
    assert!(w.connector.engine(named.id).calls().is_empty());
}

#[tokio::test]
#[serial]
async fn a_server_whose_caddy_does_not_come_back_is_not_marked_swarm() {
    let w = world(false).await;
    let idle = new_server(&w.ctx, "idle").await;
    w.connector
        .engine(idle.id)
        .fail_run("no space left on device");
    let panel = Deps::from_ctx(&w.ctx).unwrap();
    let err = swarm::turn_on(&panel, &idle).await.unwrap_err();
    assert!(err.to_string().contains("Turn on Swarm again"), "{err}");
    let s = servers::Entity::find_by_id(idle.id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert!(!s.swarm);
}

#[tokio::test]
#[serial]
async fn swarm_is_refused_on_a_server_that_already_runs_an_app() {
    let w = world(false).await;
    let panel = Deps::from_ctx(&w.ctx).unwrap();
    let err = swarm::turn_on(&panel, &w.server).await.unwrap_err();
    assert!(err.to_string().contains("blog"), "{err}");
    assert!(w
        .engine
        .calls()
        .iter()
        .all(|c| !c.starts_with("swarm_init")));
    let s = servers::Entity::find_by_id(w.server.id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert!(!s.swarm);
}
