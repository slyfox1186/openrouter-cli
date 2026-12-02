use super::*;

const MODES: &[&str] = &["fast", "slow"];
const KINDS: &[&str] = &["Alpha", "Beta"];

/// A root with options of every kind and an optional query, a command with a required
/// positional, one with two, one whose last positional takes the rest, and a command that only
/// groups others.
fn grammar() -> Command {
    Command::new("tool", "A test tool.", "GENERAL")
        .option(Opt::flag("-v,--version", "Show the version").role(Role::Version))
        .option(Opt::value("-m,--model", "Model"))
        .option(Opt::value("-f,--file", "File").repeatable())
        .option(Opt::value("--mode", "Mode").check(Check::OneOf(MODES)))
        .option(Opt::value("--kind", "Kind").check(Check::OneOfAnyCase(KINDS)))
        .option(Opt::value("-n,--count", "Count").check(Check::WholeNumber { min: 1, max: 10 }))
        .option(Opt::value("--limit", "Limit").check(Check::WholeNumber {
            min: 1,
            max: i64::MAX,
        }))
        .option(Opt::flag("-x,--verbose", "Verbose"))
        .option(Opt::flag("-a", "All"))
        .positional(Positional::new("query", "The question"))
        .command(
            Command::new("run", "Run a target", "OPTIONS")
                .option(Opt::flag("--dry", "Dry run"))
                .positional(Positional::new("target", "Target").required()),
        )
        .command(
            Command::new("pair", "Two things", "OPTIONS")
                .positional(Positional::new("first", "First").required())
                .positional(Positional::new("second", "Second").required()),
        )
        .command(
            Command::new("tag", "Tags", "OPTIONS")
                .positional(Positional::new("name", "Name").required())
                .positional(Positional::new("tags", "Tags").required().many()),
        )
        .command(
            Command::new("group", "Groups", "OPTIONS")
                .command_required()
                .command(
                    Command::new("add", "Add", "OPTIONS")
                        .positional(Positional::new("name", "Name").required()),
                )
                .command(Command::new("list", "List", "OPTIONS")),
        )
}

fn words(line: &[&str]) -> Vec<String> {
    line.iter().map(|word| (*word).to_owned()).collect()
}

/// Runs `check` on the matches of a line that must parse.
fn with_run(line: &[&str], check: impl FnOnce(&Matches<'_>)) {
    let root = grammar();
    match parse(&root, words(line)) {
        Ok(Parsed::Run(matches)) => check(&matches),
        other => panic!("{line:?} did not parse to a run: {other:?}"),
    }
}

fn refusal(line: &[&str]) -> String {
    let root = grammar();
    match parse(&root, words(line)) {
        Err(UsageError(text)) => text,
        other => panic!("{line:?} was not refused: {other:?}"),
    }
}

/// The path of the help page a line asks for.
fn help_path(line: &[&str]) -> String {
    let root = grammar();
    match parse(&root, words(line)) {
        Ok(Parsed::Help(command, path)) => {
            assert_eq!(path.rsplit(' ').next(), Some(command.name), "{line:?}");
            path
        }
        other => panic!("{line:?} did not ask for help: {other:?}"),
    }
}

fn is_version(line: &[&str]) -> bool {
    let root = grammar();
    matches!(parse(&root, words(line)), Ok(Parsed::Version))
}

#[test]
fn command_name_wins_over_the_root_positional() {
    with_run(&["run", "t"], |matches| {
        assert_eq!(matches.value("query"), "");
        let child = matches.child.as_deref().expect("run");
        assert_eq!(child.command.name, "run");
        assert_eq!(child.path, "tool run");
        assert_eq!(child.value("target"), "t");
        assert_eq!(matches.leaf().path, "tool run");
    });
    with_run(&["q", "run", "t"], |matches| {
        assert_eq!(matches.value("query"), "q");
        assert_eq!(matches.leaf().value("target"), "t");
    });
    with_run(&["group", "add", "n"], |matches| {
        assert_eq!(matches.leaf().path, "tool group add");
        assert_eq!(matches.leaf().value("name"), "n");
    });
    // Inside a command, the name of a command it does not have is an ordinary word.
    assert_eq!(
        refusal(&["run", "t", "run"]),
        "run: The following argument was not expected: run"
    );
}

#[test]
fn option_value_is_the_next_argument_even_when_it_starts_with_a_dash() {
    with_run(&["-m", "--model", "q"], |matches| {
        assert_eq!(matches.value("model"), "--model");
        assert_eq!(matches.value("query"), "q");
    });
    with_run(&["-m", "-x", "q"], |matches| {
        assert_eq!(matches.value("model"), "-x");
        assert!(!matches.flag("verbose"));
    });
    with_run(&["--model", "-h", "q"], |matches| {
        assert_eq!(matches.value("model"), "-h")
    });
    with_run(&["--model", "--", "q"], |matches| {
        assert_eq!(matches.value("model"), "--");
        assert_eq!(matches.value("query"), "q");
    });
}

#[test]
fn inline_and_attached_values() {
    with_run(&["--model=a", "q"], |matches| {
        assert_eq!(matches.value("model"), "a")
    });
    with_run(&["--model=a=b", "q"], |matches| {
        assert_eq!(matches.value("model"), "a=b")
    });
    with_run(&["-mVALUE", "q"], |matches| {
        assert_eq!(matches.value("model"), "VALUE")
    });
    with_run(&["-m", "VALUE", "q"], |matches| {
        assert_eq!(matches.value("model"), "VALUE")
    });
    // A short name keeps everything after the letter, an equals sign included.
    with_run(&["-m=VALUE", "q"], |matches| {
        assert_eq!(matches.value("model"), "=VALUE")
    });
    // An empty inline value falls through to the next argument.
    with_run(&["--model=", "x", "q"], |matches| {
        assert_eq!(matches.value("model"), "x");
        assert_eq!(matches.value("query"), "q");
    });
    assert_eq!(refusal(&["--model="]), "--model: 1 required TEXT missing");
}

#[test]
fn flags_accept_written_values() {
    with_run(&["--verbose"], |matches| assert!(matches.flag("verbose")));
    with_run(&["--verbose=true"], |matches| {
        assert!(matches.flag("verbose"))
    });
    with_run(&["--verbose=false"], |matches| {
        assert!(!matches.flag("verbose"));
        assert_eq!(matches.given_count("verbose"), 1);
    });
    with_run(&["--verbose=YES"], |matches| {
        assert!(matches.flag("verbose"))
    });
    with_run(&["--verbose=off"], |matches| {
        assert!(!matches.flag("verbose"))
    });
    with_run(&["--verbose=3"], |matches| assert!(matches.flag("verbose")));
    with_run(&["--verbose=0"], |matches| {
        assert!(!matches.flag("verbose"))
    });
    with_run(&["--verbose=-1"], |matches| {
        assert!(!matches.flag("verbose"))
    });
    with_run(&[], |matches| {
        assert!(!matches.flag("verbose"));
        assert_eq!(matches.given_count("verbose"), 0);
    });
    assert_eq!(
        refusal(&["--verbose=maybe"]),
        "Could not convert: --verbose = maybe"
    );
}

#[test]
fn short_flags_combine() {
    with_run(&["-xa", "q"], |matches| {
        assert!(matches.flag("verbose"));
        assert_eq!(matches.given_count("verbose"), 1);
        assert_eq!(matches.value("query"), "q");
    });
    // A value option after flags in one word takes the rest of the word.
    with_run(&["-xmVALUE"], |matches| {
        assert!(matches.flag("verbose"));
        assert_eq!(matches.value("model"), "VALUE");
    });
}

#[test]
fn repeatable_options_collect_and_others_refuse_a_second_value() {
    with_run(&["-f", "a", "--file", "b", "-fc", "q"], |matches| {
        assert_eq!(matches.values("file"), ["a", "b", "c"]);
        assert_eq!(matches.given_count("file"), 3);
    });
    assert_eq!(
        refusal(&["-m", "a", "-m", "b", "q"]),
        "--model: At most 1 required but received 2"
    );
    assert_eq!(
        refusal(&["--mode", "fast", "--mode=slow", "--mode", "fast"]),
        "--mode: At most 1 required but received 3"
    );
    // A flag given twice is not an error.
    with_run(&["-x", "--verbose"], |matches| {
        assert!(matches.flag("verbose"))
    });
}

#[test]
fn listed_values_are_matched_exactly() {
    with_run(&["--mode", "fast"], |matches| {
        assert_eq!(matches.value("mode"), "fast")
    });
    assert_eq!(
        refusal(&["--mode", "quick"]),
        "--mode: quick not in {fast,slow}"
    );
    assert_eq!(
        refusal(&["--mode", "FAST"]),
        "--mode: FAST not in {fast,slow}"
    );
}

#[test]
fn listed_values_in_any_case_are_stored_as_listed() {
    with_run(&["--kind", "alpha"], |matches| {
        assert_eq!(matches.value("kind"), "Alpha")
    });
    with_run(&["--kind=BETA"], |matches| {
        assert_eq!(matches.value("kind"), "Beta")
    });
    assert_eq!(
        refusal(&["--kind", "gamma"]),
        "--kind: gamma not in {Alpha,Beta}"
    );
}

#[test]
fn whole_numbers_are_checked_against_their_range() {
    with_run(&["-n", "1"], |matches| {
        assert_eq!(matches.value("count"), "1")
    });
    with_run(&["--count", "10"], |matches| {
        assert_eq!(matches.value("count"), "10")
    });
    with_run(&["--limit", "9223372036854775807"], |matches| {
        assert_eq!(matches.value("limit"), "9223372036854775807");
    });
    for bad in [
        "0",
        "11",
        "1.5",
        "30.0",
        "1e1",
        "x",
        "",
        "-1",
        "99999999999999999999",
    ] {
        assert_eq!(
            refusal(&["--count", bad]),
            format!("--count: Value {bad} not in range [1 - 10]"),
            "{bad}"
        );
    }
    let limit = format!("--limit: Value 0 not in range [1 - {}]", i64::MAX);
    assert_eq!(refusal(&["--limit", "0"]), limit);
}

#[test]
fn a_whole_number_is_plain_decimal_with_no_leading_zero() {
    for good in ["7", "+7", " 7 ", "10"] {
        with_run(&["--count", good], |matches| {
            assert_eq!(
                matches.value("count"),
                good.trim().trim_start_matches('+'),
                "{good}"
            );
        });
    }
    // Version 0.1.14 read `010` as octal 8; here it is refused, never read as ten.
    for bad in ["010", "07", "00", "+07", "0x7", "0o7", "0b1", "1_0", "1'0"] {
        assert_eq!(
            refusal(&["--count", bad]),
            format!("--count: Value {bad} not in range [1 - 10]"),
            "{bad}"
        );
    }
}

#[test]
fn missing_value_at_the_end_names_the_value_type() {
    assert_eq!(refusal(&["-m"]), "--model: 1 required TEXT missing");
    assert_eq!(refusal(&["q", "--file"]), "--file: 1 required TEXT missing");
    assert_eq!(
        refusal(&["--mode"]),
        "--mode: 1 required TEXT:{fast,slow} missing"
    );
    assert_eq!(
        refusal(&["--kind"]),
        "--kind: 1 required TEXT:{Alpha,Beta} missing"
    );
    assert_eq!(
        refusal(&["-n"]),
        "--count: 1 required INT:INT in [1 - 10] missing"
    );
    assert_eq!(
        refusal(&["--limit"]),
        "--limit: 1 required INT:POSITIVE missing"
    );
}

#[test]
fn required_positionals_and_commands() {
    assert_eq!(refusal(&["run"]), "target is required");
    assert_eq!(refusal(&["pair", "a"]), "second is required");
    assert_eq!(refusal(&["pair"]), "first is required");
    assert_eq!(refusal(&["tag", "n"]), "tags is required");
    assert_eq!(refusal(&["group"]), "A subcommand is required");
    assert_eq!(refusal(&["group", "bogus"]), "A subcommand is required");
    assert_eq!(refusal(&["group", "add"]), "name is required");
    // An optional positional may be left out.
    with_run(&[], |matches| assert_eq!(matches.value("query"), ""));
    with_run(&["tag", "n", "a", "b", "c"], |matches| {
        assert_eq!(matches.leaf().values("tags"), ["a", "b", "c"]);
    });
}

#[test]
fn value_errors_come_before_missing_positionals_and_those_before_extra_arguments() {
    assert_eq!(
        refusal(&["--mode", "bad", "--bogus"]),
        "--mode: bad not in {fast,slow}"
    );
    assert_eq!(
        refusal(&["run", "--dry=maybe"]),
        "Could not convert: --dry = maybe"
    );
    assert_eq!(refusal(&["run", "--bogus"]), "target is required");
    // The root's options are checked before the command's.
    assert_eq!(
        refusal(&["--mode", "bad", "run", "--dry=maybe"]),
        "--mode: bad not in {fast,slow}"
    );
}

#[test]
fn unexpected_arguments_are_listed_under_the_command_that_got_them() {
    assert_eq!(
        refusal(&["a", "b"]),
        "tool: The following argument was not expected: b"
    );
    assert_eq!(
        refusal(&["a", "b", "c"]),
        "tool: The following arguments were not expected: b c"
    );
    assert_eq!(
        refusal(&["--bogus"]),
        "tool: The following argument was not expected: --bogus"
    );
    assert_eq!(
        refusal(&["-z", "q"]),
        "tool: The following argument was not expected: -z"
    );
    assert_eq!(
        refusal(&["run", "t", "--zz"]),
        "run: The following argument was not expected: --zz"
    );
    assert_eq!(
        refusal(&["pair", "a", "b", "c"]),
        "pair: The following argument was not expected: c"
    );
    // Root options are not known inside a command.
    assert_eq!(
        refusal(&["run", "t", "-m", "x"]),
        "run: The following arguments were not expected: -m x"
    );
    // Text that cannot start an option name is a word.
    with_run(&["---x"], |matches| {
        assert_eq!(matches.value("query"), "---x")
    });
    with_run(&["-"], |matches| assert_eq!(matches.value("query"), "-"));
    with_run(&["-!"], |matches| assert_eq!(matches.value("query"), "-!"));
}

#[test]
fn double_dash_ends_options() {
    with_run(&["--", "-x"], |matches| {
        assert_eq!(matches.value("query"), "-x");
        assert!(!matches.flag("verbose"));
    });
    with_run(&["--", "run"], |matches| {
        assert_eq!(matches.value("query"), "run");
        assert!(matches.child.is_none());
    });
    with_run(&["-m", "x", "--"], |matches| {
        assert_eq!(matches.value("model"), "x");
        assert_eq!(matches.value("query"), "");
    });
    // The message shows where the -- stood.
    assert_eq!(
        refusal(&["--", "a", "b"]),
        "tool: The following arguments were not expected: -- b"
    );
    assert_eq!(
        refusal(&["run", "--", "a", "b"]),
        "run: The following arguments were not expected: -- b"
    );
    with_run(&["run", "--", "-t"], |matches| {
        assert_eq!(matches.leaf().value("target"), "-t")
    });
    // A command with every positional filled hands what follows back to its parent, which
    // reads it as usual.
    with_run(&["pair", "a", "b", "--", "q"], |matches| {
        assert_eq!(matches.leaf().value("second"), "b");
        assert_eq!(matches.value("query"), "q");
    });
    assert_eq!(
        refusal(&["pair", "a", "b", "--", "--bogus"]),
        "tool: The following argument was not expected: --bogus"
    );
    assert_eq!(
        refusal(&["tag", "n", "t1", "--", "t2", "t3"]),
        "tool: The following argument was not expected: t3"
    );
    assert_eq!(
        refusal(&["group", "list", "--", "x"]),
        "group: The following argument was not expected: x"
    );
}

#[test]
fn negative_numbers_are_words() {
    with_run(&["-5"], |matches| assert_eq!(matches.value("query"), "-5"));
    with_run(&["-1.5"], |matches| {
        assert_eq!(matches.value("query"), "-1.5")
    });
    with_run(&["-.5"], |matches| {
        assert_eq!(matches.value("query"), "-.5")
    });
    with_run(&["run", "-3"], |matches| {
        assert_eq!(matches.leaf().value("target"), "-3")
    });
    // A dot not followed by a digit is an option name.
    assert_eq!(
        refusal(&["-.x"]),
        "tool: The following argument was not expected: -.x"
    );
}

#[test]
fn digit_option_is_an_option_and_other_digits_stay_words() {
    let root = Command::new("tool", "", "GENERAL")
        .option(Opt::flag("-1,--one", "One"))
        .positional(Positional::new("query", ""));
    match parse(&root, words(&["-1", "-5"])) {
        Ok(Parsed::Run(matches)) => {
            assert!(matches.flag("one"));
            assert_eq!(matches.value("query"), "-5");
        }
        other => panic!("not parsed: {other:?}"),
    }
}

#[test]
fn help_wins_over_every_later_error() {
    assert_eq!(help_path(&["-h"]), "tool");
    assert_eq!(help_path(&["--help"]), "tool");
    assert_eq!(help_path(&["--bogus", "-h"]), "tool");
    assert_eq!(help_path(&["-m", "a", "-m", "b", "-h"]), "tool");
    assert_eq!(help_path(&["--mode", "bad", "-h"]), "tool");
    assert_eq!(help_path(&["a", "b", "c", "--help"]), "tool");
    assert_eq!(help_path(&["group", "-h"]), "tool group");
    assert_eq!(help_path(&["run", "-h"]), "tool run");
    assert_eq!(
        help_path(&["run", "t", "extra", "--dry=maybe", "--help"]),
        "tool run"
    );
    // An error found while reading the arguments comes first.
    assert_eq!(
        refusal(&["--help", "-m"]),
        "--model: 1 required TEXT missing"
    );
    // A value option takes -h as its value.
    with_run(&["-m", "-h", "q"], |matches| {
        assert_eq!(matches.value("model"), "-h")
    });
}

#[test]
fn help_is_for_the_deepest_command_given() {
    assert_eq!(help_path(&["-h", "run"]), "tool run");
    assert_eq!(help_path(&["--help", "group", "add"]), "tool group add");
    assert_eq!(help_path(&["group", "-h", "add"]), "tool group add");
    assert_eq!(help_path(&["group", "add", "-h"]), "tool group add");
    assert_eq!(help_path(&["-h", "--", "run"]), "tool");
}

#[test]
fn version_comes_after_help() {
    assert!(is_version(&["-v"]));
    assert!(is_version(&["--version"]));
    assert!(is_version(&["--version", "extra", "more"]));
    assert!(is_version(&["--bogus", "--version"]));
    assert!(is_version(&["--version", "--mode", "bad"]));
    assert!(is_version(&["-v", "run"]));
    assert!(is_version(&["-v", "group"]));
    assert_eq!(help_path(&["-v", "-h"]), "tool");
    assert_eq!(help_path(&["-h", "-v"]), "tool");
    // The version flag belongs to the root only.
    assert_eq!(
        refusal(&["run", "t", "-v"]),
        "run: The following argument was not expected: -v"
    );
}

#[test]
fn option_name_prefers_the_first_long_name() {
    assert_eq!(
        Opt::value("-q,--quant,--quantization", "").name(),
        "--quant"
    );
    assert_eq!(Opt::flag("-a", "").name(), "-a");
    let option = Opt::value("-q,--quant,--quantization", "");
    assert_eq!(option.short, Some('q'));
    assert_eq!(option.long, ["quant", "quantization"]);
    with_run(&["--kind", "alpha", "--model", "m", "q"], |matches| {
        assert_eq!(matches.value("missing"), "");
        assert!(matches.values("missing").is_empty());
        assert!(!matches.flag("model"));
    });
}
