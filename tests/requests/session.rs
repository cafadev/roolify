use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::users::{Model, RegisterParams},
};
use serial_test::serial;

const EMAIL: &str = "ops@example.com";
const PASSWORD: &str = "correct-horse-battery";

fn config() -> RequestConfig {
    RequestConfigBuilder::new().save_cookies(true).build()
}

async fn admin(ctx: &loco_rs::app::AppContext) {
    Model::create_admin_with_password(
        &ctx.db,
        &RegisterParams {
            email: EMAIL.into(),
            password: PASSWORD.into(),
            name: "admin".into(),
        },
    )
    .await
    .unwrap();
}

/// The authenticity token from the login form.
async fn token(server: &axum_test::TestServer) -> String {
    let html = server.get("/login").await.text();
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

async fn login(server: &axum_test::TestServer, password: &str) -> axum_test::TestResponse {
    let t = token(server).await;
    server
        .post("/login")
        .form(&[
            ("email", EMAIL),
            ("password", password),
            ("authenticity_token", &t),
        ])
        .await
}

#[tokio::test]
#[serial]
async fn anonymous_page_request_redirects_to_login() {
    request::<App, _, _>(|server, _ctx| async move {
        let res = server.get("/apps").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn anonymous_htmx_request_gets_hx_redirect() {
    request::<App, _, _>(|server, _ctx| async move {
        let res = server.get("/apps").add_header("HX-Request", "true").await;
        res.assert_status_ok();
        assert_eq!(res.header("hx-redirect"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn login_page_and_static_files_are_public() {
    request::<App, _, _>(|server, _ctx| async move {
        server.get("/login").await.assert_status_ok();
        server.get("/_ping").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn login_sets_session_and_logout_clears_it() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        admin(&ctx).await;
        let res = login(&server, PASSWORD).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
        server.get("/apps").await.assert_status_ok();

        let t = token(&server).await;
        let res = server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
        server.get("/apps").await.assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn wrong_password_shows_one_generic_error() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        admin(&ctx).await;
        let res = login(&server, "not-the-password").await;
        res.assert_status_unauthorized();
        assert!(res.text().contains("Wrong email or password."));
        server.get("/apps").await.assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn five_failures_lock_the_account_for_15_minutes() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        admin(&ctx).await;
        for _ in 0..5 {
            login(&server, "not-the-password")
                .await
                .assert_status_unauthorized();
        }
        let res = login(&server, PASSWORD).await;
        assert_eq!(res.status_code(), 429);
        assert!(res
            .text()
            .contains("Too many failed attempts. Try again in 15 minutes."));
        server.get("/apps").await.assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn post_without_csrf_token_is_refused() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        admin(&ctx).await;
        login(&server, PASSWORD).await.assert_status_see_other();
        let res = server.post("/logout").form(&[("x", "y")]).await;
        assert_eq!(res.status_code(), 403);
        server.get("/apps").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_concurrent_burst_gets_at_most_five_guesses() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        admin(&ctx).await;
        let t = token(&server).await;
        let tries = (0..12).map(|_| async {
            server
                .post("/login")
                .form(&[
                    ("email", EMAIL),
                    ("password", "not-the-password"),
                    ("authenticity_token", t.as_str()),
                ])
                .await
        });
        let codes: Vec<u16> = futures_util::future::join_all(tries)
            .await
            .iter()
            .map(|r| r.status_code().as_u16())
            .collect();
        let guesses = codes.iter().filter(|c| **c == 401).count();
        assert!(guesses <= 5, "{codes:?}");
        assert_eq!(
            codes.iter().filter(|c| **c == 429).count(),
            12 - guesses,
            "{codes:?}"
        );
    })
    .await;
}
