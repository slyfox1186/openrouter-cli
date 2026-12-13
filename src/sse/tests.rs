use super::*;

const SMALL_LIMIT: usize = 16;
const MAX_ERROR_TYPE_LENGTH: usize = 64;

// Router comment, content split across chunks (with a two-byte UTF-8 character), duplicate
// finish chunk, usage chunk carrying router metadata, then [DONE]. Values match the checks in
// `check_realistic`.
const REALISTIC_STREAM: &str = concat!(
    ": OPENROUTER PROCESSING\n\n",
    r#"data: {"id":"gen-1","model":"example/model-a","choices":[{"index":0,"#,
    r#""delta":{"role":"assistant","content":"Hel"},"finish_reason":null,"#,
    r#""native_finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"id":"gen-1","model":"example/model-a","choices":[{"index":0,"#,
    r#""delta":{"content":"lo caf"#,
    "\u{e9}",
    r#""},"finish_reason":null,"native_finish_reason":null}]}"#,
    "\n\n",
    ": keepalive\n\n",
    r#"data: {"id":"gen-1","model":"example/model-a","choices":[{"index":0,"#,
    r#""delta":{"content":""},"finish_reason":"stop","native_finish_reason":"end_turn"}]}"#,
    "\n\n",
    r#"data: {"id":"gen-1","model":"example/model-a","choices":[{"index":0,"delta":{},"#,
    r#""finish_reason":"stop","native_finish_reason":"end_turn"}]}"#,
    "\n\n",
    r#"data: {"id":"gen-1","model":"example/model-a","choices":[],"usage":{"prompt_tokens":1200,"#,
    r#""prompt_tokens_details":{"cached_tokens":800,"cache_write_tokens":300},"#,
    r#""completion_tokens":450,"completion_tokens_details":{"reasoning_tokens":200},"#,
    r#""cost":0.00042},"openrouter_metadata":{"endpoints":{"available":[{"provider":"Other","#,
    r#""selected":false},{"provider":"Example","selected":true}]}}}"#,
    "\n\n",
    "data: [DONE]\n\n",
);

fn texts(events: Vec<Vec<u8>>) -> Vec<String> {
    events
        .into_iter()
        .map(|event| String::from_utf8(event).unwrap())
        .collect()
}

fn feed_ok(parser: &mut SseParser, bytes: &[u8]) -> Vec<String> {
    let mut events = Vec::new();
    parser.feed(bytes, &mut events).unwrap();
    texts(events)
}

// Feeds bytes expected to fail, returning the events completed before the failure.
fn feed_failing(parser: &mut SseParser, bytes: &[u8]) -> Vec<String> {
    let mut events = Vec::new();
    let error = parser.feed(bytes, &mut events).unwrap_err();
    assert_eq!(error.code, Exit::Api);
    texts(events)
}

fn feed_all(parser: &mut SseParser, pieces: &[&str]) -> Vec<String> {
    pieces
        .iter()
        .flat_map(|piece| feed_ok(parser, piece.as_bytes()))
        .collect()
}

fn parse_events(stream: &str) -> Vec<String> {
    feed_ok(&mut SseParser::default(), stream.as_bytes())
}

fn apply_ok(chat: &mut ChatStream, payload: impl AsRef<[u8]>) -> String {
    chat.on_data(payload).unwrap()
}

fn run_stream(stream: &[u8], chunk_size: usize) -> StreamOutcome {
    let mut parser = SseParser::default();
    let mut chat = ChatStream::default();
    for piece in stream.chunks(chunk_size) {
        let mut events = Vec::new();
        parser.feed(piece, &mut events).unwrap();
        for payload in events {
            apply_ok(&mut chat, payload);
        }
    }
    chat.outcome().clone()
}

fn apply_all(payloads: &[&str]) -> StreamOutcome {
    let mut chat = ChatStream::default();
    for payload in payloads {
        apply_ok(&mut chat, payload);
    }
    chat.outcome().clone()
}

fn check_realistic(outcome: &StreamOutcome) {
    assert_eq!(outcome.text, "Hello caf\u{e9}");
    assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    assert_eq!(outcome.native_finish_reason.as_deref(), Some("end_turn"));
    assert_eq!(outcome.generation_id.as_deref(), Some("gen-1"));
    assert_eq!(outcome.served_model.as_deref(), Some("example/model-a"));
    assert_eq!(outcome.provider.as_deref(), Some("Example"));
    assert_eq!(outcome.usage.prompt_tokens, Some(1200));
    assert_eq!(outcome.usage.cached_tokens, Some(800));
    assert_eq!(outcome.usage.cache_write_tokens, Some(300));
    assert_eq!(outcome.usage.completion_tokens, Some(450));
    assert_eq!(outcome.usage.reasoning_tokens, Some(200));
    assert_eq!(outcome.usage.cost, Some(0.00042));
    assert!(outcome.done);
    assert_eq!(outcome.error_code, None);
    assert!(stream_complete(outcome));
}

// Takes the error type already escaped for a JSON string literal.
fn error_type_of(escaped_type: &str) -> Option<String> {
    let body =
        format!(r#"{{"error":{{"code":400,"metadata":{{"error_type":"{escaped_type}"}}}}}}"#);
    let mut outcome = StreamOutcome::default();
    assert!(parse_error_body(&body, &mut outcome));
    outcome.error_type
}

#[test]
fn every_chunk_size_of_a_realistic_stream_gives_the_same_outcome() {
    let stream = REALISTIC_STREAM.as_bytes();
    check_realistic(&run_stream(stream, stream.len()));
    for chunk_size in 1..stream.len() {
        check_realistic(&run_stream(stream, chunk_size));
    }
}

#[test]
fn crlf_and_lone_cr_end_lines() {
    assert_eq!(parse_events("data: a\r\n\r\ndata: b\r\n\r\n"), ["a", "b"]);
    assert_eq!(parse_events("data: a\r\rdata: b\r\r"), ["a", "b"]);
    assert_eq!(parse_events("data: a\n\rdata: b\r\n\n"), ["a", "b"]);
}

#[test]
fn cr_at_the_end_of_a_chunk_and_lf_at_the_start_of_the_next_are_one_line_break() {
    let mut parser = SseParser::default();
    assert_eq!(
        feed_all(&mut parser, &["data: a\r", "\ndata: b\r", "\n\r", "\n"]),
        ["a\nb"]
    );
    assert_eq!(
        feed_all(&mut parser, &["data: c\r", "", "\n", "\r", "\n"]),
        ["c"]
    );
}

#[test]
fn multi_line_data_is_joined_with_lf() {
    assert_eq!(
        parse_events("data: one\ndata: two\ndata\n\n"),
        ["one\ntwo\n"]
    );
}

#[test]
fn data_values_lose_exactly_one_leading_space() {
    assert_eq!(
        parse_events("data:x\n\ndata: x\n\ndata:  x\n\ndata\n\ndata: a:b\n\n"),
        ["x", "x", " x", "", "a:b"]
    );
}

#[test]
fn framing_progress_is_independent_of_read_boundaries() {
    let wire = b": first\r\nid: ignored\r\n:second\rdata: {\r\n: third\ndata: }\r\n\r\n";
    for size in 1..=wire.len() {
        let mut parser = SseParser::default();
        let mut events = Vec::new();
        for bytes in wire.chunks(size) {
            parser.feed(bytes, &mut events).unwrap();
        }
        assert_eq!(parser.comments(), 3);
        assert!(!parser.has_pending_input());
        assert_eq!(texts(events), ["{\n}"]);
    }
}

#[test]
fn partial_comments_and_data_are_pending_until_their_own_delimiters() {
    let mut parser = SseParser::default();
    assert!(feed_ok(&mut parser, b": private").is_empty());
    assert_eq!(parser.comments(), 0);
    assert!(parser.has_pending_input());
    assert!(feed_ok(&mut parser, b"\r").is_empty());
    assert_eq!(parser.comments(), 1);
    assert!(!parser.has_pending_input());
    assert!(feed_ok(&mut parser, b"\ndata: {}\r\n").is_empty());
    assert!(parser.has_pending_input());
    assert_eq!(feed_ok(&mut parser, b"\r"), ["{}"]);
    assert!(!parser.has_pending_input());
}

#[test]
fn comment_lines_are_ignored() {
    assert!(parse_events(": keepalive\n\n:\n\n").is_empty());
    assert_eq!(parse_events(": one\ndata: a\n: two\n\n"), ["a"]);
}

#[test]
fn fields_other_than_data_are_ignored() {
    assert!(parse_events("event: message\nid: 7\nretry: 10\n\n").is_empty());
    assert_eq!(
        parse_events("event: message\nid: 7\nretry: 10\ndatum: z\nfoo\ndata: a\n\n"),
        ["a"]
    );
}

#[test]
fn an_event_without_its_blank_line_is_not_dispatched() {
    let mut parser = SseParser::default();
    assert!(feed_ok(&mut parser, b"data: a\n").is_empty());
    assert_eq!(feed_ok(&mut parser, b"\n"), ["a"]);
}

#[test]
fn an_event_larger_than_the_limit_fails() {
    // One long line, even before its line break.
    let mut parser = SseParser::new(SMALL_LIMIT);
    assert!(feed_failing(&mut parser, b"data: 0123456789abcdef").is_empty());

    // Data accumulated over several lines.
    let mut parser = SseParser::new(SMALL_LIMIT);
    assert!(feed_ok(&mut parser, b"data: 0123456\n").is_empty());
    assert!(feed_failing(&mut parser, b"data: 0123456\n").is_empty());

    // Events within the limit pass.
    let mut parser = SseParser::new(SMALL_LIMIT);
    assert_eq!(
        feed_ok(&mut parser, b"data: 0123456789\n\ndata: 0123456789\n\n"),
        ["0123456789", "0123456789"]
    );
}

#[test]
fn the_size_limit_error_names_no_payload() {
    let mut parser = SseParser::new(SMALL_LIMIT);
    let error = parser
        .feed(b"data: secret-payload-text", &mut Vec::new())
        .unwrap_err();
    assert_eq!(error.message, "server-sent event exceeds the size limit");
}

#[test]
fn done_marks_the_stream_done_and_adds_no_text() {
    let mut chat = ChatStream::default();
    assert!(apply_ok(&mut chat, "[DONE]").is_empty());
    assert!(chat.outcome().done);
    assert!(chat.outcome().text.is_empty());
}

#[test]
fn content_accumulates_across_chunks() {
    let mut chat = ChatStream::default();
    assert_eq!(
        apply_ok(&mut chat, r#"{"choices":[{"delta":{"content":"ab"}}]}"#),
        "ab"
    );
    assert!(apply_ok(&mut chat, r#"{"choices":[{"delta":{"content":null}}]}"#).is_empty());
    assert!(
        apply_ok(
            &mut chat,
            r#"{"choices":[{"delta":{"reasoning":"hidden"}}]}"#
        )
        .is_empty()
    );
    assert_eq!(
        apply_ok(&mut chat, r#"{"choices":[{"delta":{"content":"cd"}}]}"#),
        "cd"
    );
    assert_eq!(chat.outcome().text, "abcd");
}

#[test]
fn duplicate_finish_chunks_and_later_null_finish_reasons_keep_the_last_value() {
    let outcome = apply_all(&[
        concat!(
            r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"stop","#,
            r#""native_finish_reason":"end_turn"}]}"#,
        ),
        r#"{"choices":[{"delta":{},"finish_reason":"stop","native_finish_reason":"end_turn"}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":null,"native_finish_reason":null}]}"#,
        "[DONE]",
    ]);
    assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    assert_eq!(outcome.native_finish_reason.as_deref(), Some("end_turn"));
    assert!(stream_complete(&outcome));
}

#[test]
fn usage_chunk_is_parsed_and_cost_null_stays_unknown() {
    let zero = apply_all(&[r#"{"choices":[],"usage":{"cost":0}}"#]);
    assert_eq!(zero.usage.cost, Some(0.0));

    let null = apply_all(&[r#"{"choices":[],"usage":{"prompt_tokens":1200,"cost":null}}"#]);
    assert_eq!(null.usage.cost, None);
    assert_eq!(null.usage.prompt_tokens, Some(1200));

    let missing = apply_all(&[r#"{"choices":[],"usage":{}}"#]);
    assert_eq!(missing.usage.cost, None);
    assert_eq!(missing.usage.prompt_tokens, None);
}

#[test]
fn fields_of_unexpected_types_are_ignored() {
    let outcome = apply_all(&[
        concat!(
            r#"{"id":5,"model":null,"error":"x","choices":{"delta":"x"},"#,
            r#""usage":{"prompt_tokens":"1200","cost":"0.1","prompt_tokens_details":[1]},"#,
            r#""openrouter_metadata":{"endpoints":{"available":{"provider":"x"}}}}"#,
        ),
        r#"{"choices":[{"delta":{"content":5},"finish_reason":7}]}"#,
        concat!(
            r#"{"choices":[{"delta":{"content":"a"}}],"usage":{"prompt_tokens":1.5,"#,
            r#""completion_tokens":-1}}"#,
        ),
    ]);
    assert_eq!(outcome.text, "a");
    assert_eq!(outcome.generation_id, None);
    assert_eq!(outcome.served_model, None);
    assert_eq!(outcome.provider, None);
    assert_eq!(outcome.error_code, None);
    assert_eq!(outcome.error_message, None);
    assert_eq!(outcome.finish_reason, None);
    assert_eq!(outcome.usage.prompt_tokens, None);
    assert_eq!(outcome.usage.cost, None);
    assert_eq!(outcome.usage.completion_tokens, None);
}

#[test]
fn the_first_generation_id_is_kept() {
    let outcome = apply_all(&[
        r#"{"id":"gen-1","choices":[]}"#,
        r#"{"id":"gen-2","choices":[]}"#,
    ]);
    assert_eq!(outcome.generation_id.as_deref(), Some("gen-1"));
}

#[test]
fn error_chunk_then_usage_chunk_then_eof_records_both_and_is_not_complete() {
    let stream = concat!(
        r#"data: {"id":"gen-1","choices":[{"delta":{"content":"partial"},"finish_reason":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1","error":{"code":502,"message":"Upstream failed","#,
        r#""metadata":{"error_type":"provider_error"}},"choices":[{"delta":{"content":""},"#,
        r#""finish_reason":"error"}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1","choices":[],"usage":{"prompt_tokens":1200,"#,
        r#""completion_tokens":450,"cost":0.00042}}"#,
        "\n\n",
    );
    let outcome = run_stream(stream.as_bytes(), stream.len());
    assert_eq!(outcome.text, "partial");
    assert_eq!(outcome.error_code.as_deref(), Some("502"));
    assert_eq!(outcome.error_message.as_deref(), Some("Upstream failed"));
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
    assert_eq!(outcome.finish_reason.as_deref(), Some("error"));
    assert_eq!(outcome.usage.prompt_tokens, Some(1200));
    assert_eq!(outcome.usage.completion_tokens, Some(450));
    assert_eq!(outcome.usage.cost, Some(0.00042));
    assert!(!outcome.done);
    assert!(!stream_complete(&outcome));
}

#[test]
fn an_error_object_blocks_completion_even_with_a_string_code_and_no_message() {
    let outcome = apply_all(&[
        r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"stop"}]}"#,
        r#"{"error":{"code":"server_error"},"choices":[]}"#,
        "[DONE]",
    ]);
    assert_eq!(outcome.error_code, None);
    assert_eq!(
        outcome.error_message.as_deref(),
        Some("OpenRouter reported an error")
    );
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
    assert!(!stream_complete(&outcome));
}

#[test]
fn stop_without_done_is_not_complete() {
    let outcome = apply_all(&[r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"stop"}]}"#]);
    assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));
    assert!(!stream_complete(&outcome));
}

#[test]
fn empty_text_with_stop_and_done_is_not_complete() {
    let outcome = apply_all(&[
        r#"{"choices":[{"delta":{"content":""},"finish_reason":"stop"}]}"#,
        "[DONE]",
    ]);
    assert!(outcome.done);
    assert!(!stream_complete(&outcome));
}

#[test]
fn length_finish_with_done_is_not_complete() {
    let outcome = apply_all(&[
        r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"length"}]}"#,
        "[DONE]",
    ]);
    assert!(!stream_complete(&outcome));
}

#[test]
fn provider_comes_from_the_selected_openrouter_metadata_endpoint() {
    let outcome = apply_all(&[
        concat!(
            r#"{"choices":[],"#,
            r#""openrouter_metadata":{"endpoints":{"available":[{"provider":"First","#,
            r#""selected":false},{"provider":"Second","selected":true}]}}}"#,
        ),
        concat!(
            r#"{"choices":[],"#,
            r#""openrouter_metadata":{"endpoints":{"available":[{"provider":"Third"}]}}}"#,
        ),
    ]);
    assert_eq!(outcome.provider.as_deref(), Some("Second"));
}

#[test]
fn invalid_json_payload_fails_without_echoing_it() {
    let mut chat = ChatStream::default();
    for payload in [r#"{"secret-text"#, r#"secret-text}"#] {
        let error = chat.on_data(payload).unwrap_err();
        assert_eq!(error.code, Exit::Api);
        assert!(!error.message.contains("secret-text"));
    }
}

#[test]
fn a_payload_that_is_not_utf8_is_invalid_json() {
    let mut chat = ChatStream::default();
    let error = chat
        .on_data(b"{\"choices\":[{\"delta\":{\"content\":\"\xff\"}}]}")
        .unwrap_err();
    assert_eq!(error.code, Exit::Api);
    assert_eq!(error.message, "invalid JSON object in stream");
    assert!(chat.outcome().text.is_empty());
}

#[test]
fn a_utf8_character_split_across_reads_reaches_the_payload_whole() {
    let stream = "data: {\"choices\":[{\"delta\":{\"content\":\"\u{65e5}\"}}]}\n\n".as_bytes();
    let split = stream.iter().position(|byte| *byte >= 0x80).unwrap() + 1;
    let mut parser = SseParser::default();
    let mut events = Vec::new();
    parser.feed(&stream[..split], &mut events).unwrap();
    parser.feed(&stream[split..], &mut events).unwrap();
    let mut chat = ChatStream::default();
    assert_eq!(apply_ok(&mut chat, &events[0]), "\u{65e5}");
}

#[test]
fn parse_error_body_reads_an_error_body() {
    let mut outcome = StreamOutcome::default();
    assert!(parse_error_body(
        concat!(
            r#"{"error":{"code":429,"message":"Slow down","#,
            r#""metadata":{"error_type":"rate_limit_exceeded"}},"#,
            r#""openrouter_metadata":{"endpoints":{"available":[{"provider":"Example","#,
            r#""selected":true}]}}}"#,
        ),
        &mut outcome
    ));
    assert_eq!(outcome.error_code.as_deref(), Some("429"));
    assert_eq!(outcome.error_message.as_deref(), Some("Slow down"));
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
    assert_eq!(outcome.provider.as_deref(), Some("Example"));
    assert!(!stream_complete(&outcome));
}

#[test]
fn provider_error_types_are_replaced_with_a_local_classification() {
    let longest = "a".repeat(MAX_ERROR_TYPE_LENGTH);
    let too_long = "a".repeat(MAX_ERROR_TYPE_LENGTH + 1);
    for escaped in [
        "rate_limit_exceeded",
        "v1.provider-error_2",
        &longest,
        &too_long,
        "",
        "sk-or-v1-0123abcd leaked",
        r#"sk-or-v1-0123abcd\"leaked"#,
        r"\u001b[31mred\u001b[0m",
        r"line\nbreak",
        r"\u00e9t\u00e9",
    ] {
        assert_eq!(
            error_type_of(escaped).as_deref(),
            Some("provider_error"),
            "{escaped}"
        );
    }
}

#[test]
fn error_types_shaped_like_known_keys_are_rejected() {
    let openrouter_key = format!("sk-or-v1-{}", "a".repeat(MAX_ERROR_TYPE_LENGTH));
    for escaped in [
        &openrouter_key,
        "sk-ant-api03-0123456789abcdefghij",
        "AKIA0123456789ABCDEF",
    ] {
        assert_eq!(
            error_type_of(escaped).as_deref(),
            Some("provider_error"),
            "{escaped}"
        );
    }
}

#[test]
fn a_mid_stream_error_type_is_sanitized() {
    let outcome = apply_all(&[concat!(
        r#"{"error":{"code":500,"message":"x","metadata":{"error_type":"bad\u0007type"}},"#,
        r#""choices":[]}"#,
    )]);
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
}

#[test]
fn parse_error_body_rejects_bodies_that_are_not_error_json() {
    let mut outcome = StreamOutcome::default();
    assert!(!parse_error_body("<html>Bad Gateway</html>", &mut outcome));
    assert!(!parse_error_body("", &mut outcome));
    assert!(!parse_error_body(r#"{"choices":[]}"#, &mut outcome));
    assert!(!parse_error_body(r#"{"error":"text"}"#, &mut outcome));
    assert_eq!(outcome.error_code, None);
    assert_eq!(outcome.error_message, None);
}

#[test]
fn an_empty_data_event_is_ignored_instead_of_failing_the_stream() {
    let mut stream = ChatStream::default();
    assert!(stream.on_data("").unwrap().is_empty());
    assert!(stream.outcome().text.is_empty());
    assert_eq!(stream.outcome().error_message, None);
}

#[test]
fn later_partial_usage_preserves_known_accounting() {
    let outcome = apply_all(&[
        r#"{"usage":{"prompt_tokens":12,"cost":0.002}}"#,
        r#"{"usage":{"completion_tokens":3,"cost":null}}"#,
        r#"{"usage":{"prompt_tokens":18446744073709551615}}"#,
    ]);
    assert_eq!(outcome.usage.prompt_tokens, Some(12));
    assert_eq!(outcome.usage.completion_tokens, Some(3));
    assert_eq!(outcome.usage.cost, Some(0.002));
}

#[test]
fn an_invalid_chunk_identifier_cannot_hide_a_later_recovery_identifier() {
    let outcome = apply_all(&[
        r#"{"id":"bad id","choices":[]}"#,
        r#"{"id":"gen-valid_123","choices":[]}"#,
        r#"{"id":"gen-other","choices":[]}"#,
    ]);
    assert_eq!(outcome.generation_id.as_deref(), Some("gen-valid_123"));
}

#[test]
fn provider_errors_stop_content_but_retain_trailing_accounting() {
    let outcome = apply_all(&[
        r#"{"choices":[{"delta":{"content":"before"}}]}"#,
        concat!(
            r#"{"error":{"code":503,"message":"private prompt","#,
            r#""metadata":{"error_type":"private_identifier"}},"#,
            r#""choices":[{"delta":{"content":"discard"}}]}"#,
        ),
        r#"{"choices":[{"delta":{"content":"also discard"}}],"usage":{"cost":0.01}}"#,
    ]);
    assert_eq!(outcome.text, "before");
    assert_eq!(outcome.usage.cost, Some(0.01));
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
    assert_eq!(outcome.error_message.as_deref(), Some("private prompt"));
}

#[test]
fn framing_rejects_control_bytes_before_an_event_is_complete() {
    let mut parser = SseParser::default();
    assert!(feed_failing(&mut parser, b"data: abc\0def").is_empty());
}

#[test]
fn events_completed_before_a_bad_byte_in_the_same_slice_are_still_returned() {
    let mut parser = SseParser::default();
    assert_eq!(
        feed_failing(&mut parser, b"data: one\n\ndata: [DONE]\n\n\0"),
        ["one", "[DONE]"]
    );
}

#[test]
fn nothing_after_done_changes_the_outcome() {
    let mut chat = ChatStream::default();
    apply_ok(
        &mut chat,
        r#"{"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
    );
    apply_ok(&mut chat, "[DONE]");
    assert!(apply_ok(&mut chat, r#"{"choices":[{"delta":{"content":"late"}}]}"#).is_empty());
    apply_ok(&mut chat, r#"{"error":{"code":500,"message":"late"}}"#);
    assert_eq!(chat.outcome().text, "done");
    assert_eq!(chat.outcome().error_message, None);
    assert!(stream_complete(chat.outcome()));
}

#[test]
fn the_first_errors_code_and_message_survive_a_later_error() {
    let outcome = apply_all(&[
        r#"{"error":{"code":429,"message":"Rate limit exceeded"},"choices":[]}"#,
        r#"{"error":{"code":503,"message":"No route"},"choices":[]}"#,
    ]);
    assert_eq!(outcome.error_code.as_deref(), Some("429"));
    assert_eq!(
        outcome.error_message.as_deref(),
        Some("Rate limit exceeded")
    );
}

#[test]
fn an_error_without_a_message_gets_a_fallback() {
    let mut outcome = StreamOutcome::default();
    assert!(parse_error_body(r#"{"error":{"code":502}}"#, &mut outcome));
    assert_eq!(
        outcome.error_message.as_deref(),
        Some("OpenRouter reported an error")
    );
    assert_eq!(outcome.error_type.as_deref(), Some("provider_error"));
}

#[test]
fn valid_json_that_is_not_an_object_is_not_a_chat_event() {
    let mut chat = ChatStream::default();
    assert!(chat.on_data("[]").is_err());
    assert!(chat.on_data("42").is_err());
}

#[test]
fn an_error_finish_is_terminal_for_answer_content_even_without_an_error_object() {
    let outcome = apply_all(&[
        r#"{"choices":[{"delta":{"content":"before"}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"error"}]}"#,
        concat!(
            r#"{"choices":[{"delta":{"content":"discard"},"finish_reason":"stop"}],"#,
            r#""usage":{"cost":0}}"#,
        ),
        "[DONE]",
    ]);
    assert_eq!(outcome.text, "before");
    assert_eq!(outcome.usage.cost, Some(0.0));
    assert!(!stream_complete(&outcome));
}
