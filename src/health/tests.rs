use super::*;

fn rows(raw: Value) -> Vec<Endpoint> {
    read_endpoints(
        json!({"data":{"endpoints":raw}}).to_string().as_bytes(),
        Some("author/model"),
    )
    .expect("endpoints")
}

#[test]
fn public_assessment_handles_boundaries_and_nullable_measurements() {
    let data = rows(json!([
        {"tag":"a","status":-1,"uptime_last_5m":79.999},
        {"tag":"b","uptime_last_5m":80},
        {"tag":"c","status":0,"uptime_last_5m":98},
        {"tag":"d","status":1,"uptime_last_5m":98},
        {"tag":"e","uptime_last_5m":100},
        {"tag":"f","status":0,"uptime_last_5m":"0","uptime_last_1d":101,
         "latency_last_30m":{"p50":0,"p75":-1,"p90":"1","p99":2}}
    ]));
    assert_eq!(
        data.iter().map(classify).collect::<Vec<_>>(),
        vec![
            Health::Unhealthy,
            Health::Degraded,
            Health::Healthy,
            Health::Degraded,
            Health::Unknown,
            Health::Unknown
        ]
    );
    let row = endpoint_json(&data[5]);
    assert_eq!(
        row["latency_last_30m"],
        json!({"p50":0.0,"p75":null,"p90":null,"p99":2.0})
    );
    assert!(row["uptime_last_1d"].is_null());
    assert!(row["zdr"].is_null());
}

#[test]
fn unreadable_row_cannot_hide_a_sibling() {
    for raw in [
        json!([{"tag":"a"},{"tag":null}]),
        json!([{"tag":""}]),
        json!([{"tag":"a//b"}]),
    ] {
        let body = json!({"data":{"endpoints":raw}}).to_string();
        assert!(read_endpoints(body.as_bytes(), Some("a/b")).is_err());
    }
    assert!(
        read_endpoints(
            br#"{"data":{"id":"other/model","endpoints":[]}}"#,
            Some("a/b")
        )
        .is_err()
    );
}

#[test]
fn sibling_and_duplicate_state_never_justify_ignoring_a_healthy_route() {
    let data = rows(json!([
        {"tag":"a","status":0,"uptime_last_5m":0},
        {"tag":"a/fp8","status":0,"uptime_last_5m":100},
        {"tag":"b","status":0,"uptime_last_5m":0},
        {"tag":"b"},
        {"tag":"c","status":0,"uptime_last_5m":78}
    ]));
    let mut provider = json!({"zdr":true, "only":["a","b","c"]});
    restrict(&data, &[], false, &mut provider).expect("normal");
    assert_eq!(provider["ignore"], json!(["c"]));
    assert_eq!(provider["only"], json!(["a", "b", "c"]));
    let mut provider = json!({"zdr":true});
    restrict(&data, &[], true, &mut provider).expect("strict");
    assert_eq!(provider["only"], json!(["a/fp8"]));
    assert_eq!(provider["zdr"], true);
}

#[test]
fn strict_only_requires_explicit_premium_routes_and_consistent_matches() {
    for tag in ["vendor/us", "vendor/variant/eu-west-3"] {
        let data = rows(json!([{"tag":tag,"status":0,"uptime_last_5m":99}]));
        let mut provider = json!({});
        restrict(&data, &["vendor".to_owned()], true, &mut provider).expect("existing scope");
        assert_eq!(provider["only"], json!(["vendor"]));
        restrict(&data, &[tag.to_owned()], true, &mut provider).expect("explicit");
        assert_eq!(provider["only"], json!([tag]));
    }
    let data =
        rows(json!([{"tag":"vendor","status":0,"uptime_last_5m":99},{"tag":"vendor/region"}]));
    let mut provider = json!({});
    assert!(restrict(&data, &[], true, &mut provider).is_err());
    assert!(provider.get("only").is_none());
}

#[test]
fn catalog_id_cannot_control_the_endpoint_path() {
    assert_eq!(
        endpoint_path("author/name:free?#%").unwrap(),
        "/models/author/name%3Afree%3F%23%25/endpoints"
    );
    for id in ["author/..", "./slug", "a/b/c", "//", "author/", "bare"] {
        assert!(endpoint_path(id).is_err());
    }
}

#[test]
fn default_preflight_does_not_use_an_opt_in_tier_to_rescue_an_unhealthy_provider() {
    let model = ModelInfo {
        open_weights: Some(false),
        ..Default::default()
    };
    let mut data = rows(json!([
        {"tag":"openai","status":0,"uptime_last_5m":12},
        {"tag":"openai/flex","status":0,"uptime_last_5m":100},
        {"tag":"openai/fast","service_tier":"priority","status":0,"uptime_last_5m":100},
        {"tag":"openai/ultrafast","service_tier":"ultrafast"}
    ]));
    let base = ["openai".into()];
    data.retain(|e| in_standard_pool(e, &base, &model));
    assert_eq!(data.len(), 1);
    assert_eq!(check_candidates(&data).unwrap_err().code, Exit::Api);
}

#[test]
fn healthy_default_under_an_existing_base_does_not_need_an_exact_paid_pin() {
    let model = ModelInfo {
        open_weights: Some(false),
        ..Default::default()
    };
    let base = ["openai".into()];
    let mut data = rows(json!([
        {"tag":"openai/default","status":0,"uptime_last_5m":99},
        {"tag":"openai/flex","service_tier":"flex"}
    ]));
    data.retain(|e| in_standard_pool(e, &base, &model));
    let mut provider = json!({"only":["openai"]});
    restrict(&data, &base, true, &mut provider).expect("healthy standard route");
    assert_eq!(provider["only"], json!(["openai"]));
}

#[test]
fn priority_routing_distinguishes_open_and_closed_models_and_explicit_selectors() {
    let data = rows(json!([{"tag":"vendor/fast","service_tier":"priority"}]));
    let endpoint = &data[0];
    for (open_weights, expected) in [(Some(true), true), (Some(false), false), (None, true)] {
        let model = ModelInfo {
            open_weights,
            ..Default::default()
        };
        assert_eq!(in_standard_pool(endpoint, &[], &model), expected);
        assert!(in_standard_pool(
            endpoint,
            &["vendor/priority".into()],
            &model
        ));
    }
}
