//! `group add`, `group remove`, `group list`, and `-g NAME`: one question asked to every
//! member of a saved group at once.

use std::collections::BTreeMap;

use crate::ask::{prepare, user_turn_bytes};
use crate::cli::AskArgs;
use crate::config::Config;
use crate::error::{Error, Exit, Result, fail};
use crate::fsutil::{FileLock, lock_state_file};
use crate::group::{
    ChildEvents, ChildResult, ChildSpec, MemberOutcome, MemberState, SuperviseOptions,
    group_exit_code, member_session_name, outcome_of_exit, parse_model_list, run_children,
};
use crate::http::Http;
use crate::lookup::{catalog_for, resolve_choice, resolve_choice_with_aliases};
use crate::models::{
    AliasEntry, Catalog, Resolution, load_aliases, normalize_alias, resolve, split_model_choice,
};
use crate::registry::{
    Group, GroupMarker, MAX_GROUP_MEMBERS, load_groups, mark_group_session, read_group_marker,
    update_groups,
};
use crate::session::Session;
use crate::signals::interrupt_requested;
use crate::term::{diagnostic, display_metadata, out, write_stderr, write_stdout};
use crate::time::utc_now_iso;

/// Signals that stop a question; a member they ended was interrupted, not broken.
const STOP_SIGNALS: [i32; 3] = [1, 2, 15];

fn no_group(name: &str) -> Error {
    Error::new(
        Exit::Model,
        format!(
            "no group is named \"{}\"; see `openrouter-cli group list`",
            display_metadata(name)
        ),
    )
}

/// The concrete ids of the members that still resolve, each with the text it was typed as; a
/// retired member has none, so it can neither duplicate another nor block an edit that removes
/// it.
fn resolvable_ids(
    aliases: &BTreeMap<String, AliasEntry>,
    catalog: &Catalog,
    members: &[String],
) -> Vec<(String, String)> {
    let resolved = members.iter().filter_map(|member| {
        let split = split_model_choice(member, &catalog.models).ok()?;
        match resolve(&split.model, &catalog.models, aliases) {
            Resolution::Found(model) => Some((member.clone(), model.id)),
            _ => None,
        }
    });
    resolved.collect()
}

fn refuse_duplicate_models(ids: &[(String, String)]) -> Result<()> {
    for (index, (first, id)) in ids.iter().enumerate() {
        if let Some((second, _)) = ids[index + 1..].iter().find(|(_, other)| other == id) {
            return fail(
                Exit::Usage,
                format!(
                    "\"{}\" and \"{}\" are both {}; a group asks each model once",
                    display_metadata(first),
                    display_metadata(second),
                    display_metadata(id)
                ),
            );
        }
    }
    Ok(())
}

fn member_list_text(group: &Group) -> String {
    display_metadata(&group.members.join(", "))
}

fn written_group(name: &str, group: Option<&Group>) -> String {
    format!(
        "group {name}: {}\n",
        group.map(member_list_text).unwrap_or_default()
    )
}

/// group add NAME "MODEL[,MODEL...]": creates the group or appends; every new member must
/// resolve now, and the whole result is checked under the lock before it is written.
pub fn add(config: &Config, http: &Http<'_>, name: &str, list: &str) -> Result<()> {
    let name = normalize_alias(name);
    if name.is_empty() {
        return fail(Exit::Usage, "the group name has no letters or digits");
    }
    let members = parse_model_list(list)?;
    let catalog = catalog_for(config, http, false)?;
    // One snapshot, so the new members and the duplicate check see the same aliases.
    let aliases = load_aliases(&config.state_dir)?;
    for member in &members {
        resolve_choice_with_aliases(&aliases, &catalog, member)?;
    }
    let written = update_groups(&config.state_dir, |groups| {
        let group = groups.entry(name.clone()).or_default();
        for member in &members {
            if group.members.contains(member) {
                return fail(
                    Exit::Usage,
                    format!(
                        "\"{}\" is already in group {name}",
                        display_metadata(member)
                    ),
                );
            }
            group.members.push(member.clone());
        }
        if group.members.len() > MAX_GROUP_MEMBERS {
            return fail(
                Exit::Usage,
                format!(
                    "a group holds at most {MAX_GROUP_MEMBERS} models; group {name} would have {}",
                    group.members.len()
                ),
            );
        }
        refuse_duplicate_models(&resolvable_ids(&aliases, &catalog, &group.members))?;
        group.saved = utc_now_iso();
        Ok(())
    })?;
    out(&written_group(&name, written.get(&name)));
    Ok(())
}

/// group remove NAME [MODELS]: members match the stored text exactly, with no catalog lookup,
/// so a retired member is removable by what `group list` prints. An explicitly given list
/// that is empty is an error, never "remove the whole group".
pub fn remove(config: &Config, typed_name: &str, list: Option<&str>) -> Result<()> {
    let name = normalize_alias(typed_name);
    let members = list.map(parse_model_list).transpose()?.unwrap_or_default();
    let written = update_groups(&config.state_dir, |groups| {
        let Some(group) = groups.get_mut(&name) else {
            return Err(no_group(typed_name));
        };
        if members.is_empty() {
            groups.remove(&name);
            return Ok(());
        }
        for member in &members {
            let Some(position) = group.members.iter().position(|current| current == member) else {
                return fail(
                    Exit::Model,
                    format!(
                        "\"{}\" is not in group {name}; see `openrouter-cli group list`",
                        display_metadata(member)
                    ),
                );
            };
            group.members.remove(position);
        }
        if group.members.is_empty() {
            groups.remove(&name);
        } else {
            group.saved = utc_now_iso();
        }
        Ok(())
    })?;
    out(&match written.get(&name) {
        Some(group) => written_group(&name, Some(group)),
        None => format!("removed group {name}\n"),
    });
    Ok(())
}

pub fn list(config: &Config) -> Result<()> {
    let groups = load_groups(&config.state_dir)?;
    if groups.is_empty() {
        out("no groups yet; create one with openrouter-cli group add NAME \"MODEL,MODEL\"\n");
        return Ok(());
    }
    let mut text = String::new();
    for (name, group) in &groups {
        text.push_str(&format!(
            "{}: {} (saved {})\n",
            display_metadata(name),
            member_list_text(group),
            display_metadata(&group.saved)
        ));
    }
    out(&text);
    Ok(())
}

/// One member of the group being asked, resolved once in the parent.
struct GroupMember {
    /// As stored in the group.
    typed: String,
    /// The concrete id the child must use.
    model_id: String,
    tag: Option<String>,
    /// Its own session under --session, or empty.
    session: String,
}

impl GroupMember {
    fn selector(&self) -> String {
        match &self.tag {
            Some(tag) => format!("{}:{tag}", self.model_id),
            None => self.model_id.clone(),
        }
    }

    /// A member typed as its exact id would repeat itself, so the resolved form is added only
    /// when it differs from what the user typed.
    fn label(&self) -> String {
        if self.typed == self.model_id {
            return display_metadata(&self.typed);
        }
        format!(
            "{} ({})",
            display_metadata(&self.typed),
            display_metadata(&self.model_id)
        )
    }

    /// The question options this member is asked with.
    fn ask_args(&self, args: &AskArgs) -> AskArgs {
        AskArgs {
            group: String::new(),
            files: Vec::new(),
            model: self.selector(),
            expect_model_id: self.model_id.clone(),
            session: self.session.clone(),
            query: "-".to_owned(),
            ..args.clone()
        }
    }

    /// Shared question options are passed on only when they were given: an omitted --role
    /// must not become an explicit one, which an existing session would refuse.
    fn child_argv(&self, args: &AskArgs) -> Vec<String> {
        let mut argv: Vec<String> = Vec::new();
        let mut push = |items: &[&str]| argv.extend(items.iter().map(|item| (*item).to_owned()));
        push(&[
            "/proc/self/exe",
            "-m",
            &self.selector(),
            "--expect-model-id",
            &self.model_id,
        ]);
        if args.role_given {
            push(&["--role", &args.role]);
        }
        if !args.system.is_empty() {
            push(&["-s", &args.system]);
        }
        if !args.effort.is_empty() {
            push(&["-e", &args.effort]);
        }
        if args.hide_reasoning {
            push(&["--hide-reasoning"]);
        }
        if args.max_output_tokens > 0 {
            push(&["--max-output-tokens", &args.max_output_tokens.to_string()]);
        }
        if !args.privacy.is_empty() {
            push(&["--privacy", &args.privacy]);
        }
        if !args.quantization.is_empty() {
            push(&["--quant", &args.quantization]);
        }
        if !args.service_tier.is_empty() {
            push(&["--service-tier", &args.service_tier]);
        }
        if args.any_provider {
            push(&["--any-provider"]);
        }
        if !self.session.is_empty() {
            push(&["--session", &self.session]);
        }
        push(&["--", "-"]);
        argv
    }
}

/// The group conversation's rules. A first round (no marker) needs every member's session to
/// be unused, so no member adopts an unrelated history or system text. A later round needs the
/// same group, only models from the first round, and history for each member asked.
fn check_group_session(
    config: &Config,
    args: &AskArgs,
    members: &[GroupMember],
    group: &str,
    marker: Option<&GroupMarker>,
) -> Result<()> {
    for member in members {
        let typed = display_metadata(&member.typed);
        if marker.is_some_and(|marker| !marker.models.contains(&member.model_id)) {
            return fail(
                Exit::Usage,
                format!(
                    "member {typed} was not in this conversation's first round; use a new \
                     session name"
                ),
            );
        }
        // Opened and closed here: the child takes the session lock itself.
        let session = Session::open(&config.state_dir, &member.session)?;
        if marker.is_none() && session.exists() {
            return fail(
                Exit::Usage,
                format!(
                    "session {} for member {typed} already exists; use a new session name",
                    member.session
                ),
            );
        }
        if marker.is_some() && (!session.exists() || session.data().history.is_empty()) {
            return fail(
                Exit::Usage,
                format!(
                    "member {typed} has no history in session {}; start a new session name, or \
                     remove the member",
                    args.session
                ),
            );
        }
    }
    if let Some(marker) = marker.filter(|marker| marker.group != group) {
        return fail(
            Exit::Usage,
            format!(
                "session {} belongs to group {}; use a new session name",
                args.session,
                display_metadata(&marker.group)
            ),
        );
    }
    Ok(())
}

fn refuse_tagged_any(args: &AskArgs, members: &[GroupMember]) -> Result<()> {
    let tagged: Vec<&str> = members
        .iter()
        .filter(|member| member.tag.is_some())
        .map(|member| member.typed.as_str())
        .collect();
    if !args.any_provider || tagged.is_empty() {
        return Ok(());
    }
    fail(
        Exit::Usage,
        format!(
            "--any-provider cannot be used with members that name their own provider: {}",
            display_metadata(&tagged.join(", "))
        ),
    )
}

/// Each member's own session under --session NAME; two that would share one are refused.
fn assign_sessions(args: &AskArgs, members: &mut [GroupMember]) -> Result<()> {
    if args.session.is_empty() {
        return Ok(());
    }
    for member in members.iter_mut() {
        member.session = member_session_name(&args.session, &member.model_id)?;
    }
    for (index, first) in members.iter().enumerate() {
        if let Some(second) = members[index + 1..]
            .iter()
            .find(|other| other.session == first.session)
        {
            return fail(
                Exit::Usage,
                format!(
                    "members {} and {} would share session {}; use a shorter session name",
                    display_metadata(&first.typed),
                    display_metadata(&second.typed),
                    first.session
                ),
            );
        }
    }
    Ok(())
}

fn group_members(
    config: &Config,
    http: &Http<'_>,
    args: &AskArgs,
    group: &Group,
) -> Result<Vec<GroupMember>> {
    let catalog = catalog_for(config, http, false)?;
    let mut members = Vec::new();
    for typed in &group.members {
        let choice = resolve_choice(config, &catalog, typed).map_err(|error| {
            let message = format!(
                "group member {}: {}",
                display_metadata(typed),
                error.message
            );
            Error::new(error.code, message)
        })?;
        members.push(GroupMember {
            typed: typed.clone(),
            model_id: choice.model.id,
            tag: choice.tag,
            session: String::new(),
        });
    }
    let ids: Vec<(String, String)> = members
        .iter()
        .map(|member| (member.typed.clone(), member.model_id.clone()))
        .collect();
    refuse_duplicate_models(&ids)?;
    refuse_tagged_any(args, &members)?;
    assign_sessions(args, &mut members)?;
    Ok(members)
}

/// Prepares every member's question as its child will, with the frozen user turn, so effort,
/// input, session and saved-provider problems stop the group before anything is sent.
/// Preparing only reads, checks and builds a request: it sends and commits nothing.
fn dry_run_members(
    args: &AskArgs,
    config: &Config,
    http: &Http<'_>,
    members: &[GroupMember],
    turn: &[u8],
) -> Result<()> {
    for member in members {
        prepare(&member.ask_args(args), config, http, Some(turn)).map_err(|error| {
            let typed = display_metadata(&member.typed);
            Error::new(
                error.code,
                format!("group member {typed}: {}", error.message),
            )
        })?;
    }
    Ok(())
}

/// Holds the group conversation's lock and applies its rules. The marker is read once here
/// and written before the first member is asked, so a round that fails part-way still makes
/// the next one insist on history for every member.
struct GroupConversation {
    _lock: Option<FileLock>,
    marker: Option<GroupMarker>,
}

fn open_group_session(
    config: &Config,
    args: &AskArgs,
    members: &[GroupMember],
    group: &str,
) -> Result<GroupConversation> {
    if args.session.is_empty() {
        return Ok(GroupConversation {
            _lock: None,
            marker: None,
        });
    }
    let lock_name = format!("group-session-{}.lock", args.session);
    let lock = lock_state_file(&config.state_dir, &lock_name, false)?;
    let marker = read_group_marker(&config.state_dir, &args.session)?;
    check_group_session(config, args, members, group, marker.as_ref())?;
    Ok(GroupConversation {
        _lock: Some(lock),
        marker,
    })
}

fn outcome_of(result: &ChildResult, cancelled: bool) -> MemberOutcome {
    if !result.started {
        // Every start failure is a local configuration problem.
        return MemberOutcome {
            state: MemberState::NeverStarted,
            code: Exit::Config.code(),
        };
    }
    match (result.term_signal, result.exit_code) {
        // A stop signal can reach a member before it is ready to record an interrupt; it had
        // sent nothing yet, so it was interrupted, not broken.
        (Some(signal), _) if cancelled && STOP_SIGNALS.contains(&signal) => MemberOutcome {
            state: MemberState::Interrupted,
            code: Exit::Interrupted.code(),
        },
        (Some(signal), _) => MemberOutcome {
            state: MemberState::Crashed,
            code: signal,
        },
        (None, Some(code)) => outcome_of_exit(code),
        (None, None) => MemberOutcome {
            state: MemberState::Crashed,
            code: 0,
        },
    }
}

fn outcome_text(outcome: MemberOutcome, result: &ChildResult, cancelled: bool) -> String {
    match outcome.state {
        MemberState::Complete => "complete".to_owned(),
        MemberState::Incomplete => "incomplete (exit 6, partial answer kept)".to_owned(),
        MemberState::Interrupted => "interrupted (exit 8)".to_owned(),
        MemberState::Crashed => match (result.term_signal, result.exit_code) {
            (Some(signal), _) => format!("crashed (signal {signal})"),
            (None, code) => format!("crashed (exit {})", code.unwrap_or(0)),
        },
        MemberState::NeverStarted => match &result.spawn_error {
            None if cancelled => "not started (interrupted)".to_owned(),
            None => "never started (an earlier member could not be started)".to_owned(),
            Some(error) => format!("never started ({})", error.message),
        },
        MemberState::Failed => format!("failed (exit {})", outcome.code),
    }
}

/// One line per member, then the totals; the exit code follows `group_exit_code`.
fn summarize_group(
    name: &str,
    members: &[GroupMember],
    results: &[ChildResult],
    cancelled: bool,
) -> i32 {
    let mut outcomes = Vec::new();
    let (mut complete, mut incomplete, mut not_started) = (0, 0, 0);
    for (member, result) in members.iter().zip(results) {
        let outcome = outcome_of(result, cancelled);
        match outcome.state {
            MemberState::Complete => complete += 1,
            MemberState::Incomplete => incomplete += 1,
            // A member an interrupt kept from starting did not fail; it was never asked.
            MemberState::NeverStarted if cancelled && result.spawn_error.is_none() => {
                not_started += 1;
            }
            _ => {}
        }
        diagnostic(&format!(
            "openrouter-cli: group {name}: {}: {}",
            member.label(),
            outcome_text(outcome, result, cancelled)
        ));
        outcomes.push(outcome);
    }
    let failed = results.len() - complete - incomplete - not_started;
    let mut totals = format!(
        "openrouter-cli: group {name}: {complete} complete, {incomplete} incomplete, {failed} \
         failed"
    );
    if not_started > 0 {
        totals.push_str(&format!(", {not_started} not started"));
    }
    diagnostic(&totals);
    group_exit_code(&outcomes, cancelled)
}

fn print_member_answer(member: &GroupMember, result: &ChildResult) {
    let mut block = format!(
        "===== {} =====\n{}",
        member.label(),
        String::from_utf8_lossy(&result.out)
    );
    if !block.ends_with('\n') {
        block.push('\n');
    }
    block.push('\n');
    write_stdout(&block);
}

/// -g NAME: every member is checked in this process first (resolution, duplicates, sessions
/// and a dry run), and only then asked, each by its own child process running the ordinary
/// single-model path.
pub fn ask(args: &AskArgs, config: &Config, http: &Http<'_>) -> Result<i32> {
    if !args.model.is_empty() || !args.providers.is_empty() {
        return fail(
            Exit::Usage,
            "-g cannot be combined with -m or -p; members carry their own provider as MODEL:TAG \
             or a saved pin",
        );
    }
    let groups = load_groups(&config.state_dir)?;
    let name = normalize_alias(&args.group);
    let Some(group) = groups.get(&name) else {
        return Err(no_group(&args.group));
    };
    // Freeze attachments once so every member receives exactly the bytes checked in preflight.
    let turn = user_turn_bytes(args, config, config.max_input_bytes)?;
    let members = group_members(config, http, args, group)?;
    let conversation = open_group_session(config, args, &members, &name)?;
    dry_run_members(args, config, http, &members, &turn)?;
    // Nothing has been sent yet, so an interrupt here can still stop the whole group cleanly.
    if interrupt_requested() {
        return fail(Exit::Interrupted, "interrupted; nothing was sent");
    }
    if !args.session.is_empty() && conversation.marker.is_none() {
        let ids: Vec<String> = members
            .iter()
            .map(|member| member.model_id.clone())
            .collect();
        mark_group_session(&config.state_dir, &args.session, &ids, &name)?;
    }

    let children: Vec<ChildSpec> = members
        .iter()
        .map(|member| ChildSpec {
            argv: member.child_argv(args),
        })
        .collect();
    diagnostic(&format!(
        "openrouter-cli: group {name}: asking {} members (one billed call each)",
        members.len()
    ));
    let events = ChildEvents {
        stderr_line: Some(Box::new(|index, line: &[u8]| {
            let typed = display_metadata(&members[index].typed);
            write_stderr(&format!("[{typed}] {}\n", String::from_utf8_lossy(line)));
        })),
        finished: Some(Box::new(|index, result: &ChildResult| {
            print_member_answer(&members[index], result);
        })),
    };
    let options = SuperviseOptions {
        input: &turn,
        ..SuperviseOptions::default()
    };
    let (results, cancelled) = run_children(&children, options, events);
    Ok(summarize_group(&name, &members, &results, cancelled))
}
