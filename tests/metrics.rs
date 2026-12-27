//! The metrics sampler over a fake cgroup and /proc tree.
mod support;

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};
use support::alone::Alone;

use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    engine::ContainerSpec,
    metrics::{self, Sampler},
    models::_entities::{apps, metrics as rows},
    settings::Settings,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait, QueryOrder};
use serial_test::serial;
use support::fake_engine::FakeEngine;

const PROC_STAT: &str = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\ncpu1 50 0 25 400 25 0 0 0 0 0\nintr 1\n";

#[test]
fn parsers_read_kernel_files() {
    assert_eq!(
        metrics::cpu_usage_usec("usage_usec 123456\nuser_usec 100000\n"),
        Some(123_456)
    );
    assert_eq!(
        metrics::mem_bytes("10240\n", "anon 1000\ninactive_file 2048\nactive_file 9\n"),
        Some(8192)
    );
    assert_eq!(metrics::mem_bytes("100\n", "inactive_file 500\n"), Some(0));
    // busy = user + nice + system + irq + softirq + steal; idle + iowait do not count.
    assert_eq!(metrics::host_cpu(PROC_STAT), Some((150, 1000, 2)));
    assert_eq!(
        metrics::meminfo("MemTotal:  1000 kB\nMemFree: 10 kB\nMemAvailable:   400 kB\n"),
        Some((1_024_000, 409_600))
    );
    assert_eq!(metrics::host_cpu("garbage"), None);
}

#[test]
fn cgroup_dir_finds_both_drivers() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("system.slice/docker-aaa.scope")).unwrap();
    std::fs::create_dir_all(root.path().join("docker/bbb")).unwrap();
    assert_eq!(
        metrics::cgroup_dir(root.path(), "aaa"),
        Some(root.path().join("system.slice/docker-aaa.scope"))
    );
    assert_eq!(
        metrics::cgroup_dir(root.path(), "bbb"),
        Some(root.path().join("docker/bbb"))
    );
    assert_eq!(metrics::cgroup_dir(root.path(), "ccc"), None);
}

#[test]
fn spark_scales_points_into_the_box() {
    assert_eq!(
        metrics::spark(
            &[Some(0.0), None, Some(50.0), Some(100.0)],
            100.0,
            30.0,
            10.0
        ),
        "0,10 20,5 30,0"
    );
    assert_eq!(metrics::spark(&[], 100.0, 30.0, 10.0), "");
}

#[test]
fn buckets_keep_the_peak() {
    let rows = [(0, 1.0), (5, 3.0), (10, 2.0), (25, 7.0)];
    assert_eq!(
        metrics::buckets(&rows, 0, 30, 3),
        vec![Some(3.0), Some(2.0), Some(7.0)]
    );
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn container(dir: &Path, usage: u64) {
    write(&dir.join("cpu.stat"), &format!("usage_usec {usage}\n"));
    write(&dir.join("memory.current"), "3072000\n");
    write(&dir.join("memory.stat"), "inactive_file 1024000\n");
}

#[tokio::test]
#[serial]
async fn a_tick_records_host_and_app_rows() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    let app = apps::ActiveModel {
        slug: Set("blog".into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&db)
    .await
    .unwrap();

    let root = tempfile::tempdir().unwrap();
    let settings = Settings {
        data_dir: root.path().into(),
        cgroup_root: root.path().join("cg"),
        proc_root: root.path().join("proc"),
        ..Settings::default()
    };
    let engine = FakeEngine::default();
    engine.add(ContainerSpec {
        name: "roolify-blog-1".into(),
        labels: BTreeMap::from([("roolify.app".into(), "blog".into())]),
        ..ContainerSpec::default()
    });
    // A container of an app that is not in the database is skipped.
    engine.add(ContainerSpec {
        name: "stray".into(),
        labels: BTreeMap::from([("roolify.app".into(), "gone".into())]),
        ..ContainerSpec::default()
    });
    let cg = settings.cgroup_root.join("docker/roolify-blog-1");
    container(&cg, 1_000_000);
    write(&settings.proc_root.join("stat"), PROC_STAT);
    write(
        &settings.proc_root.join("meminfo"),
        "MemTotal: 10000 kB\nMemAvailable: 7500 kB\n",
    );

    let mut s = Sampler::default();
    let t0 = Instant::now();
    // The first tick has nothing to compare CPU with, so it writes nothing.
    assert!(s
        .tick(&db, &engine, &settings, t0, 1000)
        .await
        .unwrap()
        .is_empty());

    // 1 s of CPU over 2 s on 2 CPUs is 25 % of the host.
    container(&cg, 2_000_000);
    write(
        &settings.proc_root.join("stat"),
        "cpu  200 0 50 1050 100 0 0 0 0 0\ncpu0 0\ncpu1 0\n",
    );
    let out = s
        .tick(&db, &engine, &settings, t0 + Duration::from_secs(2), 1002)
        .await
        .unwrap();
    assert_eq!(out.len(), 2);

    let all = rows::Entity::find()
        .order_by_asc(rows::Column::Id)
        .all(&db)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    let host = all.iter().find(|r| r.app_id.is_none()).unwrap();
    assert!((host.cpu - 25.0).abs() < 0.01, "host cpu {}", host.cpu);
    assert!((host.mem_pct - 25.0).abs() < 0.01);
    assert!(host.disk_pct.is_some_and(|d| (0.0..=100.0).contains(&d)));
    let blog = all.iter().find(|r| r.app_id == Some(app.id)).unwrap();
    assert_eq!(blog.at, 1002);
    assert!((blog.cpu - 25.0).abs() < 0.01, "app cpu {}", blog.cpu);
    assert_eq!(blog.mem, 2_048_000);
    assert!((blog.mem_pct - 20.0).abs() < 0.01);
    assert_eq!(blog.disk_pct, None);
}

#[tokio::test]
#[serial]
async fn prune_drops_rows_older_than_a_day() {
    let boot = boot_test::<App>().await.unwrap();
    let db = boot.app_context.db.clone();
    for at in [0, 100, 86_500] {
        rows::ActiveModel {
            at: Set(at),
            cpu: Set(1.0),
            mem: Set(1),
            mem_pct: Set(1.0),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }
    metrics::prune(&db, 86_500).await.unwrap();
    let left: Vec<i64> = rows::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.at)
        .collect();
    assert_eq!(left, vec![100, 86_500]);
}

#[test]
fn git_builds_need_1_gb_of_memory_and_20_gb_of_disk() {
    let gib = 1024 * 1024 * 1024;
    // The $4 droplet: 458 MiB usable, 8.7 GiB disk.
    assert!(!metrics::fits_builds(458 * 1024 * 1024, 8 * gib + gib / 2));
    // A 1 GB droplet reports a little under 1 GiB of memory.
    assert!(metrics::fits_builds(957 * 1024 * 1024, 24 * gib));
    assert!(!metrics::fits_builds(4 * gib, 9 * gib));
}

#[test]
fn memory_reads_in_mib_until_a_gib_then_in_gb() {
    const MIB: i64 = 1024 * 1024;
    assert_eq!(metrics::memory(512 * MIB), "512 MiB");
    assert_eq!(metrics::memory(1023 * MIB), "1023 MiB");
    assert_eq!(metrics::memory(1024 * MIB), "1.0 GB");
    assert_eq!(metrics::memory(6737 * MIB), "6.6 GB");
}

#[test]
fn host_memory_honors_a_cgroup_limit_below_the_machine() {
    const GIB: u64 = 1024 * 1024 * 1024;
    let meminfo = "MemTotal:       12303608 kB\nMemFree: 1 kB\nMemAvailable:    5404000 kB\n";
    let machine = (12_303_608 * 1024, (12_303_608 - 5_404_000) * 1024);
    // A VM's root has no limit: the machine's numbers.
    assert_eq!(
        metrics::host_memory(meminfo, None, None, None),
        Some(machine)
    );
    assert_eq!(
        metrics::host_memory(meminfo, Some("max\n"), Some("1\n"), Some("")),
        Some(machine)
    );
    // A 1 GiB container: its limit and what it uses, page cache aside.
    let used = 600 * 1024 * 1024;
    let current = (used + 100 * 1024 * 1024).to_string();
    assert_eq!(
        metrics::host_memory(
            meminfo,
            Some("1073741824\n"),
            Some(&current),
            Some("inactive_file 104857600\n")
        ),
        Some((GIB, used))
    );
    // Never above the total.
    assert_eq!(
        metrics::host_memory(
            meminfo,
            Some("1073741824\n"),
            Some("2147483648\n"),
            Some("")
        ),
        Some((GIB, GIB))
    );
}

#[test]
fn smooth_draws_a_curve_through_every_point() {
    let d = metrics::smooth(&[(0.0, 10.0), (5.0, 0.0), (10.0, 10.0)]);
    assert!(d.starts_with("M0,10"), "{d}");
    assert_eq!(d.matches(" C").count(), 2, "{d}");
    assert_eq!(metrics::smooth(&[]), "");
}

async fn row(
    db: &sea_orm::DatabaseConnection,
    at: i64,
    app_id: Option<i64>,
    cpu: f64,
    mem_mib: i64,
    pct: f64,
) {
    rows::ActiveModel {
        at: Set(at),
        app_id: Set(app_id),
        cpu: Set(cpu),
        mem: Set(mem_mib * 1024 * 1024),
        mem_pct: Set(pct),
        disk_pct: Set(app_id.is_none().then_some(61.0)),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

#[tokio::test]
#[serial]
async fn host_gauges_split_the_number_and_name_the_busiest_apps() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let now = 1_000_000;
    let gib = 1024 * 1024 * 1024;
    // Before any app row: gauges, no bars.
    row(db, now - 30, None, 2.7, 412, 412.0 / 1024.0 * 100.0).await;
    let g = metrics::gauges(db, None, now, Some(25 * gib))
        .await
        .unwrap();
    assert!(g.iter().all(|g| g.bars.is_empty()));
    let mem = g.iter().find(|g| g.label == "Memory").unwrap();
    assert_eq!(
        (mem.num.as_str(), mem.unit.as_str(), mem.caption.as_str()),
        ("412", "MiB", "of 1.0 GB")
    );
    let disk = g.iter().find(|g| g.label == "Disk").unwrap();
    assert_eq!(
        (disk.num.as_str(), disk.unit.as_str(), disk.caption.as_str()),
        ("61", "%", "of 25 GB")
    );
    assert!(
        mem.line.starts_with('M') && mem.area.ends_with('Z'),
        "{} | {}",
        mem.line,
        mem.area
    );

    let mk = |slug: &'static str| apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    };
    let api = mk("api").insert_alone(db).await.unwrap();
    let web = mk("web").insert_alone(db).await.unwrap();
    row(db, now - 20, Some(api.id), 2.0, 300, 29.0).await;
    row(db, now - 20, Some(web.id), 5.0, 100, 10.0).await;
    let g = metrics::gauges(db, None, now, Some(25 * gib))
        .await
        .unwrap();
    let cpu = g.iter().find(|g| g.label == "CPU").unwrap();
    assert_eq!(
        cpu.bars
            .iter()
            .map(|b| b.label.as_str())
            .collect::<Vec<_>>(),
        ["web", "api"]
    );
    let mem = g.iter().find(|g| g.label == "Memory").unwrap();
    assert_eq!(mem.bars[0].label, "api");
    assert_eq!(mem.bars[0].value, "300 MiB");
}

#[test]
fn a_chart_with_one_sample_draws_a_flat_line_across() {
    let mut values = vec![None; 29];
    values.push(Some(50.0));
    let (line, area) = metrics::chart(&values, 100.0, 300.0, 74.0);
    assert!(line.starts_with("M0,37"), "{line}");
    assert!(line.contains("300,37"), "{line}");
    assert!(area.ends_with('Z'));
}

#[test]
fn a_curve_never_leaves_the_box_of_each_segment() {
    // A step and a gap: plain Catmull-Rom overshoots and hooks backwards.
    let pts = [(0.0, 74.0), (10.0, 0.0), (280.0, 74.0), (290.0, 74.0)];
    let d = metrics::smooth(&pts);
    let nums: Vec<f64> = d
        .split([' ', ',', 'M', 'C'])
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap())
        .collect();
    for xy in nums.chunks(2) {
        assert!(
            (0.0..=290.0).contains(&xy[0]),
            "x {} out of range in {d}",
            xy[0]
        );
        assert!(
            (0.0..=74.0).contains(&xy[1]),
            "y {} out of range in {d}",
            xy[1]
        );
    }
}

#[tokio::test]
#[serial]
async fn apps_on_a_server_are_sampled_through_its_docker() {
    use roolify::{
        deploy::Deps,
        engine::{Engine, Stats},
        servers::Connector,
    };
    use std::sync::Arc;
    use support::fake_connector::FakeConnector;

    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let db = &ctx.db;
    let local = FakeEngine::default();
    ctx.shared_store
        .insert::<Arc<dyn Engine>>(Arc::new(local.clone()));
    let connector = FakeConnector::default();
    ctx.shared_store
        .insert::<Arc<dyn Connector>>(Arc::new(connector.clone()));
    let mk = |slug: &'static str| apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    };
    let api = mk("api").insert_alone(db).await.unwrap();
    let s = place(&ctx, &api).await;

    let remote = connector.engine(s.id);
    let labels = BTreeMap::from([("roolify.app".into(), "api".into())]);
    remote.add(ContainerSpec {
        name: "roolify-api-1".into(),
        labels: labels.clone(),
        ..ContainerSpec::default()
    });
    // A container of an App that runs elsewhere is not this server's.
    let web = mk("web").insert_alone(db).await.unwrap();
    remote.add(ContainerSpec {
        name: "roolify-web-1".into(),
        labels: BTreeMap::from([("roolify.app".into(), "web".into())]),
        ..ContainerSpec::default()
    });
    let mib = 1024 * 1024;
    remote.set_memory_total(1024 * mib);
    let stats = |cpu: u64, system: u64| Stats {
        cpu_ns: cpu,
        system_ns: system,
        mem: 256 * mib,
    };
    remote.set_stats("roolify-api-1", stats(1_000_000_000, 10_000_000_000));
    remote.set_stats("roolify-web-1", stats(1_000_000_000, 10_000_000_000));

    let deps = Deps::from_ctx(&ctx).unwrap();
    let mut sampler = Sampler::default();
    // The first tick has nothing to compare CPU with.
    assert!(sampler.tick_servers(&deps, 1000).await.unwrap().is_empty());
    // 1 s of CPU while the server's CPUs together ran 4 s: 25 % of it.
    remote.set_stats("roolify-api-1", stats(2_000_000_000, 14_000_000_000));
    remote.set_stats("roolify-web-1", stats(2_000_000_000, 14_000_000_000));
    let out = sampler.tick_servers(&deps, 1015).await.unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    let r = &out[0];
    assert_eq!(r.app_id, Some(api.id));
    assert!((r.cpu - 25.0).abs() < 0.01, "cpu {}", r.cpu);
    assert_eq!(r.mem, 256 * mib);
    assert!((r.mem_pct - 25.0).abs() < 0.01, "mem {}", r.mem_pct);
    assert_eq!(
        rows::Entity::find().all(db).await.unwrap().len(),
        1,
        "written"
    );
    assert!(local.calls().iter().all(|c| !c.contains("roolify-api-1")));

    // The App's card shows it; the panel host's names only its own Apps.
    let g = metrics::gauges(db, Some(api.id), 1020, None).await.unwrap();
    assert_eq!(g[0].num, "25.0");
    row(db, 1015, None, 1.0, 100, 10.0).await;
    row(db, 1015, Some(web.id), 1.0, 100, 10.0).await;
    let g = metrics::gauges(db, None, 1020, None).await.unwrap();
    let names: Vec<&str> = g[0].bars.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(names, ["web"]);

    assert!(sampler.unread().is_empty());

    // A server the panel cannot reach costs only its own rows, and its
    // Apps are unknown rather than quiet.
    connector.unreachable(s.id, "down");
    assert!(sampler.tick_servers(&deps, 1030).await.unwrap().is_empty());
    assert_eq!(sampler.unread(), &std::collections::HashSet::from([api.id]));
    connector.reachable(s.id);
    sampler.tick_servers(&deps, 1045).await.unwrap();
    assert!(sampler.unread().is_empty());
}

/// Put `app` on a new server, edge.
async fn place(
    ctx: &loco_rs::app::AppContext,
    app: &apps::Model,
) -> roolify::models::servers::Model {
    use roolify::models::{
        _entities::app_groups,
        servers::{self, NewServer},
    };
    let key = ctx
        .shared_store
        .get::<roolify::secrets::SecretKey>()
        .unwrap();
    let s = servers::create(
        &ctx.db,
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
    let mut g: app_groups::ActiveModel = app_groups::Entity::find_by_id(app.group_id.unwrap())
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    g.server_id = Set(Some(s.id));
    g.update(&ctx.db).await.unwrap();
    s
}

#[tokio::test]
#[serial]
async fn the_panel_hosts_tick_skips_apps_placed_on_a_server() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let app = apps::ActiveModel {
        slug: Set("api".into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    place(&ctx, &app).await;
    let root = tempfile::tempdir().unwrap();
    let settings = Settings {
        data_dir: root.path().into(),
        cgroup_root: root.path().join("cg"),
        proc_root: root.path().join("proc"),
        ..Settings::default()
    };
    // A container left on the panel host from before the App moved.
    let engine = FakeEngine::default();
    engine.add(ContainerSpec {
        name: "roolify-api-1".into(),
        labels: BTreeMap::from([("roolify.app".into(), "api".into())]),
        ..ContainerSpec::default()
    });
    let cg = settings.cgroup_root.join("docker/roolify-api-1");
    container(&cg, 1_000_000);
    write(&settings.proc_root.join("stat"), PROC_STAT);
    write(
        &settings.proc_root.join("meminfo"),
        "MemTotal: 10000 kB\nMemAvailable: 7500 kB\n",
    );
    let mut s = Sampler::default();
    let t0 = Instant::now();
    s.tick(&ctx.db, &engine, &settings, t0, 1000).await.unwrap();
    container(&cg, 2_000_000);
    write(
        &settings.proc_root.join("stat"),
        "cpu  200 0 50 1050 100 0 0 0 0 0\ncpu0 0\ncpu1 0\n",
    );
    let out = s
        .tick(
            &ctx.db,
            &engine,
            &settings,
            t0 + Duration::from_secs(2),
            1002,
        )
        .await
        .unwrap();
    assert!(out.iter().all(|r| r.app_id.is_none()), "{out:?}");
}

#[test]
fn docker_stats_leave_the_page_cache_out() {
    use bollard::models::{
        ContainerCpuStats, ContainerCpuUsage, ContainerMemoryStats, ContainerStatsResponse,
    };
    use roolify::engine::{stats_of, Stats};
    let read = |key: &str| ContainerStatsResponse {
        cpu_stats: Some(ContainerCpuStats {
            cpu_usage: Some(ContainerCpuUsage {
                total_usage: Some(7),
                ..Default::default()
            }),
            system_cpu_usage: Some(70),
            ..Default::default()
        }),
        memory_stats: Some(ContainerMemoryStats {
            usage: Some(1000),
            stats: Some(std::collections::HashMap::from([(key.to_string(), 400)])),
            ..Default::default()
        }),
        ..Default::default()
    };
    let want = Some(Stats {
        cpu_ns: 7,
        system_ns: 70,
        mem: 600,
    });
    // cgroup v2, then v1.
    assert_eq!(stats_of(&read("inactive_file")), want);
    assert_eq!(stats_of(&read("total_inactive_file")), want);
    // A stopped container reads with no counters.
    assert_eq!(stats_of(&ContainerStatsResponse::default()), None);
}
