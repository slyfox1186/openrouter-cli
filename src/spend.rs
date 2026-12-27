//! `spend`: totals from the cost log, and the lookup of charges that were unknown when their
//! call ended.

use crate::account::format_usd;
use crate::account_commands::{LOGIN_REPLACE_HINT, RETRY_THEN, status_reason};
use crate::ask::cost_log_for;
use crate::auth::percent_encode;
use crate::commands::load_inference_key;
use crate::config::Config;
use crate::costlog::{
    CostLog, SpendQuery, SpendReport, fold_log, format_spend, parse_generation, resolved_record,
};
use crate::error::{Exit, Result, fail};
use crate::http::{Auth, GetOptions, Http, HttpKeys, http_success};
use crate::secret::SecretString;
use crate::term::{diagnostic, display_metadata, out, out_line, report};
use crate::time::{format_iso_utc, unix_now, utc_now_iso};

const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_NOT_FOUND: u16 = 404;
const SECONDS_PER_DAY: i64 = 86_400;
const DATE_LENGTH: usize = "YYYY-MM-DD".len();

/// The ISO cutoff for --since, or empty for all.
fn since_cutoff(since: &str) -> String {
    let days_ago = |days: i64| format_iso_utc(unix_now() - days * SECONDS_PER_DAY);
    match since {
        "today" => utc_now_iso().chars().take(DATE_LENGTH).collect(),
        "7d" => days_ago(7),
        "30d" => days_ago(30),
        _ => String::new(),
    }
}

pub fn cmd_spend(config: &Config, since: &str) -> i32 {
    let contents = match cost_log_for(config).read_snapshot() {
        Ok(contents) => contents,
        Err(error) => return report(&error),
    };
    if contents.is_empty() {
        out_line(&format!(
            "no calls logged yet ({})",
            config.cost_log.display()
        ));
        return Exit::Ok.code();
    }
    let since_iso = since_cutoff(since);
    out(&format_spend(&fold_log(&SpendQuery {
        contents: &contents,
        since_iso: &since_iso,
    })));
    Exit::Ok.code()
}

struct ResolveCandidate {
    call_id: String,
    model: String,
    generation_id: String,
}

fn resolve_candidates(report: SpendReport) -> Vec<ResolveCandidate> {
    report
        .unresolved
        .into_iter()
        .filter(|call| call.cost.is_none())
        .filter_map(|call| {
            Some(ResolveCandidate {
                generation_id: call.generation_id?,
                call_id: call.call_id,
                model: call.model,
            })
        })
        .collect()
}

enum LookupOutcome {
    Resolved,
    Unknown,
    Failed,
    /// OpenRouter refused the key itself, so every later lookup would be refused too.
    KeyRejected,
}

/// One /generation lookup; appends the charge when OpenRouter has one. An error ends the whole
/// command: an interrupt, or a charge that was found and could not be saved.
fn resolve_one(
    http: &Http<'_>,
    cost_log: &CostLog,
    call: &ResolveCandidate,
) -> Result<LookupOutcome> {
    let failed = |reason: &str| {
        diagnostic(&format!("openrouter-cli: {}: {reason}", call.call_id));
        Ok(LookupOutcome::Failed)
    };
    let path = format!("/generation?id={}", percent_encode(&call.generation_id));
    let response = match http.fetch(&path, GetOptions::with_auth(Auth::Inference)) {
        Ok(response) => response,
        Err(error) if error.code == Exit::Interrupted => return Err(error),
        Err(error) => return failed(&error.message),
    };
    if response.status == HTTP_NOT_FOUND {
        return Ok(LookupOutcome::Unknown);
    }
    if response.status == HTTP_UNAUTHORIZED {
        diagnostic(&format!(
            "openrouter-cli: OpenRouter rejected the API key ({}); {RETRY_THEN} \
             `{LOGIN_REPLACE_HINT}`, or correct OPENROUTER_API_KEY if you use it",
            status_reason(&response)
        ));
        return Ok(LookupOutcome::KeyRejected);
    }
    if !http_success(response.status) {
        return failed(&status_reason(&response));
    }
    let stats = match parse_generation(&response.body) {
        Ok(stats) => stats,
        Err(error) => return failed(&error.message),
    };
    let Some(cost) = stats.total_cost else {
        return Ok(LookupOutcome::Unknown);
    };
    if let Err(error) = cost_log.append(&resolved_record(&call.call_id, &stats), None) {
        // An interrupt while waiting for the log lock is a Ctrl-C, not a failed save.
        if error.code == Exit::Interrupted {
            return Err(error);
        }
        return fail(
            Exit::Persist,
            format!("cost log write failed: {}", error.message),
        );
    }
    out_line(&format!(
        "{}  {}  {}",
        display_metadata(&call.call_id),
        display_metadata(&call.model),
        format_usd(cost)
    ));
    Ok(LookupOutcome::Resolved)
}

/// Looks up, oldest first, every logged call whose cost is unknown but whose generation id is
/// known. No cap: the lookups are free, and a fixed batch could starve older calls behind ids
/// that never resolve. Each found charge is appended at once, so Ctrl-C loses nothing, and a
/// closed stdout cannot stop the remaining lookups. A rejected key does stop them: nothing
/// more can be looked up with it, and the calls stay unresolved for the next run.
pub fn cmd_spend_resolve(config: &Config, since: &str) -> i32 {
    let cost_log = cost_log_for(config);
    let contents = match cost_log.read_snapshot() {
        Ok(contents) => contents,
        Err(error) => return report(&error),
    };
    let since_iso = since_cutoff(since);
    let folded = fold_log(&SpendQuery {
        contents: &contents,
        since_iso: &since_iso,
    });
    if !folded.corrupt_lines.is_empty() {
        diagnostic(&format!(
            "openrouter-cli: ignored {} corrupt cost-log records",
            folded.corrupt_lines.len()
        ));
    }
    let candidates = resolve_candidates(folded);
    if candidates.is_empty() {
        out_line("no unresolved calls with a generation id");
        return Exit::Ok.code();
    }
    let key = match load_inference_key(config) {
        Ok(key) => key,
        Err(error) => return report(&error),
    };
    let http = Http::new(
        config,
        HttpKeys {
            inference: key,
            management: SecretString::default(),
        },
    );

    let mut resolved = 0;
    let mut failed = 0;
    let mut still_unknown = Vec::new();
    for call in &candidates {
        match resolve_one(&http, &cost_log, call) {
            Ok(LookupOutcome::Resolved) => resolved += 1,
            Ok(LookupOutcome::Unknown) => still_unknown.push(call.call_id.as_str()),
            Ok(LookupOutcome::Failed) => failed += 1,
            Ok(LookupOutcome::KeyRejected) => {
                failed += 1;
                break;
            }
            Err(error) => return report(&error),
        }
    }
    if !still_unknown.is_empty() {
        out(&format!(
            "no charge yet at OpenRouter: {}\n",
            display_metadata(&still_unknown.join(", "))
        ));
    }
    let not_tried = candidates.len() - resolved - still_unknown.len() - failed;
    let not_tried = if not_tried > 0 {
        format!(", not tried {not_tried}")
    } else {
        String::new()
    };
    out(&format!(
        "resolved {resolved}, still unknown {}, failed {failed}{not_tried}, of {} unresolved \
         calls\n",
        still_unknown.len(),
        candidates.len()
    ));
    if failed > 0 {
        Exit::Api.code()
    } else {
        Exit::Ok.code()
    }
}
