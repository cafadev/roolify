mod support;

use std::{collections::BTreeMap, sync::Arc};
use support::alone::Alone;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::_entities::{apps, deployments},
    status::{self, AppState},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::fake_engine::FakeEngine;

async fn app(ctx: &AppContext, slug: &str) -> apps::Model {
    apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

async fn deployment(ctx: &AppContext, app_id: i64, status: &str, container: Option<&str>) -> i64 {
    deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set(status.into()),
        image: Set("img".into()),
        container_name: Set(container.map(Into::into)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

async fn make_current(ctx: &AppContext, a: &apps::Model, id: i64) {
    let mut row: apps::ActiveModel = a.clone().into();
    row.current_deployment_id = Set(Some(id));
    row.update(&ctx.db).await.unwrap();
}

fn running(engine: &FakeEngine, name: &str, slug: &str) {
    engine.add(ContainerSpec {
        name: name.into(),
        labels: BTreeMap::from([("roolify.app".into(), slug.into())]),
        ..ContainerSpec::default()
    });
}

async fn state_of(ctx: &AppContext, engine: &FakeEngine, slug: &str) -> status::AppStatus {
    let list = apps::Entity::find().all(&ctx.db).await.unwrap();
    let a = list.iter().find(|a| a.slug == slug).unwrap().id;
    status::states(&ctx.db, engine as &dyn Engine, &list)
        .await
        .unwrap()
        .remove(&a)
        .unwrap()
}

#[tokio::test]
#[serial]
async fn states_follow_what_is_serving() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let engine = FakeEngine::default();

    // Never deployed.
    app(ctx, "fresh").await;
    assert_eq!(
        state_of(ctx, &engine, "fresh").await.state,
        AppState::NotDeployed
    );

    // Serving.
    let up = app(ctx, "up").await;
    let d = deployment(ctx, up.id, "succeeded", Some("roolify-up-1")).await;
    make_current(ctx, &up, d).await;
    running(&engine, "roolify-up-1", "up");
    assert_eq!(state_of(ctx, &engine, "up").await.state, AppState::Up);

    // Its container went away.
    let gone = app(ctx, "gone").await;
    let d = deployment(ctx, gone.id, "succeeded", Some("roolify-gone-1")).await;
    make_current(ctx, &gone, d).await;
    assert_eq!(state_of(ctx, &engine, "gone").await.state, AppState::Down);

    // The first deploy failed: nothing ever came up.
    let first = app(ctx, "first").await;
    deployment(ctx, first.id, "failed", None).await;
    assert_eq!(state_of(ctx, &engine, "first").await.state, AppState::Down);

    // A redeploy failed but the previous version still serves.
    let redo = app(ctx, "redo").await;
    let d = deployment(ctx, redo.id, "succeeded", Some("roolify-redo-1")).await;
    make_current(ctx, &redo, d).await;
    running(&engine, "roolify-redo-1", "redo");
    deployment(ctx, redo.id, "failed", None).await;
    assert_eq!(state_of(ctx, &engine, "redo").await.state, AppState::Up);

    // A deploy in progress is reported beside the serving state.
    let busy = deployment(ctx, up.id, "running", None).await;
    let s = state_of(ctx, &engine, "up").await;
    assert_eq!((s.state, s.deploying), (AppState::Up, Some(busy)));

    // Every deployment above was created today.
    let list = apps::Entity::find().all(&ctx.db).await.unwrap();
    let states = status::states(&ctx.db, &engine as &dyn Engine, &list)
        .await
        .unwrap();
    assert_eq!(
        status::summary(&ctx.db, &states)
            .await
            .unwrap()
            .deploys_today,
        6
    );

    // Docker unreachable: unknown, not an error.
    engine.fail_inspect("docker is down");
    assert_eq!(state_of(ctx, &engine, "up").await.state, AppState::Unknown);
}

#[tokio::test]
#[serial]
async fn overview_shows_accent_tiles_only_when_something_happens() {
    request::<App, _, _>(|mut server, ctx| async move {
        let engine = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
        let admin = roolify::models::users::Model::create_admin_with_password(
            &ctx.db,
            &roolify::models::users::RegisterParams {
                email: "ops@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "admin".into(),
            },
        )
        .await
        .unwrap();
        sign_in(&mut server, &ctx, admin.pid.to_string())
            .await
            .unwrap();

        let up = app(&ctx, "up").await;
        let d = deployment(&ctx, up.id, "succeeded", Some("roolify-up-1")).await;
        make_current(&ctx, &up, d).await;
        running(&engine, "roolify-up-1", "up");
        let calm = server.get("/projects").await.text();
        assert!(!calm.contains("alert--run") && !calm.contains("alert--down"));
        assert!(
            calm.contains("1 <span class=\"evh-muted\">/ 1</span>"),
            "apps up / total"
        );

        let gone = app(&ctx, "gone").await;
        let d = deployment(&ctx, gone.id, "succeeded", Some("roolify-gone-1")).await;
        make_current(&ctx, &gone, d).await;
        deployment(&ctx, up.id, "running", None).await;
        let busy = server.get("/tiles").await.text();
        assert_eq!(busy.matches("alert--run").count(), 1);
        assert_eq!(busy.matches("alert--down").count(), 1);
        assert!(busy.contains("1 <span class=\"evh-muted\">/ 2</span>"));
        // The counts lead, then the alerts; projects follow.
        let (alert, stats, projects) = (
            busy.find("alert--down").unwrap(),
            busy.find("<dt>Apps up</dt>").unwrap(),
            busy.find("class=\"projs\"").unwrap(),
        );
        assert!(stats < alert && alert < projects);
        assert!(
            busy.contains("<dt>Apps down</dt><dd class=\"is-bad\">1</dd>"),
            "{busy}"
        );
        assert!(busy.contains("gone is down</b>"), "{busy}");
        assert!(busy.contains("Its container stopped"));
        assert!(busy.contains("Deploying up #"));
        assert!(busy.contains("the previous version is still serving"));
        // The project map carries no alert: the nodes say it.
        let project = server.get("/projects/default/tiles").await.text();
        assert!(!project.contains("alert--down") && !project.contains("alert--run"));
        assert!(project.contains("class=\"node is-public is-down\" href=\"/apps/gone\""));
        assert!(
            project.contains("is-deploying\" href=\"/apps/up\""),
            "{project}"
        );
        // The app's own page carries its alert too.
        let page = server.get("/apps/gone").await.text();
        assert!(page.contains("gone is down</b>"));
        // No link from the App's own page back to itself.
        assert!(!page.contains("class=\"alert-apps\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_hung_docker_does_not_hang_the_page() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let engine = FakeEngine::default();
    for slug in ["a1", "a2", "a3"] {
        let a = app(ctx, slug).await;
        let d = deployment(ctx, a.id, "succeeded", Some(&format!("roolify-{slug}-1"))).await;
        make_current(ctx, &a, d).await;
    }
    engine.slow_inspect(std::time::Duration::from_secs(30));
    let list = apps::Entity::find().all(&ctx.db).await.unwrap();
    let started = std::time::Instant::now();
    let states = status::states(&ctx.db, &engine as &dyn Engine, &list)
        .await
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
    assert!(states.values().all(|s| s.state == AppState::Unknown));
}

#[tokio::test]
#[serial]
async fn project_tiles_check_only_that_projects_apps() {
    request::<App, _, _>(|mut server, ctx| async move {
        let engine = FakeEngine::default();
        ctx.shared_store
            .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
        let admin = roolify::models::users::Model::create_admin_with_password(
            &ctx.db,
            &roolify::models::users::RegisterParams {
                email: "ops@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "admin".into(),
            },
        )
        .await
        .unwrap();
        sign_in(&mut server, &ctx, admin.pid.to_string())
            .await
            .unwrap();
        let shop = roolify::models::_entities::projects::ActiveModel {
            name: Set("Shop".into()),
            slug: Set("shop".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        for (slug, project) in [("in-default", 1), ("in-shop", shop.id)] {
            let a = apps::ActiveModel {
                slug: Set(slug.into()),
                image: Set("img".into()),
                port: Set(80),
                project_id: Set(project),
                ..Default::default()
            }
            .insert_alone(&ctx.db)
            .await
            .unwrap();
            let d = deployment(&ctx, a.id, "succeeded", Some(&format!("roolify-{slug}-1"))).await;
            make_current(&ctx, &a, d).await;
        }
        server.get("/projects/shop/tiles").await.assert_status_ok();
        let checked: Vec<String> = engine
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("is_running"))
            .collect();
        assert_eq!(checked, ["is_running roolify-in-shop-1"]);
        // Polling pauses in a hidden tab.
        let page = server.get("/projects").await.text();
        assert!(page.contains("every 15s [document.visibilityState=='visible']"));
        // State is readable without color.
        assert!(page.contains(">Down</span>"), "{page}");
    })
    .await;
}

async fn failed_at(ctx: &AppContext, app_id: i64, step: Option<&str>, error: Option<&str>) -> i64 {
    deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set("failed".into()),
        image: Set("img".into()),
        step: Set(step.map(Into::into)),
        error: Set(error.map(Into::into)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
#[serial]
async fn alerts_say_why() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let engine = FakeEngine::default();

    // The last deploy went fine; its container is gone. No deploy to blame.
    let gone = app(ctx, "gone").await;
    let d = deployment(ctx, gone.id, "succeeded", Some("roolify-gone-1")).await;
    make_current(ctx, &gone, d).await;
    let s = state_of(ctx, &engine, "gone").await;
    assert_eq!(s.why.as_deref(), Some("Its container stopped."));
    assert_eq!(s.failed_deploy, None);
    assert!(s.serving);

    // The first deploy failed: name it, its step, and the first error line.
    let first = app(ctx, "first").await;
    let id = failed_at(
        ctx,
        first.id,
        Some("pull"),
        Some("pull access denied\nmore"),
    )
    .await;
    let s = state_of(ctx, &engine, "first").await;
    assert_eq!(
        s.why,
        Some(format!("Deploy #{id} failed at Pull: pull access denied"))
    );
    assert_eq!(s.failed_deploy, Some(id));
    assert_eq!(s.latest.unwrap().id, id);

    // Nothing recorded about where or why.
    let bare = app(ctx, "bare").await;
    let id = failed_at(ctx, bare.id, None, None).await;
    let s = state_of(ctx, &engine, "bare").await;
    assert_eq!(s.why, Some(format!("Deploy #{id} failed.")));

    // A leading blank line does not hide the message.
    let blank = app(ctx, "blank").await;
    let id = failed_at(ctx, blank.id, Some("pull"), Some("\n  real cause\n")).await;
    let s = state_of(ctx, &engine, "blank").await;
    assert_eq!(
        s.why,
        Some(format!("Deploy #{id} failed at Pull: real cause"))
    );

    // A huge error is cut.
    let long = app(ctx, "long").await;
    let id = failed_at(ctx, long.id, Some("start"), Some(&"x".repeat(300))).await;
    let why = state_of(ctx, &engine, "long").await.why.unwrap();
    assert!(why.starts_with(&format!("Deploy #{id} failed at Start: x")));
    assert!(why.chars().count() <= 200, "{}", why.len());

    // A deploy in progress names its step; nothing served before it.
    let fresh = app(ctx, "fresh").await;
    deployments::ActiveModel {
        app_id: Set(fresh.id),
        status: Set("running".into()),
        image: Set("img".into()),
        step: Set(Some("health".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let s = state_of(ctx, &engine, "fresh").await;
    assert_eq!(s.step.as_deref(), Some("Health"));
    assert!(!s.serving);
    assert_eq!(s.why, None);
}

async fn run(ctx: &AppContext, app_id: i64, status: &str) -> i64 {
    deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set(status.into()),
        image: Set("img".into()),
        source: Set("schedule".into()),
        error: Set((status == "failed").then(|| "job nightly exited 1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

#[tokio::test]
#[serial]
async fn a_job_reads_from_its_last_finished_run_and_runs_are_not_deploys() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let engine = FakeEngine::default();
    let job = apps::ActiveModel {
        slug: Set("nightly".into()),
        image: Set(String::new()),
        port: Set(0),
        role: Set("job".into()),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
    .id;
    let id = state_of(ctx, &engine, "nightly").await;
    assert_eq!(id.state, AppState::NotDeployed);

    let failed = run(ctx, job, "failed").await;
    let s = state_of(ctx, &engine, "nightly").await;
    assert_eq!(s.state, AppState::Down);
    assert_eq!(
        s.why,
        Some(format!("Run #{failed} failed: job nightly exited 1"))
    );

    // The next run worked: the job is fine again.
    run(ctx, job, "succeeded").await;
    run(ctx, job, "skipped").await;
    let busy = run(ctx, job, "running").await;
    let s = state_of(ctx, &engine, "nightly").await;
    assert_eq!((s.state, s.why, s.deploying), (AppState::Up, None, None));
    assert_eq!(s.latest.map(|l| l.id), Some(busy));

    let list = apps::Entity::find().all(&ctx.db).await.unwrap();
    let states = status::states(&ctx.db, &engine as &dyn Engine, &list)
        .await
        .unwrap();
    assert_eq!(
        status::summary(&ctx.db, &states)
            .await
            .unwrap()
            .deploys_today,
        0
    );
}
