use chrono::{DateTime, Utc};
use roolify::schedule;

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

#[test]
fn five_fields_in_utc_are_a_schedule() {
    for ok in [
        "0 2 * * *",
        "*/15 * * * *",
        "30 4 1 * mon-fri",
        " 0 2 * * * ",
    ] {
        assert!(schedule::parse(ok).is_ok(), "{ok}");
    }
}

#[test]
fn anything_else_is_not_a_valid_schedule() {
    for bad in [
        "",
        "nope",
        "0 2 * *",
        "0 0 2 * * *",
        "0 0 2 * * * 2027",
        "61 * * * *",
    ] {
        let e = schedule::parse(bad).unwrap_err();
        assert!(e.0.starts_with("Not a valid schedule"), "{bad}: {}", e.0);
    }
}

#[test]
fn a_schedule_reads_in_words() {
    let words = schedule::describe("0 2 * * *").unwrap();
    assert!(words.contains("02:00"), "{words}");
    assert!(words.contains("UTC"), "{words}");
    assert_eq!(
        schedule::describe("*/2 * * * *").as_deref(),
        Some("Every 2 minutes (UTC)")
    );
}

#[test]
fn the_next_run_is_the_first_match_after_now() {
    let now = at("2026-12-04T10:15:30Z");
    assert_eq!(
        schedule::next_after("0 2 * * *", now),
        Some(at("2026-12-05T02:00:00Z"))
    );
    assert_eq!(
        schedule::next_after("*/15 * * * *", now),
        Some(at("2026-12-04T10:30:00Z"))
    );
}

#[test]
fn a_job_is_due_only_in_its_own_minute() {
    assert!(schedule::due_at("0 2 * * *", at("2026-12-05T02:00:00Z")));
    // Seconds into the minute still count as that minute.
    assert!(schedule::due_at("0 2 * * *", at("2026-12-05T02:00:41Z")));
    assert!(!schedule::due_at("0 2 * * *", at("2026-12-05T02:01:00Z")));
    assert!(!schedule::due_at("0 2 * * *", at("2026-12-05T01:59:00Z")));
    assert!(!schedule::due_at("not cron", at("2026-12-05T02:00:00Z")));
}

#[test]
fn a_tick_that_overran_catches_up_the_minutes_it_missed() {
    let minutes = |last, now| {
        schedule::minutes_to_tick(at(last), at(now))
            .into_iter()
            .map(|t| t.format("%H:%M").to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        minutes("2026-12-05T02:00:30Z", "2026-12-05T02:02:10Z"),
        ["02:01", "02:02"]
    );
    assert!(minutes("2026-12-05T02:00:30Z", "2026-12-05T02:00:59Z").is_empty());
    // A long stall catches up the last 5 minutes at most.
    assert_eq!(
        minutes("2026-12-05T02:00:00Z", "2026-12-05T05:00:00Z"),
        ["04:56", "04:57", "04:58", "04:59", "05:00"]
    );
}
