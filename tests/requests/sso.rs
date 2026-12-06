//! Sign in with GitHub, Google or SSO: an outside identity signs in only a
//! member, or someone with a pending invite; the provider itself is faked.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use async_trait::async_trait;
use axum_test::{TestResponse, TestServer};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    lockout::Lockout,
    models::{
        _entities::{invites as invite_rows, panel_secrets, users as user_rows},
        invites, two_factors,
        users::{Model, RegisterParams, Role},
    },
    secrets::SecretKey,
    sso::{self, Config, Identity, IdentityProvider, Provider},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, PaginatorTrait};
use serial_test::serial;

use super::support::config;

const CALLBACK: &str = "http://203-0-113-7.sslip.io/login/sso/github/callback";

/// Answers every code with `answer`, and counts the calls.
#[derive(Clone)]
struct FakeIdp {
    answer: Arc<Mutex<Result<Option<Identity>, String>>>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl IdentityProvider for FakeIdp {
    async fn identity(
        &self,
        _: Provider,
        _: &Config,
        _: &str,
        redirect_uri: &str,
        _: &str,
    ) -> loco_rs::Result<Option<Identity>> {
        assert_eq!(redirect_uri, CALLBACK);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.answer
            .lock()
            .unwrap()
            .clone()
            .map_err(|e| loco_rs::Error::string(&e))
    }
}

impl FakeIdp {
    fn install(ctx: &AppContext, email: &str) -> Self {
        let fake = Self {
            answer: Arc::new(Mutex::new(Ok(Some(Identity {
                email: email.into(),
                name: Some("Dev Person".into()),
            })))),
            calls: Arc::default(),
        };
        ctx.shared_store
            .insert::<Arc<dyn IdentityProvider>>(Arc::new(fake.clone()));
        fake
    }

    fn answer(&self, a: Result<Option<Identity>, String>) {
        *self.answer.lock().unwrap() = a;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

async fn github(ctx: &AppContext) {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let c = Config {
        client_id: "cid".into(),
        client_secret: "shh-client-secret".into(),
        ..Config::default()
    };
    sso::save(&ctx.db, &key, Provider::Github, &c)
        .await
        .unwrap();
}

async fn member(ctx: &AppContext, email: &str, role: Role) -> Model {
    let params = RegisterParams {
        email: email.into(),
        password: "correct-horse-battery".into(),
        name: "member".into(),
    };
    Model::create_member(&ctx.db, &params, role).await.unwrap()
}

/// Start at the provider and return the state it was sent.
async fn start(server: &TestServer) -> String {
    let res = server.get("/login/sso/github").await;
    res.assert_status_see_other();
    let location = res.header("location");
    let location = location.to_str().unwrap();
    let url = reqwest::Url::parse(location).unwrap();
    url.query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .expect("a state")
}

async fn back(server: &TestServer, state: &str) -> TestResponse {
    server
        .get(&format!(
            "/login/sso/github/callback?code=the-code&state={state}"
        ))
        .await
}

fn csrf(html: &str) -> String {
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn a_member_signs_in_with_a_verified_email() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        member(&ctx, "dev@example.com", Role::Developer).await;
        FakeIdp::install(&ctx, "dev@example.com");
        let state = start(&server).await;
        let res = back(&server, &state).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
        server.get("/projects").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_start_sends_state_pkce_and_the_configured_callback() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        // The callback comes from the panel's address, not the Host header.
        let res = server
            .get("/login/sso/github")
            .add_header("host", "evil.example")
            .await;
        res.assert_status_see_other();
        let location = res.header("location").to_str().unwrap().to_string();
        assert!(location.starts_with("https://github.com/login/oauth/authorize?"));
        assert!(location.contains(&format!(
            "redirect_uri={}",
            CALLBACK.replace(':', "%3A").replace('/', "%2F")
        )));
        assert!(location.contains("code_challenge_method=S256"));
        assert!(!location.contains("shh-client-secret"));
        // A provider nobody set up does not exist.
        assert_eq!(server.get("/login/sso/google").await.status_code(), 404);
        assert_eq!(server.get("/login/sso/nope").await.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_missing_foreign_or_reused_state_is_refused_before_any_token_call() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        member(&ctx, "dev@example.com", Role::Developer).await;
        let fake = FakeIdp::install(&ctx, "dev@example.com");

        // No flow in this session at all.
        assert_eq!(back(&server, "forged").await.status_code(), 400);
        // A flow, but another state.
        start(&server).await;
        let res = back(&server, "forged").await;
        assert_eq!(res.status_code(), 400);
        assert!(res.text().contains("This sign-in expired"));
        // The right state was spent by the failed try: one use only.
        let state = start(&server).await;
        server
            .get("/login/sso/github/callback?state=x")
            .await
            .assert_status(axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(back(&server, &state).await.status_code(), 400);
        assert_eq!(fake.calls(), 0);

        // A good state works once.
        let state = start(&server).await;
        back(&server, &state).await.assert_status_see_other();
        server
            .post("/logout")
            .form(&[(
                "authenticity_token",
                csrf(&server.get("/projects").await.text()),
            )])
            .await;
        assert_eq!(back(&server, &state).await.status_code(), 400);
        assert_eq!(fake.calls(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_member_with_2fa_still_gets_the_code_step() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        let user = member(&ctx, "dev@example.com", Role::Developer).await;
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        two_factors::pending_secret(&ctx.db, &key, user.id)
            .await
            .unwrap();
        let row = two_factors::for_user(&ctx.db, user.id)
            .await
            .unwrap()
            .unwrap();
        let secret = key.open(&row.secret_sealed.unwrap()).unwrap();
        let code = two_factors::totp(&secret, &user.email)
            .unwrap()
            .generate_current()
            .to_string();
        two_factors::confirm(
            &ctx.db,
            &key,
            user.id,
            &user.email,
            &code,
            two_factors::now_ms(),
        )
        .await
        .unwrap()
        .expect("enrolled");
        FakeIdp::install(&ctx, "dev@example.com");

        let state = start(&server).await;
        let res = back(&server, &state).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login/two-factor");
        // Not signed in until the code.
        let res = server.get("/projects").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_pending_invite_joins_with_the_invites_role() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        invites::create(&ctx.db, "new@example.com", Role::Developer)
            .await
            .unwrap();
        FakeIdp::install(&ctx, "new@example.com");
        let state = start(&server).await;
        let res = back(&server, &state).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
        let user = Model::find_by_email(&ctx.db, "new@example.com")
            .await
            .unwrap();
        assert_eq!(user.role(), Role::Developer);
        assert_eq!(user.name, "Dev Person");
        assert!(!user.verify_password(""));
        assert_eq!(invite_rows::Entity::find().count(&ctx.db).await.unwrap(), 0);
        server.get("/projects").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn anyone_else_is_refused_and_nothing_is_created() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        member(&ctx, "dev@example.com", Role::Admin).await;
        let fake = FakeIdp::install(&ctx, "stranger@example.com");
        let state = start(&server).await;
        let res = back(&server, &state).await;
        assert_eq!(res.status_code(), 403);
        assert!(res
            .text()
            .contains("Ask an admin of this panel for an invite"));
        assert_eq!(user_rows::Entity::find().count(&ctx.db).await.unwrap(), 1);
        assert_eq!(server.get("/projects").await.header("location"), "/login");

        // An account with no verified email.
        fake.answer(Ok(None));
        let state = start(&server).await;
        let res = back(&server, &state).await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("no verified email"));

        // The provider fails: a generic message, nothing it sent.
        fake.answer(Err("token: HTTP 401".into()));
        let state = start(&server).await;
        let res = back(&server, &state).await;
        assert_eq!(res.status_code(), 502);
        assert!(res.text().contains("Could not sign in with GitHub."));
        assert!(!res.text().contains("HTTP 401"));

        // Cancelled at the provider.
        let state = start(&server).await;
        let res = server
            .get(&format!(
                "/login/sso/github/callback?error=access_denied&state={state}"
            ))
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(user_rows::Entity::find().count(&ctx.db).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_locked_account_stays_locked_for_sso_too() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        member(&ctx, "dev@example.com", Role::Developer).await;
        FakeIdp::install(&ctx, "dev@example.com");
        let lockout = ctx.shared_store.get::<Lockout>().unwrap();
        while lockout.attempt("dev@example.com").is_ok() {}
        let state = start(&server).await;
        let res = back(&server, &state).await;
        assert_eq!(res.status_code(), 429);
        assert_eq!(server.get("/projects").await.header("location"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn admins_set_up_providers_and_the_secret_never_comes_back() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        assert!(!server.get("/login").await.text().contains("Sign in with"));
        let t = super::support::signed_in(&mut server, &ctx).await;
        let html = server.get("/settings/sign-in").await.text();
        assert!(html.contains("href=\"/settings/sign-in\""));
        // Each provider's form opens in the drawer, and works as a page.
        assert!(html.contains("href=\"/settings/sign-in/github\" data-drawer"));
        let form = server.get("/settings/sign-in/github").await.text();
        assert!(form.contains(CALLBACK));
        assert!(form.contains("action=\"/settings/sign-in/github\""));

        server
            .post("/settings/sign-in/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid"),
                ("client_secret", "shh-client-secret"),
            ])
            .await
            .assert_status_see_other();
        let html = server.get("/settings/sign-in/github").await.text();
        assert!(html.contains("(saved)"));
        assert!(!html.contains("shh-client-secret"));
        let row = panel_secrets::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert!(!String::from_utf8_lossy(&row.value_sealed).contains("shh-client-secret"));

        // An empty secret keeps the saved one.
        server
            .post("/settings/sign-in/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid2"),
                ("client_secret", ""),
            ])
            .await
            .assert_status_see_other();
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        let c = sso::load(&ctx.db, &key, Provider::Github)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (c.client_id.as_str(), c.client_secret.as_str()),
            ("cid2", "shh-client-secret")
        );

        // Generic OIDC endpoints must be https.
        let res = server
            .post("/settings/sign-in/oidc")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid"),
                ("client_secret", "s"),
                ("authorize_url", "https://id.example.com/authorize"),
                ("token_url", "http://id.example.com/token"),
                ("userinfo_url", "https://id.example.com/userinfo"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("must be full https:// URLs"));
        // The error comes back on the form, ready to fix in the drawer.
        assert!(res.text().contains("action=\"/settings/sign-in/oidc\""));

        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        let login = server.get("/login").await.text();
        assert!(login.contains("href=\"/login/sso/github\""));
        assert!(!login.contains("Sign in with SSO"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_admins_reach_sign_in_settings() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        sign_in(&mut server, &ctx, dev.pid.to_string())
            .await
            .unwrap();
        assert_eq!(server.get("/settings/sign-in").await.status_code(), 403);
        let t = csrf(&server.get("/projects").await.text());
        let res = server
            .post("/settings/sign-in/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid"),
                ("client_secret", "s"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        assert!(sso::configured(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

async fn provider(ctx: &AppContext, p: Provider, domains: &[&str]) {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let c = Config {
        client_id: "cid".into(),
        client_secret: "shh-client-secret".into(),
        allowed_domains: domains.iter().map(|d| (*d).to_string()).collect(),
        ..Config::default()
    };
    sso::save(&ctx.db, &key, p, &c).await.unwrap();
}

#[tokio::test]
#[serial]
async fn an_email_outside_the_allowed_domains_is_refused() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        provider(&ctx, Provider::Github, &["company.com"]).await;
        member(&ctx, "ceo@elsewhere.com", Role::Admin).await;
        let fake = FakeIdp::install(&ctx, "ceo@elsewhere.com");
        let state = start(&server).await;
        let res = back(&server, &state).await;
        assert_eq!(res.status_code(), 403);
        assert!(res.text().contains("not allowed"));
        assert_eq!(server.get("/projects").await.header("location"), "/login");

        // A listed domain gets in; the match is on the whole domain.
        member(&ctx, "dev@company.com", Role::Developer).await;
        fake.answer(Ok(Some(Identity {
            email: "dev@company.com".into(),
            name: None,
        })));
        let state = start(&server).await;
        let res = back(&server, &state).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn google_is_told_the_one_allowed_domain() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        provider(&ctx, Provider::Google, &["company.com"]).await;
        let res = server.get("/login/sso/google").await;
        res.assert_status_see_other();
        assert!(res
            .header("location")
            .to_str()
            .unwrap()
            .contains("&hd=company.com"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_flow_started_for_one_provider_is_refused_on_another() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        provider(&ctx, Provider::Google, &[]).await;
        member(&ctx, "dev@example.com", Role::Developer).await;
        let fake = FakeIdp::install(&ctx, "dev@example.com");
        let res = server.get("/login/sso/google").await;
        let url = reqwest::Url::parse(res.header("location").to_str().unwrap()).unwrap();
        let state = url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .map(|(_, v)| v.to_string())
            .unwrap();
        assert_eq!(back(&server, &state).await.status_code(), 400);
        assert_eq!(fake.calls(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_member_whose_2fa_was_reset_is_held_on_setup() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        let user = member(&ctx, "dev@example.com", Role::Developer).await;
        two_factors::reset(&ctx.db, user.id).await.unwrap();
        FakeIdp::install(&ctx, "dev@example.com");
        let state = start(&server).await;
        let res = back(&server, &state).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
        let res = server.get("/projects").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/settings/security");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_expired_invite_lets_nobody_in() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        let (row, _, _) = invites::create(&ctx.db, "new@example.com", Role::Admin)
            .await
            .unwrap();
        let mut a: invite_rows::ActiveModel = row.into();
        a.expires_at = Set((chrono::Utc::now() - chrono::Duration::minutes(1)).into());
        a.update(&ctx.db).await.unwrap();
        FakeIdp::install(&ctx, "new@example.com");
        let state = start(&server).await;
        assert_eq!(back(&server, &state).await.status_code(), 403);
        assert_eq!(user_rows::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_very_long_provider_name_is_cut_not_a_500() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        github(&ctx).await;
        invites::create(&ctx.db, "new@example.com", Role::Viewer)
            .await
            .unwrap();
        let fake = FakeIdp::install(&ctx, "new@example.com");
        fake.answer(Ok(Some(Identity {
            email: "new@example.com".into(),
            name: Some("é".repeat(5000)),
        })));
        let state = start(&server).await;
        back(&server, &state).await.assert_status_see_other();
        let user = Model::find_by_email(&ctx.db, "new@example.com")
            .await
            .unwrap();
        assert_eq!(user.name.chars().count(), 64);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn admins_limit_a_provider_to_domains_and_are_warned() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = super::support::signed_in(&mut server, &ctx).await;
        let html = server.get("/settings/sign-in").await.text();
        assert!(html.contains("can sign in any member whose email it verifies, Admins included"));
        server
            .post("/settings/sign-in/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid"),
                ("client_secret", "s"),
                ("allowed_domains", "Company.com, other.org"),
            ])
            .await
            .assert_status_see_other();
        let key = ctx.shared_store.get::<SecretKey>().unwrap();
        let c = sso::load(&ctx.db, &key, Provider::Github)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(c.allowed_domains, vec!["company.com", "other.org"]);
        assert!(server
            .get("/settings/sign-in")
            .await
            .text()
            .contains("company.com, other.org"));
        let res = server
            .post("/settings/sign-in/github")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("client_id", "cid"),
                ("client_secret", ""),
                ("allowed_domains", "not a domain!"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
    })
    .await;
}
