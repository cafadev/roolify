//! An in-memory `Engine` that records every call and can be told to fail.
#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::{
    engine::{
        ContainerSpec, Engine, LogLine, Logs, ServiceState, Stats, SwarmNode, SwarmState, Tty,
    },
    registry::Login,
};

/// The worker join token every fake Swarm hands out.
pub const FAKE_JOIN_TOKEN: &str = "SWMTKN-1-fake-join-token";

#[derive(Default)]
struct State {
    containers: BTreeMap<String, ContainerSpec>,
    calls: Vec<String>,
    fail_pull: Option<String>,
    fail_run: Option<String>,
    fail_remove: Option<String>,
    /// Apps whose container list fails.
    fail_list: Vec<String>,
    fail_inspect: Option<String>,
    slow_inspect: Option<std::time::Duration>,
    /// Images no longer on disk; every other image exists.
    pruned: Vec<String>,
    /// Images a local build tagged: no registry digest, and a pull does
    /// not replace them (the build lands right after it).
    shadowed: Vec<String>,
    job_exit: i64,
    job_hang: bool,
    /// Every one-shot container run, in order.
    jobs: Vec<ContainerSpec>,
    /// Containers that exist but no longer run.
    exited: Vec<String>,
    restarts: BTreeMap<String, i64>,
    /// Health statuses to report, in order; the last one sticks.
    health: BTreeMap<String, Vec<String>>,
    /// Commands an exec finds; `None` means every command exists.
    commands: Option<Vec<String>>,
    /// A TTY's process exits right after it starts.
    tty_exits: bool,
    /// What a TTY prints first instead of the PID line `42`.
    tty_first_line: Option<String>,
    /// What each container printed, oldest first.
    logs: BTreeMap<String, Vec<LogLine>>,
    /// Containers whose log read never ends after handing over its lines.
    hang_logs: Vec<String>,
    /// The Swarm this engine manages: (advertised address, nodes).
    swarm: Option<(String, Vec<SwarmNode>)>,
    /// Services by name, with their replica count.
    services: BTreeMap<String, (ContainerSpec, u32)>,
    /// States `service_state` reports, in order; the last one sticks.
    /// Unset: every replica runs at once.
    service_states: Vec<ServiceState>,
    /// The next stop of this container waits for the `Notify`.
    stop_gate: Option<(String, Arc<tokio::sync::Notify>)>,
    /// The next start of this container waits for the `Notify`.
    start_gate: Option<(String, Arc<tokio::sync::Notify>)>,
    /// Starting a container fails with this message.
    fail_start: Option<String>,
    /// Stopping a container fails with this message.
    fail_stop: Option<String>,
    /// What `stats` reports per container; none for any other.
    stats: BTreeMap<String, Stats>,
    /// The machine's memory; 1 GiB when unset.
    memory_total: Option<u64>,
    /// Calls (`pull`, `ensure_network`, `containers_for_app`, `remove`)
    /// that never return, like a wedged Docker daemon.
    hang: Vec<String>,
    /// Create records of containers made outside the panel.
    records: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Default)]
pub struct FakeEngine(Arc<Mutex<State>>);

impl FakeEngine {
    /// `stats` of `name` reports these counters from now on.
    pub fn set_stats(&self, name: &str, stats: Stats) {
        self.0.lock().unwrap().stats.insert(name.into(), stats);
    }
    pub fn set_memory_total(&self, bytes: u64) {
        self.0.lock().unwrap().memory_total = Some(bytes);
    }
    /// The next stop of `name` waits until the returned `Notify` fires.
    pub fn hold_stop(&self, name: &str) -> Arc<tokio::sync::Notify> {
        let gate = Arc::new(tokio::sync::Notify::new());
        self.0.lock().unwrap().stop_gate = Some((name.into(), gate.clone()));
        gate
    }
    /// The next start of `name` waits until the returned `Notify` fires.
    pub fn hold_start(&self, name: &str) -> Arc<tokio::sync::Notify> {
        let gate = Arc::new(tokio::sync::Notify::new());
        self.0.lock().unwrap().start_gate = Some((name.into(), gate.clone()));
        gate
    }
    pub fn fail_stop(&self, msg: &str) {
        self.0.lock().unwrap().fail_stop = Some(msg.into());
    }
    pub fn fail_start(&self, msg: &str) {
        self.0.lock().unwrap().fail_start = Some(msg.into());
    }
    /// Every job exits with `code`.
    pub fn job_exit(&self, code: i64) {
        self.0.lock().unwrap().job_exit = code;
    }
    /// The spec of every job run so far.
    pub fn jobs(&self) -> Vec<ContainerSpec> {
        self.0.lock().unwrap().jobs.clone()
    }
    /// Every job runs past its timeout.
    pub fn job_hang(&self) {
        self.0.lock().unwrap().job_hang = true;
    }
    /// Docker restarted `name` this many times.
    pub fn set_restarts(&self, name: &str, n: i64) {
        self.0.lock().unwrap().restarts.insert(name.into(), n);
    }
    /// Report these health statuses for `name`, one per call, the last
    /// one from then on.
    pub fn set_health(&self, name: &str, statuses: &[&str]) {
        self.0.lock().unwrap().health.insert(
            name.into(),
            statuses.iter().map(|s| (*s).to_string()).collect(),
        );
    }
    /// Only these commands exist inside containers.
    pub fn set_commands(&self, commands: &[&str]) {
        self.0.lock().unwrap().commands = Some(commands.iter().map(|c| (*c).to_string()).collect());
    }
    /// Every TTY prints `line` first instead of its PID.
    pub fn set_tty_first_line(&self, line: &str) {
        self.0.lock().unwrap().tty_first_line = Some(line.into());
    }
    /// Every TTY process exits right after printing its PID.
    pub fn tty_exits(&self) {
        self.0.lock().unwrap().tty_exits = true;
    }
    /// `name` prints `line` to stdout at `at`.
    pub fn print(&self, name: &str, at: chrono::DateTime<chrono::Utc>, line: &str) {
        self.0
            .lock()
            .unwrap()
            .logs
            .entry(name.into())
            .or_default()
            .push(LogLine {
                at,
                stderr: false,
                text: line.into(),
            });
    }
    /// Reading `name`'s logs hands over its lines, then never ends.
    pub fn hang_logs(&self, name: &str) {
        self.0.lock().unwrap().hang_logs.push(name.into());
    }
    pub fn prune_image(&self, image: &str) {
        self.0.lock().unwrap().pruned.push(image.into());
    }
    /// A local build takes `image`'s name.
    pub fn shadow(&self, image: &str) {
        self.0.lock().unwrap().shadowed.push(image.into());
    }
    pub fn fail_pull(&self, msg: &str) {
        self.0.lock().unwrap().fail_pull = Some(msg.into());
    }
    pub fn fail_run(&self, msg: &str) {
        self.0.lock().unwrap().fail_run = Some(msg.into());
    }
    pub fn clear_fail_run(&self) {
        self.0.lock().unwrap().fail_run = None;
    }
    /// Make `is_running` hang, like a wedged Docker daemon.
    pub fn slow_inspect(&self, d: std::time::Duration) {
        self.0.lock().unwrap().slow_inspect = Some(d);
    }
    pub fn fail_inspect(&self, msg: &str) {
        self.0.lock().unwrap().fail_inspect = Some(msg.into());
    }
    /// Listing `slug`'s containers fails, as when Docker is down.
    pub fn fail_list(&self, slug: &str) {
        self.0.lock().unwrap().fail_list.push(slug.into());
    }
    pub fn fail_remove(&self, msg: &str) {
        self.0.lock().unwrap().fail_remove = Some(msg.into());
    }
    /// Every later `call` (`pull`, `ensure_network`, `containers_for_app`,
    /// `remove`) never returns, like a wedged Docker daemon.
    pub fn hang(&self, call: &str) {
        self.0.lock().unwrap().hang.push(call.into());
    }
    async fn maybe_hang(&self, call: &str) {
        let hung = self.0.lock().unwrap().hang.iter().any(|h| h == call);
        if hung {
            std::future::pending::<()>().await;
        }
    }
    /// Removing works again.
    pub fn allow_remove(&self) {
        self.0.lock().unwrap().fail_remove = None;
    }
    /// Pretend a container already exists, as after a crash.
    pub fn add(&self, spec: ContainerSpec) {
        self.0
            .lock()
            .unwrap()
            .containers
            .insert(spec.name.clone(), spec);
    }
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
    pub fn container(&self, name: &str) -> Option<ContainerSpec> {
        self.0.lock().unwrap().containers.get(name).cloned()
    }
    /// `name` still exists but has stopped running.
    pub fn exit(&self, name: &str) {
        self.0.lock().unwrap().exited.push(name.into());
    }
    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().containers.keys().cloned().collect()
    }
    /// Record a call made elsewhere (Compose), to check the order.
    pub fn note(&self, call: String) {
        self.record(call);
    }
    /// A service that already runs, as from an earlier deploy.
    pub fn add_service(&self, spec: &ContainerSpec) {
        self.0
            .lock()
            .unwrap()
            .services
            .insert(spec.name.clone(), (spec.clone(), 1));
    }
    /// The log driver Docker would get for the service as last deployed.
    pub fn service_log_driver(&self, name: &str) -> Option<bollard::models::TaskSpecLogDriver> {
        let (spec, replicas) = self.service(name)?;
        roolify::engine::service_spec(&spec, replicas, 1)
            .task_template?
            .log_driver
    }
    /// A service as last created or updated, with its replica count.
    pub fn service(&self, name: &str) -> Option<(ContainerSpec, u32)> {
        self.0.lock().unwrap().services.get(name).cloned()
    }
    /// Report these service states, one per call, the last one from then on.
    pub fn set_service_states(&self, states: &[ServiceState]) {
        self.0.lock().unwrap().service_states = states.to_vec();
    }
    /// This engine is already a Swarm manager with these nodes.
    pub fn set_swarm(&self, addr: &str, nodes: Vec<SwarmNode>) {
        self.0.lock().unwrap().swarm = Some((addr.into(), nodes));
    }
    /// A container made outside the panel (another platform's proxy),
    /// created from `record`.
    pub fn set_record(&self, name: &str, record: serde_json::Value) {
        self.0.lock().unwrap().records.insert(name.into(), record);
    }
    pub fn record_of(&self, name: &str) -> Option<serde_json::Value> {
        self.0.lock().unwrap().records.get(name).cloned()
    }
    fn record(&self, call: String) {
        self.0.lock().unwrap().calls.push(call);
    }
}

#[async_trait]
impl Engine for FakeEngine {
    async fn create_record(&self, name: &str) -> Result<Option<serde_json::Value>> {
        Ok(self.0.lock().unwrap().records.get(name).cloned())
    }
    async fn recreate(&self, name: &str, record: &serde_json::Value) -> Result<()> {
        self.record(format!("recreate {name}"));
        if let Some(m) = self.0.lock().unwrap().fail_run.clone() {
            return Err(Error::string(&m));
        }
        self.0
            .lock()
            .unwrap()
            .records
            .insert(name.into(), record.clone());
        Ok(())
    }
    async fn ensure_network(&self, name: &str) -> Result<()> {
        self.record(format!("ensure_network {name}"));
        self.maybe_hang("ensure_network").await;
        Ok(())
    }
    async fn pull(
        &self,
        image: &str,
        login: Option<&Login>,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        match login {
            Some(l) => self.record(format!("pull {image} as {}", l.username)),
            None => self.record(format!("pull {image}")),
        }
        self.maybe_hang("pull").await;
        if let Some(m) = self.0.lock().unwrap().fail_pull.clone() {
            return Err(Error::string(&m));
        }
        on_line(format!("Pulled {image}"));
        Ok(())
    }
    async fn run(&self, spec: &ContainerSpec) -> Result<()> {
        self.record(format!("run {}", spec.name));
        let mut s = self.0.lock().unwrap();
        if let Some(m) = s.fail_run.clone() {
            return Err(Error::string(&m));
        }
        s.containers
            .entry(spec.name.clone())
            .or_insert_with(|| spec.clone());
        drop(s);
        for (n, aliases) in &spec.extra_networks {
            self.record(format!("connect {} {n} {}", spec.name, aliases.join(",")));
        }
        Ok(())
    }
    async fn ip(&self, _name: &str, _network: &str) -> Result<Ipv4Addr> {
        Ok(Ipv4Addr::LOCALHOST)
    }
    async fn remove(&self, name: &str) -> Result<()> {
        self.record(format!("remove {name}"));
        self.maybe_hang("remove").await;
        let mut s = self.0.lock().unwrap();
        if let Some(m) = s.fail_remove.clone() {
            return Err(Error::string(&m));
        }
        s.containers.remove(name);
        Ok(())
    }
    async fn network_names(&self, network: &str) -> Result<Vec<(String, Option<String>)>> {
        let s = self.0.lock().unwrap();
        Ok(s.containers
            .values()
            .flat_map(|c| {
                let app = c.labels.get("roolify.app").cloned();
                let mut names = Vec::new();
                if c.network == network {
                    names.push(c.name.clone());
                    names.extend(c.aliases.iter().cloned());
                }
                for (n, aliases) in &c.extra_networks {
                    if n == network {
                        names.push(c.name.clone());
                        names.extend(aliases.iter().cloned());
                    }
                }
                names.into_iter().map(move |n| (n, app.clone()))
            })
            .collect())
    }
    async fn remove_volume(&self, name: &str) -> Result<()> {
        self.record(format!("remove_volume {name}"));
        Ok(())
    }
    async fn remove_network(&self, name: &str) -> Result<()> {
        self.record(format!("remove_network {name}"));
        Ok(())
    }
    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>> {
        self.maybe_hang("containers_for_app").await;
        let s = self.0.lock().unwrap();
        if s.fail_list.iter().any(|f| f == slug) {
            return Err(Error::string("docker is down"));
        }
        Ok(s.containers
            .values()
            .filter(|c| c.labels.get("roolify.app").map(String::as_str) == Some(slug))
            .map(|c| c.name.clone())
            .collect())
    }
    async fn compose_containers(&self, project: &str) -> Result<Vec<(String, String)>> {
        let s = self.0.lock().unwrap();
        Ok(s.containers
            .values()
            .filter(|c| {
                c.labels
                    .get("com.docker.compose.project")
                    .map(String::as_str)
                    == Some(project)
                    // The fake keeps a container's network mode as its network.
                    && !roolify::engine::shares_namespace(&c.network)
            })
            .filter_map(|c| {
                let svc = c.labels.get("com.docker.compose.service")?;
                Some((c.name.clone(), svc.clone()))
            })
            .collect())
    }
    async fn is_running(&self, name: &str) -> Result<bool> {
        self.record(format!("is_running {name}"));
        let slow = self.0.lock().unwrap().slow_inspect;
        if let Some(d) = slow {
            tokio::time::sleep(d).await;
        }
        let s = self.0.lock().unwrap();
        if let Some(m) = s.fail_inspect.clone() {
            return Err(Error::string(&m));
        }
        Ok(s.services.contains_key(name)
            || (s.containers.contains_key(name) && !s.exited.iter().any(|e| e == name)))
    }
    async fn image_of(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .containers
            .get(name)
            .map(|c| c.image.clone()))
    }
    async fn image_exists(&self, image: &str) -> Result<bool> {
        Ok(!self.0.lock().unwrap().pruned.iter().any(|p| p == image))
    }
    /// A pulled image's ID is `sha256:id-<image>` with its repository's
    /// registry digest; a shadowed one has a local ID and no digest.
    async fn image_digests(&self, image: &str) -> Result<Option<(String, Vec<String>)>> {
        let s = self.0.lock().unwrap();
        if s.pruned.iter().any(|p| p == image) {
            return Ok(None);
        }
        if s.shadowed.iter().any(|p| p == image) {
            return Ok(Some((format!("sha256:local-{image}"), Vec::new())));
        }
        let repo = match image.rsplit_once(':') {
            Some((r, tag)) if !tag.contains('/') => r,
            _ => image,
        };
        Ok(Some((
            format!("sha256:id-{image}"),
            vec![format!("{repo}@sha256:0123")],
        )))
    }
    async fn stop(&self, name: &str) -> Result<()> {
        self.record(format!("stop {name}"));
        Ok(())
    }
    async fn start(&self, name: &str) -> Result<()> {
        self.record(format!("start {name}"));
        let gate = {
            let mut s = self.0.lock().unwrap();
            match &s.start_gate {
                Some((n, _)) if n == name => s.start_gate.take().map(|(_, g)| g),
                _ => None,
            }
        };
        if let Some(g) = gate {
            g.notified().await;
        }
        let mut s = self.0.lock().unwrap();
        if let Some(m) = s.fail_start.clone() {
            return Err(Error::string(&m));
        }
        s.exited.retain(|e| e != name);
        Ok(())
    }
    /// Every running container with a `roolify.app` label, its name
    /// standing in for the id.
    async fn stats(&self, name: &str) -> Result<Option<Stats>> {
        self.record(format!("stats {name}"));
        Ok(self.0.lock().unwrap().stats.get(name).cloned())
    }
    async fn memory_total(&self) -> Result<u64> {
        self.record("memory_total".into());
        Ok(self.0.lock().unwrap().memory_total.unwrap_or(1 << 30))
    }
    async fn running_apps(&self) -> Result<Vec<(String, String)>> {
        let s = self.0.lock().unwrap();
        Ok(s.containers
            .iter()
            .filter(|(n, _)| !s.exited.contains(n))
            .filter_map(|(n, c)| Some((n.clone(), c.labels.get("roolify.app")?.clone())))
            .collect())
    }
    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()> {
        self.record(format!("connect {name} {network} {}", aliases.join(",")));
        if let Some(c) = self.0.lock().unwrap().containers.get_mut(name) {
            c.extra_networks.push((network.into(), aliases.to_vec()));
        }
        Ok(())
    }
    async fn stop_graceful(&self, name: &str, grace: std::time::Duration) -> Result<()> {
        self.record(format!("stop_graceful {name} {}", grace.as_secs()));
        let gate = {
            let mut s = self.0.lock().unwrap();
            match &s.stop_gate {
                Some((n, _)) if n == name => s.stop_gate.take().map(|(_, g)| g),
                _ => None,
            }
        };
        if let Some(g) = gate {
            g.notified().await;
        }
        if let Some(m) = self.0.lock().unwrap().fail_stop.clone() {
            return Err(Error::string(&m));
        }
        Ok(())
    }
    async fn restarts(&self, name: &str) -> Result<i64> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .restarts
            .get(name)
            .copied()
            .unwrap_or(0))
    }
    async fn health_status(&self, name: &str) -> Result<Option<String>> {
        self.record(format!("health_status {name}"));
        let mut s = self.0.lock().unwrap();
        if let Some(seq) = s.health.get_mut(name) {
            let status = seq.first().cloned();
            if seq.len() > 1 {
                seq.remove(0);
            }
            return Ok(status);
        }
        // Without a script, a container with a healthcheck is healthy.
        Ok(s.containers
            .get(name)
            .and_then(|c| c.advanced.healthcheck.as_ref())
            .map(|_| "healthy".to_string()))
    }
    async fn run_job(
        &self,
        spec: &ContainerSpec,
        timeout: std::time::Duration,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<i64> {
        self.record(format!("run_job {} {}", spec.name, spec.image));
        let (code, hang) = {
            let mut s = self.0.lock().unwrap();
            s.jobs.push(spec.clone());
            (s.job_exit, s.job_hang)
        };
        if hang {
            return Err(Error::string(&format!(
                "job timed out after {}s",
                timeout.as_secs()
            )));
        }
        on_line(format!("job {} ran", spec.name));
        Ok(code)
    }
    async fn exec_ok(&self, name: &str, cmd: &[&str]) -> Result<bool> {
        self.record(format!("exec_ok {name} {}", cmd.join(" ")));
        let s = self.0.lock().unwrap();
        Ok(s.commands
            .as_ref()
            .is_none_or(|c| c.iter().any(|c| c == cmd[0])))
    }
    /// A TTY that prints PID 42, as the shell wrapper does, then echoes
    /// what is typed, like a terminal in cooked mode. It holds 4 KB.
    async fn exec_tty(&self, name: &str, cmd: &[&str], cols: u16, rows: u16) -> Result<Tty> {
        use futures_util::StreamExt;
        use tokio::io::AsyncReadExt;
        self.record(format!("exec_tty {name} {} {cols}x{rows}", cmd.join(" ")));
        let (typed, echo) = tokio::io::duplex(4096);
        let first = self
            .0
            .lock()
            .unwrap()
            .tty_first_line
            .clone()
            .unwrap_or_else(|| "42".into());
        let pid =
            futures_util::stream::once(async move { Ok(format!("{first}\r\n").into_bytes()) });
        if self.0.lock().unwrap().tty_exits {
            return Ok(Tty {
                id: format!("exec-{name}"),
                output: pid.boxed(),
                input: Box::pin(typed),
            });
        }
        let echoed = futures_util::stream::unfold(echo, |mut echo| async move {
            let mut buf = vec![0; 1024];
            match echo.read(&mut buf).await {
                Ok(0) | Err(_) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(buf), echo))
                }
            }
        });
        let output = pid.chain(echoed).boxed();
        Ok(Tty {
            id: format!("exec-{name}"),
            output,
            input: Box::pin(typed),
        })
    }
    async fn resize_tty(&self, id: &str, cols: u16, rows: u16) -> Result<()> {
        self.record(format!("resize_tty {id} {cols}x{rows}"));
        Ok(())
    }
    async fn swarm_init(&self, addr: &str) -> Result<()> {
        self.record(format!("swarm_init {addr}"));
        let mut s = self.0.lock().unwrap();
        if s.swarm.is_none() {
            let me = SwarmNode {
                hostname: "manager-1".into(),
                role: "manager".into(),
                status: "ready".into(),
                availability: "active".into(),
            };
            s.swarm = Some((addr.into(), vec![me]));
        }
        Ok(())
    }
    async fn swarm(&self) -> Result<Option<SwarmState>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .swarm
            .clone()
            .map(|(addr, nodes)| SwarmState {
                token: FAKE_JOIN_TOKEN.into(),
                addr: format!("{addr}:2377"),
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
        let call = format!("run_service {} x{replicas} gen {generation}", spec.name);
        match login {
            Some(l) => self.record(format!("{call} as {}", l.username)),
            None => self.record(call),
        }
        let mut s = self.0.lock().unwrap();
        if let Some(m) = s.fail_run.clone() {
            return Err(Error::string(&m));
        }
        Ok(s.services
            .insert(spec.name.clone(), (spec.clone(), replicas))
            .is_none())
    }
    async fn service_state(&self, name: &str, _generation: u64) -> Result<ServiceState> {
        let mut s = self.0.lock().unwrap();
        let Some((_, replicas)) = s.services.get(name).cloned() else {
            return Err(Error::string(&format!("service {name} not found")));
        };
        Ok(match s.service_states.len() {
            0 => ServiceState {
                running: replicas,
                settled: true,
                ..ServiceState::default()
            },
            1 => s.service_states[0].clone(),
            _ => s.service_states.remove(0),
        })
    }
    async fn undo_service(&self, name: &str) -> Result<()> {
        self.record(format!("undo_service {name}"));
        Ok(())
    }
    async fn remove_unused_networks(&self, prefix: &str) -> Result<Vec<String>> {
        self.record(format!("remove_unused_networks {prefix}"));
        Ok(Vec::new())
    }
    async fn remove_service(&self, name: &str) -> Result<()> {
        self.record(format!("remove_service {name}"));
        self.0.lock().unwrap().services.remove(name);
        Ok(())
    }
    async fn version(&self) -> Result<String> {
        self.record("version".into());
        match self.0.lock().unwrap().fail_inspect.clone() {
            Some(m) => Err(Error::string(&m)),
            None => Ok("29.0.0".into()),
        }
    }
    async fn logs_since(
        &self,
        id: &str,
        since: chrono::DateTime<chrono::Utc>,
        max_bytes: usize,
        into: &mut Logs,
    ) -> Result<()> {
        self.record(format!("logs {id}"));
        let (lines, hang) = {
            let s = self.0.lock().unwrap();
            (
                s.logs.get(id).cloned().unwrap_or_default(),
                s.hang_logs.iter().any(|h| h == id),
            )
        };
        for l in lines {
            into.push(l, since, max_bytes);
        }
        if hang {
            std::future::pending::<()>().await;
        }
        Ok(())
    }
    async fn tail_logs(&self, name: &str, lines: usize) -> Result<Vec<LogLine>> {
        self.record(format!("tail {name} {lines}"));
        let all = self
            .0
            .lock()
            .unwrap()
            .logs
            .get(name)
            .cloned()
            .unwrap_or_default();
        Ok(all[all.len().saturating_sub(lines)..].to_vec())
    }
}
