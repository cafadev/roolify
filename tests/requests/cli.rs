//! The `roolify` client subcommands, run against the real API served on a
//! local port.

use std::time::Duration;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    client::{self, Client},
    models::{
        _entities::{apps, deployments},
        api_tokens, deployment_logs,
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
    .insert(&ctx.db)
    .await
    .unwrap();
    let (_, token) = api_tokens::issue(&ctx.db, "cli").await.unwrap();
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

/// Stands in for the deploy worker: takes each queued deployment, logs a
/// line, and ends it with `outcome`.
fn worker(ctx: &AppContext, outcome: &'static str) {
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
                let mut a: deployments::ActiveModel = d.into();
                a.status = Set(outcome.into());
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

    let err = client::login(&url, "rlf_nope", &path).await.unwrap_err();
    assert!(err.contains("revoked"), "{err}");
    assert!(!path.exists(), "a bad token is not saved");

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

    let mut out = Vec::new();
    c.apps(&mut out).await.unwrap();
    assert!(text(out).contains("blog"));

    let mut out = Vec::new();
    let id = c.deploy("blog", false, &mut out).await.unwrap().0;
    assert!(text(out).contains(&id.to_string()));
    deployment_logs::append(&ctx.db, id, "step one")
        .await
        .unwrap();
    let mut out = Vec::new();
    c.logs(id, &mut out).await.unwrap();
    assert!(text(out).contains("step one"));

    // Every failure is an error, so the command exits non-zero.
    let mut out = Vec::new();
    let err = c.logs(9999, &mut out).await.unwrap_err();
    assert!(err.contains("no such deployment"), "{err}");
    let err = c.deploy("nope", false, &mut out).await.unwrap_err();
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

    worker(&ctx, "succeeded");
    let mut out = Vec::new();
    let (_, ok) = c.deploy("blog", true, &mut out).await.unwrap();
    let out = text(out);
    assert!(ok, "{out}");
    assert!(out.contains("pulling img:1"), "{out}");
    assert!(out.contains("succeeded"), "{out}");
}

#[tokio::test]
#[serial]
async fn deploy_wait_reports_a_failed_deploy() {
    let (ctx, url, token) = panel().await;
    worker(&ctx, "failed");
    let mut out = Vec::new();
    let (_, ok) = client(&url, &token)
        .deploy("blog", true, &mut out)
        .await
        .unwrap();
    assert!(!ok);
    assert!(text(out).contains("failed"));
}
