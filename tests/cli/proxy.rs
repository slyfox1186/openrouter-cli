//! Proxy settings from the environment: a proxy that is set is used or the request fails,
//! and only the no-proxy list sends a request around it.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;

use crate::harness::{Checks, EXIT_API, EXIT_OK, Launch, RunResult, Sandbox, argv, check_eq};
use crate::mock::MockServer;

/// Nothing listens on port 1, so a request sent through this proxy cannot arrive.
const DEAD_PROXY: &str = "http://127.0.0.1:1";

/// One free catalog request with `environment` set, and how many requests the server saw.
fn find_with(environment: &[&str]) -> (RunResult, usize) {
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    let result = sandbox.run_with(Launch {
        args: argv(["find", "alpha"]),
        extra_env: environment
            .iter()
            .map(|entry| (*entry).to_owned())
            .collect(),
        ..Launch::default()
    });
    let seen = server.requests().len();
    (result, seen)
}

#[test]
fn a_proxy_that_cannot_be_reached_stops_the_request() {
    let _checks = Checks::new();
    let environments: [&[&str]; 16] = [
        &["ALL_PROXY=http://127.0.0.1:1"],
        &["all_proxy=http://127.0.0.1:1"],
        &["http_proxy=http://127.0.0.1:1"],
        &["http_proxy=127.0.0.1:1"],
        &["ALL_PROXY=socks5h://127.0.0.1:1"],
        &["ALL_PROXY=socks5://127.0.0.1:1"],
        &["ALL_PROXY=socks4://127.0.0.1:1"],
        &["ALL_PROXY=socks4a://127.0.0.1:1"],
        &["ALL_PROXY=", "all_proxy=http://127.0.0.1:1"],
        &["http_proxy=http://127.0.0.1:1", "ALL_PROXY=::bad::"],
        &["ALL_PROXY=http://127.0.0.1:1", "NO_PROXY=.0.0.1"],
        &[
            "ALL_PROXY=http://127.0.0.1:1",
            "NO_PROXY=localhost,example.com",
        ],
        &[
            "ALL_PROXY=http://127.0.0.1:1",
            "NO_PROXY=example.com 127.0.0.1",
        ],
        &["ALL_PROXY=http://127.0.0.1:1", "NO_PROXY=[127.0.0.1]"],
        &["ALL_PROXY=http://127.0.0.1:1", "NO_PROXY= * "],
        &[
            "ALL_PROXY=http://127.0.0.1:1",
            "NO_PROXY=127.0.0.1:1,127.0.0.1/+32,128.0.0.0/1",
        ],
    ];
    // Each run spends several seconds on retries, so they run side by side.
    let outcomes: Vec<(RunResult, usize)> = std::thread::scope(|scope| {
        let runs: Vec<_> = environments
            .iter()
            .map(|environment| scope.spawn(|| find_with(environment)))
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("the run finishes"))
            .collect()
    });
    for (environment, (result, seen)) in environments.iter().zip(outcomes) {
        check_eq!(result.code, EXIT_API, "{environment:?}: {}", result.err);
        check_eq!(seen, 0, "{environment:?}");
        check_eq!(result.out, "", "{environment:?}");
    }
}

#[test]
fn a_proxy_value_that_cannot_be_used_stops_the_request_instead_of_going_direct() {
    let _checks = Checks::new();
    for environment in [
        &["ALL_PROXY=::not a proxy::"][..],
        &["http_proxy=::not a proxy::"],
    ] {
        let (result, seen) = find_with(environment);
        check_eq!(result.code, EXIT_API, "{environment:?}: {}", result.err);
        check_eq!(seen, 0, "{environment:?}");
        check_eq!(result.err.contains("not a proxy"), false, "{}", result.err);
    }
}

#[test]
fn a_proxy_value_that_is_not_text_stops_the_request_instead_of_going_direct() {
    let _checks = Checks::new();
    for (variable, bytes) in [
        ("ALL_PROXY", &b"http://127.0.0.1\xff:1"[..]),
        ("all_proxy", b"\xff\xfe"),
        ("http_proxy", b"http://\xff.example:1"),
    ] {
        let server = MockServer::new();
        let sandbox = Sandbox::new(server.port());
        let result = sandbox.run_with(Launch {
            args: argv(["find", "alpha"]),
            raw_env: vec![(variable.to_owned(), OsString::from_vec(bytes.to_vec()))],
            ..Launch::default()
        });
        check_eq!(result.code, EXIT_API, "{variable}: {}", result.err);
        check_eq!(server.requests().len(), 0, "{variable}");
    }
}

#[test]
fn the_no_proxy_list_sends_the_request_directly() {
    let _checks = Checks::new();
    let lists = [
        "NO_PROXY=127.0.0.1",
        "no_proxy=localhost, 127.0.0.1",
        "NO_PROXY=*",
        "NO_PROXY=127.0.0.0/8",
        "NO_PROXY=example.com ,\t127.0.0.9/24 ignored",
    ];
    for list in lists {
        let (result, seen) = find_with(&[&format!("ALL_PROXY={DEAD_PROXY}"), list]);
        check_eq!(result.code, EXIT_OK, "{list}: {}", result.err);
        check_eq!(seen, 1, "{list}");
    }
}

#[test]
fn variables_for_another_scheme_and_empty_values_are_ignored() {
    let _checks = Checks::new();
    for variable in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY"] {
        let (result, seen) = find_with(&[&format!("{variable}={DEAD_PROXY}")]);
        check_eq!(result.code, EXIT_OK, "{variable}: {}", result.err);
        check_eq!(seen, 1, "{variable}");
    }
    let (result, seen) = find_with(&["ALL_PROXY=", "http_proxy="]);
    check_eq!(result.code, EXIT_OK, "{}", result.err);
    check_eq!(seen, 1);
}
