use super::{ProxyChoice, proxy_choice};

fn choice(scheme: &str, host: &str, env: &[(&str, &str)]) -> ProxyChoice {
    proxy_choice(scheme, host, |name| {
        env.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

fn used(variable: &'static str, value: &str) -> ProxyChoice {
    ProxyChoice::Use {
        variable,
        value: value.to_owned(),
    }
}

#[test]
fn no_variable_means_a_direct_connection() {
    assert_eq!(choice("https", "openrouter.ai", &[]), ProxyChoice::Direct);
    assert_eq!(
        choice("https", "openrouter.ai", &[("ALL_PROXY", "")]),
        ProxyChoice::Direct
    );
    assert_eq!(
        choice("https", "openrouter.ai", &[("NO_PROXY", "*")]),
        ProxyChoice::Direct
    );
}

#[test]
fn the_scheme_variable_outranks_the_general_one_and_lowercase_outranks_uppercase() {
    let all = [
        ("https_proxy", "http://a:1"),
        ("HTTPS_PROXY", "http://b:1"),
        ("all_proxy", "http://c:1"),
        ("ALL_PROXY", "http://d:1"),
        ("http_proxy", "http://e:1"),
    ];
    assert_eq!(
        choice("https", "openrouter.ai", &all),
        used("https_proxy", "http://a:1")
    );
    assert_eq!(
        choice("https", "openrouter.ai", &all[1..]),
        used("HTTPS_PROXY", "http://b:1")
    );
    assert_eq!(
        choice("https", "openrouter.ai", &all[2..]),
        used("all_proxy", "http://c:1")
    );
    assert_eq!(
        choice("https", "openrouter.ai", &all[3..]),
        used("ALL_PROXY", "http://d:1")
    );
    assert_eq!(
        choice("https", "openrouter.ai", &all[4..]),
        ProxyChoice::Direct
    );
    assert_eq!(
        choice("http", "localhost", &all),
        used("http_proxy", "http://e:1")
    );
    assert_eq!(
        choice("http", "localhost", &all[..4]),
        used("all_proxy", "http://c:1")
    );
}

#[test]
fn plain_http_ignores_the_uppercase_variable_and_the_https_ones() {
    for name in ["HTTP_PROXY", "https_proxy", "HTTPS_PROXY"] {
        assert_eq!(
            choice("http", "127.0.0.1", &[(name, "http://p:1")]),
            ProxyChoice::Direct
        );
    }
}

#[test]
fn an_empty_value_counts_as_unset() {
    let env = [
        ("all_proxy", ""),
        ("ALL_PROXY", "socks5h://p:9050"),
        ("no_proxy", ""),
    ];
    assert_eq!(
        choice("https", "openrouter.ai", &env),
        used("ALL_PROXY", "socks5h://p:9050")
    );
}

#[test]
fn an_unusable_value_is_still_chosen_so_the_request_cannot_go_direct() {
    let env = [("ALL_PROXY", "::not a proxy::")];
    assert_eq!(
        choice("https", "openrouter.ai", &env),
        used("ALL_PROXY", "::not a proxy::")
    );
}

/// True when a request to `host` with this no-proxy list still goes through the proxy.
fn through(host: &str, list: &str) -> bool {
    choice(
        "https",
        host,
        &[("ALL_PROXY", "http://p:1"), ("NO_PROXY", list)],
    ) != ProxyChoice::Direct
}

#[test]
fn the_no_proxy_list_matches_a_name_and_its_parent_domains() {
    for list in [
        "openrouter.ai",
        "OPENROUTER.AI",
        ".openrouter.ai",
        "openrouter.ai.",
        "ai",
        "api.openrouter.ai",
        "example.com,openrouter.ai",
        " example.com ,\topenrouter.ai ",
        "example.com,,openrouter.ai",
    ] {
        assert!(!through("api.openrouter.ai", list), "{list:?}");
        assert!(!through("API.OpenRouter.ai.", list), "{list:?}");
    }
    for list in [
        "penrouter.ai",
        "www.api.openrouter.ai",
        "*.openrouter.ai",
        "..openrouter.ai",
        "openrouter.ai:443",
        "api.openrouter.ai:443",
        "example.com;openrouter.ai",
        "example.com openrouter.ai",
        "example.com\nopenrouter.ai",
        " * ",
        "*,example.com",
        "example.com,*",
        ".",
        ",",
        "104.18.2.115",
    ] {
        assert!(through("api.openrouter.ai", list), "{list:?}");
    }
}

#[test]
fn the_no_proxy_list_matches_an_address_and_the_ranges_holding_it() {
    for list in [
        "127.0.0.1",
        "127.0.0.1/32",
        "127.0.0.1/032",
        "127.0.0.1/0",
        "127.0.0.9/24",
        "127.0.0.0/8",
        "127.0.0.1/1",
        "example.com ,127.0.0.1",
        " 127.0.0.1 , example.com",
    ] {
        assert!(!through("127.0.0.1", list), "{list:?}");
    }
    for list in [
        "127.0.0.2",
        "128.0.0.1/1",
        "0.0.0.0/0",
        "127.0.0.1/33",
        "127.0.0.1/",
        "127.0.0.1/ 32",
        "127.0.0.1/+32",
        "127.0.0.1/-1",
        "127.0.0.9/24x",
        "127.0.0.1/abc",
        "127.0.0.1/4294967328",
        "127.1",
        "0x7f.0.0.1",
        "127.0.0.1.",
        ".127.0.0.1",
        ".0.0.1",
        "[127.0.0.1]",
        "127.0.0.1:443",
        "::ffff:127.0.0.1",
        "example.com 127.0.0.1",
        "localhost",
    ] {
        assert!(through("127.0.0.1", list), "{list:?}");
    }
    for list in [
        "::1",
        "0:0:0:0:0:0:0:1",
        "::0.0.0.1",
        "::1/128",
        "::1/0128",
        "::1/127",
        "::1/64",
        "::1/0",
        "::/1",
        "::1 ",
    ] {
        assert!(!through("[::1]", list), "{list:?}");
    }
    for list in [
        "::2",
        "::2/127",
        "::1/129",
        "::1/",
        "::1/+128",
        "::1/-0",
        "::1/abc",
        "[::1]",
        "localhost",
        "0.0.0.1",
    ] {
        assert!(through("[::1]", list), "{list:?}");
    }
}

#[test]
fn lowercase_no_proxy_outranks_uppercase() {
    let env = [
        ("ALL_PROXY", "http://p:1"),
        ("no_proxy", "other.example"),
        ("NO_PROXY", "*"),
    ];
    assert_eq!(
        choice("https", "openrouter.ai", &env),
        used("ALL_PROXY", "http://p:1")
    );
}
