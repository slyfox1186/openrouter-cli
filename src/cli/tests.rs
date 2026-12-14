use super::*;
use crate::help::HelpStyle;

/// The release whose output the data files were captured from.
const CAPTURED_VERSION: &str = "0.1.14";
const HELP_HINT: &str = "\nRun with --help for more information.\n";
const GRAMMAR_PREFIX: &str = "openrouter-cli: ";

/// Usage-error cases: `== ARGS` (arguments separated by single spaces, so two spaces mean an
/// empty argument), then `exit N`, then `stdout: TEXT` when something was printed, then the
/// exact stderr.
const USAGE_ERRORS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/data/usage_errors.txt"
));
const USAGE_ERROR_COUNT: usize = 85;

macro_rules! help_page {
    ($stem:literal) => {
        (
            $stem,
            [
                help_page!(@file $stem, "40"),
                help_page!(@file $stem, "60"),
                help_page!(@file $stem, "80"),
                help_page!(@file $stem, "100"),
                help_page!(@file $stem, "color"),
            ],
        )
    };
    (@file $stem:literal, $kind:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/help/",
            $stem,
            ".",
            $kind,
            ".txt"
        ))
    };
}

/// Unchanged pages at widths 40, 60, 80 and 100, then in color at 80.
/// The refreshed overview and default descriptions have their own CLI assertions.
const HELP_PAGES: [(&str, [&str; 5]); 23] = [
    help_page!("root_find"),
    help_page!("root_save"),
    help_page!("root_remove"),
    help_page!("root_list"),
    help_page!("root_pin"),
    help_page!("root_unpin"),
    help_page!("root_models_find"),
    help_page!("root_models_save"),
    help_page!("root_models_remove"),
    help_page!("root_models_list"),
    help_page!("root_models_pin"),
    help_page!("root_models_unpin"),
    help_page!("root_group"),
    help_page!("root_group_add"),
    help_page!("root_group_list"),
    help_page!("root_login"),
    help_page!("root_logout"),
    help_page!("root_auth"),
    help_page!("root_status"),
    help_page!("root_account"),
    help_page!("root_account_balance"),
    help_page!("root_account_credits"),
    help_page!("root_account_keys"),
];
const HELP_STYLES: [HelpStyle; 5] = [
    HelpStyle {
        color: false,
        width: 40,
    },
    HelpStyle {
        color: false,
        width: 60,
    },
    HelpStyle {
        color: false,
        width: 80,
    },
    HelpStyle {
        color: false,
        width: 100,
    },
    HelpStyle {
        color: true,
        width: 80,
    },
];

fn words(line: &[&str]) -> Vec<String> {
    line.iter().map(|word| (*word).to_owned()).collect()
}

fn run(line: &[&str]) -> Invocation {
    match parse_command_line(words(line)) {
        Ok(CommandLine::Run(invocation)) => invocation,
        other => panic!("{line:?} did not parse to a command: {other:?}"),
    }
}

fn ask(line: &[&str]) -> AskArgs {
    match run(line) {
        Invocation::Ask(args) => *args,
        other => panic!("{line:?} is not a question: {other:?}"),
    }
}

fn with_current_version(text: &str) -> String {
    text.replace(CAPTURED_VERSION, env!("CARGO_PKG_VERSION"))
}

/// The page `--help` after `names` prints, rendered in `style`, and the command it is for.
fn help_page(grammar: &Command, names: &[&str], style: HelpStyle) -> String {
    let mut line = words(names);
    line.push("--help".to_owned());
    match parse(grammar, line) {
        Ok(Parsed::Help(command, path)) => {
            let content = root_help();
            let content = (path == PROGRAM).then_some(&content);
            render_help(command, &path, content, style)
        }
        other => panic!("{names:?} --help did not ask for help: {other:?}"),
    }
}

struct UsageCase {
    args: String,
    exit: i32,
    stdout: Option<String>,
    stderr: String,
}

fn usage_cases() -> Vec<UsageCase> {
    let mut cases: Vec<UsageCase> = Vec::new();
    for line in USAGE_ERRORS.lines() {
        if let Some(args) = line.strip_prefix("== ") {
            // The captured show commands used lowercase -q for quantization.
            let args = args.replace(" -q", " -Q");
            cases.push(UsageCase {
                args,
                exit: -1,
                stdout: None,
                stderr: String::new(),
            });
            continue;
        }
        let case = cases.last_mut().expect("a case starts with ==");
        if let Some(code) = line.strip_prefix("exit ").filter(|_| case.exit < 0) {
            case.exit = code.parse().expect("exit code");
        } else if let Some(text) = line.strip_prefix("stdout: ") {
            case.stdout = Some(format!("{}\n", with_current_version(text)));
        } else {
            case.stderr.push_str(line);
            case.stderr.push('\n');
        }
    }
    cases
}

fn expected_result(case: &UsageCase) -> Result<CommandLine, Refusal> {
    // The captured version accepted assignments to flags and kept '=' in short values.
    match case.args.as_str() {
        "show m -Q=zz" => {
            return Err(Refusal::Syntax(
                "use -Q followed by a space and a value".into(),
            ));
        }
        "find --refresh=maybe x" | "find --refresh=false" | "find --refresh=3" => {
            return Err(Refusal::Syntax("--refresh takes no value".into()));
        }
        _ => {}
    }
    // Two mistakes on one line: a missing model and a bad --zdr value. Either report is
    // correct; values are checked before required arguments, so --zdr is named.
    if case.args == "show -Q zz --zdr bad" {
        return Err(Refusal::Syntax("--zdr: bad not in {on,off}".to_owned()));
    }
    if case.exit == 0 {
        return Ok(CommandLine::Print(case.stdout.clone().unwrap_or_default()));
    }
    assert_eq!(case.exit, 2, "{}", case.args);
    if let Some(text) = case.stderr.strip_suffix(HELP_HINT) {
        return Err(Refusal::Syntax(text.to_owned()));
    }
    let text = case
        .stderr
        .strip_prefix(GRAMMAR_PREFIX)
        .and_then(|text| text.strip_suffix('\n'));
    let text = text.unwrap_or_else(|| panic!("unknown stderr for {}", case.args));
    Err(Refusal::Grammar(text.to_owned()))
}

#[test]
fn usage_errors_match_the_captured_reference() {
    let cases = usage_cases();
    assert_eq!(cases.len(), USAGE_ERROR_COUNT);
    let mut failures = Vec::new();
    for case in &cases {
        let args: Vec<String> = case.args.split(' ').map(str::to_owned).collect();
        let expected = expected_result(case);
        let actual = parse_command_line(args);
        if actual != expected {
            failures.push(format!(
                "{}\n  expected {expected:?}\n  actual   {actual:?}",
                case.args
            ));
        }
    }
    let (count, total) = (failures.len(), cases.len());
    assert!(
        failures.is_empty(),
        "{count} of {total} cases differ:\n{}",
        failures.join("\n")
    );
}

#[test]
fn help_pages_match_the_captured_reference() {
    let grammar = grammar();
    let mut failures = Vec::new();
    for (stem, pages) in HELP_PAGES {
        let names: Vec<&str> = stem.split('_').skip(1).collect();
        for (style, page) in HELP_STYLES.iter().zip(pages) {
            let expected = with_current_version(page);
            let actual = help_page(&grammar, &names, *style);
            if actual != expected {
                let report = format!("{stem} {style:?}\n--- expected\n{expected}");
                failures.push(format!("{report}--- actual\n{actual}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} help pages differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn help_lists_every_allowed_option_value() {
    fn check_command(command: &Command) {
        for option in &command.options {
            if let Check::OneOf(values) | Check::OneOfAnyCase(values) = option.check {
                let label = option.value_name.unwrap_or_default();
                let text = format!("{label} {}", option.help);
                for value in values {
                    assert!(
                        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                            .any(|word| word == *value),
                        "{} {} help omits {value}",
                        command.name,
                        option.name()
                    );
                }
            }
        }
        for child in &command.commands {
            check_command(child);
        }
    }
    check_command(&grammar());
}

#[test]
fn help_lines_print_the_page_for_the_deepest_command() {
    let grammar = grammar();
    let style = detect_help_style();
    let lines: [&[&str]; 7] = [
        &["--help"],
        &["-h", "show"],
        &["show", "--zdr", "on", "-h"],
        &["models", "find", "--help"],
        &["group", "-h"],
        &["--bogus", "-h"],
        &["-v", "-h"],
    ];
    let names: [&[&str]; 7] = [
        &[],
        &["show"],
        &["show"],
        &["models", "find"],
        &["group"],
        &[],
        &[],
    ];
    for (line, names) in lines.into_iter().zip(names) {
        let expected = CommandLine::Print(help_page(&grammar, names, style));
        assert_eq!(parse_command_line(words(line)), Ok(expected), "{line:?}");
    }
}

#[test]
fn version_prints_the_version_line() {
    let expected = CommandLine::Print(format!("openrouter-cli {}\n", env!("CARGO_PKG_VERSION")));
    assert_eq!(
        VERSION_TEXT,
        format!("openrouter-cli {}", env!("CARGO_PKG_VERSION"))
    );
    for line in [
        &["--version"][..],
        &["-v"],
        &["-v", "show"],
        &["--bogus", "--version"],
    ] {
        assert_eq!(
            parse_command_line(words(line)),
            Ok(expected.clone()),
            "{line:?}"
        );
    }
}

#[test]
fn question_with_every_option() {
    let args = ask(&[
        "-m",
        "openai/gpt-4o:deepinfra",
        "-f",
        "a.txt",
        "--file",
        "src/*.rs",
        "--role",
        "review",
        "-s",
        "Be brief",
        "-e",
        "high",
        "--max-output-tokens",
        "500",
        "-p",
        "deepinfra",
        "--provider",
        "together",
        "--any-provider",
        "--preflight",
        "--preflight-strict",
        "--privacy",
        "no-training",
        "--expect-model-id",
        "openai/gpt-4o",
        "--session",
        "s1",
        "What is FP8?",
    ]);
    assert_eq!(
        args,
        AskArgs {
            model: "openai/gpt-4o:deepinfra".to_owned(),
            files: words(&["a.txt", "src/*.rs"]),
            role: "review".to_owned(),
            role_given: true,
            system: "Be brief".to_owned(),
            effort: "high".to_owned(),
            hide_reasoning: false,
            max_output_tokens: 500,
            privacy: "no-training".to_owned(),
            quantization: String::new(),
            service_tier: String::new(),
            providers: words(&["deepinfra", "together"]),
            any_provider: true,
            preflight: true,
            preflight_strict: true,
            group: String::new(),
            expect_model_id: "openai/gpt-4o".to_owned(),
            session: "s1".to_owned(),
            query: "What is FP8?".to_owned(),
        }
    );
    assert!(args.is_review());
}

#[test]
fn named_query_can_appear_anywhere_among_question_options() {
    let expected = ask(&["-m", "x", "-f", "notes", "Why now?"]);
    for line in [
        &["-q", "Why now?", "-m", "x", "-f", "notes"][..],
        &["-m", "x", "--query", "Why now?", "-f", "notes"],
        &["-m", "x", "-f", "notes", "--query=Why now?"],
    ] {
        assert_eq!(ask(line), expected, "{line:?}");
    }
    assert_eq!(ask(&["--query=status", "-g", "team"]).query, "status");
    assert_eq!(ask(&["-q", "--help", "--session", "s"]).query, "--help");
    assert_eq!(ask(&["--query=a=b"]).query, "a=b");
    assert_eq!(ask(&["-q", "=value"]).query, "=value");
    assert_eq!(ask(&["-q", "fp8", "--quant=FP8"]).query, "fp8");
    assert_eq!(ask(&["-q", "-"]).query, "-");
}

#[test]
fn invalid_queries_are_refused() {
    for line in [
        &["-q"][..],
        &["--query"],
        &["-q", ""],
        &["--query="],
        &["--query=", "extra"],
        &["-q=why"],
        &["-qfp8"],
        &["-q", "one", "--query=two"],
        &["--query", "one", "two"],
        &["one", "-q", "two"],
        &["-q", "one", "status"],
        &["show", "m", "-q", "fp8"],
        &["-Q=fp8", "question"],
    ] {
        assert!(parse_command_line(words(line)).is_err(), "{line:?}");
    }
}

#[test]
fn zdr_and_quantization_are_question_options() {
    let args = ask(&["-m", "x", "-Q", "FP8", "--zdr", "on", "Why?"]);
    assert_eq!(args.quantization, "fp8");
    assert_eq!(args.privacy, "zdr");
    assert_eq!(
        ask(&["-m", "x", "--zdr", "off", "Why?"]).privacy,
        "no-training"
    );
    assert_eq!(
        ask(&["-m", "x", "--zdr", "on", "--privacy", "zdr", "Why?"]).privacy,
        "zdr"
    );
}

#[test]
fn reasoning_is_visible_by_default_and_conflicting_flags_are_refused() {
    let default = ask(&["-m", "x", "q"]);
    assert!(!default.hide_reasoning);
    assert_eq!(ask(&["-m", "x", "--show-reasoning", "q"]), default);
    assert!(ask(&["-m", "x", "--hide-reasoning", "q"]).hide_reasoning);
    for flags in [
        ["--hide-reasoning", "--show-reasoning"],
        ["--show-reasoning", "--hide-reasoning"],
    ] {
        let result = parse_command_line(words(&["-m", "x", flags[0], flags[1], "q"]));
        assert!(matches!(result, Err(Refusal::Grammar(_))));
    }
}

#[test]
fn plain_question_has_defaults() {
    let args = ask(&["-m", "x", "Why?"]);
    assert_eq!(
        args,
        AskArgs {
            model: "x".to_owned(),
            role: "plain".to_owned(),
            query: "Why?".to_owned(),
            ..AskArgs::default()
        }
    );
    assert!(!args.is_review());
    let args = ask(&["--role=plain", "q"]);
    assert_eq!(args.role, "plain");
    assert!(args.role_given);
}

#[test]
fn dash_query_reads_stdin_and_double_dash_protects_a_query() {
    assert_eq!(ask(&["-m", "x", "-"]).query, "-");
    assert_eq!(
        ask(&["-m", "x", "--", "-n is a flag?"]).query,
        "-n is a flag?"
    );
    assert_eq!(ask(&["-m", "x", "--", "status"]).query, "status");
    assert_eq!(ask(&["-m", "x", "-5"]).query, "-5");
}

#[test]
fn session_and_group_questions() {
    let args = ask(&["-m", "x", "--session", "review-1", "And then?"]);
    assert_eq!(args.session, "review-1");
    assert_eq!(args.query, "And then?");
    let args = ask(&["-g", "coders", "--session", "s", "Compare these"]);
    assert_eq!(args.group, "coders");
    assert_eq!(args.session, "s");
    assert_eq!(args.model, "");
    assert_eq!(ask(&["--group=coders", "q"]).group, "coders");
    assert_eq!(
        parse_command_line(words(&["--session", "", "q"])),
        Err(Refusal::Grammar("--session needs a name".to_owned()))
    );
}

#[test]
fn model_commands_at_the_top_level_and_under_models() {
    for prefix in [&[][..], &["models"]] {
        let line = |rest: &[&'static str]| [prefix, rest].concat();
        assert_eq!(
            run(&line(&["find", "--refresh", "qwen coder"])),
            Invocation::Find {
                name: "qwen coder".to_owned(),
                refresh: true
            }
        );
        assert_eq!(
            run(&line(&["find", "qwen"])),
            Invocation::Find {
                name: "qwen".to_owned(),
                refresh: false
            }
        );
        assert_eq!(
            run(&line(&[
                "show",
                "qwen/qwen3-32b",
                "-Q",
                "FP8",
                "--zdr",
                "on"
            ])),
            Invocation::Show {
                name: "qwen/qwen3-32b".to_owned(),
                filters: ShowFilters {
                    zdr: "on".to_owned(),
                    quantization: "fp8".to_owned()
                },
            }
        );
        assert_eq!(
            run(&line(&["show", "m", "--quantization=MXFP4", "--zdr=off"])),
            Invocation::Show {
                name: "m".to_owned(),
                filters: ShowFilters {
                    zdr: "off".to_owned(),
                    quantization: "mxfp4".to_owned()
                },
            }
        );
        assert_eq!(
            run(&line(&["show", "m", "--quant", "unknown"])),
            Invocation::Show {
                name: "m".to_owned(),
                filters: ShowFilters {
                    zdr: String::new(),
                    quantization: "unknown".to_owned()
                },
            }
        );
        assert_eq!(
            run(&line(&["show", "m"])),
            Invocation::Show {
                name: "m".to_owned(),
                filters: ShowFilters::default()
            }
        );
        assert_eq!(
            run(&line(&["save", "fast", "openai/gpt-4o-mini"])),
            Invocation::Save {
                alias: "fast".to_owned(),
                model_id: "openai/gpt-4o-mini".to_owned()
            }
        );
        let remove = Invocation::Remove {
            alias: "fast".to_owned(),
        };
        assert_eq!(run(&line(&["remove", "fast"])), remove);
        assert_eq!(run(&line(&["list"])), Invocation::List);
        assert_eq!(
            run(&line(&[
                "pin",
                "qwen/qwen3-32b",
                "deepinfra/fp8",
                "together",
                "groq"
            ])),
            Invocation::Pin {
                name: "qwen/qwen3-32b".to_owned(),
                tags: words(&["deepinfra/fp8", "together", "groq"]),
            }
        );
        assert_eq!(
            run(&line(&["unpin", "m"])),
            Invocation::Unpin {
                name: "m".to_owned()
            }
        );
    }
}

#[test]
fn group_commands() {
    assert_eq!(
        run(&[
            "group",
            "add",
            "coders",
            "openai/gpt-4o,qwen/qwen3-32b:groq"
        ]),
        Invocation::GroupAdd {
            name: "coders".to_owned(),
            list: "openai/gpt-4o,qwen/qwen3-32b:groq".to_owned(),
        }
    );
    assert_eq!(
        run(&["group", "remove", "coders"]),
        Invocation::GroupRemove {
            name: "coders".to_owned(),
            list: String::new(),
            list_given: false,
        }
    );
    assert_eq!(
        run(&["group", "remove", "coders", "openai/gpt-4o"]),
        Invocation::GroupRemove {
            name: "coders".to_owned(),
            list: "openai/gpt-4o".to_owned(),
            list_given: true,
        }
    );
    assert_eq!(
        run(&["group", "remove", "coders", ""]),
        Invocation::GroupRemove {
            name: "coders".to_owned(),
            list: String::new(),
            list_given: true
        }
    );
    assert_eq!(run(&["group", "list"]), Invocation::GroupList);
}

#[test]
fn spend_and_key_commands() {
    assert_eq!(
        run(&["spend", "--since", "7d", "--resolve"]),
        Invocation::Spend {
            since: "7d".to_owned(),
            resolve: true
        }
    );
    assert_eq!(
        run(&["spend"]),
        Invocation::Spend {
            since: "all".to_owned(),
            resolve: false
        }
    );
    assert_eq!(
        run(&["login", "--replace"]),
        Invocation::Login { replace: true }
    );
    assert_eq!(run(&["login"]), Invocation::Login { replace: false });
    assert_eq!(
        run(&["logout", "--management"]),
        Invocation::Logout { management: true }
    );
    assert_eq!(run(&["logout"]), Invocation::Logout { management: false });
    assert_eq!(
        run(&["auth", "set", "--management", "--replace"]),
        Invocation::AuthSet {
            management: true,
            replace: true
        }
    );
    assert_eq!(
        run(&["auth", "set", "--replace"]),
        Invocation::AuthSet {
            management: false,
            replace: true
        }
    );
    assert_eq!(
        run(&["auth", "set"]),
        Invocation::AuthSet {
            management: false,
            replace: false
        }
    );
    assert_eq!(run(&["status"]), Invocation::Status);
}

#[test]
fn account_commands() {
    assert_eq!(run(&["account", "balance"]), Invocation::AccountBalance);
    assert_eq!(run(&["account", "keys"]), Invocation::AccountKeys);
    assert_eq!(run(&["account", "credits"]), Invocation::AccountCredits);
    assert_eq!(
        run(&["account", "activity"]),
        Invocation::AccountActivity {
            days: DEFAULT_ACTIVITY_DAYS
        }
    );
    let activity = |days| Invocation::AccountActivity { days };
    assert_eq!(run(&["account", "activity", "--days", "7"]), activity(7));
    assert_eq!(run(&["account", "activity", "--days=1"]), activity(1));
    assert_eq!(run(&["account", "activity", "--days", "30"]), activity(30));
}

#[test]
fn whole_number_values_accept_a_sign_and_spaces() {
    let mut failures = Vec::new();
    for text in ["+5", " 5", "5 "] {
        let days = parse_command_line(words(&["account", "activity", "--days", text]));
        if days != Ok(CommandLine::Run(Invocation::AccountActivity { days: 5 })) {
            failures.push(format!("--days {text:?}: {days:?}"));
        }
        let tokens = parse_command_line(words(&["--max-output-tokens", text, "q"]));
        match &tokens {
            Ok(CommandLine::Run(Invocation::Ask(args))) if args.max_output_tokens == 5 => {}
            _ => failures.push(format!("--max-output-tokens {text:?}: {tokens:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
