//! Runtime logs and start / stop / restart, in the panel, the API and MCP.
use super::fakes::alone::Alone;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{apps, deployments},
        api_tokens,
        users::Role,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    fakes::fake_engine::FakeEngine,
    members::{as_member, member},
    support::{config, signed_in},
};

const CONTAINER: &str = "roolify-blog-1";

fn at(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap() + Duration::seconds(secs)
}

fn nanos(t: DateTime<Utc>) -> String {
    t.timestamp_nanos_opt().unwrap().to_string()
}

/// Component `blog` (or `role`), live in `roolify-blog-1`, which runs and
/// printed three lines.
async fn blog_as(ctx: &AppContext, role: &str) -> FakeEngine {
    let engine = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(80),
        role: Set(role.into()),
        grace_secs: Set(7),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        container_name: Set(Some(CONTAINER.into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    engine.add(ContainerSpec {
        name: CONTAINER.into(),
        ..ContainerSpec::default()
    });
    for (i, l) in ["booting", "listening on :80", "GET / 200"]
        .iter()
        .enumerate()
    {
        engine.print(CONTAINER, at(i64::try_from(i).unwrap()), l);
    }
    engine
}

/// Wait until the engine was asked `call`: actions run in the background.
async fn called(engine: &FakeEngine, call: &str) {
    for _ in 0..200 {
        if engine.calls().iter().any(|c| c == call) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("never called {call}: {:?}", engine.calls());
}

/// Wait until no start, stop or restart of component `id` is under way.
async fn idle(id: i64) {
    for _ in 0..200 {
        if roolify::runtime::in_progress(id).is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("component {id} stayed busy");
}

async fn blog(ctx: &AppContext) -> FakeEngine {
    blog_as(ctx, "public").await
}

#[tokio::test]
#[serial]
async fn the_logs_tab_shows_the_tail_then_follows_new_lines() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let engine = blog(&ctx).await;
        let overview = server.get("/apps/blog").await.text();
        assert!(
            overview.contains("href=\"/apps/blog/logs\">Logs</a>"),
            "{overview}"
        );
        assert!(
            overview.contains("action=\"/apps/blog/restart\""),
            "{overview}"
        );

        let page = server.get("/apps/blog/logs").await;
        page.assert_status_ok();
        let page = page.text();
        assert!(page.contains("aria-current=\"page\" href=\"/apps/blog/logs\""));
        assert!(page.contains("listening on :80") && page.contains("GET / 200"));
        assert!(engine.calls().contains(&format!("tail {CONTAINER} 200")));
        // The live tail starts after the newest line shown.
        let stream = format!("/apps/blog/logs/stream?since={}", nanos(at(2)));
        assert!(
            page.contains(&format!("hx-sse:connect=\"{stream}\"")),
            "{page}"
        );
        // A running container can be stopped or restarted, not started.
        assert!(page.contains("action=\"/apps/blog/stop\""));
        assert!(!page.contains("action=\"/apps/blog/start\""));

        // The stream sends what came after, escaped, and ends once the
        // container stops.
        engine.print(CONTAINER, at(3), "<b>new</b>");
        engine.exit(CONTAINER);
        let body = server.get(&stream).await.text();
        assert!(body.contains("&lt;b&gt;new&lt;/b&gt;"), "{body}");
        assert!(
            !body.contains("GET / 200") && !body.contains("<b>"),
            "{body}"
        );
        assert!(body.contains(&format!("id: {}", nanos(at(3)))), "{body}");
        assert!(body.contains("event: done"), "{body}");
        // A reconnect resumes after the last event it saw.
        let again = server
            .get(&stream)
            .add_header("Last-Event-ID", nanos(at(3)))
            .await
            .text();
        assert!(!again.contains("new"), "{again}");

        // Stopped: the page offers Start and does not stream.
        let page = server.get("/apps/blog/logs").await.text();
        assert!(page.contains("action=\"/apps/blog/start\""));
        assert!(!page.contains("hx-sse:connect"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn start_stop_and_restart_act_on_the_live_container() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let engine = blog(&ctx).await;
        for action in ["restart", "stop", "start"] {
            let res = server
                .post(&format!("/apps/blog/{action}"))
                .form(&[("authenticity_token", t.as_str())])
                .await;
            res.assert_status_see_other();
            assert_eq!(res.header("location"), "/apps/blog/logs");
            idle(1).await;
        }
        let acts: Vec<String> = engine
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("stop") || c.starts_with("start"))
            .collect();
        assert_eq!(
            acts,
            [
                format!("stop_graceful {CONTAINER} 7"),
                format!("start {CONTAINER}"),
                format!("stop_graceful {CONTAINER} 7"),
                format!("start {CONTAINER}"),
            ]
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_job_is_refused_with_the_reason() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let engine = blog_as(&ctx, "job").await;
        let page = server.get("/apps/blog/logs").await.text();
        assert!(page.contains("A job runs once"), "{page}");
        let res = server
            .post("/apps/blog/restart")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("A job runs once"));
        assert!(!engine.calls().iter().any(|c| c.starts_with("stop")));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_neither_reads_runtime_logs_nor_restarts() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = blog(&ctx).await;
        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        let t = as_member(&mut server, &ctx, &viewer).await;
        let overview = server.get("/apps/blog").await.text();
        assert!(!overview.contains("/apps/blog/logs"));
        assert!(!overview.contains("/apps/blog/restart"));
        assert_eq!(server.get("/apps/blog/logs").await.status_code(), 403);
        assert_eq!(
            server.get("/apps/blog/logs/stream").await.status_code(),
            403
        );
        let res = server
            .post("/apps/blog/restart")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(!engine.calls().iter().any(|c| c.starts_with("tail")));
    })
    .await;
}

async fn token(ctx: &AppContext, role: &str) -> String {
    let owner = member(ctx, &format!("{role}@example.com"), Role::Admin).await;
    api_tokens::issue(&ctx.db, "ci", role, owner.id)
        .await
        .unwrap()
        .1
}

#[tokio::test]
#[serial]
async fn the_api_reads_logs_and_restarts_with_a_developer_token() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let engine = blog(&ctx).await;
        let dev = token(&ctx, "developer").await;
        let res = server
            .get("/api/apps/blog/logs?lines=2")
            .authorization_bearer(&dev)
            .await;
        res.assert_status_ok();
        let body: Value = res.json();
        assert_eq!(body["component"], "blog");
        assert_eq!(body["running"], true);
        let texts: Vec<&str> = body["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["listening on :80", "GET / 200"]);
        assert_eq!(body["lines"][0]["stream"], "stdout");

        let res = server
            .post("/api/apps/blog/restart")
            .authorization_bearer(&dev)
            .await;
        assert_eq!(res.status_code(), 202);
        assert_eq!(res.json::<Value>()["component"]["action"], "restart");
        called(&engine, &format!("start {CONTAINER}")).await;

        let missing = server
            .post("/api/apps/nope/stop")
            .authorization_bearer(&dev)
            .await;
        assert_eq!(missing.status_code(), 404);

        // A viewer token neither reads runtime logs nor acts.
        let viewer = token(&ctx, "viewer").await;
        let res = server
            .get("/api/apps/blog/logs")
            .authorization_bearer(&viewer)
            .await;
        assert_eq!(res.status_code(), 403);
        let res = server
            .post("/api/apps/blog/stop")
            .authorization_bearer(&viewer)
            .await;
        assert_eq!(res.status_code(), 403);
    })
    .await;
}

async fn rpc(server: &axum_test::TestServer, tok: &str, method: &str, params: Value) -> Value {
    let res = server
        .post("/api/mcp")
        .authorization_bearer(tok)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .await;
    res.assert_status_ok();
    res.json()
}

#[tokio::test]
#[serial]
async fn mcp_tools_read_logs_and_restart() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let engine = blog(&ctx).await;
        let dev = token(&ctx, "developer").await;
        let list = rpc(&server, &dev, "tools/list", json!({})).await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for n in ["get_logs", "start", "stop", "restart"] {
            assert!(names.contains(&n), "{n} in {names:?}");
        }
        let logs = rpc(
            &server,
            &dev,
            "tools/call",
            json!({"name": "get_logs", "arguments": {"app": "blog", "lines": 1}}),
        )
        .await;
        let text = logs["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("GET / 200") && !text.contains("booting"),
            "{text}"
        );
        let stopped = rpc(
            &server,
            &dev,
            "tools/call",
            json!({"name": "stop", "arguments": {"app": "blog", "confirm": true}}),
        )
        .await;
        assert_eq!(stopped["result"]["isError"], false, "{stopped}");
        called(&engine, &format!("stop_graceful {CONTAINER} 7")).await;

        // A viewer token is not offered them.
        let viewer = token(&ctx, "viewer").await;
        let list = rpc(&server, &viewer, "tools/list", json!({}))
            .await
            .to_string();
        assert!(
            !list.contains("get_logs") && !list.contains("\"restart\""),
            "{list}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn compose_lines_carry_their_service_and_a_swarm_service_is_refused() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let engine = blog(&ctx).await;
        let c = apps::Model::find_by_slug(&ctx.db, "blog")
            .await
            .unwrap()
            .unwrap();
        let mut a: apps::ActiveModel = c.clone().into();
        a.kind = Set("compose".into());
        a.update(&ctx.db).await.unwrap();
        for (name, svc, line, s) in [
            ("roolify-blog-web-1", "web", "web up", 5),
            ("roolify-blog-db-1", "db", "db up", 4),
        ] {
            engine.add(ContainerSpec {
                name: name.into(),
                labels: [
                    ("com.docker.compose.project".into(), "roolify-blog".into()),
                    ("com.docker.compose.service".into(), svc.into()),
                ]
                .into(),
                ..ContainerSpec::default()
            });
            engine.print(name, at(s), line);
        }
        let page = server.get("/apps/blog/logs").await.text();
        let (db, web) = (page.find("db | db up"), page.find("web | web up"));
        assert!(db.is_some() && db < web, "{page}");

        // A component that runs as a Swarm service carries its slug.
        let mut a: apps::ActiveModel = c.into();
        a.kind = Set("image".into());
        a.update(&ctx.db).await.unwrap();
        let mut d: deployments::ActiveModel = deployments::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        d.container_name = Set(Some("blog".into()));
        d.update(&ctx.db).await.unwrap();
        let page = server.get("/apps/blog/logs").await.text();
        assert!(page.contains("runs as a Swarm service"), "{page}");
        let overview = server.get("/apps/blog").await.text();
        for a in ["start", "stop", "restart"] {
            assert!(
                !overview.contains(&format!("action=\"/apps/blog/{a}\"")),
                "{a}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_header_says_deploying_while_a_deploy_runs() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let engine = blog(&ctx).await;
        // A stop-first deploy has stopped the live container and waits on
        // the new one's health check. The deploy's lock is what refuses an
        // action then (tests/deploy.rs); the header just does not offer it.
        engine.exit(CONTAINER);
        deployments::ActiveModel {
            app_id: Set(1),
            status: Set("running".into()),
            step: Set(Some("health".into())),
            image: Set("img:2".into()),
            container_name: Set(Some("roolify-blog-2".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        for page in ["/apps/blog", "/apps/blog/logs"] {
            let html = server.get(page).await.text();
            assert!(html.contains("Deploying…"), "{page}: {html}");
            for a in ["start", "stop", "restart"] {
                assert!(
                    !html.contains(&format!("action=\"/apps/blog/{a}\"")),
                    "{page} {a}"
                );
            }
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_failed_restart_says_why_on_the_overview() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let engine = blog(&ctx).await;
        engine.fail_start("port 5432 is already allocated");
        let res = server
            .post("/apps/blog/restart")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        idle(1).await;
        let overview = server.get("/apps/blog").await.text();
        assert!(
            overview.contains("The restart failed: port 5432 is already allocated"),
            "{overview}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_open_public_port_leaves_the_actions_to_an_admin() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = blog(&ctx).await;
        let c = apps::Model::find_by_slug(&ctx.db, "blog")
            .await
            .unwrap()
            .unwrap();
        let mut a: apps::ActiveModel = c.into();
        a.kind = Set("postgres".into());
        a.public_port = Set(Some(15432));
        a.update(&ctx.db).await.unwrap();

        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &dev).await;
        let res = server
            .post("/apps/blog/restart")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 403);
        let (_, dev_token) = api_tokens::issue(&ctx.db, "ci", "developer", dev.id)
            .await
            .unwrap();
        let res = server
            .post("/api/apps/blog/restart")
            .authorization_bearer(&dev_token)
            .await;
        assert_eq!(res.status_code(), 403);
        let call = rpc(
            &server,
            &dev_token,
            "tools/call",
            json!({"name": "restart", "arguments": {"app": "blog"}}),
        )
        .await;
        assert_eq!(call["result"]["isError"], true, "{call}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!engine.calls().iter().any(|c| c.starts_with("stop")));

        // An Admin gets through.
        let admin = token(&ctx, "admin").await;
        let res = server
            .post("/api/apps/blog/restart")
            .authorization_bearer(&admin)
            .await;
        assert_eq!(res.status_code(), 202);
        called(&engine, &format!("start {CONTAINER}")).await;
    })
    .await;
}
