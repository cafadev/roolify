//! A Git component's Build settings, and cancelling a deploy from the
//! panel and the API.
use super::fakes::alone::Alone;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{apps, deployments},
        users::{Model, RegisterParams, Role},
    },
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::support::{config, signed_in};

const TOKEN: &str = "npm_s3cr3t_value_42";

async fn world(ctx: &AppContext) -> apps::Model {
    apps::ActiveModel {
        slug: Set("web".into()),
        image: Set(String::new()),
        port: Set(3000),
        git_url: Set(Some("https://example.com/acme/web.git".into())),
        git_branch: Set(Some("main".into())),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

async fn web(ctx: &AppContext) -> apps::Model {
    roolify::models::apps::Model::find_by_slug(&ctx.db, "web")
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
async fn build_settings_are_saved_and_secrets_are_never_shown_back() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        world(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/apps/web/settings").await.text();
        assert!(page.contains("href=\"/apps/web/build\" data-drawer"));
        assert!(server
            .get("/apps/web/build")
            .await
            .text()
            .contains("Build secrets"));

        let post = |dir: &str, file: &str, args: &str, secrets: &str, clear: bool| {
            let mut form = vec![
                ("authenticity_token", t.clone()),
                ("build_dir", dir.to_string()),
                ("dockerfile", file.to_string()),
                ("build_args", args.to_string()),
                ("build_secrets", secrets.to_string()),
            ];
            if clear {
                form.push(("clear_secrets", "on".into()));
            }
            server.post("/apps/web/build").form(&form)
        };
        for (dir, file, args, secrets, why) in [
            ("../etc", "", "", "", "without .."),
            ("/srv", "", "", "", "leading"),
            ("", "docker/../../x", "", "", "without .."),
            ("", "", "NODE VERSION=22", "", "is not a name"),
            ("", "", "", TOKEN, "on its own line"),
            ("", "", "", "DEBUG=1", "shorter than 4 characters"),
            (
                "",
                "",
                "",
                "RAILPACK_NODE_VERSION=22222",
                "put them in build args",
            ),
        ] {
            let res = post(dir, file, args, secrets, false).await;
            assert_eq!(res.status_code(), 422, "{dir} {file} {args}");
            let html = res.text();
            assert!(html.contains(why), "{why}");
            assert!(!html.contains(TOKEN), "a refused secret is not echoed");
        }
        assert!(web(&ctx).await.build_secrets.is_none(), "nothing saved");

        let res = post(
            "./services/api/",
            "docker/Prod.Dockerfile",
            "NODE_VERSION=22\r\nSITE=docs",
            &format!("NPM_TOKEN={TOKEN}\nSENTRY_AUTH=abc=def"),
            false,
        )
        .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/web/settings#build");
        let saved = web(&ctx).await;
        assert_eq!(saved.build_dir.as_deref(), Some("services/api"));
        assert_eq!(saved.dockerfile.as_deref(), Some("docker/Prod.Dockerfile"));
        assert_eq!(
            saved.build_args.as_deref(),
            Some("NODE_VERSION=22\nSITE=docs")
        );
        let sealed = saved.build_secrets.clone().unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains(TOKEN), "sealed");
        let key: SecretKey = ctx.shared_store.get().unwrap();
        let opts = saved.build_options(&key).unwrap();
        assert_eq!(
            opts.secrets,
            [
                ("NPM_TOKEN".to_string(), TOKEN.to_string()),
                ("SENTRY_AUTH".to_string(), "abc=def".to_string())
            ]
        );

        for page in ["/apps/web/settings", "/apps/web/build"] {
            let html = server.get(page).await.text();
            assert!(
                html.contains("NPM_TOKEN") && html.contains("SENTRY_AUTH"),
                "{page}"
            );
            assert!(!html.contains(TOKEN) && !html.contains("abc=def"), "{page}");
        }

        // Empty keeps the secrets; the box removes them.
        post("", "", "", "", false).await.assert_status_see_other();
        let kept = web(&ctx).await;
        assert_eq!(kept.build_secrets, Some(sealed));
        assert_eq!(kept.build_dir, None);
        assert_eq!(kept.build_args, None);
        post("", "", "", "", true).await.assert_status_see_other();
        assert_eq!(web(&ctx).await.build_secrets, None);
    })
    .await;
}

async fn viewer(server: &mut axum_test::TestServer, ctx: &AppContext) -> String {
    let viewer = Model::create_member(
        &ctx.db,
        &RegisterParams {
            email: "viewer@example.com".into(),
            password: "correct-horse-battery".into(),
            name: "viewer".into(),
        },
        Role::Viewer,
    )
    .await
    .unwrap();
    sign_in(server, ctx, viewer.pid.to_string()).await.unwrap();
    let html = server.get("/apps/web/settings").await.text();
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn a_viewer_cannot_change_the_build_or_cancel_a_deploy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let app = world(&ctx).await;
        let d = queued(&ctx, app.id).await;
        let t = viewer(&mut server, &ctx).await;
        let html = server.get("/apps/web/settings").await.text();
        assert!(!html.contains("Edit build"), "hidden from a viewer");
        let res = server
            .post("/apps/web/build")
            .form(&[("authenticity_token", t.as_str()), ("build_dir", "api")])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(web(&ctx).await.build_dir, None);
        let page = server.get(&format!("/deployments/{}", d.id)).await.text();
        assert!(!page.contains("Cancel deploy"));
        let res = server
            .post(&format!("/deployments/{}/cancel", d.id))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(status(&ctx, d.id).await, "queued");
    })
    .await;
}

async fn queued(ctx: &AppContext, app_id: i64) -> deployments::Model {
    deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set("queued".into()),
        image: Set("roolify/web:1".into()),
        source: Set("git".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

async fn status(ctx: &AppContext, id: i64) -> String {
    deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .status
}

#[tokio::test]
#[serial]
async fn a_queued_deploy_is_cancelled_from_its_page_once() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let app = world(&ctx).await;
        let d = queued(&ctx, app.id).await;
        let t = signed_in(&mut server, &ctx).await;
        let url = format!("/deployments/{}", d.id);
        assert!(server.get(&url).await.text().contains("Cancel deploy"));
        let res = server
            .post(&format!("{url}/cancel"))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), url);
        assert_eq!(status(&ctx, d.id).await, "cancelled");
        let page = server.get(&url).await.text();
        assert!(!page.contains("Cancel deploy") && page.contains("Cancelled."));

        let again = server
            .post(&format!("{url}/cancel"))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(again.status_code(), 409);
        assert!(again.text().contains("can be cancelled"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_and_mcp_cancel_a_deploy_with_a_developer_token() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let app = world(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        let token = |role: &'static str| {
            let server = &server;
            let t = t.clone();
            async move {
                let html = server
                    .post("/settings/api/tokens")
                    .form(&[
                        ("authenticity_token", t.as_str()),
                        ("name", role),
                        ("role", role),
                    ])
                    .await
                    .text();
                let start = html.find("rlf_").unwrap();
                html[start..]
                    .split(['<', '"', ' '])
                    .next()
                    .unwrap()
                    .to_string()
            }
        };
        let dev = token("developer").await;
        let watcher = token("viewer").await;
        let d = queued(&ctx, app.id).await;
        let url = format!("/api/deployments/{}/cancel", d.id);
        let res = server.post(&url).authorization_bearer(&watcher).await;
        assert_eq!(res.status_code(), 403);
        let res = server.post(&url).authorization_bearer(&dev).await;
        res.assert_status_ok();
        assert_eq!(
            res.json::<serde_json::Value>()["deployment"]["status"],
            "cancelled"
        );
        let res = server.post(&url).authorization_bearer(&dev).await;
        assert_eq!(res.status_code(), 409);

        let d = queued(&ctx, app.id).await;
        let call = server
            .post("/api/mcp")
            .authorization_bearer(&dev)
            .json(&serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "cancel_deployment", "arguments": {"id": d.id}},
            }))
            .await
            .json::<serde_json::Value>();
        assert_eq!(call["result"]["isError"], false, "{call}");
        assert_eq!(status(&ctx, d.id).await, "cancelled");
    })
    .await;
}
