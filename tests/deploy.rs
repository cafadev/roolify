mod support;

use std::{collections::BTreeMap, sync::Arc};
use support::alone::Alone;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    builder::Builder,
    deploy::{self, Deps},
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{apps, deployments, env_vars},
        deployment_logs,
    },
    proxy::Proxy,
    secrets::SecretKey,
    servers::Connector,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{
    fake_builder::{self, FakeBuilder},
    fake_connector::FakeConnector,
    fake_engine::FakeEngine,
    fake_proxy::FakeProxy,
};

struct World {
    ctx: AppContext,
    engine: FakeEngine,
    proxy: FakeProxy,
    port: u16,
    app_id: i64,
}

/// A port where an HTTP server answers 200 to everything.
async fn healthy_port() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let router = axum::Router::new().fallback(|| async { "ok" });
    tokio::spawn(async move { axum::serve(l, router).await });
    port
}

/// A port nothing listens on.
fn dead_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn spec(name: &str) -> ContainerSpec {
    ContainerSpec {
        name: name.into(),
        image: "img:1".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog".into())]),
        network: "roolify".into(),
        ..ContainerSpec::default()
    }
}

/// App "blog" serving deployment 1 (container roolify-blog-1).
async fn world(port: u16) -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(i64::from(port)),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d1 = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.clone().into();
    a.current_deployment_id = Set(Some(d1.id));
    a.update(&ctx.db).await.unwrap();
    engine.add(spec("roolify-blog-1"));
    World {
        ctx,
        engine,
        proxy,
        port,
        app_id: app.id,
    }
}

async fn deployment(ctx: &AppContext, id: i64) -> deployments::Model {
    deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

async fn app(ctx: &AppContext, id: i64) -> apps::Model {
    apps::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
async fn happy_path_switches_and_removes_the_previous_container() {
    let w = world(healthy_port().await).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(d.container_name.as_deref(), Some("roolify-blog-2"));
    assert!(d.finished_at.is_some());
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(id));

    let configs = w.proxy.configs();
    assert_eq!(configs.len(), 1);
    assert!(configs[0]
        .to_string()
        .contains(&format!("roolify-blog-2:{}", w.port)));
    assert!(!configs[0].to_string().contains("roolify-blog-1"));

    let calls = w.engine.calls();
    assert!(calls.contains(&"remove roolify-blog-1".to_string()));
    assert!(!calls.contains(&"remove roolify-blog-2".to_string()));
    assert_eq!(w.engine.names(), ["roolify-blog-2"]);

    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    let steps: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.strip_prefix("==> "))
        .collect();
    assert_eq!(
        steps,
        [
            "pull img:1",
            "start roolify-blog-2",
            "health",
            "switch",
            "cleanup"
        ]
    );
}

#[tokio::test]
#[serial]
async fn a_deploy_clears_a_user_stop() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.stopped_at = Set(Some(chrono::Utc::now().into()));
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert!(app(&w.ctx, w.app_id).await.stopped_at.is_none());
}

/// Change the component's columns before a deploy.
async fn set_component(ctx: &AppContext, id: i64, f: impl FnOnce(&mut apps::ActiveModel)) {
    let mut a: apps::ActiveModel = app(ctx, id).await.into();
    f(&mut a);
    a.update(&ctx.db).await.unwrap();
}

async fn deploy_once(w: &World) -> deployments::Model {
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    deployment(&w.ctx, id).await
}

fn position(calls: &[String], call: &str) -> usize {
    calls
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("{call} missing from {calls:?}"))
}

#[tokio::test]
#[serial]
async fn the_new_container_joins_its_app_by_name_and_the_old_one_stops_gracefully() {
    let w = world(healthy_port().await).await;
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let calls = w.engine.calls();
    let order = [
        "run roolify-blog-2".to_string(),
        format!("connect roolify-blog-2 roolify-app-{group} blog"),
        "stop_graceful roolify-blog-1 30".to_string(),
        "remove roolify-blog-1".to_string(),
    ];
    let at: Vec<usize> = order.iter().map(|c| position(&calls, c)).collect();
    assert!(at.windows(2).all(|p| p[0] < p[1]), "{calls:?}");
}

#[tokio::test]
#[serial]
async fn a_worker_passes_its_check_by_staying_up_and_gets_no_route() {
    let w = world(dead_port()).await;
    set_component(&w.ctx, w.app_id, |a| a.role = Set("worker".into())).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    // Caddy is not reloaded for a component it does not route.
    assert!(w.proxy.configs().is_empty());
}

#[tokio::test]
#[serial]
async fn a_worker_that_restarts_fails_its_check() {
    let w = world(dead_port()).await;
    set_component(&w.ctx, w.app_id, |a| a.role = Set("worker".into())).await;
    w.engine.set_restarts("roolify-blog-2", 1);
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.step.as_deref(), Some("health"));
    assert!(d.error.unwrap().contains("restarted"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
}

#[tokio::test]
#[serial]
async fn a_command_reaches_the_container_as_argv() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.command = Set(Some(r#"worker --queue "a b""#.into()));
    })
    .await;
    deploy_once(&w).await;
    assert_eq!(
        w.engine.container("roolify-blog-2").unwrap().cmd,
        Some(vec!["worker".into(), "--queue".into(), "a b".into()])
    );
}

/// A component in blog's App.
async fn sibling(w: &World, name: &str, role: &str, image_from: Option<i64>) -> apps::Model {
    let blog = app(&w.ctx, w.app_id).await;
    apps::ActiveModel {
        slug: Set(format!("blog-{name}")),
        name: Set(Some(name.into())),
        image: Set(String::new()),
        port: Set(0),
        role: Set(role.into()),
        image_from: Set(image_from),
        group_id: Set(blog.group_id),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap()
}

async fn deployments_of(ctx: &AppContext, app_id: i64) -> Vec<deployments::Model> {
    use sea_orm::{ColumnTrait, QueryFilter};
    deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(app_id))
        .all(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_source_runs_its_jobs_before_its_swap_then_redeploys_its_dependents() {
    let w = world(healthy_port().await).await;
    let worker = sibling(&w, "w", "worker", Some(w.app_id)).await;
    sibling(&w, "migrate", "job", Some(w.app_id)).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);

    let calls = w.engine.calls();
    let job = calls
        .iter()
        .position(|c| c.starts_with("run_job roolify-blog-migrate-job-") && c.ends_with(" img:1"))
        .unwrap_or_else(|| panic!("no job in {calls:?}"));
    let swap = position(&calls, "run roolify-blog-2");
    let dep = deployments_of(&w.ctx, worker.id).await;
    assert_eq!(dep.len(), 1);
    assert_eq!(
        (
            dep[0].status.as_str(),
            dep[0].image.as_str(),
            dep[0].source.as_str()
        ),
        ("succeeded", "img:1", "dependent"),
        "{:?}",
        dep[0].error
    );
    let dependent = position(&calls, &format!("run roolify-blog-w-{}", dep[0].id));
    assert!(job < swap && swap < dependent, "{calls:?}");
}

#[tokio::test]
#[serial]
async fn a_failing_job_keeps_the_old_version_and_skips_the_dependents() {
    let w = world(healthy_port().await).await;
    let worker = sibling(&w, "w", "worker", Some(w.app_id)).await;
    sibling(&w, "migrate", "job", Some(w.app_id)).await;
    w.engine.job_exit(1);
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.step.as_deref(), Some("job"));
    assert!(d.error.unwrap().contains("job migrate exited 1"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    assert!(!w.engine.calls().iter().any(|c| c == "run roolify-blog-2"));
    let dep = deployments_of(&w.ctx, worker.id).await;
    assert_eq!(dep[0].status, "failed");
    assert_eq!(dep[0].error.as_deref(), Some("skipped: blog failed"));
}

#[tokio::test]
#[serial]
async fn a_job_that_never_ends_fails_the_deploy() {
    let w = world(healthy_port().await).await;
    sibling(&w, "migrate", "job", Some(w.app_id)).await;
    w.engine.job_hang();
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert!(d.error.unwrap().contains("timed out"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
}

#[tokio::test]
#[serial]
async fn a_component_sees_its_apps_env_with_its_own_on_top() {
    use roolify::models::_entities::group_env_vars;
    let w = world(healthy_port().await).await;
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    for (k, v) in [("A", "1"), ("B", "1")] {
        group_env_vars::ActiveModel {
            group_id: Set(group),
            key: Set(k.into()),
            value_sealed: Set(key.seal(v)),
            ..Default::default()
        }
        .insert(&w.ctx.db)
        .await
        .unwrap();
    }
    env_vars::ActiveModel {
        app_id: Set(w.app_id),
        key: Set("B".into()),
        value_sealed: Set(key.seal("2")),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    deploy_once(&w).await;
    let env = w.engine.container("roolify-blog-2").unwrap().env;
    assert!(env.contains(&("A".into(), "1".into())), "{env:?}");
    assert!(env.contains(&("B".into(), "2".into())), "{env:?}");
    assert!(!env.contains(&("B".into(), "1".into())), "{env:?}");
}

/// A component of blog's App with its own image and port.
async fn own(w: &World, name: &str, role: &str, image: &str) -> apps::Model {
    let blog = app(&w.ctx, w.app_id).await;
    apps::ActiveModel {
        slug: Set(format!("blog-{name}")),
        name: Set(Some(name.into())),
        image: Set(image.into()),
        port: Set(i64::from(w.port)),
        role: Set(role.into()),
        group_id: Set(blog.group_id),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap()
}

async fn deploy_all(w: &World) -> (i64, Vec<i64>) {
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    let (gid, ids) = deploy::enqueue_group(&w.ctx, group).await.unwrap();
    deploy::run_group(&Deps::from_ctx(&w.ctx).unwrap(), gid)
        .await
        .unwrap();
    (gid, ids)
}

async fn group_deployment(
    ctx: &AppContext,
    id: i64,
) -> roolify::models::_entities::group_deployments::Model {
    roolify::models::_entities::group_deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
async fn deploy_all_swaps_internals_then_workers_then_publics() {
    let w = world(healthy_port().await).await;
    own(&w, "api", "internal", "img:api").await;
    own(&w, "w", "worker", "img:w").await;
    let (gid, ids) = deploy_all(&w).await;
    assert_eq!(ids.len(), 3);
    let g = group_deployment(&w.ctx, gid).await;
    assert_eq!(g.status, "succeeded", "{:?}", g.error);
    assert!(g.finished_at.is_some());
    let calls = w.engine.calls();
    let api = position(&calls, &format!("run roolify-blog-api-{}", ids[0]));
    let worker = position(&calls, &format!("run roolify-blog-w-{}", ids[1]));
    let blog = position(&calls, &format!("run roolify-blog-{}", ids[2]));
    assert!(api < worker && worker < blog, "{calls:?}");
}

#[tokio::test]
#[serial]
async fn deploy_all_stops_at_the_first_failure() {
    let w = world(healthy_port().await).await;
    let api = own(&w, "api", "internal", "img:api").await;
    own(&w, "w", "worker", "img:w").await;
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    let (gid, ids) = deploy::enqueue_group(&w.ctx, group).await.unwrap();
    w.engine
        .set_restarts(&format!("roolify-blog-w-{}", ids[1]), 1);
    deploy::run_group(&Deps::from_ctx(&w.ctx).unwrap(), gid)
        .await
        .unwrap();

    assert_eq!(
        app(&w.ctx, api.id).await.current_deployment_id,
        Some(ids[0])
    );
    assert_eq!(deployment(&w.ctx, ids[1]).await.status, "failed");
    let blog = deployment(&w.ctx, ids[2]).await;
    assert_eq!(blog.error.as_deref(), Some("skipped: w failed"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    let g = group_deployment(&w.ctx, gid).await;
    assert_eq!(g.status, "failed");
    assert!(g.error.unwrap().contains("restarted"));
}

#[tokio::test]
#[serial]
async fn deploy_all_sends_one_notification() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let w = world(healthy_port().await).await;
    own(&w, "api", "internal", "img:api").await;
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, true)
        .await
        .unwrap();
    deploy_all(&w).await;
    assert_eq!(
        fake.sent(),
        vec![("webhook".into(), "deploy.succeeded".into())]
    );
}

#[tokio::test]
#[serial]
async fn a_failed_job_in_deploy_all_leaves_no_deploy_running() {
    let w = world(healthy_port().await).await;
    let api = own(&w, "api", "internal", "img:api").await;
    let worker = sibling(&w, "w", "worker", Some(w.app_id)).await;
    sibling(&w, "migrate", "job", Some(w.app_id)).await;
    w.engine.job_exit(1);
    let (gid, ids) = deploy_all(&w).await;
    assert_eq!(group_deployment(&w.ctx, gid).await.status, "failed");
    for id in ids {
        let d = deployment(&w.ctx, id).await;
        assert_eq!(
            d.status, "failed",
            "deployment {id} of {}: {:?}",
            d.app_id, d.error
        );
    }
    for (c, id) in [(api.id, 0), (worker.id, 1)] {
        let _ = id;
        assert_eq!(app(&w.ctx, c).await.current_deployment_id, None);
    }
}

#[tokio::test]
#[serial]
async fn a_component_that_runs_another_image_deploys_alone_with_that_image() {
    let w = world(healthy_port().await).await;
    let worker = sibling(&w, "w", "worker", Some(w.app_id)).await;
    let id = deploy::enqueue(&w.ctx, worker.id, None).await.unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(
        (d.source.as_str(), d.image.as_str()),
        ("dependent", "img:1")
    );
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");

    let job = sibling(&w, "migrate", "job", Some(w.app_id)).await;
    let err = deploy::enqueue(&w.ctx, job.id, None).await.unwrap_err();
    assert!(err.to_string().contains("runs when"), "{err}");
}

#[tokio::test]
#[serial]
async fn a_one_at_a_time_component_keeps_its_grace_period() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.one_at_a_time = Set(true);
        a.grace_secs = Set(120);
    })
    .await;
    deploy_once(&w).await;
    let calls = w.engine.calls();
    assert!(
        position(&calls, "stop_graceful roolify-blog-1 120")
            < position(&calls, "run roolify-blog-2"),
        "{calls:?}"
    );
}

#[tokio::test]
#[serial]
async fn the_pull_logs_in_only_to_the_images_registry() {
    let w = world(healthy_port().await).await;
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    roolify::registry::save(&w.ctx.db, &key, "ghcr.io", "other", "x")
        .await
        .unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert!(w.engine.calls().contains(&"pull img:1".to_string()));

    roolify::registry::save(&w.ctx.db, &key, "docker.io", "bot", "tok")
        .await
        .unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(w.engine.calls().contains(&"pull img:1 as bot".to_string()));
}

#[tokio::test]
#[serial]
async fn pull_failure_keeps_old_version() {
    let w = world(healthy_port().await).await;
    w.engine.fail_pull("manifest unknown");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.step.as_deref(), Some("pull"));
    assert!(d.error.unwrap().contains("manifest unknown"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    assert!(w.proxy.configs().is_empty());
    assert!(!w.engine.calls().iter().any(|c| c.starts_with("run ")));
    assert_eq!(w.engine.names(), ["roolify-blog-1"]);
}

#[tokio::test]
#[serial]
async fn wrong_port_fails_health_and_names_the_port() {
    let port = dead_port();
    let w = world(port).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();

    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert_eq!(
        d.error.as_deref(),
        Some(format!("health check failed: nothing answered on port {port} after 3s").as_str())
    );
    assert_eq!(w.engine.names(), ["roolify-blog-1"]);
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    assert!(w.proxy.configs().is_empty());
}

#[tokio::test]
#[serial]
async fn env_values_reach_the_container_unchanged() {
    let w = world(healthy_port().await).await;
    let weird = "a=b\n\"c\" 🚀";
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::ActiveModel {
        app_id: Set(w.app_id),
        key: Set("WEIRD".into()),
        value_sealed: Set(key.seal(weird)),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let env = w.engine.container("roolify-blog-2").unwrap().env;
    let ours: Vec<_> = env
        .iter()
        .filter(|(k, _)| !k.starts_with("ROOLIFY_"))
        .collect();
    assert_eq!(ours, [&("WEIRD".to_string(), weird.to_string())]);
    let logs = deployment_logs::since(&w.ctx.db, id, 0).await.unwrap();
    assert!(logs.iter().all(|l| !l.line.contains("a=b")));
}

#[tokio::test]
#[serial]
async fn rerunning_after_a_crash_finishes_the_deploy() {
    let w = world(healthy_port().await).await;
    let d2 = deployments::ActiveModel {
        app_id: Set(w.app_id),
        status: Set("running".into()),
        step: Set(Some("health".into())),
        image: Set("img:1".into()),
        container_name: Set(Some("roolify-blog-2".into())),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    w.engine.add(spec("roolify-blog-2"));
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), d2.id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, d2.id).await.status, "succeeded");
    assert_eq!(w.engine.names(), ["roolify-blog-2"]);
    assert_eq!(
        app(&w.ctx, w.app_id).await.current_deployment_id,
        Some(d2.id)
    );
}

#[tokio::test]
#[serial]
async fn finished_deployments_are_not_run_again() {
    let w = world(healthy_port().await).await;
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), 1)
        .await
        .unwrap();
    assert!(w.engine.calls().is_empty());
    assert!(w.proxy.configs().is_empty());
}

#[tokio::test]
#[serial]
async fn boot_requeues_queued_and_running_deployments() {
    let w = world(healthy_port().await).await;
    for status in ["queued", "running", "failed"] {
        deployments::ActiveModel {
            app_id: Set(w.app_id),
            status: Set(status.into()),
            image: Set("img:1".into()),
            ..Default::default()
        }
        .insert(&w.ctx.db)
        .await
        .unwrap();
    }
    assert_eq!(deploy::recover(&w.ctx).await.unwrap(), vec![2, 3]);
}

#[tokio::test]
#[serial]
async fn an_interrupted_app_deploy_resumes_as_a_whole() {
    let w = world(healthy_port().await).await;
    own(&w, "api", "internal", "img:api").await;
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    let (gid, ids) = deploy::enqueue_group(&w.ctx, group).await.unwrap();
    // Its rows are not re-run one by one: the App deploy owns them.
    assert!(deploy::recover(&w.ctx).await.unwrap().is_empty());
    deploy::run_group(&Deps::from_ctx(&w.ctx).unwrap(), gid)
        .await
        .unwrap();
    for id in ids {
        assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    }
}

#[tokio::test]
#[serial]
async fn errors_while_cleaning_up_a_failure_still_mark_it_failed() {
    let w = world(healthy_port().await).await;
    w.engine.fail_run("boom");
    w.engine.fail_remove("docker is down");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert!(d.error.unwrap().contains("boom"));
}

#[tokio::test]
#[serial]
async fn cleanup_errors_do_not_fail_a_live_deploy() {
    let w = world(healthy_port().await).await;
    w.engine.fail_remove("docker is down");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(id));
    let logs = deployment_logs::since(&w.ctx.db, id, 0).await.unwrap();
    assert!(logs
        .iter()
        .any(|l| l.line.contains("could not remove roolify-blog-1")));
}

#[tokio::test]
#[serial]
async fn caddy_error_after_apply_resyncs_from_the_committed_state() {
    let w = world(healthy_port().await).await;
    w.proxy.apply_then_fail_next("no answer within 4s");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "failed");
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    let last = w.proxy.configs().last().unwrap().to_string();
    assert!(last.contains("roolify-blog-1"), "{last}");
    assert!(!last.contains("roolify-blog-2"), "{last}");
    assert_eq!(w.engine.names(), ["roolify-blog-1"]);
}

/// Turn "blog" into a git app and put a fake builder in place.
async fn git_world(port: u16) -> (World, FakeBuilder) {
    let w = world(port).await;
    let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
    a.git_url = Set(Some("https://example.com/acme/blog.git".into()));
    a.git_branch = Set(Some("main".into()));
    a.update(&w.ctx.db).await.unwrap();
    let builder = FakeBuilder::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Builder>>(Arc::new(builder.clone()));
    (w, builder)
}

#[tokio::test]
#[serial]
async fn a_git_deploy_clones_builds_and_switches() {
    let (w, builder) = git_world(healthy_port().await).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(d.source, "git");
    assert_eq!(d.commit_sha.as_deref(), Some(fake_builder::SHA));
    assert_eq!(d.image, format!("roolify/blog:{id}"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(id));
    // The container learns the commit its build resolved.
    let env = w
        .engine
        .container(&format!("roolify-blog-{id}"))
        .unwrap()
        .env;
    assert!(
        env.contains(&("ROOLIFY_COMMIT_SHA".into(), fake_builder::SHA.into())),
        "{env:?}"
    );
    let calls = builder.calls();
    assert_eq!(
        calls[0],
        "clone https://example.com/acme/blog.git main - key=false"
    );
    assert_eq!(calls[1], format!("build roolify/blog:{id} blog"));
    assert!(
        calls[2].starts_with("prune roolify/blog: keep="),
        "{calls:?}"
    );
    assert!(calls[2].contains(&format!("roolify/blog:{id}")));
    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    assert!(
        lines.contains(&"#1 DONE".to_string()),
        "build output is logged"
    );
    assert!(lines.iter().any(|l| l.starts_with("==> clone")));
}

/// "blog" builds on server "builder" and pushes to ghcr.io/acme/web,
/// whose login is saved. Returns the panel's and the build server's
/// builders.
async fn build_server_world(port: u16) -> (World, FakeBuilder, FakeBuilder) {
    let (w, panel) = git_world(port).await;
    let connector = FakeConnector::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let key: SecretKey = w.ctx.shared_store.get().unwrap();
    let server = roolify::models::servers::create(
        &w.ctx.db,
        &key,
        &roolify::models::servers::NewServer {
            name: "builder".into(),
            host: "203.0.113.9".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap();
    roolify::registry::save(&w.ctx.db, &key, "ghcr.io", "bot", "registry-pass-123")
        .await
        .unwrap();
    let saved = app(&w.ctx, w.app_id)
        .await
        .set_build_server(&w.ctx.db, Some(server.id), "ghcr.io/acme/web")
        .await
        .unwrap();
    assert!(saved.is_ok(), "{saved:?}");
    let remote = connector.builder(server.id);
    (w, panel, remote)
}

async fn log_lines(ctx: &AppContext, id: i64) -> Vec<String> {
    deployment_logs::since(&ctx.db, id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect()
}

#[tokio::test]
#[serial]
async fn a_build_server_builds_and_pushes_then_the_app_pulls_its_image() {
    let (w, panel, remote) = build_server_world(healthy_port().await).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let image = format!("ghcr.io/acme/web:blog_{id}");
    assert_eq!(d.image, image);
    assert_eq!(
        remote.calls(),
        [
            format!("build {image} blog"),
            format!("push {image} as bot@ghcr.io"),
        ],
        "built and pushed on the build server"
    );
    let calls = panel.calls();
    assert!(calls[0].starts_with("clone "), "cloned on the panel");
    assert!(!calls.iter().any(|c| c.starts_with("build ")), "{calls:?}");
    assert!(
        w.engine.calls().contains(&format!("pull {image} as bot")),
        "the server it runs on pulls it with the login"
    );
    assert_eq!(
        w.engine
            .container(&format!("roolify-blog-{id}"))
            .unwrap()
            .image,
        image
    );
    let prune = calls.iter().find(|c| c.starts_with("prune ")).unwrap();
    assert!(
        prune.starts_with("prune ghcr.io/acme/web:blog_ keep="),
        "only this component's tags are pruned: {prune}"
    );
    let lines = log_lines(&w.ctx, id).await;
    for want in ["==> build", "==> push", "==> pull"] {
        assert!(
            lines.iter().any(|l| l.starts_with(want)),
            "{want}: {lines:?}"
        );
    }
    assert!(
        !lines.iter().any(|l| l.contains("registry-pass-123")),
        "the password is never logged"
    );
}

#[tokio::test]
#[serial]
async fn a_deploy_builds_where_it_was_queued_to_build() {
    let (w, panel, remote) = build_server_world(healthy_port().await).await;
    let queued_remote = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    // The card goes back to building where it runs before the deploy runs.
    let local = app(&w.ctx, w.app_id)
        .await
        .set_build_server(&w.ctx.db, None, "")
        .await
        .unwrap()
        .unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), queued_remote)
        .await
        .unwrap();
    let d = deployment(&w.ctx, queued_remote).await;
    assert_eq!(d.status, "failed");
    assert!(d.error.unwrap().contains("deploy again"));
    assert!(!panel.calls().iter().any(|c| c.starts_with("build ")));
    assert!(remote.calls().is_empty());

    // Queued to build where it runs: it does, whatever the card says now.
    let queued_local = deploy::enqueue(&w.ctx, local.id, None).await.unwrap();
    let server = roolify::models::servers::all(&w.ctx.db).await.unwrap()[0].id;
    local
        .set_build_server(&w.ctx.db, Some(server), "ghcr.io/acme/web")
        .await
        .unwrap()
        .unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), queued_local)
        .await
        .unwrap();
    let d = deployment(&w.ctx, queued_local).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert!(panel
        .calls()
        .contains(&format!("build roolify/blog:{queued_local} blog")));
    assert!(remote.calls().is_empty());
    let prune = panel
        .calls()
        .into_iter()
        .find(|c| c.starts_with("prune "))
        .unwrap();
    assert!(
        prune.starts_with("prune roolify/blog: keep="),
        "pruned with the prefix it was built under: {prune}"
    );
}

#[tokio::test]
#[serial]
async fn a_failed_push_keeps_the_old_version_and_names_build() {
    let (w, _, remote) = build_server_world(healthy_port().await).await;
    remote.fail_push("denied: permission_denied");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(
        (d.status.as_str(), d.step.as_deref()),
        ("failed", Some("build"))
    );
    assert!(d.error.unwrap().contains("permission_denied"));
    assert_ne!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(id));
    assert!(!w.engine.calls().iter().any(|c| c.starts_with("pull ")));
}

#[tokio::test]
#[serial]
async fn a_build_server_that_cannot_be_reached_fails_the_build() {
    let (w, _, remote) = build_server_world(healthy_port().await).await;
    let server = app(&w.ctx, w.app_id).await.build_server_id.unwrap();
    let fake = FakeConnector::default();
    fake.unreachable(server, "Connection refused");
    w.ctx
        .shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(fake));
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    let error = d.error.unwrap();
    assert!(
        error.contains("could not reach build server builder"),
        "{error}"
    );
    assert!(remote.calls().is_empty());
}

#[tokio::test]
#[serial]
async fn a_failed_build_keeps_the_old_version_and_names_build() {
    let (w, builder) = git_world(healthy_port().await).await;
    builder.fail_build("npm ERR! missing script: build");
    let id = deploy::enqueue(&w.ctx, w.app_id, Some("feed123".into()))
        .await
        .unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(
        (d.status.as_str(), d.step.as_deref()),
        ("failed", Some("build"))
    );
    assert_eq!(d.commit_sha.as_deref(), Some("feed123"));
    assert!(d.error.unwrap().contains("missing script"));
    assert_ne!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(id));
    assert!(w.proxy.configs().is_empty(), "Caddy was not touched");
}

#[tokio::test]
#[serial]
async fn cleanup_keeps_only_the_last_three_built_images() {
    let (w, builder) = git_world(healthy_port().await).await;
    let mut ids = Vec::new();
    for _ in 0..4 {
        let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
        deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
            .await
            .unwrap();
        ids.push(id);
    }
    let last = builder.calls().last().cloned().unwrap();
    let keep: Vec<&str> = last
        .trim_start_matches("prune roolify/blog: keep=")
        .split(',')
        .collect();
    assert_eq!(keep.len(), 3, "{last}");
    assert!(!keep.contains(&format!("roolify/blog:{}", ids[0]).as_str()));
}

#[tokio::test]
#[serial]
async fn cleanup_keeps_the_image_a_lagging_dependent_still_runs() {
    let (w, builder) = git_world(healthy_port().await).await;
    let worker = sibling(&w, "w", "worker", Some(w.app_id)).await;
    let old = deployments::ActiveModel {
        app_id: Set(worker.id),
        status: Set("succeeded".into()),
        image: Set("roolify/blog:7".into()),
        source: Set("dependent".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    set_component(&w.ctx, worker.id, |a| {
        a.current_deployment_id = Set(Some(old.id))
    })
    .await;
    deploy_once(&w).await;
    let prune = builder
        .calls()
        .into_iter()
        .find(|c| c.starts_with("prune roolify/blog: keep="))
        .unwrap();
    assert!(prune.contains("roolify/blog:7"), "{prune}");
}

#[tokio::test]
#[serial]
async fn a_volume_app_stops_the_old_container_first_and_mounts_its_volume() {
    let w = world(healthy_port().await).await;
    roolify::models::_entities::app_volumes::ActiveModel {
        app_id: Set(w.app_id),
        name: Set("data".into()),
        mount_path: Set("/var/lib/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    let calls = w.engine.calls();
    let stopped = calls
        .iter()
        .position(|c| c == "stop_graceful roolify-blog-1 30")
        .unwrap();
    let started = calls
        .iter()
        .position(|c| c.starts_with("run roolify-blog-2"))
        .unwrap();
    assert!(
        stopped < started,
        "two containers never share a volume: {calls:?}"
    );
    assert!(
        calls.contains(&"remove roolify-blog-1".to_string()),
        "cleanup removes it"
    );
    let c = w.engine.container(&format!("roolify-blog-{id}")).unwrap();
    assert_eq!(c.binds, ["roolify-blog_data:/var/lib/data"]);
    assert_eq!(c.aliases, ["blog"]);
}

#[tokio::test]
#[serial]
async fn every_app_is_reachable_by_its_name() {
    let w = world(healthy_port().await).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let c = w.engine.container(&format!("roolify-blog-{id}")).unwrap();
    assert_eq!(c.aliases, ["blog"]);
    assert!(c.binds.is_empty());
}

const COMPOSE: &str =
    "services:\n  web:\n    image: nginx:alpine\n  cache:\n    image: redis:7-alpine\n";

#[tokio::test]
#[serial]
async fn a_compose_app_runs_up_and_routes_to_its_service() {
    let w = world(healthy_port().await).await;
    let compose = support::fake_compose::FakeCompose::with_engine(w.engine.clone());
    w.ctx
        .shared_store
        .insert::<Arc<dyn roolify::compose::Compose>>(Arc::new(compose.clone()));
    let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
    a.kind = Set("compose".into());
    a.compose = Set(Some(COMPOSE.into()));
    a.compose_service = Set(Some("web".into()));
    a.update(&w.ctx.db).await.unwrap();
    // The containers Compose made, found by its labels; `cache` runs two.
    for (name, svc) in [
        ("roolify-blog-web-1", "web"),
        ("roolify-blog-cache-1", "cache"),
        ("roolify-blog-cache-2", "cache"),
    ] {
        let mut c = spec(name);
        c.labels
            .insert("com.docker.compose.project".into(), "roolify-blog".into());
        c.labels
            .insert("com.docker.compose.service".into(), svc.into());
        w.engine.add(c);
    }
    // A container in another's network namespace cannot join a network.
    for (name, mode) in [
        ("roolify-blog-vpn-1", "container:abc123"),
        ("roolify-blog-exporter-1", "host"),
        ("roolify-blog-off-1", "none"),
    ] {
        let mut c = spec(name);
        c.network = mode.into();
        c.labels
            .insert("com.docker.compose.project".into(), "roolify-blog".into());
        c.labels
            .insert("com.docker.compose.service".into(), name.into());
        w.engine.add(c);
    }
    // Another project's container is never touched.
    let mut other = spec("roolify-shop-web-1");
    other
        .labels
        .insert("com.docker.compose.project".into(), "roolify-shop".into());
    other
        .labels
        .insert("com.docker.compose.service".into(), "web".into());
    w.engine.add(other);
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(
        (d.status.as_str(), d.source.as_str()),
        ("succeeded", "compose"),
        "{:?}",
        d.error
    );
    let calls = compose.calls();
    assert!(calls[0].starts_with("up roolify-blog\n"), "{calls:?}");
    assert!(calls[0].contains("nginx:alpine"));
    assert!(!calls[0].contains("aliases"), "{calls:?}");
    // Every service's containers join the shared network under
    // `<slug>-<service>` only, never the bare service name, between
    // creating them and starting them.
    let calls = w.engine.calls();
    let at = |p: &str| calls.iter().position(|c| c.starts_with(p));
    let mut joined: Vec<String> = calls
        .iter()
        .filter(|c| c.starts_with("connect "))
        .cloned()
        .collect();
    let (created, first, last, up) = (
        at("compose create roolify-blog").expect("compose create"),
        at("connect ").expect("connect"),
        calls
            .iter()
            .rposition(|c| c.starts_with("connect "))
            .unwrap(),
        at("compose up roolify-blog").expect("compose up"),
    );
    assert!(created < first && last < up, "{calls:?}");
    joined.sort();
    assert_eq!(
        joined,
        [
            "connect roolify-blog-cache-1 roolify blog-cache",
            "connect roolify-blog-cache-2 roolify blog-cache",
            "connect roolify-blog-web-1 roolify blog-web",
        ]
    );
    let config = w.proxy.configs().last().unwrap().to_string();
    assert!(config.contains(&format!("blog-web:{}", w.port)), "{config}");
}

#[tokio::test]
#[serial]
async fn a_failed_volume_deploy_starts_the_old_version_again() {
    let w = world(healthy_port().await).await;
    roolify::models::_entities::app_volumes::ActiveModel {
        app_id: Set(w.app_id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    w.engine.fail_run("manifest unknown");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "failed");
    let calls = w.engine.calls();
    assert!(
        calls.contains(&"start roolify-blog-1".to_string()),
        "{calls:?}"
    );
    assert!(!calls.contains(&"remove roolify-blog-1".to_string()));
}

#[tokio::test]
#[serial]
async fn redis_checks_its_password_and_keeps_an_append_only_file() {
    let w = world(healthy_port().await).await;
    let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
    a.kind = Set("redis".into());
    a.update(&w.ctx.db).await.unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let c = w.engine.container(&format!("roolify-blog-{id}")).unwrap();
    let cmd = c.cmd.unwrap().join(" ");
    assert!(
        cmd.contains("--requirepass \"$REDIS_PASSWORD\"") && cmd.contains("--appendonly yes"),
        "{cmd}"
    );
}

#[tokio::test]
#[serial]
async fn keydb_and_dragonfly_require_their_password_and_keep_data() {
    // Deploy `kind` with the variables a new database of it starts with.
    async fn deployed(kind: &str) -> roolify::engine::ContainerSpec {
        let w = world(healthy_port().await).await;
        let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
        let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
        a.kind = Set(kind.into());
        a.update(&w.ctx.db).await.unwrap();
        let db = roolify::models::databases::find(kind).unwrap();
        for (k, v) in db.env("s3cr3t-pw") {
            env_vars::ActiveModel {
                app_id: Set(w.app_id),
                key: Set(k),
                value_sealed: Set(key.seal(&v)),
                ..Default::default()
            }
            .insert(&w.ctx.db)
            .await
            .unwrap();
        }
        let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
        deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
            .await
            .unwrap();
        w.engine.container(&format!("roolify-blog-{id}")).unwrap()
    }
    let has = |c: &roolify::engine::ContainerSpec, k: &str, v: &str| {
        c.env.contains(&(k.to_string(), v.to_string()))
    };

    let keydb = deployed("keydb").await;
    let cmd = keydb.cmd.clone().unwrap().join(" ");
    for n in [
        "keydb-server",
        "--requirepass \"$KEYDB_PASSWORD\"",
        "--appendonly yes",
        "--dir /data",
    ] {
        assert!(cmd.contains(n), "{cmd}");
    }
    // The password reaches the server through its environment only.
    assert!(!cmd.contains("s3cr3t-pw"), "{cmd}");
    assert!(has(&keydb, "KEYDB_PASSWORD", "s3cr3t-pw"));

    // Dragonfly reads its flags from DFLY_<flag> variables: the image's own
    // command runs, and nothing reaches argv.
    let dfly = deployed("dragonfly").await;
    assert_eq!(dfly.cmd, None);
    assert!(has(&dfly, "DFLY_requirepass", "s3cr3t-pw"));
    // One snapshot file, overwritten every five minutes, not one per run.
    assert!(has(&dfly, "DFLY_dbfilename", "dump"), "{:?}", dfly.env);
    assert!(has(&dfly, "DFLY_snapshot_cron", "*/5 * * * *"));
}

#[tokio::test]
#[serial]
async fn deploy_results_reach_the_channels() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let w = world(healthy_port().await).await;
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, false)
        .await
        .unwrap();

    // A success is not sent to a channel that did not ask for successes.
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert!(fake.sent().is_empty());

    w.engine.fail_run("boom");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(
        fake.sent(),
        vec![("webhook".into(), "deploy.failed".into())]
    );

    // A channel that hangs does not keep the deploy from finishing.
    fake.slow(std::time::Duration::from_secs(60));
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let started = std::time::Instant::now();
    let mut deps = Deps::from_ctx(&w.ctx).unwrap();
    deps.notifier = Arc::new(fake.clone());
    tokio::time::timeout(std::time::Duration::from_secs(15), deploy::run(&deps, id))
        .await
        .expect("the deploy waited on a hung channel")
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    assert_eq!(deployment(&w.ctx, id).await.status, "failed");
}

#[tokio::test]
#[serial]
async fn a_compose_deploy_writes_env_and_url_vars() {
    use std::os::unix::fs::PermissionsExt;
    let w = world(healthy_port().await).await;
    let compose = support::fake_compose::FakeCompose::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn roolify::compose::Compose>>(Arc::new(compose.clone()));
    let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
    a.kind = Set("compose".into());
    a.compose = Set(Some(
        "services:\n  web:\n    image: nginx:alpine\n    environment:\n      - SERVICE_FQDN_WEB_80\n      - 'BASE=${SERVICE_FQDN_WEB}'\n".into(),
    ));
    a.compose_service = Set(Some("web".into()));
    a.update(&w.ctx.db).await.unwrap();
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    for (k, v) in [("PLAIN", "abc"), ("TRICKY", "a$b'c\"d\\e")] {
        env_vars::ActiveModel {
            app_id: Set(w.app_id),
            key: Set(k.into()),
            value_sealed: Set(key.seal(v)),
            ..Default::default()
        }
        .insert(&w.ctx.db)
        .await
        .unwrap();
    }
    w.engine.add(spec("roolify-blog-web-1"));
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let calls = compose.calls();
    let env = calls[0].rsplit("\n---\n").next().unwrap();
    assert!(env.contains("PLAIN='abc'\n"), "{env}");
    assert!(env.contains("TRICKY=\"a\\$b'c\\\"d\\\\e\"\n"), "{env}");
    // The templates read FQDN as a URL, scheme included.
    let host = "http://blog.203-0-113-7.sslip.io";
    assert!(
        env.contains(&format!("SERVICE_FQDN_WEB='{host}'\n")),
        "{env}"
    );
    assert!(
        env.contains(&format!("SERVICE_FQDN_WEB_80='{host}'\n")),
        "{env}"
    );
    let settings = Deps::from_ctx(&w.ctx).unwrap().settings;
    let file = deploy::compose_dir(&settings, "blog").join(".env");
    let mode = std::fs::metadata(file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// Seal `v` as App variable `k` of blog's App.
async fn app_var(w: &World, k: &str, v: &str) {
    use roolify::models::_entities::group_env_vars;
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    group_env_vars::ActiveModel {
        group_id: Set(app(&w.ctx, w.app_id).await.group_id.unwrap()),
        key: Set(k.into()),
        value_sealed: Set(key.seal(v)),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
}

async fn own_var(w: &World, k: &str, v: &str) {
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::ActiveModel {
        app_id: Set(w.app_id),
        key: Set(k.into()),
        value_sealed: Set(key.seal(v)),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn env_resolves_app_variables() {
    let w = world(healthy_port().await).await;
    app_var(&w, "P", "x").await;
    own_var(&w, "URL", "db://${P}@db/$P").await;
    own_var(&w, "SHELL_VAR", "$$HOME and $HOME").await;
    set_component(&w.ctx, w.app_id, |a| {
        a.command = Set(Some("serve --key ${P}".into()))
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w.engine.container("roolify-blog-2").unwrap();
    assert!(
        c.env.contains(&("URL".into(), "db://x@db/x".into())),
        "{:?}",
        c.env
    );
    assert!(
        c.env
            .contains(&("SHELL_VAR".into(), "$HOME and $HOME".into())),
        "{:?}",
        c.env
    );
    assert_eq!(
        c.cmd,
        Some(vec!["serve".into(), "--key".into(), "x".into()])
    );
}

/// Seal `v` as a variable of the environment blog's App is in.
async fn env_var(w: &World, k: &str, v: &str) {
    use roolify::models::_entities::{app_groups, environment_env_vars};
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let g = app_groups::Entity::find_by_id(app(&w.ctx, w.app_id).await.group_id.unwrap())
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    environment_env_vars::ActiveModel {
        environment_id: Set(g.environment_id.unwrap()),
        key: Set(k.into()),
        value_sealed: Set(key.seal(v)),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn environment_variables_come_first_then_the_apps_then_the_components() {
    let w = world(healthy_port().await).await;
    env_var(&w, "API_HOST", "api.example").await;
    env_var(&w, "TIER", "env").await;
    env_var(&w, "LEVEL", "env").await;
    app_var(&w, "TIER", "app").await;
    app_var(&w, "LEVEL", "app").await;
    own_var(&w, "LEVEL", "own").await;
    own_var(&w, "URL", "https://${API_HOST}/v1").await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w.engine.container("roolify-blog-2").unwrap();
    for (k, v) in [
        ("API_HOST", "api.example"),
        ("TIER", "app"),
        ("LEVEL", "own"),
        ("URL", "https://api.example/v1"),
    ] {
        assert!(c.env.contains(&(k.into(), v.into())), "{k}: {:?}", c.env);
    }
}

#[tokio::test]
#[serial]
async fn advanced_settings_reach_the_container() {
    let w = world(healthy_port().await).await;
    app_var(&w, "P", "x").await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some(
            "entrypoint: [/init, '${P}']\nuser: '1000'\nworking_dir: /srv\ninit: true\nshm_size: 64m\ncontainer_name: www\nvolumes: [/etc/localtime:/etc/localtime]\n".into(),
        ));
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w.engine.container("roolify-blog-2").unwrap();
    assert_eq!(
        c.advanced.entrypoint,
        Some(vec!["/init".into(), "x".into()])
    );
    assert_eq!(c.advanced.user.as_deref(), Some("1000"));
    assert_eq!(c.advanced.init, Some(true));
    assert_eq!(c.advanced.shm_size, Some(64 << 20));
    assert!(
        c.binds
            .contains(&"/etc/localtime:/etc/localtime:ro".to_string()),
        "{:?}",
        c.binds
    );
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    assert!(w.engine.calls().contains(&format!(
        "connect roolify-blog-2 roolify-app-{group} blog,www"
    )));
}

#[tokio::test]
#[serial]
async fn health_waits_for_healthy() {
    let w = world(dead_port()).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some("healthcheck:\n  test: [CMD, 'true']\n".into()));
    })
    .await;
    w.engine
        .set_health("roolify-blog-2", &["starting", "starting", "healthy"]);
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w.engine.container("roolify-blog-2").unwrap();
    assert_eq!(c.advanced.healthcheck.unwrap().test, vec!["CMD", "true"]);
}

#[tokio::test]
#[serial]
async fn unhealthy_fails_the_deploy() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some("healthcheck:\n  test: [CMD, 'false']\n".into()));
    })
    .await;
    w.engine.set_health("roolify-blog-2", &["unhealthy"]);
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert!(d.error.unwrap().contains("unhealthy"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
}

#[tokio::test]
#[serial]
async fn internal_without_port_or_health_uses_worker_check() {
    let w = world(dead_port()).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.role = Set("internal".into());
        a.port = Set(0);
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
}

#[tokio::test]
#[serial]
async fn deploy_order_follows_depends_on() {
    let w = world(healthy_port().await).await;
    own(&w, "api", "internal", "img:api").await;
    let worker = own(&w, "w", "worker", "img:w").await;
    // A worker that needs the public web first: role order would put it before.
    set_component(&w.ctx, worker.id, |a| {
        a.advanced = Set(Some("depends_on: [blog]".into()))
    })
    .await;
    let (gid, ids) = deploy_all(&w).await;
    let g = group_deployment(&w.ctx, gid).await;
    assert_eq!(g.status, "succeeded", "{:?}", g.error);
    let calls = w.engine.calls();
    let api = position(&calls, &format!("run roolify-blog-api-{}", ids[0]));
    let blog = position(&calls, &format!("run roolify-blog-{}", ids[1]));
    let wk = position(&calls, &format!("run roolify-blog-w-{}", ids[2]));
    assert!(api < blog && blog < wk, "{calls:?}");
}

#[test]
fn deploy_order_survives_cycles() {
    use roolify::models::apps::Role;
    let items = vec![
        ("a".to_string(), Role::Public, vec!["b".to_string()]),
        ("b".to_string(), Role::Internal, vec!["a".to_string()]),
        ("c".to_string(), Role::Internal, vec!["missing".to_string()]),
    ];
    let order = deploy::deploy_order(&items);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, vec![0, 1, 2]);
    assert_eq!(order[0], 2, "c has no real dependency and goes first");
}

#[tokio::test]
#[serial]
async fn published_port_stops_first() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some("ports: ['8080:80/udp']".into()))
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let calls = w.engine.calls();
    assert!(
        position(&calls, "stop_graceful roolify-blog-1 30")
            < position(&calls, "run roolify-blog-2"),
        "{calls:?}"
    );
    let c = w.engine.container("roolify-blog-2").unwrap();
    assert_eq!(c.advanced.ports[0].host, 8080);
}

#[tokio::test]
#[serial]
async fn config_file_is_written_and_mounted() {
    use roolify::models::_entities::component_files;
    let w = world(healthy_port().await).await;
    app_var(&w, "P", "x").await;
    let file = component_files::ActiveModel {
        app_id: Set(w.app_id),
        path: Set("/etc/app.conf".into()),
        content: Set("key = 1\n".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w.engine.container("roolify-blog-2").unwrap();
    let bind = c
        .binds
        .iter()
        .find(|b| b.ends_with(":/etc/app.conf"))
        .unwrap_or_else(|| panic!("no bind in {:?}", c.binds));
    let host = bind.trim_end_matches(":/etc/app.conf");
    assert!(host.ends_with(&format!("files/blog/{}", file.id)), "{host}");
    assert_eq!(std::fs::read_to_string(host).unwrap(), "key = 1\n");
}

#[tokio::test]
#[serial]
async fn a_component_joins_its_app_before_it_starts() {
    // Its siblings must be reachable while it boots: a web app that needs
    // its database at startup would never pass its check otherwise.
    let w = world(healthy_port().await).await;
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    deploy_once(&w).await;
    let c = w.engine.container("roolify-blog-2").unwrap();
    assert_eq!(
        c.extra_networks,
        vec![(format!("roolify-app-{group}"), vec!["blog".to_string()])]
    );
}

#[tokio::test]
#[serial]
async fn a_bare_key_reads_the_app_variable() {
    // A template's `- SERVICE_FQDN_X` is stored as X=${X}; it must not hide
    // the App variable X from the component's other values.
    let w = world(healthy_port().await).await;
    app_var(&w, "URL_X", "http://x.example").await;
    own_var(&w, "URL_X", "${URL_X}").await;
    own_var(&w, "DOMAIN", "${URL_X}").await;
    deploy_once(&w).await;
    let env = w.engine.container("roolify-blog-2").unwrap().env;
    assert!(
        env.contains(&("URL_X".into(), "http://x.example".into())),
        "{env:?}"
    );
    assert!(
        env.contains(&("DOMAIN".into(), "http://x.example".into())),
        "{env:?}"
    );
}

#[tokio::test]
#[serial]
async fn a_value_with_quotes_keeps_the_command_whole() {
    let w = world(healthy_port().await).await;
    app_var(&w, "P", "it's").await;
    set_component(&w.ctx, w.app_id, |a| {
        a.command = Set(Some(r#"run --pw ${P} "a b""#.into()));
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(
        w.engine.container("roolify-blog-2").unwrap().cmd,
        Some(vec![
            "run".into(),
            "--pw".into(),
            "it's".into(),
            "a b".into()
        ])
    );
}

#[tokio::test]
#[serial]
async fn limit_fields_reach_the_container_and_win_over_advanced() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some("mem_limit: 1g\ncpus: 2".into()));
        a.cpu_limit = Set(Some("0.5".into()));
        a.mem_limit = Set(Some("256m".into()));
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let adv = w.engine.container("roolify-blog-2").unwrap().advanced;
    assert_eq!(
        (adv.nano_cpus, adv.mem_limit),
        (Some(500_000_000), Some(256 << 20))
    );
}

#[tokio::test]
#[serial]
async fn advanced_limits_apply_when_the_fields_are_empty() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.advanced = Set(Some("mem_limit: 1g\ncpus: 2".into()));
    })
    .await;
    deploy_once(&w).await;
    let adv = w.engine.container("roolify-blog-2").unwrap().advanced;
    assert_eq!(
        (adv.nano_cpus, adv.mem_limit),
        (Some(2_000_000_000), Some(1 << 30))
    );
}

type Seen = Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>>;

type Hook = Box<dyn Fn() -> tokio::task::JoinHandle<()> + Send>;

/// Runs, and is awaited, on each call to the GitHub stand-in.
static HOOK: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);

/// A GitHub API stand-in that answers `code` and records each call's path,
/// Authorization header and body.
async fn github_api(code: u16) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let router = axum::Router::new().fallback(
        move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| {
            let s = s.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                let json = serde_json::from_str(&body).unwrap_or_default();
                s.lock().unwrap().push((uri.path().to_string(), auth, json));
                let hook = HOOK.lock().unwrap().as_ref().map(|h| h());
                if let Some(h) = hook {
                    h.await.unwrap();
                }
                axum::http::StatusCode::from_u16(code).unwrap()
            }
        },
    );
    tokio::spawn(async move { axum::serve(l, router).await });
    (base, seen)
}

/// "blog" built from a GitHub repo, the API at `api`, and `token` saved.
async fn github_world(api: &str, token: Option<&str>) -> (World, FakeBuilder) {
    let (w, builder) = git_world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.git_url = Set(Some("git@github.com:acme/blog.git".into()));
    })
    .await;
    let mut s = w
        .ctx
        .shared_store
        .get::<roolify::settings::Settings>()
        .unwrap();
    s.github_api = api.into();
    s.panel_domain = Some("panel.example.com".into());
    w.ctx.shared_store.insert(s);
    if let Some(t) = token {
        let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
        roolify::github::save_token(&w.ctx.db, &key, t)
            .await
            .unwrap();
    }
    (w, builder)
}

fn states(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|(_, _, b)| b["state"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
#[serial]
async fn a_github_deploy_reports_pending_then_success_on_its_commit() {
    let (api, seen) = github_api(201).await;
    let (w, _) = github_world(&api, Some("ghp_x")).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(states(&seen), ["pending", "success"]);
    let path = format!("/repos/acme/blog/statuses/{}", fake_builder::SHA);
    for (p, auth, body) in seen.lock().unwrap().iter() {
        assert_eq!((p.as_str(), auth.as_str()), (path.as_str(), "Bearer ghp_x"));
        assert_eq!(
            body["target_url"],
            format!("https://panel.example.com/deployments/{}", d.id)
        );
        assert_eq!(body["context"], "roolify/blog");
    }
}

#[tokio::test]
#[serial]
async fn a_failed_github_deploy_reports_failure() {
    let (api, seen) = github_api(201).await;
    let (w, builder) = github_world(&api, Some("ghp_x")).await;
    builder.fail_build("npm ERR! missing script: build");
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert_eq!(states(&seen), ["pending", "failure"]);
}

#[tokio::test]
#[serial]
async fn without_a_token_no_status_is_sent() {
    let (api, seen) = github_api(201).await;
    let (w, _) = github_world(&api, None).await;
    assert_eq!(deploy_once(&w).await.status, "succeeded");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn a_refused_status_call_is_logged_and_never_fails_the_deploy() {
    let (api, seen) = github_api(500).await;
    let (w, _) = github_world(&api, Some("ghp_x")).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert_eq!(states(&seen), ["pending", "success"]);
    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, d.id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("could not post the GitHub commit status")),
        "{lines:?}"
    );
}

#[tokio::test]
#[serial]
async fn a_job_takes_its_fields_else_its_own_advanced_limits() {
    let w = world(healthy_port().await).await;
    let job = sibling(&w, "migrate", "job", Some(w.app_id)).await;
    set_component(&w.ctx, job.id, |a| {
        a.advanced = Set(Some("mem_limit: 1g\ncpus: 2".into()));
        a.cpu_limit = Set(Some("0.25".into()));
    })
    .await;
    assert_eq!(deploy_once(&w).await.status, "succeeded");
    let adv = w.engine.jobs().remove(0).advanced;
    assert_eq!(
        (adv.nano_cpus, adv.mem_limit),
        (Some(250_000_000), Some(1 << 30))
    );
}

#[tokio::test]
#[serial]
async fn a_status_is_never_left_pending_when_the_run_errors() {
    let (api, seen) = github_api(201).await;
    let (w, _) = github_world(&api, Some("ghp_x")).await;
    // Once the commit is marked pending, every write to deployments fails,
    // as with a full disk: the run ends in an error, not a recorded failure.
    let db = w.ctx.db.clone();
    let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b = blocked.clone();
    *HOOK.lock().unwrap() = Some(Box::new(move || {
        if !b.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let db = db.clone();
            tokio::spawn(async move {
                use sea_orm::ConnectionTrait;
                db.execute_unprepared(
                    "CREATE TRIGGER no_writes BEFORE UPDATE ON deployments \
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .await
                .unwrap();
            })
        } else {
            tokio::spawn(async {})
        }
    }));
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let ran = deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id).await;
    *HOOK.lock().unwrap() = None;
    {
        use sea_orm::ConnectionTrait;
        w.ctx
            .db
            .execute_unprepared("DROP TRIGGER IF EXISTS no_writes")
            .await
            .unwrap();
    }
    assert!(ran.is_err());
    assert_eq!(states(&seen), ["pending", "failure"]);
}

#[tokio::test]
#[serial]
async fn a_run_that_errors_keeps_the_success_of_a_component_that_switched() {
    let (api, seen) = github_api(201).await;
    let (w, _) = github_world(&api, Some("ghp_x")).await;
    // "web2" swaps after blog and fails its check; recording that failure
    // errors, as with a full disk.
    let web2 = own(&w, "web2", "public", "").await;
    set_component(&w.ctx, web2.id, |a| {
        a.git_url = Set(Some("git@github.com:acme/web2.git".into()));
        a.git_branch = Set(Some("main".into()));
        a.port = Set(i64::from(dead_port()));
    })
    .await;
    {
        use sea_orm::ConnectionTrait;
        w.ctx
            .db
            .execute_unprepared(
                "CREATE TRIGGER no_failures BEFORE UPDATE ON deployments \
                 WHEN NEW.status = 'failed' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .await
            .unwrap();
    }
    let group = app(&w.ctx, w.app_id).await.group_id.unwrap();
    let (gid, _) = deploy::enqueue_group(&w.ctx, group).await.unwrap();
    let ran = deploy::run_group(&Deps::from_ctx(&w.ctx).unwrap(), gid).await;
    {
        use sea_orm::ConnectionTrait;
        w.ctx
            .db
            .execute_unprepared("DROP TRIGGER IF EXISTS no_failures")
            .await
            .unwrap();
    }
    assert!(ran.is_err());
    let by = |ctx: &str| -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(_, _, b)| b["context"] == ctx)
            .map(|(_, _, b)| b["state"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    assert_eq!(by("roolify/blog"), ["pending", "success"]);
    assert_eq!(by("roolify/blog-web2"), ["pending", "failure"]);
}

/// blog's job `migrate`, on `schedule`.
async fn scheduled_job(w: &World, schedule: Option<&str>) -> apps::Model {
    let job = sibling(w, "migrate", "job", Some(w.app_id)).await;
    set_component(&w.ctx, job.id, |a| {
        a.schedule = Set(schedule.map(Into::into));
    })
    .await;
    app(&w.ctx, job.id).await
}

fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
    s.parse().unwrap()
}

#[tokio::test]
#[serial]
async fn a_due_job_runs_alone_with_its_sources_live_image_and_the_apps_variables() {
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("0 2 * * *")).await;
    app_var(&w, "DB", "postgres://db").await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:07Z"))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
    deploy::run(&deps, ids[0]).await.unwrap();

    let d = deployment(&w.ctx, ids[0]).await;
    assert_eq!(
        (
            d.app_id,
            d.status.as_str(),
            d.source.as_str(),
            d.image.as_str()
        ),
        (job.id, "succeeded", "schedule", "img:1"),
        "{:?}",
        d.error
    );
    assert!(d.finished_at.is_some());
    let name = format!("roolify-blog-migrate-job-{}", d.id);
    assert!(w.engine.calls().contains(&format!("run_job {name} img:1")));
    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, d.id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    assert!(lines.contains(&format!("job {name} ran")), "{lines:?}");
    let spec = w.engine.jobs().pop().unwrap();
    assert!(
        spec.env.contains(&("DB".into(), "postgres://db".into())),
        "{:?}",
        spec.env
    );
    // The job ran on its own: blog was not deployed again.
    assert_eq!(deployments_of(&w.ctx, w.app_id).await.len(), 1);
    assert_eq!(app(&w.ctx, job.id).await.current_deployment_id, None);
}

#[tokio::test]
#[serial]
async fn missed_times_are_not_replayed_and_an_empty_schedule_never_runs() {
    let w = world(healthy_port().await).await;
    scheduled_job(&w, Some("0 2 * * *")).await;
    let other = sibling(&w, "seed", "job", Some(w.app_id)).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    for now in [
        "2026-12-05T02:01:00Z",
        "2026-12-05T01:59:59Z",
        "2026-12-05T14:00:00Z",
    ] {
        let ids = roolify::schedule::tick(&deps, at(now)).await.unwrap();
        assert!(ids.is_empty(), "{now}");
    }
    assert!(deployments_of(&w.ctx, other.id).await.is_empty());
}

#[tokio::test]
#[serial]
async fn a_run_is_skipped_and_recorded_while_the_previous_one_is_going() {
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("* * * * *")).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let first = deploy::record_run(&deps, job.id, "schedule")
        .await
        .unwrap()
        .expect("the first run starts");
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:00Z"))
        .await
        .unwrap();
    assert!(ids.is_empty());
    let runs = deployments_of(&w.ctx, job.id).await;
    assert_eq!(runs.len(), 2);
    let skipped = runs.iter().find(|r| r.id != first).unwrap();
    assert_eq!(skipped.status, "skipped");
    assert!(skipped.finished_at.is_some());
    assert!(
        skipped
            .error
            .as_deref()
            .unwrap()
            .contains(&format!("run #{first} is still going")),
        "{:?}",
        skipped.error
    );
    // Once the first run ends, the next time runs.
    deploy::run(&deps, first).await.unwrap();
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:01:00Z"))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
}

#[tokio::test]
#[serial]
async fn a_failed_run_reaches_the_channels() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, None).await;
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, true)
        .await
        .unwrap();
    let deps = Deps::from_ctx(&w.ctx).unwrap();

    // A run that works says nothing.
    let id = deploy::record_run(&deps, job.id, "manual")
        .await
        .unwrap()
        .unwrap();
    deploy::run(&deps, id).await.unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(fake.sent().is_empty());

    w.engine.job_exit(3);
    let id = deploy::record_run(&deps, job.id, "manual")
        .await
        .unwrap()
        .unwrap();
    deploy::run(&deps, id).await.unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert!(d.error.unwrap().contains("job migrate exited 3"));
    assert_eq!(fake.sent(), vec![("webhook".into(), "job.failed".into())]);
}

#[tokio::test]
#[serial]
async fn a_run_cut_short_by_a_restart_fails_and_is_not_run_again() {
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("0 2 * * *")).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let id = deploy::record_run(&deps, job.id, "schedule")
        .await
        .unwrap()
        .unwrap();
    let requeued = deploy::recover(&w.ctx).await.unwrap();
    assert!(!requeued.contains(&id));
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.error.as_deref(), Some("the panel stopped during the run"));
    // Its container goes too, so it never runs beside the next one.
    assert!(w
        .engine
        .calls()
        .contains(&format!("remove roolify-blog-migrate-job-{id}")));
    // The schedule itself is in the database: the next time still runs.
    let ids = roolify::schedule::tick(&deps, at("2026-12-06T02:00:00Z"))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
}

#[tokio::test]
#[serial]
async fn a_run_is_skipped_while_the_job_runs_in_a_deploy() {
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("0 2 * * *")).await;
    // The job's container from blog's deploy #9 is still running.
    w.engine.add(ContainerSpec {
        name: "roolify-blog-migrate-job-9".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog-migrate".into())]),
        ..ContainerSpec::default()
    });
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:00Z"))
        .await
        .unwrap();
    assert!(ids.is_empty());
    let runs = deployments_of(&w.ctx, job.id).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "skipped");
    assert!(
        runs[0]
            .error
            .as_deref()
            .unwrap()
            .contains("roolify-blog-migrate-job-9 is still running"),
        "{:?}",
        runs[0].error
    );
}

/// blog's job with a container left from an earlier run.
async fn job_with_leftover(w: &World) -> apps::Model {
    let job = scheduled_job(w, Some("0 2 * * *")).await;
    w.engine.add(ContainerSpec {
        name: "roolify-blog-migrate-job-9".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog-migrate".into())]),
        ..ContainerSpec::default()
    });
    job
}

#[tokio::test]
#[serial]
async fn a_stopped_leftover_container_does_not_block_the_next_run() {
    let w = world(healthy_port().await).await;
    job_with_leftover(&w).await;
    w.engine.exit("roolify-blog-migrate-job-9");
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:00Z"))
        .await
        .unwrap();
    assert_eq!(ids.len(), 1);
}

#[tokio::test]
#[serial]
async fn docker_failing_at_a_scheduled_time_records_a_failed_run_and_alerts() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let w = world(healthy_port().await).await;
    let job = job_with_leftover(&w).await;
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, false)
        .await
        .unwrap();
    let deps = Deps::from_ctx(&w.ctx).unwrap();

    w.engine.fail_inspect("docker is down");
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:00Z"))
        .await
        .unwrap();
    assert!(ids.is_empty());
    let runs = deployments_of(&w.ctx, job.id).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "failed");
    assert!(
        runs[0].error.as_deref().unwrap().contains("docker is down"),
        "{:?}",
        runs[0].error
    );
    assert_eq!(fake.sent(), vec![("webhook".into(), "job.failed".into())]);
}

#[tokio::test]
#[serial]
async fn a_wedged_docker_does_not_stall_a_tick() {
    let w = world(healthy_port().await).await;
    let job = job_with_leftover(&w).await;
    w.engine.slow_inspect(std::time::Duration::from_secs(60));
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let started = std::time::Instant::now();
    let ids = roolify::schedule::tick(&deps, at("2026-12-05T02:00:00Z"))
        .await
        .unwrap();
    assert!(ids.is_empty());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    let runs = deployments_of(&w.ctx, job.id).await;
    assert_eq!(runs[0].status, "failed");
    assert!(runs[0].error.as_deref().unwrap().contains("did not answer"));
}

/// `deps` with a database that fails every query, like a pool timeout:
/// an empty one, without the panel's tables.
async fn without_db(deps: &Deps) -> Deps {
    let mut broken = deps.clone();
    broken.db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    broken
}

#[tokio::test]
#[serial]
async fn a_minute_the_database_could_not_record_runs_on_the_next_tick() {
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("0 2 * * *")).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut s = roolify::schedule::Scheduler::new(at("2026-12-05T01:59:30Z"));
    assert!(s
        .step(&without_db(&deps).await, at("2026-12-05T02:00:01Z"))
        .await
        .is_empty());
    let ids = s.step(&deps, at("2026-12-05T02:01:01Z")).await;
    assert_eq!(ids.len(), 1);
    assert_eq!(deployments_of(&w.ctx, job.id).await.len(), 1);
    // Once recorded, the minute is not run again.
    assert!(s.step(&deps, at("2026-12-05T02:02:01Z")).await.is_empty());
    assert_eq!(deployments_of(&w.ctx, job.id).await.len(), 1);
}

#[tokio::test]
#[serial]
async fn a_minute_never_recorded_alerts_once_it_leaves_the_catch_up() {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let w = world(healthy_port().await).await;
    let job = scheduled_job(&w, Some("0 2 * * *")).await;
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, false)
        .await
        .unwrap();
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut s = roolify::schedule::Scheduler::new(at("2026-12-05T01:59:30Z"));
    s.step(&without_db(&deps).await, at("2026-12-05T02:00:01Z"))
        .await;
    // The database answers again only after six minutes.
    assert!(s.step(&deps, at("2026-12-05T02:06:01Z")).await.is_empty());
    assert!(deployments_of(&w.ctx, job.id).await.is_empty());
    assert_eq!(fake.sent(), vec![("webhook".into(), "job.failed".into())]);
}

/// A webhook channel whose deliveries the returned fake records.
async fn channel(w: &World) -> support::fake_notifier::FakeNotifier {
    use roolify::notify::{self, ChannelConfig, Notifier};
    let fake = support::fake_notifier::FakeNotifier::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(fake.clone()));
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    notify::create(&w.ctx.db, &key, "ops", &hook, false)
        .await
        .unwrap();
    fake
}

#[tokio::test]
#[serial]
async fn a_minute_that_keeps_failing_is_reported_once() {
    use sea_orm::ConnectionTrait;
    let w = world(healthy_port().await).await;
    scheduled_job(&w, Some("* * * * *")).await;
    let fake = channel(&w).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    // Runs cannot be recorded, but jobs and channels still read.
    w.ctx
        .db
        .execute_unprepared("ALTER TABLE deployments RENAME TO deployments_away")
        .await
        .unwrap();
    let mut s = roolify::schedule::Scheduler::new(at("2026-12-05T01:59:30Z"));
    for minute in 0..=10 {
        s.step(&deps, at(&format!("2026-12-05T02:{minute:02}:01Z")))
            .await;
    }
    w.ctx
        .db
        .execute_unprepared("ALTER TABLE deployments_away RENAME TO deployments")
        .await
        .unwrap();
    // 02:00 to 02:05 left the catch-up while failing: each is told once.
    let expected: Vec<String> = (0..=5)
        .map(|m| format!("Job blog-migrate did not run at 2026-12-05 02:{m:02} UTC"))
        .collect();
    assert_eq!(fake.titles(), expected);
}

#[tokio::test]
#[serial]
async fn one_jobs_docker_failure_fails_only_its_run_in_that_minute() {
    let w = world(healthy_port().await).await;
    let first = scheduled_job(&w, Some("0 2 * * *")).await;
    let second = sibling(&w, "report", "job", Some(w.app_id)).await;
    set_component(&w.ctx, second.id, |a| {
        a.schedule = Set(Some("0 2 * * *".into()));
    })
    .await;
    w.engine.fail_list("blog-report");
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let mut s = roolify::schedule::Scheduler::new(at("2026-12-05T01:59:30Z"));
    let ids = s.step(&deps, at("2026-12-05T02:00:01Z")).await;
    assert_eq!(ids.len(), 1);
    assert!(s.step(&deps, at("2026-12-05T02:01:01Z")).await.is_empty());
    let (a, b) = (
        deployments_of(&w.ctx, first.id).await,
        deployments_of(&w.ctx, second.id).await,
    );
    assert_eq!((a.len(), a[0].status.as_str()), (1, "queued"));
    assert_eq!((b.len(), b[0].status.as_str()), (1, "failed"));
    assert!(b[0].error.as_deref().unwrap().contains("docker is down"));
}

#[tokio::test]
#[serial]
async fn a_failed_preview_build_logs_why_and_leaves_the_app_alone() {
    use roolify::{
        models::groups,
        preview::{self, Action, Opened, PullRequest},
    };
    let (w, builder) = git_world(healthy_port().await).await;
    let blog = app(&w.ctx, w.app_id).await;
    let group = groups::Entity::find_by_id(blog.group_id.unwrap())
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    let pr = PullRequest {
        number: 7,
        action: Some(Action::Open),
        head: "feature/x".into(),
        base: "main".into(),
        fork: false,
    };
    let Opened::Deployed { run, .. } = preview::open(&w.ctx, &group, &blog, &pr).await.unwrap()
    else {
        panic!("the first preview does not wait");
    };
    builder.fail_build("npm ERR! missing script: build");
    deploy::run_group(&Deps::from_ctx(&w.ctx).unwrap(), run)
        .await
        .unwrap();

    let copy = apps::Model::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .unwrap();
    assert!(builder
        .calls()
        .contains(&"clone https://example.com/acme/blog.git feature/x - key=false".to_string()));
    let d = deployments::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.app_id == copy.id)
        .unwrap();
    assert_eq!(d.status, "failed");
    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, d.id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("missing script")),
        "{lines:?}"
    );
    // The App keeps serving its own version, untouched.
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    assert_eq!(w.engine.names(), ["roolify-blog-1"]);
    assert!(!w
        .engine
        .calls()
        .iter()
        .any(|c| c.contains("roolify-blog-1")));
    assert!(w.proxy.configs().is_empty(), "Caddy was not touched");
}

/// Blog's App and blog, the component pull request events reach.
async fn previews_on(w: &World) -> (roolify::models::groups::Model, apps::Model) {
    use roolify::models::groups;
    let blog = app(&w.ctx, w.app_id).await;
    let g = groups::Entity::find_by_id(blog.group_id.unwrap())
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    (g, blog)
}

fn pull(number: i64) -> roolify::preview::PullRequest {
    roolify::preview::PullRequest {
        number,
        action: Some(roolify::preview::Action::Open),
        head: "feature/x".into(),
        base: "main".into(),
        fork: false,
    }
}

#[tokio::test]
#[serial]
async fn a_preview_closed_during_its_deploy_is_removed_when_the_deploy_ends() {
    use loco_rs::bgworker::BackgroundWorker;
    use roolify::{
        preview::{self, Closed, Opened},
        workers::deploy::{DeployArgs, DeployWorker},
    };
    let (w, _builder) = git_world(healthy_port().await).await;
    let (g, blog) = previews_on(&w).await;
    let Opened::Deployed { run, .. } = preview::open(&w.ctx, &g, &blog, &pull(7)).await.unwrap()
    else {
        panic!("the first preview does not wait");
    };
    assert_eq!(
        preview::close(&w.ctx, &g, 7).await.unwrap(),
        Closed::AfterDeploy
    );
    let p = roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .expect("kept while its deploy is queued");
    DeployWorker::build(&w.ctx)
        .perform(DeployArgs {
            deployment_id: 0,
            group_deployment_id: Some(run),
        })
        .await
        .unwrap();
    assert!(
        roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
            .await
            .unwrap()
            .is_none()
    );
    assert!(apps::Model::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .is_none());
    assert_eq!(w.engine.names(), ["roolify-blog-1"]);
    let calls = w.engine.calls();
    assert!(calls.contains(&format!("remove_network roolify-app-{}", p.id)));
    assert!(!calls.iter().any(|c| c.starts_with("run ")), "{calls:?}");
}

#[tokio::test]
#[serial]
async fn simultaneous_pull_request_events_keep_one_preview_and_the_cap() {
    use roolify::preview::{self, Opened};
    let (w, _builder) = git_world(healthy_port().await).await;
    let (g, blog) = previews_on(&w).await;
    // The same opened event delivered twice at once.
    let (one, three, four) = (pull(1), pull(3), pull(4));
    let (a, b) = tokio::join!(
        preview::open(&w.ctx, &g, &blog, &one),
        preview::open(&w.ctx, &g, &blog, &one)
    );
    assert!(a.is_ok() && b.is_ok(), "{a:?} {b:?}");
    preview::open(&w.ctx, &g, &blog, &pull(2)).await.unwrap();
    // Two pull requests race for the last slot: one waits.
    let (c, d) = tokio::join!(
        preview::open(&w.ctx, &g, &blog, &three),
        preview::open(&w.ctx, &g, &blog, &four)
    );
    let waiting = [c.unwrap(), d.unwrap()]
        .into_iter()
        .filter(|o| matches!(o, Opened::Waiting { .. }))
        .count();
    assert_eq!(waiting, 1);
    assert_eq!(preview::of(&w.ctx.db, g.id).await.unwrap().len(), 4);
}

/// Mark every App deploy finished, as if the worker had run them.
async fn finish_runs(ctx: &AppContext) {
    use roolify::models::_entities::group_deployments;
    group_deployments::Entity::update_many()
        .col_expr(group_deployments::Column::Status, "succeeded".into())
        .exec(&ctx.db)
        .await
        .unwrap();
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, "succeeded".into())
        .exec(&ctx.db)
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn a_reopen_while_the_preview_is_removed_gets_a_preview() {
    use roolify::preview;
    let (w, _builder) = git_world(healthy_port().await).await;
    let (g, blog) = previews_on(&w).await;
    preview::open(&w.ctx, &g, &blog, &pull(7)).await.unwrap();
    finish_runs(&w.ctx).await;
    let p = roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .unwrap();
    // Closed, then reopened while the removal runs.
    let reopen = pull(7);
    let (closed, reopened) = tokio::join!(
        preview::retire(&w.ctx, &p),
        preview::open(&w.ctx, &g, &blog, &reopen)
    );
    closed.unwrap();
    reopened.unwrap();
    let again = roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .expect("the reopened pull request has a preview");
    assert!(preview::last_run(&w.ctx.db, again.id)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
#[serial]
async fn a_preview_closed_during_a_component_deploy_waits_for_it() {
    use loco_rs::bgworker::BackgroundWorker;
    use roolify::{
        preview::{self, Closed},
        workers::deploy::{DeployArgs, DeployWorker},
    };
    let (w, _builder) = git_world(healthy_port().await).await;
    let (g, blog) = previews_on(&w).await;
    preview::open(&w.ctx, &g, &blog, &pull(7)).await.unwrap();
    finish_runs(&w.ctx).await;
    // One component deployed from its own page.
    let copy = apps::Model::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .unwrap();
    let id = deploy::enqueue(&w.ctx, copy.id, None).await.unwrap();
    assert_eq!(
        preview::close(&w.ctx, &g, 7).await.unwrap(),
        Closed::AfterDeploy
    );
    DeployWorker::build(&w.ctx)
        .perform(DeployArgs {
            deployment_id: id,
            group_deployment_id: None,
        })
        .await
        .unwrap();
    assert!(apps::Model::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .is_none());
    assert!(!w.engine.calls().iter().any(|c| c.starts_with("run ")));
}

#[tokio::test]
#[serial]
async fn a_closing_preview_whose_removal_failed_is_removed_by_hand() {
    use loco_rs::bgworker::BackgroundWorker;
    use roolify::{
        preview::{self, Closed, Opened},
        workers::deploy::{DeployArgs, DeployWorker},
    };
    let (w, _builder) = git_world(healthy_port().await).await;
    let (g, blog) = previews_on(&w).await;
    let Opened::Deployed { run, .. } = preview::open(&w.ctx, &g, &blog, &pull(7)).await.unwrap()
    else {
        panic!("the first preview does not wait");
    };
    preview::close(&w.ctx, &g, 7).await.unwrap();
    w.engine.add(ContainerSpec {
        name: "roolify-blog-pr-7-9".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog-pr-7".into())]),
        ..ContainerSpec::default()
    });
    w.engine.fail_remove("docker is down");
    DeployWorker::build(&w.ctx)
        .perform(DeployArgs {
            deployment_id: 0,
            group_deployment_id: Some(run),
        })
        .await
        .unwrap();
    let p = roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .expect("kept: Docker refused");
    // The skipped run is over, so Remove removes instead of waiting again.
    w.engine.allow_remove();
    assert_eq!(preview::retire(&w.ctx, &p).await.unwrap(), Closed::Removed);
    assert!(
        roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
#[serial]
async fn a_database_publishes_its_public_port_only_while_its_password_is_strong() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.kind = Set("postgres".into());
        a.image = Set("postgres:17-alpine".into());
        a.public_port = Set(Some(15432));
    })
    .await;
    own_var(&w, "POSTGRES_PASSWORD", "0f3a9c1d7e2b4a6f8c0d1e2f3a4b5c6d").await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w
        .engine
        .container(&format!("roolify-blog-{}", d.id))
        .unwrap();
    assert_eq!(
        c.advanced.ports,
        [roolify::advanced::PortMap {
            host: 15432,
            container: 5432,
            udp: false
        }]
    );

    // Another image may serve the port without the password.
    set_component(&w.ctx, w.app_id, |a| {
        a.image = Set("bitnami/postgresql:17".into());
    })
    .await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w
        .engine
        .container(&format!("roolify-blog-{}", d.id))
        .unwrap();
    assert!(c.advanced.ports.is_empty(), "{:?}", c.advanced.ports);
    set_component(&w.ctx, w.app_id, |a| {
        a.image = Set("postgres:17-alpine".into());
    })
    .await;

    // A weak password, set after the port was opened, keeps it closed.
    let key = w.ctx.shared_store.get::<SecretKey>().unwrap();
    let mut v: env_vars::ActiveModel = env_vars::Entity::find()
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    v.value_sealed = Set(key.seal("postgres"));
    v.update(&w.ctx.db).await.unwrap();
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w
        .engine
        .container(&format!("roolify-blog-{}", d.id))
        .unwrap();
    assert!(c.advanced.ports.is_empty(), "{:?}", c.advanced.ports);
    let lines: Vec<String> = deployment_logs::since(&w.ctx.db, d.id, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.line)
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("public port stays closed:")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("postgres\"")));
}

#[tokio::test]
#[serial]
async fn a_database_with_a_custom_command_or_entrypoint_publishes_no_port() {
    let cases = [
        (
            "redis",
            "REDIS_PASSWORD",
            Some("redis-server --protected-mode no"),
            None,
        ),
        (
            "redis",
            "REDIS_PASSWORD",
            None,
            Some("entrypoint: ['sh', '-c', 'exec redis-server --protected-mode no', 'x']"),
        ),
        (
            "postgres",
            "POSTGRES_PASSWORD",
            Some("sh -c 'exec postgres'"),
            None,
        ),
        (
            "postgres",
            "POSTGRES_PASSWORD",
            None,
            Some("entrypoint: ['postgres']"),
        ),
        (
            "keydb",
            "KEYDB_PASSWORD",
            Some("keydb-server --protected-mode no"),
            None,
        ),
    ];
    for (kind, var, command, advanced) in cases {
        let w = world(healthy_port().await).await;
        set_component(&w.ctx, w.app_id, |a| {
            a.kind = Set(kind.into());
            a.image = Set(roolify::models::databases::find(kind).unwrap().image.into());
            a.public_port = Set(Some(15432));
            a.command = Set(command.map(Into::into));
            a.advanced = Set(advanced.map(Into::into));
        })
        .await;
        own_var(&w, var, "0f3a9c1d7e2b4a6f8c0d1e2f3a4b5c6d").await;
        let d = deploy_once(&w).await;
        assert_eq!(d.status, "succeeded", "{kind}: {:?}", d.error);
        let c = w
            .engine
            .container(&format!("roolify-blog-{}", d.id))
            .unwrap();
        assert!(
            c.advanced.ports.is_empty(),
            "{kind} {command:?} {advanced:?}"
        );
    }
}

#[tokio::test]
#[serial]
async fn a_deploy_that_closes_the_port_never_starts_the_old_container_again() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.kind = Set("postgres".into());
        a.public_port = Set(Some(15432));
    })
    .await;
    // The password was weakened after the port was opened.
    own_var(&w, "POSTGRES_PASSWORD", "postgres").await;
    w.engine.fail_run("no start");
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    let calls = w.engine.calls();
    assert!(
        calls.contains(&"remove roolify-blog-1".to_string()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"start roolify-blog-1".to_string()),
        "{calls:?}"
    );
}

/// A database with its port open on the official Postgres image.
async fn open_postgres(w: &World) {
    set_component(&w.ctx, w.app_id, |a| {
        a.kind = Set("postgres".into());
        a.image = Set("postgres:17-alpine".into());
        a.public_port = Set(Some(15432));
    })
    .await;
    own_var(w, "POSTGRES_PASSWORD", "0f3a9c1d7e2b4a6f8c0d1e2f3a4b5c6d").await;
}

async fn rollback_once(w: &World, image: &str) -> deployments::Model {
    let d = deployments::ActiveModel {
        app_id: Set(w.app_id),
        status: Set("queued".into()),
        image: Set(image.into()),
        source: Set("rollback".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), d.id)
        .await
        .unwrap();
    deployment(&w.ctx, d.id).await
}

#[tokio::test]
#[serial]
async fn an_open_port_runs_the_pulled_official_image_by_its_id() {
    let w = world(healthy_port().await).await;
    open_postgres(&w).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let c = w
        .engine
        .container(&format!("roolify-blog-{}", d.id))
        .unwrap();
    assert_eq!(
        c.image, "sha256:id-postgres:17-alpine",
        "started by the pulled ID"
    );
    assert_eq!(c.advanced.ports.len(), 1);

    // A rollback pulls too, and runs by ID.
    let d = rollback_once(&w, "postgres:17-alpine").await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert!(
        w.engine
            .calls()
            .iter()
            .filter(|c| *c == "pull postgres:17-alpine")
            .count()
            >= 2
    );
    let c = w
        .engine
        .container(&format!("roolify-blog-{}", d.id))
        .unwrap();
    assert_eq!(c.image, "sha256:id-postgres:17-alpine");
    assert_eq!(c.advanced.ports.len(), 1);
}

#[tokio::test]
#[serial]
async fn a_local_look_alike_of_the_official_image_never_gets_the_port() {
    let w = world(healthy_port().await).await;
    open_postgres(&w).await;
    // A Compose build tagged its own image postgres:17-alpine on this host.
    w.engine.shadow("postgres:17-alpine");
    for rollback in [false, true] {
        let d = if rollback {
            rollback_once(&w, "postgres:17-alpine").await
        } else {
            deploy_once(&w).await
        };
        assert_eq!(d.status, "succeeded", "{:?}", d.error);
        let c = w
            .engine
            .container(&format!("roolify-blog-{}", d.id))
            .unwrap();
        assert!(
            c.advanced.ports.is_empty(),
            "{} {:?}",
            d.source,
            c.advanced.ports
        );
        let lines: Vec<String> = deployment_logs::since(&w.ctx.db, d.id, 0)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.line)
            .collect();
        assert!(
            lines.iter().any(|l| l.contains("not the official image")),
            "{lines:?}"
        );
    }

    // A rollback whose pull fails does not run at all.
    w.engine.fail_pull("registry down");
    let d = rollback_once(&w, "postgres:17-alpine").await;
    assert_eq!(d.status, "failed");
}

#[tokio::test]
#[serial]
async fn every_container_the_panel_creates_caps_its_log() {
    use roolify::engine::create_body;
    let capped = |spec: &ContainerSpec| {
        let log = create_body(spec).host_config.unwrap().log_config.unwrap();
        assert_eq!(log.typ.as_deref(), Some("json-file"), "{}", spec.name);
        assert_eq!(
            log.config.unwrap(),
            std::collections::HashMap::from([
                ("max-size".to_string(), "10m".to_string()),
                ("max-file".to_string(), "3".to_string()),
            ]),
            "{}",
            spec.name
        );
    };
    let w = world(healthy_port().await).await;
    // An App component and its job run.
    sibling(&w, "migrate", "job", Some(w.app_id)).await;
    assert_eq!(deploy_once(&w).await.status, "succeeded");
    assert!(!w.engine.jobs().is_empty());
    w.engine.jobs().iter().for_each(capped);
    let running = |w: &World| {
        let names = w.engine.names();
        assert!(!names.is_empty());
        names
            .iter()
            .map(|n| w.engine.container(n).unwrap())
            .collect::<Vec<_>>()
    };
    running(&w).iter().for_each(capped);
    // A database.
    let mut a: apps::ActiveModel = app(&w.ctx, w.app_id).await.into();
    a.kind = Set("redis".into());
    a.update(&w.ctx.db).await.unwrap();
    assert_eq!(deploy_once(&w).await.status, "succeeded");
    running(&w).iter().for_each(capped);
    // Caddy.
    capped(&roolify::boot::caddy_spec(
        std::path::Path::new("/etc/caddy"),
        true,
    ));
}

/// Put App "blog" on server "edge" (198.51.100.9), whose Docker already
/// runs roolify-blog-1. Returns the fake connector and the server id.
async fn on_server(w: &World) -> (support::fake_connector::FakeConnector, i64) {
    use roolify::{models::servers, servers::Connector};
    let connector = support::fake_connector::FakeConnector::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let key: SecretKey = w.ctx.shared_store.get().unwrap();
    let s = servers::create(
        &w.ctx.db,
        &key,
        &servers::NewServer {
            name: "edge".into(),
            host: "198.51.100.9".into(),
            port: 22,
            user: "root".into(),
        },
        "private",
        "ssh-ed25519 AAAA",
    )
    .await
    .unwrap();
    let group = app(&w.ctx, w.app_id).await.group_id;
    support::alone::place_on(&w.ctx.db, group, Some(s.id)).await;
    connector.engine(s.id).add(spec("roolify-blog-1"));
    (connector, s.id)
}

#[tokio::test]
#[serial]
async fn an_app_on_a_server_deploys_with_that_servers_docker_and_caddy() {
    let w = world(healthy_port().await).await;
    let (connector, sid) = on_server(&w).await;
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);

    let remote = connector.engine(sid);
    let calls = remote.calls();
    assert!(calls.contains(&"pull img:1".to_string()), "{calls:?}");
    assert!(
        calls.contains(&"run roolify-blog-2".to_string()),
        "{calls:?}"
    );
    assert!(
        calls.contains(&"remove roolify-blog-1".to_string()),
        "{calls:?}"
    );
    // Nothing ran on the panel host.
    assert!(w.engine.calls().is_empty(), "{:?}", w.engine.calls());
    assert!(w.proxy.configs().is_empty());

    // The server's Caddy routes it at the server's sslip host, and does
    // not serve the panel.
    let cfg = connector.proxy(sid).configs().pop().unwrap().to_string();
    assert!(cfg.contains("blog.198-51-100-9.sslip.io"), "{cfg}");
    assert!(cfg.contains(&format!("roolify-blog-2:{}", w.port)), "{cfg}");
    assert!(!cfg.contains("203-0-113-7"), "{cfg}");

    // The panel host's Caddy no longer lists it.
    let settings = w
        .ctx
        .shared_store
        .get::<roolify::settings::Settings>()
        .unwrap();
    roolify::proxy::sync(&w.ctx.db, &settings, &w.proxy, None)
        .await
        .unwrap();
    let local = w.proxy.configs().pop().unwrap().to_string();
    assert!(!local.contains("blog."), "{local}");
}

/// Blog's App over two servers: blog on edge, `db` on the panel host.
async fn over_two_servers(w: &World) -> (support::fake_connector::FakeConnector, i64, apps::Model) {
    let (connector, sid) = on_server(w).await;
    let db = own(w, "db", "internal", "img:db").await;
    assert_eq!(db.server_id, None);
    (connector, sid, db)
}

#[tokio::test]
#[serial]
async fn deploy_all_puts_each_service_on_its_own_server() {
    let w = world(healthy_port().await).await;
    let (connector, sid, _) = over_two_servers(&w).await;
    let (gid, ids) = deploy_all(&w).await;
    let g = group_deployment(&w.ctx, gid).await;
    assert_eq!(g.status, "succeeded", "{:?}", g.error);
    let runs = |calls: Vec<String>| -> Vec<String> {
        calls
            .into_iter()
            .filter(|c| c.starts_with("run "))
            .collect()
    };
    assert_eq!(
        runs(w.engine.calls()),
        [format!("run roolify-blog-db-{}", ids[0])]
    );
    assert_eq!(
        runs(connector.engine(sid).calls()),
        [format!("run roolify-blog-{}", ids[1])]
    );
    // Only the server that runs the public service routes it.
    let cfg = connector.proxy(sid).configs().pop().unwrap().to_string();
    assert!(cfg.contains(&format!("roolify-blog-{}:", ids[1])), "{cfg}");
    assert!(w
        .proxy
        .configs()
        .iter()
        .all(|c| !c.to_string().contains("roolify-blog-")));
}

#[tokio::test]
#[serial]
async fn deploy_all_changes_nothing_while_one_of_its_servers_is_down() {
    let w = world(healthy_port().await).await;
    let (connector, sid, db) = over_two_servers(&w).await;
    connector.unreachable(sid, "SSH failed: Connection refused");
    let (gid, ids) = deploy_all(&w).await;
    let g = group_deployment(&w.ctx, gid).await;
    assert_eq!(g.status, "failed");
    assert!(g.error.unwrap().contains("could not reach server edge"));
    for id in ids {
        assert_eq!(deployment(&w.ctx, id).await.status, "failed");
    }
    assert!(w.engine.calls().is_empty(), "{:?}", w.engine.calls());
    assert_eq!(app(&w.ctx, db.id).await.current_deployment_id, None);
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
}

#[tokio::test]
#[serial]
async fn a_preview_runs_where_each_service_does_and_leaves_both_servers() {
    use roolify::preview::{self, Closed};
    let (w, _builder) = git_world(healthy_port().await).await;
    let (connector, sid, _) = over_two_servers(&w).await;
    let (g, blog) = previews_on(&w).await;
    preview::open(&w.ctx, &g, &blog, &pull(7)).await.unwrap();
    finish_runs(&w.ctx).await;
    let p = roolify::models::groups::find_by_slug(&w.ctx.db, "blog-pr-7")
        .await
        .unwrap()
        .unwrap();
    let mut copies: Vec<_> = roolify::models::groups::components(&w.ctx.db, p.id)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.name.unwrap_or_default(), c.server_id))
        .collect();
    copies.sort();
    assert_eq!(
        copies,
        [("blog".to_string(), Some(sid)), ("db".to_string(), None)]
    );
    assert!(matches!(
        preview::close(&w.ctx, &g, 7).await.unwrap(),
        Closed::Removed
    ));
    let gone = format!("remove_network roolify-app-{}", p.id);
    assert!(w.engine.calls().contains(&gone));
    assert!(connector.engine(sid).calls().contains(&gone));
}

#[tokio::test]
#[serial]
async fn a_server_that_cannot_be_reached_fails_the_deploy_and_says_why() {
    let w = world(healthy_port().await).await;
    let (connector, sid) = on_server(&w).await;
    connector.unreachable(sid, "SSH failed: Connection refused");
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    let err = d.error.unwrap();
    assert!(err.contains("could not reach server edge"), "{err}");
    assert!(err.contains("Connection refused"), "{err}");
    assert!(w.engine.calls().is_empty());
}

#[tokio::test]
#[serial]
async fn config_files_do_not_reach_a_server() {
    let w = world(healthy_port().await).await;
    let (connector, sid) = on_server(&w).await;
    roolify::models::_entities::component_files::ActiveModel {
        app_id: Set(w.app_id),
        path: Set("/etc/app.conf".into()),
        content: Set("x".into()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap();
    let d = deploy_once(&w).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.error.as_deref(), Some(deploy::REMOTE_FILES));
    assert!(!connector
        .engine(sid)
        .calls()
        .contains(&"run roolify-blog-2".to_string()));
}

/// Give "blog" build settings through the model, as the drawer does.
async fn with_build_settings(w: &World) {
    let key: SecretKey = w.ctx.shared_store.get().unwrap();
    let form = roolify::models::apps::BuildForm {
        build_dir: "services/api".into(),
        dockerfile: "Prod.Dockerfile".into(),
        build_args: "NODE_VERSION=22".into(),
        build_secrets: "NPM_TOKEN=npm-very-secret".into(),
        clear_secrets: None,
    };
    let saved = app(&w.ctx, w.app_id)
        .await
        .set_build(&w.ctx.db, &key, &form)
        .await;
    assert!(saved.is_ok());
}

fn expected_opts() -> Option<fake_builder::Opts> {
    Some((
        "services/api".into(),
        "Prod.Dockerfile".into(),
        vec![("NODE_VERSION".into(), "22".into())],
        vec![("NPM_TOKEN".into(), "npm-very-secret".into())],
    ))
}

#[tokio::test]
#[serial]
async fn build_settings_reach_the_build_and_secrets_stay_out_of_the_log() {
    let (w, builder) = git_world(healthy_port().await).await;
    with_build_settings(&w).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert_eq!(builder.last_opts(), expected_opts());
    let lines = log_lines(&w.ctx, id).await;
    assert!(lines.contains(&"echo ********".to_string()), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("npm-very-secret")));
}

#[tokio::test]
#[serial]
async fn build_settings_reach_a_build_server_too() {
    let (w, _panel, remote) = build_server_world(healthy_port().await).await;
    with_build_settings(&w).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert_eq!(remote.last_opts(), expected_opts());
    let lines = log_lines(&w.ctx, id).await;
    assert!(
        !lines.iter().any(|l| l.contains("npm-very-secret")),
        "{lines:?}"
    );
}

#[tokio::test]
#[serial]
async fn a_cancelled_queued_deploy_never_runs() {
    let (w, builder) = git_world(healthy_port().await).await;
    let hub: roolify::loghub::LogHub = w.ctx.shared_store.get().unwrap();
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    assert!(deploy::cancel(&w.ctx.db, &hub, id).await.unwrap());
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "cancelled");
    assert_eq!(d.error.as_deref(), Some(deploy::CANCELLED));
    assert!(builder.calls().is_empty(), "{:?}", builder.calls());
    assert!(!deploy::cancel(&w.ctx.db, &hub, id).await.unwrap(), "once");
}

#[tokio::test]
#[serial]
async fn stopping_a_running_build_keeps_the_old_version_and_tells_nobody() {
    let (w, builder) = git_world(healthy_port().await).await;
    let fake = channel(&w).await;
    builder.hang_build();
    let hub: roolify::loghub::LogHub = w.ctx.shared_store.get().unwrap();
    let serving = app(&w.ctx, w.app_id).await.current_deployment_id;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let running = tokio::spawn(async move { deploy::run(&deps, id).await });
    for _ in 0..100 {
        if deployment(&w.ctx, id).await.step.as_deref() == Some("build") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(deploy::cancel(&w.ctx.db, &hub, id).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(5), running)
        .await
        .expect("the build stops")
        .unwrap()
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "cancelled");
    assert_eq!(d.step.as_deref(), Some("build"));
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, serving);
    assert_eq!(w.engine.names(), ["roolify-blog-1"], "nothing started");
    assert!(fake.sent().is_empty(), "{:?}", fake.sent());
    let lines = log_lines(&w.ctx, id).await;
    assert!(lines.contains(&"==> cancelled".to_string()), "{lines:?}");
    assert!(!lines.contains(&"#1 DONE".to_string()));
}

#[tokio::test]
#[serial]
async fn a_deploy_past_its_build_cannot_be_cancelled() {
    let w = world(healthy_port().await).await;
    let hub: roolify::loghub::LogHub = w.ctx.shared_store.get().unwrap();
    // The serving deploy has ended; a running one past its build goes on.
    let one = app(&w.ctx, w.app_id).await.current_deployment_id.unwrap();
    assert!(!deploy::cancel(&w.ctx.db, &hub, one).await.unwrap());
    let mut d: deployments::ActiveModel = deployment(&w.ctx, one).await.into();
    d.status = Set("running".into());
    d.source = Set("git".into());
    d.step = Set(Some("health".into()));
    d.update(&w.ctx.db).await.unwrap();
    assert!(!deploy::cancel(&w.ctx.db, &hub, one).await.unwrap());
    assert_eq!(deployment(&w.ctx, one).await.status, "running");
}

#[tokio::test]
#[serial]
async fn a_failed_builds_error_masks_its_secrets_too() {
    let (w, builder) = git_world(healthy_port().await).await;
    let fake = channel(&w).await;
    with_build_settings(&w).await;
    builder.fail_build("curl: 401 for token npm-very-secret");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "failed");
    assert_eq!(
        d.error.as_deref(),
        Some("curl: 401 for token ********"),
        "the row and the alert"
    );
    let lines = log_lines(&w.ctx, id).await;
    assert!(
        !lines.iter().any(|l| l.contains("npm-very-secret")),
        "{lines:?}"
    );
    assert_eq!(fake.sent().len(), 1, "the failure is announced, masked");
}

#[tokio::test]
#[serial]
async fn a_cancel_that_comes_too_late_leaves_no_error_on_a_success() {
    let w = world(healthy_port().await).await;
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    // As if a cancel landed after the last check before the swap.
    let mut d: deployments::ActiveModel = deployment(&w.ctx, id).await.into();
    d.error = Set(Some(deploy::CANCELLED.into()));
    d.update(&w.ctx.db).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let d = deployment(&w.ctx, id).await;
    assert_eq!(d.status, "succeeded");
    assert_eq!(d.error, None);
}

#[tokio::test]
#[serial]
async fn a_container_learns_its_deploy_context_and_a_variable_of_the_same_name_wins() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.domain = Set(Some("blog.example.com".into()));
    })
    .await;
    own_var(&w, "SITE_URL", "${ROOLIFY_URL}").await;
    own_var(&w, "ROOLIFY_ENVIRONMENT", "custom").await;
    deploy_once(&w).await;
    let env = w.engine.container("roolify-blog-2").unwrap().env;
    let has = |k: &str, v: &str| env.contains(&(k.into(), v.into()));
    assert!(has("ROOLIFY_URL", "https://blog.example.com"), "{env:?}");
    assert!(has("SITE_URL", "https://blog.example.com"), "{env:?}");
    assert!(has("ROOLIFY_PREVIEW", "false"), "{env:?}");
    assert!(has("ROOLIFY_ENVIRONMENT", "custom"), "{env:?}");
    // An image deploy has no commit.
    assert!(
        !env.iter().any(|(k, _)| k == "ROOLIFY_COMMIT_SHA"),
        "{env:?}"
    );
}

/// Wait until `f` holds, or fail after a few seconds.
async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

#[tokio::test]
#[serial]
async fn a_deploy_waits_for_a_restart_under_way() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| a.one_at_a_time = Set(true)).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let gate = w.engine.hold_stop("roolify-blog-1");
    roolify::runtime::act(
        &deps,
        &app(&w.ctx, w.app_id).await,
        roolify::runtime::Action::Restart,
    )
    .await
    .unwrap();
    until("the restart stops the container", || {
        w.engine
            .calls()
            .iter()
            .any(|c| c.starts_with("stop_graceful roolify-blog-1"))
    })
    .await;

    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let deploy = tokio::spawn({
        let deps = deps.clone();
        async move { deploy::run(&deps, id).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !w.engine.calls().iter().any(|c| c == "run roolify-blog-2"),
        "the deploy started while the restart held the component: {:?}",
        w.engine.calls()
    );
    gate.notify_one();
    deploy.await.unwrap().unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");

    // The restart's start came first; the deploy then stopped that
    // container before starting its own, so the two never ran together.
    let calls = w.engine.calls();
    let restarted = position(&calls, "start roolify-blog-1");
    let new = position(&calls, "run roolify-blog-2");
    assert!(restarted < new, "{calls:?}");
    let stopped_again = calls
        .iter()
        .enumerate()
        .skip(restarted)
        .position(|(_, c)| c.starts_with("stop_graceful roolify-blog-1"))
        .map(|p| p + restarted);
    assert!(stopped_again.is_some_and(|s| s < new), "{calls:?}");
}

#[tokio::test]
#[serial]
async fn a_restart_during_a_deploy_is_refused() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| a.one_at_a_time = Set(true)).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    // The stop-first deploy stops the old container and holds there.
    let gate = w.engine.hold_stop("roolify-blog-1");
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let deploy = tokio::spawn({
        let deps = deps.clone();
        async move { deploy::run(&deps, id).await }
    });
    until("the deploy stops the old container", || {
        w.engine
            .calls()
            .iter()
            .any(|c| c.starts_with("stop_graceful roolify-blog-1"))
    })
    .await;
    for action in [
        roolify::runtime::Action::Start,
        roolify::runtime::Action::Restart,
    ] {
        let err = roolify::runtime::act(&deps, &app(&w.ctx, w.app_id).await, action)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("under way"), "{err}");
    }
    gate.notify_one();
    deploy.await.unwrap().unwrap();
    assert_eq!(deployment(&w.ctx, id).await.status, "succeeded");
    assert!(
        !w.engine.calls().iter().any(|c| c == "start roolify-blog-1"),
        "{:?}",
        w.engine.calls()
    );
}

#[tokio::test]
#[serial]
async fn a_hung_docker_stop_lets_go_of_the_component() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| a.grace_secs = Set(0)).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    // The stop never returns, like a wedged Docker daemon.
    let _gate = w.engine.hold_stop("roolify-blog-1");
    roolify::runtime::act(
        &deps,
        &app(&w.ctx, w.app_id).await,
        roolify::runtime::Action::Stop,
    )
    .await
    .unwrap();
    let limit = roolify::runtime::ENGINE_SLACK + std::time::Duration::from_secs(5);
    let held = tokio::time::timeout(limit, roolify::runtime::hold(&[w.app_id])).await;
    assert!(held.is_ok(), "a hung stop kept deploys out");
    drop(held);
    let why = roolify::runtime::last_failure(w.app_id).unwrap_or_default();
    assert!(why.contains("did not answer"), "{why}");
}

#[tokio::test]
#[serial]
async fn a_deploy_waits_for_a_slow_docker_start_to_return() {
    let w = world(healthy_port().await).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    // The start takes longer than the stop slack, like a busy host.
    let gate = w.engine.hold_start("roolify-blog-1");
    roolify::runtime::act(
        &deps,
        &app(&w.ctx, w.app_id).await,
        roolify::runtime::Action::Start,
    )
    .await
    .unwrap();
    let past = roolify::runtime::ENGINE_SLACK + std::time::Duration::from_secs(1);
    assert!(
        tokio::time::timeout(past, roolify::runtime::hold(&[w.app_id]))
            .await
            .is_err(),
        "a deploy got in while the start could still land"
    );
    gate.notify_one();
    let wait = std::time::Duration::from_secs(5);
    assert!(
        tokio::time::timeout(wait, roolify::runtime::hold(&[w.app_id]))
            .await
            .is_ok()
    );
    assert_eq!(roolify::runtime::last_failure(w.app_id), None);
}

/// `deploy::run` of a new deployment of "blog", given up on after `limit`.
async fn deploy_within(w: &World, limit: std::time::Duration) -> deployments::Model {
    let id = deploy::enqueue(&w.ctx, w.app_id, None).await.unwrap();
    let ran = tokio::time::timeout(limit, deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)).await;
    assert!(
        ran.is_ok(),
        "a hung Docker kept the deploy, and its lock, for good"
    );
    deployment(&w.ctx, id).await
}

/// The deps' setting for how long a pull may go without progress.
fn pull_idle_secs(ctx: &AppContext, secs: u64) {
    let mut s = ctx
        .shared_store
        .get::<roolify::settings::Settings>()
        .unwrap();
    s.pull_idle_secs = secs;
    ctx.shared_store.insert(s);
}

#[tokio::test]
#[serial]
async fn a_pull_idle_limit_of_0_still_lets_a_pull_finish() {
    let w = world(healthy_port().await).await;
    pull_idle_secs(&w.ctx, 0);
    let d = deploy_within(&w, std::time::Duration::from_secs(10)).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
}

#[tokio::test]
#[serial]
async fn a_pull_that_stops_making_progress_fails_the_deploy() {
    let w = world(healthy_port().await).await;
    // The registry answers nothing more, like a stalled pull.
    w.engine.hang("pull");
    // 0 is taken as the least, 1 s without progress.
    pull_idle_secs(&w.ctx, 0);
    let d = deploy_within(&w, std::time::Duration::from_secs(10)).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.step.as_deref(), Some("pull"));
    let why = d.error.unwrap_or_default();
    assert!(why.contains("no progress for 1s"), "{why}");
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    let free = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        roolify::runtime::hold(&[w.app_id]),
    )
    .await;
    assert!(free.is_ok(), "the component stayed locked");
}

#[tokio::test]
#[serial]
async fn a_hung_docker_network_call_fails_the_deploy_and_lets_go_of_the_component() {
    let w = world(healthy_port().await).await;
    w.engine.hang("ensure_network");
    let limit = roolify::runtime::ENGINE_SLACK + std::time::Duration::from_secs(5);
    let d = deploy_within(&w, limit).await;
    assert_eq!(d.status, "failed");
    assert_eq!(d.step.as_deref(), Some("start"));
    let why = d.error.unwrap_or_default();
    assert!(why.contains("did not answer"), "{why}");
    // The old version keeps serving.
    assert_eq!(app(&w.ctx, w.app_id).await.current_deployment_id, Some(1));
    assert!(w.engine.names().contains(&"roolify-blog-1".to_string()));
}

#[tokio::test]
#[serial]
async fn a_hung_stop_before_a_stop_first_start_fails_the_deploy_and_says_so() {
    let w = world(healthy_port().await).await;
    set_component(&w.ctx, w.app_id, |a| {
        a.one_at_a_time = Set(true);
        a.grace_secs = Set(0);
    })
    .await;
    let _gate = w.engine.hold_stop("roolify-blog-1");
    let limit = roolify::runtime::ENGINE_SLACK + std::time::Duration::from_secs(5);
    let d = deploy_within(&w, limit).await;
    assert_eq!(d.status, "failed");
    let why = d.error.unwrap_or_default();
    assert!(why.contains("could not stop roolify-blog-1"), "{why}");
    assert!(why.contains("may still stop later"), "{why}");
    assert!(!w.engine.calls().iter().any(|c| c == "run roolify-blog-2"));
}

#[tokio::test]
#[serial]
async fn a_hung_docker_remove_at_cleanup_is_logged_and_the_deploy_succeeds() {
    let w = world(healthy_port().await).await;
    w.engine.hang("remove");
    let limit = roolify::runtime::ENGINE_SLACK + std::time::Duration::from_secs(5);
    let d = deploy_within(&w, limit).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let lines = log_lines(&w.ctx, d.id).await;
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("could not remove roolify-blog-1")
                && l.contains("did not answer")),
        "{lines:?}"
    );
}

#[tokio::test]
#[serial]
async fn a_stop_that_fails_is_not_a_deliberate_stop() {
    let w = world(healthy_port().await).await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    w.engine.fail_stop("cannot kill container");
    roolify::runtime::act(
        &deps,
        &app(&w.ctx, w.app_id).await,
        roolify::runtime::Action::Stop,
    )
    .await
    .unwrap();
    until("the stop ends", || {
        roolify::runtime::in_progress(w.app_id).is_none()
    })
    .await;
    // The row is written before the lock goes: holding it means it is done.
    drop(roolify::runtime::hold(&[w.app_id]).await);
    assert_eq!(app(&w.ctx, w.app_id).await.stopped_at, None);
    let why = roolify::runtime::last_failure(w.app_id).unwrap_or_default();
    assert!(why.contains("cannot kill container"), "{why}");
}
