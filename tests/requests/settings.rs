use loco_rs::testing::prelude::*;
use roolify::app::App;
use sea_orm::{EntityTrait, PaginatorTrait};
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn settings_shows_values_but_no_secrets() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let page = server.get("/settings").await;
        page.assert_status_ok();
        let body = page.text();
        assert!(body.contains("aria-current=\"page\" href=\"/settings\""));
        assert!(body.contains("203.0.113.7"));
        // Unset values say so instead of rendering empty.
        assert_eq!(body.matches("Not set").count(), 2, "panel domain and email");
        assert!(body.contains(env!("CARGO_PKG_VERSION")));
        // The JWT secret in config/test.yaml must never reach the page.
        assert!(!body.contains("kvRDa62xtWolBqMQfbGC"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_github_token_is_saved_sealed_and_never_shown() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/settings").await.text();
        assert!(page.contains("No token saved"));
        // The token's form opens in the drawer, and works as a page.
        assert!(page.contains("href=\"/settings/github\" data-drawer"));
        let form = server.get("/settings/github").await.text();
        assert!(form.contains("name=\"github_token\""));

        let res = server
            .post("/settings/github")
            .form(&[("authenticity_token", t.as_str()), ("github_token", "  ")])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Paste a token"));
        assert!(res.text().contains("action=\"/settings/github\""));

        server
            .post("/settings/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("github_token", "ghp_secret123"),
            ])
            .await
            .assert_status_see_other();
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        assert_eq!(
            roolify::github::token(&ctx.db, &key)
                .await
                .unwrap()
                .as_deref(),
            Some("ghp_secret123")
        );
        // Saving again replaces the one token.
        server
            .post("/settings/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("github_token", "ghp_secret123"),
            ])
            .await
            .assert_status_see_other();
        assert_eq!(
            roolify::models::_entities::panel_secrets::Entity::find()
                .count(&ctx.db)
                .await
                .unwrap(),
            1
        );
        let page = server.get("/settings").await.text();
        assert!(page.contains("Replace token"));
        assert!(!page.contains("ghp_secret123"));
        let form = server.get("/settings/github").await.text();
        assert!(form.contains("public repo"), "the link's reach is said");
        assert!(!form.contains("ghp_secret123"));

        server
            .post("/settings/github/delete")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert_eq!(roolify::github::token(&ctx.db, &key).await.unwrap(), None);
    })
    .await;
}
