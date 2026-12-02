use super::code_text;

#[test]
fn a_valid_code_keeps_its_buffer() {
    let bytes = b"code-123".to_vec();
    let address = bytes.as_ptr();
    let text = code_text(bytes);
    assert_eq!(text, "code-123");
    assert_eq!(text.as_ptr(), address);
}

#[test]
fn bytes_that_are_not_utf8_become_replacement_characters_without_growing_the_text() {
    for bytes in [
        &b"ab\xffcd"[..],
        b"\xff\xfe",
        b"\xe2\x82",
        b"ok\xf0\x9f\x98",
        b"\xc3\xa9\xff",
    ] {
        let text = code_text(bytes.to_vec());
        assert_eq!(text, String::from_utf8_lossy(bytes));
        assert_eq!(text.capacity(), bytes.len() * 3, "{bytes:?}");
    }
}
