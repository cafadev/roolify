//! Preview deploys: pull request webhooks open, update and remove a copy
//! of the App; the App page turns them on and lists them.
use std::{collections::BTreeMap, sync::Arc};

use axum_test::TestServer;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    models::_entities::{
        app_groups, app_volumes, apps, deployments, env_vars, group_deployments, group_env_vars,
    },
    proxy::Proxy,
    secrets::SecretKey,
    settings::Settings,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait,
    QueryFilter,
};
use serde_json::json;
use serial_test::serial;

use super::{
    fakes::{fake_engine::FakeEngine, fake_proxy::FakeProxy},
    support::{config, signed_in},
};

fn fakes(ctx: &AppContext) -> (FakeEngine, FakeProxy) {
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    let mut settings = ctx.shared_store.get::<Settings>().unwrap();
    settings.public_ip = Some("203.0.113.7".parse().unwrap());
    ctx.shared_store.insert(settings);
    (engine, proxy)
}

/// A git App "web" on main, webhook secret "s3cret", with an App variable,
/// a variable and a volume of its own. Previews on when `previews`.
async fn web(ctx: &AppContext, previews: bool) -> apps::Model {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let app = apps::ActiveModel {
        slug: Set("web".into()),
        image: Set(String::new()),
        port: Set(3000),
        domain: Set(Some("web.example.com".into())),
        git_url: Set(Some("git@github.com:acme/web.git".into())),
        git_branch: Set(Some("main".into())),
        webhook_secret: Set(Some(key.seal("s3cret"))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut g = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into_active_model();
    g.previews = Set(previews);
    g.update(&ctx.db).await.unwrap();
    group_env_vars::ActiveModel {
        group_id: Set(app.group_id.unwrap()),
        key: Set("SHARED".into()),
        value_sealed: Set(key.seal("1")),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    env_vars::ActiveModel {
        app_id: Set(app.id),
        key: Set("OWN".into()),
        value_sealed: Set(key.seal("2")),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set("/data".into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    app
}

fn github(action: &str, number: i64, base: &str, head_repo: i64) -> Vec<u8> {
    json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "head": {"ref": "feature/login", "sha": "c0ffee", "repo": {"id": head_repo}},
            "base": {"ref": base, "repo": {"id": 7}},
        },
    })
    .to_string()
    .into_bytes()
}

fn pr(action: &str, number: i64) -> Vec<u8> {
    github(action, number, "main", 7)
}

/// POST `body` to web's hook, signed the GitHub way with `secret`.
async fn hook(server: &TestServer, body: Vec<u8>, secret: &str) -> (u16, String) {
    hook_at(server, "web", body, secret).await
}

async fn hook_at(server: &TestServer, slug: &str, body: Vec<u8>, secret: &str) -> (u16, String) {
    let config: loco_rs::config::Webhook =
        serde_json::from_value(json!({"secret": secret})).unwrap();
    let headers = loco_rs::controller::extractor::webhook::sign(
        &config,
        &body,
        chrono::Utc::now().timestamp(),
    );
    let mut req = server.post(&format!("/hooks/{slug}")).bytes(body.into());
    for (k, v) in headers {
        req = req.add_header(k, v);
    }
    let res = req.await;
    (res.status_code().as_u16(), res.text())
}

async fn group(ctx: &AppContext, slug: &str) -> Option<app_groups::Model> {
    app_groups::Entity::find()
        .filter(app_groups::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
}

/// Every App deploy ends, as the worker would have run it.
async fn finish_runs(ctx: &AppContext) {
    group_deployments::Entity::update_many()
        .col_expr(group_deployments::Column::Status, "succeeded".into())
        .exec(&ctx.db)
        .await
        .unwrap();
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, "succeeded".into())
        .exec(&ctx.db)
        .await
        .unwrap();
}

async fn runs(ctx: &AppContext, group_id: i64) -> u64 {
    group_deployments::Entity::find()
        .filter(group_deployments::Column::GroupId.eq(group_id))
        .count(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn pull_request_events_need_a_signature_and_previews_on() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let app = web(&ctx, false).await;
        assert_eq!(hook(&server, pr("opened", 12), "wrong").await.0, 401);
        let (status, body) = hook(&server, pr("opened", 12), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        assert!(body.contains("previews are off"), "{body}");
        assert!(group(&ctx, "web-pr-12").await.is_none());

        let mut g = app_groups::Entity::find_by_id(app.group_id.unwrap())
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        g.previews = Set(true);
        g.update(&ctx.db).await.unwrap();
        // A fork would run a stranger's code with the App's variables.
        let (status, body) = hook(&server, github("opened", 12, "main", 99), "s3cret").await;
        assert_eq!(status, 202);
        assert!(body.contains("fork"), "{body}");
        // A pull request into another branch is not this App's.
        let (status, body) = hook(&server, github("opened", 12, "develop", 7), "s3cret").await;
        assert_eq!(status, 202);
        assert!(body.contains("ignored"), "{body}");
        assert!(group(&ctx, "web-pr-12").await.is_none());
        // An edit changes nothing a preview runs.
        let (status, body) = hook(&server, pr("edited", 12), "s3cret").await;
        assert_eq!(status, 202);
        assert!(body.contains("ignored"), "{body}");
        // The branch lands in git's argv: never an option.
        let evil = json!({"action": "opened", "number": 1, "pull_request": {
            "number": 1, "head": {"ref": "--upload-pack=x", "repo": {"id": 7}},
            "base": {"ref": "main", "repo": {"id": 7}}}})
        .to_string()
        .into_bytes();
        assert_eq!(hook(&server, evil, "s3cret").await.0, 400);
        assert_eq!(app_groups::Entity::find().count(&ctx.db).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_opened_pull_request_deploys_a_copy_of_the_app_from_its_branch() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let app = web(&ctx, true).await;
        let (status, body) = hook(&server, pr("opened", 12), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        let p = group(&ctx, "web-pr-12").await.expect("the preview App");
        assert_eq!((p.preview_of, p.preview_number), (app.group_id, Some(12)));
        assert!(!p.previews);
        let c = apps::Model::find_by_slug(&ctx.db, "web-pr-12")
            .await
            .unwrap()
            .expect("the preview's component");
        assert_eq!(c.group_id, Some(p.id));
        assert_eq!(c.git_url, app.git_url);
        assert_eq!(c.git_branch.as_deref(), Some("feature/login"));
        // No custom domain and no webhook: it lives at its sslip address.
        assert_eq!((c.domain.clone(), c.webhook_secret.clone()), (None, None));
        let own: Vec<String> = env_vars::Entity::find()
            .filter(env_vars::Column::AppId.eq(c.id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|v| v.key)
            .collect();
        assert_eq!(own, ["OWN"]);
        let shared = group_env_vars::Entity::find()
            .filter(group_env_vars::Column::GroupId.eq(p.id))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(shared, 1);
        // Same mount, its own Docker volume: the slug names it.
        let vols = app_volumes::Entity::find()
            .filter(app_volumes::Column::AppId.eq(c.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(vols.len(), 1);
        assert_eq!(
            roolify::models::app_volumes::docker_name(&c.slug, &vols[0].name),
            "roolify-web-pr-12_data"
        );
        assert_eq!(runs(&ctx, p.id).await, 1);
        let d = deployments::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].app_id, d[0].source.as_str()), (c.id, "git"));

        // New commits deploy it again; the main App is never touched.
        assert_eq!(hook(&server, pr("synchronize", 12), "s3cret").await.0, 202);
        assert_eq!(runs(&ctx, p.id).await, 2);
        assert_eq!(runs(&ctx, app.group_id.unwrap()).await, 0);
        let main_deploys = deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(app.id))
            .count(&ctx.db)
            .await
            .unwrap();
        assert_eq!(main_deploys, 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_fourth_preview_waits_until_one_closes() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let _t = signed_in(&mut server, &ctx).await;
        web(&ctx, true).await;
        for n in 1..=4 {
            assert_eq!(hook(&server, pr("opened", n), "s3cret").await.0, 202);
        }
        let fourth = group(&ctx, "web-pr-4").await.unwrap();
        assert_eq!(runs(&ctx, fourth.id).await, 0);
        let page = server.get("/groups/web?view=app").await.text();
        assert!(page.contains("#4"), "{page}");
        assert!(page.contains("3 previews already run"), "{page}");
        // New commits on a waiting preview do not jump the line.
        assert_eq!(hook(&server, pr("synchronize", 4), "s3cret").await.0, 202);
        assert_eq!(runs(&ctx, fourth.id).await, 0);

        finish_runs(&ctx).await;
        let (status, body) = hook(&server, pr("closed", 1), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        assert!(group(&ctx, "web-pr-1").await.is_none());
        assert_eq!(runs(&ctx, fourth.id).await, 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn closing_removes_the_previews_containers_volumes_and_route() {
    request::<App, _, _>(|server, ctx| async move {
        let (engine, proxy) = fakes(&ctx);
        web(&ctx, true).await;
        assert_eq!(hook(&server, pr("opened", 12), "s3cret").await.0, 202);
        for (name, app) in [
            ("roolify-web-1", "web"),
            ("roolify-web-pr-12-2", "web-pr-12"),
        ] {
            engine.add(ContainerSpec {
                name: name.into(),
                labels: BTreeMap::from([("roolify.app".into(), app.into())]),
                ..ContainerSpec::default()
            });
        }
        let preview_id = group(&ctx, "web-pr-12").await.unwrap().id;
        finish_runs(&ctx).await;
        let (status, body) = hook(&server, pr("closed", 12), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        assert_eq!(engine.names(), ["roolify-web-1"]);
        let calls = engine.calls();
        assert!(calls.contains(&format!("remove_network roolify-app-{preview_id}")));
        assert!(calls.contains(&"remove_volume roolify-web-pr-12_data".to_string()));
        assert!(!calls.iter().any(|c| c == "remove_volume roolify-web_data"));
        let configs = proxy.configs();
        assert!(!configs.last().unwrap().to_string().contains("web-pr-12"));
        assert!(group(&ctx, "web-pr-12").await.is_none());
        assert!(apps::Model::find_by_slug(&ctx.db, "web-pr-12")
            .await
            .unwrap()
            .is_none());
        assert!(apps::Model::find_by_slug(&ctx.db, "web")
            .await
            .unwrap()
            .is_some());
        // A second close finds nothing to remove.
        assert_eq!(hook(&server, pr("closed", 12), "s3cret").await.0, 202);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn gitlab_merge_requests_open_and_merge_remove_a_preview() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        web(&ctx, true).await;
        let mr = |action: &str| {
            json!({"object_kind": "merge_request", "object_attributes": {
                "iid": 5, "action": action, "source_branch": "feature/login",
                "target_branch": "main", "source_project_id": 3, "target_project_id": 3}})
            .to_string()
        };
        let res = server
            .post("/hooks/web")
            .add_header("X-Gitlab-Token", "s3cret")
            .bytes(mr("open").into_bytes().into())
            .await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        assert!(group(&ctx, "web-pr-5").await.is_some());
        finish_runs(&ctx).await;
        let res = server
            .post("/hooks/web")
            .add_header("X-Gitlab-Token", "s3cret")
            .bytes(mr("merge").into_bytes().into())
            .await;
        assert_eq!(res.status_code(), 202);
        assert!(group(&ctx, "web-pr-5").await.is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_app_page_turns_previews_on_lists_them_and_removes_them() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let app = web(&ctx, false).await;
        let page = server.get("/groups/web?view=app").await.text();
        assert!(page.contains("name=\"previews\""), "{page}");
        // Previews run the pull request's code with the App's variables.
        assert!(page.contains("DATABASE_URL"), "{page}");
        assert!(page.contains("Turn previews on"), "previews start off");

        let res = server
            .post("/groups/web/previews")
            .form(&[("authenticity_token", t.as_str()), ("previews", "on")])
            .await;
        res.assert_status_see_other();
        assert!(group(&ctx, "web").await.unwrap().previews);
        // Only "on" turns them on: any other value means off.
        for value in ["off", "false", "0", ""] {
            server
                .post("/groups/web/previews")
                .form(&[("authenticity_token", t.as_str()), ("previews", value)])
                .await
                .assert_status_see_other();
            assert!(!group(&ctx, "web").await.unwrap().previews, "{value}");
        }
        for value in ["on", "true", "1"] {
            server
                .post("/groups/web/previews")
                .form(&[("authenticity_token", t.as_str()), ("previews", value)])
                .await
                .assert_status_see_other();
            assert!(group(&ctx, "web").await.unwrap().previews, "{value}");
        }
        assert_eq!(hook(&server, pr("opened", 12), "s3cret").await.0, 202);
        assert_eq!(hook(&server, pr("opened", 13), "s3cret").await.0, 202);
        let page = server.get("/groups/web?view=app").await.text();
        assert!(page.contains("DATABASE_URL"), "the warning stays: {page}");
        assert!(page.contains("#12"), "{page}");
        assert!(page.contains("feature/login"), "{page}");
        assert!(page.contains("queued"), "{page}");
        assert!(
            page.contains("http://web-pr-12.203-0-113-7.sslip.io"),
            "{page}"
        );
        // The preview's own page says what it is and can be removed.
        let p = server.get("/groups/web-pr-12?view=app").await.text();
        assert!(p.contains("Preview of"), "{p}");
        finish_runs(&ctx).await;
        let res = server
            .post("/groups/web-pr-12/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/groups/web?view=app");
        assert!(group(&ctx, "web-pr-12").await.is_none());
        // Only a preview goes this way.
        let res = server
            .post("/groups/web/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);

        // Turning previews off removes the ones left, behind a confirmation.
        let page = server.get("/groups/web?view=app").await.text();
        assert!(page.contains("hx-confirm"), "{page}");
        engine.add(ContainerSpec {
            name: "roolify-web-pr-13-9".into(),
            labels: BTreeMap::from([("roolify.app".into(), "web-pr-13".into())]),
            ..ContainerSpec::default()
        });
        let res = server
            .post("/groups/web/previews")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert!(!group(&ctx, "web").await.unwrap().previews);
        assert!(group(&ctx, "web-pr-13").await.is_none());
        assert!(engine.names().is_empty());
        assert_eq!(
            apps::Entity::find().count(&ctx.db).await.unwrap(),
            1,
            "only {} is left",
            app.slug
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn closing_during_a_deploy_removes_the_preview_when_the_deploy_ends() {
    request::<App, _, _>(|server, ctx| async move {
        let (engine, _) = fakes(&ctx);
        web(&ctx, true).await;
        assert_eq!(hook(&server, pr("opened", 12), "s3cret").await.0, 202);
        // Its App deploy is still queued: the worker owns its objects.
        let (status, body) = hook(&server, pr("closed", 12), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        assert!(body.contains("after"), "{body}");
        let p = group(&ctx, "web-pr-12")
            .await
            .expect("kept until the deploy ends");
        assert!(p.preview_closing);
        assert!(!engine.calls().iter().any(|c| c.starts_with("remove")));
        // Reopened before the deploy ended: it stays.
        assert_eq!(hook(&server, pr("reopened", 12), "s3cret").await.0, 202);
        assert!(!group(&ctx, "web-pr-12").await.unwrap().preview_closing);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn previews_follow_the_apps_first_repository() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let web = web(&ctx, true).await;
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        apps::ActiveModel {
            slug: Set("web-api".into()),
            name: Set(Some("api".into())),
            image: Set(String::new()),
            port: Set(4000),
            git_url: Set(Some("git@github.com:acme/api.git".into())),
            git_branch: Set(Some("main".into())),
            webhook_secret: Set(Some(key.seal("s3cret"))),
            group_id: Set(web.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // Pull request numbers are per repository: api's #12 is not web's.
        let (status, body) = hook_at(&server, "web-api", pr("opened", 12), "s3cret").await;
        assert_eq!(status, 202);
        assert!(body.contains("previews follow"), "{body}");
        assert!(group(&ctx, "web-pr-12").await.is_none());
        assert_eq!(hook(&server, pr("opened", 12), "s3cret").await.0, 202);
        finish_runs(&ctx).await;
        let (_, body) = hook_at(&server, "web-api", pr("closed", 12), "s3cret").await;
        assert!(body.contains("previews follow"), "{body}");
        assert!(group(&ctx, "web-pr-12").await.is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn turning_previews_off_holds_even_when_removal_fails() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, _) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        web(&ctx, true).await;
        assert_eq!(hook(&server, pr("opened", 12), "s3cret").await.0, 202);
        finish_runs(&ctx).await;
        engine.add(ContainerSpec {
            name: "roolify-web-pr-12-2".into(),
            labels: BTreeMap::from([("roolify.app".into(), "web-pr-12".into())]),
            ..ContainerSpec::default()
        });
        engine.fail_remove("docker is down");
        let res = server
            .post("/groups/web/previews")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 500);
        // Off is saved first, so no webhook brings a preview back meanwhile.
        assert!(!group(&ctx, "web").await.unwrap().previews);
        // Docker goes first: the rows stay, and removing again finishes it.
        assert!(group(&ctx, "web-pr-12").await.is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_preview_copies_its_apps_environment_compose_file_and_routing_guards() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let app = web(&ctx, true).await;
        let staging = roolify::models::environments::create(&ctx.db, app.project_id, "staging")
            .await
            .unwrap();
        let mut g = app_groups::Entity::find_by_id(app.group_id.unwrap())
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into_active_model();
        g.environment_id = Set(Some(staging.id));
        // An Admin turned previews on: the App holds an admin's Compose file.
        g.previews_admin = Set(true);
        g.update(&ctx.db).await.unwrap();
        let mut web_row = app.clone().into_active_model();
        web_row.basic_auth_user = Set(Some("team".into()));
        web_row.basic_auth_hash = Set(Some("$2b$10$hash".into()));
        web_row.cpu_limit = Set(Some("0.5".into()));
        web_row.mem_limit = Set(Some("256m".into()));
        web_row.tunnel_token = Set(Some(vec![4, 5, 6]));
        web_row.update(&ctx.db).await.unwrap();
        // Saved by an admin, as written: a copy must keep it byte for byte.
        let compose =
            "services:\n  cache:\n    image: redis\n    volumes: [\"/srv/cache:/data\"]  # host\n";
        apps::ActiveModel {
            slug: Set("web-cache".into()),
            kind: Set("compose".into()),
            image: Set(String::new()),
            port: Set(0),
            compose: Set(Some(compose.into())),
            compose_service: Set(Some("cache".into())),
            group_id: Set(app.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        assert_eq!(hook(&server, pr("opened", 5), "s3cret").await.0, 202);
        let p = group(&ctx, "web-pr-5").await.expect("the preview App");
        assert_eq!(p.environment_id, Some(staging.id));
        let copies = apps::Entity::find()
            .filter(apps::Column::GroupId.eq(p.id))
            .all(&ctx.db)
            .await
            .unwrap();
        let cache = copies.iter().find(|c| c.kind == "compose").unwrap();
        assert_eq!(cache.compose.as_deref(), Some(compose));
        let web = copies.iter().find(|c| c.kind != "compose").unwrap();
        assert_eq!(web.basic_auth_user.as_deref(), Some("team"));
        assert_eq!(web.basic_auth_hash.as_deref(), Some("$2b$10$hash"));
        assert_eq!(web.tunnel_token, None, "a preview never shares the tunnel");
        assert_eq!(
            (web.cpu_limit.as_deref(), web.mem_limit.as_deref()),
            (Some("0.5"), Some("256m"))
        );
    })
    .await;
}

/// web gets an admin's Compose component bound to a host path.
async fn admin_compose_in(ctx: &AppContext, app: &apps::Model) {
    apps::ActiveModel {
        slug: Set("web-cache".into()),
        kind: Set("compose".into()),
        image: Set(String::new()),
        port: Set(0),
        compose: Set(Some(
            "services:\n  cache:\n    image: redis\n    volumes: [\"/srv/cache:/data\"]\n".into(),
        )),
        compose_service: Set(Some("cache".into())),
        group_id: Set(app.group_id),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn previews_of_an_admins_compose_file_need_an_admin() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let app = web(&ctx, false).await;
        admin_compose_in(&ctx, &app).await;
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
        let html = server.get("/groups/web?view=app").await.text();
        let start = html.find("name=\"authenticity_token\" value=\"").unwrap() + 33;
        let t = html[start..].split('"').next().unwrap().to_string();
        let res = server
            .post("/groups/web/previews")
            .form(&[("authenticity_token", t.as_str()), ("previews", "on")])
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(!group(&ctx, "web").await.unwrap().previews);

        // Turned on before the file arrived, or by a non-admin: a pull
        // request opens nothing.
        let mut g = group(&ctx, "web").await.unwrap().into_active_model();
        g.previews = Set(true);
        g.update(&ctx.db).await.unwrap();
        let (status, body) = hook(&server, pr("opened", 7), "s3cret").await;
        assert_eq!(status, 202, "{body}");
        assert!(body.contains("ignored"), "{body}");
        assert!(group(&ctx, "web-pr-7").await.is_none());

        // An Admin turns them on: previews open.
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/groups/web/previews")
            .form(&[("authenticity_token", t.as_str()), ("previews", "on")])
            .await
            .assert_status_see_other();
        assert!(group(&ctx, "web").await.unwrap().previews_admin);
        assert_eq!(hook(&server, pr("opened", 7), "s3cret").await.0, 202);
        assert!(group(&ctx, "web-pr-7").await.is_some());
    })
    .await;
}
