use super::*;
use crate::error::Exit;
use crate::session::valid_session_name;

const SESSION_LIMIT: usize = 64;

#[test]
fn a_model_list_splits_on_commas_and_trims_spaces() {
    assert_eq!(parse_model_list("a/b").expect("one"), ["a/b"]);
    assert_eq!(
        parse_model_list(" a/b , c/d:tag,\te/f ").expect("three"),
        ["a/b", "c/d:tag", "e/f"]
    );
    for bad in ["", "a/b,", ",a/b", "a/b,,c/d", " , "] {
        assert_eq!(
            parse_model_list(bad).expect_err(bad).code,
            Exit::Usage,
            "{bad:?}"
        );
    }
}

#[test]
fn member_session_names_are_readable_bounded_and_tell_normalized_ids_apart() {
    assert_eq!(fnv1a_hex(""), "811c9dc5");
    assert_eq!(fnv1a_hex("a"), "e40c292c");
    let carbon = member_session_name("plan", "google/gemini-4-carbon").expect("carbon");
    assert!(carbon.starts_with("plan.google-gemini-4-carbon."));
    assert!(valid_session_name(&carbon));
    // Both normalize to a-b-c, so only the digest keeps them apart.
    assert_ne!(
        member_session_name("s", "a/b-c").expect("first"),
        member_session_name("s", "a-b/c").expect("second")
    );
    let longest = "n".repeat(53);
    let fitted = member_session_name(&longest, "google/gemini-4-carbon").expect("fitted");
    assert!(fitted.len() <= SESSION_LIMIT);
    assert!(valid_session_name(&fitted));
    let error = member_session_name(&format!("{longest}n"), "a/b").expect_err("too long");
    assert_eq!(error.code, Exit::Usage);
    assert_eq!(
        error.message,
        "a group session name can have at most 53 characters, so each member's session fits the \
         64-character limit"
    );
    assert_eq!(
        member_session_name("a/b", "a/b").expect_err("invalid").code,
        Exit::Usage
    );
}

#[test]
fn a_shortened_prefix_loses_trailing_separators_and_an_empty_one_becomes_m() {
    // 53 + 2 + 8 leaves one character, which is the "g" of "google".
    let longest = "n".repeat(53);
    assert_eq!(
        member_session_name(&longest, "google/gemini").expect("one character"),
        format!("{longest}.g.{}", fnv1a_hex("google/gemini"))
    );
    let name = "n".repeat(47);
    assert_eq!(
        member_session_name(&name, "ab/cdef").expect("trimmed"),
        format!("{name}.ab-cdef.{}", fnv1a_hex("ab/cdef"))
    );
    let name = "n".repeat(51);
    assert_eq!(
        member_session_name(&name, "ab/cdef").expect("trimmed"),
        format!("{name}.ab.{}", fnv1a_hex("ab/cdef"))
    );
    assert_eq!(
        member_session_name("s", "///").expect("empty prefix"),
        format!("s.m.{}", fnv1a_hex("///"))
    );
}

#[test]
fn an_fnv_collision_with_a_truncated_prefix_gives_equal_names_which_preflight_refuses() {
    // A known collision: the digests match, and a long name truncates both prefixes to
    // test-model.
    assert_eq!(
        fnv1a_hex("test/model-8f5dc93b"),
        fnv1a_hex("test/model-2e6cef45")
    );
    let name = "n".repeat(43);
    assert_eq!(
        member_session_name(&name, "test/model-8f5dc93b").expect("first"),
        member_session_name(&name, "test/model-2e6cef45").expect("second")
    );
}

#[test]
fn the_group_exit_code_follows_cancellation_crashes_then_group_order() {
    let done = MemberOutcome {
        state: MemberState::Complete,
        code: 0,
    };
    let partial = MemberOutcome {
        state: MemberState::Incomplete,
        code: 6,
    };
    let api = MemberOutcome {
        state: MemberState::Failed,
        code: 5,
    };
    let stopped = MemberOutcome {
        state: MemberState::Interrupted,
        code: 8,
    };
    let crash = MemberOutcome {
        state: MemberState::Crashed,
        code: 9,
    };
    assert_eq!(group_exit_code(&[done, done], false), 0);
    assert_eq!(group_exit_code(&[done, partial, api], false), 6);
    assert_eq!(group_exit_code(&[api, partial], false), 5);
    assert_eq!(group_exit_code(&[done, crash, api], false), 1);
    assert_eq!(group_exit_code(&[api, stopped], false), 8);
    assert_eq!(group_exit_code(&[done], true), 8);
    assert_eq!(group_exit_code(&[], false), 0);
    assert_eq!(outcome_of_exit(0).state, MemberState::Complete);
    assert_eq!(outcome_of_exit(6).state, MemberState::Incomplete);
    assert_eq!(outcome_of_exit(8).state, MemberState::Interrupted);
    assert_eq!(outcome_of_exit(127).state, MemberState::Crashed);
    assert_eq!(
        outcome_of_exit(4),
        MemberOutcome {
            state: MemberState::Failed,
            code: 4
        }
    );
}

#[test]
fn supervise_options_default_to_no_input_and_the_ten_second_grace() {
    let options = SuperviseOptions::default();
    assert!(options.input.is_empty());
    assert_eq!(options.grace, Duration::from_secs(10));
}

const PIPE_OVERFLOW: usize = 200_000;

fn shell(script: &str) -> ChildSpec {
    ChildSpec {
        argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()],
    }
}

#[test]
fn children_run_at_once_read_the_shared_input_and_keep_their_own_output() {
    // Each child waits for the other's marker file, so the run finishes only if both overlap.
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().display();
    let children = [
        shell(&format!(
            "touch {at}/one; while [ ! -e {at}/two ]; do sleep 0.01; done; cat; \
             printf 'err-one\\npartial' >&2"
        )),
        shell(&format!(
            "touch {at}/two; while [ ! -e {at}/one ]; do sleep 0.01; done; wc -c; exit 5"
        )),
    ];
    let input = vec![b'q'; PIPE_OVERFLOW];
    let lines = std::cell::RefCell::new(Vec::new());
    let finished = std::cell::RefCell::new(Vec::new());
    let events = ChildEvents {
        stderr_line: Some(Box::new(|index, line: &[u8]| {
            lines
                .borrow_mut()
                .push(format!("{index}:{}", String::from_utf8_lossy(line)));
        })),
        finished: Some(Box::new(|index, _: &ChildResult| {
            finished.borrow_mut().push(index)
        })),
    };
    let options = SuperviseOptions {
        input: &input,
        ..SuperviseOptions::default()
    };
    let (results, cancelled) = run_children(&children, options, events);
    assert!(!cancelled);
    assert_eq!(results.len(), 2);
    assert!(results[0].started);
    assert_eq!(results[0].exit_code, Some(0));
    assert_eq!(results[0].out, input);
    assert_eq!(results[1].exit_code, Some(5));
    assert!(String::from_utf8_lossy(&results[1].out).contains(&PIPE_OVERFLOW.to_string()));
    assert_eq!(*lines.borrow(), ["0:err-one", "0:partial"]);
    assert_eq!(finished.borrow().len(), 2);
}

#[test]
fn large_output_from_many_children_is_drained_without_deadlock() {
    let script = format!(
        "head -c {PIPE_OVERFLOW} /dev/zero | tr '\\0' o; \
         head -c {PIPE_OVERFLOW} /dev/zero | tr '\\0' e >&2"
    );
    let children: Vec<ChildSpec> = (0..4).map(|_| shell(&script)).collect();
    let stderr_bytes = std::cell::Cell::new(0);
    let events = ChildEvents {
        stderr_line: Some(Box::new(|_, line: &[u8]| {
            stderr_bytes.set(stderr_bytes.get() + line.len());
        })),
        finished: None,
    };
    let (results, _) = run_children(&children, SuperviseOptions::default(), events);
    for result in &results {
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.out.len(), PIPE_OVERFLOW);
    }
    assert_eq!(stderr_bytes.get(), 4 * PIPE_OVERFLOW);
}

#[test]
fn a_child_that_cannot_start_stops_later_ones_but_lets_earlier_ones_finish() {
    let children = [
        shell("sleep 0.2; echo first"),
        ChildSpec {
            argv: vec!["/nonexistent/openrouter-cli".to_owned()],
        },
        shell("echo never"),
    ];
    let (results, cancelled) = run_children(
        &children,
        SuperviseOptions::default(),
        ChildEvents::default(),
    );
    assert!(!cancelled);
    assert_eq!(results.len(), 3);
    assert!(results[0].started);
    assert_eq!(results[0].out, b"first\n");
    assert!(!results[1].started);
    let error = results[1].spawn_error.as_ref().unwrap();
    assert_eq!(error.code, Exit::Config);
    assert_eq!(
        error.message,
        "cannot start /nonexistent/openrouter-cli: No such file or directory"
    );
    assert!(!results[2].started);
    assert!(results[2].spawn_error.is_none());
}

#[test]
fn a_child_killed_by_a_signal_is_reported_as_such() {
    let (results, _) = run_children(
        &[shell("kill -9 $$")],
        SuperviseOptions::default(),
        ChildEvents::default(),
    );
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].term_signal, Some(9));
    assert_eq!(results[0].exit_code, None);
}

#[test]
fn an_interrupt_before_the_start_runs_nothing_and_reports_the_group_cancelled() {
    crate::signals::set_interrupt_for_test(true);
    let (results, cancelled) = run_children(
        &[shell("echo never")],
        SuperviseOptions::default(),
        ChildEvents::default(),
    );
    crate::signals::set_interrupt_for_test(false);
    assert!(cancelled);
    assert!(
        results
            .iter()
            .all(|result| !result.started && result.spawn_error.is_none())
    );
}

#[test]
fn an_interrupt_stops_every_child_and_kills_one_that_ignores_it() {
    // The first stderr line arrives once both children run; the interrupt is raised then.
    // Each child replaces its shell, so no second process is left holding its output open
    // once it is killed. An ignored signal stays ignored in the program that replaces it.
    let children = [
        shell("echo ready >&2; exec sleep 30"),
        shell("trap '' INT; echo ready >&2; exec sleep 30"),
    ];
    let ready = std::cell::Cell::new(0);
    let events = ChildEvents {
        stderr_line: Some(Box::new(|_, _: &[u8]| {
            ready.set(ready.get() + 1);
            if ready.get() == 2 {
                crate::signals::set_interrupt_for_test(true);
            }
        })),
        finished: None,
    };
    let options = SuperviseOptions {
        grace: std::time::Duration::from_millis(300),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let (results, cancelled) = run_children(&children, options, events);
    crate::signals::set_interrupt_for_test(false);
    assert!(cancelled);
    assert_eq!(results[0].term_signal, Some(2));
    assert_eq!(results[1].term_signal, Some(9));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}
