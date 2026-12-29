//! `POST /api/compose`: a docker-compose.yml kept as an App with one
//! component per service.
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{app_groups, app_volumes, apps, deployments, group_env_vars, projects},
        app_volumes as volumes, apps as components, env_vars,
    },
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, PaginatorTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    agent_api::fakes,
    api::{rpc, token, token_as},
    support::{config, signed_in},
};

const SHOP: &str = r"
x-roolify: {project: acme, app: shop, environment: staging}
services:
  web:
    image: acme/web:1
    ports: ['8080:3000']
    environment: {LEVEL: info, OLD: 'yes', DB: 'postgres://app:${DB_PASSWORD}@db/app'}
    depends_on: [db]
    x-roolify: {domain: shop.example.com}
  db:
    image: postgres:17
    environment: [DB_PASSWORD]
    volumes: ['pg:/var/lib/postgresql/data']
volumes: {pg: }
";

async fn apply(server: &axum_test::TestServer, tok: &str, body: Value) -> (u16, Value) {
    let r = server
        .post("/api/compose")
        .authorization_bearer(tok)
        .json(&body)
        .await;
    (r.status_code().as_u16(), r.json())
}

fn with_password(compose: &str) -> Value {
    json!({"compose": compose, "variables": {"DB_PASSWORD": "hunter2"}})
}

async fn component(ctx: &AppContext, slug: &str) -> apps::Model {
    components::Model::find_by_slug(&ctx.db, slug)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{slug} was not made"))
}

async fn env(ctx: &AppContext, slug: &str) -> Vec<(String, String)> {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::for_app(&ctx.db, component(ctx, slug).await.id)
        .await
        .unwrap()
        .into_iter()
        .map(|v| (v.key, key.open(&v.value_sealed).unwrap()))
        .collect()
}

/// Every deploy so far worked, so nothing is waiting for a first one.
async fn deployed(ctx: &AppContext) {
    for d in deployments::Entity::find().all(&ctx.db).await.unwrap() {
        let app = d.app_id;
        let id = d.id;
        let mut d: deployments::ActiveModel = d.into();
        d.status = Set("succeeded".into());
        d.update(&ctx.db).await.unwrap();
        apps::ActiveModel {
            id: sea_orm::ActiveValue::Unchanged(app),
            current_deployment_id: Set(Some(id)),
            ..Default::default()
        }
        .update(&ctx.db)
        .await
        .unwrap();
    }
}

fn change<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_file_becomes_an_app_with_a_component_per_service() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "ci").await;

        // A plan makes nothing.
        let mut plan = with_password(SHOP);
        plan["dry_run"] = json!(true);
        let (status, body) = apply(&server, &tok, plan).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(change(&body, "web")["change"], "create");
        assert_eq!(
            body["creates"],
            json!(["project acme", "environment staging", "App shop"])
        );
        assert_eq!(app_groups::Entity::find().count(&ctx.db).await.unwrap(), 0);
        assert_eq!(projects::Entity::find().count(&ctx.db).await.unwrap(), 1);

        let (status, body) = apply(&server, &tok, with_password(SHOP)).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["project"], "acme");
        assert_eq!(body["environment"], "staging");
        assert_eq!(body["deployments"].as_array().unwrap().len(), 2);
        assert!(!body.to_string().contains("hunter2"));

        let web = component(&ctx, "shop-web").await;
        assert_eq!((web.role.as_str(), web.port), ("public", 3000));
        assert_eq!(web.domain.as_deref(), Some("shop.example.com"));
        assert!(!web.advanced.unwrap_or_default().contains("ports"));
        let db = component(&ctx, "shop-db").await;
        assert_eq!((db.role.as_str(), db.kind.as_str()), ("internal", "app"));
        let mounted = volumes::for_app(&ctx.db, db.id).await.unwrap();
        assert_eq!(mounted[0].name, "pg");
        // The reference is kept for the deploy; its value is the App's.
        let own = env(&ctx, "shop-db").await;
        assert_eq!(own, [("DB_PASSWORD".into(), "${DB_PASSWORD}".into())]);
        let shared = group_env_vars::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        assert_eq!(shared.key, "DB_PASSWORD");
        assert_eq!(key.open(&shared.value_sealed).unwrap(), "hunter2");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn applying_again_deploys_only_what_changed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "ci").await;
        apply(&server, &tok, with_password(SHOP)).await;
        deployed(&ctx).await;

        // The same file, even without the variables, changes nothing.
        let (status, body) = apply(&server, &tok, json!({"compose": SHOP})).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["deployments"], json!([]));
        assert_eq!(change(&body, "web")["change"], "none");

        // What the panel added and the file never named stays.
        let web = component(&ctx, "shop-web").await;
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        env_vars::upsert(&ctx.db, web.id, "BY_HAND", key.seal("1"))
            .await
            .unwrap();
        let next = SHOP
            .replace("acme/web:1", "acme/web:2")
            .replace("LEVEL: info, OLD: 'yes'", "LEVEL: debug");
        let (status, body) = apply(&server, &tok, json!({"compose": next})).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(change(&body, "db")["change"], "none");
        assert_eq!(
            *change(&body, "web"),
            json!({
                "name": "web", "slug": "shop-web", "change": "update", "deploys": true,
                "fields": ["image", "variable LEVEL", "variable OLD (removed)"],
            })
        );
        assert_eq!(body["deployments"].as_array().unwrap().len(), 1);
        let names: Vec<String> = env(&ctx, "shop-web")
            .await
            .into_iter()
            .map(|v| v.0)
            .collect();
        assert_eq!(names, ["BY_HAND", "DB", "LEVEL"]);
        deployed(&ctx).await;

        // A domain is served at once, without a deploy.
        let moved = next.replace("shop.example.com", "www.example.com");
        let (_, body) = apply(&server, &tok, json!({"compose": moved})).await;
        assert_eq!(body["deployments"], json!([]), "{body}");
        assert_eq!(
            component(&ctx, "shop-web").await.domain.as_deref(),
            Some("www.example.com")
        );

        // Its volume goes with its line; its service is only pointed out.
        let no_volume = moved.replace("    volumes: ['pg:/var/lib/postgresql/data']\n", "");
        let (_, body) = apply(&server, &tok, json!({"compose": no_volume})).await;
        assert_eq!(
            change(&body, "db")["fields"],
            json!(["volume pg (removed)"])
        );
        assert_eq!(app_volumes::Entity::find().count(&ctx.db).await.unwrap(), 0);
        let only_web = "name: shop\nservices: {web: {image: 'acme/web:2'}}";
        let (status, body) = apply(&server, &tok, json!({"compose": only_web})).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["not_in_file"], json!(["db"]));
        component(&ctx, "shop-db").await;
        // Left out of x-roolify, the domain stays.
        assert!(component(&ctx, "shop-web").await.domain.is_some());

        // A new value reaches every service the file has.
        deployed(&ctx).await;
        let again = json!({"compose": no_volume, "variables": {"DB_PASSWORD": "new"}});
        let (_, body) = apply(&server, &tok, again).await;
        assert_eq!(body["variables"], json!(["DB_PASSWORD"]));
        assert_eq!(body["deployments"].as_array().unwrap().len(), 2, "{body}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_file_that_cannot_be_applied_changes_nothing() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "ci").await;
        let refused = |body: Value, why: &'static str| {
            let (server, tok, db) = (&server, &tok, &ctx.db);
            async move {
                let before = app_groups::Entity::find().count(db).await.unwrap();
                let made = apps::Entity::find().count(db).await.unwrap();
                let (status, answer) = apply(server, tok, body.clone()).await;
                assert_eq!(status, 422, "{body}: {answer}");
                let error = answer["error"].as_str().unwrap();
                assert!(error.contains(why), "{why}: {error}");
                assert_eq!(app_groups::Entity::find().count(db).await.unwrap(), before);
                assert_eq!(apps::Entity::find().count(db).await.unwrap(), made);
                assert_eq!(projects::Entity::find().count(db).await.unwrap(), 1);
            }
        };
        refused(json!({"compose": SHOP}), "DB_PASSWORD").await;
        let typo = json!({"compose": SHOP, "variables": {"DB_PASSWORD": "x", "DB_PASWORD": "x"}});
        refused(typo, "DB_PASWORD").await;
        // One bad service: the project, the App and the good one are undone.
        refused(with_password(&SHOP.replace("shop.example.com", "not a domain")), "web").await;
        refused(with_password(&SHOP.replace("  db:", "  DB:")), "DB").await;
        // A plan of a new App says so too.
        let mut plan = with_password(&SHOP.replace("shop.example.com", "not a domain"));
        plan["dry_run"] = json!(true);
        refused(plan, "web: domain").await;

        // Things that are already there and cannot turn into the file's.
        let app = |name: &str| json!({"name": name});
        server.post("/api/apps").authorization_bearer(&tok).json(&app("shop")).await;
        refused(with_password(SHOP), "project default").await;
        let shop = "name: shop\nservices: {web: {image: 'a:1'}, db: {image: 'b:1'}}";
        server
            .post("/api/databases")
            .authorization_bearer(&tok)
            .json(&json!({"app": "shop", "name": "db", "kind": "postgres"}))
            .await;
        refused(json!({"compose": shop}), "db").await;
        server
            .post("/api/components")
            .authorization_bearer(&tok)
            .json(&json!({"app": "shop", "name": "web", "image": "a:1", "port": 80}))
            .await;
        let git = "name: shop\nservices: {web: {x-roolify: {git_url: 'https://github.com/a/b', role: internal}}}";
        refused(json!({"compose": git}), "source").await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn who_may_apply_a_file() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let viewer = token_as(&server, &t, "ro", "viewer").await;
        assert_eq!(apply(&server, &viewer, with_password(SHOP)).await.0, 403);
        assert_eq!(apply(&server, "rlf_nope", with_password(SHOP)).await.0, 401);
        let dev = token_as(&server, &t, "dev", "developer").await;
        let (status, body) = apply(&server, &dev, with_password(SHOP)).await;
        assert_eq!(status, 200, "{body}");
        // A component with an open port is an Admin's.
        let mut db: apps::ActiveModel = component(&ctx, "shop-db").await.into();
        db.public_port = Set(Some(15432));
        db.update(&ctx.db).await.unwrap();
        let next = SHOP.replace("postgres:17", "postgres:18");
        let (status, _) = apply(&server, &dev, json!({"compose": next})).await;
        assert_eq!(status, 403);
        assert_eq!(component(&ctx, "shop-db").await.image, "postgres:17");
        let again = json!({"compose": SHOP, "variables": {"DB_PASSWORD": "new"}});
        assert_eq!(apply(&server, &dev, again).await.0, 403);

        // A token of another project sees neither the App nor its project.
        let other = projects::ActiveModel {
            name: Set("Other".into()),
            slug: Set("other".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap()
        .id
        .to_string();
        let html = server
            .post("/settings/api/tokens")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "client"),
                ("role", "developer"),
                ("scope", "only"),
                ("projects", other.as_str()),
            ])
            .await
            .text();
        let start = html.find("rlf_").expect("token shown once");
        let scoped = html[start..].split(['<', '"', ' ']).next().unwrap();
        let before = component(&ctx, "shop-web").await;
        for file in [SHOP.to_string(), SHOP.replace("project: acme, ", "")] {
            let (status, body) = apply(&server, scoped, with_password(&file)).await;
            assert!([403, 404, 422].contains(&status), "{status} {body}");
            assert!(!body.to_string().contains("acme"), "{body}");
        }
        assert_eq!(component(&ctx, "shop-web").await, before);
        let own = SHOP
            .replace(
                "project: acme, app: shop, environment: staging",
                "project: other, app: mine",
            )
            .replace("shop.example.com", "mine.example.com");
        let (status, body) = apply(&server, scoped, with_password(&own)).await;
        assert_eq!(status, 200, "{body}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_agent_applies_a_file_over_mcp() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        let call = json!({"name": "apply_compose", "arguments": with_password(SHOP)});
        let res = rpc(&server, &tok, "tools/call", call).await;
        assert_eq!(res["result"]["isError"], false, "{res}");
        component(&ctx, "shop-web").await;
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_apply_cut_short_is_finished_by_the_next_one() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, proxy) = fakes(&ctx);
        let tok = token(&server, &t, "ci").await;
        apply(&server, &tok, with_password(SHOP)).await;
        deployed(&ctx).await;

        let next = SHOP
            .replace("acme/web:1", "acme/web:2")
            .replace("shop.example.com", "www.example.com");
        proxy.apply_then_fail_next("Caddy is down");
        let (status, _) = apply(&server, &tok, json!({"compose": next})).await;
        assert_eq!(status, 500);

        // Its row already says so, but nothing deployed it.
        assert_eq!(component(&ctx, "shop-web").await.image, "acme/web:2");
        let (_, body) = apply(&server, &tok, json!({"compose": next})).await;
        assert_eq!(change(&body, "web")["deploys"], true, "{body}");
        assert_eq!(body["deployments"].as_array().unwrap().len(), 1);
        deployed(&ctx).await;
        let (_, body) = apply(&server, &tok, json!({"compose": next})).await;
        assert_eq!(body["deployments"], json!([]), "{body}");
    })
    .await;
}
