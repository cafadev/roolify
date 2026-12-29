//! End to end on a real Docker host: Caddy in a container, the panel on
//! /run/roolify/web.sock, an image app deployed behind Caddy. Linux only
//! (Docker Desktop cannot share Unix sockets with the host); run as root:
//! `sudo -E cargo test --test e2e -- --ignored --test-threads=1`.

#[path = "support/alone.rs"]
mod alone;
use alone::Alone;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    boot,
    deploy::{self, Deps},
    engine::Engine,
    listen::{self, Listen},
    localhttp::{request, Target},
    models::_entities::{apps, deployments},
    proxy::{self, Proxy},
    settings::Settings,
};
use sea_orm::{ActiveValue::Set, EntityTrait};
use serial_test::serial;
use tokio::{sync::oneshot, task::JoinHandle};

const APP_HOST: &str = "whoami.127-0-0-1.sslip.io";
const PANEL_HOST: &str = "127-0-0-1.sslip.io";

struct World {
    ctx: AppContext,
    panel: JoinHandle<std::io::Result<()>>,
    stop: oneshot::Sender<()>,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context.clone();
    let mut settings = ctx.shared_store.get::<Settings>().unwrap();
    settings.listen = Listen::Unix("/run/roolify/web.sock".into());
    settings.public_ip = Some("127.0.0.1".parse().unwrap());
    settings.data_dir = std::env::temp_dir().join("roolify-e2e");
    settings.health_timeout_secs = 60;
    ctx.shared_store.insert(settings.clone());

    let deps = Deps::from_ctx(&ctx).unwrap();
    for c in deps.engine.containers_for_app("whoami").await.unwrap() {
        deps.engine.remove(&c).await.unwrap();
    }
    boot::ensure_runtime(deps.engine.as_ref(), &settings)
        .await
        .unwrap();

    let (stop, stopped) = oneshot::channel::<()>();
    let router = boot.router.unwrap();
    let listen = settings.listen.clone();
    let panel = tokio::spawn(async move {
        listen::serve(router, &listen, async {
            let _ = stopped.await;
        })
        .await
    });
    proxy::sync(&ctx.db, &settings, deps.proxy.as_ref(), None)
        .await
        .unwrap();
    World { ctx, panel, stop }
}

async fn get(host: &str, path: &str) -> (u16, String) {
    match request(
        &Target::Tcp("127.0.0.1:80".parse().unwrap()),
        hyper::Method::GET,
        path,
        host,
        None,
        Duration::from_secs(5),
    )
    .await
    {
        Ok((s, b)) => (s.as_u16(), b),
        Err(e) => (0, e.to_string()),
    }
}

async fn deploy_whoami(ctx: &AppContext) -> deployments::Model {
    let app = match apps::Entity::find().one(&ctx.db).await.unwrap() {
        Some(a) => a,
        None => apps::ActiveModel {
            slug: Set("whoami".into()),
            image: Set("traefik/whoami:v1.11.0".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap(),
    };
    let id = deploy::enqueue(ctx, app.id, None).await.unwrap();
    deploy::run(&Deps::from_ctx(ctx).unwrap(), id)
        .await
        .unwrap();
    deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
#[ignore = "needs linux + docker"]
async fn image_app_is_reachable_through_caddy() {
    let w = world().await;
    let d = deploy_whoami(&w.ctx).await;
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    let (status, body) = get(APP_HOST, "/").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Hostname: roolify-whoami-1"), "{body}");
    let _ = w.stop.send(());
}

#[tokio::test]
#[serial]
#[ignore = "needs linux + docker"]
async fn redeploy_drops_no_requests() {
    let w = world().await;
    assert_eq!(deploy_whoami(&w.ctx).await.status, "succeeded");
    let failures = Arc::new(AtomicUsize::new(0));
    let (done_tx, mut done_rx) = oneshot::channel::<()>();
    let f = failures.clone();
    let prober = tokio::spawn(async move {
        let mut sent = 0;
        while done_rx.try_recv().is_err() {
            let (status, body) = get(APP_HOST, "/").await;
            if status != 200 {
                f.fetch_add(1, Ordering::SeqCst);
                eprintln!("non-200 during redeploy: {status} {body}");
            }
            sent += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sent
    });
    let d = deploy_whoami(&w.ctx).await;
    let _ = done_tx.send(());
    let sent = prober.await.unwrap();
    assert_eq!(d.status, "succeeded", "{:?}", d.error);
    assert!(sent > 10, "only {sent} probes");
    assert_eq!(failures.load(Ordering::SeqCst), 0);
    assert!(get(APP_HOST, "/")
        .await
        .1
        .contains("Hostname: roolify-whoami-2"));
    let _ = w.stop.send(());
}

#[tokio::test]
#[serial]
#[ignore = "needs linux + docker"]
async fn panel_down_keeps_apps_up() {
    let w = world().await;
    assert_eq!(deploy_whoami(&w.ctx).await.status, "succeeded");
    let _ = w.stop.send(());
    let _ = w.panel.await;
    assert_eq!(get(APP_HOST, "/").await.0, 200);
    assert_eq!(get(PANEL_HOST, "/login").await.0, 502);
}

#[tokio::test]
#[serial]
#[ignore = "needs linux + docker"]
async fn panel_is_served_through_caddy_on_its_socket() {
    let w = world().await;
    let (status, body) = get(PANEL_HOST, "/login").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Sign in"));
    let _ = w.stop.send(());
}

#[tokio::test]
#[serial]
#[ignore = "needs linux + docker"]
async fn ensure_runtime_is_idempotent() {
    let w = world().await;
    let deps = Deps::from_ctx(&w.ctx).unwrap();
    let settings = w.ctx.shared_store.get::<Settings>().unwrap();
    boot::ensure_runtime(deps.engine.as_ref(), &settings)
        .await
        .unwrap();
    assert_eq!(get(PANEL_HOST, "/login").await.0, 200);
    let _: &dyn Proxy = deps.proxy.as_ref();
    let _: &dyn Engine = deps.engine.as_ref();
    let _ = w.stop.send(());
}
