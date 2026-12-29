//! What a tool that keeps a panel as written (Terraform, Pulumi) needs of
//! the API: make, read, change and delete projects, environments, Apps,
//! components and volumes, each on its own.
use axum::http::Method;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{app_groups, app_volumes, environment_env_vars, environments, projects},
        apps,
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

/// The API as one token calls it: the status and the JSON it answered.
struct Api<'a>(&'a axum_test::TestServer, String);

impl Api<'_> {
    async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let req = self.0.method(method, path).authorization_bearer(&self.1);
        let res = if body.is_null() {
            req.await
        } else {
            req.json(&body).await
        };
        (res.status_code().as_u16(), res.json())
    }
    async fn get(&self, path: &str) -> (u16, Value) {
        self.call(Method::GET, path, Value::Null).await
    }
    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.call(Method::POST, path, body).await
    }
    async fn put(&self, path: &str, body: Value) -> (u16, Value) {
        self.call(Method::PUT, path, body).await
    }
    async fn patch(&self, path: &str, body: Value) -> (u16, Value) {
        self.call(Method::PATCH, path, body).await
    }
    async fn delete(&self, path: &str) -> (u16, Value) {
        self.call(Method::DELETE, path, Value::Null).await
    }
}

async fn component(ctx: &AppContext, slug: &str) -> apps::Model {
    apps::Model::find_by_slug(&ctx.db, slug)
        .await
        .unwrap()
        .unwrap()
}

/// App `shop` with component `shop-web`, made over the API.
async fn shop(api: &Api<'_>) {
    let (status, body) = api.post("/api/apps", json!({"name": "shop"})).await;
    assert_eq!(status, 201, "{body}");
    let web = json!({
        "app": "shop", "name": "web", "image": "acme/web:1", "port": 8080,
        "domain": "shop.example.com", "domains": ["shop.example.org"],
        "health_path": "/up", "command": "serve",
    });
    let (status, body) = api.post("/api/components", web).await;
    assert_eq!(status, 201, "{body}");
}

#[tokio::test]
#[serial]
async fn a_project_is_made_read_changed_and_deleted() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let api = Api(&server, token(&server, &t, "iac").await);

        // Without a slug, the name makes it.
        let (status, body) = api
            .post("/api/projects", json!({"name": "Acme Store", "description": "Shops"}))
            .await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(
            body["project"],
            json!({"slug": "acme-store", "name": "Acme Store", "description": "Shops", "environments": ["production"]})
        );
        assert_eq!(api.get("/api/projects/acme-store").await, (200, body));

        // A patch changes what it names and keeps the rest.
        let (status, body) = api
            .patch("/api/projects/acme-store", json!({"slug": "acme"}))
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["project"]["slug"], "acme");
        assert_eq!(body["project"]["name"], "Acme Store");
        assert_eq!(body["project"]["description"], "Shops");
        let (_, body) = api.patch("/api/projects/acme", json!({"description": ""})).await;
        assert_eq!(body["project"]["description"], Value::Null);

        for (path, bad) in [
            ("/api/projects/acme", json!({"slug": "default"})),
            ("/api/projects/acme", json!({"name": " "})),
            ("/api/projects/acme", json!({"nam": "x"})),
        ] {
            let (status, body) = api.patch(path, bad.clone()).await;
            assert_eq!(status, 422, "{bad}: {body}");
        }
        let (status, body) = api
            .post("/api/projects", json!({"name": "x", "slug": "acme"}))
            .await;
        assert_eq!(status, 422);
        assert_eq!(body["errors"]["slug"], "acme is already taken.");
        assert_eq!(api.get("/api/projects/nope").await.0, 404);

        // One with an App stays; so does the default one.
        api.post("/api/apps", json!({"name": "shop", "project": "acme"}))
            .await;
        let (status, body) = api.delete("/api/projects/acme").await;
        assert_eq!(status, 422);
        assert!(body["error"].as_str().unwrap().contains("apps first"));
        assert_eq!(api.delete("/api/projects/default").await.0, 422);
        assert_eq!(api.delete("/api/groups/shop").await.0, 200);
        assert_eq!(api.delete("/api/projects/acme").await.0, 200);
        assert_eq!(api.get("/api/projects/acme").await.0, 404);
        assert_eq!(environments::Entity::find().count(&ctx.db).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_environment_and_its_variables_are_managed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let api = Api(&server, token(&server, &t, "iac").await);
        let base = "/api/projects/default/environments";
        let vars = "/api/projects/default/environments/staging/variables";

        let (status, body) = api.post(base, json!({"name": "staging"})).await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(
            body["environment"],
            json!({"name": "staging", "project": "default"})
        );
        assert_eq!(api.post(base, json!({"name": "staging"})).await.0, 422);
        assert_eq!(
            api.get(base).await.1,
            json!({"environments": [
                {"name": "production", "project": "default"},
                {"name": "staging", "project": "default"},
            ]})
        );

        // Names come back, values never do.
        let (status, body) = api
            .put(vars, json!({"key": "API_KEY", "value": "hunter2"}))
            .await;
        assert_eq!((status, &body), (200, &json!({"variables": ["API_KEY"]})));
        assert_eq!(api.get(vars).await.1, body);
        assert_eq!(
            api.put(vars, json!({"key": "a-b", "value": "x"})).await.0,
            422
        );
        let row = environment_env_vars::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        assert_eq!(key.open(&row.value_sealed).unwrap(), "hunter2");
        let gone = api.delete(&format!("{vars}/API_KEY")).await;
        assert_eq!(gone, (200, json!({"variables": []})));
        let ghost = "/api/projects/default/environments/ghost/variables";
        assert_eq!(api.get(ghost).await.0, 404);

        // One with an App stays, and so does a project's last one.
        api.put(vars, json!({"key": "API_KEY", "value": "x"})).await;
        api.post(
            "/api/apps",
            json!({"name": "shop", "environment": "staging"}),
        )
        .await;
        let staging = "/api/projects/default/environments/staging";
        assert_eq!(api.delete(staging).await.0, 422);
        api.delete("/api/groups/shop").await;
        assert_eq!(api.delete(staging).await.0, 200);
        assert_eq!(api.delete(staging).await.0, 404);
        let left = environment_env_vars::Entity::find().count(&ctx.db).await;
        assert_eq!(left.unwrap(), 0);
        let (status, body) = api
            .delete("/api/projects/default/environments/production")
            .await;
        assert_eq!(status, 422, "{body}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_is_read_and_deleted_once_empty() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let api = Api(&server, token(&server, &t, "iac").await);
        shop(&api).await;
        let shop = json!({
            "slug": "shop", "name": "shop", "project": "default",
            "environment": "production", "components": ["shop-web"],
        });
        assert_eq!(
            api.get("/api/groups/shop").await,
            (200, json!({"app": shop}))
        );
        assert_eq!(api.get("/api/groups").await, (200, json!({"apps": [shop]})));

        let (status, body) = api.delete("/api/groups/shop").await;
        assert_eq!(status, 422);
        assert!(body["error"].as_str().unwrap().contains("components first"));

        // `keep_app` leaves the App for a component made in its place.
        let (status, body) = api.delete("/api/apps/shop-web?keep_app=true").await;
        assert_eq!(status, 200, "{body}");
        let (_, body) = api.get("/api/groups/shop").await;
        assert_eq!(body["app"]["components"], json!([]));
        assert_eq!(api.delete("/api/groups/shop").await.0, 200);
        assert_eq!(api.get("/api/groups/shop").await.0, 404);
        assert_eq!(app_groups::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_is_read_and_changed_in_place() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, proxy) = fakes(&ctx);
        let api = Api(&server, token(&server, &t, "iac").await);
        shop(&api).await;
        let (status, body) = api.get("/api/components/shop-web").await;
        assert_eq!(status, 200, "{body}");
        for (key, value) in [
            ("slug", json!("shop-web")),
            ("app", json!("shop")),
            ("image", json!("acme/web:1")),
            ("port", json!(8080)),
            ("domains", json!(["shop.example.org"])),
            ("health_path", json!("/up")),
            ("command", json!("serve")),
            ("server_id", json!(0)),
            ("volumes", json!([])),
        ] {
            assert_eq!(body["component"][key], value, "{key}");
        }

        // Only what is named changes.
        let loads = proxy.configs().len();
        let (status, body) = api
            .patch(
                "/api/components/shop-web",
                json!({"image": "acme/web:2", "port": 9000}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["component"]["image"], "acme/web:2");
        let c = component(&ctx, "shop-web").await;
        assert_eq!((c.image.as_str(), c.port), ("acme/web:2", 9000));
        assert_eq!(c.domain.as_deref(), Some("shop.example.com"));
        assert_eq!(c.command.as_deref(), Some("serve"));
        assert_eq!(proxy.configs().len(), loads, "no route changed");

        // A new domain is served now; an empty value clears a field.
        let change =
            json!({"domain": "www.example.com", "domains": [], "command": "", "health_path": ""});
        let (status, body) = api.patch("/api/components/shop-web", change).await;
        assert_eq!(status, 200, "{body}");
        assert!(proxy.configs().len() > loads, "Caddy got the new route");
        let c = component(&ctx, "shop-web").await;
        assert_eq!(c.domain.as_deref(), Some("www.example.com"));
        assert_eq!((c.domains, c.command, c.health_path), (None, None, None));

        // Refused: nothing changes, not even the good half.
        for bad in [
            json!({"image": "acme/web:3", "port": 0}),
            json!({"image": "acme/web:3", "git_branch": "main"}),
            json!({"image": ""}),
            json!({"imagen": "acme/web:3"}),
        ] {
            let (status, body) = api.patch("/api/components/shop-web", bad.clone()).await;
            assert_eq!(status, 422, "{bad}: {body}");
        }
        assert_eq!(component(&ctx, "shop-web").await.image, "acme/web:2");
        assert_eq!(api.get("/api/components/nope").await.0, 404);
        assert_eq!(api.patch("/api/components/nope", json!({})).await.0, 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_git_component_moved_to_ssh_answers_with_its_deploy_key() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let api = Api(&server, token(&server, &t, "iac").await);
        api.post("/api/apps", json!({"name": "shop"})).await;
        let web = json!({"app": "shop", "name": "web", "git_url": "https://github.com/acme/web", "port": 80});
        assert_eq!(api.post("/api/components", web).await.0, 201);
        let (status, body) = api
            .patch(
                "/api/components/shop-web",
                json!({"git_url": "git@github.com:acme/web.git", "git_branch": "next"}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["component"]["git_branch"], "next");
        let key = body["component"]["deploy_key"].as_str().unwrap();
        assert!(key.starts_with("ssh-ed25519"));
        let image = api
            .patch("/api/components/shop-web", json!({"image": "acme/web:1"}))
            .await;
        assert_eq!(image.0, 422, "its source stays: {}", image.1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn volumes_are_added_and_removed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let api = Api(&server, token(&server, &t, "iac").await);
        shop(&api).await;
        let path = "/api/components/shop-web/volumes";
        let data = json!({"name": "data", "mount_path": "/data"});
        let (status, body) = api.post(path, data.clone()).await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(body["volume"], data);
        assert_eq!(api.get(path).await, (200, json!({"volumes": [data]})));
        let (_, body) = api.get("/api/components/shop-web").await;
        assert_eq!(body["component"]["volumes"], json!([data]));
        for bad in [
            data,
            json!({"name": "other", "mount_path": "/data"}),
            json!({"name": "other", "mount_path": "data"}),
            json!({"name": "No", "mount_path": "/x"}),
        ] {
            let (status, body) = api.post(path, bad.clone()).await;
            assert_eq!(status, 422, "{bad}: {body}");
        }
        assert_eq!(api.delete(&format!("{path}/data")).await.0, 200);
        assert_eq!(api.delete(&format!("{path}/data")).await.0, 404);
        assert_eq!(app_volumes::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_reads_and_a_scoped_token_stays_in_its_projects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let api = Api(&server, token(&server, &t, "iac").await);
        shop(&api).await;
        let other = projects::ActiveModel {
            name: Set("Other".into()),
            slug: Set("other".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let reads = [
            "/api/projects/default",
            "/api/projects/default/environments",
            "/api/projects/default/environments/production/variables",
            "/api/groups/shop",
            "/api/components/shop-web",
            "/api/components/shop-web/volumes",
        ];
        let writes = [
            (Method::POST, "/api/projects", json!({"name": "x"})),
            (Method::PATCH, "/api/projects/default", json!({"name": "x"})),
            (Method::DELETE, "/api/projects/default", Value::Null),
            (
                Method::POST,
                "/api/projects/default/environments",
                json!({"name": "x"}),
            ),
            (
                Method::DELETE,
                "/api/projects/default/environments/production",
                Value::Null,
            ),
            (
                Method::PUT,
                "/api/projects/default/environments/production/variables",
                json!({"key": "A", "value": "1"}),
            ),
            (
                Method::DELETE,
                "/api/projects/default/environments/production/variables/A",
                Value::Null,
            ),
            (Method::DELETE, "/api/groups/shop", Value::Null),
            (
                Method::PATCH,
                "/api/components/shop-web",
                json!({"image": "x:1"}),
            ),
            (
                Method::POST,
                "/api/components/shop-web/volumes",
                json!({"name": "a", "mount_path": "/a"}),
            ),
            (
                Method::DELETE,
                "/api/components/shop-web/volumes/a",
                Value::Null,
            ),
        ];
        let nobody = Api(&server, "rlf_nope".into());
        let viewer = Api(&server, token_as(&server, &t, "ro", "viewer").await);
        // A developer token of project `other` alone.
        let id = other.id.to_string();
        let html = server
            .post("/settings/api/tokens")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "client"),
                ("role", "developer"),
                ("scope", "only"),
                ("projects", id.as_str()),
            ])
            .await
            .text();
        let start = html.find("rlf_").expect("token shown once");
        let tok = html[start..].split(['<', '"', ' ']).next().unwrap();
        let scoped = Api(&server, tok.into());

        for path in reads {
            assert_eq!(nobody.get(path).await.0, 401, "{path}");
            assert_eq!(viewer.get(path).await.0, 200, "{path}");
            assert_eq!(scoped.get(path).await.0, 404, "{path}");
        }
        for (method, path, body) in writes {
            // It cannot make a project it would not reach.
            let hidden = if path == "/api/projects" { 403 } else { 404 };
            for (api, expected) in [(&nobody, 401), (&viewer, 403), (&scoped, hidden)] {
                let (status, _) = api.call(method.clone(), path, body.clone()).await;
                assert_eq!(status, expected, "{method} {path}");
            }
        }
        assert_eq!(scoped.get("/api/groups").await.1, json!({"apps": []}));
        assert_eq!(scoped.get("/api/projects/other").await.0, 200);
        assert_eq!(component(&ctx, "shop-web").await.image, "acme/web:1");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_token_leaves_an_open_database_alone() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let admin = Api(&server, token(&server, &t, "iac").await);
        shop(&admin).await;
        let mut row: roolify::models::_entities::apps::ActiveModel =
            component(&ctx, "shop-web").await.into();
        row.public_port = Set(Some(15432));
        row.update(&ctx.db).await.unwrap();
        let dev = Api(&server, token_as(&server, &t, "dev", "developer").await);
        let c = "/api/components/shop-web";
        let vars = "/api/projects/default/environments/production/variables";
        assert_eq!(dev.patch(c, json!({"image": "x:1"})).await.0, 403);
        let volume = json!({"name": "a", "mount_path": "/a"});
        assert_eq!(dev.post(&format!("{c}/volumes"), volume).await.0, 403);
        assert_eq!(dev.delete(&format!("{c}/volumes/a")).await.0, 403);
        assert_eq!(
            dev.put(vars, json!({"key": "A", "value": "1"})).await.0,
            403
        );
        assert_eq!(dev.delete(&format!("{vars}/A")).await.0, 403);
        assert_eq!(
            admin.put(vars, json!({"key": "A", "value": "1"})).await.0,
            200
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_agent_makes_a_project_and_changes_a_component_over_mcp() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let tok = token(&server, &t, "agent").await;
        shop(&Api(&server, tok.clone())).await;
        for (name, args) in [
            ("create_project", json!({"name": "Acme"})),
            (
                "create_environment",
                json!({"project": "acme", "name": "staging"}),
            ),
            (
                "update_component",
                json!({"app": "shop-web", "image": "acme/web:2"}),
            ),
            (
                "add_volume",
                json!({"app": "shop-web", "name": "data", "mount_path": "/data"}),
            ),
        ] {
            let res = rpc(
                &server,
                &tok,
                "tools/call",
                json!({"name": name, "arguments": args}),
            )
            .await;
            assert_eq!(res["result"]["isError"], false, "{name}: {res}");
        }
        let res = rpc(
            &server,
            &tok,
            "tools/call",
            json!({"name": "get_component", "arguments": {"app": "shop-web"}}),
        )
        .await;
        let text = res["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("acme/web:2") && text.contains("/data"),
            "{text}"
        );
    })
    .await;
}
