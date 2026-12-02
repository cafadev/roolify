//! Five failed logins within 15 minutes lock that email for 15 minutes.
//! In memory: a restart clears it, which is acceptable for one admin.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

pub const MAX_FAILURES: usize = 5;
pub const WINDOW: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, PartialEq, Eq)]
pub struct Locked;

#[derive(Default)]
struct Entry {
    failures: Vec<Instant>,
    locked_until: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct Lockout(Arc<Mutex<HashMap<String, Entry>>>);

impl Lockout {
    /// Count one login attempt, before its password is checked. A success
    /// calls `reset`, so only failures stay counted.
    ///
    /// # Errors
    /// `Locked` while the email is locked.
    pub fn attempt(&self, email: &str) -> Result<(), Locked> {
        let now = Instant::now();
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&email.to_lowercase())
            .and_then(|e| e.locked_until)
            .is_some_and(|until| until > now)
        {
            return Err(Locked);
        }
        // ponytail: bounded by pruning idle entries once the map is large; a
        // distributed spray of emails still costs one small entry each.
        if map.len() > 10_000 {
            map.retain(|_, e| {
                e.locked_until.is_some_and(|u| u > now)
                    || e.failures.iter().any(|t| now.duration_since(*t) < WINDOW)
            });
        }
        let entry = map.entry(email.to_lowercase()).or_default();
        entry.failures.retain(|t| now.duration_since(*t) < WINDOW);
        entry.failures.push(now);
        if entry.failures.len() >= MAX_FAILURES {
            entry.locked_until = Some(now + WINDOW);
            entry.failures.clear();
        }
        Ok(())
    }

    pub fn reset(&self, email: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&email.to_lowercase());
    }
}
