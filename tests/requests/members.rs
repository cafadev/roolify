//! Members, roles and invites: who may read, change and manage the panel.
use super::fakes::alone::Alone;
use axum_test::TestServer;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    models::{
        _entities::{api_tokens, invites, two_factors},
        users::{Model, RegisterParams, Role},
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

use super::support::config;

const PASSWORD: &str = "correct-horse-battery";

pub(super) async fn member(ctx: &AppContext, email: &str, role: Role) -> Model {
    let params = RegisterParams {
        email: email.into(),
        password: PASSWORD.into(),
        name: email.split('@').next().unwrap().into(),
    };
    Model::create_member(&ctx.db, &params, role).await.unwrap()
}

/// Sign in as `m` and return an authenticity token for the session.
pub(super) async fn as_member(server: &mut TestServer, ctx: &AppContext, m: &Model) -> String {
    sign_in(server, ctx, m.pid.to_string()).await.unwrap();
    csrf(server, "/projects").await
}

async fn csrf(server: &TestServer, page: &str) -> String {
    let html = server.get(page).await.text();
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf token")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

async fn new_project(server: &TestServer, t: &str, slug: &str) -> axum_test::TestResponse {
    server
        .post("/projects")
        .form(&[("authenticity_token", t), ("name", slug), ("slug", slug)])
        .await
}

#[tokio::test]
#[serial]
async fn a_viewer_reads_every_page_but_every_change_is_refused() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        let t = as_member(&mut server, &ctx, &viewer).await;
        server.get("/projects").await.assert_status_ok();
        server.get("/apps/new").await.assert_status_ok();

        let refused = new_project(&server, &t, "shop").await;
        assert_eq!(refused.status_code(), 403);
        assert!(refused.text().contains("Your role cannot do this"));
        // htmx swaps the reason over the page instead of doing nothing.
        let hx = server
            .post("/projects")
            .add_header("HX-Request", "true")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "x"),
                ("slug", "x"),
            ])
            .await;
        assert_eq!(hx.status_code(), 403);
        assert_eq!(hx.header("hx-retarget"), "main");
        assert!(hx.text().contains("<main"));
        assert_eq!(server.get("/settings").await.status_code(), 403);
        // A terminal is a shell on the server, even as a GET.
        assert_eq!(server.get("/apps/x/terminal/ws").await.status_code(), 403);
        assert_eq!(server.get("/apps/x/terminal").await.status_code(), 403);
        // Every member reaches their own 2FA setup.
        server.get("/settings/security").await.assert_status_ok();

        // Signing out is not a change to the panel.
        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_edits_apps_but_cannot_open_settings_members_or_update() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &dev).await;
        new_project(&server, &t, "shop")
            .await
            .assert_status_see_other();
        for page in ["/settings", "/settings/members", "/settings/update"] {
            assert_eq!(server.get(page).await.status_code(), 403, "{page}");
        }
        let invite = server
            .post("/settings/members/invites")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "x@example.com"),
                ("role", "admin"),
            ])
            .await;
        assert_eq!(invite.status_code(), 403);
        // The terminal is for Developers; an App named "terminal" is just a page.
        let get = axum::http::Method::GET;
        use roolify::controllers::session::required_role;
        assert_eq!(required_role(&get, "/apps/x/terminal/ws"), Role::Developer);
        assert_eq!(required_role(&get, "/apps/terminal"), Role::Viewer);
        // Every member enrolls their own second factor.
        assert_eq!(
            roolify::controllers::session::required_role(
                &axum::http::Method::POST,
                "/settings/security"
            ),
            Role::Viewer
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_manages_settings_and_members() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        for page in ["/settings", "/settings/members", "/settings/update"] {
            server.get(page).await.assert_status_ok();
        }
        new_project(&server, &t, "shop")
            .await
            .assert_status_see_other();
    })
    .await;
}

/// Insert a token for `owner` and return its clear value.
async fn token_for(ctx: &AppContext, owner: &Model) -> String {
    roolify::models::api_tokens::issue(&ctx.db, "ci", "admin", owner.id)
        .await
        .unwrap()
        .1
}

#[tokio::test]
#[serial]
async fn api_tokens_act_with_their_owners_role() {
    request::<App, _, _>(|server, ctx| async move {
        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let vt = token_for(&ctx, &viewer).await;
        let dt = token_for(&ctx, &dev).await;

        server
            .get("/api/apps")
            .authorization_bearer(&vt)
            .await
            .assert_status_ok();
        let refused = server
            .post("/api/apps/nope/deploy")
            .authorization_bearer(&vt)
            .await;
        assert_eq!(refused.status_code(), 403);
        // Past the role check, the Developer's token reaches the app lookup.
        let allowed = server
            .post("/api/apps/nope/deploy")
            .authorization_bearer(&dt)
            .await;
        assert_eq!(allowed.status_code(), 404);

        // A token whose owner is gone does nothing.
        let mut orphan: api_tokens::ActiveModel = api_tokens::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        orphan.user_id = Set(None);
        orphan.update(&ctx.db).await.unwrap();
        assert_eq!(
            server
                .get("/api/apps")
                .authorization_bearer(&vt)
                .await
                .status_code(),
            401
        );
    })
    .await;
}

/// The invite link from the members page after inviting `email`.
async fn invite(server: &TestServer, t: &str, email: &str, role: &str) -> String {
    let res = server
        .post("/settings/members/invites")
        .form(&[("authenticity_token", t), ("email", email), ("role", role)])
        .await;
    res.assert_status_ok();
    let html = res.text();
    let start = html.find("/invite/inv_").expect("link shown without SMTP");
    html[start..].split('"').next().unwrap().to_string()
}

#[tokio::test]
#[serial]
async fn an_invite_link_sets_a_password_once() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let link = invite(&server, &t, "New@Example.com", "developer").await;
        for (email, role, says) in [
            ("Admin@Example.com", "viewer", "already a member"),
            ("not-an-email", "viewer", "valid email"),
            (
                "x@example.com",
                "owner",
                "Choose Admin, Developer or Viewer",
            ),
        ] {
            let bad = server
                .post("/settings/members/invites")
                .form(&[
                    ("authenticity_token", t.as_str()),
                    ("email", email),
                    ("role", role),
                ])
                .await;
            assert_eq!(bad.status_code(), 422, "{email}");
            assert!(bad.text().contains(says), "{email}");
        }

        let page = server.get("/settings/members").await.text();
        assert!(page.contains("admin@example.com"), "members listed");
        assert!(page.contains("new@example.com"), "pending invite listed");
        assert!(page.contains("Link works until"));

        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        let form = server.get(&link).await;
        form.assert_status_ok();
        assert!(form.text().contains("new@example.com"));
        let t = csrf(&server, &link).await;
        let short = server
            .post(&link)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "New"),
                ("password", "short"),
            ])
            .await;
        assert_eq!(short.status_code(), 422);
        let joined = server
            .post(&link)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "New"),
                ("password", PASSWORD),
            ])
            .await;
        joined.assert_status_see_other();
        assert_eq!(joined.header("location"), "/projects");
        let m = Model::find_by_email(&ctx.db, "new@example.com")
            .await
            .unwrap();
        assert_eq!(m.role(), Role::Developer);
        assert!(m.verify_password(PASSWORD));
        server.get("/projects").await.assert_status_ok();

        let used = server.get(&link).await;
        assert_eq!(used.status_code(), 410);
        assert!(used.text().contains("This invite is no longer valid"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_expired_invite_is_no_longer_valid() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        // No panel address: the link follows the scheme the proxy saw.
        let mut s = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap();
        s.public_ip = None;
        s.panel_domain = None;
        ctx.shared_store.insert(s);
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let res = server
            .post("/settings/members/invites")
            .add_header("Host", "panel.example.com")
            .add_header("X-Forwarded-Proto", "https")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "late@example.com"),
                ("role", "viewer"),
            ])
            .await;
        assert!(
            res.text().contains("https://panel.example.com/invite/inv_"),
            "{}",
            res.text()
        );
        let link = invite(&server, &t, "late@example.com", "viewer").await;
        let mut row: invites::ActiveModel = invites::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.expires_at = Set((chrono::Utc::now() - chrono::Duration::days(8)).into());
        row.update(&ctx.db).await.unwrap();

        let res = server.get(&link).await;
        assert_eq!(res.status_code(), 410);
        assert!(res.text().contains("This invite is no longer valid"));
        let page = server.get("/settings/members").await.text();
        assert!(!page.contains("late@example.com"), "expired is not pending");
        assert!(invites::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_invite_is_emailed_through_the_email_channel() {
    use roolify::notify::{ChannelConfig, Notifier, Tls};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let fake = super::fakes::fake_notifier::FakeNotifier::default();
        ctx.shared_store
            .insert::<std::sync::Arc<dyn Notifier>>(std::sync::Arc::new(fake.clone()));
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let smtp = ChannelConfig::Email {
            host: "smtp.example.com".into(),
            port: 587,
            tls: Tls::Starttls,
            username: String::new(),
            password: String::new(),
            from: "panel@example.com".into(),
            to: "ops@example.com".into(),
        };
        roolify::notify::create(&ctx.db, &key, "Mail", &smtp, false)
            .await
            .unwrap();
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let res = server
            .post("/settings/members/invites")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "new@example.com"),
                ("role", "viewer"),
            ])
            .await;
        res.assert_status_ok();
        assert!(res.text().contains("Invite emailed to new@example.com"));
        assert!(
            !res.text().contains("/invite/inv_"),
            "link stays in the email"
        );
        assert_eq!(fake.sent(), vec![("email".into(), "member.invited".into())]);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn removing_a_member_ends_their_sessions_and_tokens() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let tok = token_for(&ctx, &dev).await;
        // The member's own session cookie, working before the removal.
        let cookies = loco_rs::auth::session::sign_in_cookies(&ctx, dev.pid.to_string())
            .await
            .unwrap();
        for c in cookies.clone() {
            server.add_cookie(c);
        }
        server.get("/projects").await.assert_status_ok();

        server.clear_cookies();
        let t = as_member(&mut server, &ctx, &admin).await;
        server
            .post(&format!("/settings/members/{}/delete", dev.pid))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();

        assert!(Model::find_by_email(&ctx.db, "dev@example.com")
            .await
            .is_err());
        assert_eq!(
            server
                .get("/api/apps")
                .authorization_bearer(&tok)
                .await
                .status_code(),
            401
        );
        // Their old cookie now reads as signed out, never as an error.
        server.clear_cookies();
        for c in cookies {
            server.add_cookie(c);
        }
        let res = server.get("/projects").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/login");
        let res = server
            .get("/projects")
            .add_header("HX-Request", "true")
            .await;
        res.assert_status_ok();
        assert_eq!(res.header("hx-redirect"), "/login");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_last_admin_cannot_be_removed() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let res = server
            .post(&format!("/settings/members/{}/delete", admin.pid))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("You cannot remove the last admin."));
        assert!(Model::find_by_email(&ctx.db, "admin@example.com")
            .await
            .is_ok());

        // With a second admin, one of them may go.
        let other = member(&ctx, "other@example.com", Role::Admin).await;
        server
            .post(&format!("/settings/members/{}/delete", other.pid))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
    })
    .await;
}

async fn save_compose(
    server: &TestServer,
    t: &str,
    slug: &str,
    file: &str,
) -> axum_test::TestResponse {
    // Its App first; a second call finds it made.
    server
        .post("/groups")
        .form(&[
            ("authenticity_token", t),
            ("name", slug),
            ("project_id", "1"),
        ])
        .await;
    server
        .post("/apps")
        .form(&[
            ("authenticity_token", t),
            ("group", slug),
            ("name", "app"),
            ("source", "compose"),
            ("compose", file),
            ("port", "80"),
        ])
        .await
}

#[tokio::test]
#[serial]
async fn a_developer_cannot_save_a_compose_file_that_reaches_the_host() {
    use roolify::models::_entities::apps;
    use sea_orm::PaginatorTrait;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let privileged = "services:\n  x:\n    image: alpine\n    privileged: true\n";
        let root = "services:\n  x:\n    image: alpine\n    volumes: [\"/:/host\"]\n";
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &dev).await;
        for file in [privileged, root] {
            let res = save_compose(&server, &t, "stack", file).await;
            assert_eq!(res.status_code(), 422, "{file}");
            assert!(res.text().contains("x: "), "names the service");
        }
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
        save_compose(&server, &t, "plain", "services:\n  x:\n    image: alpine\n")
            .await
            .assert_status_see_other();

        // An Admin may run a file as written, and a Developer cannot then
        // change it without passing the screen.
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        save_compose(&server, &t, "stack", root)
            .await
            .assert_status_see_other();
        let t = as_member(&mut server, &ctx, &dev).await;
        let edit = server
            .post("/apps/stack-app/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("source", "compose"),
                ("compose", privileged),
                ("port", "80"),
            ])
            .await;
        assert_eq!(edit.status_code(), 422);
        let app = roolify::models::apps::Model::find_by_slug(&ctx.db, "stack-app")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(app.compose.as_deref(), Some(root));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_an_admin_changes_the_variables_of_an_admins_compose_file() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        // ${DATA} reaches a bind mount: a Developer setting DATA=/ is root.
        let file = "services:\n  x:\n    image: alpine\n    volumes: [\"${DATA}:/data\"]\n";
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        save_compose(&server, &t, "stack", file)
            .await
            .assert_status_see_other();
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &dev).await;
        let res = server
            .post("/apps/stack-app/env")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("key", "DATA"),
                ("value", "/"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        let app = roolify::models::apps::Model::find_by_slug(&ctx.db, "stack-app")
            .await
            .unwrap()
            .unwrap();
        assert!(roolify::models::env_vars::for_app(&ctx.db, app.id)
            .await
            .unwrap()
            .is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn re_inviting_an_email_says_the_old_link_stopped_working() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let first = invite(&server, &t, "new@example.com", "viewer").await;
        let res = server
            .post("/settings/members/invites")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "NEW@example.com"),
                ("role", "developer"),
            ])
            .await;
        res.assert_status_ok();
        assert!(res.text().contains(
            "Replaced the pending invite for new@example.com; the old link no longer works."
        ));
        assert_eq!(server.get(&first).await.status_code(), 410);
        // A first invite says nothing of the kind.
        let other = server
            .post("/settings/members/invites")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("email", "other@example.com"),
                ("role", "viewer"),
            ])
            .await;
        assert!(!other.text().contains("Replaced the pending invite"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_member_row_shows_2fa_and_the_reset_button() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        two_factors::ActiveModel {
            user_id: Set(dev.id),
            enabled: Set(true),
            must_enroll: Set(false),
            recovery_codes: Set("[]".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        as_member(&mut server, &ctx, &admin).await;
        let page = server.get("/settings/members").await.text();
        let reset = format!("/settings/members/{}/two-factor/reset", dev.pid);
        assert!(page.contains(&reset), "reset button in the member row");
        // The reset revokes the member's tokens: the confirm says so, like Remove.
        assert!(
            page.contains(
                "Reset two-factor login for dev@example.com? Their sessions end and their API \
                 tokens stop working; they set it up again at their next sign-in."
            ),
            "{page}"
        );
        assert_eq!(page.matches("2FA on").count(), 1, "only dev has 2FA");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_invite_signs_in_with_its_sign_in_time() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        let link = invite(&server, &t, "new@example.com", "viewer").await;
        server
            .post("/logout")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        let before = roolify::models::two_factors::now_ms();
        let t = csrf(&server, &link).await;
        server
            .post(&link)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("name", "New"),
                ("password", PASSWORD),
            ])
            .await
            .assert_status_see_other();
        // A cut-off older than the sign-in keeps the session; a session
        // with no sign-in time would be ended by it.
        let m = Model::find_by_email(&ctx.db, "new@example.com")
            .await
            .unwrap();
        two_factors::ActiveModel {
            user_id: Set(m.id),
            enabled: Set(false),
            must_enroll: Set(false),
            recovery_codes: Set("[]".into()),
            sessions_after: Set(Some(before)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        server.get("/projects").await.assert_status_ok();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_token_cannot_change_the_variables_of_an_admins_compose_file() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let file = "services:\n  x:\n    image: alpine\n    volumes: [\"${DATA}:/data\"]\n";
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        save_compose(&server, &t, "stack", file)
            .await
            .assert_status_see_other();
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let tok = token_for(&ctx, &dev).await;
        let put = server
            .put("/api/apps/stack-app/variables")
            .authorization_bearer(&tok)
            .json(&serde_json::json!({"key": "DATA", "value": "/"}))
            .await;
        assert_eq!(put.status_code(), 403);
        let del = server
            .delete("/api/apps/stack-app/variables/DATA")
            .authorization_bearer(&tok)
            .await;
        assert_eq!(del.status_code(), 403);
        let mcp: serde_json::Value = server
            .post("/api/mcp")
            .authorization_bearer(&tok)
            .json(
                &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "set_variable",
                    "arguments": {"app": "stack-app", "key": "DATA", "value": "/"}}}),
            )
            .await
            .json();
        assert_eq!(mcp["result"]["isError"], true, "{mcp}");
        let app = roolify::models::apps::Model::find_by_slug(&ctx.db, "stack-app")
            .await
            .unwrap()
            .unwrap();
        assert!(roolify::models::env_vars::for_app(&ctx.db, app.id)
            .await
            .unwrap()
            .is_empty());

        // App variables reach the file too: ?app=true, MCP "shared" and a
        // bare App slug all go through the same rule.
        let mut g: roolify::models::_entities::app_groups::ActiveModel =
            roolify::models::_entities::app_groups::Entity::find_by_id(app.group_id.unwrap())
                .one(&ctx.db)
                .await
                .unwrap()
                .unwrap()
                .into();
        g.slug = Set("stackapp".into());
        g.update(&ctx.db).await.unwrap();
        for path in [
            "/api/apps/stack-app/variables?app=true",
            "/api/apps/stackapp/variables",
        ] {
            let put = server
                .put(path)
                .authorization_bearer(&tok)
                .json(&serde_json::json!({"key": "DATA", "value": "/"}))
                .await;
            assert_eq!(put.status_code(), 403, "{path}");
        }
        for path in [
            "/api/apps/stack-app/variables/DATA?app=true",
            "/api/apps/stackapp/variables/DATA",
        ] {
            let del = server.delete(path).authorization_bearer(&tok).await;
            assert_eq!(del.status_code(), 403, "{path}");
        }
        let shared: serde_json::Value = server
            .post("/api/mcp")
            .authorization_bearer(&tok)
            .json(
                &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "set_variable", "arguments":
                    {"app": "stack", "shared": true, "key": "DATA", "value": "/"}}}),
            )
            .await
            .json();
        assert_eq!(shared["result"]["isError"], true, "{shared}");
        assert!(roolify::models::groups::env(&ctx.db, app.group_id.unwrap())
            .await
            .unwrap()
            .is_empty());
        // The admin's own token still may.
        let own = token_for(&ctx, &admin).await;
        server
            .put("/api/apps/stack-app/variables")
            .authorization_bearer(&own)
            .json(&serde_json::json!({"key": "DATA", "value": "/srv"}))
            .await
            .assert_status_ok();
    })
    .await;
}

/// The App `blog` and fake Docker and Caddy, so its pages render.
async fn blog(ctx: &AppContext) {
    use std::sync::Arc;
    ctx.shared_store
        .insert::<Arc<dyn roolify::engine::Engine>>(Arc::new(
            super::fakes::fake_engine::FakeEngine::default(),
        ));
    ctx.shared_store
        .insert::<Arc<dyn roolify::proxy::Proxy>>(Arc::new(
            super::fakes::fake_proxy::FakeProxy::default(),
        ));
    roolify::models::_entities::apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("traefik/whoami:v1.11.0".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
}

/// What a member's role decides on the pages: the controls that change
/// something, and the Admin-only Settings tabs.
const CHANGES: [&str; 6] = [
    "href=\"/projects/new\"",
    "action=\"/apps/blog/deploy\"",
    "href=\"/apps/blog/terminal\"",
    "action=\"/apps/blog/delete\"",
    ">Save</button>",
    "hx-post=\"/apps/blog/env\"",
];
const ADMIN_TABS: [&str; 3] = [
    "href=\"/settings\"",
    "href=\"/settings/members\"",
    "href=\"/settings/servers\"",
];

async fn pages(server: &axum_test::TestServer) -> String {
    let mut html = String::new();
    for page in [
        "/projects",
        "/apps/blog",
        "/apps/blog/settings",
        "/apps/blog/environment",
        "/settings/security",
    ] {
        let res = server.get(page).await;
        res.assert_status_ok();
        html.push_str(&res.text());
    }
    html
}

#[tokio::test]
#[serial]
async fn a_viewer_sees_no_control_their_role_cannot_use() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        blog(&ctx).await;
        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        let t = as_member(&mut server, &ctx, &viewer).await;
        let html = pages(&server).await;
        for c in CHANGES.iter().chain(&ADMIN_TABS) {
            assert!(!html.contains(c), "a Viewer sees {c}");
        }
        // Settings in the sidebar leads to their own Security page.
        assert!(html.contains("href=\"/settings/security\""));
        // Hiding is not the check: the server still refuses.
        let deploy = server
            .post("/apps/blog/deploy")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(deploy.status_code(), 403);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_developer_sees_the_controls_but_not_the_admin_settings() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        blog(&ctx).await;
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        as_member(&mut server, &ctx, &dev).await;
        let html = pages(&server).await;
        for c in CHANGES {
            assert!(html.contains(c), "a Developer misses {c}");
        }
        for c in ADMIN_TABS {
            assert!(!html.contains(c), "a Developer sees {c}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_sees_every_control() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        blog(&ctx).await;
        let admin = member(&ctx, "boss@example.com", Role::Admin).await;
        as_member(&mut server, &ctx, &admin).await;
        let html = pages(&server).await;
        for c in CHANGES.iter().chain(&ADMIN_TABS) {
            assert!(html.contains(c), "an Admin misses {c}");
        }
    })
    .await;
}

async fn stack_pages(server: &TestServer) -> String {
    let mut html = String::new();
    for page in [
        "/apps/stack-app/environment",
        "/apps/stack-app/settings",
        "/groups/stack?view=app",
    ] {
        let res = server.get(page).await;
        res.assert_status_ok();
        html.push_str(&res.text());
    }
    html
}

#[tokio::test]
#[serial]
async fn a_developer_sees_no_control_an_admins_compose_file_keeps_for_admins() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        blog(&ctx).await;
        // ${DATA} reaches a bind mount: its variables are for admins only.
        let file = "services:\n  x:\n    image: alpine\n    volumes: [\"${DATA}:/data\"]\n";
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        save_compose(&server, &t, "stack", file)
            .await
            .assert_status_see_other();
        let admin_only = [
            "hx-post=\"/apps/stack-app/env\"",
            "hx-post=\"/groups/stack/env\"",
            "action=\"/apps/stack-app/project\"",
            ">Turn previews on</button>",
        ];
        let html = stack_pages(&server).await;
        for c in admin_only {
            assert!(html.contains(c), "an Admin misses {c}");
        }
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        as_member(&mut server, &ctx, &dev).await;
        let html = stack_pages(&server).await;
        for c in admin_only {
            assert!(!html.contains(c), "a Developer sees {c}");
        }
        assert!(html.contains("Only an admin changes them"));
        // Other Apps keep their controls for a Developer.
        let blog = server.get("/apps/blog/environment").await.text();
        assert!(blog.contains("hx-post=\"/apps/blog/env\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_gets_no_add_environment_form() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        new_project(&server, &t, "shop").await;
        let form = "action=\"/projects/shop/environments\"";
        assert!(server
            .get("/projects/shop/settings")
            .await
            .text()
            .contains(form));
        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        as_member(&mut server, &ctx, &viewer).await;
        assert!(!server
            .get("/projects/shop/settings")
            .await
            .text()
            .contains(form));
    })
    .await;
}

async fn image_app(
    server: &TestServer,
    t: &str,
    slug: &str,
    advanced: &str,
) -> axum_test::TestResponse {
    // Its App first; a second call finds it made.
    server
        .post("/groups")
        .form(&[
            ("authenticity_token", t),
            ("name", slug),
            ("project_id", "1"),
        ])
        .await;
    server
        .post("/apps")
        .form(&[
            ("authenticity_token", t),
            ("group", slug),
            ("name", "app"),
            ("image", "traefik/whoami:v1.11.0"),
            ("port", "80"),
            ("advanced", advanced),
        ])
        .await
}

#[tokio::test]
#[serial]
async fn only_an_admin_publishes_host_ports() {
    use roolify::models::_entities::apps;
    use sea_orm::PaginatorTrait;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let ports = "ports: ['8080:80']";
        let compose = "services:\n  x:\n    image: alpine\n    ports: ['8080:80']\n";
        let dev = member(&ctx, "dev@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &dev).await;
        super::support::app(&ctx, "mail").await;
        let res = image_app(&server, &t, "web", ports).await;
        assert_eq!(res.status_code(), 422);
        let res = save_compose(&server, &t, "stack", compose).await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("x: Only an Admin can publish host ports"));
        let res = server
            .post("/services")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("template", "mailpit"),
                ("group", "mail"),
                ("project_id", "1"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Only an Admin can publish host ports"));
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);

        // An Admin may, and a Developer then edits the rest of the component.
        let admin = member(&ctx, "admin@example.com", Role::Admin).await;
        let t = as_member(&mut server, &ctx, &admin).await;
        image_app(&server, &t, "web", ports)
            .await
            .assert_status_see_other();
        save_compose(&server, &t, "stack", compose)
            .await
            .assert_status_see_other();
        server
            .post("/services")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("template", "mailpit"),
                ("group", "mail"),
                ("project_id", "1"),
            ])
            .await
            .assert_status_see_other();
        let t = as_member(&mut server, &ctx, &dev).await;
        server
            .post("/apps/web-app/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "traefik/whoami:v1.11.1"),
                ("port", "80"),
                ("advanced", ports),
            ])
            .await
            .assert_status_see_other();
        let res = server
            .post("/apps/web-app/settings")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("image", "traefik/whoami:v1.11.1"),
                ("port", "80"),
                ("advanced", "ports: ['9090:80']"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Only an Admin can publish host ports"));
    })
    .await;
}
