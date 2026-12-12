//! Migrate from Coolify on the same server: "Copy the data too" in the
//! Coolify preview, the copy once the database deploys, and the App's
//! Migration checklist. The proxy handoff and the copy itself are stubs
//! (`roolify::migrate::deps`) until m-01 and m-02 merge.

use std::sync::{Arc, Mutex};

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    migrate::deps::{HandoffStatus, SourceDb, Stub},
    models::{
        _entities::{apps, deployments, migration_copies},
        users::{Model, RegisterParams, Role},
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::{
    coolify_import::{fake_coolify, TOKEN},
    support::{config, signed_in},
};

const SHOP_DB: &str = "d0shopdb0000000000000001";

fn stub(copy: Option<Result<u64, String>>) -> Stub {
    Stub {
        handoff: Some(HandoffStatus::Active {
            fallback: "coolify-proxy".into(),
            since: "2026-12-12".into(),
        }),
        sources: vec![SourceDb {
            container: SHOP_DB.into(),
            engine: "postgres".into(),
            version: "16".into(),
            guess_name: "shop".into(),
        }],
        fallback: Arc::new(Mutex::new(["shop.example.com".to_string()].into())),
        copy,
        ..Default::default()
    }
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

async fn component(ctx: &loco_rs::app::AppContext, key: &str) -> apps::Model {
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

async fn deployed(ctx: &loco_rs::app::AppContext, app_id: i64) -> i64 {
    deployments::ActiveModel {
        status: Set("succeeded".into()),
        image: Set("postgres:16-alpine".into()),
        app_id: Set(app_id),
        source: Set("image".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

async fn copy_row(ctx: &loco_rs::app::AppContext, app_id: i64) -> Option<migration_copies::Model> {
    migration_copies::Entity::find()
        .filter(migration_copies::Column::AppId.eq(app_id))
        .one(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_ticked_copy_waits_for_the_deploy_then_runs() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        ctx.shared_store.insert(stub(Some(Ok(1024))));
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

        let d = deployed(&ctx, db.id).await;
        // Queued as a job of its own; the worker then runs it.
        assert_eq!(
            roolify::migrate::after_deploy(&ctx, d, None).await,
            vec![db.id]
        );
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "pending");
        roolify::migrate::copy(&ctx, db.id, false).await.unwrap();
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "done");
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
async fn a_failed_copy_says_why_and_can_run_again() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        ctx.shared_store
            .insert(stub(Some(Err("The engines differ.".into()))));
        let t = signed_in(&mut server, &ctx).await;
        let preview = read(&server, &t).await;
        server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", SHOP_DB),
                ("copy", SHOP_DB),
            ])
            .await;
        let db = component(&ctx, SHOP_DB).await;
        let url = format!("/apps/{}/migration/copy", db.slug);
        // Not before it deploys.
        let res = server
            .post(&url)
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Deploy the database first"));

        let d = deployed(&ctx, db.id).await;
        roolify::migrate::after_deploy(&ctx, d, None).await;
        roolify::migrate::copy(&ctx, db.id, false).await.unwrap();
        let page = server
            .get(&format!("/apps/{}/migration", db.slug))
            .await
            .text();
        assert!(page.contains("Failed: The engines differ."));
        assert!(page.contains("Try again"));

        ctx.shared_store.insert(stub(Some(Ok(1))));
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
        ctx.shared_store.insert(stub(Some(Ok(1))));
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
async fn the_checklist_shows_who_serves_each_domain() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        ctx.shared_store.insert(stub(None));
        let t = signed_in(&mut server, &ctx).await;
        let preview = read(&server, &t).await;
        server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", "a0store00000000000000001"),
            ])
            .await;
        let app = component(&ctx, "a0store00000000000000001").await;
        let page = server
            .get(&format!("/apps/{}/migration", app.slug))
            .await
            .text();
        assert!(page.contains("coolify-proxy keeps serving"));
        // Still on Coolify: a serve button (disabled until it deploys).
        assert!(page.contains("action=\"/settings/proxy/domains/shop.example.com/serve\""));
        assert!(page.contains("disabled aria-describedby=\"deploy-first\""));
        // Already moved: the way back.
        assert!(page.contains("action=\"/settings/proxy/domains/www.shop.example.com/fallback\""));
        // Not a database: no data step.
        assert!(!page.contains("Data copied"));

        // Before the handoff, nothing to serve or send back.
        ctx.shared_store.insert(Stub::default());
        let page = server
            .get(&format!("/apps/{}/migration", app.slug))
            .await
            .text();
        assert!(page.contains("still holds ports 80 and 443"));
        assert!(!page.contains("/settings/proxy/domains/"));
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

/// Import shop-db with its copy asked for; its component.
async fn asked(server: &mut axum_test::TestServer, ctx: &loco_rs::app::AppContext) -> apps::Model {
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
    component(ctx, SHOP_DB).await
}

#[tokio::test]
#[serial]
async fn a_double_start_runs_one_copy() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let s = stub(Some(Ok(1)));
        let copies = s.copies.clone();
        ctx.shared_store.insert(s);
        let db = asked(&mut server, &ctx).await;
        let (a, b) = tokio::join!(
            roolify::migrate::copy(&ctx, db.id, true),
            roolify::migrate::copy(&ctx, db.id, true)
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(copies.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(copy_row(&ctx, db.id).await.unwrap().status, "done");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_copy_cut_short_by_a_restart_fails_and_can_run_again() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        ctx.shared_store.insert(stub(Some(Ok(1))));
        let db = asked(&mut server, &ctx).await;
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
        ctx.shared_store.insert(stub(Some(Ok(1))));
        let db = asked(&mut server, &ctx).await;
        let g = roolify::models::_entities::group_deployments::ActiveModel {
            group_id: Set(db.group_id.unwrap()),
            status: Set("succeeded".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap()
        .id;
        for (status, app_id) in [("failed", db.id), ("succeeded", db.id)] {
            deployments::ActiveModel {
                status: Set(status.into()),
                image: Set("postgres:16-alpine".into()),
                app_id: Set(app_id),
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
