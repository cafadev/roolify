//! CPU, RAM and disk for the host and each app. A sampler reads cgroup v2
//! and /proc every 15 s and keeps 24 h of rows in SQLite.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::{
    engine::Engine,
    models::_entities::{apps, metrics as rows},
    settings::Settings,
};

pub const INTERVAL: Duration = Duration::from_secs(15);
pub const KEEP_SECS: i64 = 24 * 3600;
const LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// The value of `key` in a "key value" per line file.
fn field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        if k == key {
            v.trim().parse().ok()
        } else {
            None
        }
    })
}

/// Total CPU time from a cgroup's `cpu.stat`.
#[must_use]
pub fn cpu_usage_usec(cpu_stat: &str) -> Option<u64> {
    field(cpu_stat, "usage_usec")
}

/// Memory in use the way `docker stats` counts it: the page cache the kernel
/// can drop (inactive files) does not count.
#[must_use]
pub fn mem_bytes(current: &str, stat: &str) -> Option<u64> {
    let current: u64 = current.trim().parse().ok()?;
    Some(current.saturating_sub(field(stat, "inactive_file").unwrap_or(0)))
}

/// `(busy, total, cpus)` from /proc/stat: jiffies on the aggregate line,
/// where idle and iowait are not busy, and the count of `cpuN` lines.
#[must_use]
pub fn host_cpu(proc_stat: &str) -> Option<(u64, u64, u64)> {
    let first = proc_stat.lines().next()?.strip_prefix("cpu ")?;
    let v: Vec<u64> = first
        .split_whitespace()
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if v.len() < 5 {
        return None;
    }
    let total: u64 = v.iter().sum();
    let cpus = proc_stat
        .lines()
        .filter(|l| {
            l.strip_prefix("cpu")
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count();
    Some((total - v[3] - v[4], total, (cpus as u64).max(1)))
}

/// `(total, available)` bytes from /proc/meminfo.
#[must_use]
pub fn meminfo(text: &str) -> Option<(u64, u64)> {
    let kb = |key: &str| {
        text.lines().find_map(|l| {
            let rest = l.strip_prefix(key)?.strip_prefix(':')?;
            rest.trim()
                .trim_end_matches("kB")
                .trim()
                .parse::<u64>()
                .ok()
        })
    };
    Some((kb("MemTotal")? * 1024, kb("MemAvailable")? * 1024))
}

/// `(total, used)` bytes of the server. Inside a container with a memory
/// limit below the machine's (the dev stack's 1 GB droplet, an LXC), the
/// limit is the server: its total is `memory.max`, its use the cgroup's,
/// page cache aside. A VM's root cgroup has no limit file.
#[must_use]
pub fn host_memory(
    meminfo_text: &str,
    cgroup_max: Option<&str>,
    cgroup_current: Option<&str>,
    cgroup_stat: Option<&str>,
) -> Option<(u64, u64)> {
    let (total, avail) = meminfo(meminfo_text)?;
    let limit = cgroup_max
        .and_then(|m| m.trim().parse::<u64>().ok())
        .filter(|m| *m < total);
    if let (Some(limit), Some(current)) = (limit, cgroup_current) {
        let used = mem_bytes(current, cgroup_stat.unwrap_or(""))?;
        return Some((limit, used.min(limit)));
    }
    Some((total, total.saturating_sub(avail)))
}

/// A container's cgroup under the systemd driver, else the cgroupfs one.
#[must_use]
pub fn cgroup_dir(root: &Path, id: &str) -> Option<PathBuf> {
    [
        root.join(format!("system.slice/docker-{id}.scope")),
        root.join("docker").join(id),
    ]
    .into_iter()
    .find(|p| p.is_dir())
}

/// Whether a host with `mem` bytes of memory and `disk` bytes of disk can
/// build from Git with room to spare: 1 GB of memory (a 1 GB server shows a
/// little less) and 20 GiB of disk. A Node build needs about 2.6 GB of cache
/// while it runs.
#[must_use]
pub fn fits_builds(mem: u64, disk: u64) -> bool {
    const MIB: u64 = 1024 * 1024;
    mem >= 900 * MIB && disk >= 20 * 1024 * MIB
}

/// `(memory, disk)` totals in bytes for the host the panel runs on.
#[must_use]
pub fn host_capacity(settings: &Settings) -> Option<(u64, u64)> {
    let cg = |f: &str| std::fs::read_to_string(settings.cgroup_root.join(f)).ok();
    let mem = host_memory(
        &std::fs::read_to_string(settings.proc_root.join("meminfo")).ok()?,
        cg("memory.max").as_deref(),
        cg("memory.current").as_deref(),
        cg("memory.stat").as_deref(),
    )?
    .0;
    let s = rustix::fs::statvfs(&settings.data_dir)
        .or_else(|_| rustix::fs::statvfs("/"))
        .ok()?;
    Some((mem, s.f_blocks.saturating_mul(s.f_frsize)))
}

fn disk_pct(path: &Path) -> Option<f64> {
    let s = rustix::fs::statvfs(path).ok()?;
    let used = s.f_blocks.saturating_sub(s.f_bfree);
    let size = used + s.f_bavail;
    (size > 0).then(|| ratio(used, size))
}

#[allow(clippy::cast_precision_loss)]
fn ratio(part: u64, whole: u64) -> f64 {
    part as f64 / whole as f64 * 100.0
}

/// One series' values at one tick, as written to `metrics`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub app_id: Option<i64>,
    pub cpu: f64,
    pub mem: u64,
    pub mem_pct: f64,
    pub disk_pct: Option<f64>,
}

/// CPU percent needs two readings, so the sampler keeps the last one per
/// series. Only the sampler task owns it.
#[derive(Default)]
pub struct Sampler {
    host: Option<(u64, u64)>,
    containers: HashMap<String, (u64, Instant)>,
}

#[derive(Default)]
struct AppTotal {
    cpu: Option<f64>,
    mem: u64,
}

async fn read(path: PathBuf) -> Result<String> {
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| Error::string(&format!("{}: {e}", path.display())))
}

impl Sampler {
    /// Read every series, write the ones with a CPU delta, and return them.
    /// A container that vanished between the list and the read is skipped.
    ///
    /// # Errors
    /// When /proc is unreadable, Docker cannot list containers, or the
    /// database fails.
    pub async fn tick(
        &mut self,
        db: &DatabaseConnection,
        engine: &dyn Engine,
        settings: &Settings,
        now: Instant,
        at: i64,
    ) -> Result<Vec<Reading>> {
        let stat = read(settings.proc_root.join("stat")).await?;
        let (busy, total, cpus) =
            host_cpu(&stat).ok_or_else(|| Error::string("unreadable /proc/stat"))?;
        let cg = |f: &str| std::fs::read_to_string(settings.cgroup_root.join(f)).ok();
        let (mem_total, mem_used) = host_memory(
            &read(settings.proc_root.join("meminfo")).await?,
            cg("memory.max").as_deref(),
            cg("memory.current").as_deref(),
            cg("memory.stat").as_deref(),
        )
        .ok_or_else(|| Error::string("unreadable /proc/meminfo"))?;
        let mut out = Vec::new();
        if let Some((pb, pt)) = self.host.replace((busy, total)) {
            if total > pt {
                let used = mem_used;
                out.push(Reading {
                    app_id: None,
                    cpu: ratio(busy.saturating_sub(pb), total - pt),
                    mem: used,
                    mem_pct: ratio(used, mem_total),
                    disk_pct: disk_pct(&settings.data_dir),
                });
            }
        }
        let ids: HashMap<String, i64> = apps::Entity::find()
            .all(db)
            .await?
            .into_iter()
            .map(|a| (a.slug, a.id))
            .collect();
        // Docker being down or slow costs this tick its app rows, not the
        // host row, and not the sampler task.
        let listed = match tokio::time::timeout(LIST_TIMEOUT, engine.running_apps()).await {
            Ok(Ok(l)) => Some(l),
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "could not list app containers");
                None
            }
            Err(_) => {
                tracing::warn!("listing app containers timed out");
                None
            }
        };
        let mut totals: BTreeMap<i64, AppTotal> = BTreeMap::new();
        let mut seen = HashMap::new();
        for (cid, slug) in listed.clone().unwrap_or_default() {
            let Some(&app_id) = ids.get(&slug) else {
                continue;
            };
            let Some((usage, mem)) = container(&settings.cgroup_root, &cid).await else {
                continue;
            };
            let t = totals.entry(app_id).or_default();
            t.mem += mem;
            if let Some(&(pu, pi)) = self.containers.get(&cid) {
                #[allow(clippy::cast_precision_loss)]
                let wall = now.duration_since(pi).as_micros() as f64 * cpus as f64;
                if wall > 0.0 && usage >= pu {
                    #[allow(clippy::cast_precision_loss)]
                    let pct = (usage - pu) as f64 / wall * 100.0;
                    *t.cpu.get_or_insert(0.0) += pct;
                }
            }
            seen.insert(cid, (usage, now));
        }
        if listed.is_some() {
            self.containers = seen;
        }
        out.extend(totals.into_iter().filter_map(|(app_id, t)| {
            Some(Reading {
                app_id: Some(app_id),
                cpu: t.cpu?,
                mem: t.mem,
                mem_pct: ratio(t.mem, mem_total),
                disk_pct: None,
            })
        }));
        if !out.is_empty() {
            rows::Entity::insert_many(out.iter().map(|r| rows::ActiveModel {
                at: sea_orm::ActiveValue::Set(at),
                app_id: sea_orm::ActiveValue::Set(r.app_id),
                cpu: sea_orm::ActiveValue::Set(r.cpu),
                mem: sea_orm::ActiveValue::Set(i64::try_from(r.mem).unwrap_or(i64::MAX)),
                mem_pct: sea_orm::ActiveValue::Set(r.mem_pct),
                disk_pct: sea_orm::ActiveValue::Set(r.disk_pct),
                ..Default::default()
            }))
            .exec(db)
            .await?;
        }
        Ok(out)
    }
}

/// `(usage_usec, memory bytes)` of one container, or `None` when it is gone.
async fn container(root: &Path, id: &str) -> Option<(u64, u64)> {
    let dir = cgroup_dir(root, id)?;
    let cpu = read(dir.join("cpu.stat")).await.ok()?;
    let current = read(dir.join("memory.current")).await.ok()?;
    let stat = read(dir.join("memory.stat")).await.ok()?;
    Some((cpu_usage_usec(&cpu)?, mem_bytes(&current, &stat)?))
}

/// Delete rows older than 24 h.
///
/// # Errors
/// Database failure.
pub async fn prune(db: &DatabaseConnection, now: i64) -> Result<()> {
    rows::Entity::delete_many()
        .filter(rows::Column::At.lt(now - KEEP_SECS))
        .exec(db)
        .await?;
    Ok(())
}

/// Sample every 15 s for as long as the panel runs.
pub fn spawn_sampler(ctx: AppContext) {
    tokio::spawn(async move {
        let mut sampler = Sampler::default();
        let mut tick = tokio::time::interval(INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(e) = round(&ctx, &mut sampler).await {
                tracing::warn!(error = %e, "metrics tick failed");
            }
        }
    });
}

async fn round(ctx: &AppContext, sampler: &mut Sampler) -> Result<()> {
    let deps = crate::deploy::Deps::from_ctx(ctx)?;
    let at = chrono::Utc::now().timestamp();
    sampler
        .tick(
            &ctx.db,
            deps.engine.as_ref(),
            &deps.settings,
            Instant::now(),
            at,
        )
        .await?;
    // Each step stands alone: one failing must not skip the others.
    if let Err(e) = prune(&ctx.db, at).await {
        tracing::warn!(error = %e, "could not prune metrics");
    }
    if let Err(e) = crate::alerts::evaluate(&ctx.db, at).await {
        tracing::warn!(error = %e, "could not evaluate alerts");
    }
    crate::alerts::deliver(&ctx.db, &deps.settings, &deps.key, deps.notifier.as_ref()).await
}

/// The peak of each of `n` equal slices of `[since, now)`; `None` where a
/// slice has no rows.
#[must_use]
pub fn buckets(rows: &[(i64, f64)], since: i64, now: i64, n: usize) -> Vec<Option<f64>> {
    let mut out = vec![None; n];
    let span = (now - since).max(1);
    for &(at, v) in rows {
        let Ok(i) = usize::try_from((at - since) * i64::try_from(n).unwrap_or(1) / span) else {
            continue;
        };
        let slot = &mut out[i.min(n - 1)];
        *slot = Some(slot.map_or(v, |p: f64| p.max(v)));
    }
    out
}

/// An SVG `points` attribute drawing `values` in a `w` by `h` box, where
/// `max` reaches the top. Gaps are skipped.
#[must_use]
pub fn spark(values: &[Option<f64>], max: f64, w: f64, h: f64) -> String {
    let round = |x: f64| (x * 10.0).round() / 10.0;
    #[allow(clippy::cast_precision_loss)]
    let step = w / (values.len().max(2) - 1) as f64;
    values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            #[allow(clippy::cast_precision_loss)]
            let x = i as f64 * step;
            let y = h - (*v)?.clamp(0.0, max) / max * h;
            Some(format!("{},{}", round(x), round(y)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One tile: the latest value and the last hour as a sparkline.
#[derive(Debug, Clone, Serialize)]
pub struct Gauge {
    pub label: &'static str,
    pub value: String,
    pub spark: String,
    /// The latest sample is over a minute old: the series stopped.
    pub stale: bool,
}

const HOUR: i64 = 3600;

/// Memory as people read it: MiB under a GiB, GB with one decimal above.
#[must_use]
pub fn memory(bytes: i64) -> String {
    const MIB: i64 = 1024 * 1024;
    if bytes < 1024 * MIB {
        format!("{} MiB", bytes / MIB)
    } else {
        #[allow(clippy::cast_precision_loss)]
        let gb = bytes as f64 / (1024.0 * MIB as f64);
        format!("{gb:.1} GB")
    }
}

/// Gauges for the host (`None`) or an app; empty before the first sample.
///
/// # Errors
/// Database failure.
pub async fn gauges(db: &DatabaseConnection, app_id: Option<i64>, now: i64) -> Result<Vec<Gauge>> {
    let since = now - HOUR;
    let filter = match app_id {
        Some(id) => rows::Column::AppId.eq(id),
        None => rows::Column::AppId.is_null(),
    };
    let rs = rows::Entity::find()
        .filter(filter)
        .filter(rows::Column::At.gte(since))
        .order_by_asc(rows::Column::At)
        .all(db)
        .await?;
    let Some(last) = rs.last() else {
        return Ok(Vec::new());
    };
    let stale = last.at < now - 60;
    let line = |f: fn(&rows::Model) -> Option<f64>| {
        let pts: Vec<(i64, f64)> = rs.iter().filter_map(|r| Some((r.at, f(r)?))).collect();
        spark(&buckets(&pts, since, now, 60), 100.0, 120.0, 32.0)
    };
    let mut out = vec![
        Gauge {
            label: "CPU",
            value: format!("{:.1} %", last.cpu),
            spark: line(|r| Some(r.cpu)),
            stale,
        },
        Gauge {
            label: "Memory",
            value: format!("{} · {:.0} %", memory(last.mem), last.mem_pct),
            spark: line(|r| Some(r.mem_pct)),
            stale,
        },
    ];
    if let Some(d) = last.disk_pct {
        out.push(Gauge {
            label: "Disk",
            value: format!("{d:.0} %"),
            spark: line(|r| r.disk_pct),
            stale,
        });
    }
    Ok(out)
}
