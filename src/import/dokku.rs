//! Import from Dokku: run fixed, read-only `dokku` commands on a server
//! (through its SSH master, or on the panel host itself) and turn its apps
//! and postgres, mysql, mariadb, mongo and redis services into a plan.
//!
//! Output formats follow dokku/dokku 0.38.34 (`plugins/*/report.go`, all
//! printed by `plugins/common/common.go` `ReportSingleApp`) and
//! dokku-datastore v0.14.0 for the service plugins. Reports are read as
//! `Key: value` lines, which every Dokku since 0.12 prints.

use std::{collections::BTreeMap, sync::Arc};

use loco_rs::app::AppContext;
use reqwest::Url;
use sea_orm::EntityTrait;

use super::{slugify, variables, Item, Make, Plan, Skipped, Source, Var};
use crate::{
    models::{apps, databases, environments},
    servers::{safe_arg, Shell},
};

/// Service plugins read, as (command prefix, Roolify kind).
const PLUGINS: [(&str, &str); 5] = [
    ("postgres", "postgres"),
    ("mysql", "mysql"),
    ("mariadb", "mariadb"),
    ("mongo", "mongodb"),
    ("redis", "redis"),
];

/// The per-app reports read, besides `config:export`.
const REPORTS: [&str; 7] = [
    "apps", "domains", "ports", "git", "builder", "ps", "storage",
];

/// One Dokku app as its commands printed it.
pub struct AppRead {
    pub name: String,
    pub env: BTreeMap<String, String>,
    /// Report name (`apps`, `domains`...) to its keys, lower-cased.
    pub reports: BTreeMap<&'static str, BTreeMap<String, String>>,
}

/// One service of a datastore plugin.
pub struct ServiceRead {
    /// The plugin's command prefix: `postgres`, `mongo`...
    pub plugin: &'static str,
    pub kind: &'static str,
    pub name: String,
    pub info: BTreeMap<String, String>,
}

/// What a Dokku server answered.
pub struct Inventory {
    pub host: String,
    pub apps: Vec<AppRead>,
    pub services: Vec<ServiceRead>,
    /// Apps and services not read, and why.
    pub skipped: Vec<Skipped>,
}

/// A Dokku app or service name Roolify passes to a command: Dokku's own
/// rule (`plugins/common/common.go` `IsValidAppName`, old and new), at most
/// 63 long. Anything else is refused before it reaches a shell.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=63).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(c))
}

/// A report's `Key: value` lines as lower-cased keys to trimmed values.
/// Header (`=====>`) and other lines without a colon are left out.
#[must_use]
pub fn parse_report(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("=====>"))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// The names a `list` command printed: one per line; the first word of a
/// line, for old plugins that printed a table.
fn parse_list(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("=====>") && !l.trim_start().starts_with('!'))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|w| *w != "NAME")
        .map(str::to_string)
        .collect()
}

fn not_installed(host: &str) -> String {
    format!("Dokku is not installed on {host}: no dokku command there.")
}

/// Run `dokku --quiet args...`: its stdout when it exits 0.
async fn dokku(shell: &dyn Shell, host: &str, args: &[&str]) -> Result<String, String> {
    let mut argv = vec!["dokku", "--quiet"];
    argv.extend_from_slice(args);
    let line = argv.join(" ");
    match shell.run(&argv).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_installed(host)),
        Err(e) => Err(format!("`{line}` did not run: {e}")),
        Ok(r) if r.code == Some(127) => Err(not_installed(host)),
        Ok(r) if r.code == Some(0) => Ok(r.stdout),
        Ok(r) => {
            let why: String = r
                .stderr
                .lines()
                .map(|l| l.trim().trim_start_matches('!').trim())
                .rfind(|l| !l.is_empty())
                .unwrap_or("no message")
                .chars()
                .take(200)
                .collect();
            Err(format!("`{line}` failed: {why}"))
        }
    }
}

/// How a plan names the panel host: fixed, since imports remember where
/// each item came from by it.
pub const PANEL_HOST: &str = "this server";

/// Read the Dokku on server `server` (`None`: the panel host) into a
/// plan. The plan's host is the server's address as Roolify knows it.
///
/// # Errors
/// What failed, in words for the form: the server is gone or cannot be
/// reached, Dokku is not installed, or its app list cannot be read.
pub async fn plan_from(ctx: &AppContext, server: Option<i64>) -> Result<Plan, String> {
    let (shell, host): (Arc<dyn Shell>, String) = match server {
        None => (
            ctx.shared_store
                .get::<Arc<dyn Shell>>()
                .ok_or("No shell for the panel host.")?,
            PANEL_HOST.into(),
        ),
        Some(id) => {
            let s = crate::models::_entities::servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("That server is gone.")?;
            let deps = crate::deploy::Deps::from_ctx(ctx).map_err(|e| e.to_string())?;
            let remote = crate::servers::remote(&deps, &s)
                .await
                .map_err(|e| format!("Could not reach {}: {e}", s.name))?;
            (remote.shell, s.host)
        }
    };
    Ok(plan(read(shell.as_ref(), &host).await?))
}

/// Read every app and service of the Dokku `shell` reaches. Only fixed
/// read-only commands run, and only with names [`valid_name`] accepts.
///
/// # Errors
/// Dokku is not installed, or its app list cannot be read.
pub async fn read(shell: &dyn Shell, host: &str) -> Result<Inventory, String> {
    let mut inv = Inventory {
        host: host.to_string(),
        apps: Vec::new(),
        services: Vec::new(),
        skipped: Vec::new(),
    };
    let names = parse_list(&dokku(shell, host, &["apps:list"]).await?);
    for name in names {
        if !valid_name(&name) || !safe_arg(&name) {
            inv.skipped.push(refused(name));
            continue;
        }
        match read_app(shell, host, &name).await {
            Ok(a) => inv.apps.push(a),
            Err(reason) => inv.skipped.push(Skipped { name, reason }),
        }
    }
    for (plugin, kind) in PLUGINS {
        // A plugin that is not installed fails: nothing to read.
        let Ok(list) = dokku(shell, host, &[&format!("{plugin}:list")]).await else {
            continue;
        };
        for name in parse_list(&list) {
            if !valid_name(&name) {
                inv.skipped.push(refused(name));
                continue;
            }
            match dokku(shell, host, &[&format!("{plugin}:info"), &name]).await {
                Ok(text) => inv.services.push(ServiceRead {
                    plugin,
                    kind,
                    name,
                    info: parse_report(&text),
                }),
                Err(reason) => inv.skipped.push(Skipped { name, reason }),
            }
        }
    }
    Ok(inv)
}

fn refused(name: String) -> Skipped {
    Skipped {
        name,
        reason: "Its name is not one Dokku makes, so Roolify does not pass it to a command.".into(),
    }
}

async fn read_app(shell: &dyn Shell, host: &str, app: &str) -> Result<AppRead, String> {
    let cmds: Vec<String> = REPORTS.iter().map(|r| format!("{r}:report")).collect();
    // One channel each over the same master; sshd allows 10 by default.
    let (config, reports) = tokio::join!(
        async { dokku(shell, host, &["config:export", "--format", "json", app]).await },
        futures_util::future::join_all(
            cmds.iter()
                .map(|c| async move { dokku(shell, host, &[c, app]).await })
        ),
    );
    let env: BTreeMap<String, String> = serde_json::from_str(&config?)
        .map_err(|e| format!("Its variables did not read as JSON: {e}"))?;
    let mut out = BTreeMap::new();
    for (name, text) in REPORTS.into_iter().zip(reports) {
        out.insert(name, parse_report(&text?));
    }
    Ok(AppRead {
        name: app.to_string(),
        env,
        reports: out,
    })
}

impl AppRead {
    fn get(&self, report: &str, key: &str) -> &str {
        self.reports
            .get(report)
            .and_then(|r| r.get(key))
            .map_or("", String::as_str)
    }
}

/// `true` for a 40 or 64 digit hex commit id.
fn is_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Where an App's code comes from: (`git`, URL, branch) or (`image`,
/// image, ""), and notes.
fn source(a: &AppRead, host: &str) -> ((String, String, String), Vec<String>) {
    let mut notes = Vec::new();
    let meta = a.get("apps", "app deploy source metadata");
    match a.get("apps", "app deploy source") {
        "git-sync" => {
            let (url, rev) = meta.rsplit_once('#').unwrap_or((meta, ""));
            if let Some(url) = git_url(url, &mut notes) {
                let branch = [
                    if is_sha(rev) { "" } else { rev },
                    a.get("git", "git deploy branch"),
                    a.get("git", "git computed deploy branch"),
                ]
                .into_iter()
                .find(|b| !b.is_empty())
                .unwrap_or("main")
                .to_string();
                if is_sha(rev) {
                    notes.push(format!(
                        "Dokku built commit {}; Roolify follows branch {branch}: check it is the right one.",
                        &rev[..7]
                    ));
                }
                return (("git".into(), url, branch), notes);
            }
        }
        "docker-image" => {
            let image = if meta.is_empty() {
                a.get("git", "git source image")
            } else {
                meta
            };
            if !image.starts_with("dokku/") && apps::validate_image(image).is_ok() {
                return (("image".into(), image.into(), String::new()), notes);
            }
        }
        _ => {}
    }
    notes.push(format!(
        "Its code stays in Dokku: the App runs the image dokku/{0}:latest, which exists only on {host}. Deploy it there, or push the image to a registry, or switch the App to its Git repository.",
        a.name
    ));
    (
        (
            "image".into(),
            format!("dokku/{}:latest", a.name),
            String::new(),
        ),
        notes,
    )
}

/// A synced repository's URL without any login in it.
fn git_url(raw: &str, notes: &mut Vec<String>) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let Ok(mut u) = Url::parse(raw) else {
        // scp-like `git@host:owner/repo.git`
        return Some(raw.to_string());
    };
    if !u.username().is_empty() || u.password().is_some() {
        let _ = u.set_username("");
        let _ = u.set_password(None);
        notes.push(
            "Its Git URL carried a login, left out: add the repository's credentials as a Git source in Roolify."
                .into(),
        );
    }
    Some(u.to_string())
}

/// The container port Dokku's proxy sends HTTP to, and port maps that
/// are not HTTP.
fn ports(a: &AppRead) -> (String, Vec<String>) {
    let map = [
        a.get("ports", "ports map"),
        a.get("ports", "ports map detected"),
        // Before Dokku 0.31 the proxy plugin reported it.
        a.get("ports", "proxy port map"),
    ]
    .into_iter()
    .find(|m| !m.is_empty())
    .unwrap_or_default();
    let mut port = String::new();
    let mut other = Vec::new();
    for m in map.split_whitespace() {
        let mut parts = m.split(':');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("http" | "https"), _, Some(p)) if p.parse::<u16>().is_ok() => {
                if port.is_empty() {
                    port = p.to_string();
                }
            }
            _ => other.push(m.to_string()),
        }
    }
    (port, other)
}

/// The app's vhosts Roolify routes: its generated sslip.io and nip.io
/// names point at the old server and stay behind.
fn domains(a: &AppRead) -> Vec<String> {
    if a.get("domains", "domains app enabled") == "false" {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for d in a.get("domains", "domains app vhosts").split_whitespace() {
        let d = d.to_ascii_lowercase();
        if !d.ends_with(".sslip.io") && !d.ends_with(".nip.io") && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Notes on what ran besides one web container.
fn processes(a: &AppRead) -> Vec<String> {
    let mut web = 0;
    let mut others: Vec<String> = Vec::new();
    for key in a.reports.get("ps").into_iter().flat_map(BTreeMap::keys) {
        let Some(rest) = key.strip_prefix("status ") else {
            continue;
        };
        let kind = rest.rsplit_once(' ').map_or(rest, |(k, _)| k);
        if kind == "web" {
            web += 1;
        } else if !others.iter().any(|o| o == kind) {
            others.push(kind.to_string());
        }
    }
    let mut notes = Vec::new();
    if web > 1 {
        notes.push(format!("Dokku ran {web} web containers; Roolify runs one."));
    }
    if !others.is_empty() {
        notes.push(format!(
            "Dokku also ran {}: add each as a worker component with its Procfile command.",
            others.join(", ")
        ));
    }
    notes
}

/// Bind mounts, as notes: their data stays on the Dokku server.
fn mounts(a: &AppRead) -> Vec<String> {
    let run = a.get("storage", "storage run mounts");
    run.split("-v ")
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| {
            let (host, container) = m.split_once(':').unwrap_or((m, m));
            let container = container.split(':').next().unwrap_or(container);
            format!(
                "Its mount {host} at {container} stays behind: add a volume at {container} and copy the data."
            )
        })
        .collect()
}

/// Notes on how Dokku built it, for an App Roolify builds from Git.
fn builder_note(a: &AppRead) -> Option<String> {
    match a.get("builder", "builder computed selected") {
        "" | "dockerfile" => None,
        b => Some(format!(
            "Dokku built it with {b}; Roolify builds the repository's Dockerfile, or with Railpack when there is none."
        )),
    }
}

/// The plan for what was read. Slugs are the wanted ones; the core makes
/// them free.
#[must_use]
pub fn plan(inv: Inventory) -> Plan {
    let mut items = Vec::new();
    // The host each service answers on inside Dokku, as its links put it
    // in an app's variables, to the item key of that service.
    let hosts: BTreeMap<String, String> = inv
        .services
        .iter()
        .map(|s| {
            (
                format!("dokku-{}-{}", s.plugin, s.name),
                format!("{}:{}", s.plugin, s.name),
            )
        })
        .collect();
    for a in &inv.apps {
        let ((kind, from, branch), mut notes) = source(a, &inv.host);
        let rev_var = match a.get("git", "git rev env var") {
            "" => "GIT_REV",
            v => v,
        };
        let mut vars = Vec::new();
        let mut links = Vec::new();
        let mut stale = Vec::new();
        for (k, v) in &a.env {
            if k.starts_with("DOKKU_") || k == rev_var {
                continue;
            }
            let host = Url::parse(v)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default();
            if let Some(key) = hosts.get(&host) {
                links.push((k.clone(), key.clone()));
                continue;
            }
            if host.starts_with("dokku-") {
                stale.push(k.clone());
            }
            vars.push(Var {
                key: k.clone(),
                value: Some(v.clone()),
                runtime: true,
            });
        }
        if !stale.is_empty() {
            notes.push(format!(
                "{} point at a Dokku service that is not imported: set them after.",
                stale.join(", ")
            ));
        }
        let (env, env_notes) = variables(vars);
        notes.extend(env_notes);
        let (port, other_ports) = ports(a);
        if !other_ports.is_empty() {
            notes.push(format!(
                "Port maps {} stay behind: publish them from Advanced ports.",
                other_ports.join(" ")
            ));
        }
        if kind == "git" {
            notes.extend(builder_note(a));
        }
        notes.extend(processes(a));
        notes.extend(mounts(a));
        let domains = domains(a);
        let what = if kind == "git" {
            format!("Git {from} ({branch})")
        } else {
            format!("Image {from}")
        };
        let build = if kind == "git" {
            let dir = a.get("builder", "builder build dir");
            (dir.trim_matches('/').to_string(), String::new())
        } else {
            (String::new(), String::new())
        };
        let slug = slugify(&a.name, 29);
        let form = apps::AppForm {
            slug: slug.clone(),
            source: kind.clone(),
            image: if kind == "image" {
                from.clone()
            } else {
                String::new()
            },
            git_url: if kind == "git" { from } else { String::new() },
            git_branch: branch,
            port,
            domain: domains.first().cloned().unwrap_or_default(),
            domains: domains
                .iter()
                .skip(1)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
            command: a.get("ps", "ps start cmd").to_string(),
            ..Default::default()
        };
        items.push(Item {
            key: a.name.clone(),
            name: a.name.clone(),
            project: "dokku".into(),
            environment: environments::DEFAULT_NAME.into(),
            slug,
            what,
            domains,
            vars: env.len(),
            notes,
            make: Make::App {
                form: Box::new(form),
                build,
                env,
                links,
            },
            project_name: "Dokku".into(),
            app: String::new(),
            joins: None,
            imported: None,
        });
    }
    let mut skipped = inv.skipped;
    for s in inv.services {
        let Some(kind) = databases::find(s.kind) else {
            continue;
        };
        let get = |k: &str| s.info.get(k).map_or("", String::as_str);
        let mut image = get("version").to_string();
        if image.is_empty() && !get("image").is_empty() {
            image = format!("{}:{}", get("image"), get("image version"));
        }
        let mut notes = vec![format!(
            "Starts empty with a new password: `dokku {}:export {}` gives a dump to load with Import dump.",
            s.plugin, s.name
        )];
        if apps::validate_image(&image).is_err() {
            notes.push(format!(
                "Dokku ran {}; Roolify starts {} instead.",
                if image.is_empty() {
                    "an unknown image"
                } else {
                    &image
                },
                kind.image
            ));
            image = kind.image.to_string();
        }
        if !matches!(get("exposed ports"), "" | "-") {
            notes.push("Its public port stays closed; an Admin opens it from the Overview.".into());
        }
        items.push(Item {
            key: format!("{}:{}", s.plugin, s.name),
            name: s.name.clone(),
            project: "dokku".into(),
            environment: environments::DEFAULT_NAME.into(),
            slug: slugify(&s.name, 29),
            what: format!("{} {image}", kind.label),
            domains: Vec::new(),
            vars: 0,
            notes,
            make: Make::Database {
                kind: kind.kind,
                image,
            },
            project_name: "Dokku".into(),
            app: String::new(),
            joins: None,
            imported: None,
        });
    }
    skipped.sort_by(|a, b| a.name.cmp(&b.name));
    Plan {
        source: Source::Dokku,
        host: inv.host,
        items,
        skipped,
        plain_http: Vec::new(),
    }
}
