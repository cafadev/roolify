//! Import from Dokku: the reader against recorded command output.
//!
//! The files in `tests/fixtures/import/dokku/` are what each command
//! prints under `dokku --quiet`, laid out the way dokku/dokku 0.38.34
//! (commit 378939f) prints reports (`plugins/common/common.go`
//! `ReportSingleApp`) and dokku-datastore v0.14.0 (the backend of
//! dokku-postgres 2.7.0 and its siblings) prints `:list` and `:info`. The
//! values are made up.

use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    import::{dokku, Make},
    models::{
        _entities::{apps, env_vars},
        servers::{self, NewServer},
        users::{Model, RegisterParams, Role},
    },
    secrets::SecretKey,
    servers::{safe_arg, Connector, Shell},
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serial_test::serial;

use super::{
    fakes::{fake_connector::FakeConnector, fake_shell::FakeShell},
    support::{config, signed_in},
};

macro_rules! fixture {
    ($($name:tt)+) => {
        include_str!(concat!("../fixtures/import/dokku/", $($name)+))
    };
}

/// A Dokku with the apps api, blog and docs (and one name no shell gets),
/// a postgres and a redis service, and no mysql, mariadb or mongo plugin.
fn dokku_server() -> FakeShell {
    let s = FakeShell::default();
    answer_dokku(&s);
    s
}

fn answer_dokku(s: &FakeShell) {
    s.answer("dokku --quiet apps:list", 0, fixture!("apps-list.txt"));
    macro_rules! app {
        ($app:literal) => {
            s.answer(
                concat!("dokku --quiet apps:report ", $app),
                0,
                fixture!($app, "-apps-report.txt"),
            )
            .answer(
                concat!("dokku --quiet config:export --format json ", $app),
                0,
                fixture!($app, "-config.json"),
            );
            for (cmd, text) in [
                ("domains", fixture!($app, "-domains-report.txt")),
                ("ports", fixture!($app, "-ports-report.txt")),
                ("git", fixture!($app, "-git-report.txt")),
                ("builder", fixture!($app, "-builder-report.txt")),
                ("ps", fixture!($app, "-ps-report.txt")),
                ("storage", fixture!($app, "-storage-report.txt")),
            ] {
                s.answer(&format!("dokku --quiet {cmd}:report {}", $app), 0, text);
            }
        };
    }
    app!("api");
    app!("blog");
    app!("docs");
    s.answer(
        "dokku --quiet postgres:list",
        0,
        fixture!("postgres-list.txt"),
    )
    .answer(
        "dokku --quiet postgres:info blogdb",
        0,
        fixture!("postgres-info-blogdb.txt"),
    )
    .answer("dokku --quiet redis:list", 0, fixture!("redis-list.txt"))
    .answer(
        "dokku --quiet redis:info cache",
        0,
        fixture!("redis-info-cache.txt"),
    );
}

fn app<'a>(plan: &'a roolify::import::Plan, key: &str) -> &'a roolify::import::Item {
    plan.items
        .iter()
        .find(|i| i.key == key)
        .unwrap_or_else(|| panic!("no item {key}"))
}

#[tokio::test]
async fn a_dokku_server_becomes_apps_and_databases() {
    let shell = dokku_server();
    let inv = dokku::read(&shell, "dokku.example.net").await.unwrap();
    let plan = dokku::plan(inv);

    let keys: Vec<&str> = plan.items.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(
        keys,
        ["api", "blog", "docs", "postgres:blogdb", "redis:cache"]
    );
    assert_eq!(plan.host, "dokku.example.net");
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "evil$(reboot)");
    // The name never reached a command line.
    assert!(shell.calls().iter().all(|c| !c.contains("evil")));
    assert!(shell.calls().iter().all(|c| c.split(' ').all(safe_arg)));

    // Synced from Git: a Git App on the deploy branch, built from its
    // build dir, with the plugin-injected URLs as links.
    let blog = app(&plan, "blog");
    assert_eq!(blog.slug, "blog");
    assert_eq!(blog.project, "dokku");
    let Make::App {
        form,
        build,
        env,
        links,
    } = &blog.make
    else {
        panic!("blog is not an App")
    };
    assert_eq!(form.source, "git");
    assert_eq!(form.git_url, "https://github.com/acme/blog.git");
    assert_eq!(form.git_branch, "main");
    assert_eq!(form.port, "5000");
    assert_eq!(form.domain, "blog.example.com");
    assert_eq!(form.domains, "www.blog.example.com");
    assert_eq!(build, &("web".to_string(), String::new()));
    assert_eq!(
        env,
        &[("SECRET_KEY_BASE".to_string(), "s3cr3t-value".to_string())]
    );
    assert_eq!(
        links,
        &[
            ("DATABASE_URL".to_string(), "postgres:blogdb".to_string()),
            ("REDIS_URL".to_string(), "redis:cache".to_string()),
        ]
    );
    assert_eq!(blog.vars, 1);
    let notes = blog.notes.join("\n");
    assert!(notes.contains("/app/uploads"), "{notes}");
    assert!(notes.contains("worker"), "{notes}");
    assert!(notes.contains("5f3c2a9"), "{notes}");

    // Pushed with git push: only the built image is left, on that server.
    let api = app(&plan, "api");
    let Make::App { form, env, .. } = &api.make else {
        panic!("api is not an App")
    };
    assert_eq!(form.source, "image");
    assert_eq!(form.image, "dokku/api:latest");
    assert_eq!(form.command, "node server.js");
    assert_eq!(form.port, "5000");
    assert_eq!(form.domain, "api.example.org");
    assert_eq!(form.domains, "api.dokku.example.net");
    let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["NODE_ENV", "OLD_SEARCH_URL"]);
    let notes = api.notes.join("\n");
    assert!(notes.contains("dokku.example.net"), "{notes}");
    assert!(notes.contains("lower_key"), "{notes}");
    assert!(notes.contains("OLD_SEARCH_URL"), "{notes}");
    assert!(notes.contains("2 web"), "{notes}");

    // Deployed from an image: that image.
    let docs = app(&plan, "docs");
    let Make::App { form, env, .. } = &docs.make else {
        panic!("docs is not an App")
    };
    assert_eq!(form.image, "ghcr.io/acme/docs:1.4");
    assert_eq!(form.port, "8080");
    assert!(form.domain.is_empty());
    assert!(env.is_empty());
    assert!(docs.notes.join("\n").contains("tcp:9000:9000"));

    let db = app(&plan, "postgres:blogdb");
    assert_eq!(db.slug, "blogdb");
    let Make::Database { kind, image } = &db.make else {
        panic!("blogdb is not a database")
    };
    assert_eq!((*kind, image.as_str()), ("postgres", "postgres:17.2"));
    let Make::Database { kind, image } = &app(&plan, "redis:cache").make else {
        panic!("cache is not a database")
    };
    assert_eq!((*kind, image.as_str()), ("redis", "redis:7.4.1"));
}

#[tokio::test]
async fn a_server_without_dokku_is_refused() {
    let shell = FakeShell::default();
    shell.answer("dokku --quiet apps:list", 127, "");
    let Err(why) = dokku::read(&shell, "web-1").await else {
        panic!("read a server without dokku")
    };
    assert!(why.contains("Dokku is not installed on web-1"), "{why}");
    assert_eq!(shell.calls().len(), 1);
}

#[tokio::test]
async fn a_failing_app_is_skipped_not_fatal() {
    let shell = dokku_server();
    shell.answer("dokku --quiet config:export --format json docs", 1, "");
    let plan = dokku::plan(dokku::read(&shell, "h").await.unwrap());
    assert!(plan.items.iter().all(|i| i.key != "docs"));
    assert!(plan.skipped.iter().any(|s| s.name == "docs"));
}

#[test]
fn reports_read_as_keys_and_values() {
    let r = dokku::parse_report(
        "=====> blog ports information\n       Ports map:                     http:80:5000 https:443:5000\n       Ports map detected:            \n",
    );
    assert_eq!(
        r.get("ports map").map(String::as_str),
        Some("http:80:5000 https:443:5000")
    );
    assert_eq!(r.get("ports map detected").map(String::as_str), Some(""));
    assert_eq!(r.len(), 2);
}

#[test]
fn only_plain_words_reach_a_shell() {
    for ok in [
        "dokku",
        "--quiet",
        "apps:report",
        "my-app.v2",
        "postgres:info",
    ] {
        assert!(safe_arg(ok), "{ok}");
    }
    for bad in [
        "", "a b", "x;y", "$(id)", "`id`", "-x", "a'b", "a\nb", "a|b", "a&b",
    ] {
        assert!(!safe_arg(bad), "{bad:?}");
    }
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
async fn a_dokku_server_is_previewed_then_the_picked_ones_made() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let connector = FakeConnector::default();
        ctx.shared_store
            .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
        let key: SecretKey = ctx.shared_store.get().unwrap();
        let s = servers::create(
            &ctx.db,
            &key,
            &NewServer {
                name: "old-dokku".into(),
                host: "203.0.113.20".into(),
                port: 22,
                user: "root".into(),
            },
            "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
            "ssh-ed25519 AAAA roolify",
        )
        .await
        .unwrap();
        answer_dokku(&connector.shell(s.id));
        let t = signed_in(&mut server, &ctx).await;

        let hub = server.get("/settings/import").await.text();
        assert!(hub.contains("href=\"/settings/import/dokku\" data-drawer"));
        let form = server.get("/settings/import/dokku").await.text();
        assert!(form.contains("action=\"/settings/import/dokku\""));
        assert!(form.contains(&format!("value=\"{}\"", s.id)), "{form}");
        assert!(form.contains("old-dokku"));

        let res = server
            .post("/settings/import/dokku")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("server", s.id.to_string().as_str()),
            ])
            .await;
        res.assert_status_see_other();
        let preview_url = res.header("location").to_str().unwrap().to_string();
        assert!(preview_url.starts_with("/settings/import/dokku/"));
        // Through the server's SSH connection, with the sealed key.
        assert!(connector.calls().contains(&format!(
            "connect {} -----BEGIN OPENSSH PRIVATE KEY-----",
            s.id
        )));

        let preview = server.get(&preview_url).await;
        preview.assert_status_ok();
        let html = preview.text();
        for shown in [
            "203.0.113.20",
            "https://github.com/acme/blog.git",
            "dokku/api:latest",
            "ghcr.io/acme/docs:1.4",
            "postgres:17.2",
            "blogdb",
            "/app/uploads",
            "reboot",
        ] {
            assert!(html.contains(shown), "{shown} missing");
        }
        assert!(!html.contains("s3cr3t-value"), "a value reached the page");

        let before = apps::Entity::find().count(&ctx.db).await.unwrap();
        let done = server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "blog"),
                ("pick", "postgres:blogdb"),
            ])
            .await;
        done.assert_status_ok();
        assert!(!done.text().contains("s3cr3t-value"));
        assert_eq!(
            apps::Entity::find().count(&ctx.db).await.unwrap(),
            before + 2
        );

        let blog = apps::Entity::find()
            .filter(apps::Column::Slug.eq("blog"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            blog.git_url.as_deref(),
            Some("https://github.com/acme/blog.git")
        );
        assert_eq!(blog.git_branch.as_deref(), Some("main"));
        assert_eq!(blog.port, 5000);
        assert_eq!(blog.domain.as_deref(), Some("blog.example.com"));
        assert_eq!(blog.build_dir.as_deref(), Some("web"));
        let v = vars(&ctx, blog.id).await;
        let names: Vec<&str> = v.iter().map(|(k, _)| k.as_str()).collect();
        // REDIS_URL's database was not picked: it stays empty, not stale.
        assert_eq!(names, ["DATABASE_URL", "SECRET_KEY_BASE"]);
        assert!(!v[0].1.contains("dokku-postgres-blogdb"), "{}", v[0].1);
        assert!(v[0].1.starts_with("postgres"), "{}", v[0].1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_panel_host_without_dokku_comes_back_to_the_form() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let shell = FakeShell::default();
        shell.answer("dokku --quiet apps:list", 127, "");
        ctx.shared_store
            .insert::<Arc<dyn Shell>>(Arc::new(shell.clone()));
        let t = signed_in(&mut server, &ctx).await;
        let res = server
            .post("/settings/import/dokku")
            .form(&[("authenticity_token", t.as_str()), ("server", "")])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(
            res.text().contains("Dokku is not installed on this server"),
            "{}",
            res.text()
        );
        assert_eq!(shell.calls(), ["dokku --quiet apps:list"]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_admins_import_from_dokku() {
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
                server.get("/settings/import/dokku").await.status_code(),
                403
            );
            assert_eq!(
                server.post("/settings/import/dokku").await.status_code(),
                403
            );
        })
        .await;
    }
}
