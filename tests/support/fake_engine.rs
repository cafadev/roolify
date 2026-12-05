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
    engine::{ContainerSpec, Engine},
    registry::Login,
};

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
    job_exit: i64,
    job_hang: bool,
    /// Every one-shot container run, in order.
    jobs: Vec<ContainerSpec>,
    /// Containers that exist but no longer run.
    exited: Vec<String>,
    restarts: BTreeMap<String, i64>,
    /// Health statuses to report, in order; the last one sticks.
    health: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
pub struct FakeEngine(Arc<Mutex<State>>);

impl FakeEngine {
    /// Every job exits with `code`.
    pub fn job_exit(&self, code: i64) {
        self.0.lock().unwrap().job_exit = code;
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
    pub fn prune_image(&self, image: &str) {
        self.0.lock().unwrap().pruned.push(image.into());
    }
    pub fn fail_pull(&self, msg: &str) {
        self.0.lock().unwrap().fail_pull = Some(msg.into());
    }
    pub fn fail_run(&self, msg: &str) {
        self.0.lock().unwrap().fail_run = Some(msg.into());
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
    /// The specs of the one-shot containers run so far.
    pub fn jobs(&self) -> Vec<ContainerSpec> {
        self.0.lock().unwrap().jobs.clone()
    }
    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().containers.keys().cloned().collect()
    }
    fn record(&self, call: String) {
        self.0.lock().unwrap().calls.push(call);
    }
}

#[async_trait]
impl Engine for FakeEngine {
    async fn ensure_network(&self, name: &str) -> Result<()> {
        self.record(format!("ensure_network {name}"));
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
        let mut s = self.0.lock().unwrap();
        if let Some(m) = s.fail_remove.clone() {
            return Err(Error::string(&m));
        }
        s.containers.remove(name);
        Ok(())
    }
    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>> {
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
        Ok(s.containers.contains_key(name) && !s.exited.iter().any(|e| e == name))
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
    async fn stop(&self, name: &str) -> Result<()> {
        self.record(format!("stop {name}"));
        Ok(())
    }
    async fn start(&self, name: &str) -> Result<()> {
        self.record(format!("start {name}"));
        Ok(())
    }
    /// Every container with a `roolify.app` label, its name standing in for the id.
    async fn running_apps(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .containers
            .iter()
            .filter_map(|(n, c)| Some((n.clone(), c.labels.get("roolify.app")?.clone())))
            .collect())
    }
    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()> {
        self.record(format!("connect {name} {network} {}", aliases.join(",")));
        Ok(())
    }
    async fn stop_graceful(&self, name: &str, grace: std::time::Duration) -> Result<()> {
        self.record(format!("stop_graceful {name} {}", grace.as_secs()));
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
}
