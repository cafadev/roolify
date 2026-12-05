//! A `Shipper` that records each batch it would post, and can fail per kind.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::drains::{DrainConfig, Entry, Shipper};

#[derive(Default)]
struct State {
    batches: Vec<(String, Vec<String>)>,
    fail_kind: Option<String>,
    slow: Option<(String, std::time::Duration)>,
}

#[derive(Clone, Default)]
pub struct FakeShipper(Arc<Mutex<State>>);

impl FakeShipper {
    /// `(drain kind, line texts)` per post, in order.
    pub fn batches(&self) -> Vec<(String, Vec<String>)> {
        self.0.lock().unwrap().batches.clone()
    }
    /// Every line shipped to drains of `kind`, in order.
    pub fn lines(&self, kind: &str) -> Vec<String> {
        self.batches()
            .into_iter()
            .filter(|(k, _)| k == kind)
            .flat_map(|(_, l)| l)
            .collect()
    }
    /// Drains of `kind` take `d` to answer each post.
    pub fn slow_kind(&self, kind: &str, d: std::time::Duration) {
        self.0.lock().unwrap().slow = Some((kind.into(), d));
    }
    /// Drains of `kind` refuse every post.
    pub fn fail_kind(&self, kind: &str) {
        self.0.lock().unwrap().fail_kind = Some(kind.into());
    }
}

#[async_trait]
impl Shipper for FakeShipper {
    async fn ship(&self, c: &DrainConfig, entries: &[Entry]) -> Result<()> {
        let slow = self.0.lock().unwrap().slow.clone();
        if let Some((kind, d)) = slow {
            if kind == c.kind() {
                tokio::time::sleep(d).await;
            }
        }
        let mut s = self.0.lock().unwrap();
        if s.fail_kind.as_deref() == Some(c.kind()) {
            return Err(Error::string("HTTP 403"));
        }
        s.batches.push((
            c.kind().into(),
            entries.iter().map(|e| e.line.text.clone()).collect(),
        ));
        Ok(())
    }
}
