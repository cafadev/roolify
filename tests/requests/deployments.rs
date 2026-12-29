use super::fakes as support;
use super::fakes::alone::Alone;

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    engine::{ContainerSpec, Engine},
    loghub::{LogEvent, LogHub},
    models::{
        _entities::{apps, deployments, env_vars},
        deployment_logs,
        deployments::{Status, Step},
    },
    proxy::Proxy,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
};
use serial_test::serial;
use support::{fake_engine::FakeEngine, fake_proxy::FakeProxy};

use super::support::{config, signed_in};

fn fakes(ctx: &AppContext) -> (FakeEngine, FakeProxy) {
    let engine = FakeEngine::default();
    let proxy = FakeProxy::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(engine.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Proxy>>(Arc::new(proxy.clone()));
    (engine, proxy)
}

async fn blog(ctx: &AppContext) -> apps::Model {
    apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("traefik/whoami:v1.11.0".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

async fn deployment(ctx: &AppContext, app_id: i64, status: &str, lines: &[&str]) -> i64 {
    let d = deployments::ActiveModel {
        app_id: Set(app_id),
        status: Set(status.into()),
        image: Set("traefik/whoami:v1.11.0".into()),
        container_name: Set(Some("roolify-blog-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    for l in lines {
        deployment_logs::append(&ctx.db, d.id, l).await.unwrap();
    }
    d.id
}

/// `(id, data)` of each unnamed SSE event, plus the names of named events.
fn events(body: &str) -> (Vec<(Option<String>, String)>, Vec<String>) {
    let (mut unnamed, mut named) = (Vec::new(), Vec::new());
    for block in body.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let (mut id, mut name, mut data) = (None, None, Vec::new());
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("id: ") {
                id = Some(v.to_string());
            } else if let Some(v) = line.strip_prefix("event: ") {
                name = Some(v.to_string());
            } else if let Some(v) = line.strip_prefix("data: ") {
                data.push(v);
            }
        }
        match name {
            Some(n) => named.push(n),
            None if !data.is_empty() => unnamed.push((id, data.join("\n"))),
            None => {}
        }
    }
    (unnamed, named)
}

fn line_ids(body: &str) -> Vec<String> {
    events(body)
        .0
        .into_iter()
        .filter_map(|(id, _)| id)
        .collect()
}

#[tokio::test]
#[serial]
async fn deploy_button_queues_one_deployment() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        let res = server
            .post("/apps/blog/deploy")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/deployments/1");
        let d = deployments::Entity::find_by_id(1)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (d.status.as_str(), d.image.as_str()),
            ("queued", "traefik/whoami:v1.11.0")
        );
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 1);
        let page = server.get("/deployments/1").await;
        page.assert_status_ok();
        assert!(page
            .text()
            .contains("hx-sse:connect=\"/deployments/1/stream?after=0\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn stream_replays_after_seq_without_duplicates() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "succeeded", &["1", "2", "3", "4", "5"]).await;
        let body = server
            .get(&format!("/deployments/{id}/stream?after=3"))
            .await
            .text();
        assert_eq!(line_ids(&body), ["4", "5"]);
        let body = server
            .get(&format!("/deployments/{id}/stream"))
            .add_header("Last-Event-ID", "3")
            .await
            .text();
        assert_eq!(line_ids(&body), ["4", "5"]);
        // hx-sse reconnects to the page's ?after= URL and sends the newer
        // Last-Event-ID: the newer one wins.
        let body = server
            .get(&format!("/deployments/{id}/stream?after=1"))
            .add_header("Last-Event-ID", "3")
            .await
            .text();
        assert_eq!(line_ids(&body), ["4", "5"]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn stream_escapes_html() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "succeeded", &["<script>alert(1)</script>"]).await;
        let body = server
            .get(&format!("/deployments/{id}/stream"))
            .await
            .text();
        assert!(body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!body.contains("<script>"));
        let page = server.get(&format!("/deployments/{id}")).await.text();
        assert!(!page.contains("<script>alert"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn finished_deployment_stream_ends_with_done() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "failed", &["a", "b"]).await;
        let body = server
            .get(&format!("/deployments/{id}/stream"))
            .await
            .text();
        let (unnamed, named) = events(&body);
        assert_eq!(line_ids(&body), ["1", "2"]);
        assert!(unnamed
            .iter()
            .any(|(_, d)| d.contains("id=\"status\"") && d.contains("failed")));
        assert_eq!(named, ["done"]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn live_lines_arrive_after_replay() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "running", &["1", "2"]).await;
        let hub = ctx.shared_store.get::<LogHub>().unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            hub.publish(
                id,
                LogEvent::Line {
                    seq: 2,
                    text: "2".into(),
                },
            ); // already replayed
            hub.publish(
                id,
                LogEvent::Line {
                    seq: 3,
                    text: "3".into(),
                },
            );
            hub.publish(
                id,
                LogEvent::Line {
                    seq: 3,
                    text: "3".into(),
                },
            ); // duplicate
            hub.publish(id, LogEvent::Status(Status::Succeeded));
        });
        let body = server
            .get(&format!("/deployments/{id}/stream?after=1"))
            .await
            .text();
        assert_eq!(line_ids(&body), ["2", "3"]);
        assert_eq!(events(&body).1, ["done"]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn delete_removes_containers_route_and_rows() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (engine, proxy) = fakes(&ctx);
        let t = signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        deployment(&ctx, app.id, "succeeded", &["x"]).await;
        env_vars::ActiveModel {
            app_id: Set(app.id),
            key: Set("K".into()),
            value_sealed: Set(vec![1, 2, 3]),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        for name in ["roolify-blog-1", "roolify-blog-2"] {
            engine.add(ContainerSpec {
                name: name.into(),
                labels: BTreeMap::from([("roolify.app".into(), "blog".into())]),
                ..ContainerSpec::default()
            });
        }
        let res = server
            .post("/apps/blog/delete")
            .add_header("HX-Request", "true")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_ok();
        assert_eq!(res.header("hx-redirect"), "/apps");
        assert!(engine.names().is_empty());
        let configs = proxy.configs();
        assert_eq!(configs.len(), 1);
        assert!(!configs[0].to_string().contains("blog"));
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
        assert_eq!(env_vars::Entity::find().count(&ctx.db).await.unwrap(), 0);
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn failed_deployment_shows_the_failed_step() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(
            &ctx,
            app.id,
            "failed",
            &["==> pull img", "error: manifest unknown"],
        )
        .await;
        let mut row: deployments::ActiveModel = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.step = Set(Some("pull".into()));
        row.update(&ctx.db).await.unwrap();
        let page = server.get(&format!("/deployments/{id}")).await.text();
        assert!(
            page.contains("data-step=\"pull\" data-state=\"failed\""),
            "{page}"
        );
        assert!(page.contains("data-step=\"start\" data-state=\"pending\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn stream_sends_step_tiles_on_step_change() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "running", &["==> pull img"]).await;
        let hub = ctx.shared_store.get::<LogHub>().unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            hub.publish(id, LogEvent::Step(Step::Health));
            hub.publish(id, LogEvent::Status(Status::Succeeded));
        });
        let body = server
            .get(&format!("/deployments/{id}/stream?after=1"))
            .await
            .text();
        assert!(body.contains("id=\"steps\" hx-swap-oob=\"true\""), "{body}");
        assert!(body.contains("data-step=\"start\" data-state=\"done\""));
        assert!(body.contains("data-step=\"health\" data-state=\"current\""));
        // The finished status renders every step done.
        assert!(body.contains("data-step=\"cleanup\" data-state=\"done\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn removed_deployments_index_is_gone() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        server.get("/deployments").await.assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn app_sections_live_in_the_app_bar() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "succeeded", &[]).await;
        for (url, current) in [
            ("/apps/blog", "/apps/blog"),
            ("/apps/blog/deployments", "/apps/blog/deployments"),
            ("/apps/blog/environment", "/apps/blog/environment"),
            ("/apps/blog/settings", "/apps/blog/settings"),
            (
                &format!("/deployments/{id}") as &str,
                "/apps/blog/deployments",
            ),
        ] {
            let page = server.get(url).await;
            page.assert_status_ok();
            let body = page.text();
            assert!(body.contains("class=\"evh-tabs\""), "{url}: no app bar");
            assert!(
                body.contains(&format!("aria-current=\"page\" href=\"{current}\"")),
                "{url}: {current} not current"
            );
            assert!(
                body.contains("href=\"/projects/default\""),
                "{url}: no way back"
            );
        }
        // Outside an app there is no app bar.
        assert!(!server
            .get("/projects")
            .await
            .text()
            .contains("class=\"evh-tabs\""));
        server
            .get("/apps/nope/settings")
            .await
            .assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deploy_history_shows_duration_and_failed_step() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "failed", &[]).await;
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let started = d.created_at;
        let mut row: deployments::ActiveModel = d.into();
        row.step = Set(Some("pull".into()));
        row.finished_at = Set(Some(started + chrono::Duration::seconds(75)));
        row.update(&ctx.db).await.unwrap();
        deployment(&ctx, app.id, "running", &[]).await;
        let body = server.get("/apps/blog/deployments").await.text();
        assert!(body.contains("1 min 15 s"), "duration");
        assert!(body.contains("failed at Pull"), "failed step");
        assert!(body.contains("id=\"steps\""), "running deploy steps on top");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_git_deploy_shows_clone_and_build_steps() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let app = blog(&ctx).await;
        let id = deployment(&ctx, app.id, "running", &[]).await;
        let d = deployments::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut row: deployments::ActiveModel = d.into();
        row.source = Set("git".into());
        row.step = Set(Some("build".into()));
        row.update(&ctx.db).await.unwrap();
        let body = server.get(&format!("/deployments/{id}")).await.text();
        assert!(body.contains("data-step=\"clone\" data-state=\"done\""));
        assert!(body.contains("data-step=\"build\" data-state=\"current\""));
        assert!(!body.contains("data-step=\"pull\""));
    })
    .await;
}

fn with_token<'a>(t: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", t)];
    f.extend_from_slice(fields);
    f
}

#[tokio::test]
#[serial]
async fn a_git_app_needs_a_repository() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        super::support::app(&ctx, "web").await;
        fakes(&ctx);
        let bad = server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "web"),
                    ("name", "site"),
                    ("source", "git"),
                    ("port", "3000"),
                ],
            ))
            .await;
        assert!(bad.text().contains("Repository is required."));
        for (url, branch, msg) in [
            (
                "https://me:ghp_token@github.com/acme/web.git",
                "main",
                "Use a deploy key",
            ),
            ("https://github.com/acme/web.git", "-x", "Use a branch name"),
            (
                "https://github.com/acme/web.git",
                "a..b",
                "Use a branch name",
            ),
        ] {
            let res = server
                .post("/apps")
                .form(&with_token(
                    &t,
                    &[
                        ("group", "web"),
                        ("name", "site"),
                        ("source", "git"),
                        ("git_url", url),
                        ("git_branch", branch),
                        ("port", "3000"),
                    ],
                ))
                .await;
            assert!(res.text().contains(msg), "{url} {branch}");
        }
        server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "web"),
                    ("name", "site"),
                    ("source", "git"),
                    ("git_url", "https://github.com/acme/web.git"),
                    ("port", "3000"),
                ],
            ))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            app.git_url.as_deref(),
            Some("https://github.com/acme/web.git")
        );
        assert_eq!(app.git_branch.as_deref(), Some("main"));
        assert_eq!(app.image, "");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn editing_an_app_updates_it_and_its_route() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (_, proxy) = fakes(&ctx);
        blog(&ctx).await;
        apps::ActiveModel {
            slug: Set("other".into()),
            image: Set("img".into()),
            port: Set(80),
            domain: Set(Some("taken.example.com".into())),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let taken = server
            .post("/apps/blog/settings")
            .form(&with_token(
                &t,
                &[
                    ("image", "img:2"),
                    ("port", "8080"),
                    ("domain", "taken.example.com"),
                ],
            ))
            .await;
        assert!(taken
            .text()
            .contains("taken.example.com is already used by other."));
        let before = proxy.configs().len();
        let res = server
            .post("/apps/blog/settings")
            .form(&with_token(
                &t,
                &[
                    ("image", "img:2"),
                    ("port", "8080"),
                    ("domain", "blog.example.com"),
                ],
            ))
            .await;
        res.assert_status_see_other();
        let app = apps::Entity::find()
            .filter(apps::Column::Slug.eq("blog"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((app.image.as_str(), app.port), ("img:2", 8080));
        assert_eq!(app.domain.as_deref(), Some("blog.example.com"));
        assert!(
            proxy.configs().len() > before,
            "the new domain reached Caddy"
        );
        let page = server.get("/apps/blog/settings").await.text();
        assert!(page.contains("value=\"img:2\""));
    })
    .await;
}

/// A git app "web" on branch main with webhook secret "s3cret".
async fn git_app(ctx: &AppContext) -> apps::Model {
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    apps::ActiveModel {
        slug: Set("web".into()),
        image: Set(String::new()),
        port: Set(3000),
        git_url: Set(Some("git@github.com:acme/web.git".into())),
        git_branch: Set(Some("main".into())),
        webhook_secret: Set(Some(key.seal("s3cret"))),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

const SHA: &str = "c0ffee1234c0ffee1234c0ffee1234c0ffee1234";

fn push(branch: &str) -> Vec<u8> {
    serde_json::json!({"ref": format!("refs/heads/{branch}"), "after": SHA})
        .to_string()
        .into_bytes()
}

fn github_headers(body: &[u8], secret: &str) -> Vec<(String, String)> {
    let config: loco_rs::config::Webhook =
        serde_json::from_value(serde_json::json!({"secret": secret})).unwrap();
    loco_rs::controller::extractor::webhook::sign(&config, body, chrono::Utc::now().timestamp())
}

async fn deploys(ctx: &AppContext) -> Vec<deployments::Model> {
    deployments::Entity::find().all(&ctx.db).await.unwrap()
}

#[tokio::test]
#[serial]
async fn a_signed_push_deploys_the_pushed_commit() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        git_app(&ctx).await;
        let body = push("main");
        let mut req = server.post("/hooks/web").bytes(body.clone().into());
        for (k, v) in github_headers(&body, "s3cret") {
            req = req.add_header(k, v);
        }
        let res = req.await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        let d = deploys(&ctx).await;
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].source.as_str(), d[0].commit_sha.as_deref()),
            ("git", Some(SHA))
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn webhooks_refuse_bad_signatures_and_ignore_other_branches() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        git_app(&ctx).await;
        let body = push("main");
        let mut bad = server.post("/hooks/web").bytes(body.clone().into());
        for (k, v) in github_headers(&body, "wrong") {
            bad = bad.add_header(k, v);
        }
        assert_eq!(bad.await.status_code(), 401);
        assert_eq!(
            server
                .post("/hooks/web")
                .bytes(body.clone().into())
                .await
                .status_code(),
            401
        );

        let other = push("feature");
        let mut req = server.post("/hooks/web").bytes(other.clone().into());
        for (k, v) in github_headers(&other, "s3cret") {
            req = req.add_header(k, v);
        }
        let res = req.await;
        assert_eq!(res.status_code(), 202);
        assert!(res.text().contains("ignored"));
        assert!(deploys(&ctx).await.is_empty());

        // A commit must look like a commit: never a git option.
        let evil =
            serde_json::json!({"ref": "refs/heads/main", "after": "--upload-pack=touch /tmp/x"})
                .to_string();
        let res = server
            .post("/hooks/web")
            .add_header("X-Gitlab-Token", "s3cret")
            .bytes(evil.into_bytes().into())
            .await;
        assert_eq!(res.status_code(), 400);
        assert!(deploys(&ctx).await.is_empty());

        // GitLab sends the secret itself.
        let res = server
            .post("/hooks/web")
            .add_header("X-Gitlab-Token", "s3cret")
            .bytes(body.clone().into())
            .await;
        assert_eq!(res.status_code(), 202);
        assert_eq!(deploys(&ctx).await.len(), 1);

        // An image app has no webhook.
        blog(&ctx).await;
        let res = server
            .post("/hooks/blog")
            .add_header("X-Gitlab-Token", "s3cret")
            .bytes(body.into())
            .await;
        assert_eq!(res.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_git_app_gets_a_deploy_key_and_a_secret_shown_once() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        super::support::app(&ctx, "web").await;
        fakes(&ctx);
        let builder = support::fake_builder::FakeBuilder::default();
        ctx.shared_store
            .insert::<Arc<dyn roolify::builder::Builder>>(Arc::new(builder.clone()));
        server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "web"),
                    ("name", "site"),
                    ("source", "git"),
                    ("git_url", "git@github.com:acme/web.git"),
                    ("port", "3000"),
                ],
            ))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert!(app.deploy_key.is_some() && app.webhook_secret.is_some());
        let page = server.get("/apps/web-site/settings").await.text();
        assert!(page.contains("ssh-ed25519 AAAAfake roolify-web-site"));
        assert!(page.contains("/hooks/web-site"));
        let res = server
            .post("/apps/web-site/webhook-secret")
            .form(&with_token(&t, &[]))
            .await;
        res.assert_status_ok();
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        let secret = key.open(app.webhook_secret.as_deref().unwrap()).unwrap();
        assert!(
            res.text().contains(&secret),
            "shown once, right after rotating"
        );
        assert!(!server
            .get("/apps/web-site/settings")
            .await
            .text()
            .contains(&secret));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn rolls_back_to_an_earlier_image_still_on_disk() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let (engine, _) = fakes(&ctx);
        let app = blog(&ctx).await;
        let old = deployment(&ctx, app.id, "succeeded", &[]).await;
        let live = deployment(&ctx, app.id, "succeeded", &[]).await;
        let mut a: apps::ActiveModel = app.clone().into();
        a.current_deployment_id = Set(Some(live));
        a.update(&ctx.db).await.unwrap();

        let page = server.get("/apps/blog/deployments").await.text();
        assert!(page.contains(&format!("action=\"/deployments/{old}/rollback\"")));
        assert!(!page.contains(&format!("action=\"/deployments/{live}/rollback\"")));
        assert!(page.contains("Live"));

        let res = server
            .post(&format!("/deployments/{old}/rollback"))
            .form(&with_token(&t, &[]))
            .await;
        res.assert_status_see_other();
        let all = deploys(&ctx).await;
        let back = all.last().unwrap();
        assert_eq!(
            (back.source.as_str(), back.status.as_str()),
            ("rollback", "queued")
        );
        assert_eq!(back.image, "traefik/whoami:v1.11.0");
        assert_eq!(res.header("location"), format!("/deployments/{}", back.id));

        engine.prune_image("traefik/whoami:v1.11.0");
        let res = server
            .post(&format!("/deployments/{old}/rollback"))
            .form(&with_token(&t, &[]))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("That image was pruned; redeploy instead."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_one_click_postgres_runs_private_with_its_own_volume() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        super::support::app(&ctx, "shop").await;
        let (_, proxy) = fakes(&ctx);
        let form = server.get("/projects/default/databases/new").await.text();
        assert!(form.contains("PostgreSQL") && form.contains("Redis"));
        let res = server
            .post("/databases")
            .form(&with_token(
                &t,
                &[
                    ("group", "shop"),
                    ("slug", "db"),
                    ("kind", "postgres"),
                    ("project_id", "1"),
                ],
            ))
            .await;
        res.assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            (app.kind.as_str(), app.image.as_str(), app.port),
            ("postgres", "postgres:17-alpine", 5432)
        );
        let vols = roolify::models::app_volumes::for_app(&ctx.db, app.id)
            .await
            .unwrap();
        assert_eq!(vols[0].mount_path, "/var/lib/postgresql/data");
        let env = env_vars::Entity::find().all(&ctx.db).await.unwrap();
        assert!(env.iter().any(|e| e.key == "POSTGRES_PASSWORD"));
        assert_eq!(deploys(&ctx).await.len(), 1, "the first deploy is queued");

        // Live, it still gets no public route.
        let d = deploys(&ctx).await[0].clone();
        let mut row: deployments::ActiveModel = d.clone().into();
        row.container_name = Set(Some("roolify-shop-db-1".into()));
        row.status = Set("succeeded".into());
        row.update(&ctx.db).await.unwrap();
        let mut a: apps::ActiveModel = app.clone().into();
        a.current_deployment_id = Set(Some(d.id));
        a.update(&ctx.db).await.unwrap();
        let settings = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap();
        roolify::proxy::sync(&ctx.db, &settings, &proxy, None)
            .await
            .unwrap();
        assert!(!proxy
            .configs()
            .last()
            .unwrap()
            .to_string()
            .contains("roolify-shop-db-1"));

        // The password shows only on request.
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let pw = key
            .open(
                &env.iter()
                    .find(|e| e.key == "POSTGRES_PASSWORD")
                    .unwrap()
                    .value_sealed,
            )
            .unwrap();
        let page = server.get("/apps/shop-db").await.text();
        assert!(page.contains("postgres://postgres:••••@shop-db:5432/postgres"));
        assert!(!page.contains(&pw));
        let shown = server
            .post("/apps/shop-db/reveal")
            .form(&with_token(&t, &[]))
            .await;
        assert!(shown
            .text()
            .contains(&format!("postgres://postgres:{pw}@shop-db:5432/postgres")));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_compose_app_is_created_checked_and_taken_down() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        super::support::app(&ctx, "stack").await;
        fakes(&ctx);
        let compose = support::fake_compose::FakeCompose::default();
        ctx.shared_store
            .insert::<Arc<dyn roolify::compose::Compose>>(Arc::new(compose.clone()));
        let yaml = "services:\n  web:\n    image: nginx:alpine\n";
        let bad = server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "stack"),
                    ("name", "file"),
                    ("source", "compose"),
                    ("compose", yaml),
                    ("compose_service", "api"),
                    ("port", "80"),
                ],
            ))
            .await;
        assert!(bad.text().contains("api is not a service in the file."));
        server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "stack"),
                    ("name", "file"),
                    ("source", "compose"),
                    ("compose", yaml),
                    ("compose_service", "web"),
                    ("port", "80"),
                ],
            ))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            (app.kind.as_str(), app.compose_service.as_deref()),
            ("compose", Some("web"))
        );
        let page = server.get("/apps/stack-file/settings").await.text();
        assert!(page.contains("nginx:alpine"), "the file is editable");
        // Compose and Backups have no Storage tile: compose volumes are its own.
        assert!(!page.contains("id=\"storage\""));
        // Never deployed: no files to run down with, and deleting still works.
        server
            .post("/apps/stack-file/delete")
            .form(&with_token(&t, &[]))
            .await
            .assert_status_see_other();
        assert!(apps::Entity::find().all(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn backups_are_set_up_run_and_restored_from_the_pages() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        // Without a bucket, the page says where to set one up.
        super::support::database(&server, &ctx, "db", "postgres").await;
        assert!(server
            .get("/apps/db/settings")
            .await
            .text()
            .contains("Set up the backup bucket"));

        server
            .post("/settings/backups/target")
            .form(&with_token(
                &t,
                &[
                    ("endpoint", "https://s3.example.com"),
                    ("bucket", "b"),
                    ("access_key", "AK"),
                    ("secret", "SK-s3cr3t"),
                ],
            ))
            .await
            .assert_status_see_other();
        let settings = server.get("/settings/backups").await.text();
        assert!(settings.contains("https://s3.example.com") && !settings.contains("SK-s3cr3t"));

        // From here on, an in-memory bucket and a fake dumper.
        let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
        ctx.shared_store.insert(roolify::backup::TestStore(op));
        let dumper = support::fake_dumper::FakeDumper::default();
        ctx.shared_store
            .insert::<Arc<dyn roolify::backup::Dumper>>(Arc::new(dumper.clone()));
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        let d = deploys(&ctx).await[0].clone();
        let mut row: deployments::ActiveModel = d.clone().into();
        row.container_name = Set(Some("roolify-db-1".into()));
        row.status = Set("succeeded".into());
        row.update(&ctx.db).await.unwrap();
        let mut a: apps::ActiveModel = app.into();
        a.current_deployment_id = Set(Some(d.id));
        a.update(&ctx.db).await.unwrap();

        server
            .post("/backups/schedule")
            .form(&with_token(
                &t,
                &[
                    ("app", "db"),
                    ("time", "04:30"),
                    ("keep", "3"),
                    ("enabled", "on"),
                ],
            ))
            .await
            .assert_status_see_other();
        let job = roolify::controllers::backups::job_for(&ctx.db, Some(1))
            .await
            .unwrap();
        assert_eq!(
            (job.hour, job.minute, job.keep, job.enabled),
            (4, 30, 3, true)
        );

        assert_eq!(job.drill_days, 30, "drills are on, monthly, by default");
        let bad = server
            .post("/backups/schedule")
            .form(&with_token(
                &t,
                &[
                    ("app", "db"),
                    ("time", "04:30"),
                    ("keep", "3"),
                    ("drill_days", "400"),
                ],
            ))
            .await;
        assert_eq!(bad.status_code(), 400);
        // No backup yet: nothing to drill, and no button for it.
        assert!(!server
            .get("/apps/db/settings")
            .await
            .text()
            .contains("Drill now"));
        let none = server
            .post("/backups/drill")
            .form(&with_token(&t, &[("app", "db")]))
            .await;
        assert_eq!(none.status_code(), 400);

        let b = roolify::backup::run(&ctx, &job).await.unwrap();
        let page = server.get("/apps/db/settings").await.text();
        assert!(page.contains(&format!("action=\"/backups/{}/restore\"", b.id)));
        assert!(page.contains("Restore drill:") && page.contains("not run yet"));
        server
            .post("/backups/drill")
            .form(&with_token(&t, &[("app", "db")]))
            .await
            .assert_status_see_other();
        let drilled = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let j = roolify::controllers::backups::job_for(&ctx.db, Some(1))
                    .await
                    .unwrap();
                if j.drill_status.as_deref().is_some_and(|s| s != "running") {
                    return j;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            drilled.drill_status.as_deref(),
            Some("passed"),
            "{:?}",
            drilled.drill_note
        );
        let page = server.get("/apps/db/settings").await.text();
        assert!(
            page.contains("passed") && page.contains("3 tables"),
            "{page}"
        );

        let wrong = server
            .post(&format!("/backups/{}/restore", b.id))
            .form(&with_token(&t, &[("confirm", "nope")]))
            .await;
        assert_eq!(wrong.status_code(), 422);
        assert!(wrong.text().contains("Type db to restore this backup."));
        // While a restore of db runs, a second one is refused and nothing
        // is touched.
        let calls = dumper.calls().len();
        let db_id = b.job_id;
        let app_id = roolify::models::_entities::backup_jobs::Entity::find_by_id(db_id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .app_id
            .unwrap();
        let running = roolify::backup::Restoring::begin(app_id).unwrap();
        let second = server
            .post(&format!("/backups/{}/restore", b.id))
            .form(&with_token(&t, &[("confirm", "db")]))
            .await;
        assert_eq!(second.status_code(), 422);
        assert!(second
            .text()
            .contains("A restore is already running for db."));
        assert_eq!(dumper.calls().len(), calls);
        drop(running);
        server
            .post(&format!("/backups/{}/restore", b.id))
            .form(&with_token(&t, &[("confirm", "db")]))
            .await
            .assert_status_see_other();
        assert!(dumper
            .calls()
            .last()
            .unwrap()
            .starts_with("restore_db roolify-db-1 postgres"));

        // A request dropped mid-restore (Stop, reload) does not free the
        // component: the restore runs on, and frees it when it ends.
        let hold = Arc::new(tokio::sync::Notify::new());
        *dumper.hold.lock().unwrap() = Some(hold.clone());
        let calls = dumper.calls().len();
        let claim = roolify::backup::Restoring::begin(app_id).unwrap();
        let request = roolify::backup::restore_detached(&ctx, b.id, claim);
        assert!(tokio::time::timeout(Duration::from_millis(200), request)
            .await
            .is_err());
        assert!(
            roolify::backup::Restoring::begin(app_id).is_none(),
            "the claim outlives the dropped request"
        );
        hold.notify_one();
        let freed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(c) = roolify::backup::Restoring::begin(app_id) {
                    return c;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the restore ends and frees the component");
        drop(freed);
        assert_eq!(dumper.calls().len(), calls + 1, "the restore finished");
    })
    .await;
}

/// Send `body` to web's hook, signed the way GitHub signs.
async fn signed_push(
    server: &axum_test::TestServer,
    body: &serde_json::Value,
) -> axum_test::TestResponse {
    let body = body.to_string().into_bytes();
    let mut req = server.post("/hooks/web").bytes(body.clone().into());
    for (k, v) in github_headers(&body, "s3cret") {
        req = req.add_header(k, v);
    }
    req.await
}

fn push_touching(files: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "ref": "refs/heads/main",
        "after": SHA,
        "commits": [{"added": [], "modified": files, "removed": []}],
    })
}

#[tokio::test]
#[serial]
async fn a_push_outside_the_watch_paths_is_recorded_as_skipped() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let mut a: apps::ActiveModel = git_app(&ctx).await.into();
        a.watch_paths = Set(Some("services/api/**\nlibs/shared\n*.lock".into()));
        a.update(&ctx.db).await.unwrap();

        let res = signed_push(&server, &push_touching(&["docs/readme.md", "web/src/a.ts"])).await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        assert!(res.text().contains("skipped"), "{}", res.text());
        let d = deploys(&ctx).await;
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].status.as_str(), d[0].commit_sha.as_deref()),
            ("skipped", Some(SHA))
        );
        assert!(d[0].finished_at.is_some());

        // A glob, a folder named plainly, and a root file pattern each count.
        for files in [
            &["services/api/cmd/main.go"][..],
            &["libs/shared/x.rs"],
            &["Cargo.lock"],
        ] {
            signed_push(&server, &push_touching(files)).await;
        }
        // A removed file is a change too.
        signed_push(
            &server,
            &serde_json::json!({"ref": "refs/heads/main", "after": SHA,
                "commits": [{"removed": ["services/api/old.go"]}]}),
        )
        .await;
        let statuses: Vec<String> = deploys(&ctx).await.into_iter().map(|d| d.status).collect();
        assert_eq!(
            statuses,
            ["skipped", "queued", "queued", "queued", "queued"]
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_push_without_a_full_file_list_deploys() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        let mut a: apps::ActiveModel = git_app(&ctx).await.into();
        a.watch_paths = Set(Some("services/api/**".into()));
        a.update(&ctx.db).await.unwrap();
        // No commits at all.
        signed_push(
            &server,
            &serde_json::json!({"ref": "refs/heads/main", "after": SHA}),
        )
        .await;
        // A commit with no file lists.
        signed_push(
            &server,
            &serde_json::json!({"ref": "refs/heads/main", "after": SHA, "commits": [{"id": SHA}]}),
        )
        .await;
        // GitLab lists 20 commits of a longer push: the rest are unknown.
        let mut gitlab = push_touching(&["docs/a.md"]);
        gitlab["total_commits_count"] = serde_json::json!(40);
        signed_push(&server, &gitlab).await;
        // A force push lists only its new commits, not what it dropped.
        let mut forced = push_touching(&["docs/a.md"]);
        forced["forced"] = serde_json::json!(true);
        signed_push(&server, &forced).await;
        // A new branch's commits are compared to nothing.
        let mut created = push_touching(&["docs/a.md"]);
        created["created"] = serde_json::json!(true);
        signed_push(&server, &created).await;
        // Gitea and Forgejo flag no new branch: an all-zero before says so.
        let mut fresh = push_touching(&["docs/a.md"]);
        fresh["before"] = serde_json::json!("0".repeat(40));
        signed_push(&server, &fresh).await;
        // GitHub stops listing at 2048 commits and gives no total.
        let one = serde_json::json!({"added": [], "modified": ["docs/a.md"], "removed": []});
        let mut long = push_touching(&[]);
        long["commits"] = serde_json::Value::Array(vec![one; 2048]);
        signed_push(&server, &long).await;
        let statuses: Vec<String> = deploys(&ctx).await.into_iter().map(|d| d.status).collect();
        assert_eq!(statuses, ["queued"; 7]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn without_watch_paths_every_push_deploys() {
    request::<App, _, _>(|server, ctx| async move {
        fakes(&ctx);
        git_app(&ctx).await;
        let res = signed_push(&server, &push_touching(&["docs/readme.md"])).await;
        assert_eq!(res.status_code(), 202);
        let d = deploys(&ctx).await;
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].status, "queued");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_saves_watch_paths_and_refuses_a_bad_pattern() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        ctx.shared_store
            .insert::<Arc<dyn roolify::builder::Builder>>(Arc::new(
                support::fake_builder::FakeBuilder::default(),
            ));
        git_app(&ctx).await;
        let page = server.get("/apps/web/settings").await.text();
        assert!(page.contains("name=\"watch_paths\""));
        let base = [
            ("source", "git"),
            ("git_url", "git@github.com:acme/web.git"),
            ("git_branch", "main"),
            ("port", "3000"),
        ];
        let mut bad = base.to_vec();
        bad.push(("watch_paths", "services/api/**\r\nlibs/[oops"));
        let res = server
            .post("/apps/web/settings")
            .form(&with_token(&t, &bad))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("libs/[oops"), "{}", res.text());
        // A leading ! would match nothing, and skip every push.
        let mut negated = base.to_vec();
        negated.push(("watch_paths", "services/api/**\r\n!docs/**"));
        let res = server
            .post("/apps/web/settings")
            .form(&with_token(&t, &negated))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(
            res.text().contains("Exclusions are not supported"),
            "{}",
            res.text()
        );

        let mut good = base.to_vec();
        good.push(("watch_paths", "services/api/**\r\n\r\n libs/shared \r\n"));
        server
            .post("/apps/web/settings")
            .form(&with_token(&t, &good))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            app.watch_paths.as_deref(),
            Some("services/api/**\nlibs/shared")
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn mariadb_clickhouse_keydb_and_dragonfly_are_one_click_databases() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        fakes(&ctx);
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        // kind, image, port, data path, password var, URL with `{pw}`.
        let cases = [
            (
                "mariadb",
                "mariadb:11.8",
                3306,
                "/var/lib/mysql",
                "MARIADB_ROOT_PASSWORD",
                "mysql://root:{pw}@maria:3306/mysql",
            ),
            (
                "clickhouse",
                "clickhouse/clickhouse-server:26.8",
                9000,
                "/var/lib/clickhouse",
                "CLICKHOUSE_PASSWORD",
                "clickhouse://default:{pw}@click:9000/default",
            ),
            (
                "keydb",
                "eqalpha/keydb:latest",
                6379,
                "/data",
                "KEYDB_PASSWORD",
                "redis://default:{pw}@kdb:6379",
            ),
            (
                "dragonfly",
                "docker.dragonflydb.io/dragonflydb/dragonfly:v2.1.0",
                6379,
                "/data",
                "DFLY_requirepass",
                "redis://default:{pw}@dfly:6379",
            ),
        ];
        let slugs = ["maria", "click", "kdb", "dfly"];
        for ((kind, image, port, path, var, url), slug) in cases.into_iter().zip(slugs) {
            super::support::database(&server, &ctx, slug, kind).await;
            let app = apps::Entity::find()
                .filter(apps::Column::Slug.eq(slug))
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (app.kind.as_str(), app.image.as_str(), app.port),
                (kind, image, port)
            );
            assert_eq!(app.role(), roolify::models::apps::Role::Internal, "{kind}");
            assert!(app.stops_first(false), "{kind} stops first");
            let vols = roolify::models::app_volumes::for_app(&ctx.db, app.id)
                .await
                .unwrap();
            assert_eq!(vols[0].mount_path, path, "{kind}");
            let sealed = env_vars::Entity::find()
                .filter(env_vars::Column::AppId.eq(app.id))
                .filter(env_vars::Column::Key.eq(var))
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{kind} has {var}"));
            let pw = key.open(&sealed.value_sealed).unwrap();
            assert_ne!(sealed.value_sealed, pw.as_bytes(), "sealed");
            let page = server.get(&format!("/apps/{slug}")).await.text();
            assert!(page.contains(&url.replace("{pw}", "••••")), "{kind}");
            assert!(!page.contains(&pw));
            let shown = server
                .post(&format!("/apps/{slug}/reveal"))
                .form(&with_token(&t, &[]))
                .await
                .text();
            assert!(shown.contains(&url.replace("{pw}", &pw)), "{kind}");
        }
        assert_eq!(deploys(&ctx).await.len(), 4, "each first deploy is queued");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_context_shows_its_sections_as_tabs_under_its_title() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        blog(&ctx).await;
        for (url, label, section) in [("/apps/blog/logs", "App sections", "/apps/blog/deployments")]
        {
            let body = server.get(url).await.text();
            let (rail, main) = body.split_once("<main").expect("a main");
            // The tabs sit in the page, under the title, not in the rail.
            assert!(
                !rail.contains(&format!("href=\"{section}\"")),
                "{url}: sections in the rail"
            );
            assert!(
                rail.contains("class=\"on\" aria-current=\"")
                    && rail.contains("href=\"/projects/default\""),
                "{url}: its project not current"
            );
            let open = format!("<nav class=\"evh-tabs\" aria-label=\"{label}\">");
            let tabs = main.split_once(&open).expect("a tab nav").1;
            let tabs = tabs.split_once("</nav>").unwrap().0;
            assert_eq!(tabs.matches("aria-current=\"page\"").count(), 1, "{url}");
            let title = main.find("evh-title").expect("a title");
            assert!(
                main.find(&open).unwrap() > title,
                "{url}: tabs above the title"
            );
        }
    })
    .await;
}
