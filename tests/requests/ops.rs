//! Metrics, alerts and notification channels as the admin sees them.
use super::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::{apps, metrics},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

use super::support::{config, signed_in};

async fn sample(ctx: &loco_rs::app::AppContext, app_id: Option<i64>, cpu: f64) {
    metrics::ActiveModel {
        at: Set(chrono::Utc::now().timestamp() - 30),
        app_id: Set(app_id),
        cpu: Set(cpu),
        mem: Set(48 * 1024 * 1024),
        mem_pct: Set(9.4),
        disk_pct: Set(app_id.is_none().then_some(63.0)),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn overviews_say_no_data_before_the_first_sample() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        let home = server.get("/projects").await.text();
        assert!(home.contains("No data yet"), "{home}");
        let app = server.get("/apps/blog").await.text();
        assert!(app.contains("No data yet"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn overviews_show_the_latest_sample() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        sample(&ctx, None, 12.34).await;
        sample(&ctx, Some(app.id), 3.0).await;
        let home = server.get("/projects").await.text();
        assert!(home.contains("12.3<small>%</small>"), "{home}");
        assert!(home.contains("63<small>%</small>"));
        assert!(home.contains("<path d=\"M"));
        let page = server.get("/apps/blog").await.text();
        assert!(page.contains("3.0<small>%</small>"));
        assert!(page.contains("48<small>MiB</small>"));
        assert!(page.contains("9 % of"), "{page}");
        // The sidebar links to Settings > Disk; the App's page has no disk tile.
        let main = &page[page.find("<main").unwrap()..];
        assert!(!main.contains("Disk"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn open_alerts_show_on_the_overview_and_the_app() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        for (app_id, metric) in [(None, "disk"), (Some(app.id), "mem")] {
            roolify::models::_entities::alerts::ActiveModel {
                app_id: Set(app_id),
                metric: Set(metric.into()),
                value: Set(91.6),
                threshold: Set(85.0),
                open_sent: Set(true),
                resolve_sent: Set(false),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await
            .unwrap();
        }
        let home = server.get("/projects").await.text();
        assert!(
            home.contains("Server: Disk at 92 % for 5 minutes or more"),
            "{home}"
        );
        assert!(home.contains("blog: Memory at 92 %"));
        let page = server.get("/apps/blog").await.text();
        assert!(page.contains("blog: Memory at 92 %"));
        assert!(!page.contains("Server: Disk"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn saves_alert_thresholds() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        // The thresholds open in the drawer, and the form works as a page.
        let list = server.get("/settings/alerts").await.text();
        assert!(list.contains("href=\"/settings/alerts/thresholds\" data-drawer"));
        let page = server.get("/settings/alerts/thresholds").await;
        page.assert_status_ok();
        assert!(
            page.text()
                .contains("name=\"cpu_threshold\" min=\"1\" max=\"100\" step=\"1\" value=\"90\""),
            "{}",
            page.text()
        );
        server
            .post("/settings/alerts")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("cpu_threshold", "75"),
                ("cpu_enabled", "on"),
                ("mem_threshold", "80"),
                ("disk_threshold", "85"),
                ("disk_enabled", "on"),
            ])
            .await
            .assert_status_see_other();
        let rules = roolify::alerts::rules(&ctx.db).await.unwrap();
        let got: Vec<(String, f64, bool)> = rules
            .into_iter()
            .map(|r| (r.metric, r.threshold, r.enabled))
            .collect();
        assert_eq!(
            got,
            vec![
                ("cpu".into(), 75.0, true),
                ("mem".into(), 80.0, false),
                ("disk".into(), 85.0, true)
            ]
        );
        let bad = server
            .post("/settings/alerts")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("cpu_threshold", "0"),
                ("mem_threshold", "80"),
                ("disk_threshold", "85"),
            ])
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("from 1 to 100"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn channels_are_added_tested_and_deleted_without_showing_secrets() {
    use roolify::notify::Notifier;
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let fake = super::fakes::fake_notifier::FakeNotifier::default();
        ctx.shared_store
            .insert::<std::sync::Arc<dyn Notifier>>(std::sync::Arc::new(fake.clone()));
        let t = signed_in(&mut server, &ctx).await;
        let token = "123456:SECRET-token_value";
        server
            .post("/settings/channels")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("kind", "telegram"),
                ("name", "Ops chat"),
                ("token", token),
                ("chat_id", "-100"),
                ("url", ""),
            ])
            .await
            .assert_status_see_other();
        let page = server.get("/settings/alerts").await.text();
        assert!(page.contains("Ops chat"));
        assert!(!page.contains(token));

        let bad = server
            .post("/settings/channels")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("kind", "slack"),
                ("name", "Slack"),
                ("url", "http://hooks.slack.com/x"),
            ])
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("must start with https://"));

        let c = roolify::notify::list(&ctx.db).await.unwrap().remove(0);
        let sent = server
            .post(&format!("/settings/channels/{}/test", c.id))
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert!(sent.text().contains("Sent a test message to Ops chat."));
        assert_eq!(fake.sent(), vec![("telegram".into(), "test".into())]);

        server
            .post(&format!("/settings/channels/{}/delete", c.id))
            .form(&[("authenticity_token", t.as_str())])
            .await
            .assert_status_see_other();
        assert!(roolify::notify::list(&ctx.db).await.unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
#[serial]
async fn push_and_teams_channels_are_added_without_showing_secrets() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        assert!(server
            .get("/settings/alerts")
            .await
            .text()
            .contains("href=\"/settings/channels/new\" data-drawer"));
        let page = server.get("/settings/channels/new").await.text();
        for kind in ["teams", "pushover", "ntfy", "gotify"] {
            assert!(
                page.contains(&format!("<option value=\"{kind}\">")),
                "{kind}"
            );
        }
        let teams_url = "https://x.webhook.office.com/webhookb2/SECRET-PATH";
        let gotify_token = "GOTIFY-SECRET-TOKEN";
        for form in [
            vec![("kind", "teams"), ("name", "Teams ops"), ("url", teams_url)],
            vec![
                ("kind", "gotify"),
                ("name", "Home Gotify"),
                ("server", "http://gotify.lan"),
                ("app_token", gotify_token),
            ],
            vec![
                ("kind", "ntfy"),
                ("name", "Phone"),
                ("topic", "roolify-ops"),
            ],
        ] {
            let mut form = form;
            form.push(("authenticity_token", t.as_str()));
            server
                .post("/settings/channels")
                .form(&form)
                .await
                .assert_status_see_other();
        }
        let page = server.get("/settings/alerts").await.text();
        for shown in ["Teams ops", "Home Gotify", "Phone"] {
            assert!(page.contains(shown), "{shown}");
        }
        for hidden in [teams_url, "SECRET", "gotify.lan", "roolify-ops"] {
            assert!(!page.contains(hidden), "{hidden}");
        }
        let kinds: Vec<_> = roolify::notify::list(&ctx.db)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.kind)
            .collect();
        assert_eq!(kinds, ["teams", "gotify", "ntfy"]);

        let bad = server
            .post("/settings/channels")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("kind", "pushover"),
                ("name", "Pushover"),
                ("app_token", "short"),
                ("user_key", "short"),
            ])
            .await;
        assert_eq!(bad.status_code(), 422);
        assert!(bad.text().contains("30 letters and digits"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_update_page_reports_a_newer_release_and_refuses_outside_systemd() {
    use axum::{routing::get, Router};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let arch = roolify::update::arch();
    let assets = serde_json::json!([
        {"name": format!("roolify-{arch}-linux.tar.gz"), "browser_download_url": format!("{base}/t")},
        {"name": format!("roolify-{arch}-linux.tar.gz.minisig"), "browser_download_url": format!("{base}/s")},
    ]);
    let json = serde_json::json!([
        {"tag_name": "v99.0.0-rc.1", "prerelease": true, "body": "* edge only", "assets": assets},
        {"tag_name": "v9.9.9", "name": "Roolify v9.9.9", "body": "* feat: <b>channels</b>",
         "html_url": "https://example.test/v9.9.9", "published_at": "2026-12-01T10:00:00Z", "assets": assets},
    ]);
    let router = Router::new().route("/releases", get(move || async move { axum::Json(json) }));
    tokio::spawn(async move { axum::serve(l, router).await });

    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        let mut s = ctx
            .shared_store
            .get::<roolify::settings::Settings>()
            .unwrap();
        s.releases_api = format!("{base}/releases");
        ctx.shared_store.insert(s);
        let page = server.get("/settings/update").await;
        page.assert_status_ok();
        let text = page.text();
        // Stable by default: the pre-release stays hidden.
        assert!(text.contains("v9.9.9 is available"), "{text}");
        assert!(!text.contains("v99.0.0-rc.1"), "{text}");
        assert!(
            text.contains("Automatic updates</span><span class=\"name\">Off"),
            "{text}"
        );
        // What changed, escaped.
        assert!(
            text.contains("* feat: &lt;b&gt;channels&lt;/b&gt;"),
            "{text}"
        );
        assert!(text.contains("https://example.test/v9.9.9"));
        // The pre-flight lists its checks; outside systemd one fails and the
        // button stays off.
        assert!(text.contains("Pre-flight checks"));
        assert!(text.contains("Self-update needs the systemd service"));
        assert!(text.contains("The update waits until every check passes."));
        let refused = server
            .post("/settings/update")
            .form(&[("authenticity_token", t.as_str())])
            .await;
        assert_eq!(refused.status_code(), 422);
        assert!(refused.text().contains("systemd service"));

        // Edge and automatic updates, from the drawer form.
        let form = server.get("/settings/update/policy").await;
        form.assert_status_ok();
        assert!(form.text().contains("value=\"stable\" checked"));
        let bad = server
            .post("/settings/update/policy")
            .form(&[("authenticity_token", t.as_str()), ("channel", "nightly")])
            .await;
        assert_eq!(bad.status_code(), 422);
        let saved = server
            .post("/settings/update/policy")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("channel", "edge"),
                ("auto", "on"),
            ])
            .await;
        assert_eq!(saved.status_code(), 303, "{}", saved.text());
        let text = server.get("/settings/update").await.text();
        assert!(text.contains("v99.0.0-rc.1 is available"), "{text}");
        assert!(text.contains("* edge only"));
        assert!(text.contains("pre-release"));
        assert!(
            text.contains("Automatic updates</span><span class=\"name\">On"),
            "{text}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_overview_shows_the_limits_next_to_the_charts() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let app = apps::ActiveModel {
            slug: Set("blog".into()),
            image: Set("img".into()),
            port: Set(80),
            cpu_limit: Set(Some("0.5".into())),
            mem_limit: Set(Some("256m".into())),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        sample(&ctx, Some(app.id), 3.0).await;
        let page = server.get("/apps/blog").await.text();
        assert!(page.contains("limit 256 MiB"), "{page}");
        assert!(page.contains("limit 0.5 CPU"), "{page}");
    })
    .await;
}
