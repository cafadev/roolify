//! Docker Compose apps. Roolify writes the user's file plus an override
//! that labels every service, then runs `docker compose up`. The deploy
//! joins each service's containers to Roolify's network itself.

use std::path::Path;

use async_trait::async_trait;
use loco_rs::{Error, Result};
use tokio::process::Command;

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
    /// Create the project's containers without starting them, so the
    /// deploy can join them to Roolify's network before they boot.
    async fn create(
        &self,
        project: &str,
        dir: &Path,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()>;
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

/// Label every service with the app's slug. No service joins Roolify's
/// network here: Compose adds the bare service name as an alias on every
/// network a service joins, so a second app's `web` would answer for this
/// one. The deploy connects each service's containers under
/// `<slug>-<service>` only; services keep the networks their file gives
/// them.
///
/// # Errors
/// When the Compose file is not valid.
pub fn override_file(text: &str, slug: &str) -> Result<String> {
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
    let mut root = serde_yaml_ng::Mapping::new();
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
    async fn create(
        &self,
        project: &str,
        dir: &Path,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        compose(
            project,
            dir,
            &["up", "--no-start", "--remove-orphans", "--pull", "missing"],
            on_line,
        )
        .await
    }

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
