use axum_test::{TestResponse, TestServer};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        two_factors,
        users::{Model, RegisterParams},
    },
    secrets::SecretKey,
};
use serial_test::serial;

use super::support::config;

const EMAIL: &str = "ops@example.com";
const PASSWORD: &str = "correct-horse-battery";

async fn member(ctx: &AppContext) -> Model {
    Model::create_with_password(
        &ctx.db,
        &RegisterParams {
            email: EMAIL.into(),
            password: PASSWORD.into(),
            name: "admin".into(),
        },
    )
    .await
    .unwrap()
}

fn csrf(html: &str) -> String {
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

async fn token(server: &TestServer) -> String {
    csrf(&server.get("/login").await.text())
}

async fn password_login(server: &TestServer) -> TestResponse {
    let t = token(server).await;
    server
        .post("/login")
        .form(&[
            ("email", EMAIL),
            ("password", PASSWORD),
            ("authenticity_token", &t),
        ])
        .await
}

async fn send_code(server: &TestServer, code: &str) -> TestResponse {
    let t = csrf(&server.get("/login/two-factor").await.text());
    server
        .post("/login/two-factor")
        .form(&[("code", code), ("authenticity_token", &t)])
        .await
}

fn key(ctx: &AppContext) -> SecretKey {
    ctx.shared_store.get::<SecretKey>().unwrap()
}

/// The member's TOTP code `steps` time steps from now.
async fn code(ctx: &AppContext, user_id: i64, steps: u64) -> String {
    let row = two_factors::for_user(&ctx.db, user_id)
        .await
        .unwrap()
        .unwrap();
    let secret = key(ctx).open(&row.secret_sealed.unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    two_factors::totp(&secret, EMAIL)
        .unwrap()
        .generate(now + steps * 30)
        .to_string()
}

/// Turn 2FA on for `user` without the UI; returns the recovery codes.
async fn enroll(ctx: &AppContext, user: &Model) -> Vec<String> {
    two_factors::pending_secret(&ctx.db, &key(ctx), user.id)
        .await
        .unwrap();
    let c = code(ctx, user.id, 0).await;
    two_factors::confirm(&ctx.db, &key(ctx), user.id, EMAIL, &c)
        .await
        .unwrap()
        .expect("code accepted")
}

#[tokio::test]
#[serial]
async fn enrolling_shows_a_qr_code_and_needs_one_code() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        password_login(&server).await.assert_status_see_other();

        let html = server.get("/settings/security").await.text();
        assert!(
            html.contains("<div class=\"qr\"><svg"),
            "QR code as inline SVG"
        );
        let t = csrf(&html);

        let res = server
            .post("/settings/security")
            .form(&[("code", "000000"), ("authenticity_token", &t)])
            .await;
        res.assert_status_unprocessable_entity();
        let row = two_factors::for_user(&ctx.db, user.id)
            .await
            .unwrap()
            .unwrap();
        assert!(!row.enabled);

        let c = code(&ctx, user.id, 0).await;
        let res = server
            .post("/settings/security")
            .form(&[("code", c.as_str()), ("authenticity_token", &t)])
            .await;
        res.assert_status_ok();
        let row = two_factors::for_user(&ctx.db, user.id)
            .await
            .unwrap()
            .unwrap();
        assert!(row.enabled);
        let hashes: Vec<String> = serde_json::from_str(&row.recovery_codes).unwrap();
        assert_eq!(hashes.len(), 10);
        let page = res.text();
        assert_eq!(page.matches("class=\"recovery-code\"").count(), 10);
        assert!(
            !page.contains("class=\"qr\""),
            "the QR code is gone once enabled"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn login_asks_for_the_code_after_the_password() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;

        let res = password_login(&server).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login/two-factor");
        // The password alone opens nothing.
        server.get("/apps").await.assert_status_see_other();

        let res = send_code(&server, "000000").await;
        res.assert_status_unauthorized();
        assert!(res.text().contains("Wrong code."));
        server.get("/apps").await.assert_status_see_other();

        // The enrollment used the current step; the next one is still valid.
        let c = code(&ctx, user.id, 1).await;
        let res = send_code(&server, &c).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
        server.get("/apps").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_used_code_is_refused_the_second_time() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;
        // Already spent by the enrollment.
        let c = code(&ctx, user.id, 0).await;
        password_login(&server).await.assert_status_see_other();
        send_code(&server, &c).await.assert_status_unauthorized();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_recovery_code_works_once() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        let codes = enroll(&ctx, &user).await;

        password_login(&server).await.assert_status_see_other();
        let res = send_code(&server, &codes[3].to_lowercase()).await;
        res.assert_status_see_other();
        server.get("/apps").await.assert_status_ok();

        let t = csrf(&server.get("/apps").await.text());
        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;

        password_login(&server).await.assert_status_see_other();
        send_code(&server, &codes[3])
            .await
            .assert_status_unauthorized();
        send_code(&server, &codes[4])
            .await
            .assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn five_wrong_codes_lock_the_second_step() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;
        password_login(&server).await.assert_status_see_other();
        for _ in 0..5 {
            send_code(&server, "000000")
                .await
                .assert_status_unauthorized();
        }
        let c = code(&ctx, user.id, 1).await;
        assert_eq!(send_code(&server, &c).await.status_code(), 429);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_code_page_needs_a_password_first() {
    request_with_config::<App, _, _>(config(), |server, _ctx| async move {
        let res = server.get("/login/two-factor").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_reset_makes_the_member_enroll_again_at_next_login() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;
        // Signed in through both steps, then the admin resets.
        password_login(&server).await.assert_status_see_other();
        let c = code(&ctx, user.id, 1).await;
        send_code(&server, &c).await.assert_status_see_other();
        let t = csrf(&server.get("/apps").await.text());
        let res = server
            .post(&format!("/settings/members/{}/two-factor/reset", user.pid))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        let row = two_factors::for_user(&ctx.db, user.id)
            .await
            .unwrap()
            .unwrap();
        assert!(!row.enabled);
        assert!(row.must_enroll);
        assert!(row.secret_sealed.is_none());

        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        let res = password_login(&server).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        // Held on the setup page until they enroll.
        let res = server.get("/apps").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");

        let html = server.get("/settings/security").await.text();
        let t = csrf(&html);
        let c = code(&ctx, user.id, 0).await;
        server
            .post("/settings/security")
            .form(&[("code", c.as_str()), ("authenticity_token", &t)])
            .await
            .assert_status_ok();
        server.get("/apps").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn reset_of_an_unknown_member_is_not_found() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        member(&ctx).await;
        password_login(&server).await.assert_status_see_other();
        let t = csrf(&server.get("/apps").await.text());
        let res = server
            .post(&format!(
                "/settings/members/{}/two-factor/reset",
                uuid::Uuid::new_v4()
            ))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_not_found();
    })
    .await;
}
