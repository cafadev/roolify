//! The Build server card: a Git component builds on another server and
//! pushes to a registry it has a login for.
use super::fakes::alone::Alone;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::apps,
        servers::{self, NewServer},
        users::{Model, RegisterParams, Role},
    },
    secrets::SecretKey,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::support::{config, signed_in};

/// Git component `web` and server `builder`; returns the server's id.
async fn world(ctx: &AppContext) -> i64 {
    apps::ActiveModel {
        slug: Set("web".into()),
        image: Set(String::new()),
        port: Set(3000),
        git_url: Set(Some("https://example.com/acme/web.git".into())),
        git_branch: Set(Some("main".into())),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let key: SecretKey = ctx.shared_store.get().unwrap();
    servers::create(
        &ctx.db,
        &key,
        &NewServer {
            name: "builder".into(),
            host: "203.0.113.9".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap()
    .id
}

async fn web(ctx: &AppContext) -> apps::Model {
    roolify::models::apps::Model::find_by_slug(&ctx.db, "web")
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_build_server_needs_a_repository_with_a_saved_login() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let id = world(&ctx).await.to_string();
        let t = signed_in(&mut server, &ctx).await;
        // The card opens its form in the drawer, a page of its own.
        let page = server.get("/apps/web/settings").await.text();
        assert!(page.contains("href=\"/apps/web/build-server\" data-drawer"));
        let page = server.get("/apps/web/build-server").await.text();
        assert!(page.contains("Build server") && page.contains(">builder</option>"));

        let post = |image: &'static str| {
            let form = vec![
                ("authenticity_token", t.clone()),
                ("server_id", id.clone()),
                ("build_image", image.to_string()),
            ];
            server.post("/apps/web/build-server").form(&form)
        };
        for (image, why) in [
            ("", "needs an image repository"),
            ("ghcr.io/acme/web:latest", "Leave the tag out"),
            ("ghcr.io/acme/web", "No login for ghcr.io"),
        ] {
            let res = post(image).await;
            assert_eq!(res.status_code(), 422, "{image}");
            assert!(res.text().contains(why), "{image}: {why}");
        }
        assert_eq!(web(&ctx).await.build_server_id, None, "nothing saved");

        let key: SecretKey = ctx.shared_store.get().unwrap();
        roolify::registry::save(&ctx.db, &key, "ghcr.io", "bot", "pass")
            .await
            .unwrap();
        let res = post("GHCR.io/acme/web").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/web/settings#build-server");
        let saved = web(&ctx).await;
        assert_eq!(saved.build_server_id, Some(id.parse().unwrap()));
        assert_eq!(saved.build_image.as_deref(), Some("ghcr.io/acme/web"));
        assert_eq!(saved.image_prefix(), "ghcr.io/acme/web:web_");

        // The server cannot go while the component builds there.
        assert_eq!(
            servers::users_of(&ctx.db, saved.build_server_id.unwrap())
                .await
                .unwrap(),
            ["web (builds there)"]
        );

        // Back to building where it runs.
        server
            .post("/apps/web/build-server")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("server_id", ""),
                ("build_image", "ghcr.io/acme/web"),
            ])
            .await
            .assert_status_see_other();
        let back = web(&ctx).await;
        assert_eq!(back.build_server_id, None);
        assert_eq!(back.image_prefix(), "roolify/web:");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn components_sharing_a_repository_never_share_a_tag_prefix() {
    request_with_config::<App, _, _>(config(), |_server, ctx| async move {
        let id = world(&ctx).await;
        let mut both = Vec::new();
        for slug in ["web", "web-api"] {
            let row = match web_or(&ctx, slug).await {
                Some(a) => a,
                None => apps::ActiveModel {
                    slug: Set(slug.into()),
                    image: Set(String::new()),
                    port: Set(3000),
                    git_url: Set(Some("https://example.com/acme/web.git".into())),
                    ..Default::default()
                }
                .insert_alone(&ctx.db)
                .await
                .unwrap(),
            };
            let mut a: apps::ActiveModel = row.into();
            a.build_server_id = Set(Some(id));
            a.build_image = Set(Some("ghcr.io/acme/app".into()));
            both.push(a.update(&ctx.db).await.unwrap());
        }
        let (web, api) = (&both[0], &both[1]);
        assert!(!api.build_tag(12).starts_with(&web.image_prefix()));
        assert!(!web.build_tag(12).starts_with(&api.image_prefix()));
        assert!(web.build_tag(12).starts_with(&web.image_prefix()));
    })
    .await;
}

async fn web_or(ctx: &AppContext, slug: &str) -> Option<apps::Model> {
    roolify::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_viewer_cannot_change_the_build_server() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let id = world(&ctx).await.to_string();
        let viewer = Model::create_member(
            &ctx.db,
            &RegisterParams {
                email: "viewer@example.com".into(),
                password: "correct-horse-battery".into(),
                name: "viewer".into(),
            },
            Role::Viewer,
        )
        .await
        .unwrap();
        sign_in(&mut server, &ctx, viewer.pid.to_string())
            .await
            .unwrap();
        let html = server.get("/apps/web/settings").await.text();
        let start = html
            .find("name=\"authenticity_token\" value=\"")
            .expect("csrf field")
            + 33;
        let t = html[start..].split('"').next().unwrap().to_string();
        let res = server
            .post("/apps/web/build-server")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("server_id", id.as_str()),
                ("build_image", "ghcr.io/acme/web"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(web(&ctx).await.build_server_id, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_server_something_builds_on_cannot_be_deleted() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let id = world(&ctx).await;
        let mut a: apps::ActiveModel = web(&ctx).await.into();
        a.build_server_id = Set(Some(id));
        a.build_image = Set(Some("ghcr.io/acme/web".into()));
        a.update(&ctx.db).await.unwrap();
        let t = signed_in(&mut server, &ctx).await;
        let refused = server
            .post(&format!("/settings/servers/{id}/delete"))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused.text().contains("web (builds there)"));
        assert!(servers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .is_some());
        assert!(
            servers::Entity::delete_by_id(id)
                .exec(&ctx.db)
                .await
                .is_err(),
            "the database refuses it too"
        );
    })
    .await;
}
