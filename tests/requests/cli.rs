//! The `roolify` client subcommands, run against the real API served on a
//! local port.

use super::fakes::alone::Alone;
use std::time::Duration;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    client::{self, Client},
    models::{
        _entities::{app_groups, apps, deployments},
        api_tokens, deployment_logs, users,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

/// The app booted and served on a free port, with app "blog" and a token.
async fn panel() -> (AppContext, String, String) {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let owner = users::Model::create_admin_with_password(
        &ctx.db,
        &users::RegisterParams {
            email: "ops@example.com".into(),
            password: "correct-horse-battery".into(),
            name: "admin".into(),
        },
    )
    .await
    .unwrap();
    let (_, token) = api_tokens::issue(&ctx.db, "cli", "admin", owner.id)
        .await
        .unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let router = boot.router.unwrap();
    tokio::spawn(async move { axum::serve(l, router).await });
    (ctx, url, token)
}

fn client(url: &str, token: &str) -> Client {
    Client {
        url: url.into(),
        token: token.into(),
        poll: Duration::from_millis(50),
    }
}

const WAIT: Option<Duration> = Some(Duration::from_secs(30));

/// Stands in for the deploy worker: takes each queued deployment, logs a
/// line, and ends it: failed for the component slug `fail`, else succeeded.
fn worker(ctx: &AppContext, fail: &'static str) {
    let db = ctx.db.clone();
    tokio::spawn(async move {
        loop {
            let queued = deployments::Entity::find()
                .filter(deployments::Column::Status.eq("queued"))
                .all(&db)
                .await
                .unwrap();
            for d in queued {
                let mut a: deployments::ActiveModel = d.clone().into();
                a.status = Set("running".into());
                a.update(&db).await.unwrap();
                tokio::time::sleep(Duration::from_millis(120)).await;
                deployment_logs::append(&db, d.id, "pulling img:1")
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(120)).await;
                let slug = apps::Entity::find_by_id(d.app_id)
                    .one(&db)
                    .await
                    .unwrap()
                    .unwrap()
                    .slug;
                let mut a: deployments::ActiveModel = d.into();
                a.status = Set(if slug == fail { "failed" } else { "succeeded" }.into());
                a.update(&db).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    });
}

fn text(out: Vec<u8>) -> String {
    String::from_utf8(out).unwrap()
}

#[tokio::test]
#[serial]
async fn login_checks_the_token_and_stores_it_in_a_private_file() {
    let (_ctx, url, token) = panel().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roolify/config.json");
    // An older, looser file is tightened before the token lands in it.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{}").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    let err = client::login(&url, "rlf_nope", &path).await.unwrap_err();
    assert!(err.contains("revoked"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{}",
        "a bad token is not saved"
    );

    client::login(&format!("{url}/"), &token, &path)
        .await
        .unwrap();
    let saved = client::load(&path).unwrap();
    assert_eq!(saved.url, url);
    assert_eq!(saved.token, token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
#[serial]
async fn apps_and_logs_print_what_the_panel_knows() {
    let (ctx, url, token) = panel().await;
    let c = client(&url, &token);
    assert!(client::connect(&url, &token).await.is_ok());

    let mut out = Vec::new();
    c.apps(&mut out).await.unwrap();
    assert!(text(out).contains("blog"));

    let mut out = Vec::new();
    let id = c.deploy("blog", false, None, &mut out).await.unwrap().0;
    assert!(text(out).contains(&id.to_string()));
    deployment_logs::append(&ctx.db, id, "step one")
        .await
        .unwrap();
    let mut out = Vec::new();
    c.logs(id, &mut out).await.unwrap();
    assert!(text(out).contains("step one"));

    // A failed deployment prints its logs, then exits non-zero.
    let mut d: deployments::ActiveModel = deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    d.status = Set("failed".into());
    d.update(&ctx.db).await.unwrap();
    let mut out = Vec::new();
    let err = c.logs(id, &mut out).await.unwrap_err();
    assert!(err.contains("failed"), "{err}");
    assert!(text(out).contains("step one"));

    // Every failure is an error, so the command exits non-zero.
    let mut out = Vec::new();
    let err = c.logs(9999, &mut out).await.unwrap_err();
    assert!(err.contains("no such deployment"), "{err}");
    let err = c.deploy("nope", false, None, &mut out).await.unwrap_err();
    assert!(err.contains("no such app"), "{err}");
    let err = client(&url, "rlf_nope").apps(&mut out).await.unwrap_err();
    assert!(err.contains("revoked"), "{err}");
    let err = client("http://127.0.0.1:1", &token)
        .apps(&mut out)
        .await
        .unwrap_err();
    assert!(!err.is_empty());
}

#[tokio::test]
#[serial]
async fn deploy_wait_follows_the_deploy_until_it_ends() {
    let (ctx, url, token) = panel().await;
    let c = client(&url, &token);

    worker(&ctx, "");
    let mut out = Vec::new();
    let (_, failed) = c.deploy("blog", false, WAIT, &mut out).await.unwrap();
    let out = text(out);
    assert!(failed.is_empty(), "{out}");
    assert!(out.contains("pulling img:1"), "{out}");
    assert!(out.contains("succeeded"), "{out}");
}

#[tokio::test]
#[serial]
async fn deploy_wait_reports_a_failed_deploy() {
    let (ctx, url, token) = panel().await;
    worker(&ctx, "blog");
    let mut out = Vec::new();
    let (id, failed) = client(&url, &token)
        .deploy("blog", false, WAIT, &mut out)
        .await
        .unwrap();
    assert_eq!(failed, vec![id]);
    assert!(text(out).contains("failed"));
}

#[tokio::test]
#[serial]
async fn deploy_wait_follows_every_component_of_an_app() {
    let (ctx, url, token) = panel().await;
    let shop = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    apps::ActiveModel {
        slug: Set("shop-w".into()),
        name: Set(Some("w".into())),
        image: Set("img:w".into()),
        port: Set(0),
        role: Set("worker".into()),
        group_id: Set(shop.group_id),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(shop.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.slug = Set("store".into());
    g.update(&ctx.db).await.unwrap();
    let c = client(&url, &token);

    // "shop" is a component; --all deploys the App it belongs to.
    let mut out = Vec::new();
    c.deploy("shop", false, None, &mut out).await.unwrap();
    assert!(text(out).starts_with("Deployment "));
    let mut out = Vec::new();
    c.deploy("shop", true, None, &mut out).await.unwrap();
    assert!(text(out).starts_with("App deployment "));
    // Settle those so the stand-in worker leaves them alone.
    for d in deployments::Entity::find().all(&ctx.db).await.unwrap() {
        let mut a: deployments::ActiveModel = d.into();
        a.status = Set("succeeded".into());
        a.update(&ctx.db).await.unwrap();
    }

    worker(&ctx, "shop-w");
    let mut out = Vec::new();
    let (_, failed) = c.deploy("store", false, WAIT, &mut out).await.unwrap();
    let out = text(out);
    // Only the worker's deployment failed, and its id is the one reported.
    let w = deployments::Entity::find()
        .filter(deployments::Column::Status.eq("failed"))
        .all(&ctx.db)
        .await
        .unwrap();
    assert_eq!(failed, w.iter().map(|d| d.id).collect::<Vec<_>>(), "{out}");
    assert_eq!(out.matches("succeeded").count(), 1, "{out}");
    assert_eq!(out.matches("pulling img:1").count(), 2, "{out}");
}

#[tokio::test]
#[serial]
async fn deploy_wait_gives_up_after_the_timeout() {
    let (_ctx, url, token) = panel().await;
    // No worker: the deploy stays queued.
    let mut out = Vec::new();
    let err = client(&url, &token)
        .deploy("blog", false, Some(Duration::from_millis(300)), &mut out)
        .await
        .unwrap_err();
    assert!(err.contains("still queued"), "{err}");
}

type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// A server answering every request with `status`, `location` and `body`;
/// it records each `Authorization` header it receives.
async fn stub(status: u16, location: &'static str, body: &'static str) -> (String, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let router = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let log = log.clone();
        async move {
            if let Some(v) = headers.get("authorization") {
                log.lock().unwrap().push(v.to_str().unwrap().to_string());
            }
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                [("location", location)],
                body,
            )
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    (url, seen)
}

#[tokio::test]
#[serial]
async fn a_redirect_is_an_error_and_no_token_goes_to_it() {
    // What Caddy's :80 answers for a panel that has a domain.
    let (url, seen) = stub(308, "https://panel.example.com/api/apps", "").await;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let err = client::login(&url, "rlf_x", &path).await.unwrap_err();
    assert!(err.contains("https://panel.example.com"), "{err}");
    assert!(!path.exists());

    // The CI path (ROOLIFY_URL and ROOLIFY_TOKEN, no login) checks too.
    let Err(err) = client::connect(&url, "rlf_x").await else {
        panic!("connected to a redirect");
    };
    assert!(err.contains("moved to https://panel.example.com"), "{err}");
    assert!(seen.lock().unwrap().is_empty(), "the token was sent");

    let mut out = Vec::new();
    let err = client(&url, "rlf_x").apps(&mut out).await.unwrap_err();
    assert!(err.contains("moved to https://panel.example.com"), "{err}");
}

#[tokio::test]
#[serial]
async fn a_url_that_is_not_a_panel_is_an_error() {
    // A real panel answers 401 to a call without a token; this answers 200.
    for body in ["", "<html>It works!</html>", r#"{"apps":[]}"#] {
        let (url, seen) = stub(200, "", body).await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let err = client::login(&url, "rlf_x", &path).await.unwrap_err();
        assert!(err.contains("Roolify panel"), "{err}");
        assert!(!path.exists());
        let Err(err) = client::connect(&url, "rlf_x").await else {
            panic!("connected to {body:?}");
        };
        assert!(err.contains("Roolify panel"), "{err}");
        assert!(seen.lock().unwrap().is_empty(), "the token was sent");
    }
    for body in ["", "<html>It works!</html>"] {
        let (url, _) = stub(200, "", body).await;
        let c = client(&url, "rlf_x");
        let mut out = Vec::new();
        let err = c.apps(&mut out).await.unwrap_err();
        assert!(err.contains("Roolify panel"), "{err}");
        let err = c.logs(1, &mut out).await.unwrap_err();
        assert!(err.contains("Roolify panel"), "{err}");
    }
}

#[tokio::test]
#[serial]
async fn logs_of_a_component_and_restart_go_to_its_containers() {
    use roolify::engine::{ContainerSpec, Engine};
    let (ctx, url, token) = panel().await;
    let engine = super::fakes::fake_engine::FakeEngine::default();
    ctx.shared_store
        .insert::<std::sync::Arc<dyn Engine>>(std::sync::Arc::new(engine.clone()));
    let app = apps::Entity::find()
        .filter(apps::Column::Slug.eq("blog"))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    engine.add(ContainerSpec {
        name: "roolify-blog-1".into(),
        ..ContainerSpec::default()
    });
    engine.print("roolify-blog-1", chrono::Utc::now(), "listening on :80");

    let c = client(&url, &token);
    let mut out = Vec::new();
    c.runtime_logs("blog", 50, &mut out).await.unwrap();
    assert_eq!(text(out), "listening on :80\n");
    assert!(engine
        .calls()
        .contains(&"tail roolify-blog-1 50".to_string()));
    let mut out = Vec::new();
    c.act("blog", "restart", &mut out).await.unwrap();
    assert_eq!(text(out), "blog: restart started\n");
    for _ in 0..200 {
        if engine.calls().iter().any(|c| c == "start roolify-blog-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(engine.calls().contains(&"start roolify-blog-1".to_string()));
    let err = c.act("nope", "stop", &mut Vec::new()).await.unwrap_err();
    assert!(err.contains("no such component"), "{err}");
}

#[tokio::test]
#[serial]
async fn logs_follow_prints_a_deploy_until_it_ends() {
    let (ctx, url, token) = panel().await;
    worker(&ctx, "fail");
    let c = client(&url, &token);
    let (id, _) = c
        .deploy("blog", false, None, &mut Vec::new())
        .await
        .unwrap();
    let mut out = Vec::new();
    c.follow_logs(id, &mut out).await.unwrap();
    assert_eq!(
        text(out),
        format!("pulling img:1\nDeployment {id} succeeded\n")
    );
}

#[tokio::test]
#[serial]
async fn logs_follow_prints_new_component_lines_until_it_stops() {
    use roolify::engine::{ContainerSpec, Engine};
    let (ctx, url, token) = panel().await;
    let engine = super::fakes::fake_engine::FakeEngine::default();
    ctx.shared_store
        .insert::<std::sync::Arc<dyn Engine>>(std::sync::Arc::new(engine.clone()));
    let app = apps::Entity::find()
        .filter(apps::Column::Slug.eq("blog"))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    engine.add(ContainerSpec {
        name: "roolify-blog-1".into(),
        ..ContainerSpec::default()
    });
    let t0 = chrono::Utc::now();
    engine.print("roolify-blog-1", t0, "listening on :80");

    let follow = tokio::spawn({
        let c = client(&url, &token);
        async move {
            let mut out = Vec::new();
            c.follow_runtime_logs("blog", 50, &mut out)
                .await
                .map(|()| out)
        }
    });
    let asked = |n: &str| {
        engine
            .calls()
            .iter()
            .filter(|c| c.as_str() == format!("tail roolify-blog-1 {n}"))
            .count()
    };
    for _ in 0..200 {
        if asked("1000") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    engine.print(
        "roolify-blog-1",
        t0 + chrono::Duration::seconds(1),
        "GET / 200",
    );
    let polls = asked("1000");
    for _ in 0..200 {
        if asked("1000") > polls + 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    engine.exit("roolify-blog-1");
    let out = tokio::time::timeout(Duration::from_secs(10), follow)
        .await
        .expect("follow ends once the component stops")
        .unwrap()
        .unwrap();
    // Each line once, however many polls read it.
    assert_eq!(text(out), "listening on :80\nGET / 200\nblog is stopped\n");
    assert_eq!(asked("50"), 1, "{:?}", engine.calls());
}

#[tokio::test]
#[serial]
async fn up_sends_a_compose_file_and_waits_for_its_deploys() {
    let (ctx, url, token) = panel().await;
    let c = client(&url, &token);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("docker-compose.yml");
    std::fs::write(
        &file,
        "name: shop\nservices:\n  web:\n    image: acme/web:${TAG}\n    env_file: web.env\n    environment: {KEY: '${API_KEY}'}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("web.env"), "MODE=\"live\"\n").unwrap();
    let vars = dir.path().join("prod.env");
    std::fs::write(&vars, "TAG=7\nAPI_KEY=hunter2\nUNRELATED=1\n").unwrap();
    assert_eq!(client::compose_file(dir.path()).unwrap(), file);

    let mut out = Vec::new();
    let e = c.up(&file, None, false, None, &mut out).await.unwrap_err();
    assert!(e.contains("TAG"), "{e}");

    c.up(&file, Some(&vars), true, None, &mut out)
        .await
        .unwrap();
    let plan = text(std::mem::take(&mut out));
    assert!(
        plan.contains("+ App shop\n") && plan.contains("+ shop-web\n"),
        "{plan}"
    );
    assert!(
        plan.contains("this is a plan") && !plan.contains("hunter2"),
        "{plan}"
    );
    let made = |ctx: AppContext| async move {
        apps::Entity::find()
            .filter(apps::Column::Slug.eq("shop-web"))
            .one(&ctx.db)
            .await
            .unwrap()
    };
    assert!(made(ctx.clone()).await.is_none());

    worker(&ctx, "none");
    let failed = c
        .up(&file, Some(&vars), false, WAIT, &mut out)
        .await
        .unwrap();
    assert!(failed.is_empty());
    let done = text(std::mem::take(&mut out));
    assert!(
        done.contains("queued") && done.contains("succeeded"),
        "{done}"
    );
    let web = made(ctx.clone()).await.unwrap();
    assert_eq!(web.image, "acme/web:7");
    let names: Vec<String> = roolify::models::env_vars::for_app(&ctx.db, web.id)
        .await
        .unwrap()
        .into_iter()
        .map(|v| v.key)
        .collect();
    assert_eq!(names, ["KEY", "MODE"]);
}
