use std::os::unix::ffi::OsStringExt;

use super::*;

#[test]
fn arguments_that_are_text_pass_through_unchanged() {
    let args = vec![
        OsString::from("-f"),
        OsString::from("caf\u{e9}.txt"),
        OsString::new(),
    ];
    assert_eq!(
        text_arguments(args).expect("text"),
        ["-f", "caf\u{e9}.txt", ""]
    );
}

#[test]
fn an_argument_that_is_not_utf8_is_refused_by_position() {
    let args = vec![
        OsString::from("-f"),
        OsString::from_vec(b"na\xffme.txt".to_vec()),
    ];
    let error = text_arguments(args).expect_err("refused");
    assert_eq!(error.code, Exit::Usage);
    assert_eq!(error.message, "argument 2 is not valid UTF-8 text");
}
