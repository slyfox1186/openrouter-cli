//! Status lines for a streamed call, and the blank lines that keep them apart from the answer.

use std::fmt::Write;
use std::time::{Duration, Instant};

use crate::http::TransferProgress;
use crate::sse::SseParser;
use crate::term::display_metadata;

const MILLIS_PER_SECOND: u128 = 1000;
const MILLIS_PER_TENTH: u128 = 100;
// Below this a tenth of a second is worth showing; above it whole seconds read better.
const TENTHS_SHOWN_BELOW_MILLIS: u128 = 10 * MILLIS_PER_SECOND;

fn seconds_text(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < TENTHS_SHOWN_BELOW_MILLIS {
        return format!(
            "{}.{}s",
            millis / MILLIS_PER_SECOND,
            millis % MILLIS_PER_SECOND / MILLIS_PER_TENTH
        );
    }
    format!("{}s", millis / MILLIS_PER_SECOND)
}

/// What a streamed call can truthfully report while the caller waits. The reporting methods
/// take the event's time and return the line to print, without the program prefix, or
/// nothing. Time is passed in so the schedule can be tested without waiting.
#[derive(Debug, Clone)]
pub struct StreamProgress {
    started: Instant,
    next_tick: Instant,
    last_text: Option<Instant>,
    last_event: Option<Instant>,
    events: usize,
    stream_announced: bool,
    reasoning_excluded: bool,
    provider_reported: bool,
    text_since_tick: bool,
}

impl StreamProgress {
    /// Heartbeats come every `EARLY_HEARTBEAT` until `EARLY_HEARTBEAT_WINDOW` has passed, then
    /// every `LATE_HEARTBEAT`, so a short wait is informative and a 25-minute call stays quiet.
    pub const EARLY_HEARTBEAT: Duration = Duration::from_secs(10);
    pub const EARLY_HEARTBEAT_WINDOW: Duration = Duration::from_secs(60);
    pub const LATE_HEARTBEAT: Duration = Duration::from_secs(30);

    /// `reasoning_excluded`: the request asked the model to reason and to keep that text out
    /// of the stream, which is the usual cause of a long silent start, so heartbeats before the
    /// answer say the reasoning is not shown.
    #[must_use]
    pub fn new(started: Instant, reasoning_excluded: bool) -> Self {
        Self {
            started,
            next_tick: started + Self::EARLY_HEARTBEAT,
            last_text: None,
            last_event: None,
            events: 0,
            stream_announced: false,
            reasoning_excluded,
            provider_reported: false,
            text_since_tick: false,
        }
    }

    /// The provider a chunk named. Reported once, and only before any answer text: a later
    /// line would land inside the answer on a terminal, and the cost line names the provider
    /// anyway.
    #[must_use]
    pub fn on_provider(&mut self, provider: &str) -> Option<String> {
        if self.provider_reported || self.last_text.is_some() || provider.is_empty() {
            return None;
        }
        self.provider_reported = true;
        Some(format!("provider reported: {}", display_metadata(provider)))
    }

    /// One accepted JSON object. Metadata and empty deltas advance only the event clock.
    #[must_use]
    pub fn on_data_event(&mut self, now: Instant, has_text: bool) -> Option<String> {
        self.events = self.events.saturating_add(1);
        self.last_event = Some(now);
        if !has_text {
            return None;
        }
        let first = self.last_text.is_none();
        self.last_text = Some(now);
        self.text_since_tick = true;
        first.then(|| {
            format!(
                "answer started after {}",
                seconds_text(now.saturating_duration_since(self.started))
            )
        })
    }

    /// The transfer reports final headers before it delivers any body bytes.
    #[must_use]
    pub fn on_tick(
        &mut self,
        now: Instant,
        transfer: TransferProgress,
        parser: &SseParser,
    ) -> Option<String> {
        if transfer.event_stream && !self.stream_announced {
            self.stream_announced = true;
            return Some(format!("HTTP {}, event stream opened", transfer.status));
        }
        if now < self.next_tick {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.started);
        self.next_tick = now
            + if elapsed < Self::EARLY_HEARTBEAT_WINDOW {
                Self::EARLY_HEARTBEAT
            } else {
                Self::LATE_HEARTBEAT
            };
        if std::mem::take(&mut self.text_since_tick) {
            return None;
        }
        let seconds = elapsed.as_secs();
        let status = transfer.status;
        let mut line = if status == 0 {
            format!("{seconds}s, waiting for response headers")
        } else if !transfer.event_stream {
            format!("{seconds}s, HTTP {status}, reading non-stream response")
        } else if transfer.received == 0 {
            format!("{seconds}s, HTTP {status}, no stream bytes yet")
        } else {
            self.stream_heartbeat(now, seconds, transfer.received, parser)
        };
        if let Some(last) = transfer.last_activity {
            let idle = now.saturating_duration_since(last).as_secs();
            let _ = write!(line, " | last activity {idle}s ago");
        }
        Some(line)
    }

    fn stream_heartbeat(
        &self,
        now: Instant,
        seconds: u64,
        bytes: usize,
        parser: &SseParser,
    ) -> String {
        let mut line = match self.last_text {
            Some(last) => {
                let pause = now.saturating_duration_since(last).as_secs();
                format!("{seconds}s, no new answer text for {pause}s")
            }
            None if self.reasoning_excluded => {
                format!("{seconds}s, no answer text yet (reasoning is not shown)")
            }
            None => format!("{seconds}s, no answer text yet"),
        };
        let plural = |n| if n == 1 { "" } else { "s" };
        let comments = parser.comments();
        let events = self.events;
        let _ = write!(
            line,
            " | {bytes} byte{} | {comments} comment{} | {events} data event{}",
            plural(bytes),
            plural(comments),
            plural(events)
        );
        if let Some(last) = self.last_event {
            let age = now.saturating_duration_since(last).as_secs();
            let _ = write!(line, " | last event {age}s ago");
        }
        if parser.has_pending_input() {
            line.push_str(" | incomplete SSE frame");
        }
        line
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Nothing,
    Status,
    Answer,
}

/// Blank lines that keep a call's status lines apart from its answer. The answer goes to
/// stdout and the status lines to stderr; when both reach the same terminal, pipe or file they
/// would otherwise run together. Each method returns what to write to stderr first, so stdout
/// and the saved answer stay exactly what the model wrote. With separate destinations every
/// result is empty.
#[derive(Debug, Clone)]
pub struct AnswerSpacing {
    shared: bool,
    mid_line: bool,
    last: Last,
}

impl AnswerSpacing {
    #[must_use]
    pub const fn new(shared_destination: bool) -> Self {
        Self {
            shared: shared_destination,
            mid_line: false,
            last: Last::Nothing,
        }
    }

    /// Call before writing a status line. After answer text this ends an unfinished line and
    /// leaves one blank line.
    #[must_use]
    pub fn before_status(&mut self) -> &'static str {
        let after_answer = self.last == Last::Answer;
        self.last = Last::Status;
        match (self.shared && after_answer, self.mid_line) {
            (false, _) => "",
            (true, true) => "\n\n",
            (true, false) => "\n",
        }
    }

    /// Call before writing non-empty answer text. After a status line this leaves one blank
    /// line.
    #[must_use]
    pub fn before_answer(&mut self, text: &str) -> &'static str {
        let after_status = self.last == Last::Status;
        self.last = Last::Answer;
        self.mid_line = !text.ends_with('\n');
        if self.shared && after_status {
            "\n"
        } else {
            ""
        }
    }

    /// The caller ended the answer's last line itself, as it does when the answer is complete.
    pub const fn line_completed(&mut self) {
        self.mid_line = false;
    }
}

#[cfg(test)]
mod tests;
