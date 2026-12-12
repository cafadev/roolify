//! The handoff: Caddy takes ports 80/443 from the other platform's proxy
//! (Coolify's Traefik, container `coolify-proxy`) on the panel host, and
//! that proxy keeps answering on a docker network for every domain not yet
//! moved. How the proxy was created is saved before anything changes, so a
//! restore, even after a crash halfway, puts it back exactly as it was.

use chrono::{DateTime, FixedOffset};
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, EntityTrait, ModelTrait};
use serde_json::Value;

use crate::{
    boot::{caddy_spec, CADDY_NAME},
    deploy::Deps,
    engine::Engine,
    models::_entities::proxy_handoffs,
};

/// Coolify's proxy, as its `/data/coolify/proxy/docker-compose.yml` names it.
pub const FALLBACK: &str = "coolify-proxy";
/// The docker network Coolify puts its proxy and Apps on.
pub const FALLBACK_NETWORK: &str = "coolify";
/// 443/udp too: Coolify publishes HTTP/3 there, and a browser that found it
/// would keep reaching Traefik for a domain already cut over.
const WEB_PORTS: [&str; 3] = ["80/tcp", "443/tcp", "443/udp"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffStatus {
    /// Nothing handed over: the other proxy, if any, holds 80/443.
    None,
    Active {
        fallback: String,
        since: DateTime<FixedOffset>,
    },
    /// The record and reality disagree, with why and what to do.
    Broken { why: String },
}

impl HandoffStatus {
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }
}

/// What a handoff would change, read before doing it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Preview {
    pub fallback: String,
    pub image: String,
    pub ports: Vec<String>,
    pub network: String,
}

/// Whether a create record publishes host port 80 or 443.
#[must_use]
pub fn publishes_web(record: &Value) -> bool {
    WEB_PORTS.iter().any(|p| {
        record["HostConfig"]["PortBindings"][p]
            .as_array()
            .is_some_and(|b| !b.is_empty())
    })
}

/// `record` with host ports 80 and 443 taken out; everything else kept.
#[must_use]
pub fn without_web(record: &Value) -> Value {
    let mut r = record.clone();
    if let Some(b) = r["HostConfig"]["PortBindings"].as_object_mut() {
        for p in WEB_PORTS {
            b.remove(p);
        }
    }
    r
}

/// `current` (the proxy as it runs now, perhaps re-created by a Coolify
/// update) with `saved`'s ports 80/443 put back.
#[must_use]
pub fn with_web(current: &Value, saved: &Value) -> Value {
    let mut r = without_web(current);
    if !r["HostConfig"]["PortBindings"].is_object() {
        r["HostConfig"]["PortBindings"] = serde_json::json!({});
    }
    for p in WEB_PORTS {
        let b = &saved["HostConfig"]["PortBindings"][p];
        if !b.is_null() {
            r["HostConfig"]["PortBindings"][p] = b.clone();
        }
    }
    r
}

/// The network Caddy joins to reach the proxy: Coolify's when it is on
/// it, else its first.
fn network_of(record: &Value) -> Option<String> {
    let nets = record["NetworkingConfig"]["EndpointsConfig"].as_object()?;
    if nets.contains_key(FALLBACK_NETWORK) {
        return Some(FALLBACK_NETWORK.into());
    }
    nets.keys().next().cloned()
}

fn ports_of(record: &Value) -> Vec<String> {
    record["HostConfig"]["PortBindings"]
        .as_object()
        .map(|b| {
            b.iter()
                .flat_map(|(inside, hosts)| {
                    hosts
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |h| {
                            format!("{} -> {inside}", h["HostPort"].as_str().unwrap_or("?"))
                        })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The proxy a handoff would take 80/443 from, or `None` when there is
/// none on this host or it does not publish them.
///
/// # Errors
/// Docker failure.
pub async fn preview(engine: &dyn Engine) -> Result<Option<Preview>> {
    let Some(record) = engine.create_record(FALLBACK).await? else {
        return Ok(None);
    };
    if !publishes_web(&record) {
        return Ok(None);
    }
    Ok(Some(Preview {
        fallback: FALLBACK.into(),
        image: record["Image"].as_str().unwrap_or_default().into(),
        ports: ports_of(&record),
        network: network_of(&record).unwrap_or_default(),
    }))
}

/// Whether Caddy may publish 80/443: not while the other proxy holds them.
///
/// # Errors
/// Docker failure.
pub async fn caddy_binds_web(engine: &dyn Engine) -> Result<bool> {
    Ok(!engine
        .create_record(FALLBACK)
        .await?
        .is_some_and(|r| publishes_web(&r)))
}

/// The handoff row, if any.
///
/// # Errors
/// Database failure.
pub async fn current<C: ConnectionTrait>(db: &C) -> Result<Option<proxy_handoffs::Model>> {
    Ok(proxy_handoffs::Entity::find().one(db).await?)
}

/// Where the handoff stands, checked against Docker.
///
/// # Errors
/// Database or Docker failure.
pub async fn status_with<C: ConnectionTrait>(db: &C, engine: &dyn Engine) -> Result<HandoffStatus> {
    let Some(row) = current(db).await? else {
        return Ok(HandoffStatus::None);
    };
    Ok(match engine.create_record(&row.fallback).await? {
        None => HandoffStatus::Broken {
            why: format!(
                "The container {} is gone, so domains not yet moved get no answer. \
                 Restore creates it again as it was.",
                row.fallback
            ),
        },
        Some(r) if publishes_web(&r) => HandoffStatus::Broken {
            why: format!(
                "{} publishes ports 80/443 again (a Coolify update may have re-created it), \
                 so Caddy cannot take them. Restore, then hand off again.",
                row.fallback
            ),
        },
        Some(_) => HandoffStatus::Active {
            fallback: row.fallback,
            since: row.created_at,
        },
    })
}

/// [`status_with`] on the panel host.
///
/// # Errors
/// Database or Docker failure, or boot left no engine.
pub async fn status(ctx: &AppContext) -> Result<HandoffStatus> {
    let deps = Deps::from_ctx(ctx)?;
    status_with(&ctx.db, deps.engine.as_ref()).await
}

/// Re-run Caddy, publishing 80/443 or not.
async fn rerun_caddy(deps: &Deps, bind: bool) -> Result<()> {
    let engine = deps.engine.as_ref();
    engine.remove(CADDY_NAME).await?;
    engine
        .run(&caddy_spec(&deps.settings.data_dir.join("caddy"), bind))
        .await
}

/// Take 80/443 from the other proxy: save its record, re-create it without
/// those ports, then let Caddy publish them and reach it on its network.
/// `deps` must be the panel host's.
///
/// # Errors
/// `BadRequest` when there is nothing to hand over or it was done already;
/// Docker, database or Caddy failure otherwise, after which Restore works.
pub async fn hand_off(deps: &Deps) -> Result<()> {
    let engine = deps.engine.as_ref();
    if current(&deps.db).await?.is_some() {
        return Err(Error::BadRequest(
            "The ports were already handed over. Restore first to do it again.".into(),
        ));
    }
    let record = match engine.create_record(FALLBACK).await? {
        Some(r) if publishes_web(&r) => r,
        _ => {
            return Err(Error::BadRequest(format!(
            "No container {FALLBACK} publishes ports 80/443 on this server: nothing to hand over."
        )))
        }
    };
    let network = network_of(&record).ok_or_else(|| {
        Error::BadRequest(format!(
            "{FALLBACK} is on no docker network Caddy could reach it on."
        ))
    })?;
    // Saved first: whatever fails next, Restore knows how it was.
    proxy_handoffs::ActiveModel {
        fallback: Set(FALLBACK.into()),
        network: Set(network.clone()),
        record: Set(record.to_string()),
        ..Default::default()
    }
    .insert(&deps.db)
    .await?;
    let kept = "The record is saved: Restore puts the proxy back as it was.";
    let step = async {
        engine.recreate(FALLBACK, &without_web(&record)).await?;
        rerun_caddy(deps, true).await?;
        engine.connect(CADDY_NAME, &network, &[]).await?;
        deps.sync_proxy(&deps.db).await
    };
    step.await
        .map_err(|e| Error::string(&format!("The handoff stopped halfway: {e}. {kept}")))
}

/// Put the other proxy back: Caddy gives 80/443 up first. The proxy as it
/// runs now keeps its settings (a Coolify update since the handoff stays)
/// and gets its recorded ports 80/443 back; when it is gone, the record
/// is created again whole.
///
/// # Errors
/// `BadRequest` with no handoff; Docker, database or Caddy failure.
pub async fn restore(deps: &Deps) -> Result<()> {
    let Some(row) = current(&deps.db).await? else {
        return Err(Error::BadRequest("Nothing was handed over.".into()));
    };
    let saved: Value = serde_json::from_str(&row.record).map_err(Error::wrap)?;
    let record = match deps.engine.create_record(&row.fallback).await? {
        Some(now) => with_web(&now, &saved),
        None => saved,
    };
    rerun_caddy(deps, false).await?;
    deps.engine.recreate(&row.fallback, &record).await?;
    row.delete(&deps.db).await?;
    deps.sync_proxy(&deps.db).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn coolify() -> Value {
        json!({
            "Image": "traefik:v3.1",
            "HostConfig": {"PortBindings": {
                "80/tcp": [{"HostIp": "", "HostPort": "80"}],
                "443/tcp": [{"HostIp": "", "HostPort": "443"}],
                "8080/tcp": [{"HostIp": "", "HostPort": "8080"}],
            }},
            "NetworkingConfig": {"EndpointsConfig": {"coolify": {"Aliases": []}}},
        })
    }

    #[test]
    fn only_80_and_443_leave_and_the_rest_stays() {
        let r = coolify();
        assert!(publishes_web(&r));
        let w = without_web(&r);
        assert!(!publishes_web(&w));
        assert!(w["HostConfig"]["PortBindings"]["8080/tcp"].is_array());
        assert_eq!(w["Image"], r["Image"]);
        assert_eq!(network_of(&r).as_deref(), Some("coolify"));
        // A Coolify update since: its new image stays, the ports come back.
        let mut updated = w.clone();
        updated["Image"] = json!("traefik:v3.8");
        let back = with_web(&updated, &r);
        assert_eq!(back["Image"], "traefik:v3.8");
        assert_eq!(
            back["HostConfig"]["PortBindings"],
            r["HostConfig"]["PortBindings"]
        );
    }
}
