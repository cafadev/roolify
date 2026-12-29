use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{alerts, apps, deployments, env_vars, metrics, projects},
        projects::Model as Project,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, PaginatorTrait};
use serial_test::serial;

use super::support::{config, machine, signed_in};

fn with_token<'a>(t: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", t)];
    f.extend_from_slice(fields);
    f
}

async fn shop(server: &axum_test::TestServer, t: &str, ctx: &loco_rs::app::AppContext) -> i64 {
    server
        .post("/projects")
        .form(&with_token(t, &[("name", "Shop"), ("slug", "shop")]))
        .await
        .assert_status_see_other();
    Project::find_by_slug(&ctx.db, "shop")
        .await
        .unwrap()
        .unwrap()
        .id
}

#[tokio::test]
#[serial]
async fn root_redirects_to_projects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let res = server.get("/").await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn creates_a_project_and_lists_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let res = server
            .post("/projects")
            .form(&with_token(
                &t,
                &[
                    ("name", "Shop"),
                    ("slug", "shop"),
                    ("description", "Online store"),
                ],
            ))
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects/shop");
        let index = server.get("/projects").await;
        index.assert_status_ok();
        assert!(index.text().contains("href=\"/projects/shop\""));
        assert!(index.text().contains("Default"));
        let bad = server
            .post("/projects")
            .form(&with_token(&t, &[("name", ""), ("slug", "Shop")]))
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("Name is required."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn renames_a_project() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let id = shop(&server, &t, &ctx).await;
        let res = server
            .post("/projects/shop")
            .form(&with_token(&t, &[("name", "Store"), ("slug", "store")]))
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects/store");
        let p = projects::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((p.name.as_str(), p.slug.as_str()), ("Store", "store"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_a_project_with_apps_is_refused() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let id = shop(&server, &t, &ctx).await;
        let pid = id.to_string();
        // An App with no services counts: it belongs to the project.
        server
            .post("/groups")
            .form(&with_token(
                &t,
                &[("name", "blog"), ("project_id", pid.as_str())],
            ))
            .await
            .assert_status_see_other();
        let res = server
            .post("/projects/shop/delete")
            .form(&with_token(&t, &[]))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Move or delete its apps first."));
        assert!(projects::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .is_some());
        assert!(roolify::models::groups::find_by_slug(&ctx.db, "blog")
            .await
            .unwrap()
            .is_some());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn deleting_an_empty_project() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let id = shop(&server, &t, &ctx).await;
        let res = server
            .post("/projects/shop/delete")
            .form(&with_token(&t, &[]))
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/projects");
        assert!(projects::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());
        // The default project is where apps land; it cannot be deleted.
        let res = server
            .post("/projects/default/delete")
            .form(&with_token(&t, &[]))
            .await;
        assert_eq!(res.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_app_comes_first_then_its_services() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let id = shop(&server, &t, &ctx).await;
        let form = server.get("/projects/shop/apps/new").await;
        form.assert_status_ok();
        assert!(form.text().contains(&format!("value=\"{id}\" selected")));
        let pid = id.to_string();
        // The App is a name: it holds nothing yet, and the map says so.
        let made = server
            .post("/groups")
            .form(&with_token(
                &t,
                &[("name", "blog"), ("project_id", pid.as_str())],
            ))
            .await;
        made.assert_status_see_other();
        assert_eq!(made.header("location"), "/projects/shop");
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
        let map = server.get("/projects/shop").await.text();
        assert!(map.contains("aria-label=\"blog\""), "{map}");
        assert!(map.contains("No services yet"), "{map}");
        assert!(map.contains("href=\"/projects/shop/services/new?app=blog\">Add service</a>"));
        assert!(!map.contains(">New service</a>"), "none outside an App");
        // A service sent without an App is refused, with the way forward.
        for (path, fields) in [
            (
                "/apps",
                vec![("slug", "web"), ("image", "img"), ("port", "80")],
            ),
            ("/databases", vec![("slug", "db"), ("kind", "postgres")]),
        ] {
            let loose = server.post(path).form(&with_token(&t, &fields)).await;
            assert_eq!(loose.status_code(), 422, "{path}");
            assert!(
                loose.text().contains("belongs to"),
                "{path}: {}",
                loose.text()
            );
        }
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
        // The first service answers on an address unless told otherwise; the
        // ones that join it stay inside.
        let first = server.get("/groups/blog/components/new").await.text();
        assert!(first.contains("value=\"public\" selected"), "{first}");
        server
            .post("/apps")
            .form(&with_token(
                &t,
                &[
                    ("group", "blog"),
                    ("name", "web"),
                    ("image", "img"),
                    ("port", "80"),
                ],
            ))
            .await
            .assert_status_see_other();
        let next = server.get("/groups/blog/components/new").await.text();
        assert!(next.contains("value=\"internal\" selected"), "{next}");
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(app.project_id, id);
        let page = server.get("/projects/shop").await.text();
        assert!(page.contains("href=\"/apps/blog-web\""));
        // The dashboard is the list of projects: it has no list beside the
        // rail, and each card names its Apps with their state.
        let home = server.get("/projects").await.text();
        assert!(!home.contains("class=\"menu\""), "no list on the dashboard");
        let card = home
            .split("class=\"evh-card proj\" href=\"/projects/shop\"")
            .nth(1)
            .expect("the project's card")
            .split("</a>")
            .next()
            .unwrap();
        assert!(card.contains(">blog-web</span>"), "{card}");
        assert!(card.contains("Not deployed"), "{card}");
        assert!(card.contains("1 service"), "{card}");
        // A project with nothing in it says so.
        assert!(home.contains("No services yet"), "{home}");
        // The server's numbers sit beside the cards.
        let side = home
            .split("id=\"server\"")
            .nth(1)
            .expect("the server panel");
        for label in ["Apps up", "Apps down", "Deploys today"] {
            assert!(side.contains(label), "{label}");
        }
        for (name, project, why) in [
            ("other", "999", "Pick a project."),
            ("Other", "1", "Use 2 to 32 lowercase letters"),
            ("blog", "1", "blog is already taken."),
        ] {
            let bad = server
                .post("/groups")
                .form(&with_token(&t, &[("name", name), ("project_id", project)]))
                .await;
            assert_eq!(bad.status_code(), 422, "{name}");
            assert!(bad.text().contains(why), "{name}: {why}");
        }
        // An App goes once its services are gone.
        let full = server
            .post("/groups/blog/delete")
            .form(&with_token(&t, &[]))
            .await;
        assert_eq!(full.status_code(), 422);
        server
            .post("/groups")
            .form(&with_token(&t, &[("name", "empty"), ("project_id", "1")]))
            .await
            .assert_status_see_other();
        let page = server.get("/groups/empty").await.text();
        assert!(page.contains("Delete app</button>") && !page.contains("Deploy all</button>"));
        let gone = server
            .post("/groups/empty/delete")
            .form(&with_token(&t, &[]))
            .await;
        gone.assert_status_see_other();
        assert_eq!(gone.header("location"), "/projects/default");
        assert!(roolify::models::groups::find_by_slug(&ctx.db, "empty")
            .await
            .unwrap()
            .is_none());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn moving_an_app_keeps_its_env_and_deployments() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(app.project_id, 1);
        env_vars::ActiveModel {
            app_id: Set(app.id),
            key: Set("K".into()),
            value_sealed: Set(vec![1]),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("succeeded".into()),
            image: Set("img".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let id = shop(&server, &t, &ctx).await;
        let pid = id.to_string();
        let res = server
            .post("/apps/blog/project")
            .form(&with_token(&t, &[("project_id", pid.as_str())]))
            .await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/blog");
        let app = apps::Entity::find_by_id(app.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(app.project_id, id);
        assert_eq!(env_vars::Entity::find().count(&ctx.db).await.unwrap(), 1);
        assert_eq!(deployments::Entity::find().count(&ctx.db).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_delete_panel_follows_the_default_project_not_its_slug() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/projects/default")
            .form(&with_token(&t, &[("name", "Main"), ("slug", "main")]))
            .await
            .assert_status_see_other();
        server
            .post("/projects")
            .form(&with_token(&t, &[("name", "Other"), ("slug", "default")]))
            .await
            .assert_status_see_other();
        assert!(!server
            .get("/projects/main/settings")
            .await
            .text()
            .contains("Delete project"));
        assert!(server
            .get("/projects/default/settings")
            .await
            .text()
            .contains("Delete project"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_project_is_a_map_of_its_components() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let id = shop(&server, &t, &ctx).await;
        apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            domain: Set(Some("blog.example.com".into())),
            project_id: Set(id),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        // By default the project is a map: one node per component, and a
        // public one says where it answers.
        let map = server.get("/projects/shop").await.text();
        assert!(!map.contains("<table class=\"evh-table\""), "no table");
        let node = map
            .split("class=\"node is-public\" href=\"/apps/blog\"")
            .nth(1)
            .expect("a public node for blog")
            .split("</a>")
            .next()
            .unwrap();
        assert!(node.contains("blog.example.com"), "{node}");
        assert!(node.contains("Not deployed"), "{node}");
        assert!(map.contains("hx-get=\"/projects/shop/tiles\""));
        // The map is the only view: an old link to a list or a grid shows it.
        for old in ["?view=list", "?view=grid"] {
            let page = server.get(&format!("/projects/shop{old}")).await.text();
            assert!(page.contains("class=\"evh-card map\""), "{old}");
            assert!(!page.contains("<table"), "{old}");
        }
        assert!(!map.contains(">List</a>") && !map.contains(">Grid</a>"));
        // The 15 s refresh brings the map again.
        let tick = server.get("/projects/shop/tiles").await.text();
        assert!(tick.contains("class=\"evh-card map\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_project_opens_its_settings_in_the_drawer() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        shop(&server, &t, &ctx).await;
        // The project page is the map alone: no tabs, and Settings opens in
        // the drawer from a button.
        let page = server.get("/projects/shop").await.text();
        assert!(!page.contains("class=\"evh-tabs\""), "tabs on the project");
        assert!(
            page.contains("href=\"/projects/shop/settings\" data-drawer=\"page\">Settings</a>"),
            "{page}"
        );
        assert!(!page.contains("Edit project"));
        // Settings is still a page of its own, for the drawer and a plain link.
        let settings = server.get("/projects/shop/settings").await;
        settings.assert_status_ok();
        let settings = settings.text();
        assert!(!settings.contains("class=\"evh-tabs\""));
        // It opens ready to edit: the fields are there, with no step before.
        assert!(!settings.contains("Edit project") && settings.contains("Delete project"));
        assert!(settings.contains("action=\"/projects/shop\""), "{settings}");
        for field in ["name", "slug", "description"] {
            assert!(settings.contains(&format!("name=\"{field}\"")), "{field}");
        }
        server
            .get("/projects/shop/apps/new")
            .await
            .assert_status_ok();
        // A failed edit shows its form again.
        let bad = server
            .post("/projects/shop")
            .form(&with_token(&t, &[("name", ""), ("slug", "shop")]))
            .await;
        assert!(bad.text().contains("Name is required."));
        assert!(
            bad.text().contains("action=\"/projects/shop\""),
            "the edit form"
        );
        server
            .get("/projects/nope/settings")
            .await
            .assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn down_apps_with_the_same_failure_share_one_alert() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let mut last = 0;
        for (slug, error) in [
            ("api", "address pools are fully subnetted\nmore detail"),
            ("web", "address pools are fully subnetted"),
            ("docs", "port 80 is taken"),
        ] {
            let a = apps::ActiveModel {
                slug: Set(slug.into()),
                image: Set("img".into()),
                port: Set(80),
                ..Default::default()
            }
            .insert_alone(&ctx.db)
            .await
            .unwrap();
            last = deployments::ActiveModel {
                app_id: Set(a.id),
                status: Set("failed".into()),
                image: Set("img".into()),
                step: Set(Some("start".into())),
                error: Set(Some(error.into())),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap()
            .id;
        }
        let page = server.get("/projects").await.text();
        // Two causes, two cards: the shared one names its error once.
        assert_eq!(page.matches("alert--down").count(), 2, "{page}");
        assert!(page.contains("2 Apps are down"), "{page}");
        assert!(page.contains("Same failure at Start"), "{page}");
        assert_eq!(page.matches("address pools are fully subnetted").count(), 1);
        assert!(page.contains("href=\"/apps/api\"") && page.contains("href=\"/apps/web\""));
        assert!(page.contains("docs is down"), "{page}");
        assert!(page.contains("port 80 is taken"));
        // The lone failure opens its own deploy.
        assert!(page.contains(&format!("Open deploy #{last}")), "{page}");
        assert!(page.contains(&format!(
            "href=\"/deployments/{}\">Open the latest deploy",
            last - 1
        )));
    })
    .await;
}

/// App `slug` in `project` with one service of the same name on `server`
/// (`None`: the panel host).
async fn app_with_service(
    ctx: &loco_rs::app::AppContext,
    slug: &str,
    project: i64,
    server: Option<i64>,
) -> apps::Model {
    apps::ActiveModel {
        project_id: Set(project),
        slug: Set(slug.into()),
        image: Set("img:1".into()),
        port: Set(80),
        server_id: Set(server),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap()
}

/// The card of server `name` on the Projects page.
fn server_card(html: &str, name: &str) -> String {
    html.split(&format!("aria-label=\"Server {name}\""))
        .nth(1)
        .unwrap_or_else(|| panic!("no card for {name}: {html}"))
        .split("</article>")
        .next()
        .unwrap()
        .to_string()
}

#[tokio::test]
#[serial]
async fn the_projects_page_shows_each_server_and_what_runs_on_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let shop = shop(&server, &t, &ctx).await;
        let edge = machine(&ctx, "edge", "203.0.113.7", "ok").await;
        let lost = machine(&ctx, "lost", "203.0.113.8", "ok").await;
        machine(&ctx, "broken", "203.0.113.9", "error").await;
        machine(&ctx, "fresh", "203.0.113.10", "unknown").await;
        // One project on two servers; edge holds services of two projects.
        app_with_service(&ctx, "web", shop, Some(edge)).await;
        app_with_service(&ctx, "api", shop, Some(edge)).await;
        app_with_service(&ctx, "jobs", shop, None).await;
        app_with_service(&ctx, "tools", 1, Some(edge)).await;
        alerts::ActiveModel {
            metric: Set("unreachable".into()),
            value: Set(1.0),
            threshold: Set(1.0),
            subject_id: Set(Some(lost)),
            open_sent: Set(true),
            resolve_sent: Set(false),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();

        let html = server.get("/projects").await.text();
        let card = server_card(&html, "edge");
        assert!(card.contains("3 services in 2 projects"), "{card}");
        assert!(card.contains("203.0.113.7") && card.contains("Reachable"));
        assert!(card.contains("href=\"/settings/servers\""), "{card}");
        // An open alert beats the last good check.
        let card = server_card(&html, "lost");
        assert!(card.contains("Out of reach") && !card.contains("Reachable"));
        assert!(card.contains("No services yet"), "{card}");
        assert!(server_card(&html, "broken").contains("Check failed"));
        assert!(server_card(&html, "fresh").contains("Not checked yet"));
        // No sample was taken: the panel's own server says so.
        let here = server_card(&html, "This server");
        assert!(here.contains("1 service in 1 project"), "{here}");
        assert!(here.contains("No readings yet"), "{here}");
        // The project names every server its services run on.
        assert!(
            html.contains("Runs on</span> This server, edge</span>"),
            "{html}"
        );

        // A fresh sample gives its numbers; an old one is not passed off as
        // current.
        let now = chrono::Utc::now().timestamp();
        for (at, says, shows) in [
            (now - 600, "Not reporting", false),
            (now, "Reporting", true),
        ] {
            metrics::ActiveModel {
                at: Set(at),
                app_id: Set(None),
                cpu: Set(42.0),
                mem: Set(1 << 30),
                mem_pct: Set(50.0),
                disk_pct: Set(Some(61.0)),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
            let tick = server.get("/tiles").await.text();
            let here = server_card(&tick, "This server");
            assert!(here.contains(says), "{here}");
            assert_eq!(here.contains("42.0 %"), shows, "{here}");
            assert_eq!(here.contains("61 %"), shows, "{here}");
        }

        // On the map every service names its server, and an App over two says so.
        let web = apps::Model::find_by_slug(&ctx.db, "web")
            .await
            .unwrap()
            .unwrap();
        apps::ActiveModel {
            project_id: Set(shop),
            slug: Set("web-db".into()),
            name: Set(Some("db".into())),
            image: Set("img:1".into()),
            port: Set(80),
            group_id: Set(web.group_id),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let map = server.get("/projects/shop").await.text();
        for (app, on) in [
            ("web", "edge"),
            ("web", "This server"),
            ("jobs", "This server"),
        ] {
            let frame = map
                .split(&format!("aria-label=\"{app}\""))
                .nth(1)
                .unwrap()
                .split("</section>")
                .next()
                .unwrap();
            assert!(
                frame.contains(&format!("Runs on</span> {on}</span>")),
                "{app}: {frame}"
            );
            assert_eq!(frame.contains("2 services on 2 servers"), app == "web");
        }
    })
    .await;
}
