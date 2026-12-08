//! Import from Dokku: the reader against recorded command output.
//!
//! The files in `tests/fixtures/import/dokku/` are what each command
//! prints under `dokku --quiet`, laid out the way dokku/dokku 0.38.34
//! (commit 378939f) prints reports (`plugins/common/common.go`
//! `ReportSingleApp`) and dokku-datastore v0.14.0 (the backend of
//! dokku-postgres 2.7.0 and its siblings) prints `:list` and `:info`. The
//! values are made up.

use roolify::{
    import::{dokku, Make},
    servers::safe_arg,
};

use super::fakes::fake_shell::FakeShell;

macro_rules! fixture {
    ($($name:tt)+) => {
        include_str!(concat!("../fixtures/import/dokku/", $($name)+))
    };
}

/// A Dokku with the apps api, blog and docs (and one name no shell gets),
/// a postgres and a redis service, and no mysql, mariadb or mongo plugin.
fn dokku_server() -> FakeShell {
    let s = FakeShell::default();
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
    s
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
