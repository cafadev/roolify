//! A `Compose` that records calls and the files it was handed.
#![allow(dead_code)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::Result;
use roolify::compose::Compose;

#[derive(Clone, Default)]
pub struct FakeCompose(Arc<Mutex<Vec<String>>>);

impl FakeCompose {
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl Compose for FakeCompose {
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
        on_line("Container started".into());
        Ok(())
    }
    async fn down(&self, project: &str, _dir: &Path, volumes: bool) -> Result<()> {
        let flag = if volumes { " --volumes" } else { "" };
        self.0.lock().unwrap().push(format!("down {project}{flag}"));
        Ok(())
    }
}
