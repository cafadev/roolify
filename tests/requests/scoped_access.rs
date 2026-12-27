//! Project-scoped members and API tokens.
use super::fakes::alone::Alone;
use axum_test::TestServer;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{apps, invites as invite_rows, metrics, projects, servers},
        api_tokens, invites,
        users::{Model, RegisterParams, Role},
    },
    scope::Access,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};
use serial_test::serial;

use super::support::{config, signed_in};

/// Projects `shop` and `blog`, each with a component; returns their ids.
async fn two_projects(ctx: &AppContext) -> (i64, i64) {
    let mut ids = Vec::new();
    for slug in ["shop", "blog"] {
        let p = projects::ActiveModel {
            name: Set(slug.into()),
            slug: Set(slug.into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set(format!("{slug}-web")),
            image: Set("img:1".into()),
            port: Set(80),
            project_id: Set(p.id),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        ids.push(p.id);
    }
    (ids[0], ids[1])
}

/// A Developer who reaches project `shop` only.
async fn shop_developer(ctx: &AppContext, shop: i64) -> Model {
    let dev = Model::create_member(
        &ctx.db,
        &RegisterParams {
            email: "dev@example.com".into(),
            password: "correct-horse-battery".into(),
            name: "dev".into(),
        },
        Role::Developer,
    )
    .await
    .unwrap();
    assert!(Model::set_access(
        &ctx.db,
        dev.id,
        Role::Developer,
        Access::Only(vec![shop]).to_column()
    )
    .await
    .unwrap());
    dev
}

fn csrf(html: &str) -> String {
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn a_scoped_member_sees_and_changes_only_their_projects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (shop, _) = two_projects(&ctx).await;
        let dev = shop_developer(&ctx, shop).await;
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        // Fresh host and App samples, so the dashboard's usage card names
        // the busiest Apps.
        let now = chrono::Utc::now().timestamp();
        let blog_web = apps::Entity::find()
            .filter(apps::Column::Slug.eq("blog-web"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        for app_id in [None, Some(blog_web.id)] {
            metrics::ActiveModel {
                at: Set(now),
                app_id: Set(app_id),
                cpu: Set(50.0),
                mem: Set(1 << 20),
                mem_pct: Set(10.0),
                disk_pct: Set(app_id.is_none().then_some(10.0)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }

        let list = server.get("/projects").await.text();
        assert!(list.contains("href=\"/projects/shop\""), "{list}");
        assert!(!list.contains("/projects/blog"));
        assert!(
            !list.contains("blog-web"),
            "the usage card names no App out of reach"
        );
        let apps = server.get("/apps").await.text();
        assert!(apps.contains("shop-web") && !apps.contains("blog-web"));

        server.get("/apps/shop-web").await.assert_status_ok();
        for path in [
            "/projects/blog",
            "/apps/blog-web",
            "/apps/blog-web/settings",
        ] {
            assert_eq!(server.get(path).await.status_code(), 404, "{path}");
        }
        let t = csrf(&server.get("/apps/shop-web").await.text());
        let res = server
            .post("/apps/blog-web/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "A"),
                ("value", "1"),
            ])
            .await;
        assert_eq!(res.status_code(), 404);
        // Nor a project of their own, out of sight of everyone like them.
        let res = server
            .post("/projects")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "Mine"),
                ("slug", "mine"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_sets_access_and_invites_to_some_projects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (shop, blog) = two_projects(&ctx).await;
        let dev = shop_developer(&ctx, shop).await;
        let url = format!("/settings/members/{}/access", dev.pid);
        let html = server.get(&url).await.text();
        assert!(html.contains("name=\"projects\""), "{html}");

        let shop_s = shop.to_string();
        let blog_s = blog.to_string();
        let res = server
            .post(&url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("role", "viewer"),
                ("scope", "only"),
                ("projects", shop_s.as_str()),
                ("projects", blog_s.as_str()),
            ])
            .await;
        res.assert_status_see_other();
        let row = Model::find_by_pid(&ctx.db, &dev.pid.to_string())
            .await
            .unwrap();
        assert_eq!(row.role(), Role::Viewer);
        assert_eq!(
            Access::parse(row.projects.as_deref()),
            Access::Only(vec![shop, blog])
        );
        assert!(server
            .get("/settings/members")
            .await
            .text()
            .contains("blog, shop"));

        // "Only" with nothing ticked would reach nothing: refused.
        let res = server
            .post(&url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("role", "viewer"),
                ("scope", "only"),
            ])
            .await;
        res.assert_status_unprocessable_entity();
        // The last admin stays an admin.
        let me = Model::find_by_email(&ctx.db, "ops@example.com")
            .await
            .unwrap();
        let res = server
            .post(&format!("/settings/members/{}/access", me.pid))
            .form(&[
                ("authenticity_token", t.as_str()),
                ("role", "viewer"),
                ("scope", "all"),
            ])
            .await;
        res.assert_status_unprocessable_entity();
        assert!(res.text().contains("last admin"));

        // An invite names projects; accepting it keeps them.
        server
            .post("/settings/members/invites")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "new@example.com"),
                ("role", "developer"),
                ("scope", "only"),
                ("projects", blog_s.as_str()),
            ])
            .await
            .assert_status_ok();
        let invite = invite_rows::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(
            Access::parse(invite.projects.as_deref()),
            Access::Only(vec![blog])
        );
        let user =
            invites::accept_for_email(&ctx.db, "new@example.com", "New", "correct-horse-battery")
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            Access::parse(user.projects.as_deref()),
            Access::Only(vec![blog])
        );
    })
    .await;
}

async fn mcp(server: &TestServer, tok: &str, name: &str, args: Value) -> Value {
    let res = server
        .post("/api/mcp")
        .authorization_bearer(tok)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}}))
        .await;
    res.assert_status_ok();
    res.json::<Value>()["result"].clone()
}

#[tokio::test]
#[serial]
async fn a_scoped_token_reaches_only_its_projects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (shop, _) = two_projects(&ctx).await;
        let shop_s = shop.to_string();
        let res = server
            .post("/settings/api/tokens")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "client"),
                ("role", "developer"),
                ("scope", "only"),
                ("projects", shop_s.as_str()),
            ])
            .await;
        res.assert_status_ok();
        let html = res.text();
        let start = html.find("rlf_").expect("token shown once");
        let tok = html[start..]
            .split(['<', '"', ' '])
            .next()
            .unwrap()
            .to_string();
        assert!(server.get("/settings/api").await.text().contains("shop"));

        let get = |path: &'static str| server.get(path).authorization_bearer(&tok);
        let apps: Value = get("/api/apps").await.json();
        assert_eq!(apps["apps"].as_array().unwrap().len(), 1, "{apps}");
        assert_eq!(apps["apps"][0]["slug"], "shop-web");
        let projects: Value = get("/api/projects").await.json();
        assert_eq!(projects["projects"].as_array().unwrap().len(), 1);
        get("/api/apps/shop-web/variables").await.assert_status_ok();
        assert_eq!(get("/api/apps/blog-web/variables").await.status_code(), 404);
        // Nothing is created in a project out of reach.
        let res = server
            .post("/api/apps")
            .authorization_bearer(&tok)
            .json(&json!({"name": "sneaky", "project": "blog"}))
            .await;
        assert_eq!(res.status_code(), 404, "{}", res.text());

        // A domain clash never names a component out of reach.
        let blog_web = apps::Entity::find()
            .filter(apps::Column::Slug.eq("blog-web"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut a: apps::ActiveModel = blog_web.into();
        a.domain = Set(Some("blog.example.com".into()));
        a.update(&ctx.db).await.unwrap();
        let res = server
            .put("/api/apps/shop-web/domain")
            .authorization_bearer(&tok)
            .json(&json!({"domain": "blog.example.com"}))
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert!(!res.text().contains("blog-web"), "{}", res.text());
        assert!(res.text().contains("already used by another component"));

        // MCP names targets in arguments: the same answer.
        let r = mcp(&server, &tok, "list_variables", json!({"app": "blog-web"})).await;
        assert_eq!(r["isError"], true);
        assert_eq!(r["content"][0]["text"], "not found");
        let r = mcp(
            &server,
            &tok,
            "import_dump",
            json!({"app": "blog-web", "url": "https://example.com/d.sql", "confirm": true}),
        )
        .await;
        assert_eq!(r["content"][0]["text"], "not found", "{r}");
        assert_eq!(
            server
                .post("/api/apps/blog-web/import")
                .authorization_bearer(&tok)
                .json(&json!({"url": "https://example.com/d.sql"}))
                .await
                .status_code(),
            404
        );
        let r = mcp(&server, &tok, "list_variables", json!({"app": "shop-web"})).await;
        assert_eq!(r["isError"], false, "{r}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_token_never_reaches_more_than_its_owner() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let (shop, _) = two_projects(&ctx).await;
        let dev = shop_developer(&ctx, shop).await;
        let (_, tok) = api_tokens::issue(&ctx.db, "ci", "developer", dev.id)
            .await
            .unwrap();
        let get = |path: &'static str| server.get(path).authorization_bearer(&tok);
        get("/api/apps/shop-web/variables").await.assert_status_ok();
        assert_eq!(get("/api/apps/blog-web/variables").await.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn context_pages_are_titled_by_their_project_or_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        two_projects(&ctx).await;
        signed_in(&mut server, &ctx).await;
        for path in ["/projects/shop", "/projects/shop/settings"] {
            let page = server.get(path).await.text();
            assert!(
                page.contains("<h1 class=\"evh-title\">shop</h1>"),
                "{path}: {page}"
            );
        }
        for path in [
            "/apps/shop-web",
            "/apps/shop-web/settings",
            "/apps/shop-web/deployments",
        ] {
            let page = server.get(path).await.text();
            assert!(
                page.contains("<h1 class=\"evh-title\">shop-web</h1>"),
                "{path}: {page}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_sidebar_lists_only_the_members_projects_and_marks_the_current_one() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (shop, _) = two_projects(&ctx).await;
        let dev = shop_developer(&ctx, shop).await;
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        let rail = |html: &str| html.split("<main").next().unwrap().to_string();
        let page = rail(&server.get("/apps").await.text());
        assert!(page.contains("href=\"/projects/shop\""), "{page}");
        assert!(!page.contains("/projects/blog"), "{page}");
        assert!(page.contains(">All projects</a>"), "All projects link");
        assert!(!page.contains("aria-current=\"page\" href=\"/projects/shop\""));
        for (path, current) in [("/projects/shop", "page"), ("/apps/shop-web", "true")] {
            let page = rail(&server.get(path).await.text());
            assert!(
                page.contains(&format!(
                    "class=\"evh-menu__item on\" aria-current=\"{current}\" href=\"/projects/shop\""
                )),
                "{path}: {page}"
            );
            assert_eq!(
                page.matches("aria-current=\"page\"").count(),
                usize::from(current == "page"),
                "{path}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_scoped_member_sees_only_the_servers_of_their_apps() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (shop, blog) = two_projects(&ctx).await;
        for (name, host, projects) in [
            ("shared", "203.0.113.7", vec![shop, blog]),
            ("secret", "203.0.113.8", vec![blog]),
        ] {
            let s = servers::ActiveModel {
                name: Set(name.into()),
                host: Set(host.into()),
                port: Set(22),
                user: Set("root".into()),
                ssh_key: Set(vec![1]),
                ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
                status: Set("ok".into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            for p in projects {
                apps::ActiveModel {
                    project_id: Set(p),
                    slug: Set(format!("{name}-{p}")),
                    image: Set("img:1".into()),
                    port: Set(80),
                    server_id: Set(Some(s.id)),
                    ..Default::default()
                }
                .insert_alone(&ctx.db)
                .await
                .unwrap();
            }
        }
        let dev = shop_developer(&ctx, shop).await;
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        for path in ["/projects", "/tiles"] {
            let html = server.get(path).await.text();
            let card = html
                .split("aria-label=\"Server shared\"")
                .nth(1)
                .expect("the server of their service")
                .split("</article>")
                .next()
                .unwrap();
            // Another project's service on it is not counted.
            assert!(card.contains("1 service in 1 project"), "{card}");
            assert!(!card.contains("/settings/servers"), "{card}");
            assert!(!html.contains("secret"), "{path}");
            assert!(!html.contains("203.0.113."), "{path}: an address");
        }
    })
    .await;
}
