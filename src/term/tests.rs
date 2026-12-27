use std::os::fd::{AsFd, OwnedFd};

use super::*;

const KEY_BODY: usize = 64;

#[test]
fn sanitize_for_display_leaves_credential_shaped_text_unchanged() {
    let key = format!("sk-or-v1-{}", "a".repeat(KEY_BODY));
    let text = format!("bad key {key} rejected");
    assert_eq!(sanitize_for_display(&text, usize::MAX), text);
    assert_eq!(
        sanitize_for_display("password=\"abcdefghijklmnop\"", usize::MAX),
        "password=\"abcdefghijklmnop\""
    );
}

#[test]
fn sanitize_for_display_replaces_control_characters() {
    assert_eq!(
        sanitize_for_display("a\x1b[31mb\rc\nd\te\x7f", usize::MAX),
        "a [31mb c\nd\te "
    );
}

#[test]
fn sanitize_for_display_replaces_c1_controls_and_keeps_the_letters_after_them() {
    assert_eq!(
        sanitize_for_display("a\u{9b}31mb\u{9d}0;t\u{9c}c\u{80}\u{85}\u{9f}", usize::MAX),
        "a 31mb 0;t c   "
    );
    assert_eq!(
        sanitize_for_display("\u{a0}caf\u{e9} \u{65e5}\u{1f600}\n\t", usize::MAX),
        "\u{a0}caf\u{e9} \u{65e5}\u{1f600}\n\t"
    );
}

#[test]
fn sanitize_for_display_truncates_without_splitting_utf8() {
    const MAX_CHARS: usize = 4;
    assert_eq!(sanitize_for_display("abcdefgh", MAX_CHARS), "abcd...");
    assert_eq!(sanitize_for_display("abcd", MAX_CHARS), "abcd");
    let euro_text = "a\u{20ac}b";
    assert_eq!(sanitize_for_display(euro_text, 2), "a...");
    assert_eq!(sanitize_for_display(euro_text, MAX_CHARS), "a\u{20ac}...");
    assert_eq!(sanitize_for_display("ab\u{e9}cd", 3), "ab...");
}

#[test]
fn sanitize_keeps_newlines_and_tabs_and_cuts_on_a_character_boundary() {
    assert_eq!(
        sanitize_for_display("a\x1b[31mb\nc\td\x7f", 100),
        "a [31mb\nc\td "
    );
    assert_eq!(sanitize_for_display("abcdef", 3), "abc...");
    assert_eq!(sanitize_for_display("ab\u{e9}cd", 3), "ab...");
    assert_eq!(sanitize_for_display("abc", 3), "abc");
    assert_eq!(sanitize_for_display("\u{20ac}", 0), "...");
    assert_eq!(sanitize_for_display("", 0), "");
}

#[test]
fn display_metadata_neutralizes_terminal_controls_and_preserves_unicode() {
    assert_eq!(display_metadata("a\x1b[31m\n\t\x7f"), "a [31m   ");
    assert_eq!(display_metadata("caf\u{e9} \u{20ac}"), "caf\u{e9} \u{20ac}");
    assert_eq!(display_metadata_bytes(b"a\xc2\x9bb\x9bc"), "a b c");
}

#[test]
fn display_metadata_rejects_overlong_control_encodings() {
    assert_eq!(display_metadata_bytes(b"\xe0\x82\x9b"), "   ");
}

#[test]
fn metadata_loses_every_control_and_keeps_unicode() {
    assert_eq!(display_metadata("a\nb\tc\x1bd\x7fe"), "a b c d e");
    assert_eq!(
        display_metadata("caf\u{e9} \u{65e5}\u{672c}"),
        "caf\u{e9} \u{65e5}\u{672c}"
    );
    assert_eq!(display_metadata("a\u{9b}31mb\u{85}c"), "a 31mb c");
    assert_eq!(display_metadata_bytes(b"ok\xff\xfe\x1b!"), "ok   !");
}

#[test]
fn metadata_bytes_replace_each_byte_of_a_broken_sequence() {
    assert_eq!(display_metadata_bytes(b"a\xe2\x82b"), "a  b");
    assert_eq!(
        display_metadata_bytes(b"\xc0\xaf\xf5\xed\xa0\x80"),
        "      "
    );
    assert_eq!(
        display_metadata_bytes("\u{1f600}x".as_bytes()),
        "\u{1f600}x"
    );
}

#[test]
fn color_follows_no_color_clicolor_force_the_terminal_and_term() {
    let inputs = |no_color, force, term, terminal| ColorInputs {
        no_color,
        force,
        term,
        terminal,
    };
    assert!(color_enabled(&inputs("", "", "xterm", true)));
    assert!(!color_enabled(&inputs("1", "", "xterm", true)));
    assert!(!color_enabled(&inputs("1", "1", "xterm", true)));
    assert!(color_enabled(&inputs("", "1", "", false)));
    assert!(!color_enabled(&inputs("", "0", "", false)));
    assert!(!color_enabled(&inputs("", "", "xterm", false)));
    assert!(!color_enabled(&inputs("", "", "", true)));
    assert!(!color_enabled(&inputs("", "", "dumb", true)));
}

#[test]
fn color_follows_no_color_then_force_then_the_terminal() {
    let terminal = ColorInputs {
        term: "xterm",
        terminal: true,
        ..ColorInputs::default()
    };
    assert!(color_enabled(&terminal));
    assert!(!color_enabled(&ColorInputs {
        no_color: "1",
        ..terminal
    }));
    assert!(!color_enabled(&ColorInputs {
        no_color: "1",
        force: "1",
        ..terminal
    }));
    assert!(!color_enabled(&ColorInputs {
        term: "dumb",
        ..terminal
    }));
    assert!(!color_enabled(&ColorInputs {
        term: "",
        ..terminal
    }));
    assert!(!color_enabled(&ColorInputs {
        terminal: false,
        ..terminal
    }));
    let piped = ColorInputs::default();
    assert!(color_enabled(&ColorInputs {
        force: "1",
        ..piped
    }));
    assert!(!color_enabled(&ColorInputs {
        force: "0",
        ..piped
    }));
    assert!(!color_enabled(&piped));
}

#[test]
fn paint_wraps_text_in_one_sgr_sequence_only_when_color_is_on() {
    assert_eq!(paint("1;32", "done", true), "\x1b[1;32mdone\x1b[0m");
    assert_eq!(paint("1;32", "done", false), "done");
    assert_eq!(paint("", "done", true), "done");
    assert_eq!(paint("1", "", true), "");
}

fn pipe() -> (OwnedFd, OwnedFd) {
    nix::unistd::pipe().expect("pipe")
}

#[test]
fn same_destination_compares_what_two_descriptors_are_open_on() {
    let (_first_read, first_write) = pipe();
    let (_second_read, second_write) = pipe();
    let copy = first_write.try_clone().expect("dup");

    assert!(same_destination(first_write.as_fd(), copy.as_fd()));
    assert!(same_destination(first_write.as_fd(), first_write.as_fd()));
    assert!(!same_destination(first_write.as_fd(), second_write.as_fd()));
}

#[test]
fn same_destination_tells_a_pipe_from_a_file() {
    let file = tempfile::tempfile().expect("temporary file");
    let (_read, write) = pipe();
    assert!(!same_destination(file.as_fd(), write.as_fd()));
    assert!(same_destination(file.as_fd(), file.as_fd()));
}

#[test]
fn environment_is_empty_only_when_unset() {
    assert_eq!(environment("ORCLI_TEST_VARIABLE_THAT_IS_NEVER_SET"), "");
    assert_eq!(
        environment("PATH"),
        std::env::var("PATH").unwrap_or_default()
    );
}

#[test]
fn host_name_is_never_empty() {
    assert!(!host_name().is_empty());
}
