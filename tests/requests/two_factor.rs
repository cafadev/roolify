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
    Model::create_admin_with_password(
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
    enroll_with_code(ctx, user).await.0
}

/// [`enroll`], also returning the TOTP code the enrollment spent.
async fn enroll_with_code(ctx: &AppContext, user: &Model) -> (Vec<String>, String) {
    two_factors::pending_secret(&ctx.db, &key(ctx), user.id)
        .await
        .unwrap();
    let c = code(ctx, user.id, 0).await;
    let codes = two_factors::confirm(
        &ctx.db,
        &key(ctx),
        user.id,
        EMAIL,
        &c,
        two_factors::now_ms(),
    )
    .await
    .unwrap()
    .expect("code accepted");
    (codes, c)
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
        // The very code the enrollment spent. Computing it again could land
        // on the next 30 s step, a fresh code the server rightly accepts.
        let (_, c) = enroll_with_code(&ctx, &user).await;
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

/// Sign in through the password and the code; returns a fresh CSRF token.
async fn full_login(server: &TestServer, ctx: &AppContext, user: &Model) -> String {
    password_login(server).await.assert_status_see_other();
    let c = code(ctx, user.id, 1).await;
    send_code(server, &c).await.assert_status_see_other();
    csrf(&server.get("/apps").await.text())
}

#[tokio::test]
#[serial]
async fn a_reset_ends_sessions_that_were_already_open() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;
        full_login(&server, &ctx, &user).await;
        // The admin resets from elsewhere; this cookie is the lost phone's.
        two_factors::reset(&ctx.db, user.id).await.unwrap();
        let res = server.get("/apps").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
        let res = server.get("/settings/security").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn turning_2fa_on_ends_other_sessions_but_keeps_this_one() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        // A session opened with the password alone, before 2FA.
        let old = password_login(&server).await.cookies();
        let html = server.get("/settings/security").await.text();
        let t = csrf(&html);
        let c = code(&ctx, user.id, 0).await;
        server
            .post("/settings/security")
            .form(&[("code", c.as_str()), ("authenticity_token", &t)])
            .await
            .assert_status_ok();
        // This browser stays signed in.
        server.get("/apps").await.assert_status_ok();
        let res = server.get("/apps").clear_cookies().add_cookies(old).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

/// Sign in a member whose 2FA an admin reset; they are now held.
async fn held(server: &TestServer, ctx: &AppContext) -> Model {
    let user = member(ctx).await;
    two_factors::reset(&ctx.db, user.id).await.unwrap();
    let res = password_login(server).await;
    assert_eq!(res.header("location"), "/settings/security");
    user
}

#[tokio::test]
#[serial]
async fn the_hold_redirects_htmx_requests_too() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        held(&server, &ctx).await;
        let res = server.get("/apps").add_header("HX-Request", "true").await;
        res.assert_status_ok();
        assert_eq!(res.header("hx-redirect"), "/settings/security");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_held_member_cannot_post_elsewhere() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        held(&server, &ctx).await;
        let t = csrf(&server.get("/settings/security").await.text());
        let res = server
            .post("/settings/api/tokens")
            .form(&[("name", "ci"), ("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        assert!(roolify::models::api_tokens::list(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn pages_with_the_secret_or_codes_are_not_cached() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        password_login(&server).await.assert_status_see_other();
        let res = server.get("/settings/security").await;
        assert_eq!(res.header("cache-control"), "no-store");
        let t = csrf(&res.text());
        let res = server
            .post("/settings/security")
            .form(&[("code", "000000"), ("authenticity_token", &t)])
            .await;
        assert_eq!(res.header("cache-control"), "no-store");
        let c = code(&ctx, user.id, 0).await;
        let res = server
            .post("/settings/security")
            .form(&[("code", c.as_str()), ("authenticity_token", &t)])
            .await;
        res.assert_status_ok();
        assert_eq!(res.header("cache-control"), "no-store");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_member_deleted_during_the_code_step_goes_back_to_login() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        use sea_orm::EntityTrait;
        let user = member(&ctx).await;
        enroll(&ctx, &user).await;
        password_login(&server).await.assert_status_see_other();
        let t = csrf(&server.get("/login/two-factor").await.text());
        roolify::models::_entities::users::Entity::delete_by_id(user.id)
            .exec(&ctx.db)
            .await
            .unwrap();
        let res = server
            .post("/login/two-factor")
            .form(&[("code", "000000"), ("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

#[test]
fn the_code_step_expires_after_five_minutes() {
    use roolify::controllers::session::pending_is_fresh;
    let at = 1_000_000;
    assert!(pending_is_fresh(at, at));
    assert!(pending_is_fresh(at, at + 299));
    assert!(!pending_is_fresh(at, at + 300));
    assert!(!pending_is_fresh(at, at - 1), "a time from the future");
}

#[tokio::test]
#[serial]
async fn a_reset_revokes_the_members_api_tokens() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        let other = Model::create_admin_with_password(
            &ctx.db,
            &RegisterParams {
                email: "other@example.com".into(),
                password: PASSWORD.into(),
                name: "other".into(),
            },
        )
        .await
        .unwrap();
        let issue = |owner: i64| roolify::models::api_tokens::issue(&ctx.db, "ci", "admin", owner);
        let (_, mine) = issue(user.id).await.unwrap();
        let (_, theirs) = issue(other.id).await.unwrap();
        // A reset says the account may be in other hands: its tokens go too.
        two_factors::reset(&ctx.db, user.id).await.unwrap();
        let status = |tok: String| {
            let req = server.get("/api/apps").authorization_bearer(tok);
            async move { req.await.status_code() }
        };
        assert_eq!(status(mine).await, 401);
        assert_eq!(status(theirs).await, 200);
    })
    .await;
}

const DEV: &str = "dev@example.com";

/// A Developer without 2FA.
async fn developer(ctx: &AppContext) -> Model {
    Model::create_member(
        &ctx.db,
        &RegisterParams {
            email: DEV.into(),
            password: PASSWORD.into(),
            name: "dev".into(),
        },
        roolify::models::users::Role::Developer,
    )
    .await
    .unwrap()
}

async fn login_as(server: &TestServer, email: &str) -> TestResponse {
    let t = token(server).await;
    server
        .post("/login")
        .form(&[
            ("email", email),
            ("password", PASSWORD),
            ("authenticity_token", &t),
        ])
        .await
}

async fn switch(server: &TestServer, on: &str) -> TestResponse {
    let t = csrf(&server.get("/settings/members").await.text());
    server
        .post("/settings/members/require-two-factor")
        .form(&[("on", on), ("authenticity_token", t.as_str())])
        .await
}

async fn required(ctx: &AppContext) -> bool {
    two_factors::required(&ctx.db, &key(ctx)).await.unwrap()
}

#[tokio::test]
#[serial]
async fn requiring_2fa_needs_your_own_first() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let user = member(&ctx).await;
        password_login(&server).await.assert_status_see_other();
        assert!(!required(&ctx).await, "off by default");
        let res = switch(&server, "true").await;
        res.assert_status_unprocessable_entity();
        assert!(res.text().contains("Turn on 2FA for yourself first"));
        assert!(!required(&ctx).await);

        enroll(&ctx, &user).await;
        full_login(&server, &ctx, &user).await;
        switch(&server, "true").await.assert_status_see_other();
        assert!(required(&ctx).await);
        let last = roolify::models::audit_events::matching(&ctx.db, &Default::default(), Some(1))
            .await
            .unwrap()
            .remove(0);
        assert_eq!(last.action, "POST /settings/members/require-two-factor");
        assert!(server
            .get("/settings/members")
            .await
            .text()
            .contains("name=\"on\" value=\"false\""));
        switch(&server, "false").await.assert_status_see_other();
        assert!(!required(&ctx).await);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn with_2fa_required_a_member_sets_it_up_before_anything_else() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let dev = developer(&ctx).await;
        let (_, tok) = roolify::models::api_tokens::issue(&ctx.db, "ci", "developer", dev.id)
            .await
            .unwrap();
        two_factors::set_required(&ctx.db, &key(&ctx), true)
            .await
            .unwrap();

        let res = login_as(&server, DEV).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        let res = server.get("/apps").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        server.get("/settings/security").await.assert_status_ok();

        // Their token waits for 2FA too.
        let api = || server.get("/api/apps").authorization_bearer(&tok);
        let res = api().await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("2FA"), "{}", res.text());

        two_factors::pending_secret(&ctx.db, &key(&ctx), dev.id)
            .await
            .unwrap();
        let row = two_factors::for_user(&ctx.db, dev.id)
            .await
            .unwrap()
            .unwrap();
        let secret = key(&ctx).open(&row.secret_sealed.unwrap()).unwrap();
        let c = two_factors::totp(&secret, DEV)
            .unwrap()
            .generate_current()
            .to_string();
        two_factors::confirm(&ctx.db, &key(&ctx), dev.id, DEV, &c, two_factors::now_ms())
            .await
            .unwrap()
            .expect("code accepted");
        assert_eq!(api().await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_session_open_before_the_switch_is_held_too() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        developer(&ctx).await;
        login_as(&server, DEV).await.assert_status_see_other();
        server.get("/apps").await.assert_status_ok();
        two_factors::set_required(&ctx.db, &key(&ctx), true)
            .await
            .unwrap();
        let res = server.get("/apps").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        // Signing out still works.
        let t = csrf(&server.get("/settings/security").await.text());
        let res = server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}
