mod support;

use std::{path::Path, sync::Arc};

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    deploy::Deps,
    engine::Engine,
    models::{
        _entities::{app_groups, apps},
        servers::{self, NewServer},
    },
    secrets::SecretKey,
    servers::{dial_args, tunnel_args, Connector},
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{fake_connector::FakeConnector, fake_engine::FakeEngine};

fn server(id: i64) -> servers::Model {
    servers::Model {
        created_at: chrono::Utc::now().into(),
        updated_at: chrono::Utc::now().into(),
        id,
        name: "edge".into(),
        host: "203.0.113.7".into(),
        port: 2222,
        user: "deploy".into(),
        ssh_key: Vec::new(),
        ssh_key_pub: String::new(),
        status: "unknown".into(),
        last_error: None,
        checked_at: None,
    }
}

fn has_option(args: &[String], o: &str) -> bool {
    args.windows(2).any(|w| w[0] == "-o" && w[1] == o)
}

#[test]
fn the_tunnel_ignores_user_config_and_never_prompts() {
    let args = tunnel_args(
        &server(3),
        Path::new("/data/servers/3"),
        Path::new("/data/known_hosts"),
    );
    assert_eq!(&args[..2], ["-F", "/dev/null"]);
    for o in [
        "BatchMode=yes",
        "IdentitiesOnly=yes",
        "StrictHostKeyChecking=accept-new",
        "UserKnownHostsFile=/data/known_hosts",
        "StreamLocalBindUnlink=yes",
        "ExitOnForwardFailure=yes",
        "ControlMaster=yes",
        "ControlPath=/data/servers/3/ctl",
    ] {
        assert!(has_option(&args, o), "{o} missing from {args:?}");
    }
    assert!(args.iter().any(|a| a.starts_with("ServerAliveInterval=")));
    let joined = args.join(" ");
    assert!(joined.contains("-i /data/servers/3/key"), "{joined}");
    assert!(joined.contains("-p 2222"), "{joined}");
    assert!(
        joined.contains("-L /data/servers/3/docker.sock:/var/run/docker.sock"),
        "{joined}"
    );
    assert!(
        joined.contains("-L /data/servers/3/caddy.sock:/run/roolify/caddy-admin.sock"),
        "{joined}"
    );
    // The destination comes after `--`, so it is never read as an option.
    assert_eq!(&args[args.len() - 2..], ["--", "deploy@203.0.113.7"]);
}

#[test]
fn a_probe_goes_through_the_master_to_the_container() {
    let args = dial_args(
        &server(3),
        Path::new("/data/servers/3"),
        Path::new("/data/known_hosts"),
        "172.18.0.5:3000".parse().unwrap(),
    );
    assert_eq!(&args[..2], ["-F", "/dev/null"]);
    assert!(has_option(&args, "ControlPath=/data/servers/3/ctl"));
    assert!(has_option(&args, "ControlMaster=no"));
    assert!(has_option(&args, "BatchMode=yes"));
    assert!(args.join(" ").contains("-W 172.18.0.5:3000"));
    assert_eq!(&args[args.len() - 2..], ["--", "deploy@203.0.113.7"]);
}

fn new(name: &str, host: &str, port: i32, user: &str) -> NewServer {
    NewServer {
        name: name.into(),
        host: host.into(),
        port,
        user: user.into(),
    }
}

#[test]
fn a_server_needs_a_plain_host_port_and_user() {
    assert!(new("edge", "203.0.113.7", 22, "root").validate().is_ok());
    assert!(new("edge", "box.example.com", 2222, "deploy")
        .validate()
        .is_ok());
    assert!(new("edge", "2001:db8::1", 22, "root").validate().is_ok());
    for bad in [
        new("", "203.0.113.7", 22, "root"),
        new("edge", "", 22, "root"),
        // Would reach ssh as an option.
        new("edge", "-oProxyCommand=touch", 22, "root"),
        new("edge", "a b", 22, "root"),
        new("edge", "root@x", 22, "root"),
        new("edge", "203.0.113.7", 0, "root"),
        new("edge", "203.0.113.7", 65536, "root"),
        new("edge", "203.0.113.7", 22, "-l"),
        new("edge", "203.0.113.7", 22, "Root"),
        new("edge", "203.0.113.7", 22, ""),
    ] {
        assert!(bad.validate().is_err(), "{bad:?} passed");
    }
}

/// Booted panel with a fake connector and a component in App "shop".
async fn world() -> (loco_rs::app::AppContext, FakeConnector, apps::Model) {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(FakeEngine::default()));
    // A component inserted alone gets an App of its own, "shop".
    let app = apps::ActiveModel {
        slug: Set("shop".into()),
        image: Set("img:1".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    (ctx, connector, app)
}

#[tokio::test]
#[serial]
async fn an_app_without_a_server_keeps_the_panel_hosts_docker() {
    let (ctx, connector, app) = world().await;
    let deps = Deps::from_ctx(&ctx).unwrap();
    let local = deps.for_app(&app).await.unwrap();
    assert!(local.server.is_none());
    assert!(Arc::ptr_eq(&local.engine, &deps.engine));
    assert!(connector.calls().is_empty());
}

#[tokio::test]
#[serial]
async fn an_app_on_a_server_gets_that_servers_docker_with_its_opened_key() {
    let (ctx, connector, app) = world().await;
    let key: SecretKey = ctx.shared_store.get().unwrap();
    let s = servers::create(
        &ctx.db,
        &key,
        &new("edge", "203.0.113.7", 22, "root"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap();
    assert_ne!(s.ssh_key, b"-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n");
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(s.id));
    g.update(&ctx.db).await.unwrap();

    let deps = Deps::from_ctx(&ctx).unwrap();
    let remote = deps.for_app(&app).await.unwrap();
    assert_eq!(remote.server.as_ref().map(|s| s.id), Some(s.id));
    assert_eq!(
        connector.calls(),
        [format!(
            "connect {} -----BEGIN OPENSSH PRIVATE KEY-----",
            s.id
        )]
    );
    remote.engine.ensure_network("roolify").await.unwrap();
    assert!(connector
        .engine(s.id)
        .calls()
        .contains(&"ensure_network roolify".to_string()));
    // Aimed once, it does not hop to another host.
    assert!(remote.for_app(&app).await.is_ok());

    assert_eq!(servers::users_of(&ctx.db, s.id).await.unwrap(), ["shop"]);
    connector.unreachable(s.id, "Connection refused");
    let err = deps.for_app(&app).await.err().unwrap().to_string();
    assert!(
        err.contains("could not reach server edge") && err.contains("refused"),
        "{err}"
    );
}

#[tokio::test]
#[serial]
async fn the_recorded_host_key_shows_and_can_be_forgotten() {
    use roolify::builder::{Builder, CliBuilder};
    let (ctx, connector, _) = world().await;
    let tmp = std::env::temp_dir().join(format!("roolify-kh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();
    let known = tmp.join("known_hosts");
    let (_, public) = CliBuilder::local(known.clone())
        .keygen("host")
        .await
        .unwrap();
    let mut s = server(3);
    assert_eq!(roolify::servers::host_key(&known, &s).await, None);
    // As ssh writes it for a port other than 22.
    std::fs::write(&known, format!("[203.0.113.7]:2222 {public}\n")).unwrap();
    let fp = roolify::servers::host_key(&known, &s).await.unwrap();
    assert!(fp.starts_with("ED25519 SHA256:"), "{fp}");
    // Port 22 is another entry.
    s.port = 22;
    assert_eq!(roolify::servers::host_key(&known, &s).await, None);
    s.port = 2222;

    let deps = Deps::from_ctx(&ctx).unwrap();
    roolify::servers::forget_host_key(&deps, &known, &s)
        .await
        .unwrap();
    assert_eq!(roolify::servers::host_key(&known, &s).await, None);
    assert_eq!(connector.calls(), ["forget 3"]);
    let _ = std::fs::remove_dir_all(&tmp);
}
