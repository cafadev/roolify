//! A `Builder` that records every call and can be told to fail.
#![allow(dead_code)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::{
    builder::{Builder, OnLine},
    registry::Login,
};

#[derive(Default)]
struct State {
    calls: Vec<String>,
    fail_clone: Option<String>,
    fail_build: Option<String>,
    fail_push: Option<String>,
    usage: Vec<roolify::disk::DiskRow>,
}

#[derive(Clone, Default)]
pub struct FakeBuilder(Arc<Mutex<State>>);

pub const SHA: &str = "abc1234def";

impl FakeBuilder {
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
    pub fn fail_clone(&self, msg: &str) {
        self.0.lock().unwrap().fail_clone = Some(msg.into());
    }
    pub fn fail_build(&self, msg: &str) {
        self.0.lock().unwrap().fail_build = Some(msg.into());
    }
    /// What `disk_usage` reports.
    pub fn set_usage(&self, rows: Vec<roolify::disk::DiskRow>) {
        self.0.lock().unwrap().usage = rows;
    }
    pub fn fail_push(&self, msg: &str) {
        self.0.lock().unwrap().fail_push = Some(msg.into());
    }
}

#[async_trait]
impl Builder for FakeBuilder {
    async fn keygen(&self, comment: &str) -> Result<(String, String)> {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("keygen {comment}"));
        Ok((
            "-----BEGIN OPENSSH PRIVATE KEY-----\nfake\n-----END OPENSSH PRIVATE KEY-----\n".into(),
            format!("ssh-ed25519 AAAAfake {comment}"),
        ))
    }

    async fn checkout(
        &self,
        url: &str,
        branch: &str,
        commit: Option<&str>,
        key: Option<&str>,
        _work: &Path,
        on_line: OnLine<'_>,
    ) -> Result<String> {
        let mut s = self.0.lock().unwrap();
        s.calls.push(format!(
            "clone {url} {branch} {} key={}",
            commit.unwrap_or("-"),
            key.is_some()
        ));
        if let Some(m) = s.fail_clone.take() {
            return Err(Error::string(&m));
        }
        on_line(format!("Cloning into {url}"));
        Ok(commit.unwrap_or(SHA).to_string())
    }

    async fn build(&self, _work: &Path, tag: &str, slug: &str, on_line: OnLine<'_>) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.calls.push(format!("build {tag} {slug}"));
        if let Some(m) = s.fail_build.take() {
            return Err(Error::string(&m));
        }
        on_line("#1 DONE".into());
        Ok(())
    }

    async fn push(&self, tag: &str, login: &Login, on_line: OnLine<'_>) -> Result<()> {
        let mut s = self.0.lock().unwrap();
        s.calls
            .push(format!("push {tag} as {}@{}", login.username, login.host));
        if let Some(m) = s.fail_push.take() {
            return Err(Error::string(&m));
        }
        on_line(format!("{tag}: digest: sha256:fake"));
        Ok(())
    }

    async fn prune(&self, prefix: &str, keep: &[String]) -> Result<Vec<String>> {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("prune {prefix} keep={}", keep.join(",")));
        Ok(Vec::new())
    }

    async fn disk_usage(&self) -> Result<Vec<roolify::disk::DiskRow>> {
        self.0.lock().unwrap().calls.push("disk_usage".into());
        Ok(self.0.lock().unwrap().usage.clone())
    }

    async fn clean(&self, keep: &[String]) -> Result<roolify::disk::Cleaned> {
        self.0
            .lock()
            .unwrap()
            .calls
            .push(format!("clean keep={}", keep.join(",")));
        Ok(roolify::disk::Cleaned {
            images: vec!["old:1".into()],
            cache: "Total: 1.2GB".into(),
        })
    }
}
