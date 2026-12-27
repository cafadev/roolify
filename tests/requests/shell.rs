use loco_rs::testing::prelude::*;
use roolify::app::App;
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn side_menu_marks_the_active_section() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let page = server.get("/apps").await.text();
        assert!(page.contains("class=\"rail\""), "no rail");
        // The rail: the places on top, Panel, You and Sign out at the
        // bottom, each with its name in words for a screen reader.
        for part in ["topbar", "rail-end"] {
            assert!(page.contains(&format!("class=\"{part}\"")), "no {part}");
        }
        assert!(page.contains(">All projects</a>"), "no All projects link");
        for name in [
            "Apps", "Servers", "Backups", "Activity", "Team", "Panel", "You", "Sign out",
        ] {
            assert!(page.contains(&format!(">{name}</span>")), "no {name} label");
        }
        assert!(
            !page.contains("href=\"/deployments\""),
            "deploys live in each app"
        );
        assert!(
            !page.contains("aria-current=\"page\" href=\"/projects\""),
            "All projects is current only on /projects"
        );
        // The dashboard lists the projects itself: no list beside the rail,
        // and the rail's Apps is the current place.
        let dash = server.get("/projects").await.text();
        assert!(!dash.contains("class=\"menu\""), "a list on the dashboard");
        assert!(
            dash.contains("class=\"on\" aria-current=\"true\" href=\"/projects\" title=\"Apps\""),
            "Apps not current on /projects"
        );
        assert!(page.contains("/static/vendor/evoheim-2.0.0.css"));
        assert!(page.contains("data-theme=\"dark\""));
        assert!(
            !page.contains(">Theme</span>"),
            "dark only: no theme switch"
        );
        let login = server.get("/login").await.text();
        assert!(!login.contains("class=\"rail\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sidebar_lists_projects_with_their_apps_and_marks_the_current_app() {
    use roolify::models::_entities::{app_groups, apps, projects};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let p = projects::ActiveModel {
            name: Set("Evoheim".into()),
            slug: Set("evoheim".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let group = |slug: &str, preview_of: Option<i64>| app_groups::ActiveModel {
            project_id: Set(p.id),
            name: Set(slug.into()),
            slug: Set(slug.into()),
            previews: Set(false),
            preview_of: Set(preview_of),
            preview_number: Set(preview_of.map(|_| 5)),
            preview_closing: Set(false),
            ..Default::default()
        };
        let chat = group("chat-api", None).insert(&ctx.db).await.unwrap();
        group("crm", None).insert(&ctx.db).await.unwrap();
        group("chat-api-pr-5", Some(chat.id))
            .insert(&ctx.db)
            .await
            .unwrap();
        apps::ActiveModel {
            slug: Set("chat-api-web".into()),
            image: Set("img:1".into()),
            port: Set(80),
            project_id: Set(p.id),
            group_id: Set(Some(chat.id)),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // The bar on top: where you are, and its two switchers.
        let menu = |html: &str| {
            let s = html.find("class=\"topbar\"").unwrap();
            html[s..s + html[s..].find("</header>").unwrap()].to_string()
        };
        let page = menu(&server.get("/apps/chat-api-web").await.text());
        assert!(
            page.contains(
                "class=\"evh-menu__item on\" aria-current=\"true\" href=\"/projects/evoheim\""
            ),
            "{page}"
        );
        // Inside a project a second switcher lists its Apps.
        assert!(page.contains("aria-controls=\"pick-app\""), "{page}");
        assert!(
            page.contains(
                "class=\"evh-menu__item app on\" aria-current=\"true\" href=\"/groups/chat-api\""
            ),
            "{page}"
        );
        assert!(
            page.contains("class=\"evh-menu__item app\" href=\"/groups/crm\""),
            "{page}"
        );
        assert!(!page.contains("chat-api-pr-5"), "previews stay out: {page}");
        // Outside a project only the project switcher shows.
        let dash = menu(&server.get("/projects").await.text());
        assert!(dash.contains("href=\"/projects/evoheim\""), "{dash}");
        assert!(!dash.contains("pick-app"), "{dash}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn sidebar_lists_an_app_once_from_the_first_environment() {
    use roolify::models::_entities::{app_groups, environments};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let pid = roolify::models::projects::DEFAULT_ID;
        let first = roolify::models::environments::default_for(&ctx.db, pid)
            .await
            .unwrap();
        let staging = environments::ActiveModel {
            project_id: Set(pid),
            name: Set("staging".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        // Staging's copy is inserted first, so only the ordering picks prod.
        for (slug, env) in [("web-staging", staging.id), ("web", first.id)] {
            app_groups::ActiveModel {
                project_id: Set(pid),
                name: Set("web".into()),
                slug: Set(slug.into()),
                environment_id: Set(Some(env)),
                previews: Set(false),
                preview_closing: Set(false),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        let html = server.get("/projects/default").await.text();
        let s = html.find("class=\"topbar\"").unwrap();
        let menu = &html[s..s + html[s..].find("</header>").unwrap()];
        assert_eq!(menu.matches(">web</a>").count(), 1, "{menu}");
        assert!(menu.contains("href=\"/groups/web\""), "{menu}");
        assert!(!menu.contains("/groups/web-staging"), "{menu}");
        // Staging's copy is the same App: its one link reads as current.
        let html = server.get("/groups/web-staging").await.text();
        let s = html.find("class=\"topbar\"").unwrap();
        let menu = &html[s..s + html[s..].find("</header>").unwrap()];
        assert!(
            menu.contains(
                "class=\"evh-menu__item app on\" aria-current=\"page\" href=\"/groups/web\""
            ),
            "{menu}"
        );
    })
    .await;
}
