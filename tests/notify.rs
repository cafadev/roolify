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
