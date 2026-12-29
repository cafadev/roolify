//! An agent wires a database into an App without seeing its password, and
//! finds projects and a component's deploys.
use super::fakes::alone::Alone;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::_entities::{deployments, env_vars, projects},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    agent_api::fakes,
    api::{rpc, token, token_as, tool_names},
    support::{config, signed_in},
};

/// The value of `key` set on component `slug`, opened.
async fn variable(ctx: &AppContext, slug: &str, key: &str) -> Option<String> {
    let c = roolify::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await
        .unwrap()?;
    let sealed = roolify::models::env_vars::for_app(&ctx.db, c.id)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.key == key)?;
    let k = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    Some(k.open(&sealed.value_sealed).unwrap())
}

/// The database's generated password, opened.
async fn password(ctx: &AppContext) -> String {
    let k = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let row = env_vars::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.key == "POSTGRES_PASSWORD")
        .unwrap();
    k.open(&row.value_sealed).unwrap()
}

/// App `shop` with a web component and a Postgres `shop-db`.
async fn shop(server: &axum_test::TestServer, tok: &str) {
    server
        .post("/api/apps")
        .authorization_bearer(tok)
        .json(&json!({"name": "shop"}))
        .await
        .assert_status(axum::http::StatusCode::CREATED);
    let web = server
        .post("/api/components")
        .authorization_bearer(tok)
        .json(&json!({"app": "shop", "name": "shop", "image": "x:1", "port": 80}))
        .await;
    assert_eq!(web.status_code(), 201, "{}", web.text());
    let db = server
        .post("/api/databases")
        .authorization_bearer(tok)
        .json(&json!({"name": "db", "kind": "postgres", "app": "shop"}))
        .await;
    assert_eq!(db.status_code(), 201, "{}", db.text());
}

#[tokio::test]
#[serial]
async fn a_database_is_linked_without_its_password_leaving_the_panel() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        shop(&server, &tok).await;
        let pw = password(&ctx).await;
        let link = |body: Value| {
            server
                .post("/api/apps/shop/link")
                .authorization_bearer(&tok)
                .json(&body)
        };

        let res = link(json!({"database": "shop-db"})).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert!(!res.text().contains(&pw), "{}", res.text());
        let body: Value = res.json();
        assert_eq!(body["linked"]["variable"], "DATABASE_URL");
        assert_eq!(body["linked"]["database"], "shop-db");
        let url = variable(&ctx, "shop", "DATABASE_URL").await.unwrap();
        assert!(url.contains(&pw) && url.contains("@shop-db:5432"), "{url}");

        // An existing variable stays unless the caller says to replace it.
        let again = link(json!({"database": "shop-db"})).await;
        assert_eq!(again.status_code(), 409, "{}", again.text());
        assert!(again.text().contains("overwrite"));
        link(json!({"database": "shop-db", "overwrite": true}))
            .await
            .assert_status_ok();
        link(json!({"database": "shop-db", "variable": "PG_URL"}))
            .await
            .assert_status_ok();
        assert!(variable(&ctx, "shop", "PG_URL").await.is_some());

        // The App's own variables, shared by its components.
        let shared = server
            .post("/api/apps/shop/link?app=true")
            .authorization_bearer(&tok)
            .json(&json!({"database": "shop-db"}))
            .await;
        assert_eq!(shared.status_code(), 200, "{}", shared.text());
        let names = server
            .get("/api/apps/shop/variables?app=true")
            .authorization_bearer(&tok)
            .await
            .json::<Value>();
        assert_eq!(names["variables"], json!(["DATABASE_URL"]));

        // Refusals.
        projects::ActiveModel {
            name: Set("Other".into()),
            slug: Set("other".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        server
            .post("/api/apps")
            .authorization_bearer(&tok)
            .json(&json!({"name": "faraway", "project": "other"}))
            .await
            .assert_status(axum::http::StatusCode::CREATED);
        let far = server
            .post("/api/databases")
            .authorization_bearer(&tok)
            .json(&json!({"app": "faraway", "name": "faraway", "kind": "postgres"}))
            .await;
        assert_eq!(far.status_code(), 201, "{}", far.text());
        for (body, want) in [
            (json!({"database": "faraway"}), 422),
            (json!({"database": "shop"}), 422),
            (json!({"database": "nope"}), 404),
            (json!({"database": "shop-db", "variable": "bad name"}), 422),
            (json!({"database": "shop-db", "value": "x"}), 422),
        ] {
            let r = link(body.clone()).await;
            assert_eq!(r.status_code(), want, "{body}: {}", r.text());
        }
        let nowhere = server
            .post("/api/apps/ghost/link")
            .authorization_bearer(&tok)
            .json(&json!({"database": "shop-db"}))
            .await;
        assert_eq!(nowhere.status_code(), 404);

        let viewer = token_as(&server, &t, "watcher", "viewer").await;
        let read_only = server
            .post("/api/apps/shop/link")
            .authorization_bearer(&viewer)
            .json(&json!({"database": "shop-db", "variable": "X_URL"}))
            .await;
        assert_eq!(read_only.status_code(), 403);
        assert!(variable(&ctx, "shop", "X_URL").await.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn link_database_over_mcp_needs_confirm_to_overwrite() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        shop(&server, &tok).await;
        let call = |args: Value| {
            let params = json!({"name": "link_database", "arguments": args});
            let (server, tok) = (&server, tok.clone());
            async move { rpc(server, &tok, "tools/call", params).await }
        };

        let first = call(json!({"app": "shop", "database": "shop-db"})).await;
        assert_eq!(first["result"]["isError"], false, "{first}");
        let before = variable(&ctx, "shop", "DATABASE_URL").await.unwrap();

        let exists = call(json!({"app": "shop", "database": "shop-db"})).await;
        assert_eq!(exists["result"]["isError"], true, "{exists}");

        let asked = call(json!({"app": "shop", "database": "shop-db", "overwrite": true})).await;
        assert_eq!(asked["result"]["isError"], true, "{asked}");
        let text = asked["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("DATABASE_URL") && text.contains("confirm: true"),
            "{text}"
        );

        // Rotate the password so an overwrite is visible.
        let c = roolify::models::apps::Model::find_by_slug(&ctx.db, "shop-db")
            .await
            .unwrap()
            .unwrap();
        let k = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        roolify::models::env_vars::upsert(&ctx.db, c.id, "POSTGRES_PASSWORD", k.seal("n3w"))
            .await
            .unwrap();
        assert_eq!(
            variable(&ctx, "shop", "DATABASE_URL").await.unwrap(),
            before
        );
        let done = call(json!({
            "app": "shop", "database": "shop-db", "overwrite": true, "confirm": true,
        }))
        .await;
        assert_eq!(done["result"]["isError"], false, "{done}");
        assert!(!done.to_string().contains("n3w"));
        assert!(variable(&ctx, "shop", "DATABASE_URL")
            .await
            .unwrap()
            .contains("n3w"));

        let list = rpc(&server, &tok, "tools/list", json!({})).await;
        let names = tool_names(&list);
        for n in ["link_database", "list_projects", "list_deployments"] {
            assert!(names.contains(&n.to_string()), "{n} in {names:?}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn projects_and_deployments_are_listed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token_as(&server, &t, "watcher", "viewer").await;
        let app = roolify::models::_entities::apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let mut ids = Vec::new();
        for n in 1..=5 {
            let d = deployments::ActiveModel {
                app_id: Set(app.id),
                status: Set("succeeded".into()),
                image: Set(format!("img:{n}")),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            ids.push(d.id);
        }

        let p = server.get("/api/projects").authorization_bearer(&tok).await;
        p.assert_status_ok();
        assert_eq!(p.json::<Value>()["projects"][0]["slug"], "default");

        let page = |q: &str| {
            server
                .get(&format!("/api/apps/blog/deployments{q}"))
                .authorization_bearer(&tok)
        };
        let first: Value = page("?per_page=2").await.json();
        let got: Vec<i64> = first["deployments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_i64().unwrap())
            .collect();
        assert_eq!(got, [ids[4], ids[3]], "newest first");
        assert_eq!(first["has_more"], true);
        assert_eq!(first["deployments"][0]["image"], "img:5");
        let last: Value = page("?per_page=2&page=3").await.json();
        assert_eq!(last["deployments"][0]["id"], ids[0]);
        assert_eq!(last["has_more"], false);
        let all: Value = page("").await.json();
        assert_eq!(all["deployments"].as_array().unwrap().len(), 5);
        assert_eq!(all["page"], 1);
        let clamped: Value = page("?per_page=1000").await.json();
        assert_eq!(clamped["per_page"], 100);
        assert_eq!(page("?page=0").await.status_code(), 422);
        // Past what SQLite's OFFSET takes: refused, not a 500.
        assert_eq!(
            page("?page=18446744073709551615&per_page=100")
                .await
                .status_code(),
            422
        );
        let empty: Value = page("?page=1000000").await.json();
        assert_eq!(empty["deployments"], json!([]));
        assert_eq!(
            server
                .get("/api/apps/nope/deployments")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            404
        );
        assert_eq!(server.get("/api/projects").await.status_code(), 401);
    })
    .await;
}
