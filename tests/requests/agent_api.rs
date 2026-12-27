//! What an agent needs to go from nothing to a running App over the API
//! and MCP: create Apps and databases, More domains, rollback, backups,
//! delete, servers, the confirm guard, and the OpenAPI spec.
use super::fakes::alone::Alone;
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use loco_rs::{app::AppContext, app::Hooks, testing::prelude::*};
use roolify::{
    app::App,
    engine::Engine,
    models::_entities::{app_groups, apps, deployments, env_vars, servers},
    proxy::Proxy,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, PaginatorTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    api::{rpc, token, token_as, tool_names},
    fakes::{
        fake_builder::FakeBuilder, fake_dumper::FakeDumper, fake_engine::FakeEngine,
        fake_proxy::FakeProxy,
    },
    support::{config, signed_in},
};

pub(super) fn fakes(ctx: &AppContext) -> (FakeEngine, FakeProxy) {
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    ctx.shared_store
        .insert::<Arc<dyn roolify::builder::Builder>>(Arc::new(FakeBuilder::default()));
    (engine, proxy)
}

async fn component(ctx: &AppContext, slug: &str) -> Option<apps::Model> {
    roolify::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn an_agent_creates_apps_from_an_image_and_from_git() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        let send = |path: &'static str, body: Value| {
            server.post(path).authorization_bearer(&tok).json(&body)
        };
        let post = |body: Value| send("/api/components", body);

        // Without an App there is no component, and the answer says what to do.
        let loose = post(json!({"name": "shop", "image": "x:1", "port": 80})).await;
        assert_eq!(loose.status_code(), 422);
        assert!(loose.text().contains("POST /api/apps"), "{}", loose.text());

        let app = send("/api/apps", json!({"name": "shop"})).await;
        assert_eq!(app.status_code(), 201, "{}", app.text());
        let body: Value = app.json();
        assert_eq!(body["app"]["slug"], "shop");
        assert_eq!(body["app"]["project"], "default");
        for bad in [
            json!({"name": "shop"}),
            json!({"name": "a!"}),
            json!({"name": "blog", "project": "nope"}),
            json!({"name": "blog", "environment": "nope"}),
            json!({"name": "blog", "server": 99}),
            // What made an App and its component in one call before.
            json!({"slug": "blog", "image": "x:1", "port": 80}),
        ] {
            let r = send("/api/apps", bad.clone()).await;
            assert!(r.status_code().is_client_error(), "{bad}: {}", r.text());
        }
        assert_eq!(app_groups::Entity::find().count(&ctx.db).await.unwrap(), 1);

        // Named like its App, a component takes the App's slug.
        let made = post(json!({
            "app": "shop", "name": "shop", "image": "ghcr.io/acme/shop:1", "port": 8080,
            "domain": "shop.example.com", "domains": ["shop.example.com/api", "shop.example.org"],
        }))
        .await;
        assert_eq!(made.status_code(), 201, "{}", made.text());
        let body: Value = made.json();
        assert_eq!(body["component"]["slug"], "shop");
        assert_eq!(body["component"]["app"], "shop");
        let shop = component(&ctx, "shop").await.unwrap();
        assert_eq!(
            (shop.image.as_str(), shop.port),
            ("ghcr.io/acme/shop:1", 8080)
        );
        assert_eq!(
            shop.domains.as_deref(),
            Some("shop.example.com/api\nshop.example.org")
        );

        // A second component of the same App, by its short name.
        let worker = post(json!({
            "app": "shop", "name": "worker", "image": "ghcr.io/acme/shop:1", "role": "worker",
        }))
        .await;
        assert_eq!(worker.status_code(), 201, "{}", worker.text());
        let w = component(&ctx, "shop-worker").await.unwrap();
        assert_eq!(w.group_id, shop.group_id);

        // Git over SSH gets a deploy key; only its public half comes back.
        let git = post(json!({
            "app": "shop", "name": "web", "git_url": "git@github.com:acme/web.git", "port": 3000,
        }))
        .await;
        assert_eq!(git.status_code(), 201, "{}", git.text());
        let body: Value = git.json();
        assert!(body["component"]["deploy_key"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519"));
        assert_eq!(
            component(&ctx, "shop-web").await.unwrap().git_branch.as_deref(),
            Some("main")
        );

        // Refusals name the field and change nothing.
        let taken = post(json!({"app": "shop", "name": "shop", "image": "x:1", "port": 80})).await;
        assert_eq!(taken.status_code(), 422);
        let body: Value = taken.json();
        assert_eq!(body["errors"]["name"], "shop is already used in this App.");
        assert!(body["error"].as_str().unwrap().contains("already used"));
        for bad in [
            json!({"app": "shop", "name": "a", "port": 80}),
            json!({"app": "shop", "name": "a", "image": "x:1", "git_url": "https://github.com/a/b", "port": 80}),
            json!({"app": "shop", "name": "a", "image": "x:1", "port": 80, "compose": "services: {}"}),
        ] {
            let r = post(bad.clone()).await;
            assert!(
                [400, 404, 422].contains(&r.status_code().as_u16()),
                "{bad}: {} {}",
                r.status_code(),
                r.text()
            );
        }
        let ghost = post(json!({"app": "ghost", "name": "w", "image": "x:1"})).await;
        assert_eq!(ghost.status_code(), 404);
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 3);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_agent_creates_a_database_without_seeing_its_password() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        server
            .post("/api/apps")
            .authorization_bearer(&tok)
            .json(&json!({"name": "shop"}))
            .await
            .assert_status(axum::http::StatusCode::CREATED);

        let res = server
            .post("/api/databases")
            .authorization_bearer(&tok)
            .json(&json!({"name": "db", "kind": "postgres", "app": "shop"}))
            .await;
        assert_eq!(res.status_code(), 201, "{}", res.text());
        let body: Value = res.json();
        assert_eq!(body["component"]["slug"], "shop-db");
        assert_eq!(body["component"]["kind"], "postgres");
        assert_eq!(body["password_variable"], "POSTGRES_PASSWORD");
        let id = body["deployment"]["id"].as_i64().unwrap();
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d.status, "queued");
        // The generated password stays sealed.
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let sealed = env_vars::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.key == "POSTGRES_PASSWORD")
            .unwrap();
        let password = key.open(&sealed.value_sealed).unwrap();
        assert!(!res.text().contains(&password));

        let loose = server
            .post("/api/databases")
            .authorization_bearer(&tok)
            .json(&json!({"name": "db2", "kind": "postgres"}))
            .await;
        assert_eq!(loose.status_code(), 422);
        assert!(loose.text().contains("POST /api/apps"), "{}", loose.text());

        let odd = server
            .post("/api/databases")
            .authorization_bearer(&tok)
            .json(&json!({"app": "shop", "name": "db2", "kind": "oracle"}))
            .await;
        assert_eq!(odd.status_code(), 422);
        assert!(odd.json::<Value>()["errors"]["kind"].is_string());
    })
    .await;
}

/// `blog`, public, with two successful deploys, the second live.
async fn live_blog(ctx: &AppContext) -> (apps::Model, i64, i64) {
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img:2".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let mut ids = Vec::new();
    for image in ["img:1", "img:2"] {
        let d = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("succeeded".into()),
            image: Set(image.into()),
            container_name: Set(Some("roolify-blog-1".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        ids.push(d.id);
    }
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(ids[1]));
    (a.update(&ctx.db).await.unwrap(), ids[0], ids[1])
}

#[tokio::test]
#[serial]
async fn a_rollback_serves_the_previous_image_again() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        let (_, old, live) = live_blog(&ctx).await;
        let tok = token(&server, &t, "agent").await;

        let back = server
            .post("/api/apps/blog/rollback")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(back.status_code(), 202, "{}", back.text());
        let body: Value = back.json();
        assert_eq!(body["deployment"]["from"], old);
        let id = body["deployment"]["id"].as_i64().unwrap();
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((d.source.as_str(), d.image.as_str()), ("rollback", "img:1"));

        let to_live = server
            .post(&format!("/api/apps/blog/rollback?deployment={live}"))
            .authorization_bearer(&tok)
            .await;
        assert_eq!(to_live.status_code(), 422, "{}", to_live.text());

        engine.prune_image("img:1");
        let pruned = server
            .post(&format!("/api/apps/blog/rollback?deployment={old}"))
            .authorization_bearer(&tok)
            .await;
        assert_eq!(pruned.status_code(), 422);
        assert!(pruned.text().contains("pruned"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn more_domains_are_set_through_the_api() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, proxy) = fakes(&ctx);
        live_blog(&ctx).await;
        let tok = token(&server, &t, "agent").await;
        let put = |domains: Value| {
            server
                .put("/api/apps/blog/domains")
                .authorization_bearer(&tok)
                .json(&json!({ "domains": domains }))
        };

        let res = put(json!(["blog.example.com", "example.com/blog"])).await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert_eq!(
            res.json::<Value>()["component"]["domains"],
            json!(["blog.example.com", "example.com/blog"])
        );
        assert_eq!(
            component(&ctx, "blog").await.unwrap().domains.as_deref(),
            Some("blog.example.com\nexample.com/blog")
        );
        assert!(proxy
            .configs()
            .last()
            .unwrap()
            .to_string()
            .contains("blog.example.com"));

        let bad = put(json!(["not a domain"])).await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.json::<Value>()["error"].is_string());

        put(json!([])).await.assert_status_ok();
        assert_eq!(component(&ctx, "blog").await.unwrap().domains, None);

        // The field is required: a typo must not clear them.
        let typo = server
            .put("/api/apps/blog/domains")
            .authorization_bearer(&tok)
            .json(&json!({"domain": ["x.example.com"]}))
            .await;
        assert_eq!(typo.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_agent_backs_up_lists_and_restores() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        super::support::database(&server, &ctx, "db", "postgres").await;

        // Without a bucket the call says where to set one up.
        let none = server
            .post("/api/apps/db/backups")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(none.status_code(), 422, "{}", none.text());
        assert!(none.text().contains("bucket"));

        let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
        ctx.shared_store.insert(roolify::backup::TestStore(op));
        let dumper = FakeDumper::default();
        ctx.shared_store
            .insert::<Arc<dyn roolify::backup::Dumper>>(Arc::new(dumper.clone()));
        let d = deployments::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut row: deployments::ActiveModel = d.clone().into();
        row.container_name = Set(Some("roolify-db-1".into()));
        row.status = Set("succeeded".into());
        row.update(&ctx.db).await.unwrap();
        let mut a: apps::ActiveModel = component(&ctx, "db").await.unwrap().into();
        a.current_deployment_id = Set(Some(d.id));
        a.update(&ctx.db).await.unwrap();

        let started = server
            .post("/api/apps/db/backups")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(started.status_code(), 202, "{}", started.text());

        let list = |server: &axum_test::TestServer, tok: String| {
            let req = server
                .get("/api/apps/db/backups")
                .authorization_bearer(&tok);
            async move { req.await.json::<Value>() }
        };
        let done = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let l = list(&server, tok.clone()).await;
                if l["backups"][0]["status"] == "done" {
                    return l;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("the backup ends");
        let id = done["backups"][0]["id"].as_i64().unwrap();

        // A restore already running for the component answers 409.
        let app_id = component(&ctx, "db").await.unwrap().id;
        let running = roolify::backup::Restoring::begin(app_id).unwrap();
        let busy = server
            .post(&format!("/api/backups/{id}/restore"))
            .authorization_bearer(&tok)
            .await;
        assert_eq!(busy.status_code(), 409, "{}", busy.text());
        drop(running);

        let calls = dumper.calls().len();
        let restored = server
            .post(&format!("/api/backups/{id}/restore"))
            .authorization_bearer(&tok)
            .await;
        assert_eq!(restored.status_code(), 200, "{}", restored.text());
        assert_eq!(dumper.calls().len(), calls + 1);
        assert!(dumper
            .calls()
            .last()
            .unwrap()
            .starts_with("restore_db roolify-db-1 postgres"));
        assert_eq!(
            server
                .post("/api/backups/999/restore")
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
async fn a_component_is_deleted_unless_another_runs_its_image() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, proxy) = fakes(&ctx);
        let (blog, _, _) = live_blog(&ctx).await;
        apps::ActiveModel {
            slug: Set("blog-migrate".into()),
            name: Set(Some("migrate".into())),
            image: Set(String::new()),
            image_from: Set(Some(blog.id)),
            port: Set(0),
            role: Set("job".into()),
            group_id: Set(blog.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token(&server, &t, "agent").await;

        let used = server
            .delete("/api/apps/blog")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(used.status_code(), 422, "{}", used.text());
        assert!(used.text().contains("used by migrate"));

        server
            .delete("/api/apps/blog-migrate")
            .authorization_bearer(&tok)
            .await
            .assert_status_ok();
        let gone = server
            .delete("/api/apps/blog")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(gone.status_code(), 200, "{}", gone.text());
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
        assert!(!proxy.configs().last().unwrap().to_string().contains("blog"));
        assert_eq!(
            server
                .delete("/api/apps/blog")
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
async fn servers_are_listed_without_their_keys() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        servers::ActiveModel {
            name: Set("edge".into()),
            host: Set("203.0.113.7".into()),
            port: Set(22),
            user: Set("root".into()),
            ssh_key: Set(key.seal("PRIVATE KEY")),
            ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
            status: Set("ok".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let tok = token_as(&server, &t, "watcher", "viewer").await;
        let res = server.get("/api/servers").authorization_bearer(&tok).await;
        res.assert_status_ok();
        let body: Value = res.json();
        assert_eq!(body["servers"][0]["name"], "edge");
        assert_eq!(body["servers"][0]["host"], "203.0.113.7");
        assert!(!res.text().contains("PRIVATE") && !res.text().contains("ssh-ed25519"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn new_calls_need_a_token_and_writes_need_a_developer() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        live_blog(&ctx).await;
        let viewer = token_as(&server, &t, "watcher", "viewer").await;
        for tok in [None, Some(viewer.as_str())] {
            let auth = |r: axum_test::TestRequest| match tok {
                Some(t) => r.authorization_bearer(t),
                None => r,
            };
            let writes = [
                auth(server.post("/api/apps"))
                    .json(&json!({"name": "x"}))
                    .await,
                auth(server.post("/api/components"))
                    .json(&json!({"app": "blog", "name": "x", "image": "x:1", "port": 80}))
                    .await,
                auth(server.post("/api/databases"))
                    .json(&json!({"app": "blog", "name": "db", "kind": "postgres"}))
                    .await,
                auth(server.post("/api/apps/blog/rollback")).await,
                auth(server.put("/api/apps/blog/domains"))
                    .json(&json!({"domains": []}))
                    .await,
                auth(server.post("/api/apps/blog/backups")).await,
                auth(server.post("/api/backups/1/restore")).await,
                auth(server.delete("/api/apps/blog")).await,
            ];
            let want = if tok.is_some() { 403 } else { 401 };
            for w in writes {
                assert_eq!(w.status_code(), want, "{}", w.text());
            }
        }
        assert_eq!(
            server.get("/api/servers").await.status_code(),
            401,
            "reading needs a token too"
        );
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 1);
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 2);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn destructive_tools_say_what_they_would_do_until_confirmed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        live_blog(&ctx).await;
        let tok = token(&server, &t, "agent").await;
        let call = |name: &str, args: Value| {
            let params = json!({"name": name, "arguments": args});
            let (server, tok) = (&server, tok.clone());
            async move { rpc(server, &tok, "tools/call", params).await }
        };

        let list = rpc(&server, &tok, "tools/list", json!({})).await;
        let tools = list["result"]["tools"].as_array().unwrap();
        for name in [
            "stop",
            "rollback",
            "delete_component",
            "delete_variable",
            "restore_backup",
        ] {
            let tool = tools.iter().find(|t| t["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["destructiveHint"], true, "{name}");
            assert_eq!(
                tool["inputSchema"]["properties"]["confirm"]["type"], "boolean",
                "{name}"
            );
        }
        let deploy = tools.iter().find(|t| t["name"] == "deploy").unwrap();
        assert_eq!(deploy["annotations"]["destructiveHint"], false);

        let asked = call("delete_component", json!({"app": "blog"})).await;
        assert_eq!(asked["result"]["isError"], true, "{asked}");
        let text = asked["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("blog") && text.contains("confirm: true"),
            "{text}"
        );
        let no = call("delete_component", json!({"app": "blog", "confirm": false})).await;
        assert_eq!(no["result"]["isError"], true);
        let stop = call("stop", json!({"app": "blog"})).await;
        assert!(stop["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("confirm: true"));
        // An argument is quoted as typed, never expanded again.
        let odd = call("stop", json!({"app": "{app}{app}"})).await;
        let text = odd["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("stop would stop {app}{app}'s containers"),
            "{text}"
        );
        let blog = component(&ctx, "blog").await.unwrap();
        assert!(blog.stopped_at.is_none(), "nothing stopped");
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 2);

        let rolled = call("rollback", json!({"app": "blog", "confirm": true})).await;
        assert_eq!(rolled["result"]["isError"], false, "{rolled}");
        let gone = call("delete_component", json!({"app": "blog", "confirm": true})).await;
        assert_eq!(gone["result"]["isError"], false, "{gone}");
        assert!(component(&ctx, "blog").await.is_none());

        // Creating takes arrays and integers, and needs no confirm.
        let app = call("create_app", json!({"name": "shop"})).await;
        assert_eq!(app["result"]["isError"], false, "{app}");
        let loose = call("create_component", json!({"name": "web", "image": "x:1"})).await;
        assert_eq!(loose["result"]["isError"], true, "{loose}");
        let made = call(
            "create_component",
            json!({"app": "shop", "name": "shop", "image": "x:1", "port": 80, "domains": ["shop.example.org"]}),
        )
        .await;
        assert_eq!(made["result"]["isError"], false, "{made}");
        let bad = call(
            "set_domains",
            json!({"app": "shop", "domains": "x.example.com"}),
        )
        .await;
        assert_eq!(bad["error"]["code"], -32602, "{bad}");
        let names = tool_names(&list);
        for n in [
            "create_app",
            "create_component",
            "create_database",
            "set_domains",
            "backup_now",
            "list_backups",
            "list_servers",
        ] {
            assert!(names.contains(&n.to_string()), "{n} in {names:?}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_openapi_spec_lists_every_api_route() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        // No token needed to read it.
        let res = server.get("/api/openapi.json").await;
        res.assert_status_ok();
        let spec: Value = res.json();
        assert_eq!(spec["openapi"], "3.1.0");
        assert_eq!(
            spec["components"]["securitySchemes"]["token"]["scheme"],
            "bearer"
        );
        let in_spec: BTreeSet<(String, String)> = spec["paths"]
            .as_object()
            .unwrap()
            .iter()
            .flat_map(|(path, ops)| {
                ops.as_object()
                    .unwrap()
                    .keys()
                    .map(|m| (m.to_uppercase(), path.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let routed: BTreeSet<(String, String)> = App::routes(&ctx)
            .collect()
            .into_iter()
            .filter(|r| r.uri.starts_with("/api/"))
            .flat_map(|r| {
                r.actions
                    .iter()
                    .filter(|m| **m != axum::http::Method::HEAD)
                    .map(|m| (m.to_string(), r.uri.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(in_spec, routed);

        // Every path parameter is declared, and the spec is the only open call.
        for (path, ops) in spec["paths"].as_object().unwrap() {
            for (method, op) in ops.as_object().unwrap() {
                for name in path
                    .split('{')
                    .skip(1)
                    .map(|p| p.split('}').next().unwrap())
                {
                    let declared = op["parameters"].as_array().is_some_and(|ps| {
                        ps.iter().any(|p| p["name"] == name && p["in"] == "path")
                    });
                    assert!(declared, "{method} {path}: {name}");
                }
                assert!(op["operationId"].is_string(), "{method} {path}");
                assert_eq!(
                    op["security"] == json!([]),
                    path == "/api/openapi.json",
                    "{method} {path}"
                );
            }
        }

        // Each MCP tool names an endpoint the spec has.
        let tools = roolify::controllers::mcp::endpoints();
        assert!(tools.len() > 20, "{tools:?}");
        for (method, path) in tools {
            assert!(
                in_spec.contains(&(method.to_string(), path.to_string())),
                "{method} {path}"
            );
        }
    })
    .await;
}
