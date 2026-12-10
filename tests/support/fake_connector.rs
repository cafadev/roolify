//! A `Connector` that hands out one `FakeEngine` and `FakeProxy` per
//! server instead of opening SSH.
#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::{
    models::servers,
    servers::{Connector, Remote, TcpDialer},
};

use super::{
    fake_builder::FakeBuilder, fake_engine::FakeEngine, fake_proxy::FakeProxy,
    fake_shell::FakeShell,
};

#[derive(Default)]
struct State {
    hosts: BTreeMap<i64, (FakeEngine, FakeProxy, FakeBuilder)>,
    shells: BTreeMap<i64, FakeShell>,
    /// `connect <id> <key>` and `forget <id>`, in order.
    calls: Vec<String>,
    /// Servers whose connection fails with this message.
    unreachable: BTreeMap<i64, String>,
}

#[derive(Clone, Default)]
pub struct FakeConnector(Arc<Mutex<State>>);

impl FakeConnector {
    /// The fakes standing in for server `id`, made on first use.
    pub fn host(&self, id: i64) -> (FakeEngine, FakeProxy, FakeBuilder) {
        self.0.lock().unwrap().hosts.entry(id).or_default().clone()
    }
    pub fn engine(&self, id: i64) -> FakeEngine {
        self.host(id).0
    }
    pub fn proxy(&self, id: i64) -> FakeProxy {
        self.host(id).1
    }
    pub fn builder(&self, id: i64) -> FakeBuilder {
        self.host(id).2
    }
    /// The shell standing in for server `id`, made on first use.
    pub fn shell(&self, id: i64) -> FakeShell {
        self.0.lock().unwrap().shells.entry(id).or_default().clone()
    }
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
    /// Connecting to server `id` fails with `msg`.
    pub fn unreachable(&self, id: i64, msg: &str) {
        self.0.lock().unwrap().unreachable.insert(id, msg.into());
    }
    /// Connecting to server `id` works again.
    pub fn reachable(&self, id: i64) {
        self.0.lock().unwrap().unreachable.remove(&id);
    }
}

#[async_trait]
impl Connector for FakeConnector {
    async fn connect(&self, server: &servers::Model, private_key: &str) -> Result<Remote> {
        let first = private_key.lines().next().unwrap_or_default().to_string();
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("connect {} {first}", server.id));
        if let Some(m) = self.0.lock().unwrap().unreachable.get(&server.id) {
            return Err(Error::string(m));
        }
        let (engine, proxy, builder) = self.host(server.id);
        Ok(Remote {
            engine: Arc::new(engine),
            proxy: Arc::new(proxy),
            builder: Arc::new(builder),
            docker_host: format!("fake://{}", server.id),
            dialer: Arc::new(TcpDialer),
            shell: Arc::new(self.shell(server.id)),
        })
    }

    async fn forget(&self, server_id: i64) {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("forget {server_id}"));
    }
}
