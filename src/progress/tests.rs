use super::*;

const KEEPALIVE_BYTES: usize = 26;

// Every time in a test is an offset from one fixed origin, so nothing depends on the clock.
struct Clock {
    origin: Instant,
}

impl Clock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }

    fn at_millis(&self, millis: u64) -> Instant {
        self.origin + Duration::from_millis(millis)
    }

    fn at(&self, seconds: u64) -> Instant {
        self.origin + Duration::from_secs(seconds)
    }

    fn started(&self, reasoning_excluded: bool) -> StreamProgress {
        StreamProgress::new(self.origin, reasoning_excluded)
    }
}

#[test]
fn the_heartbeat_before_any_answer_text_names_hidden_reasoning_only_when_it_applies() {
    let clock = Clock::new();
    let mut reasoning = clock.started(true);
    reasoning.on_bytes(KEEPALIVE_BYTES);
    assert_eq!(
        reasoning.on_tick(clock.at(10)).as_deref(),
        Some("10s, no answer text yet (reasoning is not shown), 26 bytes received")
    );

    let mut plain = clock.started(false);
    plain.on_bytes(KEEPALIVE_BYTES);
    assert_eq!(
        plain.on_tick(clock.at(10)).as_deref(),
        Some("10s, no answer text yet, 26 bytes received")
    );
}

#[test]
fn the_provider_is_reported_once_and_only_before_answer_text() {
    let clock = Clock::new();
    let mut early = clock.started(false);
    assert_eq!(early.on_provider(""), None);
    assert_eq!(
        early.on_provider("MockProvider").as_deref(),
        Some("provider reported: MockProvider")
    );
    assert_eq!(early.on_provider("MockProvider"), None);

    let mut late = clock.started(false);
    assert_eq!(
        late.on_answer_text(clock.at(2)).as_deref(),
        Some("answer started after 2.0s")
    );
    assert_eq!(late.on_provider("MockProvider"), None);

    let mut hostile = clock.started(false);
    assert_eq!(
        hostile.on_provider("Mock\u{1b}[31m\nProvider").as_deref(),
        Some("provider reported: Mock [31m Provider")
    );
}

#[test]
fn the_start_of_the_answer_is_reported_once() {
    let clock = Clock::new();
    let mut progress = clock.started(false);
    assert_eq!(
        progress.on_answer_text(clock.at(41)).as_deref(),
        Some("answer started after 41s")
    );
    assert_eq!(progress.on_answer_text(clock.at(42)), None);
}

#[test]
fn the_answer_start_shows_tenths_below_ten_seconds() {
    let clock = Clock::new();
    for (millis, expected) in [
        (0, "answer started after 0.0s"),
        (1_234, "answer started after 1.2s"),
        (9_999, "answer started after 9.9s"),
        (10_000, "answer started after 10s"),
        (10_999, "answer started after 10s"),
    ] {
        let mut progress = clock.started(false);
        assert_eq!(
            progress.on_answer_text(clock.at_millis(millis)).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn heartbeats_come_every_10_seconds_for_a_minute_and_every_30_after() {
    let clock = Clock::new();
    let mut progress = clock.started(false);
    assert_eq!(progress.on_tick(clock.at_millis(9_999)), None);
    assert_eq!(
        progress.on_tick(clock.at(10)).as_deref(),
        Some("10s, waiting for the response stream")
    );
    assert_eq!(progress.on_tick(clock.at(10)), None);
    assert_eq!(progress.on_tick(clock.at(19)), None);
    for second in [20, 30, 40, 50, 60] {
        assert!(progress.on_tick(clock.at(second)).is_some(), "{second}");
    }
    assert_eq!(progress.on_tick(clock.at(70)), None);
    assert_eq!(progress.on_tick(clock.at(89)), None);
    assert_eq!(
        progress.on_tick(clock.at(90)).as_deref(),
        Some("90s, waiting for the response stream")
    );
    assert_eq!(progress.on_tick(clock.at(119)), None);
    assert!(progress.on_tick(clock.at(120)).is_some());
}

#[test]
fn a_heartbeat_says_how_far_the_call_has_got() {
    let clock = Clock::new();
    let mut progress = clock.started(true);
    progress.on_bytes(KEEPALIVE_BYTES);
    progress.on_bytes(KEEPALIVE_BYTES);
    assert_eq!(
        progress.on_tick(clock.at(10)).as_deref(),
        Some("10s, no answer text yet (reasoning is not shown), 52 bytes received")
    );

    // Text that keeps arriving is its own progress, so the heartbeat stays out of the answer.
    assert!(progress.on_answer_text(clock.at(15)).is_some());
    assert_eq!(progress.on_tick(clock.at(20)), None);
    assert_eq!(progress.on_answer_text(clock.at(29)), None);
    assert_eq!(progress.on_tick(clock.at(30)), None);

    assert_eq!(
        progress.on_tick(clock.at(40)).as_deref(),
        Some("40s, no new answer text for 11s")
    );
    assert_eq!(
        progress.on_tick(clock.at(50)).as_deref(),
        Some("50s, no new answer text for 21s")
    );
    assert_eq!(progress.on_answer_text(clock.at(55)), None);
    assert_eq!(progress.on_tick(clock.at(60)), None);
}

#[test]
fn a_shared_destination_gets_one_blank_line_on_each_side_of_the_answer() {
    let mut spacing = AnswerSpacing::new(true);
    assert_eq!(spacing.before_status(), "");
    assert_eq!(spacing.before_status(), "");
    assert_eq!(spacing.before_answer("Hello"), "\n");
    assert_eq!(spacing.before_answer(" world"), "");
    spacing.line_completed();
    assert_eq!(spacing.before_status(), "\n");
    assert_eq!(spacing.before_status(), "");
}

#[test]
fn a_status_line_inside_the_answer_ends_an_unfinished_line_and_is_set_apart() {
    let mut spacing = AnswerSpacing::new(true);
    assert_eq!(spacing.before_status(), "");
    assert_eq!(spacing.before_answer("First half"), "\n");
    assert_eq!(spacing.before_status(), "\n\n");
    assert_eq!(spacing.before_answer(" and a full line\n"), "\n");
    assert_eq!(spacing.before_status(), "\n");
}

#[test]
fn a_call_with_no_answer_text_gets_no_blank_lines() {
    let mut spacing = AnswerSpacing::new(true);
    assert_eq!(spacing.before_status(), "");
    spacing.line_completed();
    assert_eq!(spacing.before_status(), "");
}

#[test]
fn separate_destinations_get_no_blank_lines() {
    let mut spacing = AnswerSpacing::new(false);
    assert_eq!(spacing.before_status(), "");
    assert_eq!(spacing.before_answer("Hello"), "");
    assert_eq!(spacing.before_status(), "");
    assert_eq!(spacing.before_answer(" world\n"), "");
    spacing.line_completed();
    assert_eq!(spacing.before_status(), "");
}
