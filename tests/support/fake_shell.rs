//! A `Shell` that answers fixed command lines with recorded output.
#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use roolify::servers::{Ran, Shell};

#[derive(Default)]
struct State {
    /// Command line to (exit code, stdout).
    answers: BTreeMap<String, (i32, String)>,
    /// Every command line run, in order.
    calls: Vec<String>,
}

#[derive(Clone, Default)]
pub struct FakeShell(Arc<Mutex<State>>);

impl FakeShell {
    /// `line` (the arguments joined by spaces) exits `code` printing `stdout`.
    pub fn answer(&self, line: &str, code: i32, stdout: &str) -> &Self {
        self.0
            .lock()
            .unwrap()
            .answers
            .insert(line.into(), (code, stdout.into()));
        self
    }
    pub fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
}

#[async_trait]
impl Shell for FakeShell {
    async fn run(&self, argv: &[&str]) -> std::io::Result<Ran> {
        let line = argv.join(" ");
        let mut s = self.0.lock().unwrap();
        s.calls.push(line.clone());
        Ok(match s.answers.get(&line) {
            Some((code, out)) => Ran {
                code: Some(*code),
                stdout: out.clone(),
                stderr: String::new(),
            },
            None => Ran {
                code: Some(1),
                stdout: String::new(),
                stderr: format!(
                    " !     `{}` is not a dokku command.\n",
                    argv.get(2).unwrap_or(&"")
                ),
            },
        })
    }
}
