//! A shell in a running container, for the browser terminal: which shell
//! to start, how many may be open, and the loop between the browser and
//! the shell. Typed input passes through and is never kept.

use std::{sync::Arc, time::Duration};

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use loco_rs::Result;
use tokio::{io::AsyncWriteExt, sync::Semaphore, time::Instant};

use crate::engine::{Engine, Tty};

/// Open terminals at once, across all users. Each holds a shell process in
/// its container and a Docker connection.
pub const MAX_SESSIONS: usize = 5;
/// A terminal nobody typed in for this long is closed.
pub const IDLE: Duration = Duration::from_secs(15 * 60);
/// The shells tried, in order.
const SHELLS: [&str; 2] = ["bash", "sh"];
/// How long finding a shell may take before the terminal gives up.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Places for open terminals; a held [`Place`] is one open terminal.
#[derive(Clone)]
pub struct Sessions(Arc<Semaphore>);

pub type Place = tokio::sync::OwnedSemaphorePermit;

impl Default for Sessions {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_SESSIONS)))
    }
}

impl Sessions {
    /// A place for one more terminal, or `None` when all are taken.
    #[must_use]
    pub fn try_open(&self) -> Option<Place> {
        self.0.clone().try_acquire_owned().ok()
    }
}

/// What the browser sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Keys(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The browser left: the page closed or the connection dropped.
    Closed,
    /// The shell exited.
    Exited,
    Idle,
}

/// Start bash, else sh, in the running container `name`. `None` when the
/// image has neither.
///
/// # Errors
/// Docker failure, or finding a shell took too long.
pub async fn open_shell(
    engine: &dyn Engine,
    name: &str,
    cols: u16,
    rows: u16,
) -> Result<Option<Tty>> {
    for shell in SHELLS {
        let found = tokio::time::timeout(
            PROBE_TIMEOUT,
            engine.exec_ok(name, &[shell, "-c", "exit 0"]),
        )
        .await
        .map_err(|_| loco_rs::Error::string("finding a shell took too long"))??;
        if found {
            return engine.exec_tty(name, &[shell], cols, rows).await.map(Some);
        }
    }
    Ok(None)
}

/// Pass keys to the shell and its output to the browser until the browser
/// leaves, the shell exits, or nobody types for `idle`.
pub async fn pump<I, O>(
    engine: &dyn Engine,
    tty: Tty,
    mut input: I,
    mut output: O,
    idle: Duration,
) -> End
where
    I: Stream<Item = Input> + Unpin,
    O: Sink<Vec<u8>> + Unpin,
{
    let Tty {
        id,
        output: mut shell_out,
        input: mut shell_in,
    } = tty;
    let deadline = tokio::time::sleep(idle);
    tokio::pin!(deadline);
    let end = loop {
        tokio::select! {
            msg = input.next() => match msg {
                None => break End::Closed,
                Some(Input::Keys(keys)) => {
                    deadline.as_mut().reset(Instant::now() + idle);
                    if shell_in.write_all(&keys).await.is_err() || shell_in.flush().await.is_err() {
                        break End::Exited;
                    }
                }
                Some(Input::Resize { cols, rows }) => {
                    if let Err(e) = engine.resize_tty(&id, cols, rows).await {
                        tracing::debug!(error = %e, "terminal resize failed");
                    }
                }
            },
            chunk = shell_out.next() => match chunk {
                Some(Ok(bytes)) => {
                    if output.send(bytes).await.is_err() {
                        break End::Closed;
                    }
                }
                Some(Err(_)) | None => {
                    let _ = output.send(b"\r\n[The shell exited.]\r\n".to_vec()).await;
                    break End::Exited;
                }
            },
            () = &mut deadline => {
                let notice = format!("\r\n[Closed after {} minutes idle.]\r\n", idle.as_secs() / 60);
                let _ = output.send(notice.into_bytes()).await;
                break End::Idle;
            }
        }
    };
    // Closing the shell's input ends an interactive shell, as Ctrl-D would.
    // ponytail: a program that ignores EOF (a running `top`) outlives the
    // session until it exits; kill the exec's process if that shows up.
    let _ = shell_in.shutdown().await;
    end
}
