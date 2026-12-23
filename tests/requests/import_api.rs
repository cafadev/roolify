//! Importing over the API and MCP, the import hub, and the target server.

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{app_groups, apps},
        servers::{self, NewServer},
    },
    secrets::SecretKey,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    api::{rpc, token, token_as, tool_names},
    coolify_import::{fake_coolify, TOKEN},
    support::{config, signed_in},
};

const WHOAMI: &str = "a0whoami0000000000000003";

async fn server_row(ctx: &AppContext) -> i64 {
    let key: SecretKey = ctx.shared_store.get().unwrap();
    servers::create(
        &ctx.db,
        &key,
        &NewServer {
            name: "edge".into(),
            host: "203.0.113.20".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap()
    .id
}

async fn server_of(ctx: &AppContext, slug: &str) -> Option<i64> {
    let c = apps::Entity::find()
        .filter(apps::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{slug} was not made"));
    app_groups::Entity::find_by_id(c.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .server_id
}

#[tokio::test]
#[serial]
async fn the_api_reads_a_platform_then_makes_the_picked_keys_once() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let tok = token(&server, &t, "mover").await;
        let read = || async {
            server
                .post("/api/import-plans")
                .authorization_bearer(&tok)
                .json(&json!({"source": "coolify", "url": base, "token": TOKEN}))
                .await
        };
        let res = read().await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let text = res.text();
        for secret in [TOKEN, "s3cret-store", "sk_live_from_project"] {
            assert!(!text.contains(secret), "the plan hides {secret}");
        }
        let plan: Value = res.json();
        let id = plan["id"].as_str().unwrap().to_string();
        assert_eq!(plan["source"], "coolify");
        let whoami = plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == WHOAMI)
            .unwrap();
        assert_eq!(whoami["slug"], "whoami");
        assert!(whoami["imported"].is_null());
        assert!(plan["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "metabase-stack"));

        let apply = |id: String, body: Value| {
            let (server, tok) = (&server, tok.clone());
            async move {
                server
                    .post(&format!("/api/import-plans/{id}/apply"))
                    .authorization_bearer(&tok)
                    .json(&body)
                    .await
            }
        };
        let res = apply(id.clone(), json!({"keys": [WHOAMI]})).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let report: Value = res.json();
        assert_eq!(
            report["outcomes"],
            json!([{"key": WHOAMI, "name": "whoami", "status": "made", "slug": "whoami", "problem": null}])
        );
        // A plan runs once.
        assert_eq!(
            apply(id, json!({"keys": [WHOAMI]})).await.status_code(),
            404
        );

        // Read again: marked, and applying it makes nothing.
        let plan: Value = read().await.json();
        let whoami = plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == WHOAMI)
            .unwrap()
            .clone();
        assert_eq!(whoami["imported"], "whoami");
        let id = plan["id"].as_str().unwrap().to_string();
        let report: Value = apply(id, json!({"keys": [WHOAMI]})).await.json();
        assert_eq!(report["outcomes"][0]["status"], "already");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_an_admin_token_that_reaches_every_project_imports() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let body = json!({"source": "coolify", "url": base, "token": TOKEN});
        let dev = token_as(&server, &t, "dev", "developer").await;
        let res = server
            .post("/api/import-plans")
            .authorization_bearer(&dev)
            .json(&body)
            .await;
        assert_eq!(res.status_code(), 403, "{}", res.text());
        assert_eq!(
            server
                .post("/api/import-plans/abc/apply")
                .authorization_bearer(&dev)
                .json(&json!({"keys": []}))
                .await
                .status_code(),
            403
        );

        let admin = token(&server, &t, "admin").await;
        let post = |body: Value| {
            server
                .post("/api/import-plans")
                .authorization_bearer(&admin)
                .json(&body)
        };
        // CapRover is a source: a bad address is its reader's answer.
        let res = post(json!({"source": "caprover", "url": "ftp://x", "password": "p"})).await;
        assert_eq!(res.status_code(), 422);
        assert!(!res.text().contains("not available"), "{}", res.text());
        let res = post(json!({"source": "heroku"})).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("heroku"), "{}", res.text());
        let res = post(json!({"source": "coolify", "url": base, "token": "wrong"})).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("refused the token"), "{}", res.text());

        let plan: Value = post(body).await.json();
        let res = server
            .post(&format!(
                "/api/import-plans/{}/apply",
                plan["id"].as_str().unwrap()
            ))
            .authorization_bearer(&admin)
            .json(&json!({"keys": [WHOAMI], "server": 999}))
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        // Another Admin's plan id is not found for this token's owner;
        // an unknown id neither.
        assert_eq!(
            server
                .post("/api/import-plans/nope/apply")
                .authorization_bearer(&admin)
                .json(&json!({"keys": [WHOAMI]}))
                .await
                .status_code(),
            404
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_agent_imports_over_mcp_only_once_confirmed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let tok = token(&server, &t, "agent").await;
        let names = tool_names(&rpc(&server, &tok, "tools/list", json!({})).await);
        for n in ["import_plan", "import_apply"] {
            assert!(names.contains(&n.to_string()), "{n} in {names:?}");
        }
        let call = |name: &str, args: Value| {
            let params = json!({"name": name, "arguments": args});
            let (server, tok) = (&server, tok.clone());
            async move { rpc(server, &tok, "tools/call", params).await }
        };
        let plan = call(
            "import_plan",
            json!({"source": "coolify", "url": base, "token": TOKEN}),
        )
        .await;
        assert_eq!(plan["result"]["isError"], false, "{plan}");
        let plan: Value =
            serde_json::from_str(plan["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let id = plan["id"].as_str().unwrap();

        let asked = call("import_apply", json!({"plan": id, "keys": [WHOAMI]})).await;
        assert_eq!(asked["result"]["isError"], true);
        assert!(asked["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Nothing was done"));
        assert!(apps::Entity::find()
            .filter(apps::Column::Slug.eq("whoami"))
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());

        let done = call(
            "import_apply",
            json!({"plan": id, "keys": [WHOAMI], "confirm": true}),
        )
        .await;
        assert_eq!(done["result"]["isError"], false, "{done}");
        assert!(done["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"made\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_hub_lists_the_sources_and_the_preview_picks_a_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let edge = server_row(&ctx).await;

        let hub = server.get("/settings/import").await.text();
        assert!(hub.contains("href=\"/settings/import/coolify\" data-drawer"));
        assert!(hub.contains("Heroku, Render, Fly.io, Railway"));
        for source in ["coolify", "dokploy", "caprover", "dokku", "repo"] {
            let tile = format!("href=\"/settings/import/{source}\" data-drawer");
            assert!(hub.contains(&tile), "{source} has a tile");
        }
        assert!(hub.contains("<span class=\"name\">Apps, variables, domains, databases</span>"));

        // The preview looks for database containers on this server.
        ctx.shared_store
            .insert::<std::sync::Arc<dyn roolify::backup::Dumper>>(std::sync::Arc::new(
                super::fakes::fake_dumper::FakeDumper::default(),
            ));
        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", base.as_str()),
                ("token", TOKEN),
            ])
            .await;
        let preview_url = res.header("location").to_str().unwrap().to_string();
        let html = server.get(&preview_url).await.text();
        assert!(html.contains("name=\"server\""), "{html}");
        assert!(html.contains(&format!("value=\"{edge}\"")));
        // Another source's path does not serve this plan.
        let other = preview_url.replace("/coolify/", "/dokku/");
        assert_eq!(server.get(&other).await.status_code(), 404);

        let edge_s = edge.to_string();
        let done = server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", WHOAMI),
                ("pick", "d0shopdb0000000000000001"),
                ("server", edge_s.as_str()),
            ])
            .await;
        done.assert_status_ok();
        assert_eq!(server_of(&ctx, "whoami").await, Some(edge));
        assert_eq!(server_of(&ctx, "shop-db").await, Some(edge));
    })
    .await;
}
