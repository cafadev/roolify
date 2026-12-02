//! Live deploy logs fan out to every open log stream. Lines are stored first
//! (see `deployment_logs`), so a stream that connects late replays from the
//! database and then follows here.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::broadcast;

use crate::models::deployments::{Status, Step};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    Line { seq: i64, text: String },
    Status(Status),
    Step(Step),
}

#[derive(Clone, Default)]
pub struct LogHub(Arc<Mutex<HashMap<i64, broadcast::Sender<LogEvent>>>>);

impl LogHub {
    #[must_use]
    pub fn subscribe(&self, deployment_id: i64) -> broadcast::Receiver<LogEvent> {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(deployment_id)
            .or_insert_with(|| broadcast::channel(1024).0)
            .subscribe()
    }

    /// Send to current subscribers. The channel is dropped once the
    /// deployment finishes or nobody listens any more.
    pub fn publish(&self, deployment_id: i64, event: LogEvent) {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let finished = matches!(event, LogEvent::Status(s) if s.is_finished());
        if let Some(tx) = map.get(&deployment_id) {
            let _ = tx.send(event);
            if finished || tx.receiver_count() == 0 {
                map.remove(&deployment_id);
            }
        }
    }
}
