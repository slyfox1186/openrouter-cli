//! Asking a group of models: the model list, each member's session name, how members ended,
//! and the values the child-process supervisor and its callers exchange.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use crate::error::{EXIT_INTERNAL, Error, Exit, Result, fail, os_message};
use crate::models::normalize_alias;
use crate::session::valid_session_name;
use crate::signals::interrupt_requested;

const MAX_SESSION_NAME: usize = 64;
const DIGEST_LENGTH: usize = 8;
const FNV_OFFSET: u32 = 2_166_136_261;
const FNV_PRIME: u32 = 16_777_619;
const EXIT_NOT_RUNNABLE: i32 = 127;

/// "a/b, c/d" gives ["a/b", "c/d"]: items are trimmed of spaces and tabs; an empty item is
/// `Exit::Usage`. Commas cannot be escaped, since model ids and provider tags never contain
/// one.
pub fn parse_model_list(text: &str) -> Result<Vec<String>> {
    text.split(',')
        .map(|item| {
            let item = item.trim_matches([' ', '\t']);
            if item.is_empty() {
                return fail(
                    Exit::Usage,
                    "the model list has an empty item; separate models with single commas, \
                     e.g. \"AUTHOR/A,AUTHOR/B\"",
                );
            }
            Ok(item.to_owned())
        })
        .collect()
}

/// 32-bit FNV-1a as eight lowercase hex digits.
#[must_use]
pub fn fnv1a_hex(text: &str) -> String {
    let hash = text.bytes().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{hash:08x}")
}

/// The session a group member keeps under the group conversation `name`:
/// NAME.<normalized model id, shortened>.<fnv1a of the full id>, at most 64 characters.
/// `Exit::Usage` when `name` leaves no room for the model part.
pub fn member_session_name(name: &str, model_id: &str) -> Result<String> {
    if !valid_session_name(name) {
        return fail(
            Exit::Usage,
            "invalid session name; use 1 to 64 letters, digits, '.', '_' or '-'",
        );
    }
    // NAME + "." + at least one character + "." + digest.
    let fixed = name.len() + 2 + DIGEST_LENGTH;
    if fixed >= MAX_SESSION_NAME {
        return fail(
            Exit::Usage,
            format!(
                "a group session name can have at most {} characters, so each member's session \
                 fits the 64-character limit",
                MAX_SESSION_NAME - DIGEST_LENGTH - 3
            ),
        );
    }
    // normalize_alias yields ASCII only, so any byte length is a character boundary.
    let mut prefix = normalize_alias(model_id);
    prefix.truncate(MAX_SESSION_NAME - fixed);
    prefix.truncate(prefix.trim_end_matches(['-', '.']).len());
    if prefix.is_empty() {
        prefix.push('m');
    }
    Ok(format!("{name}.{prefix}.{}", fnv1a_hex(model_id)))
}

/// How one member's question ended, from the parent's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemberState {
    /// Exit 0.
    Complete,
    /// Exit 6: the partial answer is kept.
    Incomplete,
    /// Any other CLI exit code.
    Failed,
    /// Exit 8.
    Interrupted,
    /// Killed by a signal, or exit 127 (the program could not run).
    Crashed,
    /// The parent could not start it.
    #[default]
    NeverStarted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemberOutcome {
    pub state: MemberState,
    /// The child's exit code, the signal number when crashed, or the spawn error's.
    pub code: i32,
}

#[must_use]
pub fn outcome_of_exit(exit_code: i32) -> MemberOutcome {
    let state = match exit_code {
        code if code == Exit::Ok.code() => MemberState::Complete,
        code if code == Exit::Incomplete.code() => MemberState::Incomplete,
        code if code == Exit::Interrupted.code() => MemberState::Interrupted,
        EXIT_NOT_RUNNABLE => MemberState::Crashed,
        _ => MemberState::Failed,
    };
    MemberOutcome {
        state,
        code: exit_code,
    }
}

/// 8 when the parent was cancelled or any member was interrupted; 1 when any member crashed;
/// 0 when every member completed; otherwise the code of the first member, in group order,
/// that did not complete.
#[must_use]
pub fn group_exit_code(outcomes: &[MemberOutcome], cancelled: bool) -> i32 {
    let any = |state: MemberState| outcomes.iter().any(|outcome| outcome.state == state);
    if cancelled || any(MemberState::Interrupted) {
        return Exit::Interrupted.code();
    }
    if any(MemberState::Crashed) {
        return EXIT_INTERNAL;
    }
    outcomes
        .iter()
        .find(|outcome| outcome.state != MemberState::Complete)
        .map_or(Exit::Ok.code(), |outcome| outcome.code)
}

// ----- running children -------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChildSpec {
    /// `argv[0]` is the program path.
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChildResult {
    pub started: bool,
    /// Why the child could not be started; set only when `started` is false and a start was
    /// attempted.
    pub spawn_error: Option<Error>,
    /// The exit status when the child exited normally.
    pub exit_code: Option<i32>,
    /// The signal that ended the child.
    pub term_signal: Option<i32>,
    /// Everything it wrote to stdout.
    pub out: Vec<u8>,
}

type StderrLineCallback<'a> = Box<dyn FnMut(usize, &[u8]) + 'a>;
type ChildFinishedCallback<'a> = Box<dyn FnMut(usize, &ChildResult) + 'a>;

/// Callbacks the supervisor makes while children run; an absent one is skipped.
#[derive(Default)]
pub struct ChildEvents<'a> {
    /// One complete stderr line (without its newline) from child `index`, as it arrives. A
    /// final fragment without a newline is delivered at EOF.
    pub stderr_line: Option<StderrLineCallback<'a>>,
    /// Child `index` has exited and both of its output streams are at EOF.
    pub finished: Option<ChildFinishedCallback<'a>>,
}

/// Longer than the 2 s a question child may spend recording an interrupted call's cost.
pub const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub struct SuperviseOptions<'a> {
    /// Sent to every child's stdin, which is then closed.
    pub input: &'a [u8],
    /// How long children get to finish after SIGINT before SIGKILL.
    pub grace: Duration,
}

impl Default for SuperviseOptions<'_> {
    fn default() -> Self {
        Self {
            input: &[],
            grace: DEFAULT_STOP_GRACE,
        }
    }
}

const IO_CHUNK: usize = 65536;
const POLL_INTERVAL_MS: u8 = 100;

/// One child as the supervisor tracks it.
#[derive(Default)]
struct Running {
    child: Option<Child>,
    reaped: bool,
    reported: bool,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    errors: Option<ChildStderr>,
    written: usize,
    pending_line: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Pipe {
    Input,
    Output,
    Errors,
}

/// The supervisor reads and writes until a pipe would block, so an end left blocking would
/// stall every member behind one.
fn set_nonblocking<T: AsFd>(end: T) -> nix::Result<T> {
    let flags = OFlag::from_bits_retain(fcntl(&end, FcntlArg::F_GETFL)?);
    fcntl(&end, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(end)
}

fn nonblocking_pipes(child: &mut Child) -> Option<(ChildStdin, ChildStdout, ChildStderr)> {
    Some((
        set_nonblocking(child.stdin.take()?).ok()?,
        set_nonblocking(child.stdout.take()?).ok()?,
        set_nonblocking(child.stderr.take()?).ok()?,
    ))
}

fn spawn_child(spec: &ChildSpec) -> Result<Running> {
    let Some((program, arguments)) = spec.argv.split_first() else {
        return fail(
            Exit::Config,
            "cannot start a group member: Invalid argument",
        );
    };
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            Error::new(
                Exit::Config,
                format!("cannot start {program}: {}", os_message(&error)),
            )
        })?;
    let Some((input, output, errors)) = nonblocking_pipes(&mut child) else {
        // Without its pipes a member's answer would be lost after the call was paid for, so
        // the member is killed at once. It has only just started and has to decrypt the key
        // before it can send, so nothing has gone out.
        let _ = child.kill();
        let _ = child.wait();
        return fail(
            Exit::Config,
            format!("cannot start {program}: its pipes could not be set up"),
        );
    };
    Ok(Running {
        input: Some(input),
        output: Some(output),
        errors: Some(errors),
        child: Some(child),
        ..Running::default()
    })
}

/// Reads what is available; closes the pipe at EOF or on a read error.
fn drain<T: Read>(source: &mut Option<T>, sink: &mut Vec<u8>) {
    let Some(pipe) = source else {
        return;
    };
    let mut buffer = vec![0_u8; IO_CHUNK];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => sink.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => return,
            Err(_) => break,
        }
    }
    *source = None;
}

impl Running {
    fn live(&self) -> Option<&Child> {
        self.child.as_ref().filter(|_| !self.reaped)
    }

    fn feed(&mut self, input: &[u8]) {
        let Some(pipe) = &mut self.input else {
            return;
        };
        while self.written < input.len() {
            let rest = &input[self.written..];
            match pipe.write(&rest[..rest.len().min(IO_CHUNK)]) {
                Ok(0) => break,
                Ok(sent) => self.written += sent,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                // The child stopped reading, which its own exit will explain.
                Err(_) => break,
            }
        }
        self.input = None;
    }

    fn deliver_lines(&mut self, index: usize, events: &mut ChildEvents<'_>, at_end: bool) {
        let mut start = 0;
        while let Some(length) = self.pending_line[start..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            if let Some(line) = &mut events.stderr_line {
                line(index, &self.pending_line[start..start + length]);
            }
            start += length + 1;
        }
        self.pending_line.drain(..start);
        if at_end && !self.pending_line.is_empty() {
            if let Some(line) = &mut events.stderr_line {
                line(index, &self.pending_line);
            }
            self.pending_line.clear();
        }
    }
}

/// Runs the children of one group question; see `run_children`.
struct Supervisor<'a> {
    options: SuperviseOptions<'a>,
    events: ChildEvents<'a>,
    results: Vec<ChildResult>,
    running: Vec<Running>,
    kill_at: Option<Instant>,
    cancelled: bool,
}

impl Supervisor<'_> {
    fn start_all(&mut self, specs: &[ChildSpec]) {
        for (index, spec) in specs.iter().enumerate() {
            if interrupt_requested() {
                return;
            }
            match spawn_child(spec) {
                Ok(mut child) => {
                    if self.options.input.is_empty() {
                        child.input = None;
                    }
                    self.running[index] = child;
                    self.results[index].started = true;
                }
                // Later members are not started; earlier ones may already be billed, so they
                // finish.
                Err(error) => {
                    self.results[index].spawn_error = Some(error);
                    return;
                }
            }
        }
    }

    fn signal_live(&self, signal: Signal) {
        for child in self.running.iter().filter_map(Running::live) {
            if let Ok(pid) = i32::try_from(child.id()) {
                // A child that exited in the meantime is still unreaped, so the id is its own.
                let _ = kill(Pid::from_raw(pid), signal);
            }
        }
    }

    fn stop_all(&mut self, abandon_io: bool) {
        self.signal_live(Signal::SIGINT);
        self.kill_at
            .get_or_insert_with(|| Instant::now() + self.options.grace);
        if abandon_io {
            for child in &mut self.running {
                child.input = None;
                child.output = None;
                child.errors = None;
            }
        }
    }

    fn reap(&mut self) {
        for (child, result) in self.running.iter_mut().zip(&mut self.results) {
            if child.reaped {
                continue;
            }
            let Some(process) = &mut child.child else {
                continue;
            };
            match process.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) => {
                    child.reaped = true;
                    result.exit_code = status.code();
                    result.term_signal = status.signal();
                }
                // The child cannot be waited for again, so it is done as far as this
                // supervisor can ever tell.
                Err(_) => child.reaped = true,
            }
        }
    }

    /// Reports each child that has exited with both outputs at EOF; true once all have been.
    fn report_finished(&mut self) -> bool {
        let mut all_reported = true;
        for (index, child) in self.running.iter_mut().enumerate() {
            if !self.results[index].started || child.reported {
                continue;
            }
            if !child.reaped || child.output.is_some() || child.errors.is_some() {
                all_reported = false;
                continue;
            }
            child.reported = true;
            child.deliver_lines(index, &mut self.events, true);
            if let Some(finished) = &mut self.events.finished {
                finished(index, &self.results[index]);
            }
        }
        all_reported
    }

    /// A parent interrupt is forwarded to each child itself, so one sent to this process
    /// alone still reaches them; children still running after the grace period are killed.
    fn check_stop(&mut self) {
        if interrupt_requested() && !self.cancelled {
            self.cancelled = true;
            self.stop_all(false);
        }
        if self
            .kill_at
            .is_some_and(|kill_at| Instant::now() >= kill_at)
        {
            self.signal_live(Signal::SIGKILL);
        }
    }

    fn poll_once(&mut self) {
        let mut watched = Vec::new();
        let mut owners = Vec::new();
        for (index, child) in self.running.iter().enumerate() {
            if let Some(end) = &child.input {
                watched.push(PollFd::new(end.as_fd(), PollFlags::POLLOUT));
                owners.push((index, Pipe::Input));
            }
            if let Some(end) = &child.output {
                watched.push(PollFd::new(end.as_fd(), PollFlags::POLLIN));
                owners.push((index, Pipe::Output));
            }
            if let Some(end) = &child.errors {
                watched.push(PollFd::new(end.as_fd(), PollFlags::POLLIN));
                owners.push((index, Pipe::Errors));
            }
        }
        match poll(&mut watched, PollTimeout::from(POLL_INTERVAL_MS)) {
            Ok(_) | Err(nix::errno::Errno::EINTR) => {}
            Err(_) => {
                drop(watched);
                self.stop_all(true);
                return;
            }
        }
        let ready: Vec<(usize, Pipe)> = watched
            .iter()
            .zip(owners)
            .filter(|(watch, _)| watch.revents().is_some_and(|events| !events.is_empty()))
            .map(|(_, owner)| owner)
            .collect();
        drop(watched);
        for (index, pipe) in ready {
            let child = &mut self.running[index];
            match pipe {
                Pipe::Input => child.feed(self.options.input),
                Pipe::Output => drain(&mut child.output, &mut self.results[index].out),
                Pipe::Errors => {
                    drain(&mut child.errors, &mut child.pending_line);
                    child.deliver_lines(index, &mut self.events, false);
                }
            }
        }
    }
}

/// Starts every child at once with stdin, stdout and stderr on private pipes and multiplexes
/// all of them until each child is reaped. If a child cannot be started, no later child is;
/// the ones already running are left to finish, since their requests may already be billed.
/// When `interrupt_requested()` becomes true, SIGINT is sent to each live child (never to the
/// process group), and any child still running after the grace period is killed. Every started
/// child is reaped exactly once on every path. The flag returned with the results is true
/// when an interrupt stopped the group.
pub fn run_children(
    children: &[ChildSpec],
    options: SuperviseOptions<'_>,
    events: ChildEvents<'_>,
) -> (Vec<ChildResult>, bool) {
    let mut supervisor = Supervisor {
        options,
        events,
        results: vec![ChildResult::default(); children.len()],
        running: children.iter().map(|_| Running::default()).collect(),
        kill_at: None,
        cancelled: false,
    };
    supervisor.start_all(children);
    // Before the first report, so an interrupt during startup both stops the members already
    // running and marks the group cancelled even when none started.
    supervisor.check_stop();
    loop {
        supervisor.reap();
        if supervisor.report_finished() {
            return (supervisor.results, supervisor.cancelled);
        }
        supervisor.check_stop();
        supervisor.poll_once();
    }
}

#[cfg(test)]
mod tests;
