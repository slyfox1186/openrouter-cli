use super::*;

const KEEPALIVE: &str = ": OPENROUTER PROCESSING\n\n";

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

    fn stream(&self, progress: &mut StreamProgress) -> TransferProgress {
        let headers = TransferProgress {
            status: 200,
            event_stream: true,
            received: 0,
            last_activity: Some(self.at(2)),
        };
        assert_eq!(
            progress
                .on_tick(self.at(2), headers, &SseParser::default())
                .as_deref(),
            Some("HTTP 200, event stream opened")
        );
        headers
    }
}

#[test]
fn comments_alone_can_account_for_the_entire_wait_before_the_first_answer() {
    let clock = Clock::new();
    for (wait, comments, bytes, start) in [
        (600, 1423, 35575, 678),
        (901, 2141, 53525, 1120),
        (1111, 2642, 66050, 1120),
    ] {
        let mut progress = clock.started(true);
        let mut transfer = clock.stream(&mut progress);
        let mut parser = SseParser::default();
        let mut events = Vec::new();
        let body = KEEPALIVE.repeat(comments);
        parser.feed(body.as_bytes(), &mut events).unwrap();
        assert!(events.is_empty());
        assert_eq!(body.len(), bytes);
        transfer.received = body.len();
        transfer.last_activity = Some(clock.at(wait - 1));
        assert_eq!(
            progress.on_tick(clock.at(wait), transfer, &parser),
            Some(format!(
                "{wait}s, no answer text yet (reasoning is not shown) | {bytes} bytes | \
                {comments} comments | 0 data events | last activity 1s ago"
            ))
        );
        assert_eq!(
            progress.on_data_event(clock.at(start), true),
            Some(format!("answer started after {start}s"))
        );
    }
}

#[test]
fn headers_body_and_rejections_are_distinguishable_before_any_text() {
    let clock = Clock::new();
    let parser = SseParser::default();
    let mut progress = clock.started(false);
    let mut transfer = TransferProgress {
        last_activity: Some(clock.at(1)),
        ..TransferProgress::default()
    };
    assert_eq!(
        progress.on_tick(clock.at(10), transfer, &parser).as_deref(),
        Some("10s, waiting for response headers | last activity 9s ago")
    );
    transfer.status = 429;
    transfer.last_activity = Some(clock.at(19));
    assert_eq!(
        progress.on_tick(clock.at(20), transfer, &parser).as_deref(),
        Some("20s, HTTP 429, reading non-stream response | last activity 1s ago")
    );

    let mut progress = clock.started(false);
    let transfer = clock.stream(&mut progress);
    assert_eq!(
        progress.on_tick(clock.at(10), transfer, &parser).as_deref(),
        Some("10s, HTTP 200, no stream bytes yet | last activity 8s ago")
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
        late.on_data_event(clock.at(2), true).as_deref(),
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
        progress.on_data_event(clock.at(41), true).as_deref(),
        Some("answer started after 41s")
    );
    assert_eq!(progress.on_data_event(clock.at(42), true), None);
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
            progress
                .on_data_event(clock.at_millis(millis), true)
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn heartbeats_come_every_10_seconds_for_a_minute_and_every_30_after() {
    let clock = Clock::new();
    let mut progress = clock.started(false);
    let parser = SseParser::default();
    let mut tick = |now| progress.on_tick(now, TransferProgress::default(), &parser);
    assert_eq!(tick(clock.at_millis(9_999)), None);
    assert_eq!(
        tick(clock.at(10)).as_deref(),
        Some("10s, waiting for response headers")
    );
    assert_eq!(tick(clock.at(10)), None);
    assert_eq!(tick(clock.at(19)), None);
    for second in [20, 30, 40, 50, 60] {
        assert!(tick(clock.at(second)).is_some(), "{second}");
    }
    assert_eq!(tick(clock.at(70)), None);
    assert_eq!(tick(clock.at(89)), None);
    assert_eq!(
        tick(clock.at(90)).as_deref(),
        Some("90s, waiting for response headers")
    );
    assert_eq!(tick(clock.at(119)), None);
    assert!(tick(clock.at(120)).is_some());
}

#[test]
fn activity_data_events_and_answer_text_have_independent_clocks() {
    let clock = Clock::new();
    let mut progress = clock.started(false);
    let mut transfer = clock.stream(&mut progress);
    let mut parser = SseParser::default();
    let mut events = Vec::new();
    let body = b"data: {}\n\n: ping\n\ndat";
    parser.feed(body, &mut events).unwrap();
    transfer.received = body.len();
    transfer.last_activity = Some(clock.at(9));
    assert_eq!(progress.on_data_event(clock.at(4), false), None);
    assert_eq!(
        progress.on_tick(clock.at(10), transfer, &parser).as_deref(),
        Some(
            "10s, no answer text yet | 21 bytes | 1 comment | 1 data event | last event 6s ago | incomplete SSE frame | last activity 1s ago"
        )
    );

    // Text that keeps arriving is its own progress, so the heartbeat stays out of the answer.
    parser.feed(b"a: {}\n\n", &mut events).unwrap();
    assert!(progress.on_data_event(clock.at(15), true).is_some());
    assert_eq!(progress.on_tick(clock.at(20), transfer, &parser), None);
    assert_eq!(progress.on_data_event(clock.at(29), true), None);
    assert_eq!(progress.on_tick(clock.at(30), transfer, &parser), None);
    assert_eq!(progress.on_data_event(clock.at(33), false), None);
    transfer.received = 240;
    transfer.last_activity = Some(clock.at(38));
    assert_eq!(
        progress.on_tick(clock.at(40), transfer, &parser).as_deref(),
        Some(
            "40s, no new answer text for 11s | 240 bytes | 1 comment | 4 data events | last event 7s ago | last activity 2s ago"
        )
    );
    assert_eq!(
        progress.on_tick(clock.at(50), transfer, &parser).as_deref(),
        Some(
            "50s, no new answer text for 21s | 240 bytes | 1 comment | 4 data events | last event 17s ago | last activity 12s ago"
        )
    );
    assert_eq!(progress.on_data_event(clock.at(55), true), None);
    assert_eq!(progress.on_tick(clock.at(60), transfer, &parser), None);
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
