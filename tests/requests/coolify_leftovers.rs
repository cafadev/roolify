//! Settings > Servers > Coolify leftovers, against a fake shell and a
//! fake Coolify. Reads only.

use super::fakes::alone::Alone;
use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{app::App, servers::Shell};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    api::{token, token_as},
    coolify_import::{fake_coolify, TOKEN},
    fakes::fake_shell::FakeShell,
    support::{config, signed_in},
};

/// A made-up ed25519 public key blob.
const KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIGb8ZzPq9sO4Qbq9rJ1p1qzQyv0pYzKkC5m0c3a4b5c6";

/// A machine Coolify ran on, as `docker`, `ls` and `cat` show it.
fn coolify_host() -> FakeShell {
    let s = FakeShell::default();
    let ps = [
        r#"{"Names":"coolify","Image":"ghcr.io/coollabsio/coolify:4","Labels":"coolify.managed=true","State":"running"}"#,
        r#"{"Names":"coolify-db","Image":"postgres:15-alpine","Labels":"","State":"running"}"#,
        r#"{"Names":"coolify-proxy","Image":"traefik:v3.1","Labels":"coolify.managed=true,coolify.proxy=true","State":"running"}"#,
        r#"{"Names":"d0shopdb0000000000000001","Image":"postgres:16-alpine","Labels":"coolify.managed=true,coolify.type=database","State":"running"}"#,
        r#"{"Names":"a0store00000000000000001-123","Image":"store:latest","Labels":"coolify.managed=true,coolify.type=application","State":"running"}"#,
        r#"{"Names":"roolify-caddy","Image":"caddy:2","Labels":"","State":"running"}"#,
    ]
    .join("\n");
    s.answer("docker ps --all --format json", 0, &ps);
    s.answer(
        "docker network inspect coolify",
        0,
        r#"[{"Name":"coolify","Containers":{"x1":{"Name":"coolify-proxy"},"x2":{"Name":"d0shopdb0000000000000001"}}}]"#,
    );
    s.answer("ls /data/coolify", 0, "proxy\nssh\nbackups\n");
    s.answer(
        "cat /root/.ssh/authorized_keys",
        0,
        &format!("ssh-ed25519 {KEY} root@coolify\nssh-ed25519 {KEY} roolify-edge\n"),
    );
    s
}

fn on_panel_host(ctx: &loco_rs::app::AppContext) -> FakeShell {
    let s = coolify_host();
    ctx.shared_store
        .insert::<Arc<dyn Shell>>(Arc::new(s.clone()));
    s
}

/// Only these read-only command lines ever run.
fn only_reads(s: &FakeShell) {
    for c in s.calls() {
        assert!(
            [
                "docker ps --all --format json",
                "docker network inspect coolify",
                "ls /data/coolify",
                "cat /root/.ssh/authorized_keys",
            ]
            .contains(&c.as_str()),
            "ran {c}"
        );
    }
}

#[tokio::test]
#[serial]
async fn the_page_lists_coolify_leftovers_and_removes_nothing() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let shell = on_panel_host(&ctx);
        signed_in(&mut server, &ctx).await;
        let res = server.get("/settings/servers/coolify-leftovers").await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let html = res.text();
        for want in [
            "coolify-db",
            "coolify-proxy",
            "d0shopdb0000000000000001",
            "a0store00000000000000001-123",
            "/data/coolify",
            "root@coolify (SHA256:",
            "Unknown: give a Coolify API token",
            "Check by hand",
            "Safe to remove",
        ] {
            assert!(html.contains(want), "missing {want}");
        }
        // Roolify's own Caddy is not a leftover, and the key is never shown.
        assert!(!html.contains(">roolify-caddy<"));
        assert!(!html.contains(KEY));
        assert!(!html.contains("roolify-edge"));
        only_reads(&shell);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn coolify_backups_with_no_roolify_schedule_warn_first() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        on_panel_host(&ctx);
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let res = server
            .post("/settings/servers/coolify-leftovers")
            .form(&[
                ("authenticity_token", t.as_str()),
                ("url", base.as_str()),
                ("token", TOKEN),
            ])
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let html = res.text();
        let warn = html
            .find("Coolify backs up shop-db (0 3 * * *) and Roolify has no backup schedule")
            .expect("the warning");
        assert!(
            warn < html.find("<table").unwrap(),
            "the warning comes first"
        );
        // The disabled schedule is not listed, and the token is not shown back.
        assert!(!html.contains("weekly"));
        assert!(!html.contains(TOKEN));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn the_api_and_mcp_read_it_for_admins_only() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let shell = on_panel_host(&ctx);
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let dev = token_as(&server, &t, "dev", "developer").await;
        let res = server
            .post("/api/coolify-leftovers")
            .authorization_bearer(&dev)
            .json(&json!({}))
            .await;
        assert_eq!(res.status_code(), 403, "{}", res.text());

        let admin = token(&server, &t, "admin").await;
        let res = server
            .post("/api/coolify-leftovers")
            .authorization_bearer(&admin)
            .json(&json!({"url": base, "token": TOKEN}))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let r: Value = res.json();
        assert!(r["warnings"][0].as_str().unwrap().contains("shop-db"));
        let net = r["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "network")
            .unwrap();
        // Neither Caddy nor an adopted database is on it.
        assert_eq!(net["verdict"], "safe");
        let proxy = r["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["name"] == "coolify-proxy")
            .unwrap();
        assert_eq!(proxy["verdict"], "by_hand");

        let res = server
            .post("/api/mcp")
            .authorization_bearer(&admin)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "coolify_leftovers", "arguments": {}}}))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        assert!(res.text().contains("coolify-proxy"), "{}", res.text());
        only_reads(&shell);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_adopted_database_with_a_roolify_schedule_is_in_use_and_not_warned() {
    use roolify::models::_entities::{apps, backup_jobs, projects};
    use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        on_panel_host(&ctx);
        let base = fake_coolify().await;
        let t = signed_in(&mut server, &ctx).await;
        let project = projects::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        let app = apps::ActiveModel {
            slug: Set("shop-db".into()),
            kind: Set("postgres".into()),
            image: Set("postgres:16-alpine".into()),
            port: Set(5432),
            role: Set("internal".into()),
            project_id: Set(project.id),
            adopted_container: Set(Some("d0shopdb0000000000000001".into())),
            ..Default::default()
        }
        .insert_alone(&ctx.db)
        .await
        .unwrap();
        backup_jobs::ActiveModel {
            app_id: Set(Some(app.id)),
            hour: Set(3),
            minute: Set(0),
            keep: Set(7),
            enabled: Set(true),
            ..Default::default()
        }
        .insert(&ctx.db)
        .await
        .unwrap();
        let admin = token(&server, &t, "admin").await;
        let res = server
            .post("/api/coolify-leftovers")
            .authorization_bearer(&admin)
            .json(&json!({"url": base, "token": TOKEN}))
            .await;
        assert_eq!(res.status_code(), 200, "{}", res.text());
        let r: Value = res.json();
        assert_eq!(r["warnings"], json!([]), "{r}");
        let items = r["items"].as_array().unwrap();
        let db = items
            .iter()
            .find(|i| i["name"] == "d0shopdb0000000000000001")
            .unwrap();
        assert_eq!(db["verdict"], "in_use");
        // It is on the coolify network, so Roolify uses the network too.
        let net = items.iter().find(|i| i["kind"] == "network").unwrap();
        assert_eq!(net["verdict"], "in_use");
        let backup = items.iter().find(|i| i["kind"] == "backups").unwrap();
        assert_eq!(backup["verdict"], "safe");
    })
    .await;
}

/// A second made-up key blob: the one the panel logs in with.
const OWN: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIGb8ZzPq9sO4Qbq9rJ1p1qzQyv0pYzKkC5m0c3a4b5d7";

/// The host as the VHM-136 rehearsal left it: a server named
/// `coolify-apps`, a database port proxy and the proxy's error pages.
fn rehearsal_host() -> FakeShell {
    let s = coolify_host();
    let ps = [
        r#"{"Names":"d0shopdb0000000000000001","Labels":"coolify.managed=true,coolify.type=database"}"#,
        r#"{"Names":"d0shopdb0000000000000001-proxy","Labels":"com.docker.compose.project=proxy,coolify.databaseProxyConfigVersion=3"}"#,
        r#"{"Names":"coolify-proxy","Labels":"coolify.managed=true,coolify.proxy=true"}"#,
        r#"{"Names":"coolify-proxy-error-pages","Labels":"coolify.managed=true"}"#,
    ]
    .join("\n");
    s.answer("docker ps --all --format json", 0, &ps);
    s.answer(
        "cat /root/.ssh/authorized_keys",
        0,
        &format!("ssh-ed25519 {KEY} coolify\nssh-ed25519 {OWN} roolify-coolify-apps\n"),
    );
    s
}

fn named<'a>(r: &'a roolify::leftovers::Report, name: &str) -> &'a roolify::leftovers::Item {
    r.items
        .iter()
        .find(|i| i.name == name || i.name.starts_with(&format!("{name} (")))
        .unwrap_or_else(|| panic!("no item {name}: {:?}", r.items))
}

#[tokio::test]
async fn the_panels_own_key_is_in_use_whatever_its_server_is_called() {
    use roolify::leftovers::{check, Known, Verdict};
    let known = Known {
        own_keys: [OWN.to_string()].into(),
        ..Known::default()
    };
    let r = check(&rehearsal_host(), &known).await;
    let own = named(&r, "roolify-coolify-apps");
    assert_eq!(own.verdict, Verdict::InUse);
    assert!(!own.why.contains("Coolify log in"), "{}", own.why);
    assert_eq!(named(&r, "coolify").verdict, Verdict::Safe);

    // A key named like the panel's that no server here uses is never "safe".
    let r = check(&rehearsal_host(), &Known::default()).await;
    assert_eq!(named(&r, "roolify-coolify-apps").verdict, Verdict::ByHand);
}

#[tokio::test]
async fn a_database_port_proxy_is_listed_to_check_by_hand() {
    use roolify::leftovers::{check, Known, Verdict};
    let r = check(&rehearsal_host(), &Known::default()).await;
    let proxy = named(&r, "d0shopdb0000000000000001-proxy");
    assert_eq!(proxy.verdict, Verdict::ByHand);
    assert!(proxy.why.contains("standby"), "{}", proxy.why);
    assert!(!proxy.why.contains("adopted"), "{}", proxy.why);

    let known = Known {
        adopted: [("d0shopdb0000000000000001".to_string(), false)].into(),
        ..Known::default()
    };
    let r = check(&rehearsal_host(), &known).await;
    let proxy = named(&r, "d0shopdb0000000000000001-proxy");
    assert_eq!(proxy.verdict, Verdict::ByHand);
    assert!(proxy.why.contains("adopted"), "{}", proxy.why);
}

#[tokio::test]
async fn the_proxy_error_pages_go_with_coolifys_proxy() {
    use roolify::leftovers::{check, Known, Verdict};
    let r = check(&rehearsal_host(), &Known::default()).await;
    let pages = named(&r, "coolify-proxy-error-pages");
    assert_eq!(pages.verdict, Verdict::ByHand);
    assert!(!pages.why.contains("Roolify copy"), "{}", pages.why);
    assert!(pages.why.contains("coolify-proxy"), "{}", pages.why);

    let known = Known {
        handoff_active: true,
        ..Known::default()
    };
    let r = check(&rehearsal_host(), &known).await;
    assert_eq!(
        named(&r, "coolify-proxy-error-pages").verdict,
        Verdict::InUse
    );
}
