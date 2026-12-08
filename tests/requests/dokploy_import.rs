//! Import from Dokploy, against a fake Dokploy on loopback.
//!
//! The answers in `tests/fixtures/import/dokploy/` follow Dokploy's own
//! source at commit 5c7ae73 (Dokploy/dokploy, canary, 2026-12-07): the
//! `project.all` query in `apps/dokploy/server/api/routers/project.ts` and
//! the `one` queries of `application.ts`, `compose.ts`, `postgres.ts`,
//! `mysql.ts`, `mariadb.ts`, `mongo.ts` and `redis.ts` there, with the row
//! shapes of `packages/server/src/db/schema/`. The REST paths and the
//! `x-api-key` header are those of docs.dokploy.com/docs/api. They are not
//! captured from a live instance; the values are made up.

use roolify::import::{dokploy, Make, Plan};

const KEY: &str = "dokploy-key-abc123";

/// A Dokploy that answers with the fixtures to `x-api-key: KEY`, and 401
/// to anything else. Returns its base URL.
async fn fake_dokploy() -> String {
    use axum::{
        extract::{Path, Query},
        http::{HeaderMap, StatusCode},
        routing::get,
        Router,
    };
    use std::collections::HashMap;
    fn fixture(name: &str) -> Option<String> {
        let path = format!(
            "{}/tests/fixtures/import/dokploy/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        // Only names the routes build; never a path from the request.
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }
    async fn answer(
        headers: HeaderMap,
        Path(procedure): Path<String>,
        Query(q): Query<HashMap<String, String>>,
    ) -> (StatusCode, String) {
        if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(KEY)
            || headers.contains_key("authorization")
        {
            return (
                StatusCode::UNAUTHORIZED,
                r#"{"message":"Unauthorized"}"#.into(),
            );
        }
        // One input per read, named after the service: ?applicationId=…
        let name = match procedure.split_once('.') {
            Some((_, "all")) if q.is_empty() => procedure.clone(),
            Some((service, "one")) if q.len() == 1 => {
                let id = format!("{service}Id");
                match q.get(&id) {
                    Some(v) => format!("{procedure}-{v}"),
                    None => return (StatusCode::BAD_REQUEST, "{}".into()),
                }
            }
            _ => return (StatusCode::NOT_FOUND, "{}".into()),
        };
        match fixture(&name) {
            Some(body) => (StatusCode::OK, body),
            None => (StatusCode::NOT_FOUND, r#"{"message":"Not found"}"#.into()),
        }
    }
    let router = Router::new().route("/api/{procedure}", get(answer));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    base
}

async fn read_plan(base: &str) -> Plan {
    let url = dokploy::base_url(base).unwrap();
    let inv = dokploy::read(url, KEY).await.unwrap();
    dokploy::plan(inv)
}

fn item<'a>(plan: &'a Plan, key: &str) -> &'a roolify::import::Item {
    plan.items
        .iter()
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("{key} is not an item"))
}

fn app(
    plan: &Plan,
    key: &str,
) -> (
    roolify::models::apps::AppForm,
    (String, String),
    Vec<(String, String)>,
) {
    match &item(plan, key).make {
        Make::App {
            form, build, env, ..
        } => ((**form).clone(), build.clone(), env.clone()),
        _ => panic!("{key} is not an App"),
    }
}

fn notes(plan: &Plan, key: &str) -> String {
    item(plan, key).notes.join("\n")
}

fn skipped(plan: &Plan, name: &str) -> String {
    plan.skipped
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("{name} is not skipped"))
        .reason
        .clone()
}

#[tokio::test]
async fn dokploy_applications_map_to_apps_with_their_source_build_and_domains() {
    let base = fake_dokploy().await;
    // Typed with Dokploy's /api and a trailing slash.
    let plan = read_plan(&format!("{base}/api/")).await;
    assert_eq!(plan.source, roolify::import::Source::Dokploy);
    assert_eq!(plan.host, "127.0.0.1");

    // GitHub, Nixpacks: the public URL, the branch, every real domain on
    // the domain's port; the traefik.me name stays behind.
    let store = item(&plan, "aStore00000000000001");
    assert_eq!(store.name, "Storefront");
    assert_eq!(store.slug, "storefront");
    assert_eq!(
        (store.project.as_str(), store.environment.as_str()),
        ("shop", "production")
    );
    assert_eq!(store.project_name, "Shop");
    assert_eq!(store.what, "Git https://github.com/acme/storefront (main)");
    assert_eq!(store.domains, ["shop.example.com", "www.shop.example.com"]);
    let (form, build, env) = app(&plan, "aStore00000000000001");
    assert_eq!(form.source, "git");
    assert_eq!(form.git_url, "https://github.com/acme/storefront");
    assert_eq!(form.git_branch, "main");
    assert_eq!(form.port, "3000");
    assert_eq!(form.domain, "shop.example.com");
    assert_eq!(form.domains, "www.shop.example.com");
    assert_eq!(build, (String::new(), String::new()));
    // ${{project.X}} and ${{environment.X}} resolve as Dokploy does; a
    // reference to nothing is left for the Admin to set.
    assert_eq!(
        env,
        [
            ("STRIPE_KEY".to_string(), "sk_live_from_project".to_string()),
            ("LOG_LEVEL".into(), "info".into()),
            ("GREETING".into(), "hello world".into()),
        ]
    );
    assert_eq!(store.vars, 3);
    // A URL to a Dokploy database follows the database it becomes.
    let Make::App { links, .. } = &store.make else {
        unreachable!()
    };
    assert_eq!(
        links,
        &[(
            "DATABASE_URL".to_string(),
            "dShopDb000000000001".to_string()
        )]
    );
    let n = notes(&plan, "aStore00000000000001");
    for said in [
        "traefik.me",
        "Nixpacks",
        "SESSION_SECRET",
        "lower.case",
        "NPM_TOKEN",
        "DATABASE_URL now points at shop-db",
    ] {
        assert!(n.contains(said), "storefront notes name {said}: {n}");
    }

    // Self-hosted GitLab with a Dockerfile in a sub folder: Dokploy builds
    // in the Dockerfile's folder, and so does Roolify. A domain with a path
    // is a route; what Roolify does not run is named, not copied.
    let (form, build, env) = app(&plan, "aApi0000000000000002");
    assert_eq!(form.git_url, "https://gitlab.acme.dev/acme/platform/api");
    assert_eq!(form.git_branch, "release");
    assert_eq!(form.port, "8080");
    assert_eq!(form.domain, "");
    assert_eq!(form.domains, "api.example.com/v1");
    assert_eq!(build, ("backend/docker".into(), "Dockerfile.prod".into()));
    assert_eq!(env.len(), 2);
    let n = notes(&plan, "aApi0000000000000002");
    for said in [
        "/data/uploads",
        "2 replicas",
        "labelsSwarm",
        "modeSwarm",
        "basic auth",
        "redirect",
        "ratelimit@file",
        "runtime",
    ] {
        assert!(n.contains(said), "api notes name {said}: {n}");
    }

    // A Docker image keeps its tag and its container port; the registry
    // login and the command stay behind.
    let whoami = item(&plan, "aWhoami000000000003");
    assert_eq!(whoami.environment, "staging");
    assert_eq!(whoami.what, "Image ghcr.io/acme/whoami:v1.11.0");
    let (form, _, env) = app(&plan, "aWhoami000000000003");
    assert_eq!(form.source, "image");
    assert_eq!(form.image, "ghcr.io/acme/whoami:v1.11.0");
    assert_eq!(form.port, "8000");
    assert_eq!(env, [("WHOAMI_NAME".to_string(), "staging".to_string())]);
    let n = notes(&plan, "aWhoami000000000003");
    assert!(n.contains("Registries"), "{n}");
    assert!(n.contains("/whoami --port 8000"), "{n}");

    // Plain Git over SSH, no domain and no port: a worker, with its key
    // left to the Admin.
    let (form, _, _) = app(&plan, "aWorker0000000000005");
    assert_eq!(form.git_url, "git@git.acme.dev:tools/worker.git");
    assert_eq!(form.port, "");
    assert_eq!(form.role, "worker");
    assert!(notes(&plan, "aWorker0000000000005").contains("SSH key"));
    assert_eq!(
        item(&plan, "aWorker0000000000005").project,
        "internal-tools"
    );

    // Bitbucket and Gitea, whose build packs Roolify replaces.
    let (form, _, _) = app(&plan, "aDocs00000000000006");
    assert_eq!(form.git_url, "https://bitbucket.org/acme-team/docs-site");
    assert_eq!(form.port, "5000");
    assert!(notes(&plan, "aDocs00000000000006").contains("Heroku buildpacks"));
    let (form, build, _) = app(&plan, "aWiki00000000000007");
    assert_eq!(form.git_url, "https://gitea.acme.dev/tools/wiki");
    assert_eq!(form.git_branch, "trunk");
    assert_eq!(build, ("site".into(), String::new()));
    assert!(notes(&plan, "aWiki00000000000007").contains("acme-dns"));

    // An upload has no source to build from.
    assert!(skipped(&plan, "uploader").contains("upload"));
}

#[tokio::test]
async fn dokploy_databases_and_compose_map_to_the_same_engine_and_file() {
    let base = fake_dokploy().await;
    let plan = read_plan(&base).await;

    for (key, kind, image) in [
        ("dShopDb000000000001", "postgres", "postgres:16-alpine"),
        ("dCache0000000000002", "redis", "redis:7.2"),
        ("dLegacy000000000003", "mysql", "mysql:8.0"),
        ("dMaria0000000000004", "mariadb", "mariadb:11.4"),
    ] {
        match &item(&plan, key).make {
            Make::Database { kind: k, image: i } => {
                assert_eq!((*k, i.as_str()), (kind, image), "{key}");
            }
            _ => panic!("{key} is not a database"),
        }
        assert!(
            notes(&plan, key).contains("dump"),
            "{key}: data stays behind"
        );
    }
    assert!(notes(&plan, "dShopDb000000000001").contains("5433"));
    assert!(skipped(&plan, "events").contains("Image"));
    assert!(skipped(&plan, "edge").contains("libSQL"));

    // A Compose file typed into Dokploy comes over with its variables.
    let metabase = item(&plan, "cMetabase00000000001");
    assert_eq!(metabase.environment, "staging");
    assert_eq!(metabase.domains, ["bi.example.com"]);
    match &metabase.make {
        Make::Compose { yaml, env } => {
            assert!(yaml.contains("metabase/metabase:v0.52.4"));
            assert_eq!(
                env,
                &[("MB_DB_PASS".to_string(), "metabase-db-pass".to_string())]
            );
        }
        _ => panic!("metabase is not a Compose item"),
    }
    let n = notes(&plan, "cMetabase00000000001");
    for said in ["MB_SITE", "traefik", "bi.example.com"] {
        assert!(n.contains(said), "metabase notes name {said}: {n}");
    }
    // A Compose file in Git, or a Swarm stack, stays.
    assert!(skipped(&plan, "monitoring").contains("stack/compose.yaml"));
    assert!(skipped(&plan, "swarm-stack").contains("Swarm"));

    // Every service is accounted for, once.
    assert_eq!(plan.items.len() + plan.skipped.len(), 16);
}

#[tokio::test]
async fn dokploy_secrets_never_reach_what_the_page_shows() {
    let base = fake_dokploy().await;
    let plan = read_plan(&base).await;
    let shown = serde_json::to_string(&(&plan.items, &plan.skipped)).unwrap();
    for secret in [
        KEY,
        "s3cret-store",
        "sk_live_from_project",
        "npm_build_only",
        "registry-pass-xyz",
        "basic-auth-pass",
        "redis-pass-123",
        "mysql-root-1",
        "metabase-db-pass",
    ] {
        assert!(!shown.contains(secret), "the preview hides {secret}");
    }
}

#[tokio::test]
async fn a_refused_key_or_a_bad_url_says_so() {
    let base = fake_dokploy().await;
    let url = dokploy::base_url(&base).unwrap();
    let Err(why) = dokploy::read(url.clone(), "wrong-key").await else {
        panic!("a wrong key reads nothing");
    };
    assert!(why.contains("refused the API key"), "{why}");
    assert!(!why.contains("wrong-key"));
    let Err(why) = dokploy::read(url, "  ").await else {
        panic!("an empty key reads nothing");
    };
    assert!(why.contains("API key"), "{why}");

    for bad in [
        "ftp://dokploy.example.com",
        "https://user:pw@dokploy.example.com",
        "https://dokploy.example.com/?x=1",
    ] {
        assert!(dokploy::base_url(bad).is_err(), "{bad}");
    }
    assert_eq!(
        dokploy::base_url("https://dokploy.example.com/panel/api")
            .unwrap()
            .as_str(),
        "https://dokploy.example.com/panel/api/"
    );
}
