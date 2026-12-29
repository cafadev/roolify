//! Migrate from Coolify on the same server: "Copy the data too" in the
//! Coolify preview, the copy once the database deploys, and the App's
//! Migration checklist. Docker, Caddy and the dump tools are fakes.

use std::sync::Arc;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::Dumper,
    engine::Engine,
    models::{
        _entities::{apps, deployments, fallback_domains, migration_copies, proxy_handoffs},
        users::{Model, RegisterParams, Role},
    },
    proxy::Proxy,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::{
    coolify_import::{fake_coolify, TOKEN},
    fakes::{fake_dumper::FakeDumper, fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

const SHOP_DB: &str = "d0shopdb0000000000000001";
const STORE: &str = "a0store00000000000000001";

/// Coolify's shop-db container on this server, and fake Docker and Caddy.
fn fakes(ctx: &AppContext) -> (FakeDumper, FakeEngine) {
    let dumper = FakeDumper::default();
    *dumper.foreign.lock().unwrap() = vec![(SHOP_DB.into(), "postgres:16-alpine".into())];
    *dumper.piped.lock().unwrap() = 100;
    ctx.shared_store
        .insert::<Arc<dyn Dumper>>(Arc::new(dumper.clone()));
    let engine = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
    (dumper, engine)
}

/// Coolify's proxy handed over: recorded, and running without 80/443.
async fn handed_off(ctx: &AppContext, engine: &FakeEngine) {
    engine.set_record(
        "coolify-proxy",
        serde_json::json!({"Image": "traefik:v3.1", "HostConfig": {"PortBindings": {}}}),
    );
    roolify::engine::Engine::run(
        engine,
        &roolify::engine::ContainerSpec {
            name: "roolify-caddy".into(),
            network: "coolify".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    proxy_handoffs::ActiveModel {
        fallback: Set("coolify-proxy".into()),
        network: Set("coolify".into()),
        record: Set("{}".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

/// Read the fake Coolify; the preview's URL.
async fn read(server: &axum_test::TestServer, t: &str) -> String {
    let base = fake_coolify().await;
    let res = server
        .post("/settings/import/coolify")
        .form(&[
            ("authenticity_token", t),
            ("url", base.as_str()),
            ("token", TOKEN),
        ])
        .await;
    res.header("location").to_str().unwrap().to_string()
}

async fn component(ctx: &AppContext, key: &str) -> apps::Model {
    let o = roolify::models::_entities::import_origins::Entity::find()
        .filter(roolify::models::_entities::import_origins::Column::Key.eq(key))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    apps::Entity::find_by_id(o.target_id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

/// A succeeded deploy of `app`, live in its container; its id.
async fn deployed(ctx: &AppContext, app: &apps::Model) -> i64 {
    let d = deployments::ActiveModel {
        status: Set("succeeded".into()),
        image: Set(app.image.clone()),
        app_id: Set(app.id),
        container_name: Set(Some(format!("roolify-{}-1", app.slug))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.clone().into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    d.id
}

async fn copy_row(ctx: &AppContext, app_id: i64) -> Option<migration_copies::Model> {
    migration_copies::Entity::find()
        .filter(migration_copies::Column::AppId.eq(app_id))
        .one(&ctx.db)
        .await
        .unwrap()
}

/// Import shop-db with its copy asked for; its component and the form token.
async fn asked(server: &mut axum_test::TestServer, ctx: &AppContext) -> (apps::Model, String) {
    let t = signed_in(server, ctx).await;
    let preview = read(server, &t).await;
    server
        .post(&preview)
        .form(&[
            ("authenticity_token", t.as_str()),
            ("pick", SHOP_DB),
            ("copy", SHOP_DB),
        ])
        .await;
    (component(ctx, SHOP_DB).await, t)
}

fn pipes(dumper: &FakeDumper) -> usize {
    dumper
        .calls()
        .iter()
        .filter(|c| c.starts_with(&format!("pipe {SHOP_DB}")))
        .count()
}

#[tokio::test]
#[serial]
async fn a_ticked_copy_waits_for_the_deploy_then_runs() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let preview = read(&server, &t).await;
        let html = server.get(&preview).await.text();
        // Offered once: only the database whose container is on this server.
        assert_eq!(html.matches("name=\"copy\"").count(), 1);
        assert!(html.contains(&format!("name=\"copy\" value=\"{SHOP_DB}\"")));

        let res = server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", SHOP_DB),
                ("copy", SHOP_DB),
                // A key the preview did not offer is ignored.
                ("copy", "d0cache00000000000000002"),
                ("pick", "d0cache00000000000000002"),
            ])
            .await;
        res.assert_status_ok();
        assert!(res.text().contains("/migration\">Migration</a>"));

        let db = component(&ctx, SHOP_DB).await;
        let cache = component(&ctx, "d0cache00000000000000002").await;
        assert!(copy_row(&ctx, cache.id).await.is_none());
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "pending");

        let page = server.get(&format!("/apps/{}/migration", db.slug)).await;
        page.assert_status_ok();
        let page = page.text();
        assert!(page.contains("Done, from Coolify"));
        assert!(page.contains("Waiting: copies from"));
        assert!(page.contains("aria-current=\"page\" href=\"/apps/"));
        assert!(!page.contains("Copy the data now"), "not before the deploy");

        let d = deployed(&ctx, &db).await;
        // Queued as a job of its own; the worker then runs it.
        assert_eq!(
            roolify::migrate::after_deploy(&ctx, d, None).await,
            vec![db.id]
        );
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "pending");
        roolify::migrate::copy(&ctx, db.id, false).await.unwrap();
        let row = copy_row(&ctx, db.id).await.unwrap();
        assert_eq!(row.status, "done", "{:?}", row.problem);
        assert_eq!(pipes(&dumper), 1);
        let page = server
            .get(&format!("/apps/{}/migration", db.slug))
            .await
            .text();
        assert!(page.contains("Done, from container"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_copy_into_a_database_with_data_fails_says_why_and_can_run_again() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = fakes(&ctx);
        let (db, t) = asked(&mut server, &ctx).await;
        let url = format!("/apps/{}/migration/copy", db.slug);
        // Not before it deploys.
        let res = server
            .post(&url)
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Deploy the database first"));

        let d = deployed(&ctx, &db).await;
        let live = format!("roolify-{}-1", db.slug);
        dumper
            .probes
            .lock()
            .unwrap()
            .insert(live.clone(), "3".into());
        roolify::migrate::after_deploy(&ctx, d, None).await;
        roolify::migrate::copy(&ctx, db.id, false).await.unwrap();
        let page = server
            .get(&format!("/apps/{}/migration", db.slug))
            .await
            .text();
        assert!(page.contains("already holds data"), "{page}");
        assert!(page.contains("Try again"));
        assert!(page.contains("must be empty"));
        assert_eq!(pipes(&dumper), 0, "nothing copied over data");

        dumper.probes.lock().unwrap().remove(&live);
        let res = server
            .post(&url)
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        // The queued job takes a failed copy only as a retry.
        roolify::migrate::copy(&ctx, db.id, false).await.unwrap();
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "failed");
        roolify::migrate::copy(&ctx, db.id, true).await.unwrap();
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "done");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn no_copy_to_another_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let s = roolify::models::_entities::servers::ActiveModel {
            name: Set("edge".into()),
            host: Set("203.0.113.7".into()),
            port: Set(22),
            user: Set("root".into()),
            ssh_key: Set(vec![1, 2, 3]),
            ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
            status: Set("ok".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let preview = read(&server, &t).await;
        let html = server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", SHOP_DB),
                ("copy", SHOP_DB),
                ("server", s.id.to_string().as_str()),
            ])
            .await
            .text();
        assert!(html.contains("Data is copied only on the server Coolify runs on"));
        let db = component(&ctx, SHOP_DB).await;
        assert!(copy_row(&ctx, db.id).await.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn imported_domains_stay_on_coolify_until_served_from_roolify() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (_, engine) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        // Before the handoff: nothing listed, nothing to serve or send back.
        let preview = read(&server, &t).await;
        server
            .post(&preview)
            .form(&[("authenticity_token", t.as_str()), ("pick", STORE)])
            .await;
        let app = component(&ctx, STORE).await;
        assert!(fallback_domains::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
        let url = format!("/apps/{}/migration", app.slug);
        let page = server.get(&url).await.text();
        assert!(page.contains("still holds ports 80 and 443"));
        assert!(!page.contains("/settings/proxy/domains/"));

        // After it, a new import lists its domains as Coolify's.
        handed_off(&ctx, &engine).await;
        let preview = read(&server, &t).await;
        server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "a0api000000000000000002"),
            ])
            .await;
        let api = component(&ctx, "a0api000000000000000002").await;
        let listed: Vec<(String, String)> = fallback_domains::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|d| (d.domain, d.served_by))
            .collect();
        assert_eq!(listed, [("api.example.com".into(), "fallback".into())]);
        let page = server
            .get(&format!("/apps/{}/migration", api.slug))
            .await
            .text();
        assert!(page.contains("coolify-proxy keeps serving"), "{page}");
        // Still on Coolify: a serve button, disabled until it deploys.
        assert!(page.contains("action=\"/settings/proxy/domains/api.example.com/serve\""));
        assert!(page.contains("disabled aria-describedby=\"deploy-first\""));

        // The first App's domains were never listed: neither serves them.
        let page = server.get(&url).await.text();
        assert!(page.contains("Neither: Roolify's proxy does not list it."));
        assert!(!page.contains("/settings/proxy/domains/shop.example.com/"));

        // Moved: the way back.
        let mut row: fallback_domains::ActiveModel = fallback_domains::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.served_by = Set("roolify".into());
        row.update(&ctx.db).await.unwrap();
        let page = server
            .get(&format!("/apps/{}/migration", api.slug))
            .await
            .text();
        assert!(page.contains("action=\"/settings/proxy/domains/api.example.com/fallback\""));
        let back = format!("/apps/{}/migration", api.slug);
        assert!(page.contains(&format!("name=\"back\" value=\"{back}\"")));

        // Sent back from the checklist: back on the checklist.
        let res = server
            .post("/settings/proxy/domains/api.example.com/fallback")
            .form(&[("authenticity_token", t.as_str()), ("back", back.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), back.as_str());
        // A refusal shows on the checklist.
        let res = server
            .post("/settings/proxy/domains/api.example.com/serve")
            .form(&[("authenticity_token", t.as_str()), ("back", back.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        let html = res.text();
        assert!(html.contains("No App deployed in Roolify answers on api.example.com"));
        // The refusal renders the Migration tab, not Settings > Proxy.
        assert!(html.contains(&format!(
            "class=\"evh-tab on\" aria-current=\"page\" href=\"/apps/{}/migration\"",
            api.slug
        )));
        // Anything but a Migration page goes to Settings > Proxy.
        for foreign in [
            "https://evil.example/apps/x/migration",
            "//evil.example/apps/x/migration",
            "/apps/../settings/migration",
            "/apps/X/migration",
            "/settings/members",
        ] {
            let res = server
                .post("/settings/proxy/domains/api.example.com/fallback")
                .form(&[("authenticity_token", t.as_str()), ("back", foreign)])
                .await;
            res.assert_status_see_other();
            assert_eq!(res.header("location"), "/settings/proxy", "{foreign}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_http_domain_is_listed_as_plain_http_and_can_be_switched() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (_, engine) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        handed_off(&ctx, &engine).await;
        // Listed by hand before the import, as plain HTTP: it keeps that.
        server
            .post("/settings/proxy/domains")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("domain", "shop.example.com"),
                ("plain_http", "1"),
            ])
            .await
            .assert_status_see_other();
        let preview = read(&server, &t).await;
        server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", STORE),
                ("pick", "a0api000000000000000002"),
            ])
            .await;
        let plain = || async {
            let mut rows: Vec<(String, bool)> = fallback_domains::Entity::find()
                .all(&ctx.db)
                .await
                .unwrap()
                .into_iter()
                .map(|d| (d.domain, d.plain_http))
                .collect();
            rows.sort();
            rows
        };
        // Coolify has http://www.shop.example.com and https://api.example.com.
        assert_eq!(
            plain().await,
            [
                ("api.example.com".to_string(), false),
                ("shop.example.com".to_string(), true),
                ("www.shop.example.com".to_string(), true),
            ]
        );

        // An Admin switches a listed domain without removing it.
        let page = server.get("/settings/proxy").await.text();
        assert!(page.contains("action=\"/settings/proxy/domains/www.shop.example.com/plain\""));
        server
            .post("/settings/proxy/domains/www.shop.example.com/plain")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        server
            .post("/settings/proxy/domains/api.example.com/plain")
            .form(&[("authenticity_token", t.as_str()), ("plain_http", "1")])
            .await
            .assert_status_see_other();
        assert_eq!(
            plain().await,
            [
                ("api.example.com".to_string(), true),
                ("shop.example.com".to_string(), true),
                ("www.shop.example.com".to_string(), false),
            ]
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_double_start_runs_one_copy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = fakes(&ctx);
        let (db, _) = asked(&mut server, &ctx).await;
        deployed(&ctx, &db).await;
        let hold = Arc::new(tokio::sync::Notify::new());
        *dumper.hold.lock().unwrap() = Some(hold.clone());
        let first = {
            let ctx = ctx.clone();
            let id = db.id;
            tokio::spawn(async move { roolify::migrate::copy(&ctx, id, true).await })
        };
        // The first holds the copy; a second start finds it taken.
        for _ in 0..200 {
            if copy_row(&ctx, db.id).await.unwrap().status == "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        roolify::migrate::copy(&ctx, db.id, true).await.unwrap();
        hold.notify_one();
        first.await.unwrap().unwrap();
        assert_eq!(pipes(&dumper), 1);
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "done");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_copy_cut_short_by_a_restart_fails_and_can_run_again() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let (db, _) = asked(&mut server, &ctx).await;
        deployed(&ctx, &db).await;
        let mut row: migration_copies::ActiveModel = copy_row(&ctx, db.id).await.unwrap().into();
        row.status = Set("running".into());
        row.update(&ctx.db).await.unwrap();
        roolify::migrate::recover(&ctx).await;
        let row = copy_row(&ctx, db.id).await.unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.problem.as_deref(), Some(roolify::migrate::INTERRUPTED));
        roolify::migrate::copy(&ctx, db.id, true).await.unwrap();
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "done");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deploy_all_queues_the_copy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let (db, _) = asked(&mut server, &ctx).await;
        let g = roolify::models::_entities::group_deployments::ActiveModel {
            group_id: Set(db.group_id.unwrap()),
            status: Set("succeeded".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap()
        .id;
        for status in ["failed", "succeeded"] {
            deployments::ActiveModel {
                status: Set(status.into()),
                image: Set("postgres:16-alpine".into()),
                app_id: Set(db.id),
                source: Set("image".into()),
                group_deployment_id: Set(Some(g)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        assert_eq!(
            roolify::migrate::after_deploy(&ctx, 0, Some(g)).await,
            vec![db.id]
        );
        // Another group's deploy queues nothing.
        assert!(roolify::migrate::after_deploy(&ctx, 0, Some(g + 1))
            .await
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_admins_see_the_migration() {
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
            assert_eq!(server.get("/apps/x/migration").await.status_code(), 403);
            assert_eq!(
                server.post("/apps/x/migration/copy").await.status_code(),
                403
            );
        })
        .await;
    }
}
