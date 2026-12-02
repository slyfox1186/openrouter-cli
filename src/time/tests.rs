use super::*;

#[test]
fn civil_dates_round_trip_across_four_centuries() {
    let mut expected = days_from_civil(1900, 1, 1);
    for year in 1900..2300 {
        for month in 1..=12 {
            for day in 1..=days_in_month(year, month) {
                assert_eq!(days_from_civil(year, month, day), expected);
                assert_eq!(civil_from_days(expected), (year, month, day));
                expected += 1;
            }
        }
    }
    assert_eq!(days_from_civil(1970, 1, 1), 0);
}

#[test]
fn timestamps_format_and_parse() {
    assert_eq!(format_iso_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_iso_utc(1_793_000_000), "2026-10-26T07:33:20Z");
    assert_eq!(parse_iso_utc("2026-10-26T07:33:20Z"), Some(1_793_000_000));
    assert_eq!(parse_iso_utc("2024-02-29T23:59:59Z"), Some(1_709_251_199));
}

#[test]
fn malformed_timestamps_and_dates_are_refused() {
    for text in [
        "",
        "2026-10-26 10:13:20Z",
        "2026-10-26T10:13:20",
        "2026-10-26T10:13:20+00",
        "2026-13-01T00:00:00Z",
        "2026-02-30T00:00:00Z",
        "2026-10-26T24:00:00Z",
        "2026-10-26T10:60:00Z",
        "2026-10-26T10:13:60Z",
        "2026-1-26T10:13:20ZZ",
        " 026-10-26T10:13:20Z",
    ] {
        assert_eq!(parse_iso_utc(text), None, "{text}");
    }
    assert_eq!(parse_date("2026-11-08"), Some(days_from_civil(2026, 11, 8)));
    for text in [
        "2026-11-08junk",
        "2026-00-10",
        "2026-11-31",
        "2025-02-29",
        "2026-11-8",
    ] {
        assert_eq!(parse_date(text), None, "{text}");
    }
    assert_eq!(format_date(days_from_civil(2026, 11, 8) - 8), "2026-10-31");
}

#[test]
fn the_current_time_parses_back_to_itself() {
    let now = utc_now_iso();
    let seconds = parse_iso_utc(&now);
    assert!(seconds.is_some(), "{now}");
    assert_eq!(seconds.map(format_iso_utc), Some(now));
}

#[test]
fn times_before_the_epoch_format_on_the_right_day() {
    assert_eq!(format_iso_utc(-1), "1969-12-31T23:59:59Z");
    assert_eq!(format_date(-1), "1969-12-31");
    assert_eq!(parse_date("1969-12-31"), Some(-1));
    assert_eq!(parse_iso_utc("1969-12-31T23:59:59Z"), Some(-1));
}

#[test]
fn leap_days_follow_the_gregorian_century_rule() {
    assert!(parse_date("2000-02-29").is_some());
    assert!(parse_date("2024-02-29").is_some());
    assert_eq!(parse_date("1900-02-29"), None);
    assert_eq!(parse_date("2100-02-29"), None);
}

#[test]
fn non_ascii_text_never_reaches_a_slice() {
    for text in [
        "2026-10-26T07:33:2\u{e9}",
        "\u{e9}026-10-26T07:33:20Z",
        "2026-1\u{e9}-26",
    ] {
        assert_eq!(parse_iso_utc(text), None, "{text}");
        assert_eq!(parse_date(text), None, "{text}");
    }
}
