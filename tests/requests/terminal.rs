use super::fakes::alone::Alone;
use std::sync::Arc;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::{
        _entities::{apps, deployments},
        terminal_sessions,
    },
    terminal::{Sessions, MAX_SESSIONS},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

use super::{
    fakes::fake_engine::FakeEngine,
    support::{config, signed_in},
};

/// The `blog` component, live in `roolify-blog-1`; running when `running`.
async fn blog(ctx: &AppContext, running: bool) -> FakeEngine {
    let engine = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("traefik/whoami:v1.11.0".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("traefik/whoami:v1.11.0".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    if running {
        engine.add(ContainerSpec {
            name: "roolify-blog-1".into(),
            ..ContainerSpec::default()
        });
    }
    engine
}

/// The socket request a browser sends, the token offered as a subprotocol.
fn ws(server: &axum_test::TestServer, slug: &str, token: &str) -> axum_test::TestRequest {
    server
        .get(&format!("/apps/{slug}/terminal/ws?cols=100&rows=30"))
        .add_header(
            "sec-websocket-protocol",
            format!("roolify.terminal, {token}"),
        )
}

#[tokio::test]
#[serial]
async fn the_terminal_tab_opens_a_shell_page_for_a_running_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        blog(&ctx, true).await;
        let overview = server.get("/apps/blog").await.text();
        assert!(overview.contains("href=\"/apps/blog/terminal\">Terminal</a>"));
        let page = server.get("/apps/blog/terminal").await;
        page.assert_status_ok();
        let page = page.text();
        assert!(page.contains("aria-current=\"page\" href=\"/apps/blog/terminal\""));
        assert!(page.contains("data-ws=\"/apps/blog/terminal/ws\""));
        assert!(page.contains("/static/vendor/xterm-5.5.0.js"));
        assert!(page.contains("15 minutes"));
        for asset in [
            "/static/terminal.js",
            "/static/vendor/xterm-5.5.0.js",
            "/static/vendor/xterm-5.5.0.css",
            "/static/vendor/addon-fit-0.10.0.js",
        ] {
            server.get(asset).await.assert_status_ok();
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_stopped_component_says_so_instead_of_a_terminal() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        blog(&ctx, false).await;
        let page = server.get("/apps/blog/terminal").await.text();
        assert!(page.contains("not running"));
        assert!(!page.contains("data-ws="));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_socket_needs_a_session() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let engine = blog(&ctx, true).await;
        let res = ws(&server, "blog", "x").await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(res.header("location"), "/login");
        assert!(engine.calls().iter().all(|c| !c.starts_with("exec")));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_socket_needs_the_authenticity_token_and_the_panels_origin() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let token = signed_in(&mut server, &ctx).await;
        blog(&ctx, true).await;
        ws(&server, "blog", "forged")
            .await
            .assert_status_forbidden();
        // In the URL it would land in request logs, so it does not count there.
        server
            .get(&format!("/apps/blog/terminal/ws?token={token}"))
            .await
            .assert_status_forbidden();
        ws(&server, "blog", &token)
            .add_header("origin", "https://evil.example")
            .add_header("sec-fetch-site", "cross-site")
            .await
            .assert_status_forbidden();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_socket_resolves_the_container_itself() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let token = signed_in(&mut server, &ctx).await;
        ws(&server, "nope", &token).await.assert_status_not_found();
        blog(&ctx, false).await;
        let res = ws(&server, "blog", &token).await;
        assert_eq!(res.status_code(), 409, "not running");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_socket_refuses_past_the_session_limit() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let token = signed_in(&mut server, &ctx).await;
        blog(&ctx, true).await;
        let sessions = ctx.shared_store.get::<Sessions>().unwrap();
        let held: Vec<_> = (0..MAX_SESSIONS)
            .map(|_| sessions.try_open().unwrap())
            .collect();
        let res = ws(&server, "blog", &token).await;
        assert_eq!(res.status_code(), 429);
        drop(held);
        // Every check passed; only the upgrade is missing from a plain GET.
        let res = ws(&server, "blog", &token).await;
        assert!(
            ![403, 404, 409, 429].contains(&res.status_code().as_u16()),
            "{}",
            res.status_code()
        );
        assert!(res.status_code().is_client_error());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_lists_the_last_100_sessions() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        for i in 0..=100 {
            terminal_sessions::open(&ctx.db, "ops@example.com", &format!("c{i}"))
                .await
                .unwrap();
        }
        let done = terminal_sessions::open(&ctx.db, "dev@example.com", "blog")
            .await
            .unwrap();
        terminal_sessions::close(&ctx.db, done.id).await.unwrap();
        let page = server.get("/settings/terminal").await;
        page.assert_status_ok();
        let page = page.text();
        assert!(page.contains("aria-current=\"page\" href=\"/settings/terminal\""));
        assert!(page.contains("dev@example.com"));
        assert!(page.contains("<code>blog</code>"));
        assert!(
            page.contains("<td>0s</td>"),
            "a finished session has a duration"
        );
        assert!(
            page.contains("Cut short by a restart"),
            "an unfinished session no terminal holds"
        );
        assert!(page.contains("<code>c100</code>"));
        assert!(!page.contains("<code>c1</code>"), "only the last 100");
        assert!(!page.contains("<code>c0</code>"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_record_holds_no_typed_input() {
    request_with_config::<App, _, _>(config(), |_server, ctx| async move {
        let row = terminal_sessions::open(&ctx.db, "ops@example.com", "blog")
            .await
            .unwrap();
        let json = serde_json::to_value(&row).unwrap();
        let mut keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "component",
                "created_at",
                "ended_at",
                "id",
                "updated_at",
                "user_email"
            ]
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_the_last_1000_sessions_are_kept() {
    request_with_config::<App, _, _>(config(), |_server, ctx| async move {
        use sea_orm::{EntityTrait, PaginatorTrait};
        let first = terminal_sessions::open(&ctx.db, "ops@example.com", "first")
            .await
            .unwrap();
        for _ in 0..terminal_sessions::KEPT {
            terminal_sessions::open(&ctx.db, "ops@example.com", "blog")
                .await
                .unwrap();
        }
        let left = terminal_sessions::Entity::find()
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(left, terminal_sessions::KEPT);
        assert!(terminal_sessions::Entity::find_by_id(first.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_live_session_is_told_apart_from_one_cut_short() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        // Never held by a terminal of this panel run, as after a restart.
        terminal_sessions::open(&ctx.db, "ops@example.com", "before")
            .await
            .unwrap();
        let now = terminal_sessions::open(&ctx.db, "ops@example.com", "after")
            .await
            .unwrap();
        let sessions = ctx.shared_store.get::<Sessions>().unwrap();
        let live = sessions.mark_live(now.id);
        let page = server.get("/settings/terminal").await.text();
        let (after, before) = page.split_at(page.find("<code>before</code>").unwrap());
        assert!(before.contains("Cut short by a restart"), "{before}");
        assert!(after.contains(">Open<"), "{after}");
        assert!(!after.contains("Cut short"), "{after}");
        drop(live);
        let page = server.get("/settings/terminal").await.text();
        assert!(
            !page.contains(">Open<"),
            "a closed terminal is no longer live"
        );
    })
    .await;
}
