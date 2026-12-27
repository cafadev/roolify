//! Dump imports against an in-memory bucket and a dumper that records what
//! it loads. No network: URLs are only checked, never fetched.

mod support;

use std::{io::Write, sync::Arc, time::Duration};
use support::alone::Alone;

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::{self, Dumper, Restoring, TestStore},
    dump_import::{self as import, Format, Import, Source},
    models::{
        _entities::{app_groups, apps, deployments, dump_imports},
        servers::{self, NewServer},
    },
    servers::Connector,
    settings::Settings,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;
use support::{fake_connector::FakeConnector, fake_dumper::FakeDumper};

struct World {
    ctx: AppContext,
    op: opendal::Operator,
    dumper: FakeDumper,
}

async fn world() -> World {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    ctx.shared_store.insert(TestStore(op.clone()));
    let dumper = FakeDumper::default();
    ctx.shared_store
        .insert::<Arc<dyn Dumper>>(Arc::new(dumper.clone()));
    World { ctx, op, dumper }
}

/// A live component of `kind` named `slug`, in container roolify-<slug>-1.
async fn live(ctx: &AppContext, slug: &str, kind: &str) -> apps::Model {
    let app = apps::ActiveModel {
        slug: Set(slug.into()),
        kind: Set(kind.into()),
        image: Set("img".into()),
        port: Set(5432),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("img".into()),
        container_name: Set(Some(format!("roolify-{slug}-1"))),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap()
}

fn gz(body: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(body).unwrap();
    e.finish().unwrap()
}

async fn upload(w: &World, app: &apps::Model, body: &[u8]) -> dump_imports::Model {
    let mut job = Import::begin(&w.ctx, app, Source::Upload("dump.sql".into()))
        .await
        .unwrap();
    // In two chunks, as a request body arrives.
    let (a, b) = body.split_at(body.len() / 2);
    let received = async {
        job.receive(a).await?;
        job.receive(b).await
    }
    .await;
    job.run(&w.ctx, received).await.unwrap()
}

fn cap_at_one_mib(ctx: &AppContext) {
    let mut s = ctx.shared_store.get::<Settings>().unwrap();
    s.import_max_mb = 1;
    ctx.shared_store.insert(s);
}

#[tokio::test]
async fn a_url_must_be_https_and_reach_only_public_addresses() {
    for refused in [
        "http://203.0.113.9/d.sql",
        "ftp://example.com/d.sql",
        "not a url",
        "https://127.0.0.1/d.sql",
        "https://10.1.2.3/d.sql",
        "https://172.16.0.1/d.sql",
        "https://192.168.1.10/d.sql",
        "https://169.254.169.254/latest/meta-data",
        "https://100.64.0.1/d.sql",
        "https://0.0.0.0/d.sql",
        "https://[::1]/d.sql",
        "https://[fe80::1]/d.sql",
        "https://[fd00::1]/d.sql",
        "https://[::ffff:127.0.0.1]/d.sql",
        "https://[64:ff9b::a00:1]/d.sql",
        "https://[fec0::1]/d.sql",
        // Resolves without the network, to loopback.
        "https://localhost/d.sql",
    ] {
        let err = import::url_source(refused).await;
        assert!(
            matches!(err, Err(loco_rs::Error::BadRequest(_))),
            "{refused} was let through"
        );
    }
    let ok =
        import::url_source("https://user:pw@1.1.1.1:8443/dumps/app.sql.gz?X-Amz-Signature=s3cr3t")
            .await
            .unwrap();
    // The label never carries the signature or the password.
    assert_eq!(ok.label(), "https://1.1.1.1:8443/dumps/app.sql.gz");
    let Source::Url { addrs, .. } = ok else {
        panic!("a URL source")
    };
    assert_eq!(addrs, ["1.1.1.1:8443".parse().unwrap()]);
    assert!(import::public("2606:4700::1111".parse().unwrap()));
    assert!(!import::public("2001:db8::1".parse().unwrap()));
}

#[test]
fn a_bucket_key_cannot_climb_out() {
    assert!(import::bucket_source("dumps/app.sql").is_ok());
    for bad in ["", "  ", "dumps/", "../secret", "a/../../b"] {
        assert!(import::bucket_source(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_dump_is_known_by_its_first_bytes() {
    assert_eq!(import::sniff(&gz(b"x")).unwrap(), Format::Gzip);
    assert_eq!(import::sniff(b"PGDMP\x01\x0e").unwrap(), Format::PgCustom);
    assert_eq!(
        import::sniff(&[0x6d, 0xe2, 0x99, 0x81, 1]).unwrap(),
        Format::MongoArchive
    );
    assert_eq!(
        import::sniff(b"-- PostgreSQL database dump\nCREATE TABLE t();").unwrap(),
        Format::Sql
    );
    assert!(import::sniff(b"PK\x03\x04rest").is_err());
    // Binary or UTF-16 is not a SQL dump.
    assert!(import::sniff(b"\x00\x01\x02garbage").is_err());
    assert!(import::sniff(b"\xff\xfeC\x00R\x00").is_err());
    assert_eq!(
        import::sniff("-- caf\u{e9}\r\n\tINSERT 'x';\n".as_bytes()).unwrap(),
        Format::Sql
    );
    let mut tar = vec![0u8; 512];
    tar[257..262].copy_from_slice(b"ustar");
    assert!(import::sniff(&tar).is_err());
}

#[test]
fn each_engine_loads_only_what_its_client_reads() {
    let s = |k, f| import::script(k, f);
    assert!(s("postgres", Format::Sql)
        .unwrap()
        .starts_with("psql -q -v ON_ERROR_STOP=1 --single-transaction"));
    assert!(s("postgres", Format::PgCustom)
        .unwrap()
        .starts_with("pg_restore --single-transaction --clean --if-exists --no-owner"));
    assert!(s("mysql", Format::Sql)
        .unwrap()
        .contains("$MYSQL_ROOT_PASSWORD"));
    assert!(s("mariadb", Format::Sql).unwrap().starts_with("mariadb "));
    assert!(s("mongodb", Format::MongoArchive)
        .unwrap()
        .starts_with("mongorestore"));
    assert_eq!(s("mysql", Format::PgCustom), None);
    assert_eq!(s("mongodb", Format::Sql), None);
    assert_eq!(s("postgres", Format::MongoArchive), None);
}

#[tokio::test]
#[serial]
async fn a_gzipped_upload_is_unpacked_and_loaded_in_the_database_container() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let row = upload(&w, &db, &gz(b"CREATE TABLE t(id int);")).await;
    assert_eq!(row.status, "done", "{:?}", row.error);
    assert_eq!(row.source, "upload dump.sql");
    assert_eq!(
        w.dumper.calls(),
        [format!(
            "load roolify-db-1 {} CREATE TABLE t(id int);",
            import::script("postgres", Format::Sql).unwrap()
        )]
    );
    for step in [
        "Received",
        "Unpacking gzip",
        "Loading a plain SQL dump into roolify-db-1 with psql",
        "Done.",
    ] {
        assert!(row.log.contains(step), "{step} in {}", row.log);
    }
    // Nothing stays on disk, and the component is free again.
    let settings = w.ctx.shared_store.get::<Settings>().unwrap();
    assert!(!settings
        .data_dir
        .join("imports")
        .join(row.id.to_string())
        .exists());
    assert!(Restoring::begin(db.id).is_some());
}

#[tokio::test]
#[serial]
async fn a_storage_object_loads_as_it_is_and_roolify_backups_are_never_read() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    w.op.write("dumps/plain.dump", b"PGDMP plain".to_vec())
        .await
        .unwrap();
    let job = Import::begin(
        &w.ctx,
        &db,
        import::bucket_source("dumps/plain.dump").unwrap(),
    )
    .await
    .unwrap();
    let row = job.run(&w.ctx, Ok(())).await.unwrap();
    assert_eq!(row.status, "done", "{:?}", row.error);
    assert!(w.dumper.calls()[0].ends_with("PGDMP plain"));
    assert!(w.dumper.calls()[0].contains("pg_restore"));

    // Another component's backup, the panel's, or one copied elsewhere:
    // refused, never decrypted.
    let src = live(&w.ctx, "prod", "postgres").await;
    let j = roolify::controllers::backups::job_for(&w.ctx.db, Some(src.id))
        .await
        .unwrap();
    let b = backup::run(&w.ctx, &j).await.unwrap();
    for key in [
        format!("{}dump", b.prefix),
        "roolify/panel/1/roolify.db".into(),
        "/roolify/prod/1/dump".into(),
        "./roolify/prod/1/dump".into(),
        "dumps//roolify/x".into(),
    ] {
        assert!(import::bucket_source(&key).is_err(), "{key}");
    }
    // The backup's first object (the whole dump, or its first part).
    let first =
        w.op.list_with(&b.prefix)
            .recursive(true)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.path().to_string())
            .filter(|p| !p.ends_with('/'))
            .min()
            .unwrap();
    let sealed = w.op.read(&first).await.unwrap();
    w.op.write("dumps/moved.dump", sealed).await.unwrap();
    let job = Import::begin(
        &w.ctx,
        &db,
        import::bucket_source("dumps/moved.dump").unwrap(),
    )
    .await
    .unwrap();
    let row = job.run(&w.ctx, Ok(())).await.unwrap();
    assert_eq!(row.status, "failed");
    assert!(row
        .error
        .unwrap()
        .starts_with("Use Restore for Roolify backups"));
    assert_eq!(w.dumper.calls().len(), 2, "only the backup's own dump ran");
}

#[tokio::test]
#[serial]
async fn a_dump_past_the_limit_is_refused_also_once_unpacked() {
    let w = world().await;
    cap_at_one_mib(&w.ctx);
    let db = live(&w.ctx, "db", "postgres").await;
    let big = vec![b'-'; 1024 * 1024 + 1];
    let row = upload(&w, &db, &big).await;
    assert_eq!(row.status, "failed");
    assert!(row.error.unwrap().contains("larger than the 1 MB"));

    // A small gzip that unpacks past the limit.
    let bomb = gz(&big);
    assert!(bomb.len() < 64 * 1024);
    let row = upload(&w, &db, &bomb).await;
    assert_eq!(row.status, "failed");
    assert!(row.error.unwrap().contains("larger than the 1 MB"));

    w.op.write("big.sql", big).await.unwrap();
    let job = Import::begin(&w.ctx, &db, import::bucket_source("big.sql").unwrap())
        .await
        .unwrap();
    let row = job.run(&w.ctx, Ok(())).await.unwrap();
    assert!(row.error.unwrap().contains("larger than the 1 MB"));
    assert!(w.dumper.calls().is_empty(), "nothing was loaded");
}

#[tokio::test]
#[serial]
async fn a_dump_its_engine_cannot_read_fails_before_loading() {
    let w = world().await;
    let db = live(&w.ctx, "mongo", "mongodb").await;
    let row = upload(&w, &db, b"CREATE TABLE t();").await;
    assert_eq!(row.status, "failed");
    assert_eq!(
        row.error.as_deref(),
        Some("A plain SQL dump does not load into MongoDB.")
    );
    let row = upload(&w, &db, b"PK\x03\x04zip").await;
    assert!(row.error.unwrap().contains("zip"));
    assert!(w.dumper.calls().is_empty());
}

#[tokio::test]
#[serial]
async fn only_a_running_dumped_database_takes_an_import() {
    let w = world().await;
    let redis = live(&w.ctx, "cache", "redis").await;
    let err = Import::begin(&w.ctx, &redis, Source::Upload("d".into()))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("Only Postgres"));
    let mut idle: apps::ActiveModel = live(&w.ctx, "idle", "mysql").await.into();
    idle.current_deployment_id = Set(None);
    let idle = idle.update(&w.ctx.db).await.unwrap();
    let err = Import::begin(&w.ctx, &idle, Source::Upload("d".into()))
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("not running"));
    assert!(dump_imports::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[serial]
async fn an_import_holds_the_component_and_never_runs_beside_a_restore() {
    let w = world().await;
    let db = live(&w.ctx, "db", "mysql").await;
    let restore = Restoring::begin(db.id).unwrap();
    let err = Import::begin(&w.ctx, &db, Source::Upload("d".into()))
        .await
        .err()
        .unwrap();
    assert!(err
        .to_string()
        .contains("A restore or import is already running for db."));
    drop(restore);

    let hold = Arc::new(tokio::sync::Notify::new());
    *w.dumper.hold.lock().unwrap() = Some(hold.clone());
    let mut job = Import::begin(&w.ctx, &db, Source::Upload("d".into()))
        .await
        .unwrap();
    job.receive(b"CREATE DATABASE app;").await.unwrap();
    let id = job.id();
    job.spawn(&w.ctx, Ok(()));
    // While it loads: no restore, no second import, and no deploy can take
    // the component.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(Restoring::begin(db.id).is_none());
    assert!(Import::begin(&w.ctx, &db, Source::Upload("d".into()))
        .await
        .is_err());
    assert!(
        tokio::time::timeout(Duration::from_millis(200), roolify::runtime::hold(&[db.id]))
            .await
            .is_err(),
        "the load holds the component lock"
    );
    let running = dump_imports::Entity::find_by_id(id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(running.status, "running");
    assert!(running
        .log
        .contains("Loading a plain SQL dump into roolify-db-1 with mysql"));
    hold.notify_one();
    for _ in 0..100 {
        let r = dump_imports::Entity::find_by_id(id)
            .one(&w.ctx.db)
            .await
            .unwrap()
            .unwrap();
        if r.status != "running" {
            assert_eq!(r.status, "done", "{:?}", r.error);
            assert!(Restoring::begin(db.id).is_some());
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the import never finished");
}

#[tokio::test]
#[serial]
async fn a_failed_load_says_why_and_a_restart_fails_what_was_running() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    *w.dumper.fail.lock().unwrap() = true;
    let row = upload(&w, &db, b"select 1;").await;
    assert_eq!(row.status, "failed");
    assert!(row.log.contains("Failed: pg_dump: connection refused"));

    let id = dump_imports::ActiveModel {
        app_id: Set(db.id),
        source: Set("upload d".into()),
        status: Set("running".into()),
        log: Set(String::new()),
        ..Default::default()
    }
    .insert(&w.ctx.db)
    .await
    .unwrap()
    .id;
    import::sweep(&w.ctx).await;
    let r = dump_imports::Entity::find_by_id(id)
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.status, "failed");
    assert_eq!(
        r.error.as_deref(),
        Some("the panel stopped during the import")
    );

    // A component's imports go with it.
    backup::forget_app(&w.ctx.db, db.id).await.unwrap();
    assert!(dump_imports::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
#[serial]
async fn a_database_on_a_server_loads_through_its_docker() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    let connector = FakeConnector::default();
    w.ctx
        .shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let key = w
        .ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let s = servers::create(
        &w.ctx.db,
        &key,
        &NewServer {
            name: "edge".into(),
            host: "203.0.113.7".into(),
            port: 22,
            user: "root".into(),
        },
        "-----BEGIN OPENSSH PRIVATE KEY-----\nsecret\n",
        "ssh-ed25519 AAAA roolify",
    )
    .await
    .unwrap();
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(db.group_id.unwrap())
        .one(&w.ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(s.id));
    g.update(&w.ctx.db).await.unwrap();

    let row = upload(&w, &db, b"select 1;").await;
    assert_eq!(row.status, "done", "{:?}", row.error);
    assert!(
        w.dumper.calls()[0].ends_with(&format!("select 1; on fake://{}", s.id)),
        "{:?}",
        w.dumper.calls()
    );

    // An unreachable server fails the import; the panel host's Docker is
    // never asked instead.
    connector.unreachable(s.id, "connection refused");
    let row = upload(&w, &db, b"select 2;").await;
    assert_eq!(row.status, "failed");
    assert!(row.error.unwrap().contains("could not reach server edge"));
    assert_eq!(w.dumper.calls().len(), 1);
}

// Container-to-container copy.

use roolify::import::copy::{self, SourceDb};

fn foreign(w: &World, list: &[(&str, &str)]) {
    *w.dumper.foreign.lock().unwrap() = list
        .iter()
        .map(|(n, i)| ((*n).to_string(), (*i).to_string()))
        .collect();
}

#[test]
fn a_source_is_known_by_its_official_image() {
    for (image, want) in [
        ("postgres:16-alpine", Some(("postgres", "16-alpine"))),
        ("docker.io/library/mongo:7", Some(("mongodb", "7"))),
        ("mysql", Some(("mysql", "latest"))),
        ("mariadb:11@sha256:abc", Some(("mariadb", "11"))),
        ("redis:7.2", Some(("redis", "7.2"))),
        ("bitnami/postgresql:16", None),
        ("ghcr.io/coollabsio/coolify:4", None),
        ("localhost:5000/postgres", None),
    ] {
        let got = copy::engine_of(image);
        assert_eq!(got.as_ref().map(|(k, v)| (*k, v.as_str())), want, "{image}");
    }
    for kind in ["postgres", "mysql", "mariadb", "mongodb"] {
        assert!(copy::scripts(kind).is_some(), "{kind}");
    }
    assert!(copy::scripts("redis").is_none());
    // System schemas stay behind: the target keeps its own users.
    assert!(copy::scripts("mysql")
        .unwrap()
        .0
        .contains("grep -Ev '^(mysql|"));
    assert!(copy::scripts("mongodb")
        .unwrap()
        .1
        .contains("--nsExclude='admin.*'"));
}

#[tokio::test]
#[serial]
async fn sources_are_the_database_containers_roolify_does_not_manage() {
    let w = world().await;
    foreign(
        &w,
        &[
            ("x9k2", "postgres:15"),
            ("coolify-proxy", "traefik:v3"),
            ("a1b2", "redis:7"),
            ("bad;name", "postgres:15"),
        ],
    );
    w.dumper
        .probes
        .lock()
        .unwrap()
        .insert("x9k2".into(), "5|2".into());
    let found = copy::sources(&w.ctx, None).await.unwrap();
    assert_eq!(
        found,
        vec![
            SourceDb {
                container: "a1b2".into(),
                engine: "redis".into(),
                version: "7".into(),
                guess_name: "a1b2".into(),
                bytes: 0,
                others: 0
            },
            SourceDb {
                container: "x9k2".into(),
                engine: "postgres".into(),
                version: "15".into(),
                guess_name: "x9k2".into(),
                bytes: 5,
                others: 2
            },
        ]
    );
    assert!(copy::sources(&w.ctx, Some(999)).await.is_err());
}

#[tokio::test]
#[serial]
async fn a_copy_pipes_the_source_into_the_target_under_its_claim() {
    let w = world().await;
    let mut db = live(&w.ctx, "db", "postgres").await;
    db.image = "postgres:17".into();
    foreign(&w, &[("x9k2", "postgres:16")]);
    *w.dumper.piped.lock().unwrap() = 2048;

    let job = copy::begin(&w.ctx, "x9k2", &db, false).await.unwrap();
    // No restore or second copy beside it.
    assert!(Restoring::begin(db.id).is_none());
    assert!(copy::begin(&w.ctx, "x9k2", &db, false).await.is_err());
    let row = job.run(&w.ctx, Ok(())).await.unwrap();
    assert_eq!(row.status, "done", "{:?}", row.error);
    assert_eq!(row.source, "container x9k2");
    assert!(
        row.log
            .contains("Copying x9k2 into roolify-db-1 with pg_dump"),
        "{}",
        row.log
    );
    assert!(row.log.contains("Copied 2.0 KB."), "{}", row.log);
    let calls = w.dumper.calls();
    assert!(calls[0].starts_with("pipe x9k2 [pg_dump -Fc"), "{calls:?}");
    assert!(calls[0].contains("-> roolify-db-1 [pg_restore --single-transaction"));
    assert!(Restoring::begin(db.id).is_some());

    let report = copy::copy_into(&w.ctx, "x9k2", db.id).await.unwrap();
    assert!(report.log.contains("Done."));
}

#[tokio::test]
#[serial]
async fn a_copy_is_refused_unless_engine_server_and_target_fit() {
    let w = world().await;
    let mut pg = live(&w.ctx, "pg", "postgres").await;
    pg.image = "postgres:15".into();
    let my = live(&w.ctx, "my", "mysql").await;
    let cache = live(&w.ctx, "cache", "redis").await;
    foreign(&w, &[("x9k2", "postgres:16"), ("m1", "mysql:8")]);
    for (src, target, says) in [
        ("nope", &pg, "No database container named nope"),
        ("x;rm", &pg, "Give the name of a container"),
        ("m1", &pg, "a copy needs the same engine"),
        ("x9k2", &my, "a copy needs the same engine"),
        ("x9k2", &pg, "copy into Postgres 16 or newer"),
        ("x9k2", &cache, "Only Postgres, MySQL"),
    ] {
        let Err(e) = copy::begin(&w.ctx, src, target, false).await else {
            panic!("{src} -> {} was let through", target.slug);
        };
        let why = import::message(&e);
        assert!(why.contains(says), "{src} -> {}: {why}", target.slug);
    }
    assert!(dump_imports::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap()
        .is_empty());
    assert!(!w.dumper.calls().iter().any(|c| c.starts_with("pipe")));

    // A dump that is empty or fails is a failed copy that says why.
    let row = copy::begin(&w.ctx, "m1", &my, false)
        .await
        .unwrap()
        .run(&w.ctx, Ok(()))
        .await
        .unwrap();
    assert_eq!(row.status, "failed");
    assert_eq!(row.error.as_deref(), Some("The dump of m1 was empty."));
    *w.dumper.piped.lock().unwrap() = 10;
    *w.dumper.fail.lock().unwrap() = true;
    let err = copy::copy_into(&w.ctx, "m1", my.id).await;
    assert!(err.is_err());
}

#[tokio::test]
#[serial]
async fn a_copy_past_the_limit_stops() {
    let w = world().await;
    cap_at_one_mib(&w.ctx);
    let db = live(&w.ctx, "db", "mongodb").await;
    foreign(&w, &[("mg", "mongo:7")]);
    *w.dumper.piped.lock().unwrap() = 2 << 20;
    let err = copy::copy_into(&w.ctx, "mg", db.id).await.unwrap_err();
    let why = import::message(&err);
    assert!(why.contains("past the import limit"), "{why}");
    assert!(why.contains("db may now hold part of the copy"), "{why}");
}

#[tokio::test]
#[serial]
async fn two_concurrent_copies_into_one_target_run_only_one() {
    let w = world().await;
    let db = live(&w.ctx, "db", "postgres").await;
    foreign(&w, &[("x9k2", "postgres:16")]);
    *w.dumper.piped.lock().unwrap() = 10;
    let gate = Arc::new(tokio::sync::Notify::new());
    *w.dumper.hold.lock().unwrap() = Some(gate.clone());
    let (a, b) = (w.ctx.clone(), w.ctx.clone());
    let first = tokio::spawn(async move { copy::copy_into(&a, "x9k2", db.id).await });
    // Let the first copy claim the target and wait inside its pipe.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = copy::copy_into(&b, "x9k2", db.id).await.unwrap_err();
    assert!(import::message(&second).contains("already running for db"));
    gate.notify_one();
    first.await.unwrap().unwrap();
    let pipes = w
        .dumper
        .calls()
        .iter()
        .filter(|c| c.starts_with("pipe"))
        .count();
    assert_eq!(pipes, 1);
    assert_eq!(
        dump_imports::Entity::find()
            .all(&w.ctx.db)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[serial]
async fn a_copy_into_a_database_with_data_needs_replace_and_a_large_source_is_refused() {
    let w = world().await;
    cap_at_one_mib(&w.ctx);
    let db = live(&w.ctx, "db", "mysql").await;
    foreign(&w, &[("m1", "mysql:8"), ("big", "mysql:8")]);
    w.dumper
        .probes
        .lock()
        .unwrap()
        .insert("roolify-db-1".into(), "3".into());
    w.dumper
        .probes
        .lock()
        .unwrap()
        .insert("big".into(), format!("{}", 3 << 20));
    *w.dumper.piped.lock().unwrap() = 10;

    let why = import::message(&copy::begin(&w.ctx, "m1", &db, false).await.err().unwrap());
    assert!(why.contains("db already holds data"), "{why}");
    let why = import::message(&copy::begin(&w.ctx, "big", &db, true).await.err().unwrap());
    assert!(why.contains("past the 1 MB import limit"), "{why}");
    assert!(dump_imports::Entity::find()
        .all(&w.ctx.db)
        .await
        .unwrap()
        .is_empty());

    let row = copy::begin(&w.ctx, "m1", &db, true)
        .await
        .unwrap()
        .run(&w.ctx, Ok(()))
        .await
        .unwrap();
    assert_eq!(row.status, "done", "{:?}", row.error);
}
