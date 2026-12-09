//! Settings > Import > Repository files, with a fake builder whose clone
//! holds the fixtures in `tests/fixtures/import/`.

use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    builder::Builder,
    models::_entities::{apps, env_vars},
    secrets::SecretKey,
    settings::Settings,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serial_test::serial;

use super::{
    fakes::fake_builder::FakeBuilder,
    support::{config, signed_in},
};

const URL: &str = "https://github.com/acme/shop.git";

fn fake(ctx: &loco_rs::app::AppContext) -> FakeBuilder {
    let b = FakeBuilder::default();
    ctx.shared_store
        .insert::<Arc<dyn Builder>>(Arc::new(b.clone()));
    b
}

async fn app(ctx: &loco_rs::app::AppContext, slug: &str) -> apps::Model {
    apps::Entity::find()
        .filter(apps::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{slug} was not made"))
}

async fn var(ctx: &loco_rs::app::AppContext, app_id: i64, k: &str) -> Option<String> {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .filter(env_vars::Column::Key.eq(k))
        .one(&ctx.db)
        .await
        .unwrap()
        .map(|v| key.open(&v.value_sealed).unwrap())
}

/// No clone is left behind in the builds directory.
fn no_clones(ctx: &loco_rs::app::AppContext) {
    let builds = ctx
        .shared_store
        .get::<Settings>()
        .unwrap()
        .data_dir
        .join("builds");
    let left: Vec<_> = std::fs::read_dir(&builds)
        .map(|d| d.filter_map(Result::ok).map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        !left
            .iter()
            .any(|n| n.to_string_lossy().starts_with("import-")),
        "{left:?}"
    );
}

#[tokio::test]
#[serial]
async fn heroku_files_become_an_app_with_components_and_linked_databases() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let builder = fake(&ctx);
        builder.serve_files(&[
            (
                "app.json",
                include_str!("../fixtures/import/heroku/app.json"),
            ),
            (
                "Procfile",
                include_str!("../fixtures/import/heroku/Procfile"),
            ),
        ]);
        let t = signed_in(&mut server, &ctx).await;

        let hub = server.get("/settings/import").await.text();
        assert!(hub.contains("href=\"/settings/import/repo\" data-drawer"));
        let form = server.get("/settings/import/repo").await.text();
        assert!(form.contains("action=\"/settings/import/repo\""), "{form}");

        let res = server
            .post("/settings/import/repo")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", URL),
                ("branch", ""),
            ])
            .await;
        res.assert_status_see_other();
        let preview_url = res.header("location").to_str().unwrap().to_string();
        assert!(preview_url.starts_with("/settings/import/repo/"));
        assert_eq!(builder.calls(), [format!("clone {URL} main - key=false")]);
        no_clones(&ctx);

        let html = server.get(&preview_url).await.text();
        for shown in [
            "small-sharp-tool",
            "Set STRIPE_API_KEY before deploying.",
            "openredis",
            "postgres:16-alpine",
            "./release-tasks.sh",
        ] {
            assert!(html.contains(shown), "preview shows {shown}");
        }
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);

        server
            .post(&preview_url)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "heroku:addon:1"),
                ("pick", "heroku:addon:2"),
                ("pick", "heroku:web"),
                ("pick", "heroku:release"),
                ("pick", "heroku:worker"),
            ])
            .await
            .assert_status_ok();

        let web = app(&ctx, "small-sharp-tool").await;
        assert_eq!(web.git_url.as_deref(), Some(URL));
        assert_eq!(web.git_branch.as_deref(), Some("main"));
        assert_eq!(web.port, 8080);
        assert_eq!(
            web.command.as_deref(),
            Some("bundle exec rails server -p $PORT")
        );
        assert_eq!(var(&ctx, web.id, "PORT").await.as_deref(), Some("8080"));
        let secret = var(&ctx, web.id, "SECRET_TOKEN").await.unwrap();
        assert_eq!(secret.len(), 64);
        assert!(var(&ctx, web.id, "DATABASE_URL")
            .await
            .unwrap()
            .starts_with("postgres://"));
        assert!(var(&ctx, web.id, "CACHE_URL")
            .await
            .unwrap()
            .starts_with("redis://"));

        let worker = app(&ctx, "small-sharp-tool-worker").await;
        assert_eq!(worker.group_id, web.group_id);
        assert_eq!(worker.role, "worker");
        assert_eq!(worker.image_from, Some(web.id));
        assert_eq!(var(&ctx, worker.id, "SECRET_TOKEN").await, Some(secret));
        let release = app(&ctx, "small-sharp-tool-release").await;
        assert_eq!(
            (release.role.as_str(), release.image_from),
            ("job", Some(web.id))
        );

        assert_eq!(
            app(&ctx, "small-sharp-tool-postgres").await.image,
            "postgres:16-alpine"
        );
        assert_eq!(app(&ctx, "small-sharp-tool-redis").await.kind, "redis");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_repository_that_cannot_be_read_is_refused_on_the_form() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let builder = fake(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let post = |url: &'static str, branch: &'static str| {
            server.post("/settings/import/repo").form(&[
                ("authenticity_token", t.as_str()),
                ("url", url),
                ("branch", branch),
            ])
        };

        // SSH without a deploy key Roolify holds: no clone at all.
        let res = post("git@github.com:acme/private.git", "main").await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Roolify holds no deploy key"));
        // A branch git would read as an option.
        let res = post(URL, "--upload-pack=x").await;
        assert_eq!(res.status_code(), 422);
        // Neither reached git.
        assert!(builder.calls().is_empty());

        // Nothing to read.
        let res = post(URL, "main").await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("main has none of app.json"));

        builder.fail_clone("fatal: repository not found");
        let res = post(URL, "main").await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("repository not found"));
        no_clones(&ctx);
    })
    .await;
}
