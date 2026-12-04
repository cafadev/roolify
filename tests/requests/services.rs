//! The service catalog: browse, search and install a template.
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, deployments, env_vars},
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn the_catalog_lists_every_template_and_filters_by_search() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let page = server.get("/projects/default/services/new").await;
        page.assert_status_ok();
        let html = page.text();
        assert!(html.contains("uptime-kuma") && html.contains("Tested"));
        // Untested templates show without a search too.
        assert!(html.contains("href=\"/projects/default/services/new/n8n\""));
        assert!(html.contains("Untested"));
        let found = server
            .get("/projects/default/services/new?q=N8N")
            .await
            .text();
        assert!(
            found.contains("href=\"/projects/default/services/new/n8n\""),
            "{found}"
        );
        assert!(found.contains("Untested"));
        // A search narrows the tested list as well.
        assert!(!found.contains("href=\"/projects/default/services/new/uptime-kuma\""));
        server
            .get("/projects/default/services/new/nope")
            .await
            .assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_catalog_groups_by_category_with_databases_first() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let html = server.get("/projects/default/services/new").await.text();
        // Roolify's own databases lead, and open their own page.
        let dbs = html
            .find("id=\"cat-databases\"")
            .expect("a Databases section");
        let ai = html.find("id=\"cat-ai\"").expect("an AI section");
        assert!(dbs < ai);
        assert!(
            html.contains("href=\"/projects/default/databases/new?kind=postgres\">"),
            "{}",
            &html[html.find("kind=postgres").unwrap_or(0)..][..200]
        );
        assert!(!html.contains("kind=postgres\" data-drawer"));
        // Categories are filters; a filter keeps one section.
        assert!(html.contains("href=\"?category=ai\""));
        let only_ai = server
            .get("/projects/default/services/new?category=ai")
            .await
            .text();
        assert!(only_ai.contains("id=\"cat-ai\"") && !only_ai.contains("id=\"cat-databases\""));
        // A list view, as a table.
        let list = server
            .get("/projects/default/services/new?view=list")
            .await
            .text();
        assert!(list.contains("<table class=\"data catalog\""), "{list}");
        assert!(list.contains("href=\"/projects/default/services/new/uptime-kuma\""));
        // A known engine gets its own page: no picker, the image to edit.
        let form = server
            .get("/projects/default/databases/new?kind=redis")
            .await
            .text();
        assert!(
            form.contains("<input type=\"hidden\" name=\"kind\" value=\"redis\">"),
            "{form}"
        );
        assert!(!form.contains("type=\"radio\" name=\"kind\""));
        assert!(form.contains("value=\"redis:7-alpine\""));
        assert!(form.contains("data-tag=\"8-alpine\""));
        // An unknown one still offers the picker.
        let any = server
            .get("/projects/default/databases/new?kind=nope")
            .await
            .text();
        assert!(any.contains("type=\"radio\" name=\"kind\""), "{any}");
        // The project page no longer has its own New database button.
        let project = server.get("/projects/default").await.text();
        assert!(!project.contains("/databases/new"));
    })
    .await;
}

#[test]
fn categories_are_normalized() {
    use roolify::catalog::category;
    assert_eq!(category("database"), ("databases", "Databases"));
    assert_eq!(category("databases"), ("databases", "Databases"));
    assert_eq!(
        category("database,observability,developer-tools"),
        ("databases", "Databases")
    );
    assert_eq!(category("Mail"), ("email", "Email"));
    assert_eq!(category("devtools"), ("developer-tools", "Developer tools"));
    assert_eq!(category("Networking"), ("networking", "Networking"));
    assert_eq!(category("proxy"), ("networking", "Networking"));
    assert_eq!(category(""), ("other", "Other"));
    assert_eq!(category("ai"), ("ai", "AI"));
    assert_eq!(category("RSS"), ("rss", "RSS"));
}

async fn install(server: &axum_test::TestServer, t: &str, slug: &str) -> axum_test::TestResponse {
    server
        .post("/services")
        .form(&[
            ("authenticity_token", t),
            ("template", "umami"),
            ("slug", slug),
            ("project_id", "1"),
        ])
        .await
}

#[tokio::test]
#[serial]
async fn installing_a_template_creates_a_compose_app_with_its_secrets() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let form = server
            .get("/projects/default/services/new/umami")
            .await
            .text();
        assert!(form.contains("postgresql"), "{form}");
        install(&server, &t, "stats")
            .await
            .assert_status_see_other();
        install(&server, &t, "stats2")
            .await
            .assert_status_see_other();

        let app = apps::Entity::find()
            .filter(apps::Column::Slug.eq("stats"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(app.kind, "compose");
        assert_eq!(app.compose_service.as_deref(), Some("umami"));
        assert_eq!(app.port, 3000);
        assert!(app
            .compose
            .unwrap()
            .contains("ghcr.io/umami-software/umami"));
        let keys = |id| {
            let db = ctx.db.clone();
            async move {
                let mut v: Vec<(String, Vec<u8>)> = env_vars::Entity::find()
                    .filter(env_vars::Column::AppId.eq(id))
                    .all(&db)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|e| (e.key, e.value_sealed))
                    .collect();
                v.sort();
                v
            }
        };
        let a = keys(app.id).await;
        let names: Vec<&str> = a.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "SERVICE_PASSWORD_64_UMAMI",
                "SERVICE_PASSWORD_POSTGRES",
                "SERVICE_USER_POSTGRES"
            ]
        );
        let other = apps::Entity::find()
            .filter(apps::Column::Slug.eq("stats2"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let key = ctx
            .shared_store
            .get::<roolify::secrets::SecretKey>()
            .unwrap();
        let b = keys(other.id).await;
        assert_ne!(key.open(&a[1].1).unwrap(), key.open(&b[1].1).unwrap());
        let queued = deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(app.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(queued.len(), 1);

        let taken = install(&server, &t, "stats").await;
        assert_eq!(taken.status_code(), 422);
        assert!(taken.text().contains("stats is already taken."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn catalog_cards_show_the_vendored_logo_or_a_letter() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let html = server.get("/projects/default/services/new").await.text();
        assert!(
            html.contains(r#"src="/catalog/logos/uptime-kuma.svg""#),
            "{html}"
        );
        assert!(html.contains(r#"loading="lazy""#) && html.contains(r#"width="32""#));
        // peertube's logo was missing upstream: the first letter stands in.
        let found = server
            .get("/projects/default/services/new?q=peertube")
            .await
            .text();
        assert!(
            found.contains(r#"<span class="logo logo-letter" aria-hidden="true">P</span>"#),
            "{found}"
        );
        let page = server
            .get("/projects/default/services/new/uptime-kuma")
            .await
            .text();
        assert!(
            page.contains(r#"src="/catalog/logos/uptime-kuma.svg""#),
            "{page}"
        );

        let logo = server.get("/catalog/logos/uptime-kuma.svg").await;
        logo.assert_status_ok();
        assert_eq!(logo.header("content-type"), "image/svg+xml");
        assert!(logo
            .header("cache-control")
            .to_str()
            .unwrap()
            .contains("immutable"));
        assert!(!logo.as_bytes().is_empty());
        server
            .get("/catalog/logos/..%2Fsecret")
            .await
            .assert_status_not_found();
        server
            .get("/catalog/logos/nope.svg")
            .await
            .assert_status_not_found();
    })
    .await;
}
