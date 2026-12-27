//! Environments: a project's Apps split into production, staging and
//! others, with variables shared by every App in one, and Apps cloned
//! from one into another.
use super::fakes::alone::{place_on, Alone};
use loco_rs::{app::AppContext, testing::prelude::*};
use std::sync::Arc;

use roolify::{
    app::App,
    engine::Engine,
    models::{
        _entities::{
            app_groups, app_volumes, apps, deployments, env_vars, environment_env_vars,
            group_env_vars,
        },
        environments,
        projects::DEFAULT_ID,
    },
    proxy::Proxy,
    secrets::SecretKey,
    settings::Settings,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::{
    fakes::{fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

fn fakes(ctx: &AppContext) {
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(FakeEngine::default()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
}

async fn component(ctx: &AppContext, slug: &str) -> apps::Model {
    apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

async fn group_of(ctx: &AppContext, c: &apps::Model) -> app_groups::Model {
    app_groups::Entity::find_by_id(c.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

/// Move the App of `c` into `env`.
async fn put_in(ctx: &AppContext, c: &apps::Model, env: &environments::Model) {
    let mut g: app_groups::ActiveModel = group_of(ctx, c).await.into();
    g.environment_id = Set(Some(env.id));
    g.update(&ctx.db).await.unwrap();
}

async fn add_env(server: &axum_test::TestServer, t: &str, name: &str) -> axum_test::TestResponse {
    server
        .post("/projects/default/environments")
        .form(&[("authenticity_token", t), ("name", name)])
        .await
}

async fn staging(ctx: &AppContext) -> environments::Model {
    environments::find(&ctx.db, DEFAULT_ID, "staging")
        .await
        .unwrap()
        .unwrap()
}

fn seal(ctx: &AppContext, v: &str) -> Vec<u8> {
    ctx.shared_store.get::<SecretKey>().unwrap().seal(v)
}

fn open(ctx: &AppContext, sealed: &[u8]) -> String {
    ctx.shared_store
        .get::<SecretKey>()
        .unwrap()
        .open(sealed)
        .unwrap()
}

#[tokio::test]
#[serial]
async fn every_app_lands_in_production_and_one_environment_looks_like_before() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        let shop = component(&ctx, "shop").await;
        let env = environments::default_for(&ctx.db, DEFAULT_ID)
            .await
            .unwrap();
        assert_eq!(env.name, "production");
        assert_eq!(group_of(&ctx, &shop).await.environment_id, Some(env.id));
        let html = server.get("/projects/default").await.text();
        assert!(html.contains(">shop<"));
        assert!(!html.contains("aria-label=\"Environment\""));
        assert!(!html.contains("production"));
        let page = server.get("/groups/shop").await.text();
        assert!(!page.contains("Clone into another environment"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_new_project_starts_with_production() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/projects")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "Shop"),
                ("slug", "shop"),
            ])
            .await
            .assert_status_see_other();
        let p = roolify::models::projects::Model::find_by_slug(&ctx.db, "shop")
            .await
            .unwrap()
            .unwrap();
        let envs = environments::for_project(&ctx.db, p.id).await.unwrap();
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].name, "production");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_project_page_switches_between_environments() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        component(&ctx, "shop").await;
        let res = add_env(&server, &t, "staging").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects/default?env=staging");
        let empty = server.get("/projects/default?env=staging").await.text();
        assert!(empty.contains("No apps in staging yet."), "{empty}");
        let cart = component(&ctx, "cart").await;
        put_in(&ctx, &cart, &staging(&ctx).await).await;

        // The sidebar lists every App; the page lists the environment's.
        let main = |h: String| h.split("<main").nth(1).unwrap().to_string();
        let prod = main(server.get("/projects/default").await.text());
        assert!(prod.contains("aria-label=\"Environment\""));
        assert!(prod.contains("href=\"?env=staging\""));
        assert!(prod.contains(">shop<") && !prod.contains(">cart<"));

        let stage = main(server.get("/projects/default?env=staging").await.text());
        assert!(stage.contains(">cart<") && !stage.contains(">shop<"));
        // New apps from the staging view land in staging.
        assert!(stage.contains("/projects/default/apps/new?env=staging"));
        assert!(stage.contains("hx-get=\"/projects/default/tiles?env=staging\""));
        let tiles = server
            .get("/projects/default/tiles?env=staging")
            .await
            .text();
        assert!(tiles.contains(">cart<") && !tiles.contains(">shop<"));

        server
            .get("/projects/default?env=nope")
            .await
            .assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_new_app_lands_in_the_environment_it_was_made_from() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let form = server
            .get("/projects/default/apps/new?env=staging")
            .await
            .text();
        assert!(form.contains("name=\"environment\" value=\"staging\""));
        server
            .post("/groups")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "cart"),
                ("project_id", "1"),
                ("environment", "staging"),
            ])
            .await
            .assert_status_see_other();
        let cart = roolify::models::groups::find_by_slug(&ctx.db, "cart")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cart.environment_id, Some(staging(&ctx).await.id));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn services_and_databases_land_in_the_environment_of_their_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        server
            .post("/groups")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "cart"),
                ("project_id", "1"),
                ("environment", "staging"),
            ])
            .await
            .assert_status_see_other();
        // The catalog opened from an App carries it into every link.
        let catalog = server
            .get("/projects/default/services/new?app=cart")
            .await
            .text();
        assert!(catalog.contains("href=\"/projects/default/services/new/n8n?app=cart\""));
        assert!(
            catalog.contains("href=\"/projects/default/databases/new?kind=postgres&amp;app=cart\"")
        );
        let form = server
            .get("/projects/default/databases/new?kind=postgres&app=cart")
            .await
            .text();
        assert!(form.contains("<option value=\"cart\" selected>"), "{form}");
        server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("group", "cart"),
                ("slug", "db"),
                ("kind", "postgres"),
                ("project_id", "1"),
            ])
            .await
            .assert_status_see_other();
        let db = apps::Model::find_by_slug(&ctx.db, "cart-db")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            group_of(&ctx, &db).await.environment_id,
            Some(staging(&ctx).await.id)
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn environment_names_follow_the_app_rules_and_are_unique() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let bad = add_env(&server, &t, "Staging!").await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("lowercase letters"));
        let dup = add_env(&server, &t, "production").await;
        assert_eq!(dup.status_code(), 422);
        assert!(dup
            .text()
            .contains("production already exists in this project."));
        assert_eq!(
            environments::for_project(&ctx.db, DEFAULT_ID)
                .await
                .unwrap()
                .len(),
            1
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn environment_variables_are_sealed_and_flag_apps_to_redeploy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = component(&ctx, "shop").await;
        component(&ctx, "fresh").await;
        deployments::ActiveModel {
            app_id: Set(shop.id),
            status: Set("succeeded".into()),
            image: Set("img:1".into()),
            created_at: Set((chrono::Utc::now() - chrono::Duration::minutes(5)).into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let before = server.get("/projects/default").await.text();
        assert!(!before.contains("Redeploy to apply"));

        server
            .post("/projects/default/environments/production/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "API_HOST"),
                ("value", "api.internal.example"),
            ])
            .await
            .assert_status_ok();
        let rows = environment_env_vars::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!String::from_utf8_lossy(&rows[0].value_sealed).contains("api.internal"));
        assert_eq!(open(&ctx, &rows[0].value_sealed), "api.internal.example");
        let page = server
            .get("/projects/default/environments/production")
            .await
            .text();
        assert!(page.contains("API_HOST") && !page.contains("api.internal.example"));

        // shop ran before the change; fresh never deployed and reads the
        // new value on its first deploy.
        let after = server.get("/projects/default").await.text();
        assert_eq!(after.matches("Redeploy to apply").count(), 1, "{after}");
        assert!(server
            .get("/groups/shop")
            .await
            .text()
            .contains("Deploy all to apply them"));
        assert!(!server
            .get("/groups/fresh")
            .await
            .text()
            .contains("Deploy all to apply them"));

        server
            .delete("/projects/default/environments/production/env/API_HOST")
            .add_header("X-CSRF-Token", &t)
            .await
            .assert_status_ok();
        assert!(environment_env_vars::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_gets_new_volumes_new_secrets_no_domain_and_an_sslip_address() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let mut settings = ctx.shared_store.get::<Settings>().unwrap();
        settings.public_ip = Some("203.0.113.7".parse().unwrap());
        ctx.shared_store.insert(settings);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();

        let web = component(&ctx, "shop").await;
        let mut w: apps::ActiveModel = web.clone().into();
        w.domain = Set(Some("shop.example.com".into()));
        let web = w.update(&ctx.db).await.unwrap();
        let db = apps::ActiveModel {
            slug: Set("shop-db".into()),
            name: Set(Some("db".into())),
            kind: Set("postgres".into()),
            image: Set("postgres:17-alpine".into()),
            port: Set(5432),
            group_id: Set(web.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set("shop-w".into()),
            name: Set(Some("w".into())),
            image: Set(String::new()),
            port: Set(0),
            role: Set("worker".into()),
            image_from: Set(Some(web.id)),
            group_id: Set(web.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        app_volumes::ActiveModel {
            app_id: Set(db.id),
            name: Set("data".into()),
            mount_path: Set("/var/lib/postgresql/data".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let pw = "0123456789abcdef0123456789abcdef";
        for (app, k, v) in [
            (db.id, "POSTGRES_PASSWORD", pw.to_string()),
            (
                web.id,
                "DATABASE_URL",
                format!("postgres://postgres:{pw}@shop-db:5432/x"),
            ),
            (web.id, "PUBLIC_URL", "https://shop.example.com".to_string()),
        ] {
            env_vars::ActiveModel {
                app_id: Set(app),
                key: Set(k.into()),
                value_sealed: Set(seal(&ctx, &v)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        for (k, v) in [
            ("SERVICE_PASSWORD_ADMIN", "old-generated-secret"),
            ("MODE", "live"),
        ] {
            group_env_vars::ActiveModel {
                group_id: Set(web.group_id.unwrap()),
                key: Set(k.into()),
                value_sealed: Set(seal(&ctx, v)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }

        let app_page = server.get("/groups/shop").await.text();
        assert!(app_page.contains("href=\"/groups/shop/clone\" data-drawer"));
        let page = server.get("/groups/shop/clone").await.text();
        assert!(page.contains("Clone into another environment"));
        assert!(page.contains("value=\"shop-staging\""));
        let res = server
            .post("/groups/shop/clone")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("environment", "staging"),
                ("slug", "shop-staging"),
            ])
            .await;
        res.assert_status_see_other();
        // The report lives with the copy, not in the URL.
        assert_eq!(res.header("location"), "/groups/shop-staging");

        let copy = roolify::models::groups::find_by_slug(&ctx.db, "shop-staging")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(copy.environment_id, Some(staging(&ctx).await.id));
        assert_eq!(copy.name, "shop (staging)");
        let parts = roolify::models::groups::components(&ctx.db, copy.id)
            .await
            .unwrap();
        let slugs: Vec<_> = parts.iter().map(|c| c.slug.as_str()).collect();
        assert_eq!(slugs, ["shop-staging-db", "shop-staging", "shop-staging-w"]);
        let by = |s: &str| parts.iter().find(|c| c.slug == s).unwrap().clone();
        let (cweb, cdb, cw) = (
            by("shop-staging"),
            by("shop-staging-db"),
            by("shop-staging-w"),
        );
        // No domain: the clone answers only on its sslip address.
        assert_eq!(cweb.domain, None);
        assert_eq!(
            roolify::controllers::projects::address(
                &cweb,
                &ctx.shared_store.get::<Settings>().unwrap(),
                None
            ),
            Some("http://shop-staging.203-0-113-7.sslip.io".into())
        );
        assert_eq!(cw.image_from, Some(cweb.id));
        // Same volume name, a different Docker volume.
        let vols = roolify::models::app_volumes::for_app(&ctx.db, cdb.id)
            .await
            .unwrap();
        assert_eq!(vols.len(), 1);
        assert_ne!(
            roolify::models::app_volumes::docker_name(&cdb.slug, &vols[0].name),
            roolify::models::app_volumes::docker_name(&db.slug, "data")
        );

        let var = |app: i64, k: &'static str| {
            let ctx = ctx.clone();
            async move {
                let r = env_vars::Entity::find()
                    .filter(env_vars::Column::AppId.eq(app))
                    .filter(env_vars::Column::Key.eq(k))
                    .one(&ctx.db)
                    .await
                    .unwrap()
                    .unwrap();
                open(&ctx, &r.value_sealed)
            }
        };
        let new_pw = var(cdb.id, "POSTGRES_PASSWORD").await;
        assert_ne!(new_pw, pw);
        assert_eq!(
            var(cweb.id, "DATABASE_URL").await,
            format!("postgres://postgres:{new_pw}@shop-staging-db:5432/x")
        );
        assert_eq!(
            var(cweb.id, "PUBLIC_URL").await,
            "http://shop-staging.203-0-113-7.sslip.io"
        );
        let shared: Vec<(String, String)> = group_env_vars::Entity::find()
            .filter(group_env_vars::Column::GroupId.eq(copy.id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.key.clone(), open(&ctx, &r.value_sealed)))
            .collect();
        assert!(shared.contains(&("MODE".into(), "live".into())));
        let admin = &shared
            .iter()
            .find(|(k, _)| k == "SERVICE_PASSWORD_ADMIN")
            .unwrap()
            .1;
        assert_ne!(admin, "old-generated-secret");

        // The original keeps everything.
        let orig = apps::Model::find_by_slug(&ctx.db, "shop")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(orig.domain.as_deref(), Some("shop.example.com"));
        assert_eq!(var(db.id, "POSTGRES_PASSWORD").await, pw);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_needs_another_environment_and_a_free_name() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        component(&ctx, "shop").await;
        component(&ctx, "taken").await;
        let clone = |env: &'static str, slug: &'static str| {
            server.post("/groups/shop/clone").form(&[
                ("authenticity_token", t.as_str()),
                ("environment", env),
                ("slug", slug),
            ])
        };
        let same = clone("production", "shop-two").await;
        assert_eq!(same.status_code(), 422);
        assert!(same.text().contains("shop is already in production."));
        let taken = clone("staging", "taken").await;
        assert_eq!(taken.status_code(), 422);
        assert!(taken.text().contains("taken is already taken."));
        let unknown = clone("nope", "shop-x").await;
        assert_eq!(unknown.status_code(), 422);
        assert_eq!(
            app_groups::Entity::find().all(&ctx.db).await.unwrap().len(),
            2
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_drops_what_reaches_outside_it_and_lists_what_it_kept() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        // No public IP: the copy has no address to give a URL variable.
        let mut settings = ctx.shared_store.get::<Settings>().unwrap();
        settings.public_ip = None;
        ctx.shared_store.insert(settings);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        // A one-click database that is an App of its own.
        let billing = apps::ActiveModel {
            slug: Set("billing-db".into()),
            kind: Set("postgres".into()),
            image: Set("postgres:17-alpine".into()),
            port: Set(5432),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let pw = "fedcba9876543210fedcba9876543210";
        env_vars::ActiveModel {
            app_id: Set(billing.id),
            key: Set("POSTGRES_PASSWORD".into()),
            value_sealed: Set(seal(&ctx, pw)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let web = component(&ctx, "shop").await;
        let mut w: apps::ActiveModel = web.clone().into();
        w.domain = Set(Some("shop.example.com".into()));
        let web = w.update(&ctx.db).await.unwrap();
        for (k, v) in [
            (
                "DATABASE_URL",
                format!("postgres://postgres:{pw}@billing-db:5432/b"),
            ),
            ("APP_URL", "https://shop.example.com".to_string()),
            ("SECRET_KEY_BASE", "a-signing-secret".to_string()),
        ] {
            group_env_vars::ActiveModel {
                group_id: Set(web.group_id.unwrap()),
                key: Set(k.into()),
                value_sealed: Set(seal(&ctx, &v)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        let res = server
            .post("/groups/shop/clone")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("environment", "staging"),
                ("slug", "shop-staging"),
            ])
            .await;
        res.assert_status_see_other();
        let to = res.header("location").to_str().unwrap().to_string();
        let copy = roolify::models::groups::find_by_slug(&ctx.db, "shop-staging")
            .await
            .unwrap()
            .unwrap();
        let keys: Vec<String> = group_env_vars::Entity::find()
            .filter(group_env_vars::Column::GroupId.eq(copy.id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.key)
            .collect();
        // Not copied, so staging's own value applies once set.
        assert_eq!(keys, ["SECRET_KEY_BASE"]);
        let page = server.get(&to).await.text();
        assert!(page.contains("Set these for the new environment"), "{page}");
        assert!(page.contains("DATABASE_URL") && page.contains("APP_URL"));
        assert!(page.contains("Copied unchanged") && page.contains("SECRET_KEY_BASE"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn moving_an_app_to_another_project_takes_its_components_and_environment() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/projects")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "Other"),
                ("slug", "other"),
            ])
            .await
            .assert_status_see_other();
        let other = roolify::models::projects::Model::find_by_slug(&ctx.db, "other")
            .await
            .unwrap()
            .unwrap();
        let shop = component(&ctx, "shop").await;
        apps::ActiveModel {
            slug: Set("shop-w".into()),
            name: Set(Some("w".into())),
            image: Set("img".into()),
            port: Set(0),
            role: Set("worker".into()),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let id = other.id.to_string();
        server
            .post("/apps/shop/project")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("project_id", id.as_str()),
            ])
            .await
            .assert_status_see_other();
        let g = group_of(&ctx, &shop).await;
        assert_eq!(g.project_id, other.id);
        let env = environments::default_for(&ctx.db, other.id).await.unwrap();
        assert_eq!(g.environment_id, Some(env.id));
        for c in roolify::models::groups::components(&ctx.db, g.id)
            .await
            .unwrap()
        {
            assert_eq!(c.project_id, other.id, "{}", c.slug);
        }
        assert!(server
            .get("/projects/other")
            .await
            .text()
            .contains(">shop<"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_change_in_the_same_second_as_a_deploy_still_asks_for_a_redeploy() {
    use chrono::SubsecRound;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = component(&ctx, "shop").await;
        deployments::ActiveModel {
            app_id: Set(shop.id),
            status: Set("succeeded".into()),
            image: Set("img:1".into()),
            created_at: Set(chrono::Utc::now().trunc_subsecs(0).into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        server
            .post("/projects/default/environments/production/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "K"),
                ("value", "v"),
            ])
            .await
            .assert_status_ok();
        let page = server.get("/projects/default").await.text();
        assert!(page.contains("Redeploy to apply"));
    })
    .await;
}

/// A fake engine the test can add containers to.
fn engine(ctx: &AppContext) -> FakeEngine {
    let e = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(e.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
    e
}

/// A container on Roolify's shared network answering to `aliases`.
fn on_network(e: &FakeEngine, name: &str, app: Option<&str>, aliases: &[&str]) {
    e.add(roolify::engine::ContainerSpec {
        name: name.into(),
        network: roolify::deploy::NETWORK.into(),
        aliases: aliases.iter().map(|a| (*a).to_string()).collect(),
        labels: app
            .map(|a| [("roolify.app".to_string(), a.to_string())].into())
            .unwrap_or_default(),
        ..Default::default()
    });
}

async fn shared_var(ctx: &AppContext, c: &apps::Model, k: &str, v: &str) {
    group_env_vars::ActiveModel {
        group_id: Set(c.group_id.unwrap()),
        key: Set(k.into()),
        value_sealed: Set(seal(ctx, v)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

async fn clone_shop(server: &axum_test::TestServer, t: &str) -> String {
    let res = server
        .post("/groups/shop/clone")
        .form(&[
            ("authenticity_token", t),
            ("environment", "staging"),
            ("slug", "shop-staging"),
        ])
        .await;
    res.assert_status_see_other();
    res.header("location").to_str().unwrap().to_string()
}

/// The copy's App variables, opened.
async fn copied(ctx: &AppContext) -> Vec<(String, String)> {
    let copy = roolify::models::groups::find_by_slug(&ctx.db, "shop-staging")
        .await
        .unwrap()
        .unwrap();
    let mut out: Vec<(String, String)> = group_env_vars::Entity::find()
        .filter(group_env_vars::Column::GroupId.eq(copy.id))
        .all(&ctx.db)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.key.clone(), open(ctx, &r.value_sealed)))
        .collect();
    out.sort();
    out
}

#[tokio::test]
#[serial]
async fn a_clone_drops_names_only_the_engine_or_compose_knows_and_outside_domains() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let e = engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        // A Compose App `billing` whose service `db` answers as billing-db.
        apps::ActiveModel {
            slug: Set("billing".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some("services:\n  db:\n    image: postgres\n".into())),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        // An App with a public domain.
        let api = component(&ctx, "api").await;
        let mut a: apps::ActiveModel = api.into();
        a.domain = Set(Some("api.shop.com".into()));
        a.update(&ctx.db).await.unwrap();
        // A container only Docker knows about.
        on_network(&e, "roolify-legacy-1", None, &["mystery-cache"]);
        let shop = component(&ctx, "shop").await;
        for (k, v) in [
            ("DATABASE_URL", "postgres://u:pw@billing-db:5432/b"),
            ("API_URL", "https://api.shop.com/v1"),
            ("REDIS_URL", "redis://mystery-cache:6379"),
            ("MODE", "live"),
        ] {
            shared_var(&ctx, &shop, k, v).await;
        }
        let to = clone_shop(&server, &t).await;
        assert_eq!(
            copied(&ctx).await,
            [("MODE".to_string(), "live".to_string())]
        );
        let page = server.get(&to).await.text();
        for k in ["DATABASE_URL", "API_URL", "REDIS_URL"] {
            assert!(page.contains(k), "{k}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_points_siblings_at_the_copys_compose_services() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let e = engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let shop = component(&ctx, "shop").await;
        apps::ActiveModel {
            slug: Set("shop-stack".into()),
            name: Set(Some("stack".into())),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(8080),
            compose: Set(Some("services:\n  db:\n    image: postgres\n".into())),
            compose_service: Set(Some("db".into())),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // The original's routed service, as Docker reports it.
        on_network(
            &e,
            "shop-stack-db-1",
            Some("shop-stack"),
            &["shop-stack-db", "db"],
        );
        shared_var(&ctx, &shop, "DB_HOST", "shop-stack-db").await;
        shared_var(&ctx, &shop, "DB_URL", "postgres://u:x@shop-stack-db:5432/a").await;
        clone_shop(&server, &t).await;
        assert_eq!(
            copied(&ctx).await,
            [
                ("DB_HOST".to_string(), "shop-staging-stack-db".to_string()),
                (
                    "DB_URL".to_string(),
                    "postgres://u:x@shop-staging-stack-db:5432/a".to_string()
                ),
            ]
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_is_refused_when_a_text_reaches_outside_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging").await.assert_status_see_other();
        apps::ActiveModel {
            slug: Set("billing".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some("services:\n  db:\n    image: postgres\n".into())),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set("shop".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some(
                "services:\n  web:\n    image: app\n    environment:\n      DATABASE_URL: postgres://u:pw@billing-db:5432/b\n"
                    .into(),
            )),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let res = server
            .post("/groups/shop/clone")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("environment", "staging"),
                ("slug", "shop-staging"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(
            res.text().contains("billing-db in the Compose file of shop"),
            "{}",
            res.text()
        );
        assert!(roolify::models::groups::find_by_slug(&ctx.db, "shop-staging")
            .await
            .unwrap()
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_rewrites_its_own_names_in_files_commands_and_compose() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let e = engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging").await.assert_status_see_other();
        let shop = component(&ctx, "shop").await;
        let mut s: apps::ActiveModel = shop.clone().into();
        s.command = Set(Some("wait-for shop-db:5432 -- serve".into()));
        let shop = s.update(&ctx.db).await.unwrap();
        apps::ActiveModel {
            slug: Set("shop-db".into()),
            name: Set(Some("db".into())),
            image: Set("postgres".into()),
            port: Set(5432),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set("shop-stack".into()),
            name: Set(Some("stack".into())),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(80),
            compose: Set(Some(
                "services:\n  cache:\n    image: redis\n    command: redis-server --replicaof shop-db 6379\n".into(),
            )),
            compose_service: Set(Some("cache".into())),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // The original's routed Compose service, with Compose's bare alias.
        on_network(&e, "shop-stack-cache-1", Some("shop-stack"), &["shop-stack-cache", "cache"]);
        roolify::models::_entities::component_files::ActiveModel {
            app_id: Set(shop.id),
            path: Set("/etc/app.yml".into()),
            content: Set("database:\n  host: shop-db\n".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        clone_shop(&server, &t).await;
        let web = apps::Model::find_by_slug(&ctx.db, "shop-staging").await.unwrap().unwrap();
        assert_eq!(web.command.as_deref(), Some("wait-for shop-staging-db:5432 -- serve"));
        let stack = apps::Model::find_by_slug(&ctx.db, "shop-staging-stack")
            .await
            .unwrap()
            .unwrap();
        assert!(stack
            .compose
            .unwrap()
            .contains("--replicaof shop-staging-db 6379"));
        let file = roolify::models::_entities::component_files::Entity::find()
            .filter(roolify::models::_entities::component_files::Column::AppId.eq(web.id))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(file.content, "database:\n  host: shop-staging-db\n");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn compose_apps_sharing_service_names_and_images_still_clone() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let e = engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging").await.assert_status_see_other();
        let compose = |extra: &str| {
            format!("services:\n  web:\n    image: postgres:16\n    depends_on: [db]\n{extra}  db:\n    image: postgres:16\n")
        };
        for slug in ["other", "shop"] {
            apps::ActiveModel {
                slug: Set(slug.into()),
                kind: Set("compose".into()),
                image: Set(String::new()),
                port: Set(80),
                compose: Set(Some(compose(""))),
                compose_service: Set(Some("web".into())),
                ..Default::default()
            }
            .insert_alone(&ctx.db)
            .await
            .unwrap();
            // Both public services answer as `web` on the shared network.
            on_network(&e, &format!("{slug}-web-1"), Some(slug), &[&format!("{slug}-web"), "web"]);
        }
        component(&ctx, "postgres").await;
        clone_shop(&server, &t).await;

        // An address field naming another App still refuses.
        let mut shop: apps::ActiveModel = apps::Model::find_by_slug(&ctx.db, "shop")
            .await
            .unwrap()
            .unwrap()
            .into();
        shop.compose = Set(Some(compose(
            "    environment:\n      DATABASE_URL: postgres://u:p@billing-db:5432/b\n",
        )));
        shop.update(&ctx.db).await.unwrap();
        on_network(&e, "billing-db-1", Some("billing"), &["billing-db"]);
        let res = server
            .post("/groups/shop/clone")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("environment", "staging"),
                ("slug", "shop-two"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("billing-db in the Compose file of shop"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_maps_container_names_and_drops_its_own_public_bare_service_name() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let e = engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let shop = component(&ctx, "shop").await;
        apps::ActiveModel {
            slug: Set("shop-stack".into()),
            name: Set(Some("stack".into())),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(80),
            compose: Set(Some("services:\n  cache:\n    image: redis\n".into())),
            compose_service: Set(Some("cache".into())),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        on_network(&e, "roolify-shop-3", Some("shop"), &["shop"]);
        // `cache` answers on the shared network for the original and the
        // copy alike.
        on_network(
            &e,
            "shop-stack-cache-1",
            Some("shop-stack"),
            &["shop-stack-cache", "cache"],
        );
        shared_var(&ctx, &shop, "DIRECT_URL", "http://roolify-shop-3:80").await;
        shared_var(&ctx, &shop, "CACHE_HOST", "cache").await;
        let to = clone_shop(&server, &t).await;
        assert_eq!(
            copied(&ctx).await,
            [(
                "DIRECT_URL".to_string(),
                "http://roolify-shop-staging-3:80".to_string()
            )]
        );
        assert_eq!(to, "/groups/shop-staging");
        let page = server.get(&to).await.text();
        assert!(page.contains("Set these for the new environment") && page.contains("CACHE_HOST"));
        // It stays across reloads until dismissed.
        assert!(server.get(&to).await.text().contains("CACHE_HOST"));
        server
            .post("/groups/shop-staging/clone-report/dismiss")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let after = server.get(&to).await.text();
        assert!(!after.contains("Set these for the new environment"));
        assert!(!after.contains("CACHE_HOST"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_non_admin_cannot_clone_a_compose_file_that_reaches_the_host() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        apps::ActiveModel {
            slug: Set("shop".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some(
                "services:\n  web:\n    image: app\n    volumes: [\"/:/host\"]\n".into(),
            )),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let dev = roolify::models::users::Model::create_member(
            &ctx.db,
            &roolify::models::users::RegisterParams {
                email: "dev@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "dev".into(),
            },
            roolify::models::users::Role::Developer,
        )
        .await
        .unwrap();
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        let html = server.get("/groups/shop").await.text();
        let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
        let dt = html[start..].split('"').next().unwrap().to_string();
        let res = server
            .post("/groups/shop/clone")
            .form(&[
                ("authenticity_token", dt.as_str()),
                ("environment", "staging"),
                ("slug", "shop-staging"),
            ])
            .await;
        assert_eq!(res.status_code(), 422, "{}", res.text());
        assert!(
            roolify::models::groups::find_by_slug(&ctx.db, "shop-staging")
                .await
                .unwrap()
                .is_none()
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_without_a_domain_drops_its_redirect_and_certificate() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let mut w: apps::ActiveModel = component(&ctx, "shop").await.into();
        w.domain = Set(Some("shop.example.com".into()));
        w.domain_redirect = Set(Some("www_to_apex".into()));
        w.tls_cert = Set(Some("-----BEGIN CERTIFICATE-----".into()));
        w.tls_key = Set(Some(vec![1, 2, 3]));
        w.tls_not_after = Set(Some(4_102_444_800));
        w.basic_auth_user = Set(Some("team".into()));
        w.tunnel_token = Set(Some(vec![4, 5, 6]));
        w.update(&ctx.db).await.unwrap();
        clone_shop(&server, &t).await;
        let copy = apps::Entity::find()
            .filter(apps::Column::Slug.eq("shop-staging"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(copy.domain, None);
        assert_eq!(copy.domain_redirect, None);
        assert_eq!(
            (copy.tls_cert, copy.tls_key, copy.tls_not_after),
            (None, None, None)
        );
        // Two `cloudflared` on one token would split production's traffic.
        assert_eq!(copy.tunnel_token, None);
        // Basic auth keeps guarding the copy.
        assert_eq!(copy.basic_auth_user.as_deref(), Some("team"));
    })
    .await;
}

/// An admin's Compose App "stack" whose file reads `${DATA_DIR}` into a host
/// bind: only an admin may set what reaches it.
async fn admin_compose(ctx: &AppContext) -> apps::Model {
    apps::ActiveModel {
        slug: Set("stack".into()),
        kind: Set("compose".into()),
        image: Set(String::new()),
        port: Set(0),
        compose: Set(Some(
            "services:\n  x:\n    image: alpine\n    volumes: [\"${DATA_DIR:-./data}:/data\"]\n"
                .into(),
        )),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

/// Sign in as a fresh member with `role`; returns an authenticity token.
async fn as_role(
    server: &mut axum_test::TestServer,
    ctx: &AppContext,
    role: roolify::models::users::Role,
) -> String {
    let m = roolify::models::users::Model::create_member(
        &ctx.db,
        &roolify::models::users::RegisterParams {
            email: format!("{}-{}@example.com", role.as_str(), uuid::Uuid::new_v4()),
            password: "correct-horse-battery".into(),
            name: role.as_str().into(),
        },
        role,
    )
    .await
    .unwrap();
    sign_in(server, ctx, m.pid.to_string()).await.unwrap();
    let html = server.get("/projects").await.text();
    let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
    html[start..].split('"').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn a_developer_cannot_set_environment_variables_an_admins_compose_file_reads() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        admin_compose(&ctx).await;
        let t = as_role(&mut server, &ctx, roolify::models::users::Role::Developer).await;
        let res = server
            .post("/projects/default/environments/production/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "DATA_DIR"),
                ("value", "/"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        let del = server
            .delete("/projects/default/environments/production/env/DATA_DIR")
            .add_header("X-CSRF-Token", &t)
            .await;
        assert_eq!(del.status_code(), 403);
        assert!(environment_env_vars::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
        // Another environment of the project holds no such App: allowed.
        let t2 = signed_in(&mut server, &ctx).await;
        add_env(&server, &t2, "staging")
            .await
            .assert_status_see_other();
        let t = as_role(&mut server, &ctx, roolify::models::users::Role::Developer).await;
        server
            .post("/projects/default/environments/staging/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "DATA_DIR"),
                ("value", "/"),
            ])
            .await
            .assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_cannot_move_an_admins_compose_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let stack = admin_compose(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/projects")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "Sandbox"),
                ("slug", "sandbox"),
            ])
            .await
            .assert_status_see_other();
        let sandbox = roolify::models::projects::Model::find_by_slug(&ctx.db, "sandbox")
            .await
            .unwrap()
            .unwrap();
        let id = sandbox.id.to_string();
        let t = as_role(&mut server, &ctx, roolify::models::users::Role::Developer).await;
        let res = server
            .post("/apps/stack/project")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("project_id", id.as_str()),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_ne!(group_of(&ctx, &stack).await.project_id, sandbox.id);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn moving_an_app_takes_its_previews() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/projects")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "Other"),
                ("slug", "other"),
            ])
            .await
            .assert_status_see_other();
        let other = roolify::models::projects::Model::find_by_slug(&ctx.db, "other")
            .await
            .unwrap()
            .unwrap();
        let shop = component(&ctx, "shop").await;
        let preview = component(&ctx, "shop-pr-5").await;
        let mut p: app_groups::ActiveModel = group_of(&ctx, &preview).await.into();
        p.preview_of = Set(shop.group_id);
        p.preview_number = Set(Some(5));
        p.update(&ctx.db).await.unwrap();
        let id = other.id.to_string();
        server
            .post("/apps/shop/project")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("project_id", id.as_str()),
            ])
            .await
            .assert_status_see_other();
        let env = environments::default_for(&ctx.db, other.id).await.unwrap();
        let p = group_of(&ctx, &preview).await;
        assert_eq!((p.project_id, p.environment_id), (other.id, Some(env.id)));
        let c = apps::Entity::find_by_id(preview.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.project_id, other.id);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_a_deploy_of_the_apps_services_clears_the_redeploy_mark() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = component(&ctx, "shop").await;
        let job = apps::ActiveModel {
            slug: Set("shop-nightly".into()),
            name: Set(Some("nightly".into())),
            image: Set("img".into()),
            port: Set(0),
            role: Set("job".into()),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let row = |app_id: i64, status: &str, source: &str, ago: i64| deployments::ActiveModel {
            app_id: Set(app_id),
            status: Set(status.into()),
            source: Set(source.into()),
            image: Set("img:1".into()),
            created_at: Set((chrono::Utc::now() - chrono::Duration::seconds(ago)).into()),
            ..Default::default()
        };
        row(shop.id, "succeeded", "image", 600)
            .insert(&ctx.db)
            .await
            .unwrap();
        server
            .post("/projects/default/environments/production/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "K"),
                ("value", "v"),
            ])
            .await
            .assert_status_ok();
        // A skipped push, a scheduled job run and a failed deploy apply nothing.
        for (app_id, status, source) in [
            (shop.id, "skipped", "git"),
            (job.id, "succeeded", "schedule"),
            (job.id, "failed", "manual"),
            (shop.id, "failed", "image"),
        ] {
            row(app_id, status, source, -5)
                .insert(&ctx.db)
                .await
                .unwrap();
        }
        let page = server.get("/projects/default").await.text();
        assert!(page.contains("Redeploy to apply"), "{page}");
        row(shop.id, "succeeded", "image", -10)
            .insert(&ctx.db)
            .await
            .unwrap();
        let page = server.get("/projects/default").await.text();
        assert!(!page.contains("Redeploy to apply"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_clone_drops_a_jobs_schedule() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        engine(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let shop = component(&ctx, "shop").await;
        apps::ActiveModel {
            slug: Set("shop-nightly".into()),
            name: Set(Some("nightly".into())),
            image: Set("img".into()),
            port: Set(0),
            role: Set("job".into()),
            schedule: Set(Some("0 3 * * *".into())),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        clone_shop(&server, &t).await;
        let copy = apps::Entity::find()
            .filter(apps::Column::Slug.eq("shop-staging-nightly"))
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("the job's copy");
        assert_eq!(copy.schedule, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn each_copy_stays_on_its_originals_server_and_reads_every_servers_names() {
    use roolify::{models::servers, servers::Connector};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let local = engine(&ctx);
        let connector = super::fakes::fake_connector::FakeConnector::default();
        ctx.shared_store
            .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
        let t = signed_in(&mut server, &ctx).await;
        add_env(&server, &t, "staging")
            .await
            .assert_status_see_other();
        let key: SecretKey = ctx.shared_store.get().unwrap();
        let s = servers::create(
            &ctx.db,
            &key,
            &servers::NewServer {
                name: "edge".into(),
                host: "198.51.100.9".into(),
                port: 22,
                user: "root".into(),
            },
            "k",
            "ssh-ed25519 AAAA",
        )
        .await
        .unwrap();
        let shop = component(&ctx, "shop").await;
        place_on(&ctx.db, shop.group_id, Some(s.id)).await;
        // Its database stays on the panel host.
        apps::ActiveModel {
            slug: Set("shop-db".into()),
            name: Set(Some("db".into())),
            kind: Set("postgres".into()),
            image: Set("postgres:18".into()),
            port: Set(5432),
            role: Set("internal".into()),
            public_port: Set(Some(15432)),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // Each server's Docker knows names the other does not.
        on_network(
            &connector.engine(s.id),
            "roolify-cache-1",
            None,
            &["edge-cache"],
        );
        on_network(&local, "roolify-other-1", None, &["panel-cache"]);
        shared_var(&ctx, &shop, "REDIS_URL", "redis://edge-cache:6379").await;
        shared_var(&ctx, &shop, "CACHE_URL", "redis://panel-cache:6379").await;
        // The original's database, by its open port: a copy must not write there.
        shared_var(
            &ctx,
            &shop,
            "DATABASE_URL",
            "postgres://x@203.0.113.7:15432/x",
        )
        .await;
        shared_var(&ctx, &shop, "MODE", "live").await;
        clone_shop(&server, &t).await;
        assert_eq!(
            copied(&ctx).await,
            [("MODE".to_string(), "live".to_string())]
        );
        for (slug, on) in [("shop-staging", Some(s.id)), ("shop-staging-db", None)] {
            let copy = apps::Model::find_by_slug(&ctx.db, slug)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(copy.server_id, on, "{slug}");
        }
    })
    .await;
}
