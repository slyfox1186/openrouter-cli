//! One question to one model: build the request, stream the answer to stdout and to its
//! answer file, judge how the call ended and record what it cost.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::account::provider_reason;
use crate::auth::percent_encode;
use crate::cli::AskArgs;
use crate::config::Config;
use crate::context::{FileSnapshot, expand_file_arguments, pack_files, read_snapshot};
use crate::costlog::{
    CostLog, GenerationInfo, GenerationStats, PendingInfo, ResultInfo, format_cost_line,
    generation_record, new_call_id, parse_generation, pending_record, resolved_record,
    result_record,
};
use crate::error::{Error, Exit, Result, fail};
use crate::fsutil::{
    LockDeadline, close_checked, create_exclusive, ensure_private_dir, read_input, sync_file,
};
use crate::http::{
    Auth, GetOptions, Http, StreamHandler, StreamResult, TransferProgress, http_success,
};
use crate::lookup::{Choice, catalog_for, resolve_choice};
use crate::models::{ModelInfo, check_provider_tag};
use crate::progress::{AnswerSpacing, StreamProgress};
use crate::registry::load_providers;
use crate::request::{
    BuiltRequest, RequestInput, Role, build_request, length_stop_reason, system_prompt,
};
use crate::session::{Session, SessionData};
use crate::signals::interrupt_requested;
use crate::sse::{ChatStream, SseParser, StreamOutcome, parse_error_body, stream_complete};
use crate::term::{
    Stream, diagnostic, display_metadata, output_streams_share_destination, paint, report,
    sanitize_for_display, stream_color, write_stderr, write_stdout,
};
use crate::time::utc_now_iso;
use crate::types::{Message, Privacy, valid_generation_id};

const GENERATION_LOOKUP_WINDOW: Duration = Duration::from_secs(30);
const MAX_DISPLAY_CHARS: usize = 400;
const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_NOT_FOUND: u16 = 404;
const HTTP_UNAVAILABLE: u16 = 503;
/// SGR faint: progress recedes on a color terminal so the answer stands out from it.
const SGR_PROGRESS: &str = "2";

/// Where the providers of a question came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderSource {
    Unset,
    Any,
    Model,
    Option,
    Saved,
    Preflight,
}

/// A question ready to send. Building one only reads and checks: nothing is sent or saved.
#[derive(Debug)]
pub struct Prepared {
    pub model: ModelInfo,
    session: Option<Session>,
    /// True when the session already held this conversation before the question.
    resumed: bool,
    user_turn: Message,
    request: BuiltRequest,
    /// Sent as `provider.only`.
    providers: Vec<String>,
    provider_source: ProviderSource,
}

fn system_text(args: &AskArgs, config: &Config) -> Result<String> {
    let text = system_prompt(if args.is_review() {
        Role::Review
    } else {
        Role::Plain
    });
    if args.system.is_empty() {
        return Ok(text);
    }
    let extra = match args.system.strip_prefix('@') {
        Some(path) => {
            let limit = config.max_file_bytes.min(config.max_input_bytes);
            let snapshot = read_snapshot(Path::new(path), limit)?;
            String::from_utf8_lossy(&snapshot.content).into_owned()
        }
        None => args.system.clone(),
    };
    Ok(if text.is_empty() {
        extra
    } else {
        format!("{text}\n\n{extra}")
    })
}

fn read_files(args: &AskArgs, per_file: usize, total: usize) -> Result<Vec<FileSnapshot>> {
    let mut files = Vec::new();
    let mut remaining = total;
    for path in expand_file_arguments(&args.files)? {
        let snapshot = read_snapshot(&path, per_file.min(remaining))
            .map_err(|error| Error::new(error.code, display_metadata(&error.message)))?;
        remaining -= snapshot.content.len();
        files.push(snapshot);
    }
    Ok(files)
}

fn session_model(
    config: &Config,
    http: &Http<'_>,
    args: &AskArgs,
    data: &SessionData,
) -> Result<Choice> {
    let catalog = catalog_for(config, http, false)?;
    let Some(found) = catalog
        .models
        .iter()
        .find(|model| model.id == data.model_id)
    else {
        return fail(
            Exit::Model,
            format!(
                "session model {} is no longer in the catalog; start a new session",
                data.model_id
            ),
        );
    };
    let mut tag = None;
    if !args.model.is_empty() {
        let requested = resolve_choice(config, &catalog, &args.model)?;
        if requested.model.id != data.model_id {
            return fail(
                Exit::Usage,
                format!(
                    "session {} keeps model {}; drop -m or use a new session name",
                    args.session, data.model_id
                ),
            );
        }
        tag = requested.tag;
    }
    Ok(Choice {
        model: found.clone(),
        tag,
    })
}

struct Conversation {
    choice: Choice,
    session: Option<Session>,
    resumed: bool,
    system: String,
    history: Vec<Message>,
}

fn prepare_conversation(args: &AskArgs, config: &Config, http: &Http<'_>) -> Result<Conversation> {
    let mut session = match args.session.as_str() {
        "" => None,
        name => Some(Session::open(&config.state_dir, name)?),
    };
    if let Some(existing) = session.as_ref().filter(|session| session.exists()) {
        if !args.system.is_empty() || args.role_given {
            return fail(
                Exit::Usage,
                "a session keeps the system text it was created with; drop -s and --role or use \
                 a new session name",
            );
        }
        let choice = session_model(config, http, args, existing.data())?;
        let system = existing.data().system_prompt.clone();
        let history = existing.data().history.clone();
        return Ok(Conversation {
            choice,
            session,
            resumed: true,
            system,
            history,
        });
    }
    if args.model.is_empty() {
        return fail(
            Exit::Usage,
            "choose a model with -m (alias, id or plain name)",
        );
    }
    let catalog = catalog_for(config, http, false)?;
    let choice = resolve_choice(config, &catalog, &args.model)?;
    let system = system_text(args, config)?;
    if let Some(session) = &mut session {
        session.create(&choice.model.id, &system)?;
    }
    Ok(Conversation {
        choice,
        session,
        resumed: false,
        system,
        history: Vec::new(),
    })
}

/// The query as given, or standard input for "-", read within what is left of the input
/// budget.
fn query_bytes(args: &AskArgs, remaining: usize) -> Result<Vec<u8>> {
    if args.query != "-" {
        return Ok(args.query.clone().into_bytes());
    }
    read_input(remaining, false).map_err(|error| {
        let code = if error.code == Exit::Usage {
            Exit::Refused
        } else {
            error.code
        };
        Error::new(code, error.message)
    })
}

fn check_turn_size(turn: &[u8], remaining: usize) -> Result<()> {
    if turn.is_empty() {
        return fail(Exit::Usage, "the query is empty");
    }
    if turn.len() > remaining {
        return fail(
            Exit::Refused,
            "request text exceeds OPENROUTER_CLI_MAX_INPUT_BYTES",
        );
    }
    Ok(())
}

/// The user's turn as sent: the query, then the attached files. Bytes that are not UTF-8 are
/// kept here and replaced only when the request is built, so the size limits count what was
/// read.
pub fn user_turn_bytes(args: &AskArgs, config: &Config, remaining: usize) -> Result<Vec<u8>> {
    let mut turn = query_bytes(args, remaining)?;
    check_turn_size(&turn, remaining)?;
    if args.files.is_empty() {
        return Ok(turn);
    }
    let remaining = remaining - turn.len();
    let files = read_files(args, config.max_file_bytes, remaining)?;
    const SEPARATOR: &[u8] = b"\n\n";
    if remaining < SEPARATOR.len() {
        return fail(
            Exit::Refused,
            "request formatting exceeds OPENROUTER_CLI_MAX_INPUT_BYTES",
        );
    }
    let packed = pack_files(&files, remaining - SEPARATOR.len())?;
    if !packed.is_empty() {
        turn.extend_from_slice(SEPARATOR);
        turn.extend_from_slice(&packed);
    }
    Ok(turn)
}

/// A group member refuses to send when -m no longer resolves to the model the group checked.
fn check_expected_model(model: &ModelInfo, args: &AskArgs) -> Result<()> {
    if !args.expect_model_id.is_empty() && model.id != args.expect_model_id {
        return fail(
            Exit::Model,
            format!(
                "-m now resolves to {}, not {}; the catalog changed since the group checked its \
                 members, so nothing was sent",
                model.id, args.expect_model_id
            ),
        );
    }
    Ok(())
}

/// Provider precedence: --any-provider, then an explicit -m tag or -p list, then the provider
/// saved for this model. providers.json is read only in the last case, so a broken file never
/// blocks a question that names its own provider.
fn choose_providers(
    choice: &Choice,
    args: &AskArgs,
    config: &Config,
) -> Result<(Vec<String>, ProviderSource)> {
    if args.any_provider {
        if !args.providers.is_empty() || choice.tag.is_some() {
            return fail(
                Exit::Usage,
                "--any-provider ignores a saved provider; it cannot be combined with -p or -m \
                 MODEL:TAG",
            );
        }
        return Ok((Vec::new(), ProviderSource::Any));
    }
    if let Some(tag) = &choice.tag {
        if !args.providers.is_empty() {
            return fail(
                Exit::Usage,
                "-m MODEL:TAG and -p cannot be combined; repeat -p for several providers",
            );
        }
        return Ok((vec![tag.clone()], ProviderSource::Model));
    }
    if !args.providers.is_empty() {
        for tag in &args.providers {
            check_provider_tag(tag)?;
        }
        return Ok((args.providers.clone(), ProviderSource::Option));
    }
    Ok(
        match load_providers(&config.state_dir)?.remove(&choice.model.id) {
            Some(saved) => (saved.tags, ProviderSource::Saved),
            None => (Vec::new(), ProviderSource::Unset),
        },
    )
}

pub(crate) fn selected_privacy(value: &str, config: &Config) -> Privacy {
    match value {
        "" => config.privacy,
        "no-training" => Privacy::NoTraining,
        _ => Privacy::Zdr,
    }
}

/// Reads, checks and builds one question. `frozen_turn` is a user turn that was already read
/// and packed (a group asks every member with the same bytes); without it the query and the
/// files are read here.
pub fn prepare(
    args: &AskArgs,
    config: &Config,
    http: &Http<'_>,
    frozen_turn: Option<&[u8]>,
) -> Result<Prepared> {
    let Conversation {
        choice,
        session,
        resumed,
        system,
        history,
    } = prepare_conversation(args, config, http)?;
    check_expected_model(&choice.model, args)?;
    let (providers, provider_source) = choose_providers(&choice, args, config)?;

    let mut remaining = config.max_input_bytes;
    let mut consume = |bytes: usize| {
        let fits = bytes <= remaining;
        if fits {
            remaining -= bytes;
        }
        fits
    };
    if !consume(system.len()) {
        return fail(
            Exit::Refused,
            "request text exceeds OPENROUTER_CLI_MAX_INPUT_BYTES",
        );
    }
    if !history.iter().all(|message| consume(message.content.len())) {
        return fail(
            Exit::Refused,
            "session history exceeds OPENROUTER_CLI_MAX_INPUT_BYTES",
        );
    }
    let turn = match frozen_turn {
        Some(turn) => {
            check_turn_size(turn, remaining)?;
            String::from_utf8_lossy(turn).into_owned()
        }
        None => String::from_utf8_lossy(&user_turn_bytes(args, config, remaining)?).into_owned(),
    };
    let user_turn = Message {
        role: "user".to_owned(),
        content: turn,
    };

    let mut messages = Vec::with_capacity(history.len() + 2);
    if !system.is_empty() {
        messages.push(Message {
            role: "system".to_owned(),
            content: system,
        });
    }
    messages.extend(history);
    messages.push(user_turn.clone());
    let request = build_request(&RequestInput {
        model: Some(&choice.model),
        messages,
        effort: if args.effort.is_empty() {
            config.default_effort.clone()
        } else {
            args.effort.clone()
        },
        hide_reasoning: args.hide_reasoning,
        max_output_tokens: if args.max_output_tokens > 0 {
            args.max_output_tokens
        } else {
            config.max_output_tokens
        },
        privacy: selected_privacy(&args.privacy, config),
        quantization: &args.quantization,
        service_tier: &args.service_tier,
        providers: providers.clone(),
        session_id: session
            .as_ref()
            .map(|session| session.data().session_uuid.clone()),
    })?;
    Ok(Prepared {
        model: choice.model,
        session,
        resumed,
        user_turn,
        request,
        providers,
        provider_source,
    })
}

/// Owns the exclusively created answer file; a stdout failure never prevents saving the
/// answer.
struct AnswerSink {
    file: Option<File>,
    file_ok: bool,
    stdout_ok: bool,
    ends_with_newline: bool,
    wrote_any: bool,
}

impl AnswerSink {
    const fn new(file: File) -> Self {
        Self {
            file: Some(file),
            file_ok: true,
            stdout_ok: true,
            ends_with_newline: true,
            wrote_any: false,
        }
    }

    fn write(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(file) = self.file.as_mut().filter(|_| self.file_ok) {
            self.file_ok = file.write_all(text.as_bytes()).is_ok();
        }
        self.stdout_ok = self.stdout_ok && write_stdout(text);
        self.wrote_any = true;
        self.ends_with_newline = text.ends_with('\n');
    }

    fn finish(&mut self, path: &Path) {
        let Some(file) = self.file.take() else {
            return;
        };
        if self.file_ok && sync_file(&file, path).is_err() {
            self.file_ok = false;
        }
        if self.stdout_ok && self.wrote_any && !self.ends_with_newline {
            self.stdout_ok = write_stdout("\n");
        }
        if close_checked(file, path).is_err() {
            self.file_ok = false;
        }
    }
}

fn privacy_name(body: &Value) -> &'static str {
    if body
        .get("provider")
        .is_some_and(|provider| provider.get("zdr").is_some())
    {
        "zdr"
    } else {
        "no-training"
    }
}

#[derive(Debug, Default)]
struct StreamRun {
    transfer: StreamResult,
    outcome: StreamOutcome,
    parse_error: Option<Error>,
    /// From X-Generation-Id or the first chunk, whichever arrived first.
    generation_id: Option<String>,
    /// The id reached the cost log; when false, the record is retried once after the stream
    /// so `spend --resolve` can still recover the charge later.
    generation_saved: bool,
    latency_ms: i64,
}

impl StreamRun {
    /// The response arrived as an event stream (2xx), as opposed to a rejection body.
    const fn streamed(&self) -> bool {
        self.transfer.event_stream && http_success(self.transfer.status)
    }

    /// True when the answer stream finished, so a missing cost is worth looking up. A timeout
    /// or interrupt may leave a generation running, and a rejection body never qualifies: its
    /// generation id stays logged for `spend --resolve`.
    fn ended(&self) -> bool {
        if self.transfer.interrupted {
            return false;
        }
        self.outcome.done
            || (self.transfer.event_stream
                && !self.transfer.idle_timeout
                && !self.transfer.total_timeout
                && self.transfer.transport_error.is_empty()
                && self.parse_error.is_none())
    }
}

/// The stderr side of one call while its answer streams to stdout.
struct StatusLines {
    spacing: AnswerSpacing,
    color: bool,
    reasoning_ends_with_newline: Option<bool>,
}

impl StatusLines {
    fn reasoning(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.reasoning_ends_with_newline.is_none() {
            self.progress("reasoning:");
        }
        let text = sanitize_for_display(text, text.len());
        self.reasoning_ends_with_newline = Some(text.ends_with('\n'));
        write_stderr(&text);
    }

    fn finish_reasoning(&mut self) {
        if self.reasoning_ends_with_newline.take() == Some(false) {
            write_stderr("\n");
        }
    }

    /// Call before any stderr line that is not written through `progress`.
    fn separate(&mut self) {
        self.finish_reasoning();
        write_stderr(self.spacing.before_status());
    }

    /// One "openrouter-cli: <line>" progress line.
    fn progress(&mut self, line: &str) {
        self.separate();
        let text = display_metadata(&format!("openrouter-cli: {line}"));
        write_stderr(&format!("{}\n", paint(SGR_PROGRESS, &text, self.color)));
    }

    fn announce(&mut self, line: Option<String>) {
        if let Some(line) = line {
            self.progress(&line);
        }
    }

    /// Call once the answer's last line has been ended on stdout; what follows is status only.
    fn answer_finished(&mut self) {
        self.spacing.line_completed();
        self.separate();
    }
}

/// What one streamed call needs while its transfer runs.
struct Streaming<'a> {
    run: StreamRun,
    parser: SseParser,
    chat: ChatStream,
    progress: StreamProgress,
    status: &'a mut StatusLines,
    sink: &'a mut AnswerSink,
    cost_log: &'a CostLog,
    call_id: &'a str,
    show_reasoning: bool,
}

impl Streaming<'_> {
    fn log_generation(&mut self, generation_id: &str) {
        if self.run.generation_id.is_some() || !valid_generation_id(generation_id) {
            return;
        }
        self.run.generation_id = Some(generation_id.to_owned());
        // One attempt only: waiting for the lock here would stall the transfer, and the record
        // is retried after the stream and reported if that fails too.
        let record = generation_record(&GenerationInfo {
            call_id: self.call_id,
            generation_id,
        });
        self.run.generation_saved = self.cost_log.try_append(&record).is_ok();
    }

    /// Notices that belong before a chunk's text reaches the terminal: the provider, when the
    /// stream names it ahead of the answer, and the start of the answer.
    fn announce_chunk(&mut self, text: &str, reasoning: &str) {
        let now = Instant::now();
        if let Some(provider) = &self.chat.outcome().provider {
            self.status.announce(self.progress.on_provider(provider));
        }
        let has_text = !text.is_empty();
        let notice = self.progress.on_data_event(now, has_text);
        self.status.reasoning(reasoning);
        if has_text {
            self.status.finish_reasoning();
            self.status.announce(notice);
            write_stderr(self.status.spacing.before_answer(text));
        }
    }
}

impl StreamHandler for Streaming<'_> {
    fn on_generation_id(&mut self, id: &str) {
        self.log_generation(id);
    }

    fn on_body_bytes(&mut self, bytes: &[u8]) {
        if self.run.parse_error.is_some() || self.chat.outcome().done {
            return;
        }
        let mut payloads = Vec::new();
        let framed = self.parser.feed(bytes, &mut payloads);
        for payload in &payloads {
            if payload.is_empty() {
                continue;
            }
            let (text, reasoning) = match self
                .chat
                .on_data_with_reasoning(payload, self.show_reasoning)
            {
                Ok(delta) => delta,
                Err(error) => {
                    self.run.parse_error = Some(error);
                    return;
                }
            };
            if self.chat.outcome().done {
                break;
            }
            self.announce_chunk(&text, &reasoning);
            self.sink.write(&text);
            if let Some(id) = self.chat.outcome().generation_id.clone() {
                self.log_generation(&id);
            }
        }
        // A framing error after [DONE] belongs to bytes past the end of the answer.
        if let Err(error) = framed
            && !self.chat.outcome().done
        {
            self.run.parse_error = Some(error);
        }
    }

    /// Ending the transfer at [DONE] keeps a server that holds the connection open from making
    /// a finished answer wait for the idle timeout.
    fn should_continue(&mut self) -> bool {
        self.run.parse_error.is_none() && !self.chat.outcome().done
    }

    fn on_progress(&mut self, now: Instant, transfer: TransferProgress) {
        self.status
            .announce(self.progress.on_tick(now, transfer, &self.parser));
    }
}

fn run_stream(
    http: &Http<'_>,
    prepared: &Prepared,
    sink: &mut AnswerSink,
    cost_log: &CostLog,
    call_id: &str,
    status: &mut StatusLines,
) -> StreamRun {
    let started = Instant::now();
    // An effort of "none" asks the model not to reason, so there is no hidden text to mention.
    let reasoning_excluded = !prepared.request.show_reasoning
        && prepared.model.has_reasoning
        && prepared.request.effort_sent.as_deref() != Some("none");
    let mut streaming = Streaming {
        run: StreamRun::default(),
        parser: SseParser::default(),
        chat: ChatStream::default(),
        progress: StreamProgress::new(started, reasoning_excluded),
        status,
        sink,
        cost_log,
        call_id,
        show_reasoning: prepared.request.show_reasoning,
    };
    let body = prepared.request.body.to_string().into_bytes();
    let transfer = http.post_stream("/chat/completions", body, &mut streaming);
    let Streaming { mut run, chat, .. } = streaming;
    run.latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    if transfer.event_stream {
        run.outcome = chat.outcome().clone();
    } else {
        parse_error_body(&transfer.error_body, &mut run.outcome);
    }
    run.transfer = transfer;
    run
}

struct Verdict {
    outcome: &'static str,
    exit: Exit,
    message: String,
}

impl Verdict {
    const fn complete() -> Self {
        Self {
            outcome: "complete",
            exit: Exit::Ok,
            message: String::new(),
        }
    }

    const fn error(message: String) -> Self {
        Self {
            outcome: "error",
            exit: Exit::Api,
            message,
        }
    }

    const fn incomplete(message: String) -> Self {
        Self {
            outcome: "incomplete",
            exit: Exit::Incomplete,
            message,
        }
    }
}

fn incomplete_reason(outcome: &StreamOutcome, max_tokens: i64, model_limit: Option<i64>) -> String {
    match outcome.finish_reason.as_deref() {
        Some("length") => return length_stop_reason(max_tokens, model_limit, &outcome.usage),
        Some("content_filter") => {
            return "the provider's content filter stopped the answer".to_owned();
        }
        _ => {}
    }
    if outcome.text.is_empty() {
        "the model returned no answer text"
    } else if outcome.done {
        "the provider stopped the answer with an unsupported finish reason"
    } else {
        "the stream ended before the model finished"
    }
    .to_owned()
}

/// OpenRouter's own error, with the advice that fits it. A rejection before the stream is
/// judged by its HTTP status; an error inside a 2xx stream by the error code it carries.
fn api_error_text(run: &StreamRun) -> String {
    let outcome = &run.outcome;
    let in_stream = run.streamed();
    let mut details = Vec::new();
    if !in_stream {
        details.push(format!("HTTP {}", run.transfer.status));
    }
    if let Some(code) = &outcome.error_code {
        details.push(format!("code {code}"));
    }
    if let Some(kind) = &outcome.error_type {
        details.push(kind.clone());
    }
    if details.is_empty() {
        details.push("no details".to_owned());
    }
    let mut text = format!("OpenRouter error ({})", details.join(", "));
    if let Some(message) = &outcome.error_message {
        text.push_str(": ");
        text.push_str(&sanitize_for_display(
            &display_metadata(message),
            MAX_DISPLAY_CHARS,
        ));
    }
    let route_code = if in_stream {
        outcome.error_code.clone().unwrap_or_default()
    } else {
        run.transfer.status.to_string()
    };
    if !in_stream && run.transfer.status == HTTP_UNAUTHORIZED {
        // A retry here is another billed question, so the free status check confirms first.
        text.push_str(
            "; the API key was rejected. If the free `openrouter-cli status` also says key \
             rejected, run `openrouter-cli login --replace`, or correct OPENROUTER_API_KEY if \
             you use it",
        );
    } else if route_code == HTTP_NOT_FOUND.to_string() || route_code == HTTP_UNAVAILABLE.to_string()
    {
        text.push_str(
            "; check the provider tags with `openrouter-cli show MODEL` (a saved one is cleared \
             with `unpin MODEL` or skipped with --any-provider), and under --privacy zdr try \
             --privacy no-training",
        );
    }
    text
}

/// Why the transfer itself stopped, or empty when it ended normally.
fn transfer_failure(run: &StreamRun) -> String {
    if run.transfer.idle_timeout {
        "no data sent or received within the idle timeout (OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS)"
            .to_owned()
    } else if run.transfer.total_timeout {
        "the call exceeded OPENROUTER_CLI_TOTAL_TIMEOUT_SECONDS".to_owned()
    } else if run.transfer.transport_error.is_empty() {
        String::new()
    } else {
        format!("network error: {}", run.transfer.transport_error)
    }
}

/// Order matters: a finished answer outranks whatever happened to the connection after
/// [DONE], and OpenRouter's own reason outranks a disconnect that followed it.
fn judge(run: &StreamRun, max_tokens: i64, model_limit: Option<i64>) -> Verdict {
    let outcome = &run.outcome;
    if run.transfer.interrupted {
        return Verdict {
            outcome: "interrupted",
            exit: Exit::Interrupted,
            message: "interrupted; the partial answer was kept".to_owned(),
        };
    }
    if run.streamed() && outcome.done {
        if stream_complete(outcome) {
            return Verdict::complete();
        }
        if outcome.error_message.is_some() {
            return Verdict::error(api_error_text(run));
        }
        return Verdict::incomplete(incomplete_reason(outcome, max_tokens, model_limit));
    }
    if outcome.error_message.is_some() {
        return Verdict::error(api_error_text(run));
    }
    let failure = transfer_failure(run);
    // The final status arrived, so the rejection is known even when its body never did.
    if !run.streamed() && run.transfer.status != 0 {
        let mut text = api_error_text(run);
        if !failure.is_empty() {
            text.push_str("; the response body did not arrive: ");
            text.push_str(&failure);
        }
        return Verdict::error(text);
    }
    if let Some(error) = &run.parse_error {
        return Verdict::error(error.message.clone());
    }
    if !failure.is_empty() {
        return Verdict::error(failure);
    }
    if !stream_complete(outcome) {
        return Verdict::incomplete(incomplete_reason(outcome, max_tokens, model_limit));
    }
    Verdict::complete()
}

/// The charge of a generation whose stream ended without one.
enum CostLookup {
    Found(GenerationStats),
    /// OpenRouter has no cost for it yet.
    NotYet,
    Failed(String),
}

/// `Exit::Interrupted` when Ctrl-C stopped the wait; every other failure is a lookup result.
fn look_up_cost(http: &Http<'_>, generation_id: &str) -> Result<CostLookup> {
    let options = GetOptions {
        auth: Auth::Inference,
        retry_404_for: GENERATION_LOOKUP_WINDOW,
    };
    let path = format!("/generation?id={}", percent_encode(generation_id));
    let response = match http.fetch(&path, options) {
        Ok(response) => response,
        Err(error) if error.code == Exit::Interrupted => return Err(error),
        Err(error) => return Ok(CostLookup::Failed(error.message)),
    };
    if response.status == HTTP_NOT_FOUND {
        return Ok(CostLookup::NotYet);
    }
    if !http_success(response.status) {
        return Ok(CostLookup::Failed(match provider_reason(&response.body) {
            Some(reason) => format!("HTTP {}: {reason}", response.status),
            None => format!("HTTP {}", response.status),
        }));
    }
    Ok(match parse_generation(&response.body) {
        Ok(stats) if stats.total_cost.is_some() => CostLookup::Found(stats),
        Ok(_) => CostLookup::NotYet,
        Err(error) => CostLookup::Failed(error.message),
    })
}

fn pending_for(
    args: &AskArgs,
    prepared: &Prepared,
    call_id: &str,
    answer_path: &Path,
) -> PendingInfo {
    PendingInfo {
        call_id: call_id.to_owned(),
        time: utc_now_iso(),
        cwd: std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_default(),
        requested_model: if args.model.is_empty() {
            prepared.model.id.clone()
        } else {
            args.model.clone()
        },
        model_id: prepared.model.id.clone(),
        privacy: privacy_name(&prepared.request.body).to_owned(),
        effort: prepared.request.effort_sent.clone(),
        session: (!args.session.is_empty()).then(|| args.session.clone()),
        answer_path: answer_path.display().to_string(),
    }
}

/// What happened after the stream: the cost line to show, whether Ctrl-C stopped the cost
/// lookup, and every record that could not be saved.
struct Aftermath {
    shown: ResultInfo,
    lookup_interrupted: bool,
    unsaved: Vec<&'static str>,
}

impl Aftermath {
    fn note_unsaved(&mut self, saved: &Result<()>, what: &'static str) {
        if let Err(error) = saved {
            diagnostic(&format!(
                "openrouter-cli: saving {what} failed: {}",
                error.message
            ));
            self.unsaved.push(what);
        }
    }
}

/// Appends to the cost log after the stream. Once an interrupt has been seen, every append
/// gets a short deadline, so the records of a call that may have been billed are still
/// written while Ctrl-C is honoured.
struct OutcomeLog<'a> {
    cost_log: &'a CostLog,
    cleanup_deadline: LockDeadline,
}

impl OutcomeLog<'_> {
    const CLEANUP_WINDOW: Duration = Duration::from_secs(2);

    fn append(&mut self, record: &Value) -> Result<()> {
        if interrupt_requested() && self.cleanup_deadline.is_none() {
            self.cleanup_deadline = Some(Instant::now() + Self::CLEANUP_WINDOW);
        }
        match self.cost_log.append(record, self.cleanup_deadline) {
            Err(error) if error.code == Exit::Interrupted && self.cleanup_deadline.is_none() => {
                self.cleanup_deadline = Some(Instant::now() + Self::CLEANUP_WINDOW);
                self.cost_log.append(record, self.cleanup_deadline)
            }
            saved => saved,
        }
    }
}

fn record_outcome(
    http: &Http<'_>,
    cost_log: &CostLog,
    call_id: &str,
    run: &StreamRun,
    verdict: &Verdict,
) -> Aftermath {
    let mut after = Aftermath {
        shown: ResultInfo {
            call_id: call_id.to_owned(),
            outcome: verdict.outcome.to_owned(),
            served_model: run.outcome.served_model.clone(),
            provider: run.outcome.provider.clone(),
            service_tier: run.outcome.service_tier.clone(),
            usage: run.outcome.usage,
            finish_reason: run.outcome.finish_reason.clone(),
            error_type: run.outcome.error_type.clone(),
            latency_ms: run.latency_ms,
        },
        lookup_interrupted: false,
        unsaved: Vec::new(),
    };
    let mut log = OutcomeLog {
        cost_log,
        cleanup_deadline: None,
    };
    // A first append that failed mid-stream is retried here; without the id `spend --resolve`
    // could never recover this call's charge.
    let mut id_saved = run.generation_saved;
    if let Some(generation_id) = run
        .generation_id
        .as_deref()
        .filter(|_| !run.generation_saved)
    {
        let saved = log.append(&generation_record(&GenerationInfo {
            call_id,
            generation_id,
        }));
        after.note_unsaved(&saved, "the generation id");
        id_saved = saved.is_ok();
    }
    let saved = log.append(&result_record(&after.shown));
    after.note_unsaved(&saved, "the cost record");
    let Some(generation_id) = &run.generation_id else {
        return after;
    };
    if after.shown.usage.cost.is_some() || !run.ended() {
        return after;
    }
    let failure = match look_up_cost(http, generation_id) {
        Err(_) => {
            after.lookup_interrupted = true;
            return after;
        }
        Ok(CostLookup::Found(stats)) => {
            let saved = log.append(&resolved_record(call_id, &stats));
            after.note_unsaved(&saved, "the looked-up cost");
            after.shown.usage.cost = stats.total_cost;
            if after.shown.provider.is_none() {
                after.shown.provider = stats.provider;
            }
            if after.shown.service_tier.is_none() {
                after.shown.service_tier = stats.service_tier;
            }
            return after;
        }
        Ok(CostLookup::NotYet) => None,
        Ok(CostLookup::Failed(reason)) => Some(reason),
    };
    // The hint helps only when the id is on disk for `spend --resolve` to find.
    if id_saved {
        diagnostic(&match failure {
            None => "openrouter-cli: cost not known yet; run `openrouter-cli spend --resolve` \
                     later"
                .to_owned(),
            Some(reason) => format!(
                "openrouter-cli: cost lookup failed: {reason}; run `openrouter-cli spend \
                 --resolve` later"
            ),
        });
    }
    after
}

/// Precedence: Ctrl-C (also during the cost lookup), then API/incomplete outcomes, then a
/// failed save of a call that may have been billed.
fn final_exit(verdict: &Verdict, after: &Aftermath) -> i32 {
    if verdict.exit == Exit::Interrupted || after.lookup_interrupted || interrupt_requested() {
        if after.lookup_interrupted {
            diagnostic(
                "openrouter-cli: interrupted while looking up the cost; run `openrouter-cli \
                 spend --resolve` later",
            );
        }
        return Exit::Interrupted.code();
    }
    if verdict.exit != Exit::Ok {
        return verdict.exit.code();
    }
    if !after.unsaved.is_empty() {
        diagnostic(&format!(
            "openrouter-cli: the answer arrived (the call may have been billed) but saving \
             failed: {}; do not retry automatically",
            after.unsaved.join(", ")
        ));
        return Exit::Persist.code();
    }
    Exit::Ok.code()
}

/// The requested route is distinct from the provider reported in response metadata.
fn provider_note(prepared: &Prepared) -> String {
    let source = match prepared.provider_source {
        ProviderSource::Any => return ", requested providers any".to_owned(),
        ProviderSource::Unset => return String::new(),
        ProviderSource::Model => "from -m",
        ProviderSource::Option => "from -p",
        ProviderSource::Saved => "saved",
        ProviderSource::Preflight => "preflight",
    };
    format!(
        ", requested providers {} ({source})",
        display_metadata(&prepared.providers.join(","))
    )
}

fn asking_line(args: &AskArgs, prepared: &Prepared, privacy: &str) -> String {
    // A resumed session keeps the system text it was created with, so its role is not known
    // here.
    let role = if prepared.resumed {
        "from session"
    } else if args.is_review() {
        "review"
    } else {
        "plain"
    };
    format!(
        "asking {} (role {role}, effort {}, up to {} output tokens, {privacy}{})",
        display_metadata(&prepared.model.id),
        display_metadata(prepared.request.effort_sent.as_deref().unwrap_or("default")),
        prepared.request.max_tokens,
        provider_note(prepared)
    )
}

pub fn cost_log_for(config: &Config) -> CostLog {
    let lock = config
        .cost_log
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("costs.lock");
    CostLog::new(config.cost_log.clone(), lock)
}

/// Creates answers/<call_id>.md exclusively (the path is never reused or overwritten) and
/// logs the call as pending. Nothing has been sent when this fails.
fn open_call(
    args: &AskArgs,
    config: &Config,
    prepared: &Prepared,
    cost_log: &CostLog,
) -> Result<(String, PathBuf, AnswerSink, PendingInfo)> {
    let answers = config.state_dir.join("answers");
    ensure_private_dir(&config.state_dir)?;
    ensure_private_dir(&answers)?;
    let call_id = new_call_id();
    let answer_path = answers.join(format!("{call_id}.md"));
    let sink = AnswerSink::new(create_exclusive(&answer_path)?);
    let pending = pending_for(args, prepared, &call_id, &answer_path);
    if let Err(error) = cost_log.append(&pending_record(&pending), None) {
        // Nothing was sent, so the empty answer file would only mislead.
        let _ = std::fs::remove_file(&answer_path);
        if error.code == Exit::Interrupted {
            return Err(error);
        }
        // A close or directory sync can fail after the line reached the file.
        return fail(
            Exit::Refused,
            format!(
                "nothing was sent because the cost log could not be written: {}; if \
                 `openrouter-cli spend` lists {call_id} as unresolved, it was never sent",
                error.message
            ),
        );
    }
    Ok((call_id, answer_path, sink, pending))
}

pub fn cmd_ask(args: &AskArgs, config: &Config, http: &Http<'_>) -> i32 {
    let mut prepared = match prepare(args, config, http, None) {
        Ok(prepared) => prepared,
        Err(error) => return report(&error),
    };
    if args.preflight {
        if let Err(error) = crate::health::preflight(
            http,
            &prepared.model,
            &prepared.providers,
            selected_privacy(&args.privacy, config),
            args.preflight_strict,
            &mut prepared.request.body,
        ) {
            return report(&error);
        }
        if let Some(only) = prepared.request.body["provider"]["only"].as_array() {
            let effective: Vec<String> = only
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if effective != prepared.providers {
                prepared.providers = effective;
                prepared.provider_source = ProviderSource::Preflight;
            }
        }
    }
    let cost_log = cost_log_for(config);
    let (call_id, answer_path, mut sink, pending) =
        match open_call(args, config, &prepared, &cost_log) {
            Ok(call) => call,
            Err(error) => return report(&error),
        };
    let mut status = StatusLines {
        spacing: AnswerSpacing::new(output_streams_share_destination()),
        color: stream_color(Stream::Stderr),
        reasoning_ends_with_newline: None,
    };
    status.progress(&asking_line(args, &prepared, &pending.privacy));

    let run = run_stream(http, &prepared, &mut sink, &cost_log, &call_id, &mut status);
    sink.finish(&answer_path);
    status.answer_finished();
    let verdict = judge(
        &run,
        prepared.request.max_tokens,
        prepared.model.max_completion_tokens,
    );
    let mut after = record_outcome(http, &cost_log, &call_id, &run, &verdict);

    if verdict.exit == Exit::Ok
        && let Some(session) = &mut prepared.session
    {
        let answer = Message {
            role: "assistant".to_owned(),
            content: run.outcome.text.clone(),
        };
        let saved = session.commit(&prepared.user_turn, &answer);
        after.note_unsaved(&saved, "the session");
    }
    if !sink.file_ok {
        diagnostic(&format!(
            "openrouter-cli: writing {} failed; the answer is incomplete on disk",
            answer_path.display()
        ));
        after.unsaved.push("the answer file");
    }
    if !verdict.message.is_empty() {
        diagnostic(&format!("openrouter-cli: {}", verdict.message));
    }
    diagnostic(&format!(
        "openrouter-cli: answer file: {}",
        display_metadata(&answer_path.display().to_string())
    ));
    diagnostic(&format!(
        "openrouter-cli: {}",
        format_cost_line(&after.shown, &prepared.model.id)
    ));
    final_exit(&verdict, &after)
}
