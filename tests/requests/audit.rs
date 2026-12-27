//! The audit log: who changed what, from the panel, the API and MCP.
use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{_entities::apps, audit_events},
};
use sea_orm::{ActiveValue::Set, ConnectionTrait, EntityTrait};
use serde_json::json;
use serial_test::serial;

use super::support::{config, signed_in};

async fn events(ctx: &loco_rs::app::AppContext) -> Vec<audit_events::Model> {
    audit_events::Entity::find().all(&ctx.db).await.unwrap()
}

async fn blog(ctx: &loco_rs::app::AppContext) -> apps::Model {
    apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn a_change_in_the_panel_is_recorded_with_who_what_target_and_ip() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let before = events(&ctx).await.len();
        server
            .post("/apps/blog/env")
            .add_header("x-forwarded-for", "203.0.113.9, 198.51.100.7")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "API_KEY"),
                ("value", "hunter2"),
            ])
            .await;
        let all = events(&ctx).await;
        assert_eq!(all.len(), before + 1, "{all:?}");
        let e = all.last().unwrap();
        assert_eq!(e.actor, "ops@example.com");
        assert_eq!(e.action, "POST /apps/{slug}/env");
        assert_eq!(e.target, "blog");
        // The address the nearest proxy (Caddy) saw, not one a client typed.
        assert_eq!(e.ip.as_deref(), Some("198.51.100.7"));
        assert!(!format!("{e:?}").contains("hunter2"), "values never logged");

        // Reading records nothing; a refused change records nothing.
        server.get("/apps/blog").await;
        server
            .post("/apps/nope/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(events(&ctx).await.len(), before + 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sign_in_and_a_failed_sign_in_of_a_member_are_recorded() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        server.post("/logout").await;
        let login = |password: &'static str| {
            let server = &server;
            async move {
                let html = server.get("/login").await.text();
                let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
                let t = html[start..].split('"').next().unwrap().to_string();
                server
                    .post("/login")
                    .form(&[
                        ("email", "ops@example.com"),
                        ("password", password),
                        ("authenticity_token", &t),
                    ])
                    .await
            }
        };
        login("wrong-password-here")
            .await
            .assert_status_unauthorized();
        login("correct-horse-battery")
            .await
            .assert_status_see_other();
        let actions: Vec<_> = events(&ctx)
            .await
            .into_iter()
            .filter(|e| e.actor == "ops@example.com")
            .map(|e| e.action)
            .collect();
        assert!(
            actions.ends_with(&["sign-in failed: wrong password".into(), "sign in".into()]),
            "{actions:?}"
        );
        // An unknown email leaves no row: nobody to name, and a flood of
        // guesses must not fill the table.
        let html = server.get("/login").await.text();
        let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
        let t = html[start..].split('"').next().unwrap().to_string();
        let n = events(&ctx).await.len();
        server
            .post("/login")
            .form(&[
                ("email", "nobody@example.com"),
                ("password", "whatever-it-is"),
                ("authenticity_token", &t),
            ])
            .await
            .assert_status_unauthorized();
        assert_eq!(events(&ctx).await.len(), n);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn api_and_mcp_changes_name_the_token() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let res = server
            .post("/settings/api/tokens")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "ci"),
                ("role", "admin"),
            ])
            .await;
        let html = res.text();
        let start = html.find("rlf_").unwrap();
        let tok = html[start..]
            .split(['<', '"', ' '])
            .next()
            .unwrap()
            .to_string();
        let made = events(&ctx).await;
        let e = made.last().unwrap();
        assert_eq!(
            (e.action.as_str(), e.target.as_str()),
            ("POST /settings/api/tokens", "ci")
        );
        assert!(!format!("{made:?}").contains(&tok), "tokens never logged");

        server
            .put("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .json(&json!({"key": "A", "value": "1"}))
            .await
            .assert_status_ok();
        let e = events(&ctx).await.pop().unwrap();
        assert_eq!(e.actor, "token ci (ops@example.com)");
        assert_eq!(e.action, "PUT /api/apps/{slug}/variables");
        assert_eq!(e.target, "blog");

        // MCP: a read leaves nothing, a change names the tool.
        let n = events(&ctx).await.len();
        let rpc = |name: &'static str, args: serde_json::Value| {
            let (server, tok) = (&server, &tok);
            async move {
                server
                    .post("/api/mcp")
                    .authorization_bearer(tok)
                    .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": name, "arguments": args}}))
                    .await
                    .assert_status_ok();
            }
        };
        rpc("list_variables", json!({"app": "blog"})).await;
        assert_eq!(events(&ctx).await.len(), n);
        // Unconfirmed, a destructive tool only says what it would do.
        rpc("delete_variable", json!({"app": "blog", "key": "A"})).await;
        assert_eq!(events(&ctx).await.len(), n);
        rpc(
            "delete_variable",
            json!({"app": "blog", "key": "A", "confirm": true}),
        )
        .await;
        let e = events(&ctx).await.pop().unwrap();
        assert_eq!(e.actor, "token ci (ops@example.com)");
        assert_eq!(
            (e.action.as_str(), e.target.as_str()),
            ("mcp delete_variable", "blog")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_log_is_append_only_and_keeps_90_days() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let db = &ctx.db;
        let exec = |sql: &'static str| async move { db.execute_unprepared(sql).await };
        exec(
            "INSERT INTO audit_events (created_at, updated_at, actor, action, target) VALUES \
             (datetime('now', '-91 days'), datetime('now', '-91 days'), 'old@example.com', 'x', ''), \
             (datetime('now', '-89 days'), datetime('now', '-89 days'), 'kept@example.com', 'x', '')",
        )
        .await
        .unwrap();
        assert!(exec("UPDATE audit_events SET actor = 'someone-else'").await.is_err());
        assert!(exec("DELETE FROM audit_events WHERE actor = 'kept@example.com'")
            .await
            .is_err());

        // The next entry drops what is older than 90 days.
        audit_events::record(db, "ops@example.com", "test", "", None)
            .await
            .unwrap();
        let actors: Vec<_> = events(&ctx).await.into_iter().map(|e| e.actor).collect();
        assert!(!actors.contains(&"old@example.com".to_string()), "{actors:?}");
        assert!(actors.contains(&"kept@example.com".to_string()));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_an_admin_reads_the_log() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        audit_events::record(
            &ctx.db,
            "ops@example.com",
            "POST /apps/{slug}/delete",
            "blog",
            Some("198.51.100.7"),
        )
        .await
        .unwrap();
        let page = server.get("/settings/audit").await;
        page.assert_status_ok();
        let html = page.text();
        assert!(html.contains("POST /apps/{slug}/delete"), "{html}");
        assert!(html.contains("198.51.100.7"));
        assert!(
            html.contains("href=\"/settings/audit\""),
            "in the Settings bar"
        );
        assert_eq!(
            roolify::controllers::session::required_role(
                &axum::http::Method::GET,
                "/settings/audit"
            ),
            roolify::models::users::Role::Admin
        );
    })
    .await;
}

/// Rows from three people over three days, oldest first.
async fn history(ctx: &loco_rs::app::AppContext) {
    ctx.db
        .execute_unprepared(
            "INSERT INTO audit_events (created_at, updated_at, actor, action, target, ip) VALUES \
             ('2026-12-01 09:00:00', '2026-12-01 09:00:00', 'alice@example.com', 'POST /apps/{slug}/delete', 'blog', '198.51.100.7'), \
             ('2026-12-02 23:59:59', '2026-12-02 23:59:59', 'bob@example.com', 'POST /apps/{slug}/env', 'shop', NULL), \
             ('2026-12-03 00:00:00', '2026-12-03 00:00:00', '=HYPERLINK(\"http://x\")', 'sign-in failed: wrong password', '', '203.0.113.9')",
        )
        .await
        .unwrap();
}

#[tokio::test]
#[serial]
async fn the_log_filters_by_who_what_and_days() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        history(&ctx).await;
        let page = |q: &'static str| {
            let server = &server;
            async move {
                let r = server.get(&format!("/settings/audit?{q}")).await;
                r.assert_status_ok();
                r.text()
            }
        };
        let html = page("who=alice").await;
        assert!(html.contains("POST /apps/{slug}/delete"), "{html}");
        assert!(!html.contains("POST /apps/{slug}/env"));
        assert!(
            html.contains("value=\"alice\""),
            "the form keeps the filter"
        );

        let html = page("action=env").await;
        assert!(html.contains("bob@example.com"));
        assert!(!html.contains("alice@example.com"));

        // Both days included, whole days in UTC.
        let html = page("who=&action=&from=2026-12-02&to=2026-12-02").await;
        assert!(html.contains("bob@example.com"), "{html}");
        assert!(!html.contains("alice@example.com"));
        assert!(!html.contains("wrong password"));

        let bad = server.get("/settings/audit?from=12/01/2026").await;
        bad.assert_status_bad_request();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_exports_what_the_filter_matches_as_csv() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        history(&ctx).await;
        let r = server.get("/settings/audit.csv?from=2026-12-02&to=2026-12-03").await;
        r.assert_status_ok();
        assert_eq!(
            r.header("content-type").to_str().unwrap(),
            "text/csv; charset=utf-8"
        );
        assert!(r
            .header("content-disposition")
            .to_str()
            .unwrap()
            .starts_with("attachment"));
        assert_eq!(
            r.text(),
            "when_utc,who,action,target,ip\r\n\
             \"2026-12-03 00:00:00\",\"'=HYPERLINK(\"\"http://x\"\")\",\"sign-in failed: wrong password\",\"\",\"203.0.113.9\"\r\n\
             \"2026-12-02 23:59:59\",\"bob@example.com\",\"POST /apps/{slug}/env\",\"shop\",\"\"\r\n"
        );
        // Taking a copy is recorded.
        let last = events(&ctx).await.pop().unwrap();
        assert_eq!(last.action, "export the audit log");
        assert_eq!(last.actor, "ops@example.com");
        assert_eq!(
            roolify::controllers::session::required_role(
                &axum::http::Method::GET,
                "/settings/audit.csv"
            ),
            roolify::models::users::Role::Admin
        );
    })
    .await;
}
