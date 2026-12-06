//! Log drains: payloads, and the forwarder that reads container logs and
//! ships them.
mod support;

use std::sync::Arc;

use chrono::{DateTime, Duration, TimeZone, Utc};
use loco_rs::testing::prelude::*;
use roolify::drains::MAX_READ;
use roolify::{
    app::App,
    drains::{self, DrainConfig, DrainForm, DrainQueue, Entry, Forwarder, Shipper},
    engine::{parse_log_line, ContainerSpec, LogLine, Logs, LINE_COST, MAX_READ_LINES},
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
    let mut q = DrainQueue::new(10_000, 64 * 1024 * 1024);
    for _ in 0..2500 {
        q.push(entry("x", false));
    }
    let sizes: Vec<usize> = std::iter::from_fn(|| q.take()).map(|b| b.len()).collect();
    assert_eq!(sizes, vec![1000, 1000, 500]);
    let big = "y".repeat(400 * 1024);
    for _ in 0..5 {
        q.push(entry(&big, false));
    }
    let sizes: Vec<usize> = std::iter::from_fn(|| q.take()).map(|b| b.len()).collect();
    assert_eq!(sizes, vec![2, 2, 1]);
    assert!(q.take().is_none());
}

#[test]
fn a_full_queue_drops_its_oldest_lines_and_says_so() {
    let mut q = DrainQueue::new(3, 64 * 1024 * 1024);
    for i in 1..=5 {
        q.push(entry(&format!("l{i}"), false));
    }
    let texts: Vec<String> = q.take().unwrap().into_iter().map(|e| e.line.text).collect();
    assert_eq!(
        texts,
        vec![
            "[roolify] dropped 2 lines because the drain fell behind",
            "l3",
            "l4",
            "l5"
        ]
    );
    assert!(q.take().is_none(), "the note goes out once");
    // A byte bound counts each line's overhead, so empty lines fill it too.
    let mut q = DrainQueue::new(1_000_000, 10 * LINE_COST);
    for _ in 0..100 {
        q.push(entry("", false));
    }
    assert_eq!(q.take().unwrap().len(), 11);
}

#[test]
fn a_flood_of_empty_lines_stays_under_the_read_cap() {
    let mut logs = Logs::default();
    for i in 0..200_000 {
        logs.push(
            LogLine {
                at: t0() + Duration::microseconds(i + 1),
                stderr: false,
                text: String::new(),
            },
            t0(),
            MAX_READ,
        );
    }
    assert!(logs.lines.len() <= MAX_READ_LINES, "{}", logs.lines.len());
    assert!(logs.lines.len() * LINE_COST <= MAX_READ);
    assert_eq!(logs.lines.len() + logs.skipped, 200_000);
    assert_eq!(logs.last, Some(t0() + Duration::microseconds(200_000)));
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

fn app_container(name: &str) -> ContainerSpec {
    ContainerSpec {
        name: name.into(),
        labels: [("roolify.app".to_string(), "blog".to_string())].into(),
        ..Default::default()
    }
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let key = ctx.shared_store.get::<SecretKey>().unwrap();
    let engine = FakeEngine::default();
    engine.add(app_container("blog-web-1"));
    World {
        ctx,
        key,
        engine,
        shipper: FakeShipper::default(),
    }
}

impl World {
    async fn tick(&self, f: &mut Forwarder, now: DateTime<Utc>) {
        let shipper: Arc<dyn Shipper> = Arc::new(self.shipper.clone());
        f.tick(&self.ctx.db, &self.key, &self.engine, &shipper, now)
            .await
            .unwrap();
    }
    async fn drain(&self, name: &str, c: &DrainConfig) {
        drains::create(&self.ctx.db, &self.key, name, c)
            .await
            .unwrap();
    }
}

/// Wait up to 3 s for `kind` to have received `want`, then compare.
async fn shipped(s: &FakeShipper, kind: &str, want: &[&str]) {
    for _ in 0..150 {
        if s.lines(kind).len() >= want.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Anything extra would arrive right behind.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(s.lines(kind), want);
}

async fn shipped_in_any_order(s: &FakeShipper, kind: &str, want: &[&str]) {
    for _ in 0..150 {
        if s.lines(kind).len() >= want.len() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let mut got = s.lines(kind);
    got.sort();
    assert_eq!(got, want);
}

fn axiom() -> DrainConfig {
    DrainConfig::Axiom {
        dataset: "d".into(),
        token: "t".into(),
    }
}

fn custom() -> DrainConfig {
    DrainConfig::Custom {
        url: "https://logs.example.com".into(),
        authorization: None,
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
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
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
    w.drain("Mine", &custom()).await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    shipped(&w.shipper, "axiom", &["hello"]).await;
    shipped(&w.shipper, "custom", &["hello"]).await;

    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    shipped(&w.shipper, "axiom", &["hello"]).await;

    w.engine
        .print("blog-web-1", t0() + Duration::seconds(11), "world");
    w.tick(&mut f, t0() + Duration::seconds(15)).await;
    shipped(&w.shipper, "axiom", &["hello", "world"]).await;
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
    shipped(&w.shipper, "axiom", &["hello"]).await;
    let rows = drains::list(&w.ctx.db).await.unwrap();
    let nr = rows.iter().find(|r| r.kind == "newrelic").unwrap();
    assert_eq!(nr.last_error.as_deref(), Some("HTTP 403"));
    assert!(nr.last_sent_at.is_none());
    // The refused batch is dropped, not retried.
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    shipped(&w.shipper, "axiom", &["hello"]).await;
}

#[tokio::test]
#[serial]
async fn a_slow_drain_does_not_hold_up_the_others_or_the_reads() {
    let w = world().await;
    let mut f = Forwarder::new(t0());
    f.drain_budget = std::time::Duration::from_millis(200);
    w.drain("Axiom", &axiom()).await;
    w.drain("Mine", &custom()).await;
    w.shipper
        .slow_kind("axiom", std::time::Duration::from_secs(30));
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    let started = std::time::Instant::now();
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(6), "world");
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    shipped(&w.shipper, "custom", &["hello", "world"]).await;
    // Past its budget the slow drain records a timeout.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let rows = drains::list(&w.ctx.db).await.unwrap();
    let ax = rows.iter().find(|r| r.kind == "axiom").unwrap();
    assert_eq!(ax.last_error.as_deref(), Some("timed out"));
}

#[tokio::test]
#[serial]
async fn a_slow_container_keeps_what_was_read_and_moves_on() {
    let w = world().await;
    w.engine.add(app_container("blog-worker-1"));
    let mut f = Forwarder::new(t0());
    f.read_timeout = std::time::Duration::from_millis(200);
    w.drain("Mine", &custom()).await;
    w.engine.hang_logs("blog-worker-1");
    w.engine
        .print("blog-worker-1", t0() + Duration::seconds(1), "slow 1");
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "fast 1");
    let started = std::time::Instant::now();
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    shipped_in_any_order(&w.shipper, "custom", &["fast 1", "slow 1"]).await;
    w.engine
        .print("blog-worker-1", t0() + Duration::seconds(6), "slow 2");
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    shipped_in_any_order(&w.shipper, "custom", &["fast 1", "slow 1", "slow 2"]).await;
}

#[tokio::test]
#[serial]
async fn a_restarted_container_does_not_resend_its_lines() {
    use roolify::engine::Engine;
    let w = world().await;
    let mut f = Forwarder::new(t0());
    w.drain("Mine", &custom()).await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(1), "hello");
    w.tick(&mut f, t0() + Duration::seconds(5)).await;
    shipped(&w.shipper, "custom", &["hello"]).await;
    w.engine.exit("blog-web-1");
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    assert!(f.knows("blog-web-1"), "a stopped container keeps its place");
    w.engine.start("blog-web-1").await.unwrap();
    w.tick(&mut f, t0() + Duration::seconds(15)).await;
    w.engine
        .print("blog-web-1", t0() + Duration::seconds(16), "again");
    w.tick(&mut f, t0() + Duration::seconds(20)).await;
    shipped(&w.shipper, "custom", &["hello", "again"]).await;
    w.engine.remove("blog-web-1").await.unwrap();
    w.tick(&mut f, t0() + Duration::seconds(25)).await;
    assert!(!f.knows("blog-web-1"), "a removed container is forgotten");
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
    let note = "[roolify] skipped 2 lines (1200 KiB) over the 1 MiB read limit";
    shipped(&w.shipper, "axiom", &[big.as_str(), note]).await;
    // The cursor moved past the skipped lines.
    w.tick(&mut f, t0() + Duration::seconds(10)).await;
    shipped(&w.shipper, "axiom", &[big.as_str(), note]).await;
}
