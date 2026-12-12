//! Docker behind a small trait, so deploy logic can be tested with a fake.
//! Every operation is idempotent: running twice ends in the same state.

use std::{collections::BTreeMap, collections::HashMap, net::Ipv4Addr, time::Duration};

use async_trait::async_trait;
use bollard::{
    auth::DockerCredentials,
    errors::Error as DockerError,
    exec::{ResizeExecOptions, StartExecOptions, StartExecResults},
    models::{
        ContainerCreateBody, EndpointSettings, ExecConfig, HealthConfig, HostConfig,
        HostConfigLogConfig, Limit, LocalNodeState, NetworkAttachmentConfig, NetworkConnectRequest,
        NetworkCreateRequest, NetworkingConfig, PortBinding, ResourcesUlimits, RestartPolicy,
        RestartPolicyNameEnum, ServiceSpec, ServiceSpecMode, ServiceSpecModeReplicated,
        ServiceSpecUpdateConfig, ServiceSpecUpdateConfigFailureActionEnum,
        ServiceSpecUpdateConfigOrderEnum, ServiceUpdateStatusStateEnum, SwarmInitRequest, TaskSpec,
        TaskSpecContainerSpec, TaskSpecLogDriver, TaskSpecResources, TaskState,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, ListContainersOptionsBuilder,
        ListTasksOptionsBuilder, LogsOptionsBuilder, RemoveContainerOptionsBuilder,
        RemoveVolumeOptionsBuilder, StatsOptionsBuilder, StopContainerOptionsBuilder,
        UpdateServiceOptionsBuilder,
    },
    Docker,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use loco_rs::{Error, Result};

use crate::registry::Login;

/// Docker's json-file options for every container the panel creates, and
/// for every Compose service: at most 3 files of 10 MB, so a container that
/// floods its output cannot fill the disk. `scripts/install.sh` writes the
/// same values as the daemon default.
pub const LOG_OPTS: [(&str, &str); 2] = [("max-size", "10m"), ("max-file", "3")];

/// [`LOG_OPTS`] as `docker run` flags.
#[must_use]
pub fn log_flags() -> Vec<String> {
    let mut flags = vec!["--log-driver".to_string(), "json-file".to_string()];
    for (k, v) in LOG_OPTS {
        flags.push("--log-opt".into());
        flags.push(format!("{k}={v}"));
    }
    flags
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub env: Vec<(String, String)>,
    pub labels: BTreeMap<String, String>,
    pub network: String,
    /// Host ports published on all interfaces, same number inside.
    pub ports: Vec<u16>,
    /// `source:target[:ro]` mounts.
    pub binds: Vec<String>,
    pub cmd: Option<Vec<String>>,
    /// Names other containers on the network reach this one by.
    pub aliases: Vec<String>,
    /// Runs once: no restart policy (a job).
    pub one_shot: bool,
    /// Networks joined before start, each with its aliases.
    pub extra_networks: Vec<(String, Vec<String>)>,
    /// Seconds between SIGTERM and SIGKILL; Docker's default when unset.
    /// Only a Swarm service reads it: a container is stopped by the deploy.
    pub stop_grace_secs: Option<u64>,
    /// Entrypoint, user, healthcheck, published ports and container
    /// options, already resolved. Aliases, host files and start order are
    /// the deploy's business and are not read here.
    pub advanced: crate::advanced::Advanced,
    /// `(host, container)` TCP ports published on 127.0.0.1 only.
    pub local_ports: Vec<(u16, u16)>,
}

/// A process inside a container, attached to a TTY: what it prints comes
/// out of `output`, what is written to `input` is typed into it.
pub struct Tty {
    /// Docker's exec id, to resize it.
    pub id: String,
    pub output: futures_util::stream::BoxStream<'static, Result<Vec<u8>>>,
    pub input: std::pin::Pin<Box<dyn tokio::io::AsyncWrite + Send>>,
}

/// Whether a container with this network mode lives in the host's or
/// another container's network namespace, or in none: it cannot join
/// another network.
#[must_use]
pub fn shares_namespace(mode: &str) -> bool {
    matches!(mode, "host" | "none")
        || mode.starts_with("container:")
        || mode.starts_with("service:")
}

#[async_trait]
pub trait Engine: Send + Sync {
    async fn ensure_network(&self, name: &str) -> Result<()>;
    /// Pull `image`, sending `login` to its registry when there is one.
    async fn pull(
        &self,
        image: &str,
        login: Option<&Login>,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()>;
    async fn run(&self, spec: &ContainerSpec) -> Result<()>;
    async fn ip(&self, name: &str, network: &str) -> Result<Ipv4Addr>;
    async fn remove(&self, name: &str) -> Result<()>;
    /// Delete a named volume and its data. A missing volume is fine.
    async fn remove_volume(&self, name: &str) -> Result<()>;
    /// Delete a network no container uses. A missing network is fine.
    async fn remove_network(&self, name: &str) -> Result<()>;
    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>>;
    /// Every container of Compose project `project` that can join another
    /// network, with its service name, read from Compose's own labels.
    /// Containers in the host's or another container's network namespace
    /// are left out: Docker refuses to connect them.
    async fn compose_containers(&self, project: &str) -> Result<Vec<(String, String)>>;
    /// Every name a container on `network` answers to (its name, aliases
    /// and DNS names), with the App slug its `roolify.app` label names.
    async fn network_names(&self, network: &str) -> Result<Vec<(String, Option<String>)>>;
    /// The image a container was created from, or `None` when it does not exist.
    async fn image_of(&self, name: &str) -> Result<Option<String>>;
    /// Whether the container runs; a missing container does not.
    async fn is_running(&self, name: &str) -> Result<bool>;
    /// Whether the image is on this host.
    async fn image_exists(&self, image: &str) -> Result<bool>;
    /// The image's ID and its registry digests (`repo@sha256:…`), or `None`
    /// when it is not on this host. A local build has no digest.
    async fn image_digests(&self, image: &str) -> Result<Option<(String, Vec<String>)>>;
    /// Stop a container, keeping it to start again.
    async fn stop(&self, name: &str) -> Result<()>;
    async fn start(&self, name: &str) -> Result<()>;
    /// `(container id, app slug)` for every running container of an app.
    async fn running_apps(&self) -> Result<Vec<(String, String)>>;
    /// A running container's CPU and memory counters, as `docker stats`
    /// reads them; `None` once it is gone.
    async fn stats(&self, name: &str) -> Result<Option<Stats>>;
    /// The memory of the machine Docker runs on, in bytes.
    async fn memory_total(&self) -> Result<u64>;
    /// Join a running container to another network under `aliases`.
    /// Already joined is not an error.
    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()>;
    /// SIGTERM, then SIGKILL after `grace`. A missing container is fine.
    async fn stop_graceful(&self, name: &str, grace: Duration) -> Result<()>;
    /// How many times Docker restarted the container.
    async fn restarts(&self, name: &str) -> Result<i64>;
    /// Docker's health status (`starting`, `healthy`, `unhealthy`), or
    /// `None` for a container without a healthcheck.
    async fn health_status(&self, name: &str) -> Result<Option<String>>;
    /// Run a one-shot container to its end, hand over its output lines,
    /// remove it and return its exit code. Past `timeout` it is killed,
    /// removed, and the call fails.
    async fn run_job(
        &self,
        spec: &ContainerSpec,
        timeout: Duration,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<i64>;
    /// Whether `cmd` runs to exit code 0 inside the running container `name`.
    async fn exec_ok(&self, name: &str, cmd: &[&str]) -> Result<bool>;
    /// Start `cmd` inside the running container `name` on a TTY of
    /// `cols` by `rows`.
    async fn exec_tty(&self, name: &str, cmd: &[&str], cols: u16, rows: u16) -> Result<Tty>;
    /// Resize the TTY of a process from `exec_tty`.
    async fn resize_tty(&self, id: &str, cols: u16, rows: u16) -> Result<()>;
    /// The Docker version, which also proves Docker answers.
    async fn version(&self) -> Result<String>;
    /// Add what container `id` printed after `since` to `into`, oldest
    /// first, through [`Logs::push`]. Lines land as they are read, so a
    /// caller that gives up on a slow read keeps what came so far.
    async fn logs_since(
        &self,
        id: &str,
        since: DateTime<Utc>,
        max_bytes: usize,
        into: &mut Logs,
    ) -> Result<()>;
    /// The last `lines` lines container `name` printed, oldest first.
    async fn tail_logs(&self, name: &str, lines: usize) -> Result<Vec<LogLine>>;
    /// Make this Docker a Swarm manager that advertises `addr`. Already a
    /// manager is fine; a worker of another Swarm is not.
    async fn swarm_init(&self, addr: &str) -> Result<()>;
    /// The Swarm this Docker manages, or `None` when it manages none.
    async fn swarm(&self) -> Result<Option<SwarmState>>;
    /// Create the Swarm service `spec.name`, or update it in place: new
    /// tasks start before old ones stop, and a failed update rolls back.
    /// A new `generation` replaces every task even when nothing else
    /// changed, as a redeploy of the same tag must. Whether it created
    /// the service.
    async fn run_service(
        &self,
        spec: &ContainerSpec,
        replicas: u32,
        generation: u64,
        login: Option<&Login>,
    ) -> Result<bool>;
    /// Where the service's last create or update stands, counting the
    /// tasks of `generation`.
    async fn service_state(&self, name: &str, generation: u64) -> Result<ServiceState>;
    /// Put the service back to its previous version.
    async fn undo_service(&self, name: &str) -> Result<()>;
    /// Remove a service and its tasks. A missing service is fine.
    async fn remove_service(&self, name: &str) -> Result<()>;
    /// Remove the local networks named `prefix*` that no container uses;
    /// the names removed.
    async fn remove_unused_networks(&self, prefix: &str) -> Result<Vec<String>>;
    /// How container `name` was created, as the body Docker's create call
    /// takes (`Config` fields, `HostConfig`, `NetworkingConfig` with each
    /// network's aliases), or `None` when it does not exist.
    async fn create_record(&self, name: &str) -> Result<Option<serde_json::Value>>;
    /// Replace container `name` with one created from `record` (as
    /// [`Engine::create_record`] gives it) and start it.
    async fn recreate(&self, name: &str, record: &serde_json::Value) -> Result<()>;
}

/// A container's counters at one moment. CPU percent is the share of
/// `system_ns` (all the machine's CPUs) `cpu_ns` grew by between two reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// CPU time the container used, in ns.
    pub cpu_ns: u64,
    /// CPU time of the whole machine, in ns.
    pub system_ns: u64,
    /// Memory in use, the page cache the kernel can drop aside.
    pub mem: u64,
}

/// [`Stats`] out of Docker's answer; `None` when it lacks a counter (a
/// container that stopped between the list and the read).
#[must_use]
pub fn stats_of(r: &bollard::models::ContainerStatsResponse) -> Option<Stats> {
    let cpu = r.cpu_stats.as_ref()?;
    let mem = r.memory_stats.as_ref()?;
    // cgroup v2 names it inactive_file, v1 total_inactive_file.
    let cache = mem
        .stats
        .as_ref()
        .and_then(|s| {
            s.get("inactive_file")
                .or_else(|| s.get("total_inactive_file"))
        })
        .copied()
        .unwrap_or(0);
    Some(Stats {
        cpu_ns: cpu.cpu_usage.as_ref()?.total_usage?,
        system_ns: cpu.system_cpu_usage?,
        mem: mem.usage?.saturating_sub(cache),
    })
}

/// A Swarm seen from its manager. No `Debug`: the token lets a machine
/// join the cluster and must never reach a log.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SwarmState {
    /// The worker join token.
    pub token: String,
    /// The manager's address for joining, `ip:port`.
    pub addr: String,
    pub nodes: Vec<SwarmNode>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SwarmNode {
    pub hostname: String,
    /// `manager` or `worker`.
    pub role: String,
    /// `ready`, `down`...
    pub status: String,
    /// `active`, `pause` or `drain`.
    pub availability: String,
}

/// Where a service's last create or update stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceState {
    /// Tasks running the wanted image.
    pub running: u32,
    /// Swarm finished the update (a new service has nothing to finish).
    pub settled: bool,
    /// Swarm gave up on the update and rolls back or paused, with why.
    pub failed: Option<String>,
    /// A node refused a task of this generation, with Docker's reason.
    pub rejected: Option<String>,
    /// Why a task of this generation still waits, such as no node fits.
    pub waiting: Option<String>,
}

/// What to do with a network the panel needs, as Docker has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkFix {
    Keep,
    Create,
    /// A local network no container uses, where a Swarm overlay belongs.
    Replace,
    /// A local network in use where a Swarm overlay belongs, with why.
    Refuse(String),
}

/// `found` is the existing network's driver, scope and containers. Off
/// Swarm any network is kept; on a Swarm server services can only join an
/// overlay of the Swarm, so a leftover local one is replaced when unused.
#[must_use]
pub fn network_fix(name: &str, swarm: bool, found: Option<(&str, &str, &[String])>) -> NetworkFix {
    match found {
        None => NetworkFix::Create,
        Some(_) if !swarm => NetworkFix::Keep,
        Some(("overlay", "swarm", _)) => NetworkFix::Keep,
        Some((_, _, [])) => NetworkFix::Replace,
        Some((driver, _, users)) => NetworkFix::Refuse(format!(
            "the network {name} on this server is a local {driver} network, which Swarm \
             services cannot join, and {} still use it: remove them, then deploy again",
            users.join(", ")
        )),
    }
}

/// What one kept line costs beyond its text (the line, its tags, the
/// vectors holding it), so empty lines count too.
pub const LINE_COST: usize = 128;
/// At most this many lines are kept from one read, whatever their size.
pub const MAX_READ_LINES: usize = 5000;

/// One line a container printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub at: DateTime<Utc>,
    pub stderr: bool,
    pub text: String,
}

/// Lines read from a container, bounded in size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Logs {
    pub lines: Vec<LogLine>,
    /// What `lines` cost: their text plus [`LINE_COST`] each.
    pub kept_bytes: usize,
    /// Lines past the limits, not kept.
    pub skipped: usize,
    pub skipped_bytes: usize,
    /// The newest time read, kept or not: where the next read starts.
    pub last: Option<DateTime<Utc>>,
}

impl Logs {
    /// Keep `line` if it is newer than `since` and fits in `max_bytes`
    /// and [`MAX_READ_LINES`]; once one line does not fit, count the rest.
    pub fn push(&mut self, line: LogLine, since: DateTime<Utc>, max_bytes: usize) {
        if line.at <= since {
            return;
        }
        self.last = Some(self.last.map_or(line.at, |l| l.max(line.at)));
        let cost = line.text.len() + LINE_COST;
        if self.skipped == 0
            && self.lines.len() < MAX_READ_LINES
            && self.kept_bytes + cost <= max_bytes
        {
            self.kept_bytes += cost;
            self.lines.push(line);
        } else {
            self.skipped += 1;
            self.skipped_bytes += line.text.len();
        }
    }
}

/// A line of `docker logs --timestamps`: an RFC 3339 time, a space, the text.
#[must_use]
pub fn parse_log_line(raw: &str, stderr: bool) -> Option<LogLine> {
    let (at, text) = raw.split_once(' ').unwrap_or((raw, ""));
    let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc);
    Some(LogLine {
        at,
        stderr,
        text: text.trim_end_matches(['\r', '\n']).to_string(),
    })
}

/// Docker, and whether the server it runs on is a Swarm server (its
/// networks are then overlays).
pub struct DockerEngine(Docker, bool);

impl DockerEngine {
    /// Hand each timestamped line of a `docker logs` read to `on`.
    async fn read_logs(
        &self,
        id: &str,
        opts: bollard::query_parameters::LogsOptions,
        mut on: impl FnMut(LogLine) + Send,
    ) -> Result<()> {
        use bollard::container::LogOutput;
        let mut stream = self.0.logs(id, Some(opts));
        while let Some(chunk) = stream.next().await {
            let (stderr, bytes) = match chunk.map_err(message)? {
                LogOutput::StdErr { message } => (true, message),
                LogOutput::StdOut { message } | LogOutput::Console { message } => (false, message),
                LogOutput::StdIn { .. } => continue,
            };
            for raw in String::from_utf8_lossy(&bytes).lines() {
                if let Some(line) = parse_log_line(raw, stderr) {
                    on(line);
                }
            }
        }
        Ok(())
    }

    /// # Errors
    /// When no Docker socket is configured.
    pub fn connect() -> Result<Self> {
        Docker::connect_with_local_defaults()
            .map(|d| Self(d, false))
            .map_err(Error::wrap)
    }

    /// Docker on a Unix socket, such as one forwarded from another server.
    ///
    /// # Errors
    /// When the path is not a usable socket address.
    pub fn at(socket: &std::path::Path) -> Result<Self> {
        Docker::connect_with_unix(
            &socket.display().to_string(),
            120,
            bollard::API_DEFAULT_VERSION,
        )
        .map(|d| Self(d, false))
        .map_err(Error::wrap)
    }

    /// The server runs Swarm (`servers.swarm`): new networks are overlays.
    #[must_use]
    pub fn swarm(self, on: bool) -> Self {
        Self(self.0, on)
    }
}

fn not_found(e: &DockerError) -> bool {
    matches!(
        e,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn message(e: DockerError) -> Error {
    match e {
        DockerError::DockerResponseServerError { message, .. }
        | DockerError::DockerStreamError { error: message } => Error::string(&message),
        other => Error::wrap(other),
    }
}

/// `nginx` → (`nginx`, `latest`); a reference with a tag or digest is kept whole.
fn split_tag(image: &str) -> (&str, &str) {
    let last = image.rsplit('/').next().unwrap_or(image);
    if last.contains(':') || image.contains('@') {
        (image, "")
    } else {
        (image, "latest")
    }
}

#[async_trait]
impl Engine for DockerEngine {
    async fn create_record(&self, name: &str) -> Result<Option<serde_json::Value>> {
        let info = match self.0.inspect_container(name, None).await {
            Ok(i) => i,
            Err(e) if not_found(&e) => return Ok(None),
            Err(e) => return Err(message(e)),
        };
        let mut body =
            serde_json::to_value(info.config.unwrap_or_default()).map_err(Error::wrap)?;
        body["HostConfig"] = serde_json::to_value(info.host_config).map_err(Error::wrap)?;
        // Docker adds the short container id as an alias: a new container
        // gets its own.
        let short = info
            .id
            .unwrap_or_default()
            .chars()
            .take(12)
            .collect::<String>();
        let nets: serde_json::Map<String, serde_json::Value> = info
            .network_settings
            .and_then(|n| n.networks)
            .unwrap_or_default()
            .into_iter()
            .map(|(net, e)| {
                let aliases: Vec<String> = e
                    .aliases
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| *a != short)
                    .collect();
                (net, serde_json::json!({"Aliases": aliases}))
            })
            .collect();
        body["NetworkingConfig"] = serde_json::json!({"EndpointsConfig": nets});
        Ok(Some(body))
    }

    async fn recreate(&self, name: &str, record: &serde_json::Value) -> Result<()> {
        use bollard::query_parameters::RenameContainerOptionsBuilder;
        let mut body: ContainerCreateBody =
            serde_json::from_value(record.clone()).map_err(Error::wrap)?;
        // Docker before API 1.44 creates on one network only: the rest are
        // connected after.
        let mut nets: Vec<(String, EndpointSettings)> = body
            .networking_config
            .take()
            .and_then(|n| n.endpoints_config)
            .unwrap_or_default()
            .into_iter()
            .collect();
        nets.sort_by(|a, b| a.0.cmp(&b.0));
        let rest = nets.split_off(nets.len().min(1));
        body.networking_config = Some(NetworkingConfig {
            endpoints_config: Some(nets.into_iter().collect()),
        });
        // The old container steps aside, stopped but kept, until the new
        // one runs; on any failure it comes back as it was.
        let old = format!("{name}-roolify-old");
        let existed = match self
            .0
            .rename_container(
                name,
                RenameContainerOptionsBuilder::new().name(&old).build(),
            )
            .await
        {
            Ok(()) => true,
            Err(e) if not_found(&e) => false,
            Err(e) => return Err(message(e)),
        };
        if existed {
            self.stop_graceful(&old, Duration::from_secs(10)).await?;
        }
        let made = async {
            let opts = CreateContainerOptionsBuilder::new().name(name).build();
            self.0
                .create_container(Some(opts), body)
                .await
                .map_err(message)?;
            for (net, e) in rest {
                self.connect(name, &net, &e.aliases.unwrap_or_default())
                    .await?;
            }
            self.0.start_container(name, None).await.map_err(message)?;
            Ok::<(), Error>(())
        }
        .await;
        match made {
            Ok(()) if existed => self.remove(&old).await,
            Ok(()) => Ok(()),
            Err(e) => {
                if existed {
                    let _ = self.remove(name).await;
                    let back = self
                        .0
                        .rename_container(
                            &old,
                            RenameContainerOptionsBuilder::new().name(name).build(),
                        )
                        .await;
                    if back.is_ok() {
                        let _ = self.0.start_container(name, None).await;
                    }
                }
                Err(e)
            }
        }
    }

    async fn ensure_network(&self, name: &str) -> Result<()> {
        let found = match self.0.inspect_network(name, None).await {
            Ok(n) => Some(n),
            Err(e) if not_found(&e) => None,
            Err(e) => return Err(message(e)),
        };
        let users: Vec<String> = found
            .as_ref()
            .and_then(|n| n.containers.as_ref())
            .map(|c| c.values().filter_map(|e| e.name.clone()).collect())
            .unwrap_or_default();
        let fix = network_fix(
            name,
            self.1,
            found.as_ref().map(|n| {
                (
                    n.driver.as_deref().unwrap_or_default(),
                    n.scope.as_deref().unwrap_or_default(),
                    users.as_slice(),
                )
            }),
        );
        match fix {
            NetworkFix::Keep => return Ok(()),
            NetworkFix::Create => {}
            NetworkFix::Replace => self.remove_network(name).await?,
            NetworkFix::Refuse(why) => return Err(Error::string(&why)),
        }
        match self.0.create_network(network_request(name, self.1)).await {
            Ok(_) => Ok(()),
            // created concurrently
            Err(DockerError::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(()),
            Err(e) => Err(message(e)),
        }
    }

    async fn pull(
        &self,
        image: &str,
        login: Option<&Login>,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        let (from, tag) = split_tag(image);
        let mut opts = CreateImageOptionsBuilder::new().from_image(from);
        if !tag.is_empty() {
            opts = opts.tag(tag);
        }
        let credentials = login.map(|l| DockerCredentials {
            username: Some(l.username.clone()),
            password: Some(l.password.clone()),
            serveraddress: Some(l.server_address()),
            ..Default::default()
        });
        let mut stream = self.0.create_image(Some(opts.build()), None, credentials);
        while let Some(item) = stream.next().await {
            let info = item.map_err(message)?;
            if let Some(detail) = info.error_detail {
                return Err(Error::string(
                    &detail.message.unwrap_or_else(|| "pull failed".into()),
                ));
            }
            if let Some(status) = info.status {
                on_line(status);
            }
        }
        Ok(())
    }

    async fn run(&self, spec: &ContainerSpec) -> Result<()> {
        // The inspect, create and connects are given up on, so a hung Docker
        // cannot keep a deploy's lock; a late create leaves a container that
        // never started. The start is not: see `runtime::patient`.
        let limit = crate::runtime::ENGINE_SLACK;
        let inspected = crate::runtime::within(limit, async {
            Ok(self.0.inspect_container(&spec.name, None).await)
        })
        .await?;
        match inspected {
            Ok(info) if info.state.as_ref().and_then(|s| s.running) == Some(true) => return Ok(()),
            Ok(_) => {}
            Err(e) if not_found(&e) => {
                let opts = CreateContainerOptionsBuilder::new()
                    .name(&spec.name)
                    .build();
                crate::runtime::within(limit, async {
                    self.0
                        .create_container(Some(opts), create_body(spec))
                        .await
                        .map_err(message)
                })
                .await?;
                for (n, aliases) in &spec.extra_networks {
                    crate::runtime::within(limit, self.connect(&spec.name, n, aliases)).await?;
                }
            }
            Err(e) => return Err(message(e)),
        }
        self.0
            .start_container(&spec.name, None)
            .await
            .map_err(message)?;
        Ok(())
    }

    async fn ip(&self, name: &str, network: &str) -> Result<Ipv4Addr> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        info.network_settings
            .and_then(|n| n.networks)
            .and_then(|mut n| n.remove(network))
            .and_then(|e| e.ip_address)
            .and_then(|ip| ip.parse().ok())
            .ok_or_else(|| Error::string(&format!("{name} has no address on {network}")))
    }

    async fn remove(&self, name: &str) -> Result<()> {
        let opts = RemoveContainerOptionsBuilder::new().force(true).build();
        match self.0.remove_container(name, Some(opts)).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn network_names(&self, network: &str) -> Result<Vec<(String, Option<String>)>> {
        let filters = HashMap::from([("network", vec![network.to_string()])]);
        let opts = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        let mut out = Vec::new();
        for c in self.0.list_containers(Some(opts)).await.map_err(message)? {
            let Some(id) = c.id else { continue };
            // Gone between the list and the inspect: nothing to answer.
            let Ok(info) = self.0.inspect_container(&id, None).await else {
                continue;
            };
            let app = info
                .config
                .and_then(|c| c.labels)
                .and_then(|mut l| l.remove("roolify.app"));
            let mut names: Vec<String> = info
                .name
                .map(|n| n.trim_start_matches('/').to_string())
                .into_iter()
                .collect();
            if let Some(e) = info
                .network_settings
                .and_then(|n| n.networks)
                .and_then(|mut n| n.remove(network))
            {
                names.extend(e.aliases.unwrap_or_default());
                names.extend(e.dns_names.unwrap_or_default());
            }
            out.extend(names.into_iter().map(|n| (n, app.clone())));
        }
        Ok(out)
    }

    async fn remove_volume(&self, name: &str) -> Result<()> {
        let opts = RemoveVolumeOptionsBuilder::default().force(true).build();
        match self.0.remove_volume(name, Some(opts)).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn remove_network(&self, name: &str) -> Result<()> {
        match self.0.remove_network(name).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>> {
        let filters = HashMap::from([("label", vec![format!("roolify.app={slug}")])]);
        let opts = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        let mut names: Vec<String> = self
            .0
            .list_containers(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter_map(|c| c.names?.into_iter().next())
            .map(|n| n.trim_start_matches('/').to_string())
            .collect();
        names.sort();
        Ok(names)
    }

    async fn compose_containers(&self, project: &str) -> Result<Vec<(String, String)>> {
        let filters = HashMap::from([(
            "label",
            vec![format!("com.docker.compose.project={project}")],
        )]);
        let opts = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        Ok(self
            .0
            .list_containers(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter(|c| {
                !c.host_config
                    .as_ref()
                    .and_then(|h| h.network_mode.as_deref())
                    .is_some_and(shares_namespace)
            })
            .filter_map(|c| {
                let name = c.names?.into_iter().next()?;
                let service = c.labels?.remove("com.docker.compose.service")?;
                Some((name.trim_start_matches('/').to_string(), service))
            })
            .collect())
    }

    async fn is_running(&self, name: &str) -> Result<bool> {
        match self.0.inspect_container(name, None).await {
            Ok(info) => Ok(info.state.and_then(|s| s.running) == Some(true)),
            // A Swarm service runs while one of its tasks does. Docker
            // without Swarm refuses the task list: nothing runs.
            Err(e) if not_found(&e) => {
                let filters = HashMap::from([
                    ("service", vec![name.to_string()]),
                    ("desired-state", vec!["running".to_string()]),
                ]);
                let opts = ListTasksOptionsBuilder::new().filters(&filters).build();
                Ok(self.0.list_tasks(Some(opts)).await.is_ok_and(|tasks| {
                    tasks.iter().any(|t| {
                        t.status.as_ref().and_then(|s| s.state) == Some(TaskState::RUNNING)
                    })
                }))
            }
            Err(e) => Err(message(e)),
        }
    }

    async fn health_status(&self, name: &str) -> Result<Option<String>> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        Ok(info
            .state
            .and_then(|s| s.health)
            .and_then(|h| h.status)
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty() && s != "none"))
    }

    async fn image_of(&self, name: &str) -> Result<Option<String>> {
        match self.0.inspect_container(name, None).await {
            Ok(info) => Ok(info.config.and_then(|c| c.image)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(message(e)),
        }
    }

    async fn stop(&self, name: &str) -> Result<()> {
        self.0
            .stop_container(
                name,
                None::<bollard::query_parameters::StopContainerOptions>,
            )
            .await
            .map(|_| ())
            .map_err(message)
    }

    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        let joined = info
            .network_settings
            .and_then(|n| n.networks)
            .is_some_and(|n| n.contains_key(network));
        if joined {
            return Ok(());
        }
        let req = NetworkConnectRequest {
            container: name.to_string(),
            endpoint_config: Some(EndpointSettings {
                aliases: (!aliases.is_empty()).then(|| aliases.to_vec()),
                ..Default::default()
            }),
        };
        self.0.connect_network(network, req).await.map_err(message)
    }

    async fn stop_graceful(&self, name: &str, grace: Duration) -> Result<()> {
        let t = i32::try_from(grace.as_secs()).unwrap_or(i32::MAX);
        let opts = StopContainerOptionsBuilder::new().t(t).build();
        match self.0.stop_container(name, Some(opts)).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn restarts(&self, name: &str) -> Result<i64> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        Ok(info.restart_count.unwrap_or(0))
    }

    async fn run_job(
        &self,
        spec: &ContainerSpec,
        timeout: Duration,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<i64> {
        let spec = ContainerSpec {
            one_shot: true,
            ..spec.clone()
        };
        self.remove(&spec.name).await?;
        // A container created but not started must not linger: it would
        // look like a run still going.
        if let Err(e) = self.run(&spec).await {
            let _ = self.remove(&spec.name).await;
            return Err(e);
        }
        let waited = tokio::time::timeout(timeout, async {
            let mut wait = self.0.wait_container(&spec.name, None);
            match wait.next().await {
                Some(Ok(r)) => Ok(r.status_code),
                Some(Err(DockerError::DockerContainerWaitError { code, .. })) => Ok(code),
                Some(Err(e)) => Err(message(e)),
                None => Err(Error::string("the job's wait ended without a status")),
            }
        })
        .await;
        let opts = LogsOptionsBuilder::new().stdout(true).stderr(true).build();
        let mut logs = self.0.logs(&spec.name, Some(opts));
        while let Some(Ok(chunk)) = logs.next().await {
            for line in chunk.to_string().lines() {
                on_line(line.to_string());
            }
        }
        self.remove(&spec.name).await?;
        match waited {
            Ok(code) => code,
            Err(_) => Err(Error::string(&format!(
                "job timed out after {}s",
                timeout.as_secs()
            ))),
        }
    }

    async fn start(&self, name: &str) -> Result<()> {
        self.0
            .start_container(
                name,
                None::<bollard::query_parameters::StartContainerOptions>,
            )
            .await
            .map(|_| ())
            .map_err(message)
    }

    async fn version(&self) -> Result<String> {
        let v = self.0.version().await.map_err(message)?;
        Ok(v.version.unwrap_or_default())
    }

    async fn swarm_init(&self, addr: &str) -> Result<()> {
        let info = self
            .0
            .info()
            .await
            .map_err(message)?
            .swarm
            .unwrap_or_default();
        if info.control_available == Some(true) {
            return Ok(());
        }
        if info.local_node_state == Some(LocalNodeState::ACTIVE) {
            return Err(Error::string(
                "this server is a worker of another Swarm: run `docker swarm leave` on it first",
            ));
        }
        let req = SwarmInitRequest {
            listen_addr: Some("0.0.0.0:2377".into()),
            advertise_addr: Some(addr.to_string()),
            ..Default::default()
        };
        self.0.init_swarm(req).await.map(|_| ()).map_err(message)
    }

    async fn swarm(&self) -> Result<Option<SwarmState>> {
        let info = self
            .0
            .info()
            .await
            .map_err(message)?
            .swarm
            .unwrap_or_default();
        if info.control_available != Some(true) {
            return Ok(None);
        }
        let token = self
            .0
            .inspect_swarm()
            .await
            .map_err(message)?
            .join_tokens
            .and_then(|t| t.worker)
            .unwrap_or_default();
        let nodes = self
            .0
            .list_nodes(None::<bollard::query_parameters::ListNodesOptions>)
            .await
            .map_err(message)?
            .into_iter()
            .map(|n| {
                let spec = n.spec.unwrap_or_default();
                SwarmNode {
                    hostname: n.description.and_then(|d| d.hostname).unwrap_or_default(),
                    role: spec.role.map(|r| r.to_string()).unwrap_or_default(),
                    status: n
                        .status
                        .and_then(|s| s.state)
                        .map(|s| s.to_string())
                        .unwrap_or_default(),
                    availability: spec.availability.map(|a| a.to_string()).unwrap_or_default(),
                }
            })
            .collect();
        Ok(Some(SwarmState {
            token,
            addr: format!("{}:2377", info.node_addr.unwrap_or_default()),
            nodes,
        }))
    }

    async fn run_service(
        &self,
        spec: &ContainerSpec,
        replicas: u32,
        generation: u64,
        login: Option<&Login>,
    ) -> Result<bool> {
        let body = service_spec(spec, replicas, generation);
        let credentials = login.map(|l| DockerCredentials {
            username: Some(l.username.clone()),
            password: Some(l.password.clone()),
            serveraddress: Some(l.server_address()),
            ..Default::default()
        });
        match self.0.inspect_service(&spec.name, None).await {
            Ok(current) => {
                let version = current
                    .version
                    .and_then(|v| v.index)
                    .and_then(|i| i32::try_from(i).ok())
                    .unwrap_or_default();
                let opts = UpdateServiceOptionsBuilder::new().version(version).build();
                self.0
                    .update_service(&spec.name, body, opts, credentials)
                    .await
                    .map(|_| false)
                    .map_err(message)
            }
            Err(e) if not_found(&e) => self
                .0
                .create_service(body, credentials)
                .await
                .map(|_| true)
                .map_err(message),
            Err(e) => Err(message(e)),
        }
    }

    async fn service_state(&self, name: &str, generation: u64) -> Result<ServiceState> {
        let service = self.0.inspect_service(name, None).await.map_err(message)?;
        let (settled, failed) = match service.update_status {
            None => (true, None),
            Some(u) => match u.state {
                Some(ServiceUpdateStatusStateEnum::COMPLETED) | None => (true, None),
                Some(ServiceUpdateStatusStateEnum::UPDATING) => (false, None),
                Some(other) => (
                    false,
                    Some(u.message.unwrap_or_else(|| format!("update {other}"))),
                ),
            },
        };
        let filters = HashMap::from([("service", vec![name.to_string()])]);
        let opts = ListTasksOptionsBuilder::new().filters(&filters).build();
        let mine: Vec<_> = self
            .0
            .list_tasks(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter(|t| t.spec.as_ref().and_then(|s| s.force_update) == Some(generation))
            .collect();
        let state = |t: &bollard::models::Task| t.status.as_ref().and_then(|s| s.state);
        // Docker's words for a task: its error, else its status message.
        let why = |t: &bollard::models::Task| {
            t.status
                .as_ref()
                .and_then(|s| s.err.clone().or_else(|| s.message.clone()))
                .filter(|m| !m.is_empty())
        };
        let wanted = |t: &bollard::models::Task| t.desired_state == Some(TaskState::RUNNING);
        let running = mine
            .iter()
            .filter(|t| wanted(t) && state(t) == Some(TaskState::RUNNING))
            .count();
        Ok(ServiceState {
            running: u32::try_from(running).unwrap_or(u32::MAX),
            settled,
            failed,
            rejected: mine
                .iter()
                .find(|t| state(t) == Some(TaskState::REJECTED))
                .and_then(why),
            waiting: mine
                .iter()
                .filter(|t| wanted(t) && state(t) != Some(TaskState::RUNNING))
                .find_map(why),
        })
    }

    async fn undo_service(&self, name: &str) -> Result<()> {
        let current = match self.0.inspect_service(name, None).await {
            Ok(s) => s,
            Err(e) if not_found(&e) => return Ok(()),
            Err(e) => return Err(message(e)),
        };
        let version = current
            .version
            .and_then(|v| v.index)
            .and_then(|i| i32::try_from(i).ok())
            .unwrap_or_default();
        let opts = UpdateServiceOptionsBuilder::new()
            .version(version)
            .rollback("previous")
            .build();
        self.0
            .update_service(name, current.spec.unwrap_or_default(), opts, None)
            .await
            .map(|_| ())
            .map_err(message)
    }

    async fn remove_unused_networks(&self, prefix: &str) -> Result<Vec<String>> {
        let filters = HashMap::from([("name", vec![prefix.to_string()])]);
        let opts = bollard::query_parameters::ListNetworksOptionsBuilder::new()
            .filters(&filters)
            .build();
        let mut removed = Vec::new();
        for n in self.0.list_networks(Some(opts)).await.map_err(message)? {
            let Some(name) = n.name.filter(|n| n.starts_with(prefix)) else {
                continue;
            };
            // Docker refuses a network in use: that one stays.
            if n.scope.as_deref() == Some("local") && self.0.remove_network(&name).await.is_ok() {
                removed.push(name);
            }
        }
        Ok(removed)
    }

    async fn remove_service(&self, name: &str) -> Result<()> {
        match self.0.delete_service(name).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn running_apps(&self) -> Result<Vec<(String, String)>> {
        let filters = HashMap::from([("label", vec!["roolify.app".to_string()])]);
        let opts = ListContainersOptionsBuilder::new()
            .filters(&filters)
            .build();
        Ok(self
            .0
            .list_containers(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter_map(|c| Some((c.id?, c.labels?.remove("roolify.app")?)))
            .collect())
    }

    async fn stats(&self, name: &str) -> Result<Option<Stats>> {
        // One read, no wait for a second one: the sampler keeps the last.
        let opts = StatsOptionsBuilder::new()
            .stream(false)
            .one_shot(true)
            .build();
        match self.0.stats(name, Some(opts)).next().await {
            Some(Ok(r)) => Ok(stats_of(&r)),
            Some(Err(e)) if not_found(&e) => Ok(None),
            Some(Err(e)) => Err(message(e)),
            None => Ok(None),
        }
    }

    async fn memory_total(&self) -> Result<u64> {
        let info = self.0.info().await.map_err(message)?;
        Ok(info
            .mem_total
            .and_then(|m| u64::try_from(m).ok())
            .unwrap_or(0))
    }

    async fn image_exists(&self, image: &str) -> Result<bool> {
        match self
            .0
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(message(e)),
        }
    }

    async fn image_digests(&self, image: &str) -> Result<Option<(String, Vec<String>)>> {
        match self
            .0
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(i) => Ok(i.id.map(|id| (id, i.repo_digests.unwrap_or_default()))),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(message(e)),
        }
    }

    async fn exec_ok(&self, name: &str, cmd: &[&str]) -> Result<bool> {
        let config = ExecConfig {
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(cmd.iter().map(ToString::to_string).collect()),
            ..Default::default()
        };
        let id = self.0.create_exec(name, config).await.map_err(message)?.id;
        if let StartExecResults::Attached { mut output, .. } =
            self.0.start_exec(&id, None).await.map_err(message)?
        {
            while output.next().await.is_some() {}
        }
        // The output ends a moment before Docker records the exit code.
        for _ in 0..20 {
            let info = self.0.inspect_exec(&id).await.map_err(message)?;
            if info.running != Some(true) {
                return Ok(info.exit_code == Some(0));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok(false)
    }

    async fn exec_tty(&self, name: &str, cmd: &[&str], cols: u16, rows: u16) -> Result<Tty> {
        let config = ExecConfig {
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(true),
            console_size: Some(vec![usize::from(rows), usize::from(cols)]),
            // An empty BASH_ENV: `bash -c` sources no file before its command.
            env: Some(vec!["TERM=xterm-256color".into(), "BASH_ENV=".into()]),
            cmd: Some(cmd.iter().map(ToString::to_string).collect()),
            ..Default::default()
        };
        let id = self.0.create_exec(name, config).await.map_err(message)?.id;
        let opts = StartExecOptions {
            detach: false,
            tty: true,
            output_capacity: None,
        };
        match self.0.start_exec(&id, Some(opts)).await.map_err(message)? {
            StartExecResults::Attached { output, input } => Ok(Tty {
                id,
                output: output
                    .map(|chunk| chunk.map(|o| o.into_bytes().to_vec()).map_err(message))
                    .boxed(),
                input,
            }),
            StartExecResults::Detached => Err(Error::string("the shell did not attach")),
        }
    }

    async fn resize_tty(&self, id: &str, cols: u16, rows: u16) -> Result<()> {
        let opts = ResizeExecOptions {
            height: rows,
            width: cols,
        };
        self.0.resize_exec(id, opts).await.map_err(message)
    }

    async fn logs_since(
        &self,
        id: &str,
        since: DateTime<Utc>,
        max_bytes: usize,
        into: &mut Logs,
    ) -> Result<()> {
        // Docker's `since` is whole seconds; `push` drops what came before.
        let opts = LogsOptionsBuilder::new()
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .since(i32::try_from(since.timestamp()).unwrap_or(i32::MAX))
            .build();
        self.read_logs(id, opts, |line| into.push(line, since, max_bytes))
            .await
    }

    async fn tail_logs(&self, name: &str, lines: usize) -> Result<Vec<LogLine>> {
        let opts = LogsOptionsBuilder::new()
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .tail(&lines.to_string())
            .build();
        let mut out = Vec::new();
        self.read_logs(name, opts, |line| out.push(line)).await?;
        Ok(out)
    }
}

/// A bridge network, or on a Swarm server an attachable overlay, which
/// services on any node and plain containers can both join. Its traffic
/// between nodes is encrypted: they often talk over the internet.
#[must_use]
pub fn network_request(name: &str, swarm: bool) -> NetworkCreateRequest {
    NetworkCreateRequest {
        name: name.to_string(),
        driver: Some(if swarm { "overlay" } else { "bridge" }.into()),
        attachable: swarm.then_some(true),
        options: swarm.then(|| HashMap::from([("encrypted".to_string(), String::new())])),
        ..Default::default()
    }
}

fn health_config(h: &crate::advanced::Health) -> HealthConfig {
    let secs = |s: u64| i64::try_from(s.saturating_mul(1_000_000_000)).unwrap_or(i64::MAX);
    HealthConfig {
        test: Some(h.test.clone()),
        interval: Some(secs(h.interval_secs)),
        timeout: Some(secs(h.timeout_secs)),
        retries: Some(i64::from(h.retries)),
        start_period: Some(secs(h.start_secs)),
        ..Default::default()
    }
}

/// The Swarm service for `spec` with `replicas` tasks of `generation`. Its tasks carry
/// `roolify.service`, never `roolify.app`, so container cleanup leaves
/// them to Swarm; the service itself carries the spec's labels.
#[must_use]
pub fn service_spec(spec: &ContainerSpec, replicas: u32, generation: u64) -> ServiceSpec {
    let a = &spec.advanced;
    let some_vec = |v: &Vec<String>| (!v.is_empty()).then(|| v.clone());
    let slug = spec.labels.get("roolify.app").cloned().unwrap_or_default();
    let networks = std::iter::once((spec.network.clone(), spec.aliases.clone()))
        .chain(spec.extra_networks.iter().cloned())
        .map(|(target, aliases)| NetworkAttachmentConfig {
            target: Some(target),
            aliases: (!aliases.is_empty()).then_some(aliases),
            ..Default::default()
        })
        .collect();
    ServiceSpec {
        name: Some(spec.name.clone()),
        labels: Some(spec.labels.clone().into_iter().collect()),
        mode: Some(ServiceSpecMode {
            replicated: Some(ServiceSpecModeReplicated {
                replicas: Some(i64::from(replicas)),
            }),
            ..Default::default()
        }),
        update_config: Some(ServiceSpecUpdateConfig {
            parallelism: Some(1),
            order: Some(ServiceSpecUpdateConfigOrderEnum::START_FIRST),
            failure_action: Some(ServiceSpecUpdateConfigFailureActionEnum::ROLLBACK),
            ..Default::default()
        }),
        task_template: Some(TaskSpec {
            container_spec: Some(TaskSpecContainerSpec {
                image: Some(spec.image.clone()),
                labels: Some(HashMap::from([("roolify.service".to_string(), slug)])),
                command: a.entrypoint.clone(),
                args: spec.cmd.clone(),
                env: Some(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
                dir: a.working_dir.clone(),
                user: a.user.clone(),
                read_only: a.read_only,
                init: a.init,
                stop_signal: a.stop_signal.clone(),
                stop_grace_period: spec
                    .stop_grace_secs
                    .map(|g| i64::try_from(g.saturating_mul(1_000_000_000)).unwrap_or(i64::MAX)),
                healthcheck: a.healthcheck.as_ref().map(health_config),
                capability_add: some_vec(&a.cap_add),
                capability_drop: some_vec(&a.cap_drop),
                sysctls: (!a.sysctls.is_empty()).then(|| a.sysctls.iter().cloned().collect()),
                ulimits: (!a.ulimits.is_empty()).then(|| {
                    a.ulimits
                        .iter()
                        .map(|(name, soft, hard)| ResourcesUlimits {
                            name: Some(name.clone()),
                            soft: Some(*soft),
                            hard: Some(*hard),
                        })
                        .collect()
                }),
                ..Default::default()
            }),
            resources: Some(TaskSpecResources {
                limits: Some(Limit {
                    nano_cpus: a.nano_cpus,
                    memory_bytes: a.mem_limit,
                    pids: a.pids_limit,
                }),
                ..Default::default()
            }),
            networks: Some(networks),
            force_update: Some(generation),
            log_driver: Some(TaskSpecLogDriver {
                name: Some("json-file".into()),
                options: Some(
                    LOG_OPTS
                        .iter()
                        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                        .collect(),
                ),
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// What Docker is asked to create for `spec`.
#[must_use]
pub fn create_body(spec: &ContainerSpec) -> ContainerCreateBody {
    // `hostname` = container name, so an app (and a log line) can tell
    // which deployment answered.
    let a = &spec.advanced;
    let mut port_bindings = spec
        .ports
        .iter()
        .map(|p| (format!("{p}/tcp"), *p))
        .chain(a.ports.iter().map(|p| {
            let proto = if p.udp { "udp" } else { "tcp" };
            (format!("{}/{proto}", p.container), p.host)
        }))
        .fold(
            HashMap::<String, Vec<PortBinding>>::new(),
            |mut m, (k, host)| {
                m.entry(k).or_default().push(PortBinding {
                    host_ip: None,
                    host_port: Some(host.to_string()),
                });
                m
            },
        );
    for (host, inside) in &spec.local_ports {
        port_bindings
            .entry(format!("{inside}/tcp"))
            .or_default()
            .push(PortBinding {
                host_ip: Some("127.0.0.1".into()),
                host_port: Some(host.to_string()),
            });
    }
    let exposed: Vec<String> = port_bindings.keys().cloned().collect();
    let some_vec = |v: &Vec<String>| (!v.is_empty()).then(|| v.clone());
    ContainerCreateBody {
        hostname: Some(spec.name.clone()),
        image: Some(spec.image.clone()),
        env: Some(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
        labels: Some(spec.labels.clone().into_iter().collect()),
        cmd: spec.cmd.clone(),
        entrypoint: a.entrypoint.clone(),
        user: a.user.clone(),
        working_dir: a.working_dir.clone(),
        stop_signal: a.stop_signal.clone(),
        healthcheck: a.healthcheck.as_ref().map(health_config),
        exposed_ports: (!exposed.is_empty()).then_some(exposed),
        host_config: Some(HostConfig {
            log_config: Some(HostConfigLogConfig {
                typ: Some("json-file".into()),
                config: Some(
                    LOG_OPTS
                        .iter()
                        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                        .collect(),
                ),
            }),
            restart_policy: Some(RestartPolicy {
                name: Some(if spec.one_shot {
                    RestartPolicyNameEnum::NO
                } else {
                    RestartPolicyNameEnum::UNLESS_STOPPED
                }),
                maximum_retry_count: None,
            }),
            network_mode: Some(spec.network.clone()),
            binds: some_vec(&spec.binds),
            port_bindings: (!port_bindings.is_empty())
                .then(|| port_bindings.drain().map(|(k, v)| (k, Some(v))).collect()),
            init: a.init,
            readonly_rootfs: a.read_only,
            shm_size: a.shm_size,
            memory: a.mem_limit,
            nano_cpus: a.nano_cpus,
            pids_limit: a.pids_limit,
            cap_add: some_vec(&a.cap_add),
            cap_drop: some_vec(&a.cap_drop),
            security_opt: some_vec(&a.security_opt),
            extra_hosts: some_vec(&a.extra_hosts),
            tmpfs: (!a.tmpfs.is_empty()).then(|| {
                a.tmpfs
                    .iter()
                    .map(|t| match t.split_once(':') {
                        Some((path, opts)) => (path.to_string(), opts.to_string()),
                        None => (t.clone(), String::new()),
                    })
                    .collect()
            }),
            sysctls: (!a.sysctls.is_empty()).then(|| a.sysctls.iter().cloned().collect()),
            ulimits: (!a.ulimits.is_empty()).then(|| {
                a.ulimits
                    .iter()
                    .map(|(name, soft, hard)| ResourcesUlimits {
                        name: Some(name.clone()),
                        soft: Some(*soft),
                        hard: Some(*hard),
                    })
                    .collect()
            }),
            ..Default::default()
        }),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(
                spec.network.clone(),
                EndpointSettings {
                    aliases: (!spec.aliases.is_empty()).then(|| spec.aliases.clone()),
                    ..Default::default()
                },
            )])),
        }),
        ..Default::default()
    }
}
