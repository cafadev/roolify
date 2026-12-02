//! A `Proxy` that records every config it is asked to load.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use roolify::proxy::Proxy;
use serde_json::Value;

#[derive(Clone, Default)]
pub struct FakeProxy(Arc<Mutex<Vec<Value>>>);

impl FakeProxy {
    pub fn configs(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl Proxy for FakeProxy {
    async fn load(&self, config: &Value) -> loco_rs::Result<()> {
        self.0.lock().unwrap().push(config.clone());
        Ok(())
    }
}
