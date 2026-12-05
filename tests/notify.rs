//! Notification payloads and delivery to the configured channels.
mod support;

use std::{sync::Arc, time::Duration};

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::_entities::notify_channels,
    notify::{self, ChannelConfig, Event, Message, Notifier, Tls},
    secrets::SecretKey,
};
use sea_orm::EntityTrait;
use serde_json::json;
use serial_test::serial;
use support::fake_notifier::FakeNotifier;

fn msg(event: Event) -> Message {
    Message {
        event,
        title: "Deploy #4 of blog failed".into(),
        text: "health check failed".into(),
        url: Some("https://panel.example.com/deployments/4".into()),
    }
}

#[test]
fn http_kinds_build_their_own_payloads() {
    let m = msg(Event::DeployFailed);
    let line =
        "Deploy #4 of blog failed\nhealth check failed\nhttps://panel.example.com/deployments/4";
    let hook = ChannelConfig::Webhook {
        url: "https://ops.example.com/in".into(),
    };
    assert_eq!(
        notify::http_request(&hook, &m),
        Some((
            "https://ops.example.com/in".into(),
            json!({"event": "deploy.failed", "title": "Deploy #4 of blog failed", "text": "health check failed", "url": "https://panel.example.com/deployments/4"})
        ))
    );
    let slack = ChannelConfig::Slack {
        url: "https://hooks.slack.com/services/x".into(),
    };
    assert_eq!(
        notify::http_request(&slack, &m).unwrap().1,
        json!({"text": line})
    );
    let discord = ChannelConfig::Discord {
        url: "https://discord.com/api/webhooks/x".into(),
    };
    assert_eq!(
        notify::http_request(&discord, &m).unwrap().1,
        json!({"content": line})
    );
    let tg = ChannelConfig::Telegram {
        token: "123:abc".into(),
        chat_id: "-100".into(),
    };
    assert_eq!(
        notify::http_request(&tg, &m),
        Some((
            "https://api.telegram.org/bot123:abc/sendMessage".into(),
            json!({"chat_id": "-100", "text": line, "disable_web_page_preview": true})
        ))
    );
    let email = ChannelConfig::Email {
        host: "smtp.example.com".into(),
        port: 587,
        tls: Tls::Starttls,
        username: String::new(),
        password: String::new(),
        from: "roolify@example.com".into(),
        to: "ops@example.com".into(),
    };
    assert_eq!(notify::http_request(&email, &m), None);
}

#[test]
fn discord_messages_stay_under_its_limit() {
    let mut m = msg(Event::DeployFailed);
    m.text = "x".repeat(5000);
    let discord = ChannelConfig::Discord {
        url: "https://discord.com/api/webhooks/x".into(),
    };
    let body = notify::http_request(&discord, &m).unwrap().1;
    assert!(body["content"].as_str().unwrap().chars().count() <= 2000);
}

struct World {
    ctx: loco_rs::app::AppContext,
    key: SecretKey,
    notifier: FakeNotifier,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let notifier = FakeNotifier::default();
    ctx.shared_store
        .insert::<Arc<dyn Notifier>>(Arc::new(notifier.clone()));
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    World { ctx, key, notifier }
}

fn hook(url: &str) -> ChannelConfig {
    ChannelConfig::Webhook { url: url.into() }
}

#[tokio::test]
#[serial]
async fn successes_go_only_to_channels_that_ask_for_them() {
    let w = world().await;
    notify::create(
        &w.ctx.db,
        &w.key,
        "all",
        &hook("https://a.example.com"),
        true,
    )
    .await
    .unwrap();
    notify::create(
        &w.ctx.db,
        &w.key,
        "failures",
        &ChannelConfig::Slack {
            url: "https://hooks.slack.com/x".into(),
        },
        false,
    )
    .await
    .unwrap();
    let n: Arc<dyn Notifier> = Arc::new(w.notifier.clone());
    notify::send(&w.ctx.db, &w.key, n.as_ref(), &msg(Event::DeploySucceeded))
        .await
        .unwrap();
    assert_eq!(
        w.notifier.sent(),
        vec![("webhook".into(), "deploy.succeeded".into())]
    );
    notify::send(&w.ctx.db, &w.key, n.as_ref(), &msg(Event::DeployFailed))
        .await
        .unwrap();
    assert_eq!(w.notifier.sent().len(), 3);
    let rows = notify_channels::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap();
    assert!(rows
        .iter()
        .all(|r| r.last_sent_at.is_some() && r.last_error.is_none()));
}

#[tokio::test]
#[serial]
async fn a_slow_or_broken_channel_is_recorded_not_raised() {
    let w = world().await;
    notify::create(
        &w.ctx.db,
        &w.key,
        "slow",
        &hook("https://a.example.com"),
        false,
    )
    .await
    .unwrap();
    w.notifier.slow(Duration::from_secs(5));
    let started = std::time::Instant::now();
    notify::send_within(
        &w.ctx.db,
        &w.key,
        &w.notifier,
        &msg(Event::DeployFailed),
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    let row = notify_channels::Entity::find()
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_error.as_deref(), Some("timed out"));

    let w2 = FakeNotifier::default();
    w2.fail("HTTP 500");
    notify::send(&w.ctx.db, &w.key, &w2, &msg(Event::DeployFailed))
        .await
        .unwrap();
    let row = notify_channels::Entity::find()
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.last_error.as_deref(), Some("HTTP 500"));
}

#[test]
fn push_services_build_their_own_payloads() {
    let m = msg(Event::DeployFailed);
    let pushover = ChannelConfig::Pushover {
        token: "a".repeat(30),
        user: "u".repeat(30),
    };
    assert_eq!(
        notify::http_request(&pushover, &m),
        Some((
            "https://api.pushover.net/1/messages.json".into(),
            json!({"token": "a".repeat(30), "user": "u".repeat(30), "title": "Deploy #4 of blog failed", "message": "health check failed", "url": "https://panel.example.com/deployments/4"})
        ))
    );
    assert_eq!(notify::auth_header(&pushover), None);

    let ntfy = ChannelConfig::Ntfy {
        server: "https://ntfy.example.com/".into(),
        topic: "ops".into(),
        token: "tk_secret".into(),
    };
    assert_eq!(
        notify::http_request(&ntfy, &m),
        Some((
            "https://ntfy.example.com/".into(),
            json!({"topic": "ops", "title": "Deploy #4 of blog failed", "message": "health check failed", "click": "https://panel.example.com/deployments/4"})
        ))
    );
    assert_eq!(
        notify::auth_header(&ntfy),
        Some(("authorization", "Bearer tk_secret".into()))
    );
    let open = ChannelConfig::Ntfy {
        server: "https://ntfy.sh/".into(),
        topic: "ops".into(),
        token: String::new(),
    };
    assert_eq!(notify::auth_header(&open), None);

    let gotify = ChannelConfig::Gotify {
        server: "http://gotify.lan/sub/".into(),
        token: "AbCdEf".into(),
    };
    let (url, body) = notify::http_request(&gotify, &m).unwrap();
    assert_eq!(url, "http://gotify.lan/sub/message");
    assert!(!url.contains("AbCdEf"), "the token stays out of the URL");
    assert_eq!(
        body,
        json!({"title": "Deploy #4 of blog failed", "message": "health check failed\nhttps://panel.example.com/deployments/4", "priority": 5})
    );
    assert_eq!(
        notify::auth_header(&gotify),
        Some(("authorization", "Bearer AbCdEf".into()))
    );
}

#[test]
fn teams_gets_an_adaptive_card() {
    let m = msg(Event::AlertOpened);
    let teams = ChannelConfig::Teams {
        url: "https://prod.westus.logic.azure.com/workflows/x".into(),
    };
    let (url, body) = notify::http_request(&teams, &m).unwrap();
    assert_eq!(url, "https://prod.westus.logic.azure.com/workflows/x");
    let att = &body["attachments"][0];
    assert_eq!(body["type"], "message");
    assert_eq!(
        att["contentType"],
        "application/vnd.microsoft.card.adaptive"
    );
    let card = &att["content"];
    assert_eq!(card["type"], "AdaptiveCard");
    assert_eq!(card["body"][0]["text"], "Deploy #4 of blog failed");
    assert_eq!(card["body"][1]["text"], "health check failed");
    assert_eq!(card["actions"][0]["type"], "Action.OpenUrl");
    assert_eq!(
        card["actions"][0]["url"],
        "https://panel.example.com/deployments/4"
    );

    let mut bare = m;
    bare.url = None;
    let body = notify::http_request(&teams, &bare).unwrap().1;
    assert_eq!(body["attachments"][0]["content"]["actions"], json!([]));
}

#[test]
fn pushover_without_a_panel_link_sends_no_url() {
    let mut m = msg(Event::DeployFailed);
    m.url = None;
    m.text = "x".repeat(2000);
    let pushover = ChannelConfig::Pushover {
        token: "a".repeat(30),
        user: "u".repeat(30),
    };
    let body = notify::http_request(&pushover, &m).unwrap().1;
    assert!(body.get("url").is_none());
    assert!(body["message"].as_str().unwrap().chars().count() <= 1024);
}

fn form(kind: &str, fields: &[(&str, &str)]) -> notify::ChannelForm {
    let mut f = notify::ChannelForm {
        kind: kind.into(),
        name: "Phone".into(),
        ..Default::default()
    };
    for (k, v) in fields {
        let slot = match *k {
            "url" => &mut f.url,
            "server" => &mut f.server,
            "topic" => &mut f.topic,
            "app_token" => &mut f.app_token,
            "user_key" => &mut f.user_key,
            "access_token" => &mut f.access_token,
            other => panic!("unknown field {other}"),
        };
        *slot = (*v).into();
    }
    f
}

#[test]
fn the_form_checks_each_new_kind() {
    let key = "a1".repeat(15);
    let user = "u2".repeat(15);
    let ok = form("pushover", &[("app_token", &key), ("user_key", &user)])
        .parse()
        .unwrap();
    assert_eq!(
        ok,
        (
            "Phone".into(),
            ChannelConfig::Pushover {
                token: key.clone(),
                user: user.clone()
            }
        )
    );
    let bad = form("pushover", &[("app_token", "short"), ("user_key", &user)]).parse();
    assert!(bad.unwrap_err().0.contains("30 letters and digits"));

    let (_, c) = form("ntfy", &[("topic", "roolify-alerts")])
        .parse()
        .unwrap();
    assert_eq!(
        c,
        ChannelConfig::Ntfy {
            server: "https://ntfy.sh/".into(),
            topic: "roolify-alerts".into(),
            token: String::new()
        }
    );
    let (_, c) = form(
        "ntfy",
        &[
            ("server", "http://ntfy.lan"),
            ("topic", "ops"),
            ("access_token", " tk_x "),
        ],
    )
    .parse()
    .unwrap();
    assert_eq!(
        c,
        ChannelConfig::Ntfy {
            server: "http://ntfy.lan/".into(),
            topic: "ops".into(),
            token: "tk_x".into()
        }
    );
    for topic in ["", "has space", "a/b", &"t".repeat(65)] {
        let e = form("ntfy", &[("topic", topic)]).parse().unwrap_err();
        assert!(e.0.contains("topic"), "{topic}: {}", e.0);
    }

    let (_, c) = form(
        "gotify",
        &[
            ("server", "https://push.example.com"),
            ("app_token", "AbC.d"),
        ],
    )
    .parse()
    .unwrap();
    assert_eq!(
        c,
        ChannelConfig::Gotify {
            server: "https://push.example.com/".into(),
            token: "AbC.d".into()
        }
    );
    let e = form("gotify", &[("server", "https://push.example.com")])
        .parse()
        .unwrap_err();
    assert!(e.0.contains("app token"));
    let e = form("gotify", &[("server", "ftp://x"), ("app_token", "t")])
        .parse()
        .unwrap_err();
    assert!(e.0.contains("https://"));
    for server in [
        "https://push.example.com/?x=1",
        "https://push.example.com/#a",
        "https://push.example.com/message?token=abc",
    ] {
        let e = form("gotify", &[("server", server), ("app_token", "t")])
            .parse()
            .unwrap_err();
        assert!(e.0.contains("without ? or #"), "{server}: {}", e.0);
    }
    // Gotify may live under a sub-path.
    let (_, c) = form(
        "gotify",
        &[("server", "https://example.com/gotify"), ("app_token", "t")],
    )
    .parse()
    .unwrap();
    assert_eq!(
        notify::http_request(&c, &msg(Event::Test)).unwrap().0,
        "https://example.com/gotify/message"
    );
    // ntfy publishes to the server root; a pasted topic URL gets a hint.
    let e = form(
        "ntfy",
        &[("server", "https://ntfy.sh/mytopic"), ("topic", "ops")],
    )
    .parse()
    .unwrap_err();
    assert!(e.0.contains("topic in Topic"), "{}", e.0);
    let e = form(
        "ntfy",
        &[("server", "https://ntfy.sh/?x=1"), ("topic", "ops")],
    )
    .parse()
    .unwrap_err();
    assert!(e.0.contains("without ? or #"), "{}", e.0);

    let (_, c) = form("teams", &[("url", "https://x.webhook.office.com/y")])
        .parse()
        .unwrap();
    assert_eq!(c.kind(), "teams");
    let e = form("teams", &[("url", "http://x.webhook.office.com/y")])
        .parse()
        .unwrap_err();
    assert!(e.0.contains("must start with https://"));
}

#[tokio::test]
#[serial]
async fn a_failed_send_never_stores_the_url_or_token() {
    let w = world().await;
    // A port nobody listens on: the send fails without leaving the host.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let base = format!("http://127.0.0.1:{port}");
    let configs = [
        ChannelConfig::Teams {
            url: format!("{base}/workflows/SECRETPATH?sig=SECRETSIG"),
        },
        ChannelConfig::Gotify {
            server: format!("{base}/"),
            token: "SECRETTOKEN".into(),
        },
    ];
    for c in &configs {
        let row = notify::create(&w.ctx.db, &w.key, "x", c, false)
            .await
            .unwrap();
        let err = notify::send_one(
            &w.ctx.db,
            &w.key,
            &notify::LiveNotifier,
            &row,
            &msg(Event::Test),
            Duration::from_secs(5),
        )
        .await
        .unwrap()
        .expect("the send fails");
        for secret in ["SECRET", &base, "127.0.0.1"] {
            assert!(!err.contains(secret), "{}: {err}", c.kind());
        }
    }
}

/// A server that answers every request with `status` and `extra` headers,
/// and records the Authorization and X-Gotify-Key headers it saw.
async fn recording_server(
    status: u16,
    extra: Vec<(&'static str, String)>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::{http::HeaderMap, response::IntoResponse, routing::any, Router};
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().fallback(any(move |h: HeaderMap| {
        let log = log.clone();
        let extra = extra.clone();
        async move {
            for name in ["authorization", "x-gotify-key"] {
                if let Some(v) = h.get(name) {
                    log.lock()
                        .unwrap()
                        .push(format!("{name}: {}", v.to_str().unwrap()));
                }
            }
            let mut res = axum::http::StatusCode::from_u16(status)
                .unwrap()
                .into_response();
            for (k, v) in extra {
                res.headers_mut().insert(k, v.parse().unwrap());
            }
            res
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (base, seen)
}

#[tokio::test]
async fn the_gotify_token_does_not_follow_a_redirect_to_another_host() {
    let (other, other_seen) = recording_server(200, vec![]).await;
    let (gotify, gotify_seen) =
        recording_server(307, vec![("location", format!("{other}/message"))]).await;
    let c = ChannelConfig::Gotify {
        server: format!("{gotify}/"),
        token: "SECRETTOKEN".into(),
    };
    notify::LiveNotifier
        .deliver(&c, &msg(Event::Test))
        .await
        .unwrap();
    assert_eq!(
        *gotify_seen.lock().unwrap(),
        vec!["authorization: Bearer SECRETTOKEN".to_string()]
    );
    assert!(
        other_seen.lock().unwrap().is_empty(),
        "{:?}",
        other_seen.lock().unwrap()
    );
}
