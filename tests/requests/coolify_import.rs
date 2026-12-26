//! Settings > Import from Coolify, against a fake Coolify on loopback.
//!
//! The answers in `tests/fixtures/coolify/` follow Coolify's published
//! OpenAPI spec (coollabsio/coolify `openapi.json` at commit 9af6549,
//! 2026-12-05, the file coolify.io/docs/api-reference renders). They are
//! not captured from a live instance; the values are made up.

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{app_volumes, apps, deployments, env_vars, environments, projects},
        audit_events,
        users::{Model, RegisterParams, Role},
    },
    secrets::SecretKey,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serial_test::serial;

use super::support::{config, signed_in};

pub(super) const TOKEN: &str = "3|coolify-token-abc";

/// A Coolify that answers with the fixtures to `Bearer TOKEN`, and 401
/// to anything else. Returns its base URL.
pub(super) async fn fake_coolify() -> String {
    use axum::{
        extract::Path,
        http::{HeaderMap, StatusCode},
        routing::get,
        Router,
    };
    fn fixture(name: &str) -> Option<&'static str> {
        Some(match name {
            "projects" => include_str!("../fixtures/coolify/projects.json"),
            "applications" => include_str!("../fixtures/coolify/applications.json"),
            "databases" => include_str!("../fixtures/coolify/databases.json"),
            "environments-p0shop0000000000000000a1" => {
                include_str!("../fixtures/coolify/environments-p0shop0000000000000000a1.json")
            }
            "environments-p0tools000000000000000b2" => {
                include_str!("../fixtures/coolify/environments-p0tools000000000000000b2.json")
            }
            "envs-a0store00000000000000001" => {
                include_str!("../fixtures/coolify/envs-a0store00000000000000001.json")
            }
            "envs-a0api000000000000000002" => {
                include_str!("../fixtures/coolify/envs-a0api000000000000000002.json")
            }
            "envs-a0whoami0000000000000003" => {
                include_str!("../fixtures/coolify/envs-a0whoami0000000000000003.json")
            }
            "backups-d0shopdb0000000000000001" => {
                include_str!("../fixtures/coolify/backups-d0shopdb0000000000000001.json")
            }
            "backups-d0cache00000000000000002"
            | "backups-d0local00000000000000003"
            | "backups-d0oddimg00000000000000004" => "[]",
            _ => return None,
        })
    }
    fn answer(headers: &HeaderMap, name: &str) -> (StatusCode, String) {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
        if auth != Some(&format!("Bearer {TOKEN}")) {
            return (
                StatusCode::UNAUTHORIZED,
                r#"{"message":"Unauthenticated."}"#.into(),
            );
        }
        match fixture(name) {
            Some(body) => (StatusCode::OK, body.into()),
            None => (StatusCode::NOT_FOUND, r#"{"message":"Not found."}"#.into()),
        }
    }
    let list = |name: &'static str| get(move |h: HeaderMap| async move { answer(&h, name) });
    let router =
        Router::new()
            .route("/api/v1/projects", list("projects"))
            .route("/api/v1/applications", list("applications"))
            .route("/api/v1/databases", list("databases"))
            .route(
                "/api/v1/projects/{uuid}/environments",
                get(|h: HeaderMap, Path(u): Path<String>| async move {
                    answer(&h, &format!("environments-{u}"))
                }),
            )
            .route(
                "/api/v1/databases/{uuid}/backups",
                get(|h: HeaderMap, Path(u): Path<String>| async move {
                    answer(&h, &format!("backups-{u}"))
                }),
            )
            .route(
                "/api/v1/applications/{uuid}/envs",
                get(|h: HeaderMap, Path(u): Path<String>| async move {
                    answer(&h, &format!("envs-{u}"))
                }),
            );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    base
}

async fn app(ctx: &loco_rs::app::AppContext, slug: &str) -> apps::Model {
    apps::Entity::find()
        .filter(apps::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{slug} was not made"))
}

async fn vars(ctx: &loco_rs::app::AppContext, app_id: i64) -> Vec<(String, String)> {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let mut out: Vec<(String, String)> = env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .all(&ctx.db)
        .await
        .unwrap()
        .into_iter()
        .map(|v| (v.key, key.open(&v.value_sealed).unwrap()))
        .collect();
    out.sort();
    out
}

async fn environment_of(ctx: &loco_rs::app::AppContext, a: &apps::Model) -> (String, String) {
    let g = roolify::models::groups::Entity::find_by_id(a.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    let env = environments::Entity::find_by_id(g.environment_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    let p = projects::Entity::find_by_id(a.project_id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    (p.slug, env.name)
}

#[tokio::test]
#[serial]
async fn coolify_apps_and_databases_are_previewed_then_the_picked_ones_made() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        // The preview looks for database containers on this server.
        ctx.shared_store
            .insert::<std::sync::Arc<dyn roolify::backup::Dumper>>(std::sync::Arc::new(
                super::fakes::fake_dumper::FakeDumper::default(),
            ));
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        // A component named like Coolify's redis takes the plain name.
        server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "cache"),
                ("image", "nginx:1.27"),
                ("port", "80"),
            ])
            .await;
        let before = apps::Entity::find().count(&ctx.db).await.unwrap();

        let page = server.get("/settings/import").await.text();
        assert!(page.contains("href=\"/settings/import/coolify\" data-drawer"));
        let form = server.get("/settings/import/coolify").await.text();
        assert!(form.contains("action=\"/settings/import/coolify\""));
        assert!(form.contains("type=\"password\" name=\"token\""));

        // The base may be typed with Coolify's /api/v1 and a trailing slash.
        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", format!("{base}/api/v1/").as_str()),
                ("token", TOKEN),
            ])
            .await;
        res.assert_status_see_other();
        let preview_url = res.header("location").to_str().unwrap().to_string();
        assert!(preview_url.starts_with("/settings/import/coolify/"));

        let preview = server.get(&preview_url).await;
        preview.assert_status_ok();
        let html = preview.text();
        for shown in [
            "acme/storefront:main-a0store",
            "acme-storefront-main-a0store",
            "https://github.com/acme/storefront",
            "shop.example.com",
            "www.shop.example.com",
            "api.example.com/v1",
            "traefik/whoami:v1.11.0",
            "postgres:16-alpine",
            "cache-2",
            "staging",
            "internal-tools",
            // Skipped, with the reason.
            "metabase-stack",
            "Docker Compose",
            "local-sqlite",
            "SQLite",
            "odd-image",
            "Image must not contain spaces.",
            // Values the token could not read, and what else stays.
            "read:sensitive",
            "api_key",
            "NPM_TOKEN",
            // Data stays behind.
            "dump",
        ] {
            assert!(html.contains(shown), "preview shows {shown}");
        }
        // No value and no token ever reach the page.
        for secret in [
            TOKEN,
            "s3cret-store",
            "sk_live_from_project",
            "npm_build_only",
        ] {
            assert!(!html.contains(secret), "preview hides {secret}");
        }
        // Nothing is made before the Admin picks.
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), before);

        // Another source's path neither serves nor spends this plan.
        let elsewhere = preview_url.replace("/coolify/", "/dokploy/");
        assert_eq!(server.get(&elsewhere).await.status_code(), 404);
        let res = server
            .post(&elsewhere)
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 404);

        let done = server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "a0store00000000000000001"),
                ("pick", "a0api000000000000000002"),
                ("pick", "d0shopdb0000000000000001"),
                ("pick", "d0cache00000000000000002"),
            ])
            .await;
        done.assert_status_ok();
        let result = done.text();
        assert!(
            result.contains("/apps/acme-storefront-main-a0store"),
            "{result}"
        );
        assert!(result.contains("/apps/cache-2"));
        assert!(!result.contains("s3cret-store"));

        // A Git App from a GitHub App source, with its domains, variables
        // (a shared reference resolved) and health check.
        let store = app(&ctx, "acme-storefront-main-a0store").await;
        assert_eq!(
            store.git_url.as_deref(),
            Some("https://github.com/acme/storefront")
        );
        assert_eq!(store.git_branch.as_deref(), Some("main"));
        assert_eq!(store.port, 3000);
        assert_eq!(store.domain.as_deref(), Some("shop.example.com"));
        assert_eq!(store.domains.as_deref(), Some("www.shop.example.com"));
        assert_eq!(store.health_path.as_deref(), Some("/health"));
        assert_eq!(
            vars(&ctx, store.id).await,
            vec![
                (
                    "DATABASE_URL".to_string(),
                    "postgres://postgres:s3cret-store@p0shopdb:5432/postgres".to_string()
                ),
                ("STRIPE_KEY".to_string(), "sk_live_from_project".to_string()),
            ]
        );
        assert_eq!(
            environment_of(&ctx, &store).await,
            ("shop".to_string(), "production".to_string())
        );

        // A Dockerfile build keeps its base directory and Dockerfile; a
        // domain with a path becomes a route; hidden values stay out.
        let api = app(&ctx, "api").await;
        assert_eq!(
            api.git_url.as_deref(),
            Some("https://github.com/acme/api.git")
        );
        assert_eq!(api.git_branch.as_deref(), Some("release"));
        assert_eq!(api.port, 8080);
        assert_eq!(api.domain, None);
        assert_eq!(api.domains.as_deref(), Some("api.example.com/v1"));
        assert_eq!(api.build_dir.as_deref(), Some("backend"));
        assert_eq!(api.dockerfile.as_deref(), Some("docker/Dockerfile.prod"));
        assert!(vars(&ctx, api.id).await.is_empty());
        assert_eq!(
            environment_of(&ctx, &api).await,
            ("shop".to_string(), "staging".to_string())
        );

        // Databases: same engine and image, a fresh password, a data
        // volume, no public port.
        let db = app(&ctx, "shop-db").await;
        assert_eq!(db.kind, "postgres");
        assert_eq!(db.image, "postgres:16-alpine");
        assert_eq!(db.public_port, None);
        let pw = vars(&ctx, db.id).await;
        assert_eq!(pw.len(), 1);
        assert_eq!(pw[0].0, "POSTGRES_PASSWORD");
        assert_eq!(pw[0].1.len(), 32);
        assert_eq!(
            app_volumes::Entity::find()
                .filter(app_volumes::Column::AppId.eq(db.id))
                .count(&ctx.db)
                .await
                .unwrap(),
            1
        );
        let redis = app(&ctx, "cache-2").await;
        assert_eq!(redis.kind, "redis");
        assert_eq!(redis.image, "redis:7.2");

        // Not picked, not made; nothing deploys on its own.
        assert!(apps::Entity::find()
            .filter(apps::Column::Slug.eq("whoami"))
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            apps::Entity::find().count(&ctx.db).await.unwrap(),
            before + 4
        );
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 0);

        // A preview runs once.
        let again = server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "a0store00000000000000001"),
            ])
            .await;
        assert_eq!(again.status_code(), 404);

        // Every create is in the audit log, by the Admin who imported.
        let rows: Vec<(String, String, String)> = audit_events::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.actor, e.action, e.target))
            .collect();
        for (action, target) in [
            ("import app from coolify", "acme-storefront-main-a0store"),
            ("import app from coolify", "api"),
            ("import database from coolify", "shop-db"),
            ("import database from coolify", "cache-2"),
        ] {
            assert!(
                rows.contains(&("ops@example.com".into(), action.into(), target.into())),
                "{action} {target} in {rows:?}"
            );
        }

        // Read again: what came over is marked, keeps its name, and is not
        // made twice; the rest is still offered.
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
        for slug in ["acme-storefront-main-a0store", "cache-2"] {
            let marked =
                format!("Already imported as <a class=\"evh-mono\" href=\"/apps/{slug}\">");
            assert!(html.contains(&marked), "{slug} is marked");
        }
        assert!(!html.contains("cache-3") && !html.contains("main-a0store-2"));
        assert!(!html.contains("value=\"a0store00000000000000001\""));
        assert!(html.contains("value=\"a0whoami0000000000000003\""));
        let done = server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "a0store00000000000000001"),
                ("pick", "a0whoami0000000000000003"),
            ])
            .await
            .text();
        assert!(done.contains("Already imported"), "{done}");
        assert!(done.contains("/apps/whoami"));
        assert_eq!(
            apps::Entity::find().count(&ctx.db).await.unwrap(),
            before + 5
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_refused_token_or_a_bad_url_comes_back_to_the_form() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", base.as_str()),
                ("token", "wrong-token-xyz"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        let html = res.text();
        assert!(html.contains("refused the token"), "{html}");
        assert!(html.contains(&base), "the URL stays typed");
        assert!(!html.contains("wrong-token-xyz"), "the token is not echoed");

        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", "ftp://coolify.example.com"),
                ("token", TOKEN),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("http:// or https://"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_admins_import() {
    for role in [Role::Developer, Role::Viewer] {
        request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
            let m = Model::create_member(
                &ctx.db,
                &RegisterParams {
                    email: "m@example.com".into(),
                    password: "correct-horse-battery".into(),
                    name: "member".into(),
                },
                role,
            )
            .await
            .unwrap();
            sign_in(&mut server, &ctx, m.pid.to_string()).await.unwrap();
            assert_eq!(server.get("/settings/import").await.status_code(), 403);
            assert_eq!(
                server.get("/settings/import/coolify").await.status_code(),
                403
            );
            assert_eq!(
                server.post("/settings/import/coolify").await.status_code(),
                403
            );
        })
        .await;
    }
}
