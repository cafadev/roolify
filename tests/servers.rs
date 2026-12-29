mod support;

use std::{path::Path, sync::Arc};
use support::alone::{place_on, Alone};

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    deploy::Deps,
    engine::Engine,
    models::{
        _entities::apps,
        servers::{self, NewServer},
    },
    secrets::SecretKey,
    servers::{dial_args, exec_args, tunnel_args, Connector},
};
use sea_orm::{ActiveValue::Set, EntityTrait};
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
        swarm: false,
        base_domain: None,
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

#[test]
fn a_command_goes_through_the_master_after_the_destination() {
    let args = exec_args(
        &server(3),
        Path::new("/data/servers/3"),
        Path::new("/data/known_hosts"),
        "dokku --quiet apps:list",
    );
    assert_eq!(&args[..2], ["-F", "/dev/null"]);
    assert!(has_option(&args, "ControlPath=/data/servers/3/ctl"));
    assert!(has_option(&args, "ControlMaster=no"));
    assert!(has_option(&args, "BatchMode=yes"));
    assert!(args.join(" ").contains("-p 2222"));
    assert_eq!(
        &args[args.len() - 3..],
        ["--", "deploy@203.0.113.7", "dokku --quiet apps:list"]
    );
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
    .insert_alone(&ctx.db)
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
    place_on(&ctx.db, app.group_id, Some(s.id)).await;
    let app = apps::Entity::find_by_id(app.id)
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();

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

/// A stand-in for `ssh` that logs in after a second: it creates the Docker
/// socket path it was asked to forward, writes `lines` lines to stderr like
/// a master reporting refused channels, marks that it got past them, and
/// stays up. Each start is counted in `<root>/spawned`.
fn fake_ssh(root: &Path, lines: u32, exit_with: Option<&str>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = root.join("fake-ssh");
    let body = match exit_with {
        Some(msg) => format!("sleep 0.3\necho '{msg}' >&2\nexit 255\n"),
        None => format!(
            "sleep 1\n: > \"$sock\"\ni=0\nwhile [ $i -lt {lines} ]; do echo \"channel $i: open failed: connect failed: Connection refused\" >&2; i=$((i+1)); done\n: > \"$dir/drained\"\nexec sleep 60\n"
        ),
    };
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in *docker.sock:*) sock=\"${{a%%:*}}\";; esac; done\ndir=$(dirname \"$sock\")\necho x >> \"{}/spawned\"\n{body}",
            root.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn connector_with(root: &Path, ssh: std::path::PathBuf) -> roolify::servers::SshConnector {
    let mut c = roolify::servers::SshConnector::new(root.join("servers"), root.join("known_hosts"));
    c.ssh = ssh;
    c
}

fn temp_root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("roolify-ssh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[tokio::test]
async fn a_caller_that_stops_waiting_leaves_the_login_to_finish_and_be_kept() {
    let root = temp_root();
    let c = connector_with(&root, fake_ssh(&root, 0, None));
    let s = server(5);
    // A page gives up long before the login ends.
    let cut = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        c.connect(&s, "PRIVATE"),
    )
    .await;
    assert!(cut.is_err());
    // The login goes on without the caller: wait for it, however loaded
    // the machine.
    let (sock, key) = (
        root.join("servers/5/docker.sock"),
        root.join("servers/5/key"),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !(sock.exists() && !key.exists()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(sock.exists(), "the login did not finish");
    assert!(!key.exists(), "key left on disk");
    // The next caller finds the login done: no second ssh.
    c.connect(&s, "PRIVATE").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("spawned")).unwrap(),
        "x\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_failed_login_says_why_and_leaves_no_key() {
    let root = temp_root();
    let c = connector_with(
        &root,
        fake_ssh(
            &root,
            0,
            Some("deploy@203.0.113.7: Permission denied (publickey)."),
        ),
    );
    let err = c
        .connect(&server(6), "PRIVATE")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("Permission denied (publickey)"), "{err}");
    assert!(!root.join("servers/6/key").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_rejected_login_waits_longer_each_time_up_to_15_minutes() {
    use roolify::servers::backoff;
    use std::time::Duration;
    assert_eq!(backoff(1), Duration::from_secs(15));
    assert_eq!(backoff(2), Duration::from_secs(30));
    assert_eq!(backoff(6), Duration::from_secs(480));
    assert_eq!(backoff(7), Duration::from_secs(900));
    assert_eq!(backoff(u32::MAX), Duration::from_secs(900));
}

#[tokio::test]
async fn a_rejected_key_is_not_tried_again_until_its_backoff_ends() {
    let root = temp_root();
    let c = connector_with(
        &root,
        fake_ssh(
            &root,
            0,
            Some("deploy@203.0.113.7: Permission denied (publickey)."),
        ),
    );
    let s = server(8);
    let spawned = || std::fs::read_to_string(root.join("spawned")).unwrap();
    c.connect(&s, "PRIVATE").await.err().unwrap();
    // A second caller within the backoff does not log in again: sshd's
    // fail2ban would ban the panel.
    let err = c.connect(&s, "PRIVATE").await.err().unwrap().to_string();
    assert!(err.contains("Permission denied (publickey)"), "{err}");
    assert!(err.contains("next try in"), "{err}");
    assert_eq!(spawned(), "x\n");
    // Check (and any change to the server) forgets the connection and
    // tries at once.
    c.forget(8).await;
    c.connect(&s, "PRIVATE").await.err().unwrap();
    assert_eq!(spawned(), "x\nx\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_server_that_is_down_is_tried_again_at_once() {
    let root = temp_root();
    let c = connector_with(
        &root,
        fake_ssh(
            &root,
            0,
            Some("ssh: connect to host 203.0.113.7 port 22: Connection refused"),
        ),
    );
    let s = server(9);
    c.connect(&s, "PRIVATE").await.err().unwrap();
    c.connect(&s, "PRIVATE").await.err().unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("spawned")).unwrap(),
        "x\nx\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_masters_stderr_is_read_for_its_whole_life() {
    let root = temp_root();
    // Far more than a pipe holds: an unread stderr would stall ssh.
    let c = connector_with(&root, fake_ssh(&root, 4000, None));
    c.connect(&server(7), "PRIVATE").await.unwrap();
    let drained = root.join("servers/7/drained");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !drained.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(drained.exists(), "ssh blocked writing to stderr");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
#[serial]
async fn the_servers_migration_rolls_back_and_runs_again() {
    use migration::{Migrator, MigratorTrait};
    let (ctx, _, _) = world().await;
    use sea_orm::{ConnectionTrait, Statement};
    let has_column = || async {
        ctx.db
            .query_one_raw(Statement::from_string(
                ctx.db.get_database_backend(),
                "SELECT COUNT(*) AS n FROM pragma_table_info('apps') WHERE name = 'server_id'",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap()
    };
    // Down to and including this one; any later ones come back with it.
    let applied = Migrator::get_applied_migrations(&ctx.db).await.unwrap();
    let at = applied
        .iter()
        .position(|m| m.name() == "m20261211_000001_servers")
        .unwrap();
    let steps = u32::try_from(applied.len() - at).unwrap();
    Migrator::down(&ctx.db, Some(steps)).await.unwrap();
    assert_eq!(has_column().await, 0);
    Migrator::up(&ctx.db, None).await.unwrap();
    assert_eq!(has_column().await, 1);
    assert!(servers::all(&ctx.db).await.unwrap().is_empty());
}

#[tokio::test]
#[serial]
async fn services_take_their_apps_server_and_a_split_app_stops_the_rollback() {
    use migration::{Migrator, MigratorTrait};
    use sea_orm::ConnectionTrait;
    let (ctx, _, app) = world().await;
    let key: SecretKey = ctx.shared_store.get().unwrap();
    let s = servers::create(
        &ctx.db,
        &key,
        &new("edge", "203.0.113.7", 22, "root"),
        "k",
        "p",
    )
    .await
    .unwrap();
    let sql = async |q: String| ctx.db.execute_unprepared(&q).await;
    let reload = || async {
        apps::Entity::find_by_id(app.id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap()
    };
    let applied = Migrator::get_applied_migrations(&ctx.db).await.unwrap();
    let at = applied
        .iter()
        .position(|m| m.name() == "m20261230_000001_service_server")
        .unwrap();
    let steps = Some(u32::try_from(applied.len() - at).unwrap());

    // As before the change: the server is the App's.
    Migrator::down(&ctx.db, steps).await.unwrap();
    sql(format!("UPDATE app_groups SET server_id = {}", s.id))
        .await
        .unwrap();
    Migrator::up(&ctx.db, None).await.unwrap();
    assert_eq!(reload().await.server_id, Some(s.id));
    // Back and forth keeps it.
    Migrator::down(&ctx.db, steps).await.unwrap();
    Migrator::up(&ctx.db, None).await.unwrap();
    assert_eq!(reload().await.server_id, Some(s.id));
    // A server something runs on still cannot go.
    assert!(sql(format!("DELETE FROM servers WHERE id = {}", s.id))
        .await
        .is_err());

    // One App over two servers has no single server to go back to.
    let other = apps::ActiveModel {
        slug: Set("shop-db".into()),
        image: Set("img:1".into()),
        port: Set(80),
        group_id: Set(app.group_id),
        ..Default::default()
    };
    sea_orm::ActiveModelTrait::insert(other, &ctx.db)
        .await
        .unwrap();
    let refused = Migrator::down(&ctx.db, steps)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("more than one server"), "{refused}");
    assert_eq!(reload().await.server_id, Some(s.id));
    Migrator::up(&ctx.db, None).await.unwrap();
}

/// Production opens two connections. `SQLite` lets the second one act on the
/// schema it last read, so a trigger just dropped by the first still "exists".
#[tokio::test]
async fn migrations_run_both_ways_over_two_connections() {
    use migration::{Migrator, MigratorTrait};
    use sea_orm::{ConnectOptions, Database};

    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/two.sqlite?mode=rwc", dir.path().display());
    let mut opts = ConnectOptions::new(url);
    opts.min_connections(2).max_connections(2);
    let db = Database::connect(opts).await.unwrap();

    Migrator::up(&db, None).await.unwrap();
    // Back past the move of the server onto the service, and forward again.
    let applied = Migrator::get_applied_migrations(&db).await.unwrap();
    let at = applied
        .iter()
        .position(|m| m.name() == "m20261230_000001_service_server")
        .unwrap();
    let steps = u32::try_from(applied.len() - at).unwrap();
    Migrator::down(&db, Some(steps)).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
}
