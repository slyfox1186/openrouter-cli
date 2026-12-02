//! What every case shares: a sandboxed home wired to one mock server, launching the binary
//! under test with an explicit environment and descriptors, and small text and file helpers.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nix::fcntl::{Flock, FlockArg, OFlag};
use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::stat::Mode;
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::mock::{self, MockServer, RecordedRequest, Reply};

/// The binary under test: `ORCLI_TEST_BINARY` when set and not empty, so the same suite can
/// run against another build, otherwise the one Cargo built for this package.
pub static BINARY: LazyLock<PathBuf> =
    LazyLock::new(|| match std::env::var_os("ORCLI_TEST_BINARY") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => PathBuf::from(env!("CARGO_BIN_EXE_openrouter-cli")),
    });

pub const CREDS_TOOL_PATH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_systemd_creds.sh");

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_REFUSED: i32 = 3;
pub const EXIT_MODEL: i32 = 4;
pub const EXIT_API: i32 = 5;
pub const EXIT_INCOMPLETE: i32 = 6;
pub const EXIT_CONFIG: i32 = 7;
pub const EXIT_INTERRUPTED: i32 = 8;
pub const EXIT_NOT_SAVED: i32 = 9;
pub const SIGNAL_EXIT_BASE: i32 = 128;

pub const HTTP_OK: u16 = 200;
pub const HTTP_UNAUTHORIZED: u16 = 401;
pub const HTTP_FORBIDDEN: u16 = 403;
pub const HTTP_NOT_FOUND: u16 = 404;
pub const HTTP_SERVER_ERROR: u16 = 500;
pub const IDLE_TIMEOUT_SECONDS: u64 = 2;
pub const TOTAL_TIMEOUT_SECONDS: u64 = 30;
pub const ALPHA_MAX_TOKENS: i64 = 8000;
pub const PRIVATE_FILE_MODE: u32 = 0o600;
pub const VERIFIER_LENGTH: usize = 86;
pub const MEMBERS_PAGE_SIZE: usize = 100;
pub const MEMBERS_PAGE_CAP: usize = 50;
/// Above the cost log's few records, far below the answer of `Scenario::Large`.
pub const ANSWER_FILE_LIMIT: u64 = 4096;

pub const POLL_INTERVAL: Duration = Duration::from_millis(20);
pub const OUTPUT_WAIT: Duration = Duration::from_secs(15);
/// The persistent-404 case waits out the CLI's 30 s generation lookup window.
pub const CHILD_TIME_LIMIT: Duration = Duration::from_secs(90);
pub const IDLE_HOLD: Duration = Duration::from_secs(5);
pub const DRIP_HOLD: Duration = Duration::from_secs(3);
/// Just past the first heartbeat, which is due 10 seconds into a call.
pub const HEARTBEAT_HOLD: Duration = Duration::from_secs(11);

pub const ALPHA: &str = "test/alpha-1";
pub const CONFIGURED_BUDGET: i64 = 5000;
pub const LOWERED_BUDGET: i64 = 4000;

/// `ulimit -f` counts 512-byte blocks in every POSIX `sh` (bash run as `sh` included).
const ULIMIT_BLOCK_BYTES: u64 = 512;

// ----- soft checks ---------------------------------------------------------------------------

thread_local! {
    static FAILURES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Collects failed `check!` and `check_eq!` results so a case reports every failure, not just
/// the first; the case fails when this guard is dropped. Create it first in every case so it
/// is dropped last.
pub struct Checks;

impl Checks {
    pub fn new() -> Self {
        FAILURES.with(|failures| *failures.borrow_mut() = Some(Vec::new()));
        Self
    }
}

impl Default for Checks {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Checks {
    fn drop(&mut self) {
        let failures = FAILURES
            .with(|failures| failures.borrow_mut().take())
            .unwrap_or_default();
        if !failures.is_empty() && !thread::panicking() {
            panic!(
                "{} check(s) failed:\n{}",
                failures.len(),
                failures.join("\n")
            );
        }
    }
}

/// Records a failed check under the active `Checks`, or panics when there is none.
pub fn record_failure(message: String) {
    eprintln!("{message}");
    let recorded = FAILURES.with(|failures| match failures.borrow_mut().as_mut() {
        Some(list) => {
            list.push(message.clone());
            true
        }
        None => false,
    });
    assert!(recorded, "{message}");
}

/// A condition that fails the case at its end, with optional context in `format!` syntax.
macro_rules! check {
    ($condition:expr $(,)?) => {
        if !$condition {
            $crate::harness::record_failure(format!(
                "{}:{}: check failed: {}",
                file!(),
                line!(),
                stringify!($condition)
            ));
        }
    };
    ($condition:expr, $($context:tt)+) => {
        if !$condition {
            $crate::harness::record_failure(format!(
                "{}:{}: check failed: {}\n  {}",
                file!(),
                line!(),
                stringify!($condition),
                format!($($context)+)
            ));
        }
    };
}

/// An equality that fails the case at its end, showing both values.
macro_rules! check_eq {
    ($left:expr, $right:expr $(,)?) => {
        match (&$left, &$right) {
            (left, right) => {
                if !(*left == *right) {
                    $crate::harness::record_failure(format!(
                        "{}:{}: check failed: {} == {}\n   left: {:?}\n  right: {:?}",
                        file!(),
                        line!(),
                        stringify!($left),
                        stringify!($right),
                        left,
                        right
                    ));
                }
            }
        }
    };
    ($left:expr, $right:expr, $($context:tt)+) => {
        match (&$left, &$right) {
            (left, right) => {
                if !(*left == *right) {
                    $crate::harness::record_failure(format!(
                        "{}:{}: check failed: {} == {}\n   left: {:?}\n  right: {:?}\n  {}",
                        file!(),
                        line!(),
                        stringify!($left),
                        stringify!($right),
                        left,
                        right,
                        format!($($context)+)
                    ));
                }
            }
        }
    };
}

pub(crate) use check;
pub(crate) use check_eq;

// ----- small helpers -------------------------------------------------------------------------

pub fn inference_key() -> String {
    mock::fake_key('1')
}

pub fn management_key() -> String {
    mock::management_key()
}

pub fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

/// The file's text, or "" when it cannot be read.
pub fn read_text(path: &Path) -> String {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

pub fn write_text(path: &Path, text: &str) {
    fs::write(path, text).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
}

pub fn make_private_dir(dir: &Path) {
    fs::create_dir_all(dir).unwrap_or_else(|error| panic!("mkdir {}: {error}", dir.display()));
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", dir.display()));
}

pub fn file_exists(path: &Path) -> bool {
    path.try_exists().unwrap_or(false)
}

/// Lines as `std::getline` splits them: no trailing empty line, and a `\r` stays in place.
pub fn lines_of(text: &str) -> Vec<String> {
    text.split_terminator('\n').map(str::to_owned).collect()
}

/// The first line starting with prefix, or an empty string.
pub fn line_starting(text: &str, prefix: &str) -> String {
    text.split_terminator('\n')
        .find(|line| line.starts_with(prefix))
        .unwrap_or_default()
        .to_owned()
}

/// The member `key` of a JSON object; panics when it is absent.
pub fn at<'a>(object: &'a Value, key: &str) -> &'a Value {
    object
        .get(key)
        .unwrap_or_else(|| panic!("no {key:?} in {object}"))
}

/// The string member `key` of a JSON object; panics when it is absent or not a string.
pub fn text_at(object: &Value, key: &str) -> String {
    object
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no string {key:?} in {object}"))
        .to_owned()
}

/// Arguments as owned strings, for `Launch::args`.
pub fn argv<I, S>(items: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    items.into_iter().map(Into::into).collect()
}

pub fn offset_param(request: &RecordedRequest) -> i64 {
    request.param("offset").parse().unwrap_or(0)
}

pub fn data_reply(data: &Value) -> Reply {
    Reply {
        status: HTTP_OK,
        body: json!({"data": data}).to_string(),
    }
}

/// A full members page of people other than the key's creator.
pub fn other_members(offset: usize, count: usize) -> Value {
    Value::Array(
        (offset..offset + count)
            .map(|number| {
                mock::member(
                    &format!("user_other_{number}"),
                    &format!("other{number}@example.com"),
                )
            })
            .collect(),
    )
}

pub fn ask(query: &str) -> Vec<String> {
    argv(["-m", ALPHA, query])
}

pub fn last_user_text(body: &Value) -> String {
    let last = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .unwrap_or_else(|| panic!("no messages in {body}"));
    text_at(last, "content")
}

pub fn result_outcome(sandbox: &Sandbox) -> String {
    let results = sandbox.records_of("result");
    assert_eq!(results.len(), 1, "result records: {results:?}");
    text_at(&results[0], "outcome")
}

/// Appends one finished call whose cost is unknown, as an older run of the CLI would have.
pub fn log_unpriced_call(sandbox: &Sandbox, call_id: &str, generation: &str) {
    use orcli::costlog::{
        CostLog, GenerationInfo, PendingInfo, ResultInfo, generation_record, pending_record,
        result_record,
    };
    let log_dir = sandbox
        .cost_log()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    make_private_dir(&log_dir);
    let ledger = CostLog::new(sandbox.cost_log(), log_dir.join("costs.lock"));
    let pending = PendingInfo {
        call_id: call_id.to_owned(),
        time: orcli::time::utc_now_iso(),
        cwd: sandbox.work().display().to_string(),
        requested_model: ALPHA.to_owned(),
        model_id: ALPHA.to_owned(),
        privacy: "zdr".to_owned(),
        answer_path: sandbox
            .state_dir()
            .join("answers")
            .join(format!("{call_id}.md"))
            .display()
            .to_string(),
        ..PendingInfo::default()
    };
    let result = ResultInfo {
        call_id: call_id.to_owned(),
        outcome: "complete".to_owned(),
        ..ResultInfo::default()
    };
    ledger
        .append(&pending_record(&pending), None)
        .expect("append pending record");
    ledger
        .append(
            &generation_record(&GenerationInfo {
                call_id,
                generation_id: generation,
            }),
            None,
        )
        .expect("append generation record");
    ledger
        .append(&result_record(&result), None)
        .expect("append result record");
}

/// Help descriptions wrap at the terminal width; joining the lines lets a check match a
/// phrase wherever the wrap falls.
pub fn single_spaced(text: &str) -> String {
    let mut spaced = String::with_capacity(text.len());
    for character in text.chars() {
        if character != ' ' && character != '\n' {
            spaced.push(character);
        } else if !spaced.is_empty() && !spaced.ends_with(' ') {
            spaced.push(' ');
        }
    }
    spaced
}

/// Removes the SGR color sequences the help pages use.
pub fn strip_escapes(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut in_escape = false;
    for character in text.chars() {
        if in_escape {
            in_escape = character != 'm';
            continue;
        }
        if character == '\x1b' {
            in_escape = true;
            continue;
        }
        plain.push(character);
    }
    plain
}

/// Opens `path` with `flags` (and close-on-exec), creating it owner-only when asked to.
pub fn open_fd(path: &Path, flags: OFlag) -> OwnedFd {
    nix::fcntl::open(
        path,
        flags | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(PRIVATE_FILE_MODE),
    )
    .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
}

/// An exclusive `flock` on `path`, taken without waiting and held until the value is dropped.
pub fn hold_lock(path: &Path, flags: OFlag) -> Flock<OwnedFd> {
    Flock::lock(open_fd(path, flags), FlockArg::LockExclusiveNonblock)
        .unwrap_or_else(|(_, error)| panic!("flock {}: {error}", path.display()))
}

/// A FIFO with owner-only permissions.
pub fn make_fifo(path: &Path) {
    nix::unistd::mkfifo(path, Mode::from_bits_truncate(PRIVATE_FILE_MODE))
        .unwrap_or_else(|error| panic!("mkfifo {}: {error}", path.display()));
}

/// Polls `condition` every `POLL_INTERVAL` for up to `OUTPUT_WAIT`; true once it holds.
pub fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + OUTPUT_WAIT;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

// ----- helpers of later case groups ----------------------------------------------------------

/// Each login names its key with a per-attempt suffix, so runs are compared after checking
/// that the label on the Name row is the one this run sent in its authorization URL.
pub fn with_label_token(login: &RunResult) -> String {
    const LABEL_FIELD: &str = "key_label=";
    let plain_out = strip_escapes(&login.out);
    let start = plain_out
        .find(LABEL_FIELD)
        .expect("the login output names a key label");
    let value_start = start + LABEL_FIELD.len();
    let value_end = plain_out[value_start..]
        .find(['&', '\n'])
        .map_or(plain_out.len(), |offset| value_start + offset);
    let label = &plain_out[value_start..value_end];
    assert!(label.starts_with("openrouter-cli-on-"), "label {label:?}");
    let row = login.err.find(label).expect("the label shows on stderr");
    let mut err = login.err.clone();
    err.replace_range(row..row + label.len(), "LABEL");
    err
}

pub fn key_variable(key: &str) -> String {
    format!("OPENROUTER_API_KEY={key}")
}

pub fn asked_for_endpoints(server: &MockServer) -> bool {
    server
        .requests()
        .iter()
        .any(|request| request.path.ends_with("/endpoints"))
}

pub fn only_of(body: &Value) -> String {
    match body
        .get("provider")
        .and_then(|provider| provider.get("only"))
    {
        Some(only) => only.to_string(),
        None => "none".to_owned(),
    }
}

/// The block a group prints for one member; the id is shown only when it differs from the
/// text the member was typed as.
pub fn member_block(typed: &str, id: &str) -> String {
    if typed == id {
        format!("===== {typed} =====\n")
    } else {
        format!("===== {typed} ({id}) =====\n")
    }
}

pub fn posted_models(server: &MockServer) -> Vec<String> {
    let mut models: Vec<String> = server
        .posts()
        .iter()
        .map(|body| text_at(body, "model"))
        .collect();
    models.sort();
    models
}

// ----- launching the binary ------------------------------------------------------------------

/// A started openrouter-cli process; one that is never waited for is killed with its process
/// group and reaped.
pub struct Child {
    process: Option<std::process::Child>,
    pid: i32,
    out: PathBuf,
    err: PathBuf,
}

impl Child {
    pub fn out(&self) -> String {
        read_text(&self.out)
    }

    pub fn err(&self) -> String {
        read_text(&self.err)
    }

    /// Exit status, or 128 + signal number for a process killed by a signal. Panics when the
    /// process has not exited within `CHILD_TIME_LIMIT`.
    pub fn wait(&mut self) -> i32 {
        let process = self
            .process
            .as_mut()
            .expect("the child was already waited for");
        let deadline = Instant::now() + CHILD_TIME_LIMIT;
        let status = loop {
            if let Some(status) = process.try_wait().expect("waitpid") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "openrouter-cli did not exit in time"
            );
            thread::sleep(POLL_INTERVAL);
        };
        self.process = None;
        match (status.code(), status.signal()) {
            (Some(code), _) => code,
            (None, Some(signal)) => SIGNAL_EXIT_BASE + signal,
            (None, None) => -1,
        }
    }

    /// Polls stdout until it contains text, so a test acts only once the CLI has streamed it.
    pub fn wait_for_output(&self, text: &str) -> bool {
        wait_until(|| self.out().contains(text))
    }

    /// Sends `signal` to the process; panics when it cannot be delivered.
    pub fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.pid), signal).expect("kill");
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = killpg(Pid::from_raw(self.pid), Signal::SIGKILL);
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunResult {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl RunResult {
    pub fn all(&self) -> String {
        format!("{}{}", self.out, self.err)
    }
}

/// How to start one run. Descriptors are owned here; keep a `try_clone` to use one after the
/// launch, since the launch closes its copies once the child has started.
#[derive(Debug)]
pub struct Launch {
    pub args: Vec<String>,
    pub stdin_text: Option<String>,
    pub stdin_path: Option<PathBuf>,
    pub stdin_descriptor: Option<OwnedFd>,
    /// Use spawn and capture in the parent.
    pub stdout_descriptor: Option<OwnedFd>,
    pub failed_stderr: bool,
    /// stdout is a pipe whose read end is already closed
    pub closed_stdout: bool,
    /// stderr shares stdout's open file, as `2>&1` does
    pub merged_output: bool,
    /// false: no test credential tool and nothing on PATH
    pub creds_tool: bool,
    pub home: Option<PathBuf>,
    /// RLIMIT_FSIZE in bytes (a multiple of 512), with SIGXFSZ at its default
    pub file_size_limit: Option<u64>,
    /// NAME=value entries added to the environment
    pub extra_env: Vec<String>,
    /// variables added to the environment whose values need not be text
    pub raw_env: Vec<(String, OsString)>,
}

impl Default for Launch {
    fn default() -> Self {
        Self {
            args: Vec::new(),
            stdin_text: None,
            stdin_path: None,
            stdin_descriptor: None,
            stdout_descriptor: None,
            failed_stderr: false,
            closed_stdout: false,
            merged_output: false,
            creds_tool: true,
            home: None,
            file_size_limit: None,
            extra_env: Vec::new(),
            raw_env: Vec::new(),
        }
    }
}

impl Launch {
    pub fn new<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            args: argv(args),
            ..Self::default()
        }
    }
}

fn create_private(path: &Path) -> File {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .unwrap_or_else(|error| panic!("create {}: {error}", path.display()))
}

/// A private temporary HOME and project directory wired to one mock server. Keys go in
/// through `auth set` with the fake credential tool, never through .env.
pub struct Sandbox {
    root: TempDir,
    port: u16,
    legacy: bool,
    runs: AtomicU32,
}

impl Sandbox {
    pub fn new(port: u16) -> Self {
        Self::with_layout(port, false)
    }

    /// State under `OPENROUTER_CLI_HOME` (the project directory) instead of the XDG roots.
    pub fn legacy(port: u16) -> Self {
        Self::with_layout(port, true)
    }

    fn with_layout(port: u16, legacy: bool) -> Self {
        let root = tempfile::Builder::new()
            .prefix("orcli-it-")
            .tempdir()
            .expect("temporary root");
        let sandbox = Self {
            root,
            port,
            legacy,
            runs: AtomicU32::new(0),
        };
        for dir in [
            sandbox.home(),
            sandbox.project(),
            sandbox.work(),
            sandbox.empty_bin(),
            sandbox.tools_bin(),
            sandbox.config_dir(),
        ] {
            make_private_dir(&dir);
        }
        std::os::unix::fs::symlink(CREDS_TOOL_PATH, sandbox.tools_bin().join("systemd-creds"))
            .expect("link the credential tool");
        sandbox.write_env("");
        sandbox
    }

    pub fn root(&self) -> PathBuf {
        self.root.path().to_path_buf()
    }

    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub fn project(&self) -> PathBuf {
        self.root().join("project")
    }

    pub fn work(&self) -> PathBuf {
        self.root().join("work")
    }

    pub fn empty_bin(&self) -> PathBuf {
        self.root().join("empty-bin")
    }

    pub fn tools_bin(&self) -> PathBuf {
        self.root().join("tools")
    }

    pub fn config_dir(&self) -> PathBuf {
        self.home().join(".config").join("openrouter-cli")
    }

    pub fn settings_file(&self) -> PathBuf {
        if self.legacy {
            self.project().join(".env")
        } else {
            self.config_dir().join("config.env")
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        if self.legacy {
            self.project().join("state")
        } else {
            self.home()
                .join(".local")
                .join("state")
                .join("openrouter-cli")
        }
    }

    pub fn api_credential(&self) -> PathBuf {
        self.state_dir().join("credentials").join("api-key.cred")
    }

    pub fn management_credential(&self) -> PathBuf {
        self.state_dir()
            .join("credentials")
            .join("management-key.cred")
    }

    pub fn cost_log(&self) -> PathBuf {
        self.home()
            .join(".local")
            .join("state")
            .join("openrouter-cli")
            .join("costs.jsonl")
    }

    /// The settings every test needs, followed by extra_lines.
    pub fn write_env(&self, extra_lines: &str) {
        write_text(
            &self.settings_file(),
            &format!(
                "OPENROUTER_CLI_BASE_URL=http://127.0.0.1:{}/api/v1\n\
                 OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS={IDLE_TIMEOUT_SECONDS}\n\
                 OPENROUTER_CLI_TOTAL_TIMEOUT_SECONDS={TOTAL_TIMEOUT_SECONDS}\n{extra_lines}",
                self.port
            ),
        );
    }

    pub fn spawn(&self, launch: Launch) -> Child {
        assert!(
            !(launch.closed_stdout && launch.stdout_descriptor.is_some()),
            "closed_stdout and stdout_descriptor exclude each other"
        );
        let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        let in_path = self.root().join(format!("run-{run}.in"));
        let out_path = self.root().join(format!("run-{run}.out"));
        let err_path = self.root().join(format!("run-{run}.err"));

        let stdin: OwnedFd = match launch.stdin_descriptor {
            Some(descriptor) => descriptor,
            None => {
                let source = match (&launch.stdin_text, &launch.stdin_path) {
                    (Some(text), _) => {
                        write_text(&in_path, text);
                        in_path
                    }
                    (None, Some(path)) => path.clone(),
                    (None, None) => PathBuf::from("/dev/null"),
                };
                File::open(&source)
                    .unwrap_or_else(|error| panic!("open {}: {error}", source.display()))
                    .into()
            }
        };
        let stdout: OwnedFd = if launch.closed_stdout {
            let (reader, writer) = std::io::pipe().expect("pipe");
            drop(reader);
            writer.into()
        } else {
            match launch.stdout_descriptor {
                Some(descriptor) => descriptor,
                None => create_private(&out_path).into(),
            }
        };
        let err_file: OwnedFd = if launch.failed_stderr {
            OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .expect("open /dev/full")
                .into()
        } else {
            create_private(&err_path).into()
        };
        let stderr = if launch.merged_output {
            stdout.try_clone().expect("duplicate stdout")
        } else {
            err_file
        };

        let mut command = match launch.file_size_limit {
            Some(limit) => {
                assert!(
                    limit % ULIMIT_BLOCK_BYTES == 0,
                    "file_size_limit must be a multiple of {ULIMIT_BLOCK_BYTES} bytes"
                );
                // `exec` keeps the process id and process group, so the limit applies to the
                // CLI itself and signals still reach it.
                let mut shell = Command::new("/bin/sh");
                shell
                    .arg("-c")
                    .arg(format!(
                        "ulimit -f {}; exec \"$0\" \"$@\"",
                        limit / ULIMIT_BLOCK_BYTES
                    ))
                    .arg(&*BINARY);
                shell
            }
            None => Command::new(&*BINARY),
        };
        command.args(&launch.args).env_clear();
        command.env("HOME", launch.home.unwrap_or_else(|| self.home()));
        command.env("XDG_CONFIG_HOME", self.home().join(".config"));
        command.env("XDG_STATE_HOME", self.home().join(".local/state"));
        if self.legacy {
            command.env("OPENROUTER_CLI_HOME", self.project());
        }
        if launch.creds_tool {
            command.env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.tools_bin().display()),
            );
        } else {
            command.env("PATH", self.empty_bin());
        }
        for entry in &launch.extra_env {
            let (name, value) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
            command.env(name, value);
        }
        command.envs(launch.raw_env);
        command
            .current_dir(self.work())
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .process_group(0);
        let process = command
            .spawn()
            .unwrap_or_else(|error| panic!("start {}: {error}", BINARY.display()));
        let pid = i32::try_from(process.id()).expect("process id fits a pid");
        Child {
            process: Some(process),
            pid,
            out: out_path,
            err: err_path,
        }
    }

    pub fn run_with(&self, launch: Launch) -> RunResult {
        assert!(
            launch.stdout_descriptor.is_none(),
            "run_with captures stdout itself"
        );
        let mut child = self.spawn(launch);
        let code = child.wait();
        RunResult {
            code,
            out: child.out(),
            err: child.err(),
        }
    }

    pub fn run<I, S>(&self, args: I) -> RunResult
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.run_with(Launch::new(args))
    }

    /// `printf 'KEY\n' | openrouter-cli auth set [flags]`.
    pub fn auth_set(&self, key: &str, flags: &[&str]) -> RunResult {
        let mut args = argv(["auth", "set"]);
        args.extend(argv(flags.iter().copied()));
        self.run_with(Launch {
            args,
            stdin_text: Some(format!("{key}\n")),
            ..Launch::default()
        })
    }

    pub fn store_api_key(&self) {
        let stored = self.auth_set(&inference_key(), &[]);
        assert_eq!(stored.code, EXIT_OK, "{}", stored.err);
    }

    pub fn store_management_key(&self) {
        let stored = self.auth_set(&management_key(), &["--management"]);
        assert_eq!(stored.code, EXIT_OK, "{}", stored.err);
    }

    /// Every cost log record in file order; a missing log has none.
    pub fn records(&self) -> Vec<Value> {
        lines_of(&read_text(&self.cost_log()))
            .iter()
            .filter(|line| !line.is_empty())
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|error| panic!("cost log line {line:?}: {error}"))
            })
            .collect()
    }

    pub fn records_of(&self, kind: &str) -> Vec<Value> {
        self.records()
            .into_iter()
            .filter(|record| record.get("type").and_then(Value::as_str) == Some(kind))
            .collect()
    }

    pub fn answer_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(self.state_dir().join("answers"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }

    pub fn only_answer(&self) -> String {
        let files = self.answer_files();
        assert_eq!(files.len(), 1, "answer files: {files:?}");
        read_text(&files[0])
    }
}

/// Writes all of `text` to `fd`, for a test that feeds a pipe or FIFO it holds open.
pub fn write_all_to(fd: &OwnedFd, text: &str) {
    let mut file = File::from(fd.try_clone().expect("duplicate descriptor"));
    file.write_all(text.as_bytes())
        .expect("write to descriptor");
}
