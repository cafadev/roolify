//! A `Dumper` that writes fixed bytes and records every call.
#![allow(dead_code)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::backup::Dumper;

#[derive(Clone, Default)]
pub struct FakeDumper {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub fail: Arc<Mutex<bool>>,
    /// Exit cleanly but write nothing, like a mis-redirected dump.
    pub empty: Arc<Mutex<bool>>,
    /// When set, `restore_db` and `load` wait here until notified, like a long load.
    pub hold: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// When set, `stop` waits here until notified, like a slow shutdown.
    pub stop_hold: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
    /// The `DOCKER_HOST` this copy is aimed at; `None` is the panel host's.
    pub host: Option<String>,
    /// Restore drills fail, like a dump that does not load.
    pub drill_fail: Arc<Mutex<bool>>,
    /// Free disk and free memory on the server, in bytes; plenty when unset.
    pub room: Arc<Mutex<Option<(u64, u64)>>>,
    /// Containers Roolify does not manage, as (name, image).
    pub foreign: Arc<Mutex<Vec<(String, String)>>>,
    /// What `probe` prints, by container; "0" when unset.
    pub probes: Arc<Mutex<std::collections::HashMap<String, String>>>,
    /// The bytes a `pipe` copies.
    pub piped: Arc<Mutex<u64>>,
}

impl FakeDumper {
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn note(&self, c: String) -> Result<()> {
        let c = match &self.host {
            Some(h) => format!("{c} on {h}"),
            None => c,
        };
        self.calls.lock().unwrap().push(c);
        if *self.fail.lock().unwrap() {
            return Err(Error::string("pg_dump: connection refused"));
        }
        Ok(())
    }
}

#[async_trait]
impl Dumper for FakeDumper {
    fn on(&self, docker_host: &str) -> Arc<dyn Dumper> {
        Arc::new(Self {
            host: Some(docker_host.into()),
            ..self.clone()
        })
    }
    async fn dump_db(&self, container: &str, kind: &str, out: &Path) -> Result<()> {
        self.note(format!("dump_db {container} {kind}"))?;
        let body: &[u8] = if *self.empty.lock().unwrap() {
            b""
        } else {
            b"PGDMP fake dump"
        };
        std::fs::write(out, body).map_err(Into::into)
    }
    async fn restore_db(&self, container: &str, kind: &str, input: &Path) -> Result<()> {
        let hold = self.hold.lock().unwrap().clone();
        if let Some(n) = hold {
            n.notified().await;
        }
        let body = std::fs::read_to_string(input).unwrap();
        self.note(format!("restore_db {container} {kind} {body}"))
    }
    async fn dump_volume(&self, volume: &str, out: &Path) -> Result<()> {
        self.note(format!("dump_volume {volume}"))?;
        std::fs::write(out, format!("tar of {volume}")).map_err(Into::into)
    }
    async fn restore_volume(&self, volume: &str, input: &Path) -> Result<()> {
        let body = std::fs::read_to_string(input).unwrap();
        self.note(format!("restore_volume {volume} {body}"))
    }
    async fn load(&self, container: &str, script: &str, input: &Path) -> Result<()> {
        let hold = self.hold.lock().unwrap().clone();
        if let Some(n) = hold {
            n.notified().await;
        }
        let body = String::from_utf8_lossy(&std::fs::read(input).unwrap()).into_owned();
        self.note(format!("load {container} {script} {body}"))
    }
    async fn stop(&self, c: &str) -> Result<()> {
        let r = self.note(format!("stop {c}"));
        let hold = self.stop_hold.lock().unwrap().take();
        if let Some(n) = hold {
            n.notified().await;
        }
        r
    }
    async fn start(&self, c: &str) -> Result<()> {
        self.note(format!("start {c}"))
    }
    async fn drill_db(&self, image: &str, kind: &str, input: &Path, memory: u64) -> Result<String> {
        let body = std::fs::read_to_string(input).unwrap();
        self.note(format!("drill_db {image} {kind} {body} memory={memory}"))?;
        if *self.drill_fail.lock().unwrap() {
            return Err(Error::string("pg_restore: input file is too short"));
        }
        Ok("3 tables".into())
    }
    async fn drill_volume(&self, input: &Path) -> Result<String> {
        let body = std::fs::read_to_string(input).unwrap();
        self.note(format!("drill_volume {body}"))?;
        if *self.drill_fail.lock().unwrap() {
            return Err(Error::string("gzip: stdin: not in gzip format"));
        }
        Ok("2 files".into())
    }
    async fn sweep_drills(&self) -> Result<()> {
        self.note("sweep_drills".into())
    }
    async fn room(&self) -> Result<roolify::backup::Room> {
        let (disk, memory) = self.room.lock().unwrap().unwrap_or((1 << 40, 8 << 30));
        Ok(roolify::backup::Room { disk, memory })
    }
    async fn foreign(&self) -> Result<Vec<(String, String)>> {
        // Not noted: a page lists them on every open.
        Ok(self.foreign.lock().unwrap().clone())
    }
    async fn pipe(&self, from: &str, dump: &str, to: &str, load: &str, cap: u64) -> Result<u64> {
        let hold = self.hold.lock().unwrap().clone();
        if let Some(n) = hold {
            n.notified().await;
        }
        self.note(format!("pipe {from} [{dump}] -> {to} [{load}]"))?;
        let n = *self.piped.lock().unwrap();
        if n > cap {
            return Err(Error::BadRequest("past the import limit".into()));
        }
        Ok(n)
    }
    async fn probe(&self, container: &str, _script: &str) -> Result<String> {
        Ok(self
            .probes
            .lock()
            .unwrap()
            .get(container)
            .cloned()
            .unwrap_or_else(|| "0".into()))
    }
}
