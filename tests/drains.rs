//! Log drains: payloads, and the forwarder that reads container logs and
//! ships them.
mod support;

use chrono::{DateTime, Duration, TimeZone, Utc};
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    drains::{self, DrainConfig, DrainForm, Entry, Forwarder},
    engine::{parse_log_line, ContainerSpec, LogLine},
    secrets::SecretKey,
};
use serde_json::json;
use serial_test::serial;
use support::{fake_engine::FakeEngine, fake_shipper::FakeShipper};

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 5, 10, 0, 0).unwrap()
}

fn entry(text: &str, stderr: bool) -> Entry {
    Entry {
        app: "blog".into(),
        container: "0123456789ab".into(),
        line: LogLine {
            at: t0() + Duration::milliseconds(500),
            stderr,
            text: text.into(),
        },
    }
}

#[test]
fn each_kind_posts_its_own_payload() {
    let e = [entry("hello", false), entry("oops", true)];
    let axiom = DrainConfig::Axiom {
        dataset: "app-logs".into(),
        token: "xaat-secret".into(),
    };
    let r = drains::http_request(&axiom, &e);
    assert_eq!(r.url, "https://api.axiom.co/v1/datasets/app-logs/ingest");
    assert_eq!(
        r.headers,
        vec![("authorization", "Bearer xaat-secret".to_string())]
    );
    assert_eq!(
        r.body,
        json!([
            {"_time": "2026-12-05T10:00:00.500000000Z", "message": "hello", "app": "blog", "container": "0123456789ab", "stream": "stdout"},
            {"_time": "2026-12-05T10:00:00.500000000Z", "message": "oops", "app": "blog", "container": "0123456789ab", "stream": "stderr"},
        ])
    );

    let nr = DrainConfig::NewRelic {
        license_key: "eu01xx-key".into(),
        eu: true,
    };
    let r = drains::http_request(&nr, &e[..1]);
    assert_eq!(r.url, "https://log-api.eu.newrelic.com/log/v1");
    assert_eq!(r.headers, vec![("api-key", "eu01xx-key".to_string())]);
    assert_eq!(
        r.body,
        json!([{"timestamp": 1_796_464_800_500_i64, "message": "hello", "app": "blog", "container": "0123456789ab", "stream": "stdout"}])
    );
    let us = DrainConfig::NewRelic {
        license_key: "k".into(),
        eu: false,
    };
    assert_eq!(
        drains::http_request(&us, &e).url,
        "https://log-api.newrelic.com/log/v1"
    );

    let custom = DrainConfig::Custom {
        url: "https://logs.example.com/in".into(),
        authorization: Some("Basic dTpw".into()),
    };
    let r = drains::http_request(&custom, &e[..1]);
    assert_eq!(r.url, "https://logs.example.com/in");
    assert_eq!(r.headers, vec![("authorization", "Basic dTpw".to_string())]);
    assert_eq!(
        r.body,
        json!([{"time": "2026-12-05T10:00:00.500000000Z", "message": "hello", "app": "blog", "container": "0123456789ab", "stream": "stdout"}])
    );
    let bare = DrainConfig::Custom {
        url: "http://10.0.0.5:9880/".into(),
        authorization: None,
    };
    assert!(drains::http_request(&bare, &e).headers.is_empty());
}

#[test]
fn debug_output_names_only_the_kind() {
    let c = DrainConfig::Axiom {
        dataset: "d".into(),
        token: "xaat-secret".into(),
    };
    assert_eq!(format!("{c:?}"), "DrainConfig(axiom)");
}

#[test]
fn posts_hold_at_most_1000_lines_or_one_mebibyte() {
    let many: Vec<Entry> = (0..2500).map(|_| entry("x", false)).collect();
    let sizes: Vec<usize> = drains::batches(&many).iter().map(|b| b.len()).collect();
    assert_eq!(sizes, vec![1000, 1000, 500]);
    let big = "y".repeat(400 * 1024);
    let heavy: Vec<Entry> = (0..5).map(|_| entry(&big, false)).collect();
    let sizes: Vec<usize> = drains::batches(&heavy).iter().map(|b| b.len()).collect();
    assert_eq!(sizes, vec![2, 2, 1]);
    assert!(drains::batches(&[]).is_empty());
}

#[test]
fn docker_log_lines_parse_with_their_time() {
    let l = parse_log_line("2026-12-05T10:00:00.500000000Z GET / 200\n", true).unwrap();
    assert_eq!(l.at, t0() + Duration::milliseconds(500));
    assert!(l.stderr);
    assert_eq!(l.text, "GET / 200");
    assert_eq!(
        parse_log_line("2026-12-05T10:00:00Z", false).unwrap().text,
        ""
    );
    assert!(parse_log_line("no time here", false).is_none());
}

fn form(pairs: &[(&str, &str)]) -> DrainForm {
    serde_json::from_value(serde_json::Value::Object(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), json!(v)))
            .collect(),
    ))
    .unwrap()
}

#[test]
fn the_form_checks_each_kind() {
    let (name, c) = form(&[
        ("kind", "axiom"),
        ("name", "Axiom"),
        ("dataset", "app-logs"),
        ("token", " xaat-1 "),
    ])
    .parse()
    .unwrap();
    assert_eq!(name, "Axiom");
    assert_eq!(
        c,
        DrainConfig::Axiom {
            dataset: "app-logs".into(),
            token: "xaat-1".into()
        }
    );
    let err = |pairs: &[(&str, &str)]| form(pairs).parse().unwrap_err().0;
    assert_eq!(
        err(&[
            ("kind", "axiom"),
            ("name", "A"),
            ("dataset", "../x"),
            ("token", "t")
        ]),
        "The dataset name takes letters, digits, dots, dashes and underscores."
    );
    assert_eq!(
        err(&[("kind", "axiom"), ("name", "A"), ("dataset", "d")]),
        "Enter the API token."
    );
    assert_eq!(
        err(&[("kind", "newrelic"), ("name", "NR")]),
        "Enter the license key."
    );
    let (_, nr) = form(&[
        ("kind", "newrelic"),
        ("name", "NR"),
        ("license_key", "k"),
        ("region", "eu"),
    ])
    .parse()
    .unwrap();
    assert_eq!(
        nr,
        DrainConfig::NewRelic {
            license_key: "k".into(),
            eu: true
        }
    );
    assert_eq!(
        err(&[("kind", "custom"), ("name", "C"), ("url", "ftp://x")]),
        "The URL must start with https:// or http://."
    );
    assert_eq!(
        err(&[
            ("kind", "custom"),
            ("name", "C"),
            ("url", "https://x.example.com"),
            ("authorization", "Bearer a\nX-Evil: 1"),
        ]),
        "That value holds a character an HTTP header cannot carry."
    );
    let (_, custom) = form(&[
        ("kind", "custom"),
        ("name", "C"),
        ("url", "https://x.example.com/in"),
        ("authorization", ""),
    ])
    .parse()
    .unwrap();
    assert_eq!(
        custom,
        DrainConfig::Custom {
            url: "https://x.example.com/in".into(),
            authorization: None
        }
    );
    assert_eq!(
        err(&[("kind", "axiom"), ("name", " ")]),
        "Give the drain a name."
    );
    assert_eq!(
        err(&[("kind", "x"), ("name", "n")]),
        "Pick a kind of drain."
    );
}

struct World {
    ctx: loco_rs::app::AppContext,
    key: SecretKey,
    engine: FakeEngine,
    shipper: FakeShipper,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let engine = FakeEngine::default();
    engine.add(ContainerSpec {
        name: "blog-web-1".into(),
        labels: [("roolify.app".to_string(), "blog".to_string())].into(),
        ..Default::default()
    });
    World {
        ctx,
        key,
        engine,
        shipper: FakeShipper::default(),
    }
}

impl World {
    async fn tick(&self, f: &mut Forwarder, now: DateTime<Utc>) {
        f.tick(&self.ctx.db, &self.key, &self.engine, &self.shipper, now)
            .await
            .unwrap();
    }
    async fn drain(&self, name: &str, c: &DrainConfig) {
        drains::create(&self.ctx.db, &self.key, name, c)
            .await
            .unwrap();
    }
}

fn axiom() -> DrainConfig {
    DrainConfig::Axiom {
        dataset: "d".into(),
        token: "t".into(),
    }
}

#[tokio::test]
#[serial]
async fn without_a_drain_nothing_is_read_or_sent() {
    let w = world().await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    let mut f = Forwarder::new(t0());
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    assert!(!w.engine.calls().iter().any(|c| c.starts_with("logs")));
    assert!(w.shipper.batches().is_empty());
}

#[tokio::test]
#[serial]
async fn new_lines_reach_every_drain_once() {
    let w = world().await;
    let mut f = Forwarder::new(t0());
    // Printed before any drain existed: never shipped.
    w.engine
        .print("blog-web-1", t0() - Duration::seconds(3), "before");
    w.tick(&mut f, t0()).await;
    w.drain("Axiom", &axiom()).await;
    w.drain(
        "Mine",
        &DrainConfig::Custom {
            url: "https://logs.example.com".into(),
            authorization: None,
        },
    )
    .await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    assert_eq!(w.shipper.lines("axiom"), vec!["hello"]);
    assert_eq!(w.shipper.lines("custom"), vec!["hello"]);

    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    assert_eq!(w.shipper.batches().len(), 2, "nothing new, nothing sent");

    w.engine
        .print("blog-web-1", t0() + Duration::seconds(11), "world");
    w.tick(&mut f, t0() + Duration::seconds(15)).await;
    assert_eq!(w.shipper.lines("axiom"), vec!["hello", "world"]);
    let rows = drains::list(&w.ctx.db).await.unwrap();
    assert!(rows
        .iter()
        .all(|r| r.last_sent_at.is_some() && r.last_error.is_none()));
}

#[tokio::test]
#[serial]
async fn a_failing_drain_keeps_its_error_and_the_others_still_get_lines() {
    let w = world().await;
    let mut f = Forwarder::new(t0());
    w.drain("Axiom", &axiom()).await;
    w.drain(
        "NR",
        &DrainConfig::NewRelic {
            license_key: "k".into(),
            eu: false,
        },
    )
    .await;
    w.shipper.fail_kind("newrelic");
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    assert_eq!(w.shipper.lines("axiom"), vec!["hello"]);
    let rows = drains::list(&w.ctx.db).await.unwrap();
    let nr = rows.iter().find(|r| r.kind == "newrelic").unwrap();
    assert_eq!(nr.last_error.as_deref(), Some("HTTP 403"));
    assert!(nr.last_sent_at.is_none());
    // The refused batch is dropped, not retried.
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    assert_eq!(w.shipper.lines("axiom"), vec!["hello"]);
}

#[tokio::test]
#[serial]
async fn a_flood_past_one_mebibyte_is_cut_and_says_so() {
    let w = world().await;
    let mut f = Forwarder::new(t0());
    w.drain("Axiom", &axiom()).await;
    let big = "z".repeat(600 * 1024);
    for s in 1..=3 {
        w.engine
            .print("blog-web-1", t0() + Duration::seconds(s), &big);
    }
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    let lines = w.shipper.lines("axiom");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].len(), big.len());
    assert_eq!(
        lines[1],
        "[roolify] skipped 2 lines (1200 KiB) over the 1 MiB read limit"
    );
    // The cursor moved past the skipped lines.
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    assert_eq!(w.shipper.lines("axiom").len(), 2);
}
