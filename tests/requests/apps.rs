use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, deployments, env_vars},
    secrets::SecretKey,
    settings::Settings,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, PaginatorTrait};
use serial_test::serial;

use super::support::{app, config};

/// Signed in as an admin, with an empty App named blog to add services to.
async fn signed_in(server: &mut axum_test::TestServer, ctx: &loco_rs::app::AppContext) -> String {
    let t = super::support::signed_in(server, ctx).await;
    app(ctx, "blog").await;
    t
}

fn form<'a>(token: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", token)];
    f.extend_from_slice(fields);
    f
}

const BLOG: [(&str, &str); 4] = [
    ("group", "blog"),
    ("name", "web"),
    ("image", "traefik/whoami:v1.11.0"),
    ("port", "80"),
];

#[tokio::test]
#[serial]
async fn creates_an_app_and_redirects() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let res = server.post("/apps").form(&form(&t, &BLOG)).await;
        res.assert_status_see_other();
        assert_eq!(res.header("location"), "/apps/blog-web");
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            (app.slug.as_str(), app.image.as_str(), app.port),
            ("blog-web", "traefik/whoami:v1.11.0", 80)
        );
        let index = server.get("/apps").await;
        index.assert_status_ok();
        assert!(index.text().contains("/apps/blog-web"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn invalid_input_rerenders_with_422() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        for (fields, msg) in [
            (
                [
                    ("group", "blog"),
                    ("name", "Web"),
                    ("image", "img"),
                    ("port", "80"),
                ],
                "Use lowercase letters, digits, - or _.",
            ),
            (
                [
                    ("group", "blog"),
                    ("name", "web"),
                    ("image", "img"),
                    ("port", "0"),
                ],
                "Port must be between 1 and 65535.",
            ),
            (
                [
                    ("group", "blog"),
                    ("name", "web"),
                    ("image", "bad image"),
                    ("port", "80"),
                ],
                "Image must not contain spaces.",
            ),
        ] {
            let res = server.post("/apps").form(&form(&t, &fields)).await;
            assert_eq!(res.status_code(), 422, "{fields:?}");
            assert!(res.text().contains(msg), "{msg}");
        }
        assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn slug_already_taken_is_refused() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let res = server.post("/apps").form(&form(&t, &BLOG)).await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("web is already used in this App."));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn domain_taken_by_another_app_or_the_panel_is_refused() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let mut settings = ctx.shared_store.get::<Settings>().unwrap();
        settings.panel_domain = Some("panel.example.com".into());
        ctx.shared_store.insert(settings);
        let t = signed_in(&mut server, &ctx).await;
        let a = [
            ("name", "web"),
            ("image", "img"),
            ("port", "80"),
            ("domain", "x.example.com"),
        ];
        let a = [a[0], a[1], a[2], a[3]];
        server
            .post("/apps")
            .form(&form(
                &t,
                &[("group", "blog"), ("name", "aa"), a[1], a[2], a[3]],
            ))
            .await
            .assert_status_see_other();
        let res = server
            .post("/apps")
            .form(&form(
                &t,
                &[("group", "blog"), ("name", "bb"), a[1], a[2], a[3]],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res
            .text()
            .contains("x.example.com is already used by blog-aa."));
        let res = server
            .post("/apps")
            .form(&form(
                &t,
                &[
                    ("group", "blog"),
                    ("name", "bb"),
                    a[1],
                    a[2],
                    ("domain", "panel.example.com"),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        // the apostrophe comes back HTML-escaped
        assert!(res.text().contains("panel.example.com is the panel&#"));
    })
    .await;
}

/// The variables of the only app, opened, by key.
async fn variables(ctx: &loco_rs::app::AppContext) -> Vec<(String, String)> {
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let mut rows: Vec<_> = env_vars::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.key.clone(), key.open(&r.value_sealed).unwrap()))
        .collect();
    rows.sort();
    rows
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

#[tokio::test]
#[serial]
async fn variables_are_edited_as_text_and_saved_values_never_shown() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let save = |known: &'static str, text: &'static str| {
            server
                .post("/apps/blog-web/env")
                .add_header("HX-Request", "true")
                .form(&form(&t, &[("known", known), ("text", text)]))
        };
        let res = save("", "API_TOKEN=s3cr3t-value\r\nDEBUG=1\r\nOLD=x\r\n").await;
        res.assert_status_ok();
        let html = res.text();
        assert!(
            html.contains("API_TOKEN=••••••\nDEBUG=••••••\nOLD=••••••"),
            "{html}"
        );
        let page = server.get("/apps/blog-web/environment").await.text();
        for html in [&html, &page] {
            assert!(html.contains("API_TOKEN=••••••"), "{html}");
            assert!(!html.contains("s3cr3t-value"));
        }
        // Dots keep a value, a new value replaces one, a missing line removes.
        let res = save(
            "API_TOKEN\r\nDEBUG\r\nOLD",
            "API_TOKEN=••••••\nDEBUG=0\nNEW=y",
        )
        .await;
        res.assert_status_ok();
        assert!(
            res.text().contains("Saved DEBUG, NEW. Removed OLD."),
            "{}",
            res.text()
        );
        assert_eq!(
            variables(&ctx).await,
            pairs(&[("API_TOKEN", "s3cr3t-value"), ("DEBUG", "0"), ("NEW", "y")])
        );
        // NEW was added after this editor was opened: it stays.
        save("API_TOKEN\nDEBUG", "DEBUG=••••••")
            .await
            .assert_status_ok();
        assert_eq!(
            variables(&ctx).await,
            pairs(&[("DEBUG", "0"), ("NEW", "y")])
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn variables_are_also_edited_one_by_one_in_the_list() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let send = |fields: Vec<(&'static str, &'static str)>| {
            server
                .post("/apps/blog-web/env")
                .add_header("HX-Request", "true")
                .form(&form(&t, &fields))
        };
        let list_open = r#"value="list" checked"#;
        let editor_open = r#"value="text" checked"#;
        let page = server.get("/apps/blog-web/environment").await.text();
        assert!(page.contains(list_open) && !page.contains(editor_open));

        send(vec![("key", " API_TOKEN "), ("value", "s3cr3t-value")])
            .await
            .assert_status_ok();
        let res = send(vec![("key", "PEM"), ("value", "one\r\ntwo")]).await;
        res.assert_status_ok();
        let html = res.text();
        assert!(html.contains("Saved PEM."), "{html}");
        assert!(html.contains(list_open) && html.contains("updated 20"));
        assert!(!html.contains("s3cr3t-value"));
        assert_eq!(
            variables(&ctx).await,
            pairs(&[("API_TOKEN", "s3cr3t-value"), ("PEM", "one\ntwo")])
        );

        // Refused: nothing is saved, the name stays and so does the list.
        let res = send(vec![("key", "bad-key"), ("value", "v")]).await;
        assert_eq!(res.status_code(), 422);
        let html = res.text();
        assert!(html.contains(r#"value="bad-key""#) && html.contains(list_open));
        assert!(html.contains("API_TOKEN=••••••\nPEM=••••••"), "{html}");

        // Removing one leaves the others; one already gone changes nothing.
        let res = send(vec![("remove", "PEM")]).await;
        assert!(res.text().contains("Removed PEM."), "{}", res.text());
        let res = send(vec![("remove", "PEM")]).await;
        assert!(res.text().contains("Nothing changed."), "{}", res.text());
        assert_eq!(
            variables(&ctx).await,
            pairs(&[("API_TOKEN", "s3cr3t-value")])
        );

        // Saving the text comes back to the text.
        let html = send(vec![("text", "A=1")]).await.text();
        assert!(html.contains(editor_open) && !html.contains(list_open));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_bad_line_saves_nothing_and_keeps_the_text() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let res = server
            .post("/apps/blog-web/env")
            .form(&form(&t, &[("text", "GOOD=1\napi-token=v")]))
            .await;
        assert_eq!(res.status_code(), 422);
        let html = res.text();
        assert!(html.contains("Line 2"), "{html}");
        assert!(html.contains("GOOD=1\napi-token=v"), "{html}");
        assert_eq!(env_vars::Entity::find().count(&ctx.db).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn show_lists_the_default_address() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let page = server.get("/apps/blog-web").await;
        page.assert_status_ok();
        assert!(page.text().contains("http://blog-web.203-0-113-7.sslip.io"));
        server.get("/apps/nope").await.assert_status_not_found();
    })
    .await;
}

#[tokio::test]
#[serial]
async fn htmx_create_navigates_with_hx_redirect() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let res = server
            .post("/apps")
            .add_header("HX-Request", "true")
            .form(&form(&t, &BLOG))
            .await;
        res.assert_status_ok();
        assert_eq!(res.header("hx-redirect"), "/apps/blog-web");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn volumes_are_added_and_removed_on_settings() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let bad = server
            .post("/apps/blog-web/volumes")
            .form(&form(&t, &[("name", "data"), ("mount_path", "data")]))
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("Use an absolute path like /data."));
        server
            .post("/apps/blog-web/volumes")
            .form(&form(
                &t,
                &[("name", "data"), ("mount_path", "/var/lib/data")],
            ))
            .await
            .assert_status_see_other();
        let dup = server
            .post("/apps/blog-web/volumes")
            .form(&form(&t, &[("name", "data"), ("mount_path", "/other")]))
            .await;
        assert!(dup.text().contains("data is already a volume of blog-web."));
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(page.contains("roolify-blog-web_data") && page.contains("/var/lib/data"));
        let twice = server
            .post("/apps/blog-web/volumes")
            .form(&form(
                &t,
                &[("name", "logs"), ("mount_path", "/var/lib/data")],
            ))
            .await;
        assert!(twice.text().contains("/var/lib/data is already mounted."));
        server
            .post("/apps/blog-web/volumes/data/delete")
            .form(&form(&t, &[]))
            .await
            .assert_status_see_other();
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(!page.contains("/var/lib/data"));
    })
    .await;
}

#[test]
fn volume_names_never_collide_across_apps() {
    use roolify::models::app_volumes::docker_name;
    assert_ne!(docker_name("web", "db-data"), docker_name("web-db", "data"));
}

#[tokio::test]
#[serial]
async fn the_git_source_warns_on_a_server_too_small_to_build() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal: 469000 kB\nMemAvailable: 200000 kB\n",
        )
        .unwrap();
        let mut s = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap();
        s.proc_root = dir.path().into();
        ctx.shared_store.insert(s.clone());
        let page = server
            .get("/groups/blog/components/new?source=git")
            .await
            .text();
        assert!(
            page.contains("at least 1 GB of memory and 25 GB of disk"),
            "{page}"
        );

        std::fs::write(
            dir.path().join("meminfo"),
            "MemTotal: 4000000 kB\nMemAvailable: 2000000 kB\n",
        )
        .unwrap();
        let big_disk =
            roolify::metrics::host_capacity(&s).map_or(0, |c| c.1) >= 20 * 1024 * 1024 * 1024;
        let page = server
            .get("/groups/blog/components/new?source=git")
            .await
            .text();
        assert_eq!(page.contains("at least 1 GB of memory"), !big_disk);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_saves_advanced() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let mut fields = BLOG.to_vec();
        fields.push(("advanced", "init: true\r\nshm_size: 256m"));
        server
            .post("/apps/blog-web/settings")
            .form(&form(&t, &fields))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(app.advanced.as_deref(), Some("init: true\nshm_size: 256m"));
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(page.contains("name=\"advanced\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_refuses_privileged() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let mut fields = BLOG.to_vec();
        fields.push(("advanced", "privileged: true"));
        let res = server
            .post("/apps/blog-web/settings")
            .form(&form(&t, &fields))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("Runs privileged."));
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(app.advanced, None);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_internal_component_needs_no_port() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let fields = [
            ("group", "blog"),
            ("name", "db"),
            ("image", "postgres:17-alpine"),
            ("role", "internal"),
            ("port", ""),
        ];
        server
            .post("/apps")
            .form(&form(&t, &fields))
            .await
            .assert_status_see_other();
        // Its Settings show no port, and save as they are.
        let page = server.get("/apps/blog-db/settings").await.text();
        assert!(page.contains("name=\"port\" value=\"\""), "{page}");
        server
            .post("/apps/blog-db/settings")
            .form(&form(
                &t,
                &[
                    ("image", "postgres:16-alpine"),
                    ("role", "internal"),
                    ("port", ""),
                ],
            ))
            .await
            .assert_status_see_other();
        let web = [
            ("group", "blog"),
            ("name", "web"),
            ("image", "nginx:1"),
            ("role", "public"),
            ("port", ""),
        ];
        let res = server.post("/apps").form(&form(&t, &web)).await;
        assert_eq!(res.status_code(), 422);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_edits_a_component_file() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        use roolify::models::_entities::component_files;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        let file = component_files::ActiveModel {
            app_id: Set(app.id),
            path: Set("/etc/app.conf".into()),
            content: Set("a = 1\n".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(page.contains("/etc/app.conf"));
        assert!(page.contains(&format!(
            "href=\"/apps/blog-web/files/{}\" data-drawer",
            file.id
        )));
        let file_page = server
            .get(&format!("/apps/blog-web/files/{}", file.id))
            .await
            .text();
        assert!(file_page.contains("a = 1"));
        server
            .post(&format!("/apps/blog-web/files/{}", file.id))
            .form(&form(&t, &[("content", "a = 2\r\n")]))
            .await
            .assert_status_see_other();
        let saved = component_files::Entity::find_by_id(file.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.content, "a = 2\n");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn settings_saves_resource_limits_and_says_they_win_over_advanced() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/apps")
            .form(&form(&t, &BLOG))
            .await
            .assert_status_see_other();
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(page.contains("name=\"cpu_limit\"") && page.contains("name=\"mem_limit\""));
        assert!(page.contains("Wins over cpus and mem_limit in Advanced"));

        let mut bad = BLOG.to_vec();
        bad.extend([("cpu_limit", "half"), ("mem_limit", "lots")]);
        let res = server
            .post("/apps/blog-web/settings")
            .form(&form(&t, &bad))
            .await;
        assert_eq!(res.status_code(), 422);
        let text = res.text();
        assert!(text.contains("CPU is a number of cores"), "{text}");
        assert!(text.contains("Memory is a size"), "{text}");
        for huge in ["inf", "1e300g"] {
            let mut bad = BLOG.to_vec();
            bad.push(("mem_limit", huge));
            let res = server
                .post("/apps/blog-web/settings")
                .form(&form(&t, &bad))
                .await;
            assert_eq!(res.status_code(), 422, "{huge} was accepted");
        }

        let mut fields = BLOG.to_vec();
        fields.extend([("cpu_limit", "0.5"), ("mem_limit", "512m")]);
        server
            .post("/apps/blog-web/settings")
            .form(&form(&t, &fields))
            .await
            .assert_status_see_other();
        let app = apps::Entity::find().one(&ctx.db).await.unwrap().unwrap();
        assert_eq!(
            (app.cpu_limit.as_deref(), app.mem_limit.as_deref()),
            (Some("0.5"), Some("512m"))
        );
        let page = server.get("/apps/blog-web/settings").await.text();
        assert!(page.contains("value=\"512m\""));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_skipped_deploy_is_not_painted_as_running() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        super::support::signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img:1".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let d = deployments::ActiveModel {
            app_id: Set(app.id),
            status: Set("skipped".into()),
            source: Set("git".into()),
            image: Set("img:1".into()),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let page = server.get("/apps/blog").await.text();
        assert!(page.contains("Last deploy"), "{page}");
        assert!(!page.contains(" is-run"), "{page}");
        let mut d: deployments::ActiveModel = d.into();
        d.status = Set("building".into());
        d.update(&ctx.db).await.unwrap();
        assert!(server.get("/apps/blog").await.text().contains(" is-run"));
    })
    .await;
}
