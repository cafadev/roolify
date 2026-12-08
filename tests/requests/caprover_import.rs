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
                    return r#"{"status":1105,"description":"Password is incorrect.","data":{}}"#.to_string();
                }
                if two_factor && otp != OTP {
                    return r#"{"status":1114,"description":"Enter OTP token as well","data":{}}"#.to_string();
                }
                include_str!("../fixtures/import/caprover/login.json").to_string()
            }),
        )
        .route(
            "/api/v2/user/apps/appDefinitions",
            get(|h: HeaderMap| async move {
                answer(&h, include_str!("../fixtures/import/caprover/app_definitions.json"))
            }),
        )
        .route(
            "/api/v2/user/projects",
            get(|h: HeaderMap| async move {
                answer(&h, include_str!("../fixtures/import/caprover/projects.json"))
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
    assert_eq!((store.project.as_str(), store.project_name.as_str()), ("shop", "Shop"));
    assert_eq!(store.environment, "production");
    assert_eq!(store.slug, "storefront");
    assert_eq!(store.domains, ["shop.example.com", "www.shop.example.com"]);
    let Make::App { form, build, env, links } = &store.make else {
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
    assert_eq!(links, &[("DATABASE_URL".to_string(), "shop-db".to_string())]);
    assert_eq!(store.vars, 3);
    let notes = store.notes.join("\n");
    for said in ["2 instances", "Git login", "captain-definition", "CACHE_HOST", "storefront.apps.example.com"] {
        assert!(notes.contains(said), "storefront notes say {said}: {notes}");
    }

    // An image App: the deployed image, CapRover's default port 80, what
    // stays behind in notes.
    let who = item(&plan, "whoami");
    assert_eq!((who.project.as_str(), who.environment.as_str()), ("default", "production"));
    let Make::App { form, env, .. } = &who.make else {
        panic!("whoami is an App")
    };
    assert_eq!(form.source, "image");
    assert_eq!(form.image, "traefik/whoami:v1.11.0");
    assert_eq!(form.port, "80");
    assert_eq!(form.domain, "");
    assert_eq!(env, &[("WHOAMI_NAME".to_string(), "edge-node-7".to_string())]);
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
    assert!(matches!(&db.make, Make::Database { kind: "postgres", image } if image == "postgres:14.5"));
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
    assert!(skipped.iter().any(|(n, r)| *n == "uploader" && r.contains("CapRover built")));
    assert!(skipped.iter().any(|(n, r)| *n == "empty" && r.contains("never deployed")));
    assert_eq!(plan.items.len(), 5);

    // What a page shows never holds a password, a token or a value.
    let shown = serde_json::to_string(&(&plan.items, &plan.skipped)).unwrap();
    for secret in [PASSWORD, TOKEN, "ghp_git-password-storefront", "s3cret-shopdb", "webhook-token", "deploy-token", "edge-node-7"] {
        assert!(!shown.contains(secret), "the plan hides {secret}");
    }
    // The password went in a body, never in a URL.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "{seen:?}");
    assert!(seen.iter().all(|u| !u.contains(PASSWORD) && !u.contains(TOKEN)));
}

#[tokio::test]
async fn a_wrong_password_or_a_missing_code_is_said_in_words() {
    let (base, _) = fake_caprover(true).await;
    let url = || caprover::base_url(&base).unwrap();
    let err = caprover::read(url(), "nope".into(), "").await.err().unwrap();
    assert!(err.contains("refused the password"), "{err}");
    assert!(!err.contains("nope"));
    let err = caprover::read(url(), PASSWORD.into(), "").await.err().unwrap();
    assert!(err.contains("one-time code"), "{err}");
    assert!(caprover::read(url(), PASSWORD.into(), OTP).await.is_ok());
    let err = caprover::read(url(), "  ".into(), "").await.err().unwrap();
    assert!(err.contains("password"), "{err}");

    for bad in ["ftp://captain.example.com", "https://u:p@captain.example.com", "https://captain.example.com/?x=1"] {
        assert!(caprover::base_url(bad).is_err(), "{bad} is refused");
    }
    assert_eq!(
        caprover::base_url("https://captain.example.com/api/v2/").unwrap().as_str(),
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
