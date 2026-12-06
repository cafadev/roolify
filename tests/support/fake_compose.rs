//! A `Compose` that records calls and the files it was handed.
#![allow(dead_code)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::Result;
use roolify::compose::Compose;

use super::fake_engine::FakeEngine;

/// Its calls, and an engine to note them in too, to check their order
/// against Docker's.
#[derive(Clone, Default)]
pub struct FakeCompose(Arc<Mutex<Vec<String>>>, Option<FakeEngine>);

impl FakeCompose {
    pub fn with_engine(engine: FakeEngine) -> Self {
        Self(Arc::default(), Some(engine))
    }
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl Compose for FakeCompose {
    async fn create(
        &self,
        project: &str,
        _dir: &Path,
        _on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        if let Some(e) = &self.1 {
            e.note(format!("compose create {project}"));
        }
        Ok(())
    }
    async fn up(
        &self,
        project: &str,
        dir: &Path,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        let files = ["compose.yaml", "roolify.override.yaml", ".env"]
            .iter()
            .map(|f| std::fs::read_to_string(dir.join(f)).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.0
            .lock()
            .unwrap()
            .push(format!("up {project}\n{files}"));
        if let Some(e) = &self.1 {
            e.note(format!("compose up {project}"));
        }
        on_line("Container started".into());
        Ok(())
    }
    async fn down(&self, project: &str, _dir: &Path, volumes: bool) -> Result<()> {
        let flag = if volumes { " --volumes" } else { "" };
        self.0.lock().unwrap().push(format!("down {project}{flag}"));
        Ok(())
    }
}
