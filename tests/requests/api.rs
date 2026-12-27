//! API tokens and the JSON API: list apps, deploy, read a deploy.
use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{api_tokens, apps, deployments},
        deployment_logs,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;
use std::sync::Arc;

use super::{
    fakes::fake_proxy::FakeProxy,
    support::{config, signed_in},
};

/// Create a token through the Settings page and return it.
pub(super) async fn token(server: &axum_test::TestServer, t: &str, name: &str) -> String {
    token_as(server, t, name, "admin").await
}

/// Create a token with `role` through the Settings page and return it.
pub(super) async fn token_as(
    server: &axum_test::TestServer,
    t: &str,
    name: &str,
    role: &str,
) -> String {
    let res = server
        .post("/settings/api/tokens")
        .form(&[("authenticity_token", t), ("name", name), ("role", role)])
        .await;
    res.assert_status_ok();
    assert_eq!(res.header("cache-control"), "no-store");
    let html = res.text();
    let start = html.find("rlf_").expect("token shown once");
    html[start..]
        .split(['<', '"', ' '])
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
#[serial]
async fn a_token_drives_the_api_until_it_is_revoked() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "ci").await;
        assert!(tok.len() > 40, "{tok}");

        // The database keeps a hash, and the page never shows the token again.
        let rows = api_tokens::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].token_hash, tok);
        assert!(!server.get("/settings/api").await.text().contains(&tok));

        // The API ignores the admin session: no token, no access.
        let anon = server.get("/api/apps").await;
        assert_eq!(anon.status_code(), 401);
        let bad = server
            .get("/api/apps")
            .authorization_bearer("rlf_nope")
            .await;
        assert_eq!(bad.status_code(), 401);

        let list = server.get("/api/apps").authorization_bearer(&tok).await;
        list.assert_status_ok();
        let body: serde_json::Value = list.json();
        assert_eq!(body["apps"][0]["slug"], "blog");

        let queued = server
            .post("/api/apps/blog/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(queued.status_code(), 202);
        let id = queued.json::<serde_json::Value>()["deployment"]["id"]
            .as_i64()
            .unwrap();
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d.app_id, app.id);
        deployment_logs::append(&ctx.db, id, "pulling img:1")
            .await
            .unwrap();

        let read = server
            .get(&format!("/api/deployments/{id}"))
            .authorization_bearer(&tok)
            .await;
        read.assert_status_ok();
        let d: serde_json::Value = read.json();
        assert_eq!(d["deployment"]["app"], "blog");
        assert_eq!(d["deployment"]["status"], "queued");
        assert_eq!(d["logs"][0], "pulling img:1");
        assert_eq!(
            server
                .post("/api/apps/nope/deploy")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            404
        );
        let used = api_tokens::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(used.last_used_at.is_some());

        // Revoke it from the page: the next call is refused.
        server
            .post(&format!("/settings/api/tokens/{}/delete", used.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert_eq!(
            server
                .get("/api/apps")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            401
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_slug_deploys_every_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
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
        // The component slug and the App slug are the same here; give the
        // App a slug of its own to reach the App path.
        let mut g: roolify::models::_entities::app_groups::ActiveModel =
            roolify::models::_entities::app_groups::Entity::find_by_id(shop.group_id.unwrap())
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
                .into();
        g.slug = Set("store".into());
        g.update(&ctx.db).await.unwrap();
        let tok = token(&server, &t, "ci").await;

        let res = server
            .post("/api/apps/store/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(res.status_code(), 202);
        let body: serde_json::Value = res.json();
        assert!(body["app_deployment"]["id"].as_i64().is_some(), "{body}");
        assert_eq!(
            body["app_deployment"]["deployments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let all = server
            .post("/api/apps/shop-w/deploy?all=true")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(all.status_code(), 202);
        assert_eq!(
            all.json::<serde_json::Value>()["app_deployment"]["deployments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // A component slug keeps today's answer.
        let one = server
            .post("/api/apps/shop-w/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(one.status_code(), 202);
        assert!(one.json::<serde_json::Value>()["deployment"]["id"]
            .as_i64()
            .is_some());
    })
    .await;
}

/// A component `blog` in an App of its own, with Caddy faked.
async fn blog(ctx: &loco_rs::app::AppContext) -> (apps::Model, FakeProxy) {
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn roolify::proxy::Proxy>>(Arc::new(proxy.clone()));
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    (app, proxy)
}

#[tokio::test]
#[serial]
async fn every_new_route_needs_a_token() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let calls = [
            server.get("/api/components").await,
            server.get("/api/apps/blog/variables").await,
            server
                .put("/api/apps/blog/variables")
                .json(&json!({"key": "A", "value": "1"}))
                .await,
            server.delete("/api/apps/blog/variables/A").await,
            server
                .put("/api/apps/blog/domain")
                .json(&json!({"domain": "blog.example.com"}))
                .await,
        ];
        for c in calls {
            assert_eq!(c.status_code(), 401, "{}", c.text());
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_script_sets_variables_and_a_domain_and_lists_components() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (app, proxy) = blog(&ctx).await;
        // Running, so Caddy routes it.
        let live = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("running".into()),
            image: Set("img:1".into()),
            container_name: Set(Some("roolify-blog-1".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let mut a: apps::ActiveModel = app.clone().into();
        a.current_deployment_id = Set(Some(live.id));
        a.update(&ctx.db).await.unwrap();
        let tok = token(&server, &t, "ci").await;

        // Variables: set, list (names only), refuse a bad key, delete.
        let set = server
            .put("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .json(&json!({"key": "DATABASE_URL", "value": "postgres://hunter2"}))
            .await;
        set.assert_status_ok();
        assert_eq!(set.json::<Value>()["variables"], json!(["DATABASE_URL"]));
        let list = server
            .get("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .await;
        list.assert_status_ok();
        assert_eq!(list.json::<Value>()["variables"], json!(["DATABASE_URL"]));
        assert!(!list.text().contains("hunter2"), "{}", list.text());
        let bad = server
            .put("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .json(&json!({"key": "lower", "value": "x"}))
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.json::<Value>()["error"].is_string());

        // `?app=true` reaches the App's variables, shared by its components.
        server
            .put("/api/apps/blog/variables?app=true")
            .authorization_bearer(&tok)
            .json(&json!({"key": "SHARED", "value": "1"}))
            .await
            .assert_status_ok();
        let shared = roolify::models::groups::env(&ctx.db, app.group_id.unwrap())
            .await
            .unwrap();
        assert_eq!(shared[0].key, "SHARED");

        server
            .delete("/api/apps/blog/variables/DATABASE_URL")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        assert!(roolify::models::env_vars::for_app(&ctx.db, app.id)
            .await
            .unwrap()
            .is_empty());

        // Domain: set it, refuse a bad one, clear it.
        let d = server
            .put("/api/apps/blog/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": "blog.example.com"}))
            .await;
        d.assert_status_ok();
        assert_eq!(d.json::<Value>()["component"]["domain"], "blog.example.com");
        let row = apps::Entity::find_by_id(app.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.domain.as_deref(), Some("blog.example.com"));
        let bad = server
            .put("/api/apps/blog/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": "Not A Domain"}))
            .await;
        assert_eq!(bad.status_code(), 422);
        assert_eq!(
            server
                .put("/api/apps/nope/domain")
                .authorization_bearer(&tok)
                .json(&json!({"domain": "x.example.com"}))
                .await
                .status_code(),
            404
        );

        // The domain reaches Caddy at once, and App variables holding the
        // old address follow the new one.
        assert!(proxy
            .configs()
            .last()
            .unwrap()
            .to_string()
            .contains("blog.example.com"));
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let g = app.group_id.unwrap();
        roolify::models::groups::env_upsert(
            &ctx.db,
            g,
            "BLOG_URL",
            key.seal("https://blog.example.com"),
        )
        .await
        .unwrap();
        server
            .put("/api/apps/blog/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": "www.blog.example.com"}))
            .await
            .assert_status_ok();
        let url = roolify::models::groups::env(&ctx.db, g)
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.key == "BLOG_URL")
            .unwrap();
        assert_eq!(
            key.open(&url.value_sealed).unwrap(),
            "https://www.blog.example.com"
        );
        assert!(proxy
            .configs()
            .last()
            .unwrap()
            .to_string()
            .contains("www.blog.example.com"));

        // A missing field never clears the domain; only "" does.
        let typo = server
            .put("/api/apps/blog/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domian": "x.example.com"}))
            .await;
        assert_eq!(typo.status_code(), 422, "{}", typo.text());
        assert!(typo.json::<Value>()["error"].is_string(), "{}", typo.text());
        let garbled = server
            .put("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .text("{not json")
            .content_type("application/json")
            .await;
        assert_eq!(garbled.status_code(), 400, "{}", garbled.text());
        assert!(garbled.json::<Value>()["error"].is_string());
        let domain_now = || async {
            apps::Entity::find_by_id(app.id)
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
                .domain
        };
        assert_eq!(domain_now().await.as_deref(), Some("www.blog.example.com"));
        server
            .put("/api/apps/blog/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": ""}))
            .await
            .assert_status_ok();
        assert_eq!(domain_now().await, None);

        // Only a public component takes a domain: nothing routes the others.
        apps::ActiveModel {
            slug: Set("blog-db".into()),
            name: Set(Some("db".into())),
            image: Set("postgres:16".into()),
            port: Set(5432),
            role: Set("internal".into()),
            group_id: Set(app.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let internal = server
            .put("/api/apps/blog-db/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": "db.example.com"}))
            .await;
        assert_eq!(internal.status_code(), 422);
        assert_eq!(
            internal.json::<Value>()["error"],
            "only a public component takes a domain"
        );

        // Components, all or one App's.
        let c = server
            .get("/api/components")
            .authorization_bearer(&tok)
            .await;
        c.assert_status_ok();
        let body: Value = c.json();
        assert_eq!(body["components"][0]["slug"], "blog");
        assert_eq!(body["components"][0]["app"], "blog");
        assert_eq!(body["components"][0]["role"], "public");
        assert_eq!(
            server
                .get("/api/components?app=nope")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            404
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_token_only_reads() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        // A role that is not one of the three is refused, not widened.
        let odd = server
            .post("/settings/api/tokens")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "x"),
                ("role", "Viewer"),
            ])
            .await;
        assert_eq!(odd.status_code(), 422);
        assert!(!odd.text().contains("rlf_"));
        assert!(api_tokens::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
        let tok = token_as(&server, &t, "watcher", "viewer").await;
        let rows = api_tokens::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows[0].role, "viewer");
        assert!(server
            .get("/settings/api")
            .await
            .text()
            .contains("Viewer · ops@example.com · created"));

        server
            .get("/api/apps")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        server
            .get("/api/apps/blog/variables")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        server
            .get("/api/components")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        let writes = [
            server
                .post("/api/apps/blog/deploy")
                .authorization_bearer(&tok)
                .await,
            server
                .put("/api/apps/blog/variables")
                .authorization_bearer(&tok)
                .json(&json!({"key": "A", "value": "1"}))
                .await,
            server
                .delete("/api/apps/blog/variables/A")
                .authorization_bearer(&tok)
                .await,
            server
                .put("/api/apps/blog/domain")
                .authorization_bearer(&tok)
                .json(&json!({"domain": "blog.example.com"}))
                .await,
        ];
        for w in writes {
            assert_eq!(w.status_code(), 403, "{}", w.text());
        }
        assert!(deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

/// One JSON-RPC call to the MCP endpoint.
pub(super) async fn rpc(
    server: &axum_test::TestServer,
    tok: &str,
    method: &str,
    params: Value,
) -> Value {
    let res = server
        .post("/api/mcp")
        .authorization_bearer(tok)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .await;
    res.assert_status_ok();
    res.json()
}

pub(super) fn tool_names(list: &Value) -> Vec<String> {
    list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
#[serial]
async fn an_agent_drives_the_panel_over_mcp() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let tok = token(&server, &t, "agent").await;

        assert_eq!(server.post("/api/mcp").await.status_code(), 401);
        // No event stream to open.
        assert_eq!(
            server
                .get("/api/mcp")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            405
        );

        let init = rpc(&server, &tok, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
        assert_eq!(init["id"], 1);
        assert!(init["result"]["capabilities"]["tools"].is_object(), "{init}");
        assert_eq!(init["result"]["serverInfo"]["name"], "roolify");

        // A notification has no answer.
        let note = server
            .post("/api/mcp")
            .authorization_bearer(&tok)
            .json(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await;
        assert_eq!(note.status_code(), 202);

        let names = tool_names(&rpc(&server, &tok, "tools/list", json!({})).await);
        for n in [
            "list_apps",
            "list_components",
            "deploy",
            "get_deployment",
            "list_variables",
            "set_variable",
            "delete_variable",
            "set_domain",
        ] {
            assert!(names.contains(&n.to_string()), "{n} in {names:?}");
        }

        let call = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "set_variable", "arguments": {"app": "blog", "key": "TOKEN", "value": "s3cret"}}),
        )
        .await;
        assert_eq!(call["result"]["isError"], false, "{call}");
        let listed = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "list_variables", "arguments": {"app": "blog"}}),
        )
        .await;
        let text = listed["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("TOKEN") && !text.contains("s3cret"), "{text}");

        let deployed = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "deploy", "arguments": {"app": "blog"}}),
        )
        .await;
        let text = deployed["result"]["content"][0]["text"].as_str().unwrap();
        let id = serde_json::from_str::<Value>(text).unwrap()["deployment"]["id"]
            .as_i64()
            .unwrap();
        let status = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "get_deployment", "arguments": {"id": id}}),
        )
        .await;
        assert!(status["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("queued"));

        // An API error comes back as tool text, flagged as an error.
        let missing = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "get_deployment", "arguments": {"id": 999}}),
        )
        .await;
        assert_eq!(missing["result"]["isError"], true);
        assert_eq!(
            missing["result"]["content"][0]["text"],
            "no such deployment"
        );

        let unknown = rpc(&server, &tok, "nope", json!({})).await;
        assert_eq!(unknown["error"]["code"], -32601);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_token_gets_only_read_tools() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let tok = token_as(&server, &t, "watcher", "viewer").await;

        let names = tool_names(&rpc(&server, &tok, "tools/list", json!({})).await);
        assert!(names.contains(&"list_apps".to_string()));
        for w in ["deploy", "set_variable", "delete_variable", "set_domain"] {
            assert!(!names.contains(&w.to_string()), "{w} in {names:?}");
        }
        let call = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "deploy", "arguments": {"app": "blog"}}),
        )
        .await;
        assert_eq!(call["result"]["isError"], true, "{call}");
        assert!(deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn mcp_errors_stay_in_the_envelope() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (app, proxy) = blog(&ctx).await;
        apps::ActiveModel {
            slug: Set("migrate".into()),
            name: Set(Some("migrate".into())),
            image: Set("img:1".into()),
            port: Set(0),
            role: Set("job".into()),
            group_id: Set(app.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "agent").await;
        let call = |name: &str, args: Value| {
            let tok = tok.clone();
            let server = &server;
            let params = json!({"name": name, "arguments": args});
            async move { rpc(server, &tok, "tools/call", params).await }
        };

        // An endpoint that refuses with an error, not a status, is tool text.
        let job = call("deploy", json!({"app": "migrate"})).await;
        assert_eq!(job["id"], 1);
        assert_eq!(job["result"]["isError"], true, "{job}");
        assert!(job["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("A job runs"));

        proxy.apply_then_fail_next("caddy said no");
        let refused = call(
            "set_domain",
            json!({"app": "blog", "domain": "blog.example.com"}),
        )
        .await;
        // Caddy's own words are the panel's internals: logged, not sent.
        assert_eq!(refused["result"]["isError"], true, "{refused}");
        assert_eq!(refused["result"]["content"][0]["text"], "internal error");

        let bad_id = call("get_deployment", json!({"id": "42"})).await;
        assert_eq!(bad_id["error"]["code"], -32602, "{bad_id}");
        assert_eq!(bad_id["error"]["message"], "id: expected integer");

        // Malformed messages get JSON-RPC errors, never silence.
        let post = |body: Value| {
            server
                .post("/api/mcp")
                .authorization_bearer(&tok)
                .json(&body)
        };
        let batch = post(json!([{"jsonrpc": "2.0", "id": 1, "method": "ping"}])).await;
        batch.assert_status_ok();
        assert_eq!(batch.json::<Value>()["error"]["code"], -32600);
        let no_method = post(json!({"jsonrpc": "2.0", "id": 7})).await;
        no_method.assert_status_ok();
        let body: Value = no_method.json();
        assert_eq!(body["error"]["code"], -32600);
        assert_eq!(body["id"], 7);

        // A browser page from another site is refused; the panel's own is not.
        let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
        let foreign = server
            .post("/api/mcp")
            .authorization_bearer(&tok)
            .add_header("host", "panel.example.com")
            .add_header("origin", "https://evil.example")
            .json(&ping)
            .await;
        assert_eq!(foreign.status_code(), 403);
        server
            .post("/api/mcp")
            .authorization_bearer(&tok)
            .add_header("host", "panel.example.com")
            .add_header("origin", "https://panel.example.com")
            .json(&ping)
            .await
            .assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_token_acts_with_at_most_its_owners_role() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        blog(&ctx).await;
        let viewer = roolify::models::users::Model::create_member(
            &ctx.db,
            &roolify::models::users::RegisterParams {
                email: "viewer@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "viewer".into(),
            },
            roolify::models::users::Role::Viewer,
        )
        .await
        .unwrap();
        let (_, tok) = roolify::models::api_tokens::issue(&ctx.db, "ci", "developer", viewer.id)
            .await
            .unwrap();

        server
            .get("/api/apps")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        let deploy = server
            .post("/api/apps/blog/deploy")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(deploy.status_code(), 403);

        // MCP follows the same rule.
        let names = tool_names(&rpc(&server, &tok, "tools/list", json!({})).await);
        assert!(!names.contains(&"deploy".to_string()), "{names:?}");
        let call = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "deploy", "arguments": {"app": "blog"}}),
        )
        .await;
        assert_eq!(call["result"]["isError"], true, "{call}");
        assert!(deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());

        // A token whose owner is gone does nothing.
        roolify::models::_entities::users::Entity::delete_by_id(viewer.id)
            .exec(&ctx.db)
            .await
            .unwrap();
        let gone = server.get("/api/apps").authorization_bearer(&tok).await;
        assert_eq!(gone.status_code(), 401);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_internal_failure_never_reaches_the_caller() {
    use sea_orm::ConnectionTrait;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (app, _) = blog(&ctx).await;
        let d = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("succeeded".into()),
            image: Set("img:1".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "ci").await;
        // Reading a deploy now fails inside the database.
        ctx.db
            .execute_unprepared("DROP TABLE deployment_logs")
            .await
            .unwrap();

        let rest = server
            .get(&format!("/api/deployments/{}", d.id))
            .authorization_bearer(&tok)
            .await;
        assert_eq!(rest.status_code(), 500);
        assert_eq!(rest.json::<Value>(), json!({"error": "internal error"}));

        let mcp = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "get_deployment", "arguments": {"id": d.id}}),
        )
        .await;
        assert_eq!(mcp["result"]["isError"], true, "{mcp}");
        assert_eq!(mcp["result"]["content"][0]["text"], "internal error");
        assert!(!mcp.to_string().contains("deployment_logs"), "{mcp}");

        // Expected refusals keep their words and status.
        let missing = server
            .get("/api/deployments/999")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(missing.status_code(), 404);
        assert_eq!(
            missing.json::<Value>(),
            json!({"error": "no such deployment"})
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_failure_the_caller_can_fix_keeps_its_words() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (blog, _) = blog(&ctx).await;
        let lib = apps::ActiveModel {
            slug: Set("lib".into()),
            image: Set("img:lib".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        // A component of `blog` runs the image of a component outside it.
        apps::ActiveModel {
            slug: Set("blog-w".into()),
            name: Set(Some("w".into())),
            image: Set(String::new()),
            port: Set(0),
            role: Set("worker".into()),
            group_id: Set(blog.group_id),
            image_from: Set(Some(lib.id)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "ci").await;
        let res = server
            .post("/api/apps/blog/deploy?all=true")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(res.status_code(), 400);
        assert_eq!(
            res.json::<Value>(),
            json!({"error": "blog-w runs the image of a missing component"})
        );
    })
    .await;
}

#[test]
fn a_vanished_record_answers_404() {
    let (status, body) = roolify::controllers::api::answer(Err(loco_rs::Error::NotFound));
    assert_eq!(status, 404);
    assert_eq!(body, json!({"error": "not found"}));
}

#[tokio::test]
#[serial]
async fn the_token_list_names_each_tokens_owner() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        token(&server, &t, "ci").await;
        let page = server.get("/settings/api").await.text();
        assert!(page.contains("Admin · ops@example.com · created"), "{page}");
    })
    .await;
}
