//! A `Builder` that records every call and can be told to fail.
#![allow(dead_code)]

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use roolify::{
    builder::{BuildOptions, Builder, OnLine},
    registry::Login,
};

/// (dir, dockerfile, args, secrets) of a build.
pub type Opts = (String, String, Vec<(String, String)>, Vec<(String, String)>);

#[derive(Default)]
struct State {
    calls: Vec<String>,
    fail_clone: Option<String>,
    fail_build: Option<String>,
    fail_push: Option<String>,
    fail_keygen: Option<String>,
    usage: Vec<roolify::disk::DiskRow>,
    hang_build: bool,
    /// (dir, dockerfile, args, secrets) of the last build.
    opts: Option<Opts>,
    /// Files a clone puts in `work/src`, by name.
    files: Vec<(String, String)>,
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
    /// The next build never ends on its own.
    pub fn hang_build(&self) {
        self.0.lock().unwrap().hang_build = true;
    }
    /// (dir, dockerfile, args, secrets) of the last build.
    pub fn last_opts(&self) -> Option<Opts> {
        self.0.lock().unwrap().opts.clone()
    }
    /// Every clone holds these files at its root.
    pub fn serve_files(&self, files: &[(&str, &str)]) {
        self.0.lock().unwrap().files = files
            .iter()
            .map(|(n, t)| ((*n).to_string(), (*t).to_string()))
            .collect();
    }
    pub fn fail_push(&self, msg: &str) {
        self.0.lock().unwrap().fail_push = Some(msg.into());
    }
    pub fn fail_keygen(&self, msg: &str) {
        self.0.lock().unwrap().fail_keygen = Some(msg.into());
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
        if let Some(m) = self.0.lock().unwrap().fail_keygen.take() {
            return Err(Error::string(&m));
        }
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
        work: &Path,
        on_line: OnLine<'_>,
    ) -> Result<String> {
        let files = self.0.lock().unwrap().files.clone();
        if !files.is_empty() {
            std::fs::create_dir_all(work.join("src"))?;
            for (name, text) in files {
                std::fs::write(work.join("src").join(name), text)?;
            }
        }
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

    async fn build(
        &self,
        _work: &Path,
        tag: &str,
        slug: &str,
        opts: &BuildOptions,
        on_line: OnLine<'_>,
    ) -> Result<()> {
        let hang = {
            let mut s = self.0.lock().unwrap();
            s.calls.push(format!("build {tag} {slug}"));
            s.opts = Some((
                opts.dir.clone(),
                opts.dockerfile.clone(),
                opts.args.clone(),
                opts.secrets.clone(),
            ));
            if let Some(m) = s.fail_build.take() {
                return Err(Error::string(&m));
            }
            std::mem::take(&mut s.hang_build)
        };
        // A careless Dockerfile that prints its secrets.
        for (_, v) in &opts.secrets {
            on_line(format!("echo {v}"));
        }
        if hang {
            on_line("#2 still building".into());
            std::future::pending::<()>().await;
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
