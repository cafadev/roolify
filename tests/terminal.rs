mod support;

use std::time::Duration;

use futures_util::{stream, StreamExt as _};
use roolify::{
    engine::Engine,
    terminal::{open_shell, pump, End, Input, Sessions},
};
use support::fake_engine::FakeEngine;

fn text(out: &[Vec<u8>]) -> String {
    String::from_utf8(out.concat()).unwrap()
}

#[tokio::test]
async fn the_shell_is_bash_when_the_image_has_it() {
    let engine = FakeEngine::default();
    let tty = open_shell(&engine, "roolify-web-1", 120, 40).await.unwrap();
    assert!(tty.is_some());
    assert!(engine
        .calls()
        .contains(&"exec_tty roolify-web-1 bash 120x40".to_string()));
}

#[tokio::test]
async fn the_shell_falls_back_to_sh() {
    let engine = FakeEngine::default();
    engine.set_commands(&["sh"]);
    open_shell(&engine, "roolify-web-1", 80, 24)
        .await
        .unwrap()
        .unwrap();
    assert!(engine
        .calls()
        .contains(&"exec_tty roolify-web-1 sh 80x24".to_string()));
}

#[tokio::test]
async fn an_image_without_a_shell_gets_none() {
    let engine = FakeEngine::default();
    engine.set_commands(&[]);
    assert!(open_shell(&engine, "roolify-web-1", 80, 24)
        .await
        .unwrap()
        .is_none());
    assert!(!engine.calls().iter().any(|c| c.starts_with("exec_tty")));
}

#[tokio::test]
async fn keys_reach_the_shell_and_its_output_reaches_the_browser() {
    let engine = FakeEngine::default();
    let tty = engine.exec_tty("c", &["sh"], 80, 24).await.unwrap();
    let input = stream::iter([
        Input::Keys(b"ls\r".to_vec()),
        Input::Resize {
            cols: 100,
            rows: 30,
        },
    ])
    .chain(stream::pending());
    let mut out = Vec::new();
    let end = pump(&engine, tty, input, &mut out, Duration::from_millis(300)).await;
    assert_eq!(end, End::Idle);
    let shown = text(&out);
    assert!(shown.starts_with("ls\r"), "{shown:?}");
    assert!(engine.calls().contains(&"resize_tty exec-c 100x30".into()));
}

#[tokio::test]
async fn an_idle_session_ends_with_a_notice() {
    let engine = FakeEngine::default();
    let tty = engine.exec_tty("c", &["sh"], 80, 24).await.unwrap();
    let mut out = Vec::new();
    let end = pump(
        &engine,
        tty,
        stream::pending(),
        &mut out,
        Duration::from_millis(50),
    )
    .await;
    assert_eq!(end, End::Idle);
    assert!(text(&out).contains("idle"), "{:?}", text(&out));
}

#[tokio::test]
async fn closing_the_page_ends_the_session() {
    let engine = FakeEngine::default();
    let tty = engine.exec_tty("c", &["sh"], 80, 24).await.unwrap();
    let mut out = Vec::new();
    let end = pump(
        &engine,
        tty,
        stream::empty(),
        &mut out,
        Duration::from_secs(60),
    )
    .await;
    assert_eq!(end, End::Closed);
}

#[test]
fn sessions_are_limited_and_a_closed_one_frees_its_place() {
    let sessions = Sessions::default();
    let held: Vec<_> = (0..roolify::terminal::MAX_SESSIONS)
        .map(|_| sessions.try_open().expect("a free place"))
        .collect();
    assert!(sessions.try_open().is_none(), "over the limit");
    drop(held);
    assert!(sessions.try_open().is_some());
}
