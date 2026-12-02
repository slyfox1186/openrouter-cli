//! Status lines for a streamed call, and the blank lines that keep them apart from the answer.

use std::time::{Duration, Instant};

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
/// nothing; time is passed in so the schedule can be tested without waiting. `on_bytes` only
/// counts bytes for the heartbeat.
#[derive(Debug, Clone)]
pub struct StreamProgress {
    started: Instant,
    next_tick: Instant,
    last_text: Option<Instant>,
    received: usize,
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
            received: 0,
            reasoning_excluded,
            provider_reported: false,
            text_since_tick: false,
        }
    }

    /// Bytes of the event stream, keep-alive comments included, counted for the heartbeat. The
    /// first arrival is not announced: a fast answer follows it at once, and the heartbeat
    /// reports a slow one.
    pub const fn on_bytes(&mut self, count: usize) {
        self.received = self.received.saturating_add(count);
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

    /// Call before writing non-empty answer text. Reports the first one.
    #[must_use]
    pub fn on_answer_text(&mut self, now: Instant) -> Option<String> {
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

    /// Call as often as convenient. Reports a heartbeat when one is due; none while answer text
    /// has arrived since the previous heartbeat, because the text itself is the progress.
    #[must_use]
    pub fn on_tick(&mut self, now: Instant) -> Option<String> {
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
        let text_arrived = std::mem::take(&mut self.text_since_tick);
        let seconds = elapsed.as_secs();
        if self.received == 0 {
            return Some(format!("{seconds}s, waiting for the response stream"));
        }
        let Some(last_text) = self.last_text else {
            let hidden = if self.reasoning_excluded {
                " (reasoning is not shown)"
            } else {
                ""
            };
            return Some(format!(
                "{seconds}s, no answer text yet{hidden}, {} bytes received",
                self.received
            ));
        };
        if text_arrived {
            return None;
        }
        Some(format!(
            "{seconds}s, no new answer text for {}s",
            now.saturating_duration_since(last_text).as_secs()
        ))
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
