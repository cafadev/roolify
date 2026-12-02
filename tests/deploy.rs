mod support;

use std::{collections::BTreeMap, sync::Arc};

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    deploy::{self, Deps},
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{apps, deployments, env_vars},
        deployment_logs,
    },
    proxy::Proxy,
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{fake_engine::FakeEngine, fake_proxy::FakeProxy};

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
    .insert(&ctx.db)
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
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
async fn pull_failure_keeps_old_version() {
    let w = world(healthy_port().await).await;
    w.engine.fail_pull("manifest unknown");
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
    deploy::run(&Deps::from_ctx(&w.ctx).unwrap(), id)
        .await
        .unwrap();
    let env = w.engine.container("roolify-blog-2").unwrap().env;
    assert_eq!(env, vec![("WEIRD".to_string(), weird.to_string())]);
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
async fn errors_while_cleaning_up_a_failure_still_mark_it_failed() {
    let w = world(healthy_port().await).await;
    w.engine.fail_run("boom");
    w.engine.fail_remove("docker is down");
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
    let id = deploy::enqueue(&w.ctx, w.app_id).await.unwrap();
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
