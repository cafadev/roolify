//! Forward what App containers print to Axiom, New Relic or a custom HTTP
//! endpoint. Every few seconds the panel reads each running App
//! container's new log lines from Docker and queues them for every drain;
//! each drain posts from its own bounded queue in its own task.
//! Best effort: a refused post is dropped (Docker keeps the originals), a
//! drain that falls behind loses its oldest lines, and after a restart
//! shipping starts from then, never replaying.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::StreamExt;
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{sync::Notify, task::JoinHandle, time::Instant};

use crate::{
    engine::{Engine, LogLine, Logs, LINE_COST},
    models::{_entities::log_drains, FieldError},
    secrets::SecretKey,
};

pub const INTERVAL: Duration = Duration::from_secs(5);
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// What one poll keeps per container; past it lines are counted, not kept.
pub const MAX_READ: usize = 1024 * 1024;
/// One post holds at most this many lines or bytes of text.
pub const MAX_POST_LINES: usize = 1000;
pub const MAX_POST_BYTES: usize = 1024 * 1024;
/// What one drain may hold while it falls behind.
pub const QUEUE_LINES: usize = 10_000;
pub const QUEUE_BYTES: usize = 4 * 1024 * 1024;
/// Containers read at once, and how long one read may take.
pub const READ_CONCURRENCY: usize = 4;
pub const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// Where a drain posts. Stored sealed: tokens and URLs are secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DrainConfig {
    Axiom {
        dataset: String,
        token: String,
    },
    NewRelic {
        license_key: String,
        /// The EU data center instead of the US one.
        eu: bool,
    },
    Custom {
        url: String,
        /// The whole `Authorization` header value, when the endpoint wants one.
        authorization: Option<String>,
    },
}

/// Only the kind: every other field may be a secret.
impl std::fmt::Debug for DrainConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DrainConfig({})", self.kind())
    }
}

impl DrainConfig {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Axiom { .. } => "axiom",
            Self::NewRelic { .. } => "newrelic",
            Self::Custom { .. } => "custom",
        }
    }
}

/// One line on its way out, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub app: String,
    /// The short container id, as `docker ps` shows it.
    pub container: String,
    pub line: LogLine,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Value,
}

/// The post that ships `entries` to a drain.
#[must_use]
pub fn http_request(c: &DrainConfig, entries: &[Entry]) -> Request {
    let event = |e: &Entry, time_key: &str, time: Value| {
        json!({
            time_key: time,
            "message": e.line.text,
            "app": e.app,
            "container": e.container,
            "stream": if e.line.stderr { "stderr" } else { "stdout" },
        })
    };
    let rfc3339 = |e: &Entry| json!(e.line.at.to_rfc3339_opts(SecondsFormat::Nanos, true));
    match c {
        DrainConfig::Axiom { dataset, token } => Request {
            url: format!("https://api.axiom.co/v1/datasets/{dataset}/ingest"),
            headers: vec![("authorization", format!("Bearer {token}"))],
            body: entries
                .iter()
                .map(|e| event(e, "_time", rfc3339(e)))
                .collect(),
        },
        DrainConfig::NewRelic { license_key, eu } => Request {
            url: if *eu {
                "https://log-api.eu.newrelic.com/log/v1"
            } else {
                "https://log-api.newrelic.com/log/v1"
            }
            .into(),
            headers: vec![("api-key", license_key.clone())],
            body: entries
                .iter()
                .map(|e| event(e, "timestamp", json!(e.line.at.timestamp_millis())))
                .collect(),
        },
        DrainConfig::Custom { url, authorization } => Request {
            url: url.clone(),
            headers: authorization
                .iter()
                .map(|a| ("authorization", a.clone()))
                .collect(),
            body: entries
                .iter()
                .map(|e| event(e, "time", rfc3339(e)))
                .collect(),
        },
    }
}

fn cost(e: &Entry) -> usize {
    e.line.text.len() + LINE_COST
}

/// The lines waiting for one drain. Bounded: when a drain falls behind,
/// its oldest lines go first, and its next post says how many.
pub struct DrainQueue {
    entries: VecDeque<Entry>,
    cost: usize,
    dropped: usize,
    max_lines: usize,
    max_cost: usize,
}

impl DrainQueue {
    /// Holds at most `max_lines` lines costing `max_cost` (text plus
    /// [`LINE_COST`] each).
    #[must_use]
    pub const fn new(max_lines: usize, max_cost: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            cost: 0,
            dropped: 0,
            max_lines,
            max_cost,
        }
    }

    pub fn push(&mut self, e: Entry) {
        self.cost += cost(&e);
        self.entries.push_back(e);
        while self.entries.len() > self.max_lines || self.cost > self.max_cost {
            let Some(old) = self.entries.pop_front() else {
                break;
            };
            self.cost -= cost(&old);
            self.dropped += 1;
        }
    }

    /// The next post: at most [`MAX_POST_LINES`] lines and
    /// [`MAX_POST_BYTES`] of text, led by a note when lines were dropped.
    pub fn take(&mut self) -> Option<Vec<Entry>> {
        let mut out = Vec::new();
        if self.dropped > 0 {
            out.push(Entry {
                app: "roolify".into(),
                container: String::new(),
                line: LogLine {
                    at: Utc::now(),
                    stderr: true,
                    text: format!(
                        "[roolify] dropped {} lines because the drain fell behind",
                        self.dropped
                    ),
                },
            });
            self.dropped = 0;
        }
        let mut bytes = 0;
        while let Some(e) = self.entries.front() {
            let len = e.line.text.len();
            if out.len() == MAX_POST_LINES || (!out.is_empty() && bytes + len > MAX_POST_BYTES) {
                break;
            }
            bytes += len;
            if let Some(e) = self.entries.pop_front() {
                self.cost -= cost(&e);
                out.push(e);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

#[async_trait]
pub trait Shipper: Send + Sync {
    /// # Errors
    /// When the drain refuses the post. The text must not hold secrets.
    async fn ship(&self, c: &DrainConfig, entries: &[Entry]) -> Result<()>;
}

/// Posts for real over HTTPS (or HTTP for a custom drain).
#[derive(Default)]
pub struct LiveShipper;

#[async_trait]
impl Shipper for LiveShipper {
    async fn ship(&self, c: &DrainConfig, entries: &[Entry]) -> Result<()> {
        let r = http_request(c, entries);
        let mut req = crate::http::client()?
            .post(r.url)
            .timeout(TIMEOUT)
            .header("content-type", "application/json")
            .body(r.body.to_string());
        for (k, v) in r.headers {
            req = req.header(k, v);
        }
        // reqwest errors carry the URL, which may hold a token.
        let res = req
            .send()
            .await
            .map_err(|e| Error::string(&e.without_url().to_string()))?;
        if !res.status().is_success() {
            return Err(Error::string(&format!("HTTP {}", res.status().as_u16())));
        }
        Ok(())
    }
}

/// # Errors
/// Database failure.
pub async fn create(
    db: &DatabaseConnection,
    key: &SecretKey,
    name: &str,
    config: &DrainConfig,
) -> Result<log_drains::Model> {
    let sealed =
        key.seal(&serde_json::to_string(config).map_err(|e| Error::string(&e.to_string()))?);
    Ok(log_drains::ActiveModel {
        kind: Set(config.kind().into()),
        name: Set(name.into()),
        config_sealed: Set(sealed),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// # Errors
/// Database failure.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<log_drains::Model>> {
    Ok(log_drains::Entity::find()
        .order_by_asc(log_drains::Column::Id)
        .all(db)
        .await?)
}

/// Ship `entries` to one drain in one post, give up after `within`, and
/// record the outcome on it. Returns the error text when it failed.
///
/// # Errors
/// Database failure only.
pub async fn send_one(
    db: &DatabaseConnection,
    key: &SecretKey,
    shipper: &dyn Shipper,
    drain: &log_drains::Model,
    entries: &[Entry],
    within: Duration,
) -> Result<Option<String>> {
    let config: Option<DrainConfig> = key
        .open(&drain.config_sealed)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let outcome = match config {
        None => Err("the stored settings cannot be read".to_string()),
        Some(c) => match tokio::time::timeout(within, shipper.ship(&c, entries)).await {
            Err(_) => Err("timed out".to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(())) => Ok(()),
        },
    };
    let mut row: log_drains::ActiveModel = drain.clone().into();
    let error = outcome.err();
    if error.is_none() {
        row.last_sent_at = Set(Some(Utc::now().into()));
    }
    row.last_error = Set(error.clone());
    row.update(db).await?;
    Ok(error)
}

/// One drain's own task and the queue it empties, so a slow drain only
/// holds up itself.
struct Worker {
    queue: Arc<Mutex<DrainQueue>>,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

fn lock(q: &Mutex<DrainQueue>) -> std::sync::MutexGuard<'_, DrainQueue> {
    q.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Worker {
    fn spawn(
        db: DatabaseConnection,
        key: SecretKey,
        shipper: Arc<dyn Shipper>,
        drain: log_drains::Model,
        budget: Duration,
    ) -> Self {
        let queue = Arc::new(Mutex::new(DrainQueue::new(QUEUE_LINES, QUEUE_BYTES)));
        let wake = Arc::new(Notify::new());
        let (q, w) = (queue.clone(), wake.clone());
        let task = tokio::spawn(async move {
            loop {
                w.notified().await;
                // Each round gets `budget` across its posts; what is left
                // waits for the next round, in a bounded queue.
                let deadline = Instant::now() + budget;
                loop {
                    let next = lock(&q).take();
                    let Some(batch) = next else {
                        break;
                    };
                    let left = deadline.saturating_duration_since(Instant::now());
                    let sent = send_one(
                        &db,
                        &key,
                        shipper.as_ref(),
                        &drain,
                        &batch,
                        left.min(TIMEOUT),
                    );
                    if let Err(e) = sent.await {
                        tracing::warn!(error = %e, "could not record a log drain post");
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
            }
        });
        Self { queue, wake, task }
    }
}

/// Remembers, per container, the newest line already read, and runs one
/// [`Worker`] per drain.
pub struct Forwarder {
    cursors: HashMap<String, DateTime<Utc>>,
    /// Where a container seen for the first time starts: the last moment
    /// no drain existed, or the panel's start.
    floor: DateTime<Utc>,
    workers: HashMap<i64, Worker>,
    /// How long one container's read may take; what came by then is kept.
    pub read_timeout: Duration,
    /// How long one drain may spend posting per round.
    pub drain_budget: Duration,
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        for w in self.workers.values() {
            w.task.abort();
        }
    }
}

impl Forwarder {
    #[must_use]
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            cursors: HashMap::new(),
            floor: now,
            workers: HashMap::new(),
            read_timeout: READ_TIMEOUT,
            drain_budget: TIMEOUT,
        }
    }

    /// Whether the forwarder keeps a place in container `id`'s logs.
    #[must_use]
    pub fn knows(&self, id: &str) -> bool {
        self.cursors.contains_key(id)
    }

    /// Read every running App container's new lines and queue them for
    /// every drain. Without a drain, Docker is not asked at all.
    ///
    /// # Errors
    /// Database failure, or Docker cannot list containers.
    pub async fn tick(
        &mut self,
        db: &DatabaseConnection,
        key: &SecretKey,
        engine: &dyn Engine,
        shipper: &Arc<dyn Shipper>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let drains = list(db).await?;
        self.workers.retain(|id, w| {
            let keep = drains.iter().any(|d| d.id == *id);
            if !keep {
                w.task.abort();
            }
            keep
        });
        if drains.is_empty() {
            self.cursors.clear();
            self.floor = now;
            return Ok(());
        }
        for d in &drains {
            if !self.workers.contains_key(&d.id) {
                let w = Worker::spawn(
                    db.clone(),
                    key.clone(),
                    shipper.clone(),
                    d.clone(),
                    self.drain_budget,
                );
                self.workers.insert(d.id, w);
            }
        }
        let running = tokio::time::timeout(self.read_timeout, engine.running_apps())
            .await
            .map_err(|_| Error::string("listing app containers timed out"))??;
        let (floor, cursors, read_timeout) = (self.floor, &self.cursors, self.read_timeout);
        let reads: Vec<_> = futures_util::stream::iter(running.clone())
            .map(|(cid, slug)| async move {
                let since = cursors.get(&cid).copied().unwrap_or(floor);
                let mut logs = Logs::default();
                let read = engine.logs_since(&cid, since, MAX_READ, &mut logs);
                match tokio::time::timeout(read_timeout, read).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        tracing::warn!(container = %cid, error = %e, "could not read logs")
                    }
                    Err(_) => tracing::warn!(container = %cid, "reading logs timed out"),
                }
                (cid, slug, since, logs)
            })
            .buffer_unordered(READ_CONCURRENCY)
            .collect()
            .await;
        let mut entries = Vec::new();
        for (cid, slug, since, logs) in reads {
            let container: String = cid.chars().take(12).collect();
            let entry = |line| Entry {
                app: slug.clone(),
                container: container.clone(),
                line,
            };
            let note = (logs.skipped > 0).then(|| {
                format!(
                    "[roolify] skipped {} lines ({} KiB) over the 1 MiB read limit",
                    logs.skipped,
                    logs.skipped_bytes / 1024
                )
            });
            // A partial read still moves the cursor to the last line read.
            let last = logs.last.unwrap_or(since);
            entries.extend(logs.lines.into_iter().map(entry));
            if let Some(text) = note {
                entries.push(entry(LogLine {
                    at: last,
                    stderr: true,
                    text,
                }));
            }
            self.cursors.insert(cid, last);
        }
        // A stopped container keeps its place until Docker forgets it, so
        // a restart does not send its lines again.
        let stopped: Vec<String> = self
            .cursors
            .keys()
            .filter(|c| !running.iter().any(|(r, _)| r == *c))
            .cloned()
            .collect();
        for cid in stopped {
            let gone = tokio::time::timeout(self.read_timeout, engine.image_of(&cid)).await;
            if matches!(gone, Ok(Ok(None))) {
                self.cursors.remove(&cid);
            }
        }
        if entries.is_empty() {
            return Ok(());
        }
        for w in self.workers.values() {
            let mut q = lock(&w.queue);
            for e in &entries {
                q.push(e.clone());
            }
            drop(q);
            w.wake.notify_one();
        }
        Ok(())
    }
}

/// Run the forwarder every [`INTERVAL`] for as long as the panel runs.
pub fn spawn(ctx: AppContext) {
    tokio::spawn(async move {
        let mut f = Forwarder::new(Utc::now());
        let mut tick = tokio::time::interval(INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let (Some(key), Some(engine), Some(shipper)) = (
                ctx.shared_store.get::<SecretKey>(),
                ctx.shared_store.get::<Arc<dyn Engine>>(),
                ctx.shared_store.get::<Arc<dyn Shipper>>(),
            ) else {
                tracing::warn!("log drain dependencies missing from the shared store");
                continue;
            };
            if let Err(e) = f
                .tick(&ctx.db, &key, engine.as_ref(), &shipper, Utc::now())
                .await
            {
                tracing::warn!(error = %e, "log drain tick failed");
            }
        }
    });
}

/// The add-drain form; every kind's fields arrive, only one kind's count.
/// No `Debug`: it carries tokens.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct DrainForm {
    pub kind: String,
    pub name: String,
    pub dataset: String,
    pub token: String,
    pub license_key: String,
    pub region: String,
    pub url: String,
    pub authorization: String,
}

/// A value that goes into an HTTP header must be one.
fn header_value(v: &str, missing: &'static str) -> Result<String, FieldError> {
    let v = v.trim();
    if v.is_empty() {
        return Err(FieldError(missing));
    }
    reqwest::header::HeaderValue::from_str(v)
        .map_err(|_| FieldError("That value holds a character an HTTP header cannot carry."))?;
    Ok(v.into())
}

impl DrainForm {
    /// # Errors
    /// The first field that does not fit the chosen kind.
    pub fn parse(&self) -> Result<(String, DrainConfig), FieldError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(FieldError("Give the drain a name."));
        }
        let config = match self.kind.as_str() {
            "axiom" => {
                let dataset = self.dataset.trim();
                if dataset.is_empty()
                    || !dataset
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                    || dataset.starts_with('.')
                {
                    return Err(FieldError(
                        "The dataset name takes letters, digits, dots, dashes and underscores.",
                    ));
                }
                DrainConfig::Axiom {
                    dataset: dataset.into(),
                    token: header_value(&self.token, "Enter the API token.")?,
                }
            }
            "newrelic" => DrainConfig::NewRelic {
                license_key: header_value(&self.license_key, "Enter the license key.")?,
                eu: self.region == "eu",
            },
            "custom" => DrainConfig::Custom {
                url: crate::notify::web_url(&self.url, true)?,
                authorization: match self.authorization.trim() {
                    "" => None,
                    a => Some(header_value(a, "")?),
                },
            },
            _ => return Err(FieldError("Pick a kind of drain.")),
        };
        Ok((name.into(), config))
    }
}
