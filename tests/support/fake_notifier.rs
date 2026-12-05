//! A `Notifier` that records what it would send, and can be slow or fail.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::notify::{ChannelConfig, Message, Notifier};

#[derive(Default)]
struct State {
    sent: Vec<(String, String)>,
    titles: Vec<String>,
    delay: Option<std::time::Duration>,
    fail: Option<String>,
}

#[derive(Clone, Default)]
pub struct FakeNotifier(Arc<Mutex<State>>);

impl FakeNotifier {
    /// `(channel kind, event)` per delivery, in order.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().sent.clone()
    }
    /// The title of each delivery, in order.
    pub fn titles(&self) -> Vec<String> {
        self.0.lock().unwrap().titles.clone()
    }
    pub fn slow(&self, d: std::time::Duration) {
        self.0.lock().unwrap().delay = Some(d);
    }
    pub fn fail(&self, msg: &str) {
        self.0.lock().unwrap().fail = Some(msg.into());
    }
}

#[async_trait]
impl Notifier for FakeNotifier {
    async fn deliver(&self, c: &ChannelConfig, m: &Message) -> Result<()> {
        let delay = self.0.lock().unwrap().delay;
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let mut s = self.0.lock().unwrap();
        if let Some(e) = s.fail.clone() {
            return Err(Error::string(&e));
        }
        s.sent.push((c.kind().into(), m.event.as_str().into()));
        s.titles.push(m.title.clone());
        Ok(())
    }
}
