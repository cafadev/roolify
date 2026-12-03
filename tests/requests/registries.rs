//! Settings > Registries: logins for private image registries.
use loco_rs::testing::prelude::*;
use roolify::{app::App, models::_entities::registries};
use sea_orm::EntityTrait;
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn a_registry_login_is_kept_sealed_and_can_be_removed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let add = |host: &'static str, pass: &'static str| {
            server.post("/settings/registries").form(&[
                ("authenticity_token", t.as_str()),
                ("host", host),
                ("username", "bot"),
                ("password", pass),
            ])
        };
        add("https://ghcr.io/", "ghp_first")
            .await
            .assert_status_see_other();
        // The same registry again replaces the login.
        add("ghcr.io", "ghp_second").await.assert_status_see_other();

        let rows = registries::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].host, "ghcr.io");
        assert!(!String::from_utf8_lossy(&rows[0].password_sealed).contains("ghp_"));

        let page = server.get("/settings/registries").await.text();
        assert!(page.contains("ghcr.io") && page.contains("bot"), "{page}");
        assert!(!page.contains("ghp_"));

        let bad = add("ghcr.io/acme", "x").await;
        assert_eq!(bad.status_code(), 422);
        let empty = add("ghcr.io", "").await;
        assert_eq!(empty.status_code(), 422);

        server
            .post(&format!("/settings/registries/{}/delete", rows[0].id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert!(registries::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}
