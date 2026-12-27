//! The App page: Deploy all, components, App env vars.
use loco_rs::testing::prelude::*;
use std::sync::Arc;

use loco_rs::app::AppContext;
use roolify::{
    app::App,
    engine::Engine,
    models::_entities::{app_groups, apps, deployments, group_deployments, group_env_vars},
    proxy::Proxy,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter,
};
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

async fn shop(ctx: &AppContext) -> apps::Model {
    apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

/// A component of `shop` that runs shop's image.
async fn runs_shop(ctx: &AppContext, shop: &apps::Model, name: &str) -> apps::Model {
    apps::ActiveModel {
        slug: Set(format!("shop-{name}")),
        name: Set(Some(name.into())),
        image: Set(String::new()),
        port: Set(0),
        role: Set("worker".into()),
        image_from: Set(Some(shop.id)),
        group_id: Set(shop.group_id),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn deploy_all_queues_every_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let shop = apps::ActiveModel {
            slug: Set("shop".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        apps::ActiveModel {
            slug: Set("shop-w".into()),
            name: Set(Some("w".into())),
            image: Set("img:w".into()),
            port: Set(0),
            role: Set("worker".into()),
            group_id: Set(shop.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        server
            .post("/groups/shop/deploy")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let g = group_deployments::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(g.len(), 1);
        let rows = deployments::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|d| d.group_deployment_id == Some(g[0].id)));
        // The App page says the deploy is under way and keeps itself fresh.
        fakes(&ctx);
        let page = server.get("/groups/shop?view=app").await.text();
        assert!(
            page.contains("class=\"evh-note evh-note--warn live\" role=\"status\" data-live"),
            "{page}"
        );
        assert_eq!(
            server
                .post("/groups/nope/deploy")
                .form(&[("authenticity_token", t.as_str())])
                .await
                .status_code(),
            404
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_joins_an_app_under_its_name() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        let add = |name: &'static str| {
            server.post("/apps").form(&[
                ("authenticity_token", t.as_str()),
                ("group", "shop"),
                ("name", name),
                ("role", "worker"),
                ("source", "image"),
                ("image", "img:w"),
                ("port", ""),
            ])
        };
        add("w").await.assert_status_see_other();
        let w = apps::Entity::find()
            .filter(apps::Column::Slug.eq("shop-w"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(w.group_id, shop.group_id);
        assert_eq!(
            (w.role.as_str(), w.port, w.name.as_deref()),
            ("worker", 0, Some("w"))
        );

        let again = add("w").await;
        assert_eq!(again.status_code(), 422);
        assert!(again.text().contains("is already used in this App"));

        apps::ActiveModel {
            slug: Set("shop-x".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let taken = add("x").await;
        assert_eq!(taken.status_code(), 422);
        assert!(taken.text().contains("already taken"));

        // A Compose component answers as `<slug>-<service>` on the shared
        // network: a component may not take that name.
        apps::ActiveModel {
            slug: Set("shop-c".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            compose: Set(Some("services:\n  y:\n    image: x\n".into())),
            port: Set(0),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let alias = add("c-y").await;
        assert_eq!(alias.status_code(), 422);
        assert!(alias.text().contains("shop-c-y is already taken."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_compose_file_may_not_name_a_service_after_another_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        apps::ActiveModel {
            slug: Set("store-w".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // Service `w` of App `store` would answer as `store-w`.
        let res = server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "store"),
                ("source", "compose"),
                ("compose", "services:\n  w:\n    image: x\n"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(
            res.text().contains("store-w is already taken."),
            "{}",
            res.text()
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn app_env_vars_are_sealed_and_never_shown() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        server
            .post("/groups/shop/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "API_KEY"),
                ("value", "s3cret"),
            ])
            .await
            .assert_status_ok();
        let rows = group_env_vars::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].group_id, shop.group_id.unwrap());
        assert!(!String::from_utf8_lossy(&rows[0].value_sealed).contains("s3cret"));
        let page = server.get("/groups/shop?view=app").await;
        page.assert_status_ok();
        let html = page.text();
        assert!(html.contains("API_KEY") && !html.contains("s3cret"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_others_run_cannot_be_deleted() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        runs_shop(&ctx, &shop, "w").await;
        let del = |slug: &str| {
            server
                .post(&format!("/apps/{slug}/delete"))
                .form(&[("authenticity_token", t.as_str())])
        };
        let refused = del("shop").await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused.text().contains("used by w"));
        del("shop-w").await.assert_status_see_other();
        del("shop").await.assert_status_see_other();
        assert!(app_groups::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_project_map_frames_each_app_with_a_node_per_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        runs_shop(&ctx, &shop, "w").await;
        apps::ActiveModel {
            slug: Set("solo".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // The map frames each App and draws a node per component.
        let map = server.get("/projects/default").await.text();
        let frame = map
            .split("aria-label=\"shop\"")
            .nth(1)
            .expect("a frame for shop")
            .split("</section>")
            .next()
            .unwrap();
        assert_eq!(frame.matches("data-drawer=\"page\"").count(), 2, "{frame}");
        assert!(frame.contains("2 components, one private network"));
        // A single-component App is a frame of one node.
        assert!(
            map.contains("href=\"/apps/solo\" data-drawer=\"page\""),
            "{map}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_database_takes_the_image_it_is_given() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let bad = server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "pg"),
                ("kind", "postgres"),
                ("project_id", "1"),
                ("image", "postgres 16"),
            ])
            .await;
        bad.assert_status(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            bad.text().contains("Image must not contain spaces."),
            "{}",
            bad.text()
        );
        server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "pg"),
                ("kind", "postgres"),
                ("project_id", "1"),
                ("image", "postgres:16-alpine"),
            ])
            .await
            .assert_status_see_other();
        let db = apps::Entity::find()
            .filter(apps::Column::Slug.eq("pg"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.image, "postgres:16-alpine");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_database_can_join_an_existing_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "postgres"),
                ("kind", "postgres"),
                ("project_id", "1"),
                ("group", "shop"),
            ])
            .await
            .assert_status_see_other();
        let db = apps::Entity::find()
            .filter(apps::Column::Slug.eq("shop-postgres"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.group_id, shop.group_id);
        assert_eq!(
            (db.name.as_deref(), db.role.as_str()),
            (Some("postgres"), "internal")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_job_must_run_another_components_image() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        shop(&ctx).await;
        let res = server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("group", "shop"),
                ("name", "migrate"),
                ("role", "job"),
                ("source", "image"),
                ("image", "img:m"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("A job runs the image of another component"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_source_cannot_become_a_job() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        runs_shop(&ctx, &shop, "w").await;
        let res = server
            .post("/apps/shop/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "img:1"),
                ("port", "80"),
                ("role", "worker"),
                ("source", "image"),
                ("image_from", ""),
            ])
            .await;
        res.assert_status_see_other();
        let ok = apps::Entity::find_by_id(shop.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ok.role, "worker");
        let res = server
            .post("/apps/shop/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "img:1"),
                ("port", "80"),
                ("role", "job"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("used by w"), "{}", res.text());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_component_page_links_to_its_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        shop(&ctx).await;
        let html = server.get("/apps/shop/settings").await.text();
        assert!(html.contains("href=\"/groups/shop?view=app\""), "{html}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_slug_left_by_a_deleted_component_is_still_taken() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        let mut w = runs_shop(&ctx, &shop, "w").await.into_active_model();
        w.image_from = Set(None);
        w.image = Set("img:w".into());
        w.update(&ctx.db).await.unwrap();
        server
            .post("/apps/shop/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        let res = server
            .post("/apps")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "shop"),
                ("source", "image"),
                ("image", "img"),
                ("port", "80"),
                ("project_id", "1"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("already taken"));
        let db = server
            .post("/databases")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("slug", "shop"),
                ("kind", "postgres"),
                ("project_id", "1"),
            ])
            .await;
        assert_eq!(db.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn creation_links_open_in_a_drawer_and_still_work_as_pages() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        shop(&ctx).await;
        let project = server.get("/projects/default").await.text();
        for href in ["/projects/default/apps/new"] {
            assert!(
                project.contains(&format!("href=\"{href}\" data-drawer")),
                "{href}"
            );
            server.get(href).await.assert_status_ok();
        }
        let app = server.get("/groups/shop?view=app").await.text();
        assert!(app.contains("href=\"/groups/shop/components/new\" data-drawer"));
        let home = server.get("/projects").await.text();
        assert!(home.contains("href=\"/projects/new\" data-drawer"));
        assert!(home.contains("<dialog class=\"drawer\""));
        assert!(home.contains("/static/drawer.js"));
        // Destructive actions confirm in the panel's own dialog, not window.confirm.
        assert!(home.contains("<dialog class=\"confirm\""));
        assert!(home.contains("/static/confirm.js"));
        // Every action shows that it is on its way the instant it is sent.
        assert!(home.contains("/static/busy.js"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_panel_is_dark_only() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        let home = server.get("/projects").await.text();
        // The owner keeps the dark theme only: no switch, no saved choice.
        assert!(home.contains("data-theme=\"dark\""), "{home}");
        assert!(!home.contains("data-theme-toggle"), "{home}");
        assert!(!home.contains("localStorage.getItem('theme')"));
        assert!(!home.contains("/static/theme.js"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn app_variables_holding_the_address_follow_a_new_domain() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&ctx).await;
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        for (k, v) in [
            ("SERVICE_FQDN_SHOP", "http://shop.203-0-113-7.sslip.io"),
            ("OTHER", "keep me"),
        ] {
            group_env_vars::ActiveModel {
                group_id: Set(shop.group_id.unwrap()),
                key: Set(k.into()),
                value_sealed: Set(key.seal(v)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        server
            .post("/apps/shop/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "img:1"),
                ("port", "80"),
                ("domain", "shop.example.com"),
            ])
            .await
            .assert_status_see_other();
        let vars: std::collections::BTreeMap<String, String> = group_env_vars::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|v| (v.key, key.open(&v.value_sealed).unwrap()))
            .collect();
        assert_eq!(vars["SERVICE_FQDN_SHOP"], "https://shop.example.com");
        assert_eq!(vars["OTHER"], "keep me");
    })
    .await;
}

/// shop's job `nightly`, with shop serving deployment `img:1`.
async fn nightly(ctx: &AppContext) -> (apps::Model, apps::Model) {
    let shop = shop(ctx).await;
    let live = deployments::ActiveModel {
        app_id: Set(shop.id),
        status: Set("succeeded".into()),
        image: Set("img:1".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut s = shop.clone().into_active_model();
    s.current_deployment_id = Set(Some(live.id));
    let shop = s.update(&ctx.db).await.unwrap();
    let job = runs_shop(ctx, &shop, "nightly").await;
    let mut j = job.into_active_model();
    j.role = Set("job".into());
    (shop, j.update(&ctx.db).await.unwrap())
}

async fn save_schedule(
    server: &axum_test::TestServer,
    t: &str,
    shop: &apps::Model,
    schedule: &str,
) -> axum_test::TestResponse {
    let src = shop.id.to_string();
    server
        .post("/apps/shop-nightly/settings")
        .form(&[
            ("authenticity_token", t),
            ("name", "nightly"),
            ("role", "job"),
            ("image_from", src.as_str()),
            ("grace_secs", "30"),
            ("schedule", schedule),
        ])
        .await
}

#[tokio::test]
#[serial]
async fn a_job_runs_on_a_schedule_set_in_its_settings() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let (shop, job) = nightly(&ctx).await;
        let settings = server.get("/apps/shop-nightly/settings").await.text();
        assert!(settings.contains("name=\"schedule\""));

        save_schedule(&server, &t, &shop, "0 2 * * *")
            .await
            .assert_status_see_other();
        let saved = apps::Entity::find_by_id(job.id).one(&ctx.db).await.unwrap();
        assert_eq!(saved.unwrap().schedule.as_deref(), Some("0 2 * * *"));

        let page = server.get("/apps/shop-nightly").await.text();
        assert!(page.contains("At 02:00 (UTC)"), "{page}");
        let next = roolify::schedule::next_after("0 2 * * *", chrono::Utc::now())
            .unwrap()
            .format("%Y-%m-%d %H:%M")
            .to_string();
        assert!(page.contains(&next), "{next} missing");
        assert!(page.contains("/apps/shop-nightly/run"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_invalid_schedule_is_refused_and_nothing_is_saved() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let (shop, job) = nightly(&ctx).await;
        save_schedule(&server, &t, &shop, "0 2 * * *")
            .await
            .assert_status_see_other();
        let res = save_schedule(&server, &t, &shop, "61 * * * *").await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Not a valid schedule"));
        // The page keeps the image the job runs, ready to save again.
        assert!(res.text().contains("name=\"image_from\""), "{}", res.text());
        assert!(!res.text().contains("name=\"image\""));
        let kept = apps::Entity::find_by_id(job.id).one(&ctx.db).await.unwrap();
        assert_eq!(kept.unwrap().schedule.as_deref(), Some("0 2 * * *"));

        // Emptied, the job runs only during a deploy again.
        save_schedule(&server, &t, &shop, " ")
            .await
            .assert_status_see_other();
        let cleared = apps::Entity::find_by_id(job.id).one(&ctx.db).await.unwrap();
        assert_eq!(cleared.unwrap().schedule, None);
        let page = server.get("/apps/shop-nightly").await.text();
        assert!(page.contains("Runs only when shop deploys."), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_job_runs_now_from_the_panel_and_lists_its_last_50_runs() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let (_, job) = nightly(&ctx).await;
        let mut ids = Vec::new();
        for _ in 0..51 {
            let d = deployments::ActiveModel {
                app_id: Set(job.id),
                status: Set("failed".into()),
                image: Set("img:1".into()),
                source: Set("schedule".into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            ids.push(d.id);
        }
        let page = server.get("/apps/shop-nightly").await.text();
        assert!(page.contains(&format!("href=\"/deployments/{}\"", ids[50])));
        assert!(page.contains(&format!("href=\"/deployments/{}\"", ids[1])));
        assert!(!page.contains(&format!("href=\"/deployments/{}\"", ids[0])));
        // A job run is not a version to roll back to.
        assert!(!page.contains("Roll back"));
        // The last run failed: the alert opens it as a run.
        assert!(page.contains(&format!("Open run #{}", ids[50])), "{page}");

        let res = server
            .post("/apps/shop-nightly/run")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        let run = deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(job.id))
            .filter(deployments::Column::Source.eq("manual"))
            .one(&ctx.db)
            .await
            .unwrap()
            .expect("a run from the panel");
        // Back to the job page, so a reload does not start it again.
        assert_eq!(res.header("location"), "/apps/shop-nightly");
        assert_eq!(run.image, "img:1");
        let log = server.get(&format!("/deployments/{}", run.id)).await.text();
        assert!(log.contains(&format!("Run #{}", run.id)), "{log}");
        assert!(!log.contains(&format!("Deploy #{}", run.id)));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_job_that_ran_reads_as_idle_and_names_the_image_it_runs() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        let (shop, job) = nightly(&ctx).await;
        deployments::ActiveModel {
            app_id: Set(job.id),
            status: Set("succeeded".into()),
            image: Set("img:1".into()),
            source: Set("schedule".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // A job serves nothing: after a good run it waits, it is not "Up".
        let page = server.get("/apps/shop-nightly").await.text();
        assert!(page.contains("last run succeeded"), "{page}");
        assert!(!page.contains("status status-up\">Up<"), "{page}");
        // It runs shop's image, so it names shop instead of an empty image.
        let image_of = format!(
            "Image of <a href=\"/apps/shop\">shop</a> · <code>{}</code>",
            shop.image
        );
        assert!(page.contains(&image_of), "{page}");
        let group = server.get("/groups/shop?view=app").await.text();
        assert!(group.contains("last run succeeded"), "{group}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn run_now_explains_why_a_job_did_not_start() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let (shop, job) = nightly(&ctx).await;
        let run_now = || async {
            server
                .post("/apps/shop-nightly/run")
                .form(&[("authenticity_token", t.as_str())])
                .await
        };

        // A run still going: the skip is recorded and said, in its own style.
        let going = deployments::ActiveModel {
            app_id: Set(job.id),
            status: Set("running".into()),
            image: Set("img:1".into()),
            source: Set("schedule".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let res = run_now().await;
        // A redirect: reloading the job page posts nothing again.
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/shop-nightly");
        let page = server.get("/apps/shop-nightly").await.text();
        assert!(
            page.contains(&format!("run #{} is still going", going.id)),
            "{page}"
        );
        assert!(page.contains("status status-skipped"), "{page}");
        // The notice shows once.
        let again = server.get("/apps/shop-nightly").await.text();
        assert!(!again.contains("is still going"));
        let rows = deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(job.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);

        // Its source was never deployed: the job page says so.
        let mut s = shop.into_active_model();
        s.current_deployment_id = Set(None);
        s.update(&ctx.db).await.unwrap();
        let res = run_now().await;
        res.assert_status_see_other();
        let page = server.get("/apps/shop-nightly").await.text();
        assert!(page.contains("Deploy shop first"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_of_one_component_opens_on_that_component() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        shop(&ctx).await;
        let res = server.get("/groups/shop").await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(res.header("location"), "/apps/shop");
        let page = server.get("/apps/shop").await.text();
        // The sidebar may still link the App page; the tab strip must not.
        let tabs = page
            .split("<nav class=\"evh-tabs\"")
            .nth(1)
            .and_then(|t| t.split("</nav>").next())
            .unwrap_or_else(|| panic!("no tab strip: {page}"));
        assert!(!tabs.contains("/groups/shop"), "{tabs}");
        assert!(!tabs.contains(">Components</a>"), "{tabs}");
        // The App-level actions stay one link away, from Settings.
        let settings = server.get("/apps/shop/settings").await.text();
        assert!(
            settings.contains("href=\"/groups/shop?view=app\""),
            "{settings}"
        );
        let app = server.get("/groups/shop?view=app").await;
        app.assert_status_ok();
        let app = app.text();
        for action in [
            "/groups/shop/deploy",
            "/groups/shop/components/new",
            "/groups/shop/env",
        ] {
            assert!(app.contains(action), "{action}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_of_several_components_shares_one_tab_strip() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        signed_in(&mut server, &ctx).await;
        let s = shop(&ctx).await;
        runs_shop(&ctx, &s, "worker").await;
        let group = server.get("/groups/shop").await;
        group.assert_status_ok();
        let group = group.text();
        assert!(
            group.contains(
                "class=\"evh-tab on\" aria-current=\"page\" href=\"/groups/shop\">Components</a>"
            ),
            "{group}"
        );
        assert!(!group.contains("href=\"/apps/shop/deployments\""));
        assert!(group.contains("href=\"/apps/shop-worker\""));
        let page = server.get("/apps/shop-worker").await.text();
        assert!(
            page.contains("<a class=\"evh-tab\" href=\"/groups/shop\">Components</a>"),
            "{page}"
        );
        assert!(page.contains("aria-current=\"page\" href=\"/apps/shop-worker\">Overview"));
    })
    .await;
}
