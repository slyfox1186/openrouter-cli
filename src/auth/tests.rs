use super::*;

const BASE64URL_CHARACTERS: &str =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode(text: &str) -> String {
    base64url(text.as_bytes())
}

#[test]
fn base64url_matches_the_rfc_4648_test_vectors_without_padding() {
    assert_eq!(encode(""), "");
    assert_eq!(encode("f"), "Zg");
    assert_eq!(encode("fo"), "Zm8");
    assert_eq!(encode("foo"), "Zm9v");
    assert_eq!(encode("foob"), "Zm9vYg");
    assert_eq!(encode("fooba"), "Zm9vYmE");
    assert_eq!(encode("foobar"), "Zm9vYmFy");
    assert_eq!(base64url(&[0xFB, 0xFF]), "-_8");
}

#[test]
fn pkce_challenge_matches_rfc_7636_appendix_b() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk").unwrap(),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn new_pkce_makes_a_fresh_86_character_verifier_and_its_s256_challenge() {
    let first = new_pkce().unwrap();
    assert_eq!(first.verifier.len(), 86);
    assert!(
        first
            .verifier
            .chars()
            .all(|symbol| BASE64URL_CHARACTERS.contains(symbol))
    );
    assert_eq!(first.challenge.len(), 43);
    assert_eq!(first.challenge, pkce_challenge(&first.verifier).unwrap());

    let second = new_pkce().unwrap();
    assert_ne!(second.verifier, first.verifier);
    assert_ne!(second.challenge, first.challenge);
}

#[test]
fn percent_encode_keeps_unreserved_characters_and_encodes_every_other_byte() {
    assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
    assert_eq!(
        percent_encode("openrouter-cli on box"),
        "openrouter-cli%20on%20box"
    );
    assert_eq!(percent_encode("a&b=c/d?e+f"), "a%26b%3Dc%2Fd%3Fe%2Bf");
    assert_eq!(percent_encode("caf\u{e9}"), "caf%C3%A9");
    assert_eq!(percent_encode(""), "");
}

#[test]
fn login_key_label_joins_its_words_with_dashes_and_never_holds_whitespace() {
    let challenge = "abc-_123XYZ";
    assert_eq!(
        login_key_label("JSERVERPC", challenge),
        "openrouter-cli-on-JSERVERPC-abc-_123"
    );
    assert_eq!(
        login_key_label("this PC", challenge),
        "openrouter-cli-on-this-PC-abc-_123"
    );
    assert_eq!(
        login_key_label("a\tb\nc\rd\x0ce\x0bf", challenge),
        "openrouter-cli-on-a-b-c-d-e-f-abc-_123"
    );
    assert_eq!(
        login_key_label("my_box.lan", challenge),
        "openrouter-cli-on-my_box.lan-abc-_123"
    );
}

#[test]
fn login_key_label_takes_a_short_challenge_whole() {
    assert_eq!(login_key_label("box", "abc"), "openrouter-cli-on-box-abc");
}

#[test]
fn each_login_attempt_gets_its_own_key_label() {
    assert_ne!(
        login_key_label("JSERVERPC", "AAAAAAAAtail"),
        login_key_label("JSERVERPC", "BBBBBBBBtail")
    );
}

#[test]
fn authorization_url_carries_the_challenge_and_label_but_no_callback_url() {
    let url = authorization_url("abc-_123", &login_key_label("this PC", "abc-_123"));
    assert_eq!(
        url,
        "https://openrouter.ai/auth?code_challenge=abc-_123&code_challenge_method=S256\
         &key_label=openrouter-cli-on-this-PC-abc-_123"
    );
    assert!(!url.contains("callback_url"));
    assert!(authorization_url("abc", "a&b c").ends_with("&key_label=a%26b%20c"));
}

#[test]
fn exchange_body_holds_the_code_verifier_and_s256_method() {
    let text = exchange_body("the-code", "the-verifier");
    assert_eq!(
        text,
        r#"{"code":"the-code","code_challenge_method":"S256","code_verifier":"the-verifier"}"#
    );
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body.as_object().unwrap().len(), 3);
    assert_eq!(body["code"], "the-code");
    assert_eq!(body["code_verifier"], "the-verifier");
    assert_eq!(body["code_challenge_method"], "S256");
}

#[test]
fn parse_exchange_returns_the_key() {
    let key = parse_exchange(r#"{"key": "sk-or-v1-abc", "user_id": "user_1"}"#).unwrap();
    assert_eq!(key.expose(), "sk-or-v1-abc");
}

#[test]
fn parse_exchange_rejects_responses_without_a_usable_key_and_never_echoes_them() {
    for text in [
        r#"{"user_id": "user_1"}"#,
        r#"{"key": 5}"#,
        r#"{"key": ""}"#,
        r#"{"key": null}"#,
        r#"{"key": "sk-or-v1-secret""#,
        r#"["sk-or-v1-secret"]"#,
        "",
        r#"{"key": "pending"}"#,
        r#"{"key": "sk-or-v1-a b"}"#,
        r#"{"key": "sk-or-v1-a\r\nX: y"}"#,
    ] {
        let error = parse_exchange(text).unwrap_err();
        assert_eq!(error.code, Exit::Api, "{text}");
        assert_eq!(error.message, EXCHANGE_ERROR, "{text}");
    }
}
