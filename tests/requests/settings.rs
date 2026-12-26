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
        assert_eq!(
            body.matches("Not set").count(),
            3,
            "panel domain, email and base domain"
        );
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

/// Each form that opens in the drawer: the page that links to it, the
/// form's own page, and where it posts.
const DRAWER_FORMS: [(&str, &str, &str); 14] = [
    (
        "/settings/servers",
        "/settings/servers/new",
        "/settings/servers",
    ),
    (
        "/settings/log-drains",
        "/settings/log-drains/new",
        "/settings/log-drains",
    ),
    ("/settings", "/settings/bucket", "/settings/backups/target"),
    ("/settings", "/settings/github", "/settings/github"),
    (
        "/settings/import",
        "/settings/import/coolify",
        "/settings/import/coolify",
    ),
    (
        "/settings/alerts",
        "/settings/alerts/thresholds",
        "/settings/alerts",
    ),
    (
        "/settings/alerts",
        "/settings/channels/new",
        "/settings/channels",
    ),
    (
        "/settings/registries",
        "/settings/registries/new",
        "/settings/registries",
    ),
    (
        "/settings/members",
        "/settings/members/invites/new",
        "/settings/members/invites",
    ),
    (
        "/settings/api",
        "/settings/api/tokens/new",
        "/settings/api/tokens",
    ),
    (
        "/settings/sign-in",
        "/settings/sign-in/google",
        "/settings/sign-in/google",
    ),
    (
        "/projects/default/settings",
        "/projects/default/edit",
        "/projects/default",
    ),
    (
        "/apps/blog/settings",
        "/apps/blog/volumes/new",
        "/apps/blog/volumes",
    ),
    (
        "/apps/blog/settings",
        "/apps/blog/routing",
        "/apps/blog/routing",
    ),
];

#[tokio::test]
#[serial]
async fn every_drawer_form_is_a_page_of_its_own() {
    use sea_orm::ActiveModelTrait;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        roolify::models::_entities::apps::ActiveModel {
            slug: sea_orm::Set("blog".into()),
            image: sea_orm::Set("traefik/whoami:v1.11.0".into()),
            port: sea_orm::Set(80),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        for (list, form, action) in DRAWER_FORMS {
            let page = server.get(list).await.text();
            assert!(
                page.contains(&format!("href=\"{form}\" data-drawer")),
                "{list} links {form}"
            );
            let res = server.get(form).await;
            res.assert_status_ok();
            let html = res.text();
            assert!(
                html.contains(&format!("action=\"{action}\"")),
                "{form} posts to {action}"
            );
            // On its own page it is a full page with the sidebar, and its
            // actions sit in the footer the drawer pins.
            assert!(html.contains("class=\"rail\""), "{form}");
            assert!(html.contains("class=\"evh-actions form-acts\""), "{form}");
        }
    })
    .await;
}

const SECTIONS: [&str; 14] = [
    "/settings/servers",
    "/settings/disk",
    "/settings/registries",
    "/settings/members",
    "/settings/sign-in",
    "/settings/api",
    "/settings/security",
    "/settings/alerts",
    "/settings/log-drains",
    "/settings/audit",
    "/settings/terminal",
    "/settings/import",
    "/settings",
    "/settings/update",
];

/// The Settings part of the sidebar on `page`.
fn sidebar(page: &str) -> &str {
    let start = page.find("aria-label=\"Settings\"").expect("settings nav");
    &page[start..start + page[start..].find("</nav>").unwrap()]
}

#[tokio::test]
#[serial]
async fn an_admin_reaches_every_setting_from_the_settings_menu() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        // Outside Settings the menu lists projects; the gear opens Settings.
        let projects = server.get("/projects").await.text();
        assert!(!projects.contains("aria-label=\"Settings\""));
        assert!(projects.contains("class=\"to-sets\" href=\"/settings\""));
        let page = server.get("/settings/update").await.text();
        let nav = sidebar(&page);
        for href in SECTIONS {
            assert!(nav.contains(&format!("href=\"{href}\"")), "{href} missing");
        }
        for heading in ["Infrastructure", "Access", "Operations", "System"] {
            assert!(nav.contains(heading), "{heading} missing");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_open_setting_is_marked_current_and_only_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        for (path, current) in [
            ("/settings", "/settings"),
            ("/settings/alerts", "/settings/alerts"),
            ("/settings/servers/new", "/settings/servers"),
            ("/settings/import", "/settings/import"),
        ] {
            let page = server.get(path).await.text();
            let nav = sidebar(&page);
            assert_eq!(nav.matches("aria-current=\"page\"").count(), 1, "{path}");
            assert!(
                nav.contains(&format!("aria-current=\"page\" href=\"{current}\"")),
                "{path} marks {current}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn members_below_admin_see_only_security() {
    use roolify::models::users::Role;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        for (email, role) in [
            ("dev@example.com", Role::Developer),
            ("viewer@example.com", Role::Viewer),
        ] {
            let m = super::members::member(&ctx, email, role).await;
            super::members::as_member(&mut server, &ctx, &m).await;
            let page = server.get("/settings/security").await.text();
            let nav = sidebar(&page);
            assert!(nav.contains("href=\"/settings/security\""));
            for href in SECTIONS.iter().filter(|h| **h != "/settings/security") {
                assert!(
                    !nav.contains(&format!("href=\"{href}\"")),
                    "{email} sees {href}"
                );
            }
            for heading in ["Infrastructure", "Operations", "System"] {
                assert!(!nav.contains(heading), "{email} sees {heading}");
            }
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_edits_the_server_values_and_the_proxy_takes_them() {
    use std::sync::Arc;

    use super::fakes::fake_proxy::FakeProxy;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let proxy = FakeProxy::default();
        ctx.shared_store
            .insert::<Arc<dyn roolify::proxy::Proxy>>(Arc::new(proxy.clone()));
        let t = signed_in(&mut server, &ctx).await;
        assert!(server
            .get("/settings")
            .await
            .text()
            .contains("href=\"/settings/general\" data-drawer"));
        let form = server.get("/settings/general").await.text();
        // The environment's value shows as what an empty field falls back to.
        assert!(form.contains("placeholder=\"203.0.113.7\""));
        let post = |fields: [(&'static str, &'static str); 5]| {
            let mut all = vec![("authenticity_token", t.as_str())];
            all.extend(fields);
            server.post("/settings/general").form(&all)
        };

        // A malformed value is refused, and nothing is saved.
        for (bad, why) in [
            (("panel_domain", "Not A Domain"), "lowercase domain"),
            (("acme_email", "nobody"), "email like"),
            (("public_ip", "999.1.1.1"), "IPv4"),
            (("health_timeout_secs", "0"), "between"),
        ] {
            let mut fields = [
                ("panel_domain", ""),
                ("acme_email", ""),
                ("public_ip", ""),
                ("base_domain", ""),
                ("health_timeout_secs", ""),
            ];
            *fields.iter_mut().find(|f| f.0 == bad.0).unwrap() = bad;
            let res = post(fields).await;
            assert_eq!(res.status_code(), 422, "{bad:?}");
            assert!(res.text().contains(why), "{bad:?}");
        }
        assert!(proxy.configs().is_empty());

        post([
            ("panel_domain", "Panel.Example.com "),
            ("acme_email", "ops@example.com"),
            ("public_ip", "198.51.100.9"),
            ("base_domain", "*.apps.example.com"),
            ("health_timeout_secs", "90"),
        ])
        .await
        .assert_status_see_other();
        let page = server.get("/settings").await.text();
        for shown in [
            "panel.example.com",
            "ops@example.com",
            "198.51.100.9",
            "90 s",
        ] {
            assert!(page.contains(shown), "{shown}");
        }
        assert!(!page.contains("Not set"));
        // Caddy got the new domain and the certificate email at once.
        let caddy = proxy.configs().last().unwrap().to_string();
        assert!(caddy.contains("panel.example.com"));
        assert!(caddy.contains("ops@example.com"));
        // What the next boot reads.
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let saved = roolify::settings::Overrides::load(&ctx.db, &key)
            .await
            .unwrap();
        assert_eq!(saved.base_domain.as_deref(), Some("apps.example.com"));
        assert_eq!(saved.health_timeout_secs, Some(90));

        // An empty field goes back to the environment's value.
        post([
            ("panel_domain", ""),
            ("acme_email", ""),
            ("public_ip", ""),
            ("base_domain", ""),
            ("health_timeout_secs", ""),
        ])
        .await
        .assert_status_see_other();
        let page = server.get("/settings").await.text();
        assert!(page.contains("203.0.113.7"));
        assert_eq!(page.matches("Not set").count(), 3);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_panel_domain_an_app_answers_on_is_refused() {
    use roolify::models::apps;
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        apps::ActiveModel {
            slug: Set("shop".into()),
            image: Set("img:1".into()),
            port: Set(80),
            domain: Set(Some("shop.example.com".into())),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let res = server
            .post("/settings/general")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("panel_domain", "shop.example.com"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("already used by shop"));
        let res = server
            .post("/settings/general")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("base_domain", "example.com"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("shop.example.com is under example.com"));
    })
    .await;
}
