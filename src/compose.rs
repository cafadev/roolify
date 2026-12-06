//! Docker Compose apps. Roolify writes the user's file plus an override
//! that joins every service to its network under `<app>-<service>`, then
//! runs `docker compose up`.

use std::path::Path;

use async_trait::async_trait;
use loco_rs::{Error, Result};
use tokio::process::Command;

use crate::deploy::NETWORK;

pub const FILE: &str = "compose.yaml";
pub const OVERRIDE: &str = "roolify.override.yaml";
/// Compose reads it from the project directory for `${VAR}` and bare entries.
pub const ENV: &str = ".env";

/// A `.env` file Compose reads back unchanged: single quotes keep a value
/// literal; a value with a quote, newline or backslash goes in double quotes with
/// `\`, `"`, `$` and newlines escaped.
#[must_use]
pub fn env_file(vars: &[(String, String)]) -> String {
    vars.iter()
        .map(|(k, v)| {
            if v.contains(['\'', '\n', '\\']) {
                let e = v
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('$', "\\$")
                    .replace('\n', "\\n");
                format!("{k}=\"{e}\"\n")
            } else {
                format!("{k}='{v}'\n")
            }
        })
        .collect()
}

/// Named volumes the services mount, in the short (`name:/path`) or long
/// (`type: volume`) form. Paths (`./x`, `/x`, `x/`) are binds, not volumes.
fn named_volumes(doc: &serde_yaml_ng::Value) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let Some(services) = doc.get("services").and_then(|s| s.as_mapping()) else {
        return out;
    };
    for svc in services.values() {
        let Some(vols) = svc.get("volumes").and_then(|v| v.as_sequence()) else {
            continue;
        };
        for v in vols {
            let source = match v {
                serde_yaml_ng::Value::String(s) => s.split(':').next().filter(|_| s.contains(':')),
                serde_yaml_ng::Value::Mapping(m) => m
                    .get("type")
                    .and_then(|t| t.as_str())
                    .filter(|t| *t == "volume")
                    .and_then(|_| m.get("source")?.as_str()),
                _ => None,
            };
            if let Some(s) =
                // Anything with a slash is a path to bind, like `memos/`.
                source.filter(|s| {
                    !s.is_empty() && !s.starts_with(['.', '~', '$']) && !s.contains('/')
                })
            {
                out.insert(s.to_string());
            }
        }
    }
    out
}

#[async_trait]
pub trait Compose: Send + Sync {
    /// `docker compose up -d` for the project in `dir`.
    async fn up(
        &self,
        project: &str,
        dir: &Path,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()>;
    /// `docker compose down`, keeping volumes unless `volumes`.
    async fn down(&self, project: &str, dir: &Path, volumes: bool) -> Result<()>;
}

/// The service names a Compose file declares.
///
/// # Errors
/// When the text is not YAML with a non-empty `services` map.
pub fn services(text: &str) -> std::result::Result<Vec<String>, String> {
    let doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("Not valid YAML: {e}"))?;
    let names: Vec<String> = doc
        .get("services")
        .and_then(serde_yaml_ng::Value::as_mapping)
        .map(|m| {
            m.keys()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        Err("The file needs a services: section with at least one service.".into())
    } else {
        Ok(names)
    }
}

/// Join the routed service, and only it, to Roolify's network as
/// `<slug>-<service>`; Compose also adds the bare service name as an alias,
/// so a second app's `postgres` on that network would answer for this one.
/// The rest stay on the project's default network. Every service gets the
/// app's slug as a label.
///
/// # Errors
/// When the Compose file is not valid.
pub fn override_file(text: &str, slug: &str, public: Option<&str>) -> Result<String> {
    let names = services(text).map_err(|e| Error::string(&e))?;
    let mut parsed: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|e| Error::string(&e.to_string()))?;
    // `<<: *anchor` can bring a service its `logging`; resolve it first.
    parsed
        .apply_merge()
        .map_err(|e| Error::string(&e.to_string()))?;
    let services: serde_yaml_ng::Mapping = names
        .iter()
        .map(|s| {
            let mut svc = serde_yaml_ng::Mapping::new();
            if public == Some(s.as_str()) {
                let networks = serde_yaml_ng::to_value(serde_json::json!({
                    NETWORK: {"aliases": [format!("{slug}-{s}")]},
                    "default": {},
                }))
                .unwrap_or_default();
                svc.insert("networks".into(), networks);
            }
            // Cap the log like every other container, unless the file
            // chose its own logging.
            if parsed["services"][s.as_str()].get("logging").is_none() {
                let options: serde_yaml_ng::Mapping = crate::engine::LOG_OPTS
                    .iter()
                    .map(|(k, v)| ((*k).into(), (*v).into()))
                    .collect();
                let mut logging = serde_yaml_ng::Mapping::new();
                logging.insert("driver".into(), "json-file".into());
                logging.insert("options".into(), serde_yaml_ng::Value::Mapping(options));
                svc.insert("logging".into(), serde_yaml_ng::Value::Mapping(logging));
            }
            // The metrics sampler finds an app's containers by this label.
            let mut labels = serde_yaml_ng::Mapping::new();
            labels.insert("roolify.app".into(), slug.into());
            svc.insert("labels".into(), serde_yaml_ng::Value::Mapping(labels));
            (s.as_str().into(), serde_yaml_ng::Value::Mapping(svc))
        })
        .collect();
    let doc = serde_json::json!({
        "networks": {NETWORK: {"external": true}},
    });
    let mut root: serde_yaml_ng::Mapping = serde_yaml_ng::from_value(
        serde_yaml_ng::to_value(doc).map_err(|e| Error::string(&e.to_string()))?,
    )
    .map_err(|e| Error::string(&e.to_string()))?;
    root.insert("services".into(), serde_yaml_ng::Value::Mapping(services));
    // Coolify templates mount volumes they never declare; Compose refuses that.
    let volumes: serde_yaml_ng::Mapping = named_volumes(&parsed)
        .into_iter()
        .map(|v| {
            (
                v.into(),
                serde_yaml_ng::Value::Mapping(serde_yaml_ng::Mapping::new()),
            )
        })
        .collect();
    if !volumes.is_empty() {
        root.insert("volumes".into(), serde_yaml_ng::Value::Mapping(volumes));
    }
    serde_yaml_ng::to_string(&root).map_err(|e| Error::string(&e.to_string()))
}

/// The real Compose: the `docker compose` CLI plugin.
pub struct CliCompose;

async fn compose(
    project: &str,
    dir: &Path,
    args: &[&str],
    on_line: &(dyn Fn(String) + Send + Sync),
) -> Result<()> {
    let mut cmd = Command::new("docker");
    cmd.args(["compose", "-p", project, "-f"])
        .arg(dir.join(FILE))
        .arg("-f")
        .arg(dir.join(OVERRIDE))
        .args(args);
    crate::builder::run_cmd(&mut cmd, on_line).await.map(|_| ())
}

#[async_trait]
impl Compose for CliCompose {
    async fn up(
        &self,
        project: &str,
        dir: &Path,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        compose(
            project,
            dir,
            &["up", "-d", "--remove-orphans", "--pull", "missing"],
            on_line,
        )
        .await
    }

    async fn down(&self, project: &str, dir: &Path, volumes: bool) -> Result<()> {
        let args: &[&str] = if volumes {
            &["down", "--remove-orphans", "--volumes"]
        } else {
            &["down", "--remove-orphans"]
        };
        compose(project, dir, args, &|_| {}).await
    }
}
