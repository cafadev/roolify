//! Forward what App containers print to Axiom, New Relic or a custom HTTP
//! endpoint. Every few seconds the panel reads each running App
//! container's new log lines from Docker and posts them to every drain.
//! Best effort: a refused batch is dropped (Docker keeps the originals), and
//! after a restart shipping starts from then, never replaying.

use std::{collections::HashMap, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    engine::{Engine, LogLine},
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

/// `entries` cut into posts of at most [`MAX_POST_LINES`] lines and
/// [`MAX_POST_BYTES`] of text; a single longer line goes alone.
#[must_use]
pub fn batches(entries: &[Entry]) -> Vec<&[Entry]> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (i, e) in entries.iter().enumerate() {
        let len = e.line.text.len();
        if i > start && (i - start == MAX_POST_LINES || bytes + len > MAX_POST_BYTES) {
            out.push(&entries[start..i]);
            (start, bytes) = (i, 0);
        }
        bytes += len;
    }
    if start < entries.len() {
        out.push(&entries[start..]);
    }
    out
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

/// Ship `entries` to one drain, post by post, and record the outcome on
/// it. Returns the error text when a post failed; the rest of the batch is
/// then dropped.
///
/// # Errors
/// Database failure only.
pub async fn send_one(
    db: &DatabaseConnection,
    key: &SecretKey,
    shipper: &dyn Shipper,
    drain: &log_drains::Model,
    entries: &[Entry],
) -> Result<Option<String>> {
    let config: Option<DrainConfig> = key
        .open(&drain.config_sealed)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let outcome = match config {
        None => Err("the stored settings cannot be read".to_string()),
        Some(c) => {
            let mut r = Ok(());
            for b in batches(entries) {
                r = match tokio::time::timeout(TIMEOUT, shipper.ship(&c, b)).await {
                    Err(_) => Err("timed out".to_string()),
                    Ok(Err(e)) => Err(e.to_string()),
                    Ok(Ok(())) => Ok(()),
                };
                if r.is_err() {
                    break;
                }
            }
            r
        }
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

/// Remembers, per container, the newest line already shipped.
pub struct Forwarder {
    cursors: HashMap<String, DateTime<Utc>>,
    /// Where a container seen for the first time starts: the last moment
    /// no drain existed, or the panel's start.
    floor: DateTime<Utc>,
}

impl Forwarder {
    #[must_use]
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            cursors: HashMap::new(),
            floor: now,
        }
    }

    /// Read every running App container's new lines and ship them to
    /// every drain. Without a drain, Docker is not asked at all.
    ///
    /// # Errors
    /// Database failure, or Docker cannot list containers.
    pub async fn tick(
        &mut self,
        db: &DatabaseConnection,
        key: &SecretKey,
        engine: &dyn Engine,
        shipper: &dyn Shipper,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let drains = list(db).await?;
        if drains.is_empty() {
            self.cursors.clear();
            self.floor = now;
            return Ok(());
        }
        let running = tokio::time::timeout(TIMEOUT, engine.running_apps())
            .await
            .map_err(|_| Error::string("listing app containers timed out"))??;
        let mut entries = Vec::new();
        let mut cursors = HashMap::new();
        for (cid, slug) in running {
            let since = self.cursors.get(&cid).copied().unwrap_or(self.floor);
            let logs = match tokio::time::timeout(TIMEOUT, engine.logs_since(&cid, since, MAX_READ))
                .await
            {
                Ok(Ok(l)) => l,
                Ok(Err(e)) => {
                    tracing::warn!(container = %cid, error = %e, "could not read logs");
                    cursors.insert(cid, since);
                    continue;
                }
                Err(_) => {
                    tracing::warn!(container = %cid, "reading logs timed out");
                    cursors.insert(cid, since);
                    continue;
                }
            };
            let container: String = cid.chars().take(12).collect();
            let entry = |line| Entry {
                app: slug.clone(),
                container: container.clone(),
                line,
            };
            if let (true, Some(last)) = (logs.skipped > 0, logs.last) {
                let note = format!(
                    "[roolify] skipped {} lines ({} KiB) over the 1 MiB read limit",
                    logs.skipped,
                    logs.skipped_bytes / 1024
                );
                entries.extend(logs.lines.into_iter().map(entry));
                entries.push(entry(LogLine {
                    at: last,
                    stderr: true,
                    text: note,
                }));
            } else {
                entries.extend(logs.lines.into_iter().map(entry));
            }
            cursors.insert(cid, logs.last.unwrap_or(since));
        }
        // Containers that stopped running are forgotten.
        self.cursors = cursors;
        if entries.is_empty() {
            return Ok(());
        }
        let sends = drains
            .iter()
            .map(|d| send_one(db, key, shipper, d, &entries));
        for r in futures_util::future::join_all(sends).await {
            r?;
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
                ctx.shared_store.get::<std::sync::Arc<dyn Engine>>(),
                ctx.shared_store.get::<std::sync::Arc<dyn Shipper>>(),
            ) else {
                tracing::warn!("log drain dependencies missing from the shared store");
                continue;
            };
            if let Err(e) = f
                .tick(&ctx.db, &key, engine.as_ref(), shipper.as_ref(), Utc::now())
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
