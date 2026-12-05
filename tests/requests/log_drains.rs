//! Settings > Log drains as the admin, and as members who may not use it.
use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    drains::Shipper,
    models::users::{Model, RegisterParams, Role},
};
use serial_test::serial;

use super::{
    fakes::fake_shipper::FakeShipper,
    support::{config, signed_in},
};

#[tokio::test]
#[serial]
async fn drains_are_added_tested_and_deleted_without_showing_secrets() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let fake = FakeShipper::default();
        ctx.shared_store
            .insert::<Arc<dyn Shipper>>(Arc::new(fake.clone()));
        let t = signed_in(&mut server, &ctx).await;
        let token = "xaat-SECRET-token-value";
        server
            .post("/settings/log-drains")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("kind", "axiom"),
                ("name", "Axiom prod"),
                ("dataset", "app-logs"),
                ("token", token),
            ])
            .await
            .assert_status_see_other();
        let page = server.get("/settings/log-drains").await.text();
        assert!(page.contains("Axiom prod"));
        assert!(!page.contains(token));
        assert!(!page.contains("app-logs"), "the dataset is sealed too");

        let bad = server
            .post("/settings/log-drains")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("kind", "custom"),
                ("name", "Mine"),
                ("url", "ftp://logs.example.com"),
            ])
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("must start with https:// or http://"));

        let d = roolify::drains::list(&ctx.db).await.unwrap().remove(0);
        let sent = server
            .post(&format!("/settings/log-drains/{}/test", d.id))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(sent.text().contains("Sent a test line to Axiom prod."));
        assert_eq!(
            fake.lines("axiom"),
            vec!["Test from Roolify: the drain Axiom prod works."]
        );

        fake.fail_kind("axiom");
        let refused = server
            .post(&format!("/settings/log-drains/{}/test", d.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .text();
        assert!(refused.contains("Axiom prod did not take the test line: HTTP 403"));
        assert!(refused.contains("Last try failed: HTTP 403"));

        server
            .post(&format!("/settings/log-drains/{}/delete", d.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert!(roolify::drains::list(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn developers_and_viewers_cannot_see_or_change_drains() {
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
            assert_eq!(server.get("/settings/log-drains").await.status_code(), 403);
            for path in [
                "/settings/log-drains",
                "/settings/log-drains/1/test",
                "/settings/log-drains/1/delete",
            ] {
                let r = server
                    .post(path)
                    .form(&[
                        ("kind", "custom"),
                        ("name", "x"),
                        ("url", "https://x.example.com"),
                    ])
                    .await;
                assert_eq!(r.status_code(), 403, "{path}");
            }
            assert!(roolify::drains::list(&ctx.db).await.unwrap().is_empty());
        })
        .await;
    }
}
