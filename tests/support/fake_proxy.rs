//! A `Proxy` that records every config Caddy would have applied.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::proxy::Proxy;
use serde_json::Value;

#[derive(Default)]
struct State {
    configs: Vec<Value>,
    /// Apply the next config, then report an error (a timeout after Caddy
    /// already switched).
    apply_then_fail: Option<String>,
}

#[derive(Clone, Default)]
pub struct FakeProxy(Arc<Mutex<State>>);

impl FakeProxy {
    pub fn configs(&self) -> Vec<Value> {
        self.0.lock().unwrap().configs.clone()
    }
    pub fn apply_then_fail_next(&self, msg: &str) {
        self.0.lock().unwrap().apply_then_fail = Some(msg.into());
    }
}

#[async_trait]
impl Proxy for FakeProxy {
    async fn load(&self, config: &Value) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.configs.push(config.clone());
        match s.apply_then_fail.take() {
            Some(m) => Err(Error::string(&m)),
            None => Ok(()),
        }
    }
}
