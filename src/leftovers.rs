//! What Coolify leaves on a machine once Roolify has taken over, read
//! only: its containers, its network, `/data/coolify`, its key in root's
//! `authorized_keys` and its scheduled backups. Each item says whether
//! Roolify still uses it, whether it is safe to remove, or that it needs
//! a look by hand. Nothing here removes anything.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use loco_rs::app::AppContext;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::{
    boot::CADDY_NAME,
    models::_entities::{apps, backup_jobs, servers},
    proxy::handoff::{self, FALLBACK, FALLBACK_NETWORK},
    servers::Shell,
};

/// Coolify's own containers: the panel and what it runs beside it.
const PANEL: [&str; 5] = [
    "coolify",
    "coolify-db",
    "coolify-redis",
    "coolify-realtime",
    "coolify-sentinel",
];
/// Serves the proxy's error pages: it lives and goes with [`FALLBACK`].
const ERROR_PAGES: &str = "coolify-proxy-error-pages";
/// On the nginx container that publishes a Coolify database's port.
const DB_PROXY_LABEL: &str = "coolify.databaseProxyConfigVersion";
const DATA_DIR: &str = "/data/coolify";
const AUTHORIZED_KEYS: &str = "/root/.ssh/authorized_keys";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Roolify still uses it: leave it.
    InUse,
    /// Nothing Roolify runs needs it.
    Safe,
    /// Roolify cannot tell: look before removing.
    ByHand,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    /// container, network, folder, ssh key or backups.
    pub kind: &'static str,
    pub name: String,
    pub verdict: Verdict,
    pub why: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// Backups that stop with Coolify and have no Roolify schedule: shown first.
    pub warnings: Vec<String>,
    pub items: Vec<Item>,
}

/// A Coolify scheduled backup, from its API.
#[derive(Debug, Clone)]
pub struct CoolifyBackup {
    /// The database's uuid, which is also its container's name.
    pub database: String,
    pub name: String,
    pub frequency: String,
}

/// What Roolify knows about the machine, gathered before reading it.
#[derive(Debug, Clone, Default)]
pub struct Known {
    /// Adopted container name -> whether Roolify has a backup schedule for it.
    pub adopted: HashMap<String, bool>,
    /// The handoff to Roolify's Caddy is active: `coolify-proxy` still
    /// answers for domains not yet moved.
    pub handoff_active: bool,
    /// `None`: no token given, so Coolify's backups are unknown.
    pub backups: Option<Vec<CoolifyBackup>>,
    /// The key blob of every server's own key (`servers.ssh_key_pub`): the
    /// panel logs in with these.
    pub own_keys: HashSet<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Ps {
    #[serde(rename = "Names")]
    names: String,
    #[serde(rename = "Labels")]
    labels: String,
}

/// `docker ps --format json` prints one object per line.
fn containers(out: &str) -> Vec<(String, HashMap<String, String>)> {
    out.lines()
        .filter_map(|l| serde_json::from_str::<Ps>(l).ok())
        .map(|p| {
            let labels = p
                .labels
                .split(',')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            (p.names, labels)
        })
        .collect()
}

/// The containers on a network, from `docker network inspect`.
fn network_members(out: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(out).unwrap_or_default();
    v[0]["Containers"]
        .as_object()
        .map(|c| {
            c.values()
                .filter_map(|m| m["Name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// The keys in `authorized_keys` worth a line: every key in `own` (the
/// panel logs in with it), and each key whose comment names Coolify. A key
/// shows as its comment and SHA256 fingerprint; the key itself is never kept.
fn keys(out: &str, own: &HashSet<String>) -> Vec<Item> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (_, blob) = (f.next()?, f.next()?);
            let comment = f.collect::<Vec<_>>().join(" ");
            // Who made the key comes from the key first: a server may be
            // called anything, "coolify-apps" included.
            let (verdict, why) = if own.contains(blob) {
                (Verdict::InUse, "Roolify's own key: the panel logs in to this server with it. Removing this line cuts Roolify off.")
            } else if !comment.to_ascii_lowercase().contains("coolify") {
                return None;
            } else if comment.starts_with("roolify-") {
                (Verdict::ByHand, "Named like a key a Roolify panel made, but no server in this panel uses it. Make sure no other panel does before removing this line.")
            } else {
                (Verdict::Safe, "Lets Coolify log in as root. Roolify connects with its own key; remove this line once Coolify is off.")
            };
            let raw = base64::engine::general_purpose::STANDARD
                .decode(blob)
                .ok()?;
            let fp =
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(sha2::Sha256::digest(&raw));
            Some(item("ssh key", format!("{comment} (SHA256:{fp})"), verdict, why))
        })
        .collect()
}

fn item(
    kind: &'static str,
    name: impl Into<String>,
    verdict: Verdict,
    why: impl Into<String>,
) -> Item {
    Item {
        kind,
        name: name.into(),
        verdict,
        why: why.into(),
    }
}

/// Read the machine `shell` reaches and judge each leftover.
pub async fn check(shell: &dyn Shell, known: &Known) -> Report {
    let mut r = Report::default();
    let run = |argv: &'static [&'static str]| async move { shell.run(argv).await.ok() };

    // Containers.
    let ps = run(&["docker", "ps", "--all", "--format", "json"]).await;
    let listed = ps.as_ref().filter(|p| p.code == Some(0));
    if listed.is_none() {
        r.items.push(item(
            "container",
            "Docker",
            Verdict::ByHand,
            "Could not list containers: run docker ps --all there.",
        ));
    }
    let all = listed.map(|p| containers(&p.stdout)).unwrap_or_default();
    for (name, labels) in &all {
        let coolify_type = labels.get("coolify.type").map(String::as_str);
        let it = if PANEL.contains(&name.as_str()) {
            item(
                "container",
                name,
                Verdict::Safe,
                "Part of Coolify itself: goes once Coolify is switched off.",
            )
        } else if name == FALLBACK {
            if known.handoff_active {
                item("container", name, Verdict::InUse, "Still answers for the domains not yet moved to Roolify. Finish the handoff first.")
            } else {
                item(
                    "container",
                    name,
                    Verdict::ByHand,
                    "Coolify's proxy. Remove it only after Roolify's Caddy serves every domain.",
                )
            }
        } else if name == ERROR_PAGES {
            if known.handoff_active {
                item("container", name, Verdict::InUse, "Part of Coolify's proxy, which still answers for the domains not yet moved. It goes with coolify-proxy.")
            } else {
                item(
                    "container",
                    name,
                    Verdict::ByHand,
                    "Part of Coolify's proxy: remove it together with coolify-proxy.",
                )
            }
        } else if let Some(db) = name
            .strip_suffix("-proxy")
            .filter(|_| labels.contains_key(DB_PROXY_LABEL))
        {
            let why = if known.adopted.contains_key(db) {
                "Publishes the port of a database Roolify adopted. A standby or an outside client may connect through it: check before removing it."
            } else {
                "Publishes a Coolify database's port outside the server. A standby or an outside client may connect through it: check before removing it."
            };
            item("container", name, Verdict::ByHand, why)
        } else if let Some(&backed) = known.adopted.get(name) {
            let why = if backed {
                "Adopted by Roolify: Roolify runs this database now. Switch it off in Coolify, never delete it there (that deletes the container and its volume)."
            } else {
                "Adopted by Roolify, with no Roolify backup schedule yet. Never delete it in Coolify (that deletes the container and its volume)."
            };
            item("container", name, Verdict::InUse, why)
        } else if coolify_type == Some("database") {
            item("container", name, Verdict::ByHand, "A Coolify database Roolify has not adopted. Make sure its data is in Roolify before removing it.")
        } else if labels.get("coolify.managed").is_some_and(|v| v == "true")
            || coolify_type.is_some()
        {
            item(
                "container",
                name,
                Verdict::ByHand,
                "Run by Coolify. Remove it once its Roolify copy serves its domain.",
            )
        } else {
            continue;
        };
        r.items.push(it);
    }

    // The network.
    if let Some(n) = run(&["docker", "network", "inspect", FALLBACK_NETWORK])
        .await
        .filter(|n| n.code == Some(0))
    {
        let users: Vec<String> = network_members(&n.stdout)
            .into_iter()
            .filter(|m| m == CADDY_NAME || known.adopted.contains_key(m))
            .collect();
        r.items.push(if users.is_empty() {
            item("network", FALLBACK_NETWORK, Verdict::Safe, "No Roolify container is on it. Docker refuses to remove it while any container still is.")
        } else {
            item("network", FALLBACK_NETWORK, Verdict::InUse, format!("Roolify uses it: {}.", users.join(", ")))
        });
    }

    // The folder.
    if run(&["ls", DATA_DIR])
        .await
        .is_some_and(|l| l.code == Some(0))
    {
        r.items.push(if known.handoff_active {
            item("folder", DATA_DIR, Verdict::InUse, "Holds the configuration of coolify-proxy, which still answers for domains not yet moved.")
        } else {
            item("folder", DATA_DIR, Verdict::ByHand, "Coolify's configuration, SSH keys and local backups. Copy backups/ somewhere safe before removing it.")
        });
    }

    // Coolify's key.
    match run(&["cat", AUTHORIZED_KEYS])
        .await
        .filter(|k| k.code == Some(0))
    {
        Some(k) => r.items.extend(keys(&k.stdout, &known.own_keys)),
        None => r.items.push(item(
            "ssh key",
            AUTHORIZED_KEYS,
            Verdict::ByHand,
            "Could not read it. Look for a line whose comment names coolify, and keep the line ending in roolify-<server name>.",
        )),
    }

    // Coolify's scheduled backups.
    match &known.backups {
        None => r.items.push(item(
            "backups",
            "Coolify scheduled backups",
            Verdict::ByHand,
            "Unknown: give a Coolify API token to list them. They stop when Coolify does.",
        )),
        Some(list) => {
            let here: HashSet<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
            for b in list.iter().filter(|b| here.contains(b.database.as_str())) {
                let covered = known.adopted.get(&b.database) == Some(&true);
                if !covered {
                    r.warnings.push(format!(
                        "Coolify backs up {} ({}) and Roolify has no backup schedule for it: backups stop when Coolify does.",
                        b.name, b.frequency
                    ));
                }
                r.items.push(item(
                    "backups",
                    format!("{} ({})", b.name, b.frequency),
                    if covered {
                        Verdict::Safe
                    } else {
                        Verdict::ByHand
                    },
                    if covered {
                        "Stops with Coolify; Roolify backs this database up on its own schedule."
                    } else {
                        "Stops with Coolify. Set a Roolify backup schedule first."
                    },
                ));
            }
        }
    }
    r
}

/// `(container, app_id)` of every container Roolify adopted on `server`,
/// read from `apps.adopted_server_id` (NULL: the panel host).
async fn adopted(
    db: &DatabaseConnection,
    server: Option<i64>,
) -> Result<Vec<(String, i64)>, sea_orm::DbErr> {
    let on = match server {
        Some(id) => apps::Column::AdoptedServerId.eq(id),
        None => apps::Column::AdoptedServerId.is_null(),
    };
    Ok(apps::Entity::find()
        .filter(apps::Column::AdoptedContainer.is_not_null())
        .filter(on)
        .all(db)
        .await?
        .into_iter()
        .filter_map(|a| Some((a.adopted_container?, a.id)))
        .collect())
}

/// Whether the handoff on `server` is active.
async fn handoff_active(ctx: &AppContext, server: Option<i64>) -> bool {
    handoff::status_for(ctx, server)
        .await
        .is_ok_and(|s| s.is_active())
}

/// The report for the panel host (`None`) or a server, with Coolify's
/// backups when `backups` is given.
///
/// # Errors
/// The server is gone or cannot be reached, or the database failed.
pub async fn report(
    ctx: &AppContext,
    server: Option<i64>,
    backups: Option<Vec<CoolifyBackup>>,
) -> Result<Report, String> {
    let shell: std::sync::Arc<dyn Shell> = match server {
        None => ctx
            .shared_store
            .get::<std::sync::Arc<dyn Shell>>()
            .ok_or("No shell for the panel host.")?,
        Some(id) => {
            let s = servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await
                .map_err(|e| e.to_string())?
                .ok_or("That server is gone.")?;
            let deps = crate::deploy::Deps::from_ctx(ctx).map_err(|e| e.to_string())?;
            crate::servers::remote(&deps, &s)
                .await
                .map_err(|e| format!("Could not reach {}: {e}", s.name))?
                .shell
        }
    };
    // Every server's key, not only this one's: no panel key is a leftover.
    let own_keys = servers::Entity::find()
        .all(&ctx.db)
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .filter_map(|s| s.ssh_key_pub.split_whitespace().nth(1).map(String::from))
        .collect();
    let mut known = Known {
        handoff_active: handoff_active(ctx, server).await,
        backups,
        own_keys,
        ..Known::default()
    };
    for (container, app) in adopted(&ctx.db, server).await.map_err(|e| e.to_string())? {
        let backed = backup_jobs::Entity::find()
            .filter(backup_jobs::Column::AppId.eq(app))
            .filter(backup_jobs::Column::Enabled.eq(true))
            .one(&ctx.db)
            .await
            .map_err(|e| e.to_string())?
            .is_some();
        known.adopted.insert(container, backed);
    }
    Ok(check(shell.as_ref(), &known).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coolify_key_shows_its_comment_and_fingerprint_only() {
        // A made-up ed25519 key.
        let blob = "AAAAC3NzaC1lZDI1NTE5AAAAIGb8ZzPq9sO4Qbq9rJ1p1qzQyv0pYzKkC5m0c3a4b5c6";
        let keys = keys(
            &format!("ssh-ed25519 {blob} root@coolify\nssh-ed25519 {blob} roolify-web\n"),
            &HashSet::new(),
        );
        assert_eq!(keys.len(), 1);
        assert!(keys[0].name.starts_with("root@coolify (SHA256:"));
        assert!(!keys[0].name.contains(blob));
    }
}
