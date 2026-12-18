//! The handoff: Caddy takes ports 80/443 from the other platform's proxy
//! (Coolify's Traefik, container `coolify-proxy`) on the panel host or on
//! a server Roolify manages over SSH (one handoff per server), and
//! that proxy keeps answering on a docker network for every domain not yet
//! moved. How the proxy was created is saved before anything changes, so a
//! restore, even after a crash halfway, puts it back exactly as it was.

use chrono::{DateTime, FixedOffset};
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, ModelTrait,
    QueryFilter,
};
use serde_json::Value;

use crate::{
    boot::{caddy_spec, remote_caddy_spec, CADDY_NAME},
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

/// The private ranges Docker networks use. Once the proxy publishes no web
/// port, every peer of its web entrypoints is a container on its networks.
// ponytail: any container on those networks can set the visitor address;
// narrow to Caddy's address if that ever matters.
const TRUSTED: &str = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7";
const TRUST_FLAG: &str = ".forwardedheaders.trustedips=";

/// The Traefik entrypoints `cmd` declares, as `--entrypoints.<name>.address`.
fn entrypoints(cmd: &[Value]) -> Vec<String> {
    cmd.iter()
        .filter_map(Value::as_str)
        .filter_map(|a| {
            let a = a.to_ascii_lowercase();
            let name = a.strip_prefix("--entrypoints.")?.split_once(".address=")?.0;
            Some(name.to_string())
        })
        .collect()
}

/// `record` with the host ports 80 and 443 taken out and nothing else: the
/// ports go, and so do the trust flags a handoff added.
fn bare(record: &Value) -> Value {
    let mut r = record.clone();
    if let Some(b) = r["HostConfig"]["PortBindings"].as_object_mut() {
        for p in WEB_PORTS {
            b.remove(p);
        }
    }
    if let Some(cmd) = r.get_mut("Cmd").and_then(Value::as_array_mut) {
        cmd.retain(|a| {
            !a.as_str().is_some_and(|a| {
                a.ends_with(TRUSTED) && a.to_ascii_lowercase().contains(TRUST_FLAG)
            })
        });
    }
    r
}

/// `record` as the handed-over proxy runs: host ports 80 and 443 taken
/// out, and each Traefik entrypoint told to trust the forwarded headers of
/// its peers, so an App behind it still sees the visitor's address that
/// Caddy sends in `X-Forwarded-For`. Everything else is kept.
#[must_use]
pub fn without_web(record: &Value) -> Value {
    let mut r = bare(record);
    if let Some(cmd) = r.get_mut("Cmd").and_then(Value::as_array_mut) {
        for name in entrypoints(cmd) {
            cmd.push(Value::String(format!(
                "--entrypoints.{name}{TRUST_FLAG}{TRUSTED}"
            )));
        }
    }
    r
}

/// `current` (the proxy as it runs now, perhaps re-created by a Coolify
/// update) with `saved`'s ports 80/443 put back.
#[must_use]
pub fn with_web(current: &Value, saved: &Value) -> Value {
    let mut r = bare(current);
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

/// The handoff row of `server` (`None`: the panel host), if any.
///
/// # Errors
/// Database failure.
pub async fn current<C: ConnectionTrait>(
    db: &C,
    server: Option<i64>,
) -> Result<Option<proxy_handoffs::Model>> {
    let col = proxy_handoffs::Column::ServerId;
    Ok(proxy_handoffs::Entity::find()
        .filter(server.map_or_else(|| col.is_null(), |id| col.eq(id)))
        .one(db)
        .await?)
}

/// Where the handoff stands, checked against Docker.
///
/// # Errors
/// Database or Docker failure.
pub async fn status_with<C: ConnectionTrait>(
    db: &C,
    engine: &dyn Engine,
    server: Option<i64>,
) -> Result<HandoffStatus> {
    let Some(row) = current(db, server).await? else {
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
        Some(_)
            if !engine
                .network_names(&row.network)
                .await?
                .iter()
                .any(|(n, _)| n == CADDY_NAME) =>
        {
            HandoffStatus::Broken {
                why: format!(
                    "Roolify's Caddy is missing or not on the {} network, so domains may get no answer. \
                     Hand over again to finish the handoff, or Restore.",
                    row.network
                ),
            }
        }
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
    status_for(ctx, None).await
}

/// [`status_with`] on server `server_id` (`None`: the panel host), through
/// its Docker. A server with no handoff is not reached at all.
///
/// # Errors
/// Database failure, an unknown server, or its Docker not answering.
pub async fn status_for(ctx: &AppContext, server_id: Option<i64>) -> Result<HandoffStatus> {
    if server_id.is_some() && current(&ctx.db, server_id).await?.is_none() {
        return Ok(HandoffStatus::None);
    }
    let deps = deps_for(ctx, server_id).await?;
    status_with(&ctx.db, deps.engine.as_ref(), server_id).await
}

/// The panel's deps aimed at `server_id` (`None`: the panel host).
///
/// # Errors
/// An unknown server, or one that cannot be reached.
pub async fn deps_for(ctx: &AppContext, server_id: Option<i64>) -> Result<Deps> {
    let deps = Deps::from_ctx(ctx)?;
    let Some(id) = server_id else {
        return Ok(deps);
    };
    let server = crate::models::servers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    deps.on(Some(server)).await
}

/// Re-run Caddy on the server `deps` reach, publishing 80/443 or not, and
/// give it its routes once it answers.
async fn rerun_caddy(deps: &Deps, bind: bool) -> Result<()> {
    let engine = deps.engine.as_ref();
    engine.remove(CADDY_NAME).await?;
    let spec = if deps.server.is_some() {
        remote_caddy_spec(bind)
    } else {
        caddy_spec(&deps.settings.data_dir.join("caddy"), bind)
    };
    engine.run(&spec).await
}

/// What a detached handoff or restore is doing now, for the page.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Progress {
    pub running: bool,
    /// "Handing over" or "Restoring".
    pub what: String,
    pub step: String,
    /// Why the last run stopped, shown once.
    pub failed: Option<String>,
}

type Runs = std::collections::BTreeMap<Option<i64>, Progress>;

// ponytail: in memory, one panel process. A crash loses it, but the saved
// record stays and `status` reports Broken, so Hand over or Restore resumes.
/// One run per server at a time, keyed by server (`None`: the panel host).
static PROGRESS: std::sync::Mutex<Runs> = std::sync::Mutex::new(Runs::new());

fn runs() -> std::sync::MutexGuard<'static, Runs> {
    PROGRESS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn set_step(server: Option<i64>, step: &str) {
    if let Some(p) = runs().get_mut(&server) {
        p.step = step.into();
    }
}

/// The run in progress on `server`, or its last one's failure (cleared
/// once read).
#[must_use]
pub fn progress(server: Option<i64>) -> Option<Progress> {
    let mut g = runs();
    let p = g.get(&server).cloned();
    if p.as_ref().is_some_and(|p| !p.running) {
        g.remove(&server);
    }
    p
}

/// Wait until no handoff or restore runs on any server (for tests and
/// shutdown).
pub async fn settle() {
    while runs().values().any(|p| p.running) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// The panel request that starts a run comes in through Caddy, which the
/// run removes: the response leaves first, and the work goes on in a task
/// of its own that does not die with the connection.
const LET_RESPONSE_OUT: std::time::Duration = std::time::Duration::from_millis(500);

fn detach<F>(server: Option<i64>, what: &str, work: F) -> Result<()>
where
    F: std::future::Future<Output = Result<()>> + Send + 'static,
{
    {
        let mut g = runs();
        if g.get(&server).is_some_and(|p| p.running) {
            return Err(Error::BadRequest(
                "A handoff or restore is already running on this server: wait for it to finish."
                    .into(),
            ));
        }
        g.insert(
            server,
            Progress {
                running: true,
                what: what.into(),
                step: "Starting".into(),
                failed: None,
            },
        );
    }
    tokio::spawn(async move {
        tokio::time::sleep(LET_RESPONSE_OUT).await;
        let r = work.await;
        if let Err(e) = &r {
            tracing::error!(error = %e, "proxy handoff or restore failed");
        }
        let mut g = runs();
        match r {
            Ok(()) => g.remove(&server),
            Err(e) => g.insert(
                server,
                Progress {
                    failed: Some(match e {
                        Error::BadRequest(m) => m,
                        other => other.to_string(),
                    }),
                    ..Progress::default()
                },
            ),
        };
    });
    Ok(())
}

/// Take 80/443 from the other proxy: save its record, re-create it without
/// those ports, then let Caddy publish them and reach it on its network.
/// Checks and the record happen now; the Docker steps run detached (see
/// [`progress`]). With a record already saved and the handoff not Active
/// (a run cut short), it resumes: every step is safe to run again.
/// Runs on the server `deps` are aimed at (the panel host or a managed
/// server, through its Docker over SSH).
///
/// # Errors
/// `BadRequest` when there is nothing to hand over, it is done already or
/// a run is in progress; database failure.
pub async fn hand_off(deps: &Deps) -> Result<()> {
    let engine = deps.engine.as_ref();
    let server = deps.server.as_ref().map(|s| s.id);
    let network = if let Some(row) = current(&deps.db, server).await? {
        if status_with(&deps.db, engine, server).await?.is_active() {
            return Err(Error::BadRequest(
                "The ports were already handed over. Restore first to do it again.".into(),
            ));
        }
        row.network
    } else {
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
            server_id: Set(server),
            fallback: Set(FALLBACK.into()),
            network: Set(network.clone()),
            record: Set(record.to_string()),
            ..Default::default()
        }
        .insert(&deps.db)
        .await?;
        network
    };
    let deps = deps.clone();
    detach(server, "Handing over", async move {
        let engine = deps.engine.as_ref();
        let kept = "The record is saved: Hand over again to resume, or Restore to put the proxy back as it was.";
        let step = async {
            set_step(
                server,
                &format!("Re-creating {FALLBACK} without ports 80 and 443"),
            );
            if let Some(now) = engine.create_record(FALLBACK).await? {
                if publishes_web(&now) {
                    engine.recreate(FALLBACK, &without_web(&now)).await?;
                }
            }
            set_step(server, "Caddy takes ports 80 and 443");
            rerun_caddy(&deps, true).await?;
            set_step(server, &format!("Caddy joins the {network} network"));
            engine.connect(CADDY_NAME, &network, &[]).await?;
            set_step(server, "Routing domains");
            crate::boot::sync_when_ready(&deps).await
        };
        step.await
            .map_err(|e| Error::string(&format!("The handoff stopped halfway: {e}. {kept}")))
    })
}

/// Put the other proxy back: Caddy gives 80/443 up first. The proxy as it
/// runs now keeps its settings (a Coolify update since the handoff stays)
/// and gets its recorded ports 80/443 back; when it is gone, the record
/// is created again whole. Runs detached like [`hand_off`]; safe to run
/// again after a run cut short, since the record goes only at the end.
///
/// # Errors
/// `BadRequest` with no handoff or a run in progress; database failure.
pub async fn restore(deps: &Deps) -> Result<()> {
    let server = deps.server.as_ref().map(|s| s.id);
    let Some(row) = current(&deps.db, server).await? else {
        return Err(Error::BadRequest("Nothing was handed over.".into()));
    };
    let saved: Value = serde_json::from_str(&row.record).map_err(Error::wrap)?;
    let deps = deps.clone();
    detach(server, "Restoring", async move {
        set_step(server, "Caddy gives ports 80 and 443 up");
        rerun_caddy(&deps, false).await?;
        set_step(
            server,
            &format!("Re-creating {} with its ports", row.fallback),
        );
        let record = match deps.engine.create_record(&row.fallback).await? {
            Some(now) => with_web(&now, &saved),
            None => saved,
        };
        deps.engine.recreate(&row.fallback, &record).await?;
        row.delete(&deps.db).await?;
        set_step(server, "Routing domains");
        crate::boot::sync_when_ready(&deps).await
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn coolify() -> Value {
        json!({
            "Image": "traefik:v3.1",
            "Cmd": ["--ping=true", "--entrypoints.http.address=:80", "--entryPoints.https.address=:443"],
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

    #[test]
    fn the_handed_over_proxy_trusts_forwarded_headers_until_restored() {
        let r = coolify();
        let w = without_web(&r);
        let cmd: Vec<&str> = w["Cmd"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for ep in ["http", "https"] {
            assert!(
                cmd.contains(&format!("--entrypoints.{ep}{TRUST_FLAG}{TRUSTED}").as_str()),
                "{cmd:?}"
            );
        }
        // Handing over twice adds nothing, and Restore gives the command back.
        assert_eq!(without_web(&w), w);
        assert_eq!(with_web(&w, &r)["Cmd"], r["Cmd"]);
        // A proxy with no command (not Traefik) is left as it is.
        assert!(without_web(&json!({"Image": "nginx"}))["Cmd"].is_null());
    }
}
