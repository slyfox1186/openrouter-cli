use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;

const SETTINGS_LINE: &str = "OPENROUTER_CLI_APP_TITLE=openrouter-cli\n";
const SECRET_MARKER: &str = "secret-value";
const OWNER_READ_WRITE: u32 = 0o600;
const WORLD_READABLE: u32 = 0o644;

const DEFAULT_CATALOG_TTL_HOURS: u32 = 24;
const DEFAULT_IDLE_TIMEOUT_SECONDS: u32 = 300;
const DEFAULT_TOTAL_TIMEOUT_SECONDS: u32 = 3_600;
const DEFAULT_MAX_FILE_BYTES: usize = 1_048_576;
const DEFAULT_MAX_INPUT_BYTES: usize = 4_194_304;

struct Dir {
    temp: TempDir,
}

impl Dir {
    fn new() -> Self {
        Self {
            temp: tempfile::tempdir().expect("temporary directory"),
        }
    }

    fn path(&self) -> &Path {
        self.temp.path()
    }

    fn env_file(&self) -> PathBuf {
        self.path().join(".env")
    }

    fn user_home(&self) -> PathBuf {
        self.path().join("user")
    }
}

fn write_file(file: &Path, text: &str, mode: u32) {
    fs::write(file, text).expect("write file");
    fs::set_permissions(file, Permissions::from_mode(mode)).expect("set mode");
}

fn load_existing(dir: &Dir) -> Result<Config> {
    load_config(
        Some(dir.path()),
        &dir.user_home(),
        Path::new(""),
        Path::new(""),
    )
}

fn load(dir: &Dir, env_text: &str) -> Result<Config> {
    write_file(&dir.env_file(), env_text, OWNER_READ_WRITE);
    load_existing(dir)
}

fn load_ok(dir: &Dir, env_text: &str) -> Config {
    match load(dir, env_text) {
        Ok(config) => config,
        Err(error) => panic!("{env_text:?} was refused: {}", error.message),
    }
}

fn load_error(dir: &Dir, env_text: &str) -> Error {
    let Err(error) = load(dir, env_text) else {
        panic!("{env_text:?} was accepted");
    };
    assert_eq!(error.code, Exit::Config);
    error
}

fn is_key_at(key: &PlaintextKey, name: &str, line: usize) -> bool {
    key.name == name && key.line == line
}

fn base_url_env(url: &str) -> String {
    format!("{SETTINGS_LINE}OPENROUTER_CLI_BASE_URL={url}\n")
}

#[test]
fn xdg_defaults_need_no_checkout_and_create_no_directories() {
    let dir = Dir::new();
    let state = dir.path().join("state");
    let config_home = dir.path().join("config");
    let config = load_config(None, Path::new(""), &state, &config_home).expect("XDG defaults");
    assert_eq!(
        config.env_file,
        dir.path().join("config/openrouter-cli/config.env")
    );
    assert_eq!(config.state_dir, dir.path().join("state/openrouter-cli"));
    assert_eq!(config.cost_log, config.state_dir.join("costs.jsonl"));
    assert_eq!(config.home, None);
    assert!(!state.exists());
    assert!(!config_home.exists());
    assert!(
        load_config(
            Some(Path::new("relative")),
            dir.path(),
            Path::new(""),
            Path::new("")
        )
        .is_err()
    );
    let fallback = load_config(
        None,
        dir.path(),
        Path::new("relative"),
        Path::new("relative"),
    )
    .expect("HOME");
    assert_eq!(
        fallback.env_file,
        dir.path().join(".config/openrouter-cli/config.env")
    );
    assert_eq!(
        fallback.state_dir,
        dir.path().join(".local/state/openrouter-cli")
    );
}

#[test]
fn an_empty_home_override_means_xdg_storage() {
    let dir = Dir::new();
    let config = load_config(
        Some(Path::new("")),
        dir.path(),
        Path::new(""),
        Path::new(""),
    )
    .expect("empty override");
    assert_eq!(config.home, None);
    assert_eq!(
        config.env_file,
        dir.path().join(".config/openrouter-cli/config.env")
    );
}

#[test]
fn parsed_urls_reject_authority_confusion_and_header_controls() {
    let dir = Dir::new();
    for url in [
        "https://",
        "https:///",
        "https://user@host/api",
        "http://localhost:80@evil.example/api",
        "https://host/?",
        "https://host/#",
        "https://host:bad/api",
        "http://127.1/api",
        "http://2130706433/api",
    ] {
        assert!(
            load(&dir, &format!("OPENROUTER_CLI_BASE_URL={url}\n")).is_err(),
            "{url}"
        );
    }
    assert!(load(&dir, "OPENROUTER_CLI_APP_TITLE=bad\tvalue\n").is_err());
    let valid = load_ok(&dir, "OPENROUTER_CLI_BASE_URL=https://example.com/api///\n");
    assert_eq!(valid.base_url, "https://example.com/api");
}

#[test]
fn parse_env_handles_quotes_comments_blanks_and_whitespace() {
    let values = parse_env(
        "# comment\n\
         \n   \n  # indented comment\n\
         PLAIN=1\n\
         SPACED = two words \n\
         SINGLE='single quoted'\n\
         DOUBLE=\"double quoted\"\n\
         MISMATCHED='open\"\n\
         EMPTY=\n\
         EMPTY_QUOTES=\"\"\n\
         WITH_EQUALS=a=b\n\
         CRLF=windows\r\n\
         _UNDER_9=x",
    )
    .expect("valid settings");
    assert_eq!(values.len(), 10);
    assert_eq!(values["PLAIN"], "1");
    assert_eq!(values["SPACED"], "two words");
    assert_eq!(values["SINGLE"], "single quoted");
    assert_eq!(values["DOUBLE"], "double quoted");
    assert_eq!(values["MISMATCHED"], "'open\"");
    assert_eq!(values["EMPTY"], "");
    assert_eq!(values["EMPTY_QUOTES"], "");
    assert_eq!(values["WITH_EQUALS"], "a=b");
    assert_eq!(values["CRLF"], "windows");
    assert_eq!(values["_UNDER_9"], "x");
}

#[test]
fn parse_env_accepts_empty_input() {
    assert!(parse_env("").expect("empty input").is_empty());
}

#[test]
fn parse_env_later_duplicate_wins() {
    assert_eq!(
        parse_env("KEY=first\nKEY=second\n").expect("duplicates")["KEY"],
        "second"
    );
}

#[test]
fn parse_env_keeps_a_lone_quote_and_unicode_values() {
    let values = parse_env("QUOTE=\"\nTEXT='caf\u{e9}'\n").expect("valid settings");
    assert_eq!(values["QUOTE"], "\"");
    assert_eq!(values["TEXT"], "caf\u{e9}");
}

#[test]
fn malformed_line_names_the_line_number_never_the_value() {
    let error = parse_env("GOOD=1\n\nsk-or-v1-leaked-secret\n").expect_err("malformed");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains("line 3"), "{}", error.message);
    assert!(
        !error.message.contains("leaked-secret"),
        "{}",
        error.message
    );
}

#[test]
fn invalid_key_names_are_rejected_without_echoing_the_line() {
    for line in [
        "lower=hidden-value",
        "1START=hidden-value",
        "BAD-KEY=hidden-value",
        "=hidden-value",
    ] {
        let error = parse_env(&format!("OK=1\n{line}\n")).expect_err(line);
        assert_eq!(error.code, Exit::Config, "{line}");
        assert!(
            error.message.contains("line 2"),
            "{line}: {}",
            error.message
        );
        assert!(
            !error.message.contains("hidden-value"),
            "{line}: {}",
            error.message
        );
    }
}

#[test]
fn defaults_with_an_empty_env_file() {
    let dir = Dir::new();
    let config = load_ok(&dir, "");
    assert_eq!(config.base_url, "https://openrouter.ai/api/v1");
    assert!(config.app_referer.is_empty());
    assert_eq!(config.app_title, "openrouter-cli");
    assert_eq!(config.app_categories, "cli-agent");
    assert_eq!(config.default_effort, "high");
    assert_eq!(DEFAULT_MAX_OUTPUT_TOKENS, 64_000);
    assert_eq!(config.max_output_tokens, DEFAULT_MAX_OUTPUT_TOKENS);
    assert_eq!(config.privacy, Privacy::Zdr);
    assert_eq!(config.catalog_ttl_hours, DEFAULT_CATALOG_TTL_HOURS);
    assert_eq!(config.idle_timeout_seconds, DEFAULT_IDLE_TIMEOUT_SECONDS);
    assert_eq!(config.total_timeout_seconds, DEFAULT_TOTAL_TIMEOUT_SECONDS);
    assert_eq!(config.max_file_bytes, DEFAULT_MAX_FILE_BYTES);
    assert_eq!(config.max_input_bytes, DEFAULT_MAX_INPUT_BYTES);
    assert_eq!(config.home.as_deref(), Some(dir.path()));
    assert_eq!(config.state_dir, dir.path().join("state"));
    assert_eq!(
        config.cost_log,
        dir.user_home()
            .join(".local/state/openrouter-cli/costs.jsonl")
    );
    assert!(config.plaintext_keys.is_empty());
    assert!(!config.state_dir.exists());
}

#[test]
fn every_setting_can_be_overridden_and_unknown_keys_are_ignored() {
    let dir = Dir::new();
    let config = load_ok(
        &dir,
        "OPENROUTER_CLI_BASE_URL=https://eu.openrouter.ai/api/v1/\n\
         OPENROUTER_CLI_APP_REFERER=https://example.com\n\
         OPENROUTER_CLI_APP_TITLE='My Tool'\n\
         OPENROUTER_CLI_APP_CATEGORIES=cli-agent,review\n\
         OPENROUTER_CLI_DEFAULT_EFFORT=medium\n\
         OPENROUTER_CLI_MAX_OUTPUT_TOKENS=1000\n\
         OPENROUTER_CLI_PRIVACY=no-training\n\
         OPENROUTER_CLI_CATALOG_TTL_HOURS=12\n\
         OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS=60\n\
         OPENROUTER_CLI_TOTAL_TIMEOUT_SECONDS=600\n\
         OPENROUTER_CLI_MAX_FILE_BYTES=2048\n\
         OPENROUTER_CLI_MAX_INPUT_BYTES=8192\n\
         UNRELATED_SETTING=whatever\n",
    );
    assert_eq!(config.base_url, "https://eu.openrouter.ai/api/v1");
    assert_eq!(config.app_referer, "https://example.com");
    assert_eq!(config.app_title, "My Tool");
    assert_eq!(config.app_categories, "cli-agent,review");
    assert_eq!(config.default_effort, "medium");
    assert_eq!(config.max_output_tokens, 1_000);
    assert_eq!(config.privacy, Privacy::NoTraining);
    assert_eq!(config.catalog_ttl_hours, 12);
    assert_eq!(config.idle_timeout_seconds, 60);
    assert_eq!(config.total_timeout_seconds, 600);
    assert_eq!(config.max_file_bytes, 2_048);
    assert_eq!(config.max_input_bytes, 8_192);
}

#[test]
fn empty_setting_values_select_the_defaults() {
    let dir = Dir::new();
    let config = load_ok(
        &dir,
        &format!(
            "{SETTINGS_LINE}OPENROUTER_CLI_MAX_OUTPUT_TOKENS=\n\
             OPENROUTER_CLI_PRIVACY=\n\
             OPENROUTER_CLI_APP_TITLE=\n"
        ),
    );
    assert_eq!(config.max_output_tokens, DEFAULT_MAX_OUTPUT_TOKENS);
    assert_eq!(config.privacy, Privacy::Zdr);
    assert_eq!(config.app_title, "openrouter-cli");
}

#[test]
fn env_file_readable_by_group_or_others_is_rejected() {
    let dir = Dir::new();
    write_file(&dir.env_file(), SETTINGS_LINE, WORLD_READABLE);
    let error = load_existing(&dir).expect_err("shared settings");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error
            .message
            .contains(&dir.env_file().display().to_string()),
        "{}",
        error.message
    );
    assert!(error.message.contains("chmod 600"), "{}", error.message);
}

#[test]
fn symlinked_env_file_is_rejected() {
    let dir = Dir::new();
    let target = dir.path().join("real.env");
    write_file(&target, SETTINGS_LINE, OWNER_READ_WRITE);
    std::os::unix::fs::symlink(&target, dir.env_file()).expect("symlink");
    let error = load_existing(&dir).expect_err("symlinked settings");
    assert_eq!(error.code, Exit::Config);
    assert!(
        error
            .message
            .contains(&dir.env_file().display().to_string()),
        "{}",
        error.message
    );
    assert!(error.message.contains("symlink"), "{}", error.message);
}

#[test]
fn missing_env_file_gives_every_default() {
    let dir = Dir::new();
    let config = load_existing(&dir).expect("missing settings");
    assert_eq!(config.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(config.privacy, Privacy::Zdr);
    assert_eq!(config.max_output_tokens, DEFAULT_MAX_OUTPUT_TOKENS);
    assert_eq!(config.max_input_bytes, DEFAULT_MAX_INPUT_BYTES);
    assert_eq!(config.home.as_deref(), Some(dir.path()));
    assert_eq!(config.state_dir, dir.path().join("state"));
    assert_eq!(
        config.cost_log,
        dir.user_home()
            .join(".local/state/openrouter-cli/costs.jsonl")
    );
    assert!(config.plaintext_keys.is_empty());
}

#[test]
fn a_directory_in_place_of_the_env_file_is_rejected() {
    let dir = Dir::new();
    fs::create_dir(dir.env_file()).expect("directory");
    fs::set_permissions(dir.env_file(), Permissions::from_mode(0o700)).expect("set mode");
    let error = load_existing(&dir).expect_err("directory");
    assert_eq!(error.code, Exit::Config);
}

#[test]
fn a_settings_file_that_is_not_utf8_is_rejected() {
    let dir = Dir::new();
    fs::write(dir.env_file(), b"OPENROUTER_CLI_APP_TITLE=\xff\n").expect("write file");
    fs::set_permissions(dir.env_file(), Permissions::from_mode(OWNER_READ_WRITE)).expect("mode");
    let error = load_existing(&dir).expect_err("not UTF-8");
    assert_eq!(error.code, Exit::Config);
    assert!(error.message.contains("UTF-8"), "{}", error.message);
}

#[test]
fn plaintext_keys_are_found_by_name_and_line_never_by_value() {
    let keys = find_plaintext_keys(
        "# OPENROUTER_API_KEY=commented-secret-value\n\
         OPENROUTER_API_KEY=unquoted-secret-value\n\
         OPENROUTER_API_KEY=\"quoted-secret-value\"\n  \
         OPENROUTER_MANAGEMENT_KEY = 'management-secret-value'\n\
         OPENROUTER_API_KEY=''\n\
         OPENROUTER_MANAGEMENT_KEY=\n\
         OTHER_KEY=other-secret-value\n",
    );
    assert_eq!(keys.len(), 3);
    assert!(is_key_at(&keys[0], "OPENROUTER_API_KEY", 2));
    assert!(is_key_at(&keys[1], "OPENROUTER_API_KEY", 3));
    assert!(is_key_at(&keys[2], "OPENROUTER_MANAGEMENT_KEY", 4));
    assert!(keys.iter().all(|key| !key.name.contains(SECRET_MARKER)));
}

#[test]
fn a_plaintext_key_followed_by_an_empty_duplicate_is_still_found() {
    let keys = find_plaintext_keys("OPENROUTER_API_KEY=first-secret-value\nOPENROUTER_API_KEY=\n");
    assert_eq!(keys.len(), 1);
    assert!(is_key_at(&keys[0], "OPENROUTER_API_KEY", 1));
}

#[test]
fn plaintext_scan_skips_malformed_lines_and_finds_nothing_in_a_clean_file() {
    let keys = find_plaintext_keys("not a setting\nOPENROUTER_API_KEY=late-secret-value\n");
    assert_eq!(keys.len(), 1);
    assert!(is_key_at(&keys[0], "OPENROUTER_API_KEY", 2));
    assert!(find_plaintext_keys(SETTINGS_LINE).is_empty());
    assert!(find_plaintext_keys("").is_empty());
}

#[test]
fn load_config_reports_plaintext_keys_without_failing_or_keeping_values() {
    let dir = Dir::new();
    let config = load_ok(
        &dir,
        &format!(
            "{SETTINGS_LINE}OPENROUTER_API_KEY=loaded-secret-value\n\
             OPENROUTER_MANAGEMENT_KEY=\"managed-secret-value\"\n"
        ),
    );
    assert_eq!(config.plaintext_keys.len(), 2);
    assert!(is_key_at(
        &config.plaintext_keys[0],
        "OPENROUTER_API_KEY",
        2
    ));
    assert!(is_key_at(
        &config.plaintext_keys[1],
        "OPENROUTER_MANAGEMENT_KEY",
        3
    ));
    for field in [
        &config.base_url,
        &config.app_referer,
        &config.app_title,
        &config.app_categories,
        &config.default_effort,
    ] {
        assert!(!field.contains(SECRET_MARKER), "{field}");
    }
}

#[test]
fn malformed_env_line_is_reported_with_the_path_and_line() {
    let dir = Dir::new();
    let error = load_error(&dir, &format!("{SETTINGS_LINE}not-a-setting\n"));
    assert!(
        error
            .message
            .contains(&dir.env_file().display().to_string()),
        "{}",
        error.message
    );
    assert!(error.message.contains("line 2"), "{}", error.message);
    assert!(
        !error.message.contains("not-a-setting"),
        "{}",
        error.message
    );
}

#[test]
fn bad_numbers_name_the_key_never_the_value() {
    let dir = Dir::new();
    for value in [
        "abc",
        "0",
        "-5",
        "12abc",
        "1.5",
        "+7",
        "99999999999999999999999",
    ] {
        let error = load_error(
            &dir,
            &format!("{SETTINGS_LINE}OPENROUTER_CLI_MAX_OUTPUT_TOKENS={value}\n"),
        );
        assert!(
            error.message.contains("OPENROUTER_CLI_MAX_OUTPUT_TOKENS"),
            "{value}"
        );
        assert!(!error.message.contains(&format!("={value}")), "{value}");
    }
    let overflow = load_error(
        &dir,
        &format!("{SETTINGS_LINE}OPENROUTER_CLI_CATALOG_TTL_HOURS=4294967296\n"),
    );
    assert!(
        overflow
            .message
            .contains("OPENROUTER_CLI_CATALOG_TTL_HOURS")
    );
    let negative_size = load_error(
        &dir,
        &format!("{SETTINGS_LINE}OPENROUTER_CLI_MAX_FILE_BYTES=-1\n"),
    );
    assert!(
        negative_size
            .message
            .contains("OPENROUTER_CLI_MAX_FILE_BYTES")
    );
}

#[test]
fn numbers_take_the_full_range_of_their_type_and_leading_zeros() {
    let dir = Dir::new();
    let config = load_ok(
        &dir,
        "OPENROUTER_CLI_CATALOG_TTL_HOURS=2147483647\n\
         OPENROUTER_CLI_MAX_OUTPUT_TOKENS=007\n",
    );
    assert_eq!(config.catalog_ttl_hours, 2_147_483_647);
    assert_eq!(config.max_output_tokens, 7);
    let error = load_error(&dir, "OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS=2147483648\n");
    assert_eq!(
        error.message,
        format!(
            "{}: OPENROUTER_CLI_IDLE_TIMEOUT_SECONDS must be a positive whole number",
            dir.env_file().display()
        )
    );
}

#[test]
fn privacy_values() {
    let dir = Dir::new();
    let privacy = |value: &str| format!("{SETTINGS_LINE}OPENROUTER_CLI_PRIVACY={value}\n");
    assert_eq!(load_ok(&dir, &privacy("zdr")).privacy, Privacy::Zdr);
    assert_eq!(
        load_ok(&dir, &privacy("no-training")).privacy,
        Privacy::NoTraining
    );
    let error = load_error(&dir, &privacy("off"));
    assert!(
        error.message.contains("OPENROUTER_CLI_PRIVACY"),
        "{}",
        error.message
    );
}

#[test]
fn base_url_validation() {
    let dir = Dir::new();
    let base_url = |url: &str| load_ok(&dir, &base_url_env(url)).base_url;
    assert_eq!(
        base_url("https://openrouter.ai/api/v1//"),
        "https://openrouter.ai/api/v1"
    );
    assert_eq!(
        base_url("http://127.0.0.1:8080/api/v1/"),
        "http://127.0.0.1:8080/api/v1"
    );
    assert_eq!(base_url("http://localhost:9000"), "http://localhost:9000");
    assert_eq!(base_url("http://localhost"), "http://localhost");

    for url in [
        "http://openrouter.ai/api/v1",
        "http://localhost.example.com/api",
        "http://127.0.0.1.example.com",
        "https://",
        "ftp://openrouter.ai",
        "openrouter.ai",
    ] {
        let error = load_error(&dir, &base_url_env(url));
        assert!(
            error.message.contains("OPENROUTER_CLI_BASE_URL"),
            "{url}: {}",
            error.message
        );
    }
}

#[test]
fn base_url_keeps_what_was_written_apart_from_its_standard_spelling() {
    for (written, stored) in [
        ("https://host:443/api", "https://host:443/api"),
        ("https://host:00443", "https://host:443"),
        ("http://localhost:80/api", "http://localhost:80/api"),
        ("http://127.0.0.1:/api", "http://127.0.0.1/api"),
        (
            "https://HOST.Example.COM/API/",
            "https://HOST.Example.COM/API",
        ),
        ("HTTPS://host/api", "https://host/api"),
        ("https://host/a%20b/%2Fc", "https://host/a%20b/%2Fc"),
        ("https://host/a|b[c]", "https://host/a|b[c]"),
        ("https://host_name./~user", "https://host_name./~user"),
        ("https://[0:0:0:0:0:0:0:1]/a", "https://[::1]/a"),
        (
            "https://[2001:DB8::1]:8443/a",
            "https://[2001:db8::1]:8443/a",
        ),
        ("https://[::FFFF:1.2.3.4]/a", "https://[::ffff:1.2.3.4]/a"),
        ("https://host//api", "https://host//api"),
    ] {
        assert_eq!(parse_base_url(written).as_deref(), Ok(stored), "{written}");
    }
}

#[test]
fn base_url_refuses_text_a_client_could_read_in_two_ways() {
    for url in [
        "https://host/a/../b/./c",
        "https://host/a/%2e%2E/",
        "https://host/a%2",
        "https://host/100%",
        "https://127.1/api",
        "https://0x7f.1/api",
        "https://2130706433/api",
        "https://[::1]x/api",
        "https://[::1/api",
        "https://host/a b",
        "https://host/a\"b",
        "https://host/a<b>",
        "https://host/a`b",
        "https://host/a{b}",
        "https://host/a^b",
        "https://host/a\\b",
        "https://host\\api",
        "https://h\u{f6}.example/api",
        "https://host/\u{e4}",
        "https://ho%41st/api",
        "https://host!/api",
        "https://host+x/api",
        "https://[::1.2.3.4]/a",
        "https://[::1%25eth0]/a",
        "https://host:65536/api",
        "https://host:8080:90/api",
        "https:/host/api",
        "https:////host/api",
        "https://:@host",
        "http://LOCALHOST/api",
        "http://localhost./api",
        "http://[::1]/api",
        "https://host/api\x7f",
    ] {
        let error = parse_base_url(url).expect_err(url);
        assert_eq!(error.code, Exit::Config, "{url}");
    }
}

#[test]
fn cost_log_follows_xdg_state_home_when_it_is_absolute() {
    let dir = Dir::new();
    write_file(&dir.env_file(), SETTINGS_LINE, OWNER_READ_WRITE);
    let xdg = dir.path().join("xdg-state");
    let load_with = |user_home: &Path, state: &Path| {
        load_config(Some(dir.path()), user_home, state, Path::new(""))
    };

    let with_xdg = load_with(&dir.user_home(), &xdg).expect("absolute XDG_STATE_HOME");
    assert_eq!(with_xdg.cost_log, xdg.join("openrouter-cli/costs.jsonl"));

    let fallback = dir
        .user_home()
        .join(".local/state/openrouter-cli/costs.jsonl");
    let without_xdg = load_with(&dir.user_home(), Path::new("")).expect("no XDG_STATE_HOME");
    assert_eq!(without_xdg.cost_log, fallback);

    let relative_xdg =
        load_with(&dir.user_home(), Path::new("relative/state")).expect("relative XDG");
    assert_eq!(relative_xdg.cost_log, fallback);

    let relative_home = load_with(Path::new("relative-home"), Path::new(""));
    assert_eq!(
        relative_home.map(|_| ()).map_err(|error| error.code),
        Err(Exit::Config)
    );
}

#[test]
fn a_nondirectory_xdg_ancestor_is_an_error_rather_than_missing_settings() {
    let dir = Dir::new();
    let ancestor = dir.path().join("regular");
    write_file(&ancestor, "text", OWNER_READ_WRITE);
    let error = load_config(None, dir.path(), Path::new(""), &ancestor.join("child"))
        .expect_err("ancestor is a file");
    assert_eq!(error.code, Exit::Config);
}
