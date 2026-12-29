//! A catalog template, read once at install, becomes an App with one
//! component per Compose service. Compose never runs: each component
//! deploys on its own, the new container checked before the old stops.

use serde_yaml_ng::{Mapping, Value};

use crate::{advanced, catalog, catalog::Template, models::apps::Role};

/// `(name, value)`, `(volume, mount path)` or `(path, content)`.
type Pair = (String, String);

/// One component to create.
#[derive(Debug, Clone)]
pub struct Planned {
    /// The service's name, the component's short name in the App.
    pub name: String,
    pub image: String,
    pub role: Role,
    /// The public port; 0 for the rest.
    pub port: u16,
    pub command: Option<String>,
    /// Variables as written, `${VAR}` references kept for the deploy.
    pub env: Vec<(String, String)>,
    /// `(volume name, mount path)`.
    pub volumes: Vec<(String, String)>,
    /// `(path in the container, content)`.
    pub files: Vec<(String, String)>,
    /// Compose-syntax settings for `apps.advanced`.
    pub advanced: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub components: Vec<Planned>,
    /// The App's variables: generated secrets, URL variables and the
    /// defaults the file declares.
    pub app_vars: Vec<(String, String)>,
    /// Compose keys Roolify does not apply.
    pub ignored: Vec<String>,
}

/// Keys a component holds in fields of its own, or that only Coolify reads.
const NOT_ADVANCED: [&str; 5] = [
    "image",
    "environment",
    "command",
    "volumes",
    "exclude_from_hc",
];

/// The App a template becomes; `url` is where its public component will
/// answer, for the URL variables.
///
/// # Errors
/// Why the template cannot run on a shared server.
pub fn convert(t: &Template, url: Option<&str>) -> Result<Plan, String> {
    let (components, ignored) = plan_services(t)?;
    let app_vars = catalog::project_env(&t.compose, url, catalog::secrets(&t.compose));
    Ok(Plan {
        components,
        app_vars,
        ignored,
    })
}

/// Why the template is not installable, if it is not.
#[must_use]
pub fn blocked(t: &Template) -> Option<String> {
    plan_services(t).err()
}

fn plan_services(t: &Template) -> Result<(Vec<Planned>, Vec<String>), String> {
    let doc: Value = serde_yaml_ng::from_str(&t.compose).map_err(|e| e.to_string())?;
    let services = doc
        .get("services")
        .and_then(Value::as_mapping)
        .ok_or("The template has no services.")?;
    let public = catalog::public(t);
    let mut ignored: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(services.len());
    for (name, svc) in services {
        let name = name.as_str().ok_or("A service has no name.")?;
        let empty = Mapping::new();
        let svc = svc.as_mapping().unwrap_or(&empty);
        let image = svc.get("image").and_then(Value::as_str);
        // A refusal by the server's rules comes first, as it cannot be fixed.
        advanced::from_service(svc)?;
        let image = image.ok_or_else(|| format!("{name} builds its image from source."))?;
        let (role, port) = match &public {
            Some((s, p)) if s == name => (Role::Public, *p),
            _ => (Role::Internal, 0),
        };
        let (component, skipped) = planned(name, svc, image.to_string(), role, port)?;
        for k in skipped {
            if !ignored.contains(&k) {
                ignored.push(k);
            }
        }
        out.push(component);
    }
    Ok((out, ignored))
}

/// Compose service `svc` as a component, and its keys Roolify does not
/// apply.
///
/// # Errors
/// Why the service cannot run on a shared server.
pub(crate) fn planned(
    name: &str,
    svc: &Mapping,
    image: String,
    role: Role,
    port: u16,
) -> Result<(Planned, Vec<String>), String> {
    let adv = advanced::from_service(svc)?;
    let (volumes, files) = storage(svc.get("volumes"));
    let component = Planned {
        name: name.to_string(),
        image,
        role,
        port,
        command: svc.get("command").and_then(command),
        env: env(svc.get("environment")),
        volumes,
        files,
        advanced: advanced_text(svc, &adv),
    };
    Ok((component, adv.ignored))
}

fn command(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Sequence(items) => {
            let words: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            shlex::try_join(words).ok()
        }
        _ => None,
    }
}

/// `K=V` keeps its value; a bare `K` reads the App variable of that name.
pub(crate) fn env(v: Option<&Value>) -> Vec<(String, String)> {
    let scalar = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    let pairs: Vec<Pair> = match v {
        Some(Value::Sequence(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|i| match i.split_once('=') {
                Some((k, v)) => (k.trim().to_string(), v.to_string()),
                None => (i.trim().to_string(), format!("${{{}}}", i.trim())),
            })
            .collect(),
        Some(Value::Mapping(m)) => m
            .iter()
            .filter_map(|(k, v)| {
                let k = k.as_str()?.to_string();
                let v = scalar(v).unwrap_or_else(|| format!("${{{k}}}"));
                Some((k, v))
            })
            .collect(),
        _ => Vec::new(),
    };
    last_wins(pairs)
}

/// One entry per key, at its first position with its last value, as
/// Compose reads a key written twice.
fn last_wins(pairs: Vec<Pair>) -> Vec<Pair> {
    let mut out: Vec<Pair> = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        match out.iter_mut().find(|(n, _)| *n == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k, v)),
        }
    }
    out
}

/// Named volumes and config files. Host files and system paths are the
/// advanced settings' business; an app's own host folder becomes a named
/// volume, since a shared server has no folder of the app's.
fn storage(v: Option<&Value>) -> (Vec<Pair>, Vec<Pair>) {
    let mut volumes: Vec<(String, String)> = Vec::new();
    let mut files = Vec::new();
    for entry in v.and_then(Value::as_sequence).into_iter().flatten() {
        let (source, target) = match entry {
            Value::Mapping(m) => {
                let get = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default();
                if let Some(content) = m.get("content").and_then(Value::as_str) {
                    files.push((get("target").to_string(), content.to_string()));
                    continue;
                }
                (get("source").to_string(), get("target").to_string())
            }
            other => {
                let s = other.as_str().unwrap_or_default();
                let mut parts = s.splitn(3, ':');
                match (parts.next(), parts.next()) {
                    (Some(src), Some(dst)) => (src.to_string(), dst.to_string()),
                    // An anonymous volume: only a path inside.
                    (Some(dst), None) => (String::new(), dst.to_string()),
                    _ => continue,
                }
            }
        };
        if !target.starts_with('/') || volumes.iter().any(|(_, t)| *t == target) {
            continue;
        }
        if source.starts_with('/') && !app_folder(&source) {
            continue;
        }
        let base = volume_name(&source).unwrap_or_else(|| volume_name(&target).unwrap_or_default());
        let base = if base.is_empty() {
            "data".to_string()
        } else {
            base
        };
        let mut name = base.clone();
        let mut n = 2;
        while volumes.iter().any(|(v, _)| *v == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        volumes.push((name, target));
    }
    (volumes, last_wins(files))
}

/// An absolute host path that belongs to the app, not to the server.
fn app_folder(path: &str) -> bool {
    advanced::parse(&format!("volumes: ['{path}:/x']")).is_ok_and(|a| a.host_files.is_empty())
}

/// A volume name from the last segment of a path: lowercase letters,
/// digits and dashes, at most 32.
fn volume_name(path: &str) -> Option<String> {
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    if last.contains('$') {
        return None;
    }
    let mut name: String = last
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    name = name.trim_matches('-').to_string();
    name.truncate(32);
    let name = name.trim_end_matches('-').to_string();
    (!name.is_empty()).then_some(name)
}

/// The service's settings that are not fields of their own, minus the
/// keys Roolify ignores, as YAML; host files come back as volumes.
fn advanced_text(svc: &Mapping, adv: &advanced::Advanced) -> Option<String> {
    let mut m = svc.clone();
    for k in NOT_ADVANCED
        .iter()
        .copied()
        .chain(adv.ignored.iter().map(String::as_str))
    {
        m.remove(k);
    }
    if !adv.host_files.is_empty() {
        let binds = adv
            .host_files
            .iter()
            .map(|b| Value::String(b.clone()))
            .collect();
        m.insert("volumes".into(), Value::Sequence(binds));
    }
    if m.is_empty() {
        return None;
    }
    serde_yaml_ng::to_string(&m).ok()
}
