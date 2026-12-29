//! Adopt a running database container in place: the page, the deploy
//! refusal and the Coolify import's Adopt option. Docker is a fake.

use std::sync::Arc;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::Dumper,
    engine::Engine,
    models::_entities::{apps, deployments, env_vars, migration_copies},
    proxy::Proxy,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serial_test::serial;

use super::{
    coolify_import::{fake_coolify, TOKEN},
    fakes::{fake_dumper::FakeDumper, fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{app, config, signed_in},
};

const PG: &str = "pg-primary";
const SHOP_DB: &str = "d0shopdb0000000000000001";

fn record() -> serde_json::Value {
    serde_json::json!({
        "Image": "postgres:16-alpine",
        "Env": ["POSTGRES_PASSWORD=s3cret-pass", "POSTGRES_USER=shop", "POSTGRES_DB=shop"],
        "HostConfig": {"Binds": ["pgdata:/var/lib/postgresql/data"]},
        "NetworkingConfig": {"EndpointsConfig": {"coolify": {}}}
    })
}

fn fakes(ctx: &AppContext, containers: &[&str]) -> FakeEngine {
    let dumper = FakeDumper::default();
    *dumper.foreign.lock().unwrap() = containers
        .iter()
        .map(|c| ((*c).to_string(), "postgres:16-alpine".to_string()))
        .collect();
    ctx.shared_store.insert::<Arc<dyn Dumper>>(Arc::new(dumper));
    let engine = FakeEngine::default();
    for c in containers {
        engine.set_record(c, record());
    }
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(FakeProxy::default()));
    engine
}

fn untouched(engine: &FakeEngine) {
    let calls = engine.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("run ") || c.starts_with("stop") || c.starts_with("remove")),
        "{calls:?}"
    );
}

async fn adopted(ctx: &AppContext) -> apps::Model {
    apps::Entity::find()
        .filter(apps::Column::AdoptedContainer.is_not_null())
        .one(&ctx.db)
        .await
        .unwrap()
        .expect("an adopted component")
}

#[tokio::test]
#[serial]
async fn adopting_binds_the_running_container_without_restarting_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = fakes(&ctx, &[PG]);
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/projects/default/databases/adopt").await;
        page.assert_status_ok();
        let html = page.text();
        assert!(html.contains(PG) && html.contains("pgdata") && html.contains("coolify"));

        // It joins an App, so without one nothing is bound.
        let loose = server
            .post("/projects/default/databases/adopt")
            .form(&[("authenticity_token", t.as_str()), ("container", PG)])
            .await;
        assert_eq!(loose.status_code(), 422);
        assert!(loose.text().contains("Pick the App it belongs to"));
        let stack = app(&ctx, "stack").await;

        let res = server
            .post("/projects/default/databases/adopt")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("container", PG),
                ("app", "stack"),
            ])
            .await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
        let app = adopted(&ctx).await;
        assert_eq!(app.group_id, Some(stack));
        assert_eq!(app.slug, "stack-pg-primary");
        assert_eq!(app.adopted_container.as_deref(), Some(PG));
        assert_eq!(app.kind, "postgres");
        let live = deployments::Entity::find_by_id(app.current_deployment_id.unwrap())
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.container_name.as_deref(), Some(PG));
        let keys: Vec<String> = env_vars::Entity::find()
            .filter(env_vars::Column::AppId.eq(app.id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|e| {
                assert!(!String::from_utf8_lossy(&e.value_sealed).contains("s3cret"));
                e.key
            })
            .collect();
        assert!(keys.contains(&"POSTGRES_PASSWORD".to_string()));
        assert!(engine
            .calls()
            .contains(&format!("connect {PG} roolify {}", app.slug)));
        // Its siblings reach it by its short name too.
        assert!(engine
            .calls()
            .contains(&format!("connect {PG} roolify-app-{stack} pg-primary")));
        untouched(&engine);

        let overview = server.get(&format!("/apps/{}", app.slug)).await.text();
        assert!(overview.contains("deleting it in Coolify deletes the container and its volume"));
        assert!(overview.contains(&format!("postgres://shop:••••@{}:5432/shop", app.slug)));
        assert!(!overview.contains("s3cret"));

        // Bound once: the database refuses a second binding on this server.
        let twice = apps::ActiveModel {
            slug: sea_orm::ActiveValue::Set("pg-twice".into()),
            kind: sea_orm::ActiveValue::Set("postgres".into()),
            image: sea_orm::ActiveValue::Set("postgres:16-alpine".into()),
            project_id: sea_orm::ActiveValue::Set(app.project_id),
            group_id: sea_orm::ActiveValue::Set(app.group_id),
            adopted_container: sea_orm::ActiveValue::Set(Some(PG.into())),
            ..Default::default()
        };
        assert!(sea_orm::ActiveModelTrait::insert(twice, &ctx.db)
            .await
            .is_err());

        // It is taken on its own server only.
        assert_eq!(
            roolify::adopt::adopted(&ctx.db).await.unwrap(),
            vec![(None, PG.to_string(), app.id)]
        );
        let edge = super::support::machine(&ctx, "edge", "203.0.113.7", "ok").await;
        let mut moved: apps::ActiveModel = app.clone().into();
        moved.server_id = sea_orm::ActiveValue::Set(Some(edge));
        sea_orm::ActiveModelTrait::update(moved, &ctx.db)
            .await
            .unwrap();
        assert_eq!(
            roolify::adopt::adopted(&ctx.db).await.unwrap(),
            vec![(Some(edge), PG.to_string(), app.id)]
        );
        let mut back: apps::ActiveModel = app.clone().into();
        back.server_id = sea_orm::ActiveValue::Set(None);
        sea_orm::ActiveModelTrait::update(back, &ctx.db)
            .await
            .unwrap();

        // Listed no more.
        let html = server.get("/projects/default/databases/adopt").await.text();
        assert!(html.contains("No unmanaged PostgreSQL or Redis container"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_deploy_of_an_adopted_database_is_refused_until_released() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = fakes(&ctx, &[PG]);
        let t = signed_in(&mut server, &ctx).await;
        app(&ctx, "stack").await;
        server
            .post("/projects/default/databases/adopt")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("container", PG),
                ("app", "stack"),
            ])
            .await;
        let app = adopted(&ctx).await;
        let count = || async {
            deployments::Entity::find()
                .filter(deployments::Column::AppId.eq(app.id))
                .count(&ctx.db)
                .await
                .unwrap()
        };
        assert_eq!(count().await, 1);
        let res = server
            .post(&format!("/apps/{}/deploy", app.slug))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(res.status_code().is_client_error(), "{}", res.status_code());
        assert_eq!(count().await, 1);
        untouched(&engine);

        // Unticked: still adopted.
        server
            .post(&format!("/apps/{}/adopted/release", app.slug))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(adopted(&ctx).await.adopted_container.is_some());
        server
            .post(&format!("/apps/{}/adopted/release", app.slug))
            .form(&[("authenticity_token", t.as_str()), ("confirm", "1")])
            .await;
        let a = apps::Entity::find_by_id(app.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(a.adopted_container.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_coolify_import_adopts_a_ticked_database_instead_of_making_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = fakes(&ctx, &[SHOP_DB]);
        let t = signed_in(&mut server, &ctx).await;
        let base = fake_coolify().await;
        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", base.as_str()),
                ("token", TOKEN),
            ])
            .await;
        let preview = res.header("location").to_str().unwrap().to_string();
        let html = server.get(&preview).await.text();
        assert!(html.contains(&format!("name=\"adopt\" value=\"{SHOP_DB}\"")));
        // Each item names its App, by its own name until told otherwise.
        assert!(html.contains(&format!("name=\"item\" value=\"{SHOP_DB}\"")));
        assert!(html.contains("name=\"app\""));
        let res = server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", SHOP_DB),
                ("adopt", SHOP_DB),
                ("copy", SHOP_DB),
                ("item", SHOP_DB),
                ("app", "stack"),
            ])
            .await;
        res.assert_status_ok();
        let app = adopted(&ctx).await;
        assert_eq!(app.adopted_container.as_deref(), Some(SHOP_DB));
        assert!(app.slug.starts_with("stack-"), "{}", app.slug);
        assert_eq!(
            apps::Entity::find()
                .filter(apps::Column::Kind.eq("postgres"))
                .count(&ctx.db)
                .await
                .unwrap(),
            1,
            "made once, as the adopted one"
        );
        assert!(migration_copies::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
        untouched(&engine);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_plan_offers_adopt_and_apply_adopts_instead_of_making() {
    use serde_json::{json, Value};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let engine = fakes(&ctx, &[SHOP_DB]);
        let t = signed_in(&mut server, &ctx).await;
        let admin = super::api::token(&server, &t, "admin").await;
        let base = fake_coolify().await;
        let res = server
            .post("/api/import-plans")
            .authorization_bearer(&admin)
            .json(&json!({"source": "coolify", "url": base, "token": TOKEN}))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let plan: Value = res.json();
        // On the panel host: no server id.
        assert_eq!(
            plan["adoptable"],
            json!([{"key": SHOP_DB, "server": null}]),
            "{plan}"
        );
        let res = server
            .post(&format!(
                "/api/import-plans/{}/apply",
                plan["id"].as_str().unwrap()
            ))
            .authorization_bearer(&admin)
            .json(&json!({"keys": [SHOP_DB], "adopt": [SHOP_DB], "apps": {SHOP_DB: "stack"}}))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let out: Value = res.json();
        assert_eq!(out["outcomes"][0]["status"], "made", "{out}");
        let app = adopted(&ctx).await;
        assert_eq!(app.adopted_container.as_deref(), Some(SHOP_DB));
        assert_eq!(
            apps::Entity::find()
                .filter(apps::Column::Kind.eq("postgres"))
                .count(&ctx.db)
                .await
                .unwrap(),
            1,
            "made once, as the adopted one"
        );
        untouched(&engine);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_done_page_does_not_call_an_adopted_database_empty() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx, &[SHOP_DB]);
        let t = signed_in(&mut server, &ctx).await;
        let base = fake_coolify().await;
        let res = server
            .post("/settings/import/coolify")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", base.as_str()),
                ("token", TOKEN),
            ])
            .await;
        let preview = res.header("location").to_str().unwrap().to_string();
        let res = server
            .post(&preview)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("pick", SHOP_DB),
                ("adopt", SHOP_DB),
            ])
            .await;
        res.assert_status_ok();
        let html = res.text();
        assert!(!html.contains("database starts empty"), "{html}");
        assert!(html.contains("An adopted database keeps its data"));
    })
    .await;
}
