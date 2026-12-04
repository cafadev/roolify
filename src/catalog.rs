//! One-click services from Coolify's compose templates (Apache-2.0, see
//! NOTICE), vendored at a pinned commit by `scripts/vendor-templates.sh`.
//! The bundle is parsed only when a catalog page asks for it.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use loco_rs::{Error, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

static BUNDLE: &[u8] = include_bytes!("../assets/catalog/coolify-templates.json");
/// The templates' logos, by file name; served from the binary, not the heap.
static LOGOS: include_dir::Dir =
    include_dir::include_dir!("$CARGO_MANIFEST_DIR/assets/catalog/logos");

/// Templates checked to start in 150 MiB, each with a smoke test.
pub const TESTED: [&str; 15] = [
    "uptime-kuma",
    "vaultwarden",
    "gitea",
    "ntfy",
    "memos",
    "it-tools",
    "excalidraw",
    "pocketbase",
    "privatebin",
    "navidrome",
    "freshrss",
    "miniflux",
    "gotify",
    "heimdall",
    "syncthing",
];

#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub name: String,
    pub slogan: String,
    pub category: String,
    /// The public port when the FQDN variable does not name one.
    pub port: Option<u16>,
    pub compose: String,
    pub tested: bool,
    /// The file name `logo` serves, when the logo was vendored.
    pub logo: Option<String>,
}

#[derive(Deserialize)]
struct Raw {
    compose: String,
    #[serde(default)]
    slogan: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    port: Option<serde_json::Value>,
    /// A path under Coolify's `public/`, such as `svgs/gitea.svg`.
    #[serde(default)]
    logo: Option<String>,
}

/// A vendored logo by file name. Names with a path in them find nothing.
#[must_use]
pub fn logo(file: &str) -> Option<&'static [u8]> {
    if file.contains(['/', '\\']) || file.contains("..") {
        return None;
    }
    LOGOS.get_file(file).map(include_dir::File::contents)
}

/// The served name of a template's logo, when the vendor script got it.
fn logo_name(path: Option<&str>) -> Option<String> {
    let file = path?.rsplit('/').next()?;
    logo(file).map(|_| file.to_string())
}

fn template(name: String, raw: Raw) -> Option<Template> {
    let compose = base64::engine::general_purpose::STANDARD
        .decode(raw.compose.trim())
        .ok()?;
    let port = match raw.port {
        Some(serde_json::Value::String(s)) => s.trim().parse().ok(),
        Some(serde_json::Value::Number(n)) => n.as_u64().and_then(|p| u16::try_from(p).ok()),
        _ => None,
    };
    Some(Template {
        logo: logo_name(raw.logo.as_deref()),
        tested: TESTED.contains(&name.as_str()),
        name,
        slogan: raw.slogan.unwrap_or_default(),
        category: raw.category.unwrap_or_default(),
        port,
        compose: String::from_utf8(compose).ok()?,
    })
}

fn raw() -> Result<BTreeMap<String, Raw>> {
    serde_json::from_slice(BUNDLE).map_err(|e| Error::string(&format!("catalog bundle: {e}")))
}

/// A catalog card: what a list shows, without decoding the compose file.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    pub slogan: String,
    pub category: String,
    pub tested: bool,
    pub logo: Option<String>,
    /// Why Roolify does not install it, if it does not.
    pub blocked: Option<String>,
}

/// Why each blocked template is blocked, by name. The bundle never
/// changes while the panel runs, so this is worked out once.
fn blocked_reasons() -> &'static BTreeMap<String, String> {
    static REASONS: std::sync::OnceLock<BTreeMap<String, String>> = std::sync::OnceLock::new();
    REASONS.get_or_init(|| {
        raw()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, r)| {
                let t = template(name.clone(), r)?;
                Some((name, crate::convert::blocked(&t)?))
            })
            .collect()
    })
}

/// The catalog section a template's free-form category belongs to, as
/// `(slug, label)`. Coolify's categories vary in case and spelling; a list
/// takes its first item.
#[must_use]
pub fn category(raw: &str) -> (&'static str, &'static str) {
    let first = raw
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match first.as_str() {
        "database" | "databases" => ("databases", "Databases"),
        "ai" | "mcp" => ("ai", "AI"),
        "analytics" => ("analytics", "Analytics"),
        "auth" | "security" => ("security", "Security and auth"),
        "automation" => ("automation", "Automation"),
        "backend" | "api" => ("backend", "Backends and APIs"),
        "cms" | "documentation" => ("cms", "CMS and docs"),
        "devtools" | "development" | "developer-tools" | "ci" | "git" => {
            ("developer-tools", "Developer tools")
        }
        "email" | "mail" => ("email", "Email"),
        "finance" => ("finance", "Finance"),
        "games" => ("games", "Games"),
        "helpdesk" | "messaging" | "communication" => ("messaging", "Messaging and support"),
        "media" => ("media", "Media"),
        "monitoring" | "observability" | "health" => ("monitoring", "Monitoring"),
        "networking" | "proxy" | "vpn" => ("networking", "Networking"),
        "productivity" | "family" => ("productivity", "Productivity"),
        "rss" => ("rss", "RSS"),
        "search" => ("search", "Search"),
        "storage" => ("storage", "Storage"),
        _ => ("other", "Other"),
    }
}

/// Every template, by name, for listing.
///
/// # Errors
/// When the bundle is not valid JSON.
pub fn list() -> Result<Vec<Entry>> {
    Ok(raw()?
        .into_iter()
        .map(|(name, r)| Entry {
            logo: logo_name(r.logo.as_deref()),
            tested: TESTED.contains(&name.as_str()),
            blocked: blocked_reasons().get(&name).cloned(),
            name,
            slogan: r.slogan.unwrap_or_default(),
            category: r.category.unwrap_or_default(),
        })
        .collect())
}

/// # Errors
/// When the bundle is not valid JSON.
pub fn find(name: &str) -> Result<Option<Template>> {
    Ok(raw()?
        .remove(name)
        .and_then(|r| template(name.to_string(), r)))
}

fn fqdn_re() -> Regex {
    Regex::new(r"^SERVICE_(?:FQDN|URL)_[A-Z0-9_]+?(?:_(\d+))?$").expect("static regex")
}

/// Bare environment entries of each service, in file order: `- NAME` in a
/// list or `NAME:` with no value in a map.
fn bare_entries(compose: &str) -> Vec<(String, String)> {
    let Ok(doc) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(compose) else {
        return Vec::new();
    };
    let Some(services) = doc.get("services").and_then(|s| s.as_mapping()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, svc) in services {
        let Some(name) = name.as_str() else { continue };
        match svc.get("environment") {
            Some(serde_yaml_ng::Value::Sequence(items)) => out.extend(
                items
                    .iter()
                    .filter_map(|i| i.as_str())
                    .filter(|i| !i.contains('='))
                    .map(|i| (name.to_string(), i.trim().to_string())),
            ),
            Some(serde_yaml_ng::Value::Mapping(m)) => out.extend(
                m.iter()
                    .filter(|(_, v)| v.is_null())
                    .filter_map(|(k, _)| Some((name.to_string(), k.as_str()?.to_string()))),
            ),
            _ => {}
        }
    }
    out
}

/// The service Caddy routes to and its port: the first service with a bare
/// `SERVICE_FQDN_<NAME>[_<PORT>]` entry, its port from the suffix or else
/// the template's port field.
#[must_use]
pub fn public(t: &Template) -> Option<(String, u16)> {
    let re = fqdn_re();
    bare_entries(&t.compose).into_iter().find_map(|(svc, var)| {
        let c = re.captures(&var)?;
        let port = c.get(1).and_then(|p| p.as_str().parse().ok()).or(t.port)?;
        Some((svc, port))
    })
}

const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

fn random(len: usize, alphabet: &[u8]) -> String {
    // Rejection sampling keeps every symbol equally likely.
    let limit = 256 - 256 % alphabet.len();
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        getrandom::fill(&mut buf).expect("the OS has no random source");
        for b in buf {
            if usize::from(b) < limit && out.len() < len {
                out.push(char::from(alphabet[usize::from(b) % alphabet.len()]));
            }
        }
    }
    out
}

fn value(kind: &str, size: Option<usize>) -> String {
    match kind {
        "USER" => random(size.unwrap_or(16), ALNUM),
        "HEX" => random(size.unwrap_or(32), b"0123456789abcdef"),
        "REALBASE64" => {
            let mut bytes = vec![0u8; size.unwrap_or(32)];
            getrandom::fill(&mut bytes).expect("the OS has no random source");
            base64::engine::general_purpose::STANDARD.encode(bytes)
        }
        // PASSWORD and BASE64.
        _ => random(size.unwrap_or(32), ALNUM),
    }
}

/// A fresh value for every generated variable the file mentions:
/// `SERVICE_{USER,PASSWORD,BASE64,HEX,REALBASE64}[_<size>]_<NAME>`.
#[must_use]
pub fn secrets(compose: &str) -> Vec<(String, String)> {
    let re = Regex::new(
        r"\bSERVICE_(USER|PASSWORD|BASE64|HEX|REALBASE64)(?:_(\d+))?_[A-Z0-9_]*[A-Z0-9]\b",
    )
    .expect("static regex");
    let mut seen = BTreeSet::new();
    re.captures_iter(compose)
        .filter(|c| seen.insert(c[0].to_string()))
        .map(|c| {
            let size = c.get(2).and_then(|s| s.as_str().parse().ok());
            (c[0].to_string(), value(&c[1], size))
        })
        .collect()
}

/// `SERVICE_FQDN_*` and `SERVICE_URL_*` the file mentions, all set to `url`
/// with its scheme. Coolify's newer parser gives FQDN the bare host, but the
/// templates read it as a URL: vaultwarden's DOMAIN, ntfy's base-url,
/// miniflux's BASE_URL and navidrome refuse to start with a bare host.
#[must_use]
pub fn url_vars(compose: &str, url: &str) -> Vec<(String, String)> {
    let re = Regex::new(r"\bSERVICE_(?:FQDN|URL)_[A-Z0-9_]*[A-Z0-9]\b").expect("static regex");
    let names: BTreeSet<&str> = re.find_iter(compose).map(|m| m.as_str()).collect();
    names
        .into_iter()
        .map(|n| (n.to_string(), url.to_string()))
        .collect()
}

/// Drop keys Coolify understands and Compose rejects.
///
/// # Errors
/// When the text is not YAML.
pub fn normalize(compose: &str) -> Result<String> {
    let mut doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(compose).map_err(|e| Error::string(&e.to_string()))?;
    if let Some(services) = doc
        .get_mut("services")
        .and_then(serde_yaml_ng::Value::as_mapping_mut)
    {
        for svc in services.values_mut().filter_map(|s| s.as_mapping_mut()) {
            svc.remove("exclude_from_hc");
            // `memos/:/data` means the volume `memos` to Coolify; Compose
            // calls it an undefined volume.
            let Some(vols) = svc.get_mut("volumes").and_then(|v| v.as_sequence_mut()) else {
                continue;
            };
            for v in vols {
                let Some(s) = v.as_str() else { continue };
                if let Some((src, rest)) = s.split_once(':') {
                    let name = src.trim_end_matches('/');
                    if src.ends_with('/')
                        && !name.is_empty()
                        && !name.contains('/')
                        && !name.starts_with(['.', '~', '$'])
                    {
                        *v = format!("{name}:{rest}").into();
                    }
                }
            }
        }
    }
    serde_yaml_ng::to_string(&doc).map_err(|e| Error::string(&e.to_string()))
}

/// The `.env` a Compose deploy gets, in layers where a later one wins:
/// defaults the file declares with `${NAME:-default}` (Coolify makes them
/// project-wide, and templates read them bare elsewhere), then the URL
/// variables, then the app's own env vars.
#[must_use]
pub fn project_env(
    compose: &str,
    url: Option<&str>,
    app_env: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let re = Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*):-([^}$]*)\}").expect("static regex");
    let mut layers: Vec<(String, String)> = Vec::new();
    for c in re.captures_iter(compose) {
        if !layers.iter().any(|(k, _)| k == &c[1]) {
            layers.push((c[1].to_string(), c[2].to_string()));
        }
    }
    if let Some(url) = url {
        layers.extend(url_vars(compose, url));
    }
    // COMPOSE_* in a project .env would change how Compose itself runs.
    layers.extend(
        app_env
            .into_iter()
            .filter(|(k, _)| !k.starts_with("COMPOSE_")),
    );
    // Keep the first position of each name and the last value.
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in layers {
        match out.iter_mut().find(|(n, _)| *n == k) {
            Some(slot) => slot.1 = v,
            None => out.push((k, v)),
        }
    }
    out
}
