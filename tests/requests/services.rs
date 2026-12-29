//! The service catalog: browse, search and install a template.
use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, deployments, env_vars},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serial_test::serial;

use super::support::{app, config, signed_in};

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
        assert!(
            list.contains("<table class=\"evh-table catalog\""),
            "{list}"
        );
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
        // The newer engines too, each with its pinned image and tags.
        for (kind, image, tag) in [
            ("mariadb", "mariadb:11.8", "10.11"),
            ("clickhouse", "clickhouse/clickhouse-server:26.8", "26.3"),
            ("keydb", "eqalpha/keydb:latest", "latest"),
            (
                "dragonfly",
                "docker.dragonflydb.io/dragonflydb/dragonfly:v2.1.0",
                "v1.40.2",
            ),
        ] {
            assert!(
                html.contains(&format!("databases/new?kind={kind}\">")),
                "{kind}"
            );
            let form = server
                .get(&format!("/projects/default/databases/new?kind={kind}"))
                .await
                .text();
            assert!(form.contains(&format!("value=\"{image}\"")), "{form}");
            assert!(form.contains(&format!("data-tag=\"{tag}\"")), "{kind}");
        }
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

async fn install<'a>(
    server: &axum_test::TestServer,
    t: &'a str,
    slug: &'a str,
    extra: &[(&'a str, &'a str)],
) -> axum_test::TestResponse {
    let mut form = vec![
        ("authenticity_token", t),
        ("template", "umami"),
        ("group", slug),
        ("project_id", "1"),
    ];
    form.extend_from_slice(extra);
    server.post("/services").form(&form).await
}

#[tokio::test]
#[serial]
async fn install_adds_its_components_to_the_app() {
    use roolify::models::_entities::{app_groups, app_volumes, group_deployments, group_env_vars};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        // Without an App there is nothing to join.
        let loose = install(&server, &t, "", &[]).await;
        assert_eq!(loose.status_code(), 422);
        assert!(loose.text().contains("Pick the App it belongs to"));
        app(&ctx, "stats").await;
        let form = server
            .get("/projects/default/services/new/umami")
            .await
            .text();
        assert!(
            form.contains("name=\"image:postgresql\" value=\"postgres:16-alpine\""),
            "{form}"
        );
        let res = install(
            &server,
            &t,
            "stats",
            &[("image:postgresql", "postgres:17-alpine")],
        )
        .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/groups/stats");

        let g = app_groups::Entity::find()
            .filter(app_groups::Column::Slug.eq("stats"))
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let mut parts = apps::Entity::find()
            .filter(apps::Column::GroupId.eq(g.id))
            .all(&ctx.db)
            .await
            .unwrap();
        parts.sort_by(|a, b| a.slug.cmp(&b.slug));
        let shape: Vec<(&str, &str, &str, i64)> = parts
            .iter()
            .map(|a| (a.slug.as_str(), a.role.as_str(), a.image.as_str(), a.port))
            .collect();
        assert_eq!(
            shape,
            [
                ("stats-postgresql", "internal", "postgres:17-alpine", 0),
                (
                    "stats-umami",
                    "public",
                    "ghcr.io/umami-software/umami:3.5.0",
                    3000
                ),
            ]
        );
        assert!(parts.iter().all(|a| a.kind != "compose"));
        let volumes = app_volumes::Entity::find()
            .filter(app_volumes::Column::AppId.eq(parts[0].id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(volumes[0].mount_path, "/var/lib/postgresql/data");
        let own = env_vars::Entity::find()
            .filter(env_vars::Column::AppId.eq(parts[1].id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert!(own.iter().any(|v| v.key == "DATABASE_URL"));
        let app_vars: Vec<String> = group_env_vars::Entity::find()
            .filter(group_env_vars::Column::GroupId.eq(g.id))
            .all(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|v| v.key)
            .collect();
        assert!(
            app_vars.contains(&"SERVICE_PASSWORD_POSTGRES".to_string()),
            "{app_vars:?}"
        );
        assert!(app_vars.contains(&"POSTGRES_DB".to_string()));
        let queued = group_deployments::Entity::find()
            .filter(group_deployments::Column::GroupId.eq(g.id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(queued.len(), 1);
        let none = deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(parts[0].id))
            .all(&ctx.db)
            .await
            .unwrap();
        assert_eq!(none.len(), 1);

        // Twice in one App, its names and its secrets would clash.
        let taken = install(&server, &t, "stats", &[]).await;
        assert_eq!(taken.status_code(), 422);
        assert!(
            taken.text().contains("Pick another App."),
            "{}",
            taken.text()
        );
        app(&ctx, "stats3").await;
        let bad = install(&server, &t, "stats3", &[("image:umami", "umami latest")]).await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("umami: Image must not contain spaces."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_template_joins_an_app_without_touching_what_runs_there() {
    use roolify::models::_entities::group_deployments;
    use sea_orm::PaginatorTrait;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let g = app(&ctx, "shop").await;
        let web = apps::ActiveModel {
            slug: Set("shop-web".into()),
            name: Set(Some("web".into())),
            image: Set("nginx:1".into()),
            port: Set(80),
            group_id: Set(Some(g)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        install(&server, &t, "shop", &[])
            .await
            .assert_status_see_other();
        let names: Vec<Option<String>> = roolify::models::groups::components(&ctx.db, g)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(
            names,
            ["postgresql", "umami", "web"].map(|n| Some(n.to_string()))
        );
        // Only the two new services deploy: web keeps running as it is.
        let queued = deployments::Entity::find().all(&ctx.db).await.unwrap();
        assert_eq!(queued.len(), 2);
        assert!(queued.iter().all(|d| d.app_id != web.id));
        let whole = group_deployments::Entity::find().count(&ctx.db).await;
        assert_eq!(whole.unwrap(), 0, "no deploy of the whole App");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn install_reports_slug_collision() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        // A component stats-umami already exists in an App of its own.
        apps::ActiveModel {
            slug: Set("stats-umami".into()),
            image: Set("nginx:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        app(&ctx, "stats").await;
        let res = install(&server, &t, "stats", &[]).await;
        assert_eq!(res.status_code(), 422);
        assert!(
            res.text().contains("stats-umami is already taken."),
            "{}",
            res.text()
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn blocked_template_has_no_install_button() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let page = server
            .get("/projects/default/services/new/portainer")
            .await
            .text();
        assert!(
            page.contains("Needs full control of the server (Docker socket)."),
            "{page}"
        );
        assert!(!page.contains("action=\"/services\""));
        let res = server
            .post("/services")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("template", "portainer"),
                ("group", "p"),
                ("project_id", "1"),
            ])
            .await;
        assert_eq!(res.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn catalog_shows_blocked_reason() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let grid = server
            .get("/projects/default/services/new?q=portainer")
            .await
            .text();
        assert!(
            grid.contains("Needs full control of the server (Docker socket)."),
            "{grid}"
        );
        assert!(grid.contains(">Blocked<"));
        let list = server
            .get("/projects/default/services/new?q=portainer&view=list")
            .await
            .text();
        assert!(list.contains(">Blocked<"), "{list}");
        let ok = server
            .get("/projects/default/services/new?q=umami")
            .await
            .text();
        assert!(!ok.contains(">Blocked<"));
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
