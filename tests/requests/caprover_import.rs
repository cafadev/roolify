//! Import from CapRover, against a fake CapRover on loopback.
//!
//! The answers in `tests/fixtures/import/caprover/` follow CapRover's own
//! routes and models (caprover/caprover at commit f29cfdb, 2026-12-06:
//! src/routes/login/LoginRouter.ts, src/routes/user/ProjectsRouter.ts,
//! src/handlers/users/apps/appdefinition/AppDefinitionHandler.ts
//! getAllAppDefinitions, src/models/AppDefinition.ts). They are not
//! captured from a live instance; the values are made up.

use std::sync::{Arc, Mutex};

use roolify::import::{caprover, Make};

const PASSWORD: &str = "captain-panel-pw";
const OTP: &str = "123456";
const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.captain-token.sig";

/// A CapRover that logs `PASSWORD` in (asking for `OTP` when `two_factor`)
/// and answers the fixtures to its token. Returns its base URL and every
/// request line it saw.
async fn fake_caprover(two_factor: bool) -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::{
        extract::Request,
        http::HeaderMap,
        routing::{get, post},
        Json, Router,
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    fn answer(h: &HeaderMap, body: &'static str) -> String {
        let auth = h.get("x-captain-auth").and_then(|v| v.to_str().ok());
        let ns = h.get("x-namespace").and_then(|v| v.to_str().ok());
        if auth != Some(TOKEN) || ns != Some("captain") {
            return r#"{"status":1102,"description":"The request is not authorized.","data":{}}"#
                .into();
        }
        body.into()
    }
    let router = Router::new()
        .route(
            "/api/v2/login",
            post(move |Json(b): Json<serde_json::Value>| async move {
                let otp = b["otpToken"].as_str().unwrap_or_default();
                if b["password"] != PASSWORD {
                    return r#"{"status":1105,"description":"Password is incorrect.","data":{}}"#
                        .to_string();
                }
                if two_factor && otp != OTP {
                    return r#"{"status":1114,"description":"Enter OTP token as well","data":{}}"#
                        .to_string();
                }
                include_str!("../fixtures/import/caprover/login.json").to_string()
            }),
        )
        .route(
            "/api/v2/user/apps/appDefinitions",
            get(|h: HeaderMap| async move {
                answer(
                    &h,
                    include_str!("../fixtures/import/caprover/app_definitions.json"),
                )
            }),
        )
        .route(
            "/api/v2/user/projects",
            get(|h: HeaderMap| async move {
                answer(
                    &h,
                    include_str!("../fixtures/import/caprover/projects.json"),
                )
            }),
        )
        .layer(axum::middleware::from_fn(
            move |req: Request, next: axum::middleware::Next| {
                let log = log.clone();
                async move {
                    log.lock().unwrap().push(req.uri().to_string());
                    next.run(req).await
                }
            },
        ));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    (base, seen)
}

fn item<'a>(plan: &'a roolify::import::Plan, key: &str) -> &'a roolify::import::Item {
    plan.items
        .iter()
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("{key} is in the plan"))
}

#[tokio::test]
async fn caprover_apps_and_one_click_databases_become_a_plan() {
    let (base, seen) = fake_caprover(false).await;
    // The dashboard address, with CapRover's #/ route, is fine.
    let url = caprover::base_url(&format!("{base}/#/apps")).unwrap();
    let inv = caprover::read(url, PASSWORD.to_string(), "").await.unwrap();
    let plan = caprover::plan(inv);
    assert_eq!(plan.source, roolify::import::Source::CapRover);
    assert_eq!(plan.host, "127.0.0.1");

    // A Git App from the push webhook: repo, branch, the directory of its
    // captain-definition, variables, custom domains and port. A variable
    // that points at a one-click database becomes a link to it.
    let store = item(&plan, "storefront");
    assert_eq!(
        (store.project.as_str(), store.project_name.as_str()),
        ("shop", "Shop")
    );
    assert_eq!(store.environment, "production");
    assert_eq!(store.slug, "storefront");
    assert_eq!(store.domains, ["shop.example.com", "www.shop.example.com"]);
    let Make::App {
        form,
        build,
        env,
        links,
    } = &store.make
    else {
        panic!("storefront is an App")
    };
    assert_eq!(form.source, "git");
    assert_eq!(form.git_url, "https://github.com/acme/storefront");
    assert_eq!(form.git_branch, "main");
    assert_eq!(form.port, "3000");
    assert_eq!(form.domain, "shop.example.com");
    assert_eq!(form.domains, "www.shop.example.com");
    assert_eq!(build, &("web".to_string(), String::new()));
    assert_eq!(
        env,
        &[
            ("NODE_ENV".to_string(), "production".to_string()),
            ("CACHE_HOST".to_string(), "srv-captain--cache".to_string()),
        ]
    );
    assert_eq!(
        links,
        &[("DATABASE_URL".to_string(), "shop-db".to_string())]
    );
    assert_eq!(store.vars, 3);
    let notes = store.notes.join("\n");
    for said in [
        "2 instances",
        "Git login",
        "captain-definition",
        "CACHE_HOST",
        "storefront.apps.example.com",
    ] {
        assert!(notes.contains(said), "storefront notes say {said}: {notes}");
    }

    // An image App: the deployed image, CapRover's default port 80, what
    // stays behind in notes.
    let who = item(&plan, "whoami");
    assert_eq!(
        (who.project.as_str(), who.environment.as_str()),
        ("default", "production")
    );
    let Make::App { form, env, .. } = &who.make else {
        panic!("whoami is an App")
    };
    assert_eq!(form.source, "image");
    assert_eq!(form.image, "traefik/whoami:v1.11.0");
    assert_eq!(form.port, "80");
    assert_eq!(form.domain, "");
    assert_eq!(
        env,
        &[("WHOAMI_NAME".to_string(), "edge-node-7".to_string())]
    );
    let notes = who.notes.join("\n");
    for said in ["api_key", "HTTP basic auth", "nginx", "8081"] {
        assert!(notes.contains(said), "whoami notes say {said}: {notes}");
    }

    // Not exposed as a web app: an internal component; its data is a note.
    let worker = item(&plan, "worker");
    assert_eq!(worker.project, "internal-tools");
    let Make::App { form, .. } = &worker.make else {
        panic!("worker is an App")
    };
    assert_eq!(form.image, "ghcr.io/acme/worker:2.1");
    assert_eq!(form.role, "internal");
    let notes = worker.notes.join("\n");
    assert!(notes.contains("/srv/files"), "{notes}");
    assert!(notes.contains("pre-deploy"), "{notes}");

    // One-click databases: same engine and image, data left behind.
    let db = item(&plan, "shop-db");
    assert!(
        matches!(&db.make, Make::Database { kind: "postgres", image } if image == "postgres:14.5")
    );
    assert!(db.notes.join("\n").contains("dump"));
    let cache = item(&plan, "cache");
    assert!(matches!(&cache.make, Make::Database { kind: "redis", image } if image == "redis:7.2"));

    // Built into CapRover's own registry, or never deployed: skipped.
    let skipped: Vec<(&str, &str)> = plan
        .skipped
        .iter()
        .map(|s| (s.name.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(skipped.len(), 2, "{skipped:?}");
    assert!(skipped
        .iter()
        .any(|(n, r)| *n == "uploader" && r.contains("CapRover built")));
    assert!(skipped
        .iter()
        .any(|(n, r)| *n == "empty" && r.contains("never deployed")));
    assert_eq!(plan.items.len(), 5);

    // What a page shows never holds a password, a token or a value.
    let shown = serde_json::to_string(&(&plan.items, &plan.skipped)).unwrap();
    for secret in [
        PASSWORD,
        TOKEN,
        "ghp_git-password-storefront",
        "s3cret-shopdb",
        "webhook-token",
        "deploy-token",
        "edge-node-7",
    ] {
        assert!(!shown.contains(secret), "the plan hides {secret}");
    }
    // The password went in a body, never in a URL.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen
        .iter()
        .all(|u| !u.contains(PASSWORD) && !u.contains(TOKEN)));
}

#[tokio::test]
async fn a_wrong_password_or_a_missing_code_is_said_in_words() {
    let (base, _) = fake_caprover(true).await;
    let url = || caprover::base_url(&base).unwrap();
    let err = caprover::read(url(), "nope".into(), "")
        .await
        .err()
        .unwrap();
    assert!(err.contains("refused the password"), "{err}");
    assert!(!err.contains("nope"));
    let err = caprover::read(url(), PASSWORD.into(), "")
        .await
        .err()
        .unwrap();
    assert!(err.contains("one-time code"), "{err}");
    assert!(caprover::read(url(), PASSWORD.into(), OTP).await.is_ok());
    let err = caprover::read(url(), "  ".into(), "").await.err().unwrap();
    assert!(err.contains("password"), "{err}");

    for bad in [
        "ftp://captain.example.com",
        "https://u:p@captain.example.com",
        "https://captain.example.com/?x=1",
    ] {
        assert!(caprover::base_url(bad).is_err(), "{bad} is refused");
    }
    assert_eq!(
        caprover::base_url("https://captain.example.com/api/v2/")
            .unwrap()
            .as_str(),
        "https://captain.example.com/"
    );
}

#[tokio::test]
async fn something_that_is_not_caprover_is_refused() {
    use axum::{routing::post, Router};
    let router = Router::new().route("/api/v2/login", post(|| async { "<html>hello</html>" }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    let err = caprover::read(caprover::base_url(&base).unwrap(), PASSWORD.into(), "")
        .await
        .err()
        .unwrap();
    assert!(err.contains("not what CapRover"), "{err}");
}

mod panel {
    use loco_rs::testing::prelude::*;
    use roolify::{
        app::App,
        models::{
            _entities::{apps, deployments, env_vars},
            users::{Model, RegisterParams, Role},
        },
        secrets::SecretKey,
    };
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
    use serial_test::serial;

    use super::{fake_caprover, PASSWORD, TOKEN};
    use crate::requests::support::{config, signed_in};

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

    #[tokio::test]
    #[serial]
    async fn caprover_apps_are_previewed_then_the_picked_ones_made() {
        request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
            let (base, _) = fake_caprover(false).await;
            let t = signed_in(&mut server, &ctx).await;
            let form = server.get("/settings/import/caprover").await.text();
            assert!(form.contains("action=\"/settings/import/caprover\""));
            assert!(form.contains("type=\"password\" name=\"password\""));
            assert!(form.contains("name=\"otp\""));

            let res = server
                .post("/settings/import/caprover")
                .form(&[
                    ("authenticity_token", t.as_str()),
                    ("url", base.as_str()),
                    ("password", PASSWORD),
                    ("otp", ""),
                ])
                .await;
            res.assert_status_see_other();
            let preview_url = res.header("location").to_str().unwrap().to_string();
            assert!(preview_url.starts_with("/settings/import/caprover/"));

            let html = server.get(&preview_url).await.text();
            for shown in [
                "storefront",
                "https://github.com/acme/storefront",
                "shop.example.com",
                "traefik/whoami:v1.11.0",
                "postgres:14.5",
                "redis:7.2",
                "uploader",
                "never deployed",
                "HTTP basic auth",
            ] {
                assert!(html.contains(shown), "preview shows {shown}");
            }
            for secret in [
                PASSWORD,
                TOKEN,
                "ghp_git-password-storefront",
                "s3cret-shopdb",
                "edge-node-7",
            ] {
                assert!(!html.contains(secret), "preview hides {secret}");
            }

            let done = server
                .post(&preview_url)
                .form(&[
                    ("authenticity_token", t.as_str()),
                    ("pick", "storefront"),
                    ("pick", "shop-db"),
                    ("pick", "worker"),
                ])
                .await;
            done.assert_status_ok();
            assert!(done.text().contains("/apps/storefront"));

            let store = app(&ctx, "storefront").await;
            assert_eq!(
                store.git_url.as_deref(),
                Some("https://github.com/acme/storefront")
            );
            assert_eq!(store.git_branch.as_deref(), Some("main"));
            assert_eq!(store.port, 3000);
            assert_eq!(store.domain.as_deref(), Some("shop.example.com"));
            assert_eq!(store.build_dir.as_deref(), Some("web"));
            let env = vars(&ctx, store.id).await;
            let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(keys, ["CACHE_HOST", "DATABASE_URL", "NODE_ENV"]);
            // Linked to the new database, not CapRover's old password.
            let url = &env[1].1;
            assert!(url.starts_with("postgres"), "{url}");
            assert!(
                !url.contains("s3cret-shopdb") && !url.contains("srv-captain--"),
                "{url}"
            );

            let db = app(&ctx, "shop-db").await;
            assert_eq!(
                (db.kind.as_str(), db.image.as_str()),
                ("postgres", "postgres:14.5")
            );
            let worker = app(&ctx, "worker").await;
            assert_eq!(worker.image, "ghcr.io/acme/worker:2.1");
            assert_eq!(worker.role, "internal");
            assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 0);
        })
        .await;
    }

    #[tokio::test]
    #[serial]
    async fn a_refused_password_comes_back_to_the_form_without_it() {
        request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
            let (base, _) = fake_caprover(false).await;
            let t = signed_in(&mut server, &ctx).await;
            let res = server
                .post("/settings/import/caprover")
                .form(&[
                    ("authenticity_token", t.as_str()),
                    ("url", base.as_str()),
                    ("password", "wrong-password-xyz"),
                ])
                .await;
            assert_eq!(res.status_code(), 422);
            let html = res.text();
            assert!(html.contains("refused the password"), "{html}");
            assert!(html.contains(&base), "the URL stays typed");
            assert!(
                !html.contains("wrong-password-xyz"),
                "the password is not echoed"
            );
        })
        .await;
    }

    #[tokio::test]
    #[serial]
    async fn only_admins_import_from_caprover() {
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
                assert_eq!(
                    server.get("/settings/import/caprover").await.status_code(),
                    403
                );
                assert_eq!(
                    server.post("/settings/import/caprover").await.status_code(),
                    403
                );
            })
            .await;
        }
    }
}
