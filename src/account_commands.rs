//! `status` and the `account` commands: read-only views of the keys and the account.

use crate::account::{
    KeyEntry, KeyStatus, MemberEntry, format_activity, format_credits, format_key_status,
    format_keys, format_usd, parse_activity, parse_credits, parse_key_status, parse_keys_page,
    parse_members_page, provider_reason, remaining_credit,
};
use crate::commands::{
    API_KEY_VARIABLE, load_inference_key, load_stored_key, uses_environment_key,
};
use crate::config::Config;
use crate::credentials::{KeyKind, key_stored};
use crate::error::{Error, Exit, Result, fail};
use crate::http::{Auth, GetOptions, Http, HttpKeys, HttpResponse, http_success};
use crate::secret::SecretString;
use crate::signals::interrupt_requested;
use crate::term::{display_metadata, host_name, out, out_line, report};
use crate::time::utc_now_iso;

const HTTP_UNAUTHORIZED: u16 = 401;
const HTTP_FORBIDDEN: u16 = 403;
const HTTP_NOT_FOUND: u16 = 404;
const MAX_PAGES: usize = 50;
const MEMBERS_PAGE_SIZE: usize = 100;
const DATE_LENGTH: usize = "YYYY-MM-DD".len();

pub(crate) const LOGIN_REPLACE_HINT: &str = "openrouter-cli login --replace";
const MANAGEMENT_REPLACE_HINT: &str = "openrouter-cli auth set --management --replace";
/// OpenRouter has answered 401 "User not found." once for a key that worked minutes later, so
/// a single 401 is not proof that the key must be replaced.
pub(crate) const RETRY_THEN: &str = "try again, and if it is rejected again, run";
const MANAGEMENT_KEYS_URL: &str = "https://openrouter.ai/settings/management-keys";
const SEEN_BY_ORGANIZATION: &str = " (as seen by the Management key's organization)";
const NOT_AVAILABLE: &str = "n/a";

fn inference_http(config: &Config, key: SecretString) -> Http<'_> {
    Http::new(
        config,
        HttpKeys {
            inference: key,
            management: SecretString::default(),
        },
    )
}

fn management_http(config: &Config, key: SecretString) -> Http<'_> {
    Http::new(
        config,
        HttpKeys {
            inference: SecretString::default(),
            management: key,
        },
    )
}

/// "HTTP 403" plus OpenRouter's own reason when the body carries one.
pub(crate) fn status_reason(response: &HttpResponse) -> String {
    match provider_reason(&response.body) {
        Some(reason) => format!("HTTP {}: {reason}", response.status),
        None => format!("HTTP {}", response.status),
    }
}

/// GET for the account commands: the 2xx body, or `Exit::Api` naming the endpoint, the status
/// and OpenRouter's reason, with the fix for a refused key.
fn fetch_body(http: &Http<'_>, path: &str, auth: Auth) -> Result<Vec<u8>> {
    let response = http.fetch(path, GetOptions::with_auth(auth))?;
    if http_success(response.status) {
        return Ok(response.body);
    }
    let endpoint = path.split('?').next().unwrap_or(path);
    let status = status_reason(&response);
    let management = auth == Auth::Management;
    if response.status == HTTP_UNAUTHORIZED {
        return fail(
            Exit::Api,
            format!(
                "OpenRouter rejected the {} for GET {endpoint} ({status}); {RETRY_THEN} `{}`{}",
                if management {
                    "stored Management key"
                } else {
                    "API key"
                },
                if management {
                    MANAGEMENT_REPLACE_HINT
                } else {
                    LOGIN_REPLACE_HINT
                },
                if management {
                    ""
                } else {
                    ", or correct OPENROUTER_API_KEY if you use it"
                },
            ),
        );
    }
    // OpenRouter's docs disagree on whether Management keys can be workspace-scoped, so the
    // advice covers both causes instead of declaring the key wrong.
    if response.status == HTTP_FORBIDDEN && management {
        return fail(
            Exit::Api,
            format!(
                "OpenRouter refused the stored Management key for GET {endpoint} ({status}). \
                 If it is not a Management key, or is a workspace key without this permission, \
                 store an account Management key from {MANAGEMENT_KEYS_URL} with \
                 `{MANAGEMENT_REPLACE_HINT}`"
            ),
        );
    }
    fail(Exit::Api, format!("GET {endpoint} failed ({status})"))
}

/// Every page of GET /keys. Nothing is returned unless the listing ended with an empty page,
/// so a partial list is never printed as if it were complete.
fn fetch_all_keys(http: &Http<'_>) -> Result<Vec<KeyEntry>> {
    let mut keys = Vec::new();
    for _ in 0..MAX_PAGES {
        let path = format!(
            "/keys?include_disabled=true&include_expired=true&offset={}",
            keys.len()
        );
        let rows = parse_keys_page(fetch_body(http, &path, Auth::Management)?)?;
        if rows.is_empty() {
            return Ok(keys);
        }
        keys.extend(rows);
    }
    fail(
        Exit::Api,
        format!("GET /keys did not finish within {MAX_PAGES} pages; no keys printed"),
    )
}

fn text_or(text: Option<&String>, fallback: &str) -> String {
    text.map_or_else(|| fallback.to_owned(), |text| display_metadata(text))
}

fn usd_or(amount: Option<f64>, fallback: &str) -> String {
    amount.map_or_else(|| fallback.to_owned(), format_usd)
}

fn print_key_lines(status: &KeyStatus) {
    out_line("logged in: yes");
    out_line(&format!(
        "key creator: {}",
        text_or(status.creator_user_id.as_ref(), NOT_AVAILABLE)
    ));
    match &status.organization_id {
        Some(organization) => {
            out_line(&format!(
                "owner: organization {}",
                display_metadata(organization)
            ));
        }
        None => {
            out_line("owner: individual account");
        }
    }
    out_line(&format!(
        "workspace: {}",
        text_or(status.workspace_id.as_ref(), NOT_AVAILABLE)
    ));
    out_line(&format!("key label: {}", display_metadata(&status.label)));
    out_line(&format!(
        "key expires: {}",
        text_or(status.expires_at.as_ref(), "never")
    ));
    out_line(&format!(
        "free tier: {}",
        if status.is_free_tier { "yes" } else { "no" }
    ));
    out_line(&format!(
        "usage today: {}",
        usd_or(status.usage_daily, NOT_AVAILABLE)
    ));
    out_line(&format!(
        "usage this week: {}",
        usd_or(status.usage_weekly, NOT_AVAILABLE)
    ));
    out_line(&format!(
        "usage this month: {}",
        usd_or(status.usage_monthly, NOT_AVAILABLE)
    ));
    out_line(&format!(
        "usage total: {}",
        usd_or(status.usage, NOT_AVAILABLE)
    ));
    // No limit means nothing remains to count down, so all three lines say "none".
    out_line(&format!("limit: {}", usd_or(status.limit, "none")));
    let remaining = match status.limit {
        Some(_) => usd_or(status.limit_remaining, NOT_AVAILABLE),
        None => "none".to_owned(),
    };
    out_line(&format!("limit remaining: {remaining}"));
    out_line(&format!(
        "limit reset: {}",
        text_or(status.limit_reset.as_ref(), "none")
    ));
}

struct LoginOutcome {
    code: i32,
    /// Set only when GET /key answered; the members lookup needs its creator id.
    status: Option<KeyStatus>,
}

fn failed_login(code: i32) -> LoginOutcome {
    LoginOutcome { code, status: None }
}

fn show_login(config: &Config) -> LoginOutcome {
    let from_environment = match uses_environment_key(config) {
        Ok(from_environment) => from_environment,
        Err(error) => return failed_login(report(&error)),
    };
    let present = match key_stored(&config.state_dir, KeyKind::Inference) {
        Ok(present) => present,
        Err(error) => return failed_login(report(&error)),
    };
    if from_environment {
        out_line(&format!("API key: from {API_KEY_VARIABLE}"));
    } else if !present {
        out_line(&format!(
            "logged in: no (run `openrouter-cli login`, or set {API_KEY_VARIABLE})"
        ));
        return failed_login(Exit::Ok.code());
    }
    let key = match load_inference_key(config) {
        Ok(key) => key,
        Err(error) => return failed_login(report(&error)),
    };
    let http = inference_http(config, key);
    let response = match http.fetch("/key", GetOptions::with_auth(Auth::Inference)) {
        Ok(response) => response,
        Err(error) => {
            // An interrupted request ends `status` at once: no further lines, exit 8.
            if error.code != Exit::Interrupted {
                out_line(&format!(
                    "logged in: unknown (lookup failed: {})",
                    error.message
                ));
            }
            return failed_login(error.code.code());
        }
    };
    if response.status == HTTP_UNAUTHORIZED {
        out_line(&format!(
            "logged in: key rejected; {RETRY_THEN} {LOGIN_REPLACE_HINT}, or correct \
             {API_KEY_VARIABLE} if you use it"
        ));
        return failed_login(Exit::Api.code());
    }
    if !http_success(response.status) {
        out_line(&format!(
            "logged in: unknown (lookup failed: {})",
            status_reason(&response)
        ));
        return failed_login(Exit::Api.code());
    }
    match parse_key_status(&response.body) {
        Ok(status) => {
            print_key_lines(&status);
            LoginOutcome {
                code: Exit::Ok.code(),
                status: Some(status),
            }
        }
        Err(error) => {
            out_line(&format!(
                "logged in: unknown (lookup failed: {})",
                error.message
            ));
            failed_login(Exit::Api.code())
        }
    }
}

fn full_name(member: &MemberEntry) -> String {
    let first = member.first_name.as_deref().unwrap_or_default();
    let last = member.last_name.as_deref().unwrap_or_default();
    match (first.is_empty(), last.is_empty()) {
        (true, true) => NOT_AVAILABLE.to_owned(),
        (false, false) => format!("{first} {last}"),
        _ => format!("{first}{last}"),
    }
}

fn print_member(member: &MemberEntry) {
    out_line(&format!(
        "email: {}{SEEN_BY_ORGANIZATION}",
        display_metadata(&member.email)
    ));
    out_line(&format!(
        "name: {}{SEEN_BY_ORGANIZATION}",
        display_metadata(&full_name(member))
    ));
    out_line(&format!(
        "role: {}{SEEN_BY_ORGANIZATION}",
        display_metadata(&member.role)
    ));
}

fn print_management_rejected() -> i32 {
    out_line(&format!(
        "management key: stored but rejected; {RETRY_THEN} {MANAGEMENT_REPLACE_HINT}"
    ));
    Exit::Api.code()
}

fn print_email_lookup_failed(reason: &str) -> i32 {
    out_line(&format!("email: lookup failed ({reason})"));
    Exit::Api.code()
}

/// Pages GET /organization/members for the key's creator. Only an explicit "no access" (403,
/// 404) or a complete listing without a match is "not available"; anything that stopped the
/// search early is "lookup failed", never reported as no match.
fn show_creator(http: &Http<'_>, creator_id: &str) -> i32 {
    let mut offset = 0;
    for _ in 0..MAX_PAGES {
        let path = format!("/organization/members?limit={MEMBERS_PAGE_SIZE}&offset={offset}");
        let response = match http.fetch(&path, GetOptions::with_auth(Auth::Management)) {
            Ok(response) => response,
            Err(error) if error.code == Exit::Interrupted => return Exit::Interrupted.code(),
            Err(error) => {
                return print_email_lookup_failed(&error.message).max(error.code.code());
            }
        };
        match response.status {
            HTTP_UNAUTHORIZED => return print_management_rejected(),
            HTTP_FORBIDDEN | HTTP_NOT_FOUND => {
                out_line("email: not available");
                return Exit::Ok.code();
            }
            status if !http_success(status) => {
                return print_email_lookup_failed(&status_reason(&response));
            }
            _ => {}
        }
        let members = match parse_members_page(&response.body) {
            Ok(members) => members,
            Err(error) => return print_email_lookup_failed(&error.message),
        };
        if members.is_empty() {
            out_line("email: not available");
            return Exit::Ok.code();
        }
        if let Some(member) = members.iter().find(|member| member.id == creator_id) {
            print_member(member);
            return Exit::Ok.code();
        }
        offset += members.len();
    }
    print_email_lookup_failed(&format!(
        "no match in the first {MAX_PAGES} pages of GET /organization/members"
    ))
}

fn show_management(config: &Config, login: Option<&KeyStatus>) -> i32 {
    match key_stored(&config.state_dir, KeyKind::Management) {
        Ok(true) => {}
        Ok(false) => {
            out_line(
                "management key: not stored (add one with openrouter-cli auth set --management \
                 to see credits, email and name)",
            );
            return Exit::Ok.code();
        }
        Err(error) => return report(&error),
    }
    let key = match load_stored_key(config, KeyKind::Management) {
        Ok(key) => key,
        Err(error) => return report(&error),
    };
    let http = management_http(config, key);
    let failed = |reason: &str| {
        out_line(&format!(
            "management key: stored (credits lookup failed: {reason})"
        ));
        Exit::Api.code()
    };
    let response = match http.fetch("/credits", GetOptions::with_auth(Auth::Management)) {
        Ok(response) => response,
        Err(error) => {
            if error.code != Exit::Interrupted {
                failed(&error.message);
            }
            return error.code.code();
        }
    };
    if response.status == HTTP_UNAUTHORIZED {
        return print_management_rejected();
    }
    if !http_success(response.status) {
        return failed(&status_reason(&response));
    }
    let credits = match parse_credits(&response.body) {
        Ok(credits) => credits,
        Err(error) => return failed(&error.message),
    };
    out_line("management key: stored");
    out_line(&format!(
        "credits remaining (Management key's account): {}",
        format_usd(remaining_credit(&credits))
    ));
    match login.map(|login| &login.creator_user_id) {
        None => Exit::Ok.code(),
        Some(None) => {
            out_line("email: not available (the key has no creator id)");
            Exit::Ok.code()
        }
        Some(Some(creator_id)) => show_creator(&http, creator_id),
    }
}

pub fn cmd_status(config: &Config) -> i32 {
    if !uses_environment_key(config).unwrap_or(false) {
        out_line(&format!(
            "credentials: systemd-creds --user on {}",
            host_name()
        ));
    }
    let login = show_login(config);
    if login.code == Exit::Interrupted.code() || interrupt_requested() {
        return Exit::Interrupted.code();
    }
    let management = show_management(config, login.status.as_ref());
    // Exit codes are ordered by severity (config 7 over api 5 over ok 0), so the highest wins.
    login.code.max(management)
}

fn shown(text: Result<String>) -> i32 {
    match text {
        Ok(text) => {
            out(&text);
            Exit::Ok.code()
        }
        Err(error) => report(&error),
    }
}

pub fn cmd_account_balance(config: &Config) -> i32 {
    shown(load_inference_key(config).and_then(|key| {
        let http = inference_http(config, key);
        let status = parse_key_status(fetch_body(&http, "/key", Auth::Inference)?)?;
        Ok(format_key_status(&status))
    }))
}

fn with_management<T>(
    config: &Config,
    view: impl FnOnce(&Http<'_>) -> Result<T>,
) -> std::result::Result<T, Error> {
    let key = load_stored_key(config, KeyKind::Management)?;
    view(&management_http(config, key))
}

pub fn cmd_account_keys(config: &Config) -> i32 {
    shown(with_management(config, |http| {
        Ok(format_keys(&fetch_all_keys(http)?))
    }))
}

pub fn cmd_account_credits(config: &Config) -> i32 {
    shown(with_management(config, |http| {
        let credits = parse_credits(fetch_body(http, "/credits", Auth::Management)?)?;
        Ok(format_credits(&credits))
    }))
}

pub fn cmd_account_activity(config: &Config, days: i32) -> i32 {
    shown(with_management(config, |http| {
        let rows = parse_activity(fetch_body(http, "/activity", Auth::Management)?)?;
        let today: String = utc_now_iso().chars().take(DATE_LENGTH).collect();
        Ok(format_activity(&rows, days, &today))
    }))
}
