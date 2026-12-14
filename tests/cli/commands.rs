//! The model commands without a question, the command line grammar and the help pages.

use crate::harness::{
    ALPHA, Checks, EXIT_MODEL, EXIT_OK, EXIT_USAGE, Launch, Sandbox, argv, check, check_eq,
    file_exists, last_user_text, line_starting, lines_of, single_spaced, strip_escapes,
};
use crate::mock::MockServer;

const NO_ARGS: [&str; 0] = [];

#[test]
fn find_show_save_and_list_run_without_the_models_prefix() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let found = sandbox.run(["find", "beta"]);
    check_eq!(found.code, EXIT_OK, "{}", found.err);
    check_eq!(found.out, sandbox.run(["models", "find", "beta"]).out);
    check!(found.out.contains("test/beta-2"), "{}", found.out);

    let shown = sandbox.run(["show", ALPHA]);
    check_eq!(shown.code, EXIT_OK, "{}", shown.err);
    check_eq!(shown.out, sandbox.run(["models", "show", ALPHA]).out);
    check!(shown.out.contains("mockcloud/fp8"), "{}", shown.out);

    check_eq!(sandbox.run(["save", "mine", "test/beta-2"]).code, EXIT_OK);
    // Required arguments are filled before command names are matched, so an alias may be
    // spelled like a command.
    let first = sandbox.run(["save", "list", ALPHA]);
    check_eq!(first.code, EXIT_OK, "{}", first.err);
    check_eq!(first.out, format!("saved alias list -> {ALPHA}\n"));
    // A model keeps one alias, so the second name for it replaces the first.
    let second = sandbox.run(["models", "save", "show", ALPHA]);
    check_eq!(second.code, EXIT_OK, "{}", second.err);
    check_eq!(
        second.out,
        format!("saved alias show -> {ALPHA}\nremoved alias list (a model keeps one alias)\n")
    );
    let listed = sandbox.run(["list"]);
    check_eq!(listed.code, EXIT_OK, "{}", listed.err);
    check_eq!(listed.out, sandbox.run(["models", "list"]).out);
    check!(listed.out.contains("mine -> test/beta-2"), "{}", listed.out);
    check!(
        listed.out.contains(&format!("show -> {ALPHA}")),
        "{}",
        listed.out
    );
    check!(!listed.out.contains("list -> "), "{}", listed.out);

    check_eq!(sandbox.run(["save", "mine"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["save"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["find"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["show"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["list", "show", ALPHA]).code, EXIT_USAGE);
    check_eq!(server.post_count(), 0);
}

#[test]
fn remove_deletes_one_saved_alias_and_refuses_a_name_that_is_not_saved() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    assert_eq!(sandbox.run(["save", "mine", "test/beta-2"]).code, EXIT_OK);
    assert_eq!(sandbox.run(["save", "other", ALPHA]).code, EXIT_OK);

    let removed = sandbox.run(["remove", "Mine"]);
    check_eq!(removed.code, EXIT_OK, "{}", removed.err);
    check_eq!(removed.out, "removed alias mine (was test/beta-2)\n");
    let listed = sandbox.run(["list"]);
    check!(!listed.out.contains("mine -> "), "{}", listed.out);
    check!(
        listed.out.contains(&format!("other -> {ALPHA}")),
        "{}",
        listed.out
    );

    let again = sandbox.run(["remove", "mine"]);
    check_eq!(again.code, EXIT_MODEL, "{}", again.err);
    check!(
        again.err.contains("no saved alias is named \"mine\""),
        "{}",
        again.err
    );
    check!(again.out.is_empty(), "{}", again.out);

    check_eq!(sandbox.run(["models", "remove", "other"]).code, EXIT_OK);
    check!(sandbox.run(["list"]).out.contains("no saved aliases"));
    check_eq!(sandbox.run(["remove"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["remove", "--"]).code, EXIT_USAGE);
    check_eq!(server.post_count(), 0);
}

#[test]
fn command_line_grammar() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());
    sandbox.store_api_key();

    check_eq!(sandbox.run(["models"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["list", "--", "--version"]).code, EXIT_USAGE);
    check_eq!(
        sandbox.run(["group", "list", "--", "--help"]).code,
        EXIT_USAGE
    );
    check_eq!(
        sandbox.run(["find", "--refresh=false", "beta"]).code,
        EXIT_USAGE
    );
    check_eq!(sandbox.run(["-m=beta", "question"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["account"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["auth"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["auth", "login"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["auth", "logout"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["-m", "x", "login"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["-m", "x", "logout"]).code, EXIT_USAGE);
    check!(file_exists(&sandbox.api_credential()));
    check_eq!(sandbox.run(["-m", "x", "spend"]).code, EXIT_USAGE);
    for command in [
        "find", "show", "save", "remove", "list", "pin", "unpin", "group",
    ] {
        check_eq!(
            sandbox.run(["-m", "x", command]).code,
            EXIT_USAGE,
            "{command}"
        );
    }
    check_eq!(
        sandbox.run(["-g", "coding", "group", "list"]).code,
        EXIT_USAGE
    );
    check_eq!(sandbox.run(["--any-provider", "list"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(["-p", "mockcloud", "status"]).code, EXIT_USAGE);
    check_eq!(sandbox.run(NO_ARGS).code, EXIT_USAGE);
    let old_quant = sandbox.run(["-m", ALPHA, "-q", "fp8", "question"]);
    check_eq!(old_quant.code, EXIT_USAGE, "{}", old_quant.err);
    check!(old_quant.err.contains("-Q"), "{}", old_quant.err);
    check_eq!(server.post_count(), 0);

    let literal = sandbox.run(["-m", ALPHA, "--", "models"]);
    check_eq!(literal.code, EXIT_OK, "{}", literal.err);
    check_eq!(last_user_text(&server.last_post()), "models");
    check_eq!(server.post_count(), 1);

    let short_word = sandbox.run(["-m", ALPHA, "--", "list"]);
    check_eq!(short_word.code, EXIT_OK, "{}", short_word.err);
    check_eq!(last_user_text(&server.last_post()), "list");
    check_eq!(server.post_count(), 2);
}

#[test]
fn help_is_shown_for_short_and_long_help_on_every_command() {
    let _checks = Checks::new();
    let server = MockServer::new();
    let sandbox = Sandbox::new(server.port());

    let pages: [(&[&str], &str); 33] = [
        (
            &[],
            "  openrouter-cli [OPTIONS] [QUERY]\n  openrouter-cli COMMAND\n",
        ),
        (&["health"], "  openrouter-cli health [OPTIONS] MODEL\n"),
        (
            &["models", "health"],
            "  openrouter-cli models health [OPTIONS] MODEL\n",
        ),
        (&["find"], "  openrouter-cli find [OPTIONS] NAME\n"),
        (&["show"], "  openrouter-cli show [OPTIONS] MODEL\n"),
        (&["save"], "  openrouter-cli save ALIAS MODEL_ID\n"),
        (&["remove"], "  openrouter-cli remove ALIAS\n"),
        (&["list"], "  openrouter-cli list\n"),
        (&["pin"], "  openrouter-cli pin MODEL TAG...\n"),
        (&["unpin"], "  openrouter-cli unpin MODEL\n"),
        (
            &["models", "pin"],
            "  openrouter-cli models pin MODEL TAG...\n",
        ),
        (
            &["models", "unpin"],
            "  openrouter-cli models unpin MODEL\n",
        ),
        (&["group"], "  openrouter-cli group COMMAND\n"),
        (
            &["group", "add"],
            "  openrouter-cli group add NAME MODELS\n",
        ),
        (
            &["group", "remove"],
            "  openrouter-cli group remove NAME [MODELS]\n",
        ),
        (&["group", "list"], "  openrouter-cli group list\n"),
        (&["models"], "  openrouter-cli models COMMAND\n"),
        (
            &["models", "find"],
            "  openrouter-cli models find [OPTIONS] NAME\n",
        ),
        (
            &["models", "show"],
            "  openrouter-cli models show [OPTIONS] MODEL\n",
        ),
        (
            &["models", "save"],
            "  openrouter-cli models save ALIAS MODEL_ID\n",
        ),
        (
            &["models", "remove"],
            "  openrouter-cli models remove ALIAS\n",
        ),
        (&["models", "list"], "  openrouter-cli models list\n"),
        (&["spend"], "  openrouter-cli spend [OPTIONS]\n"),
        (&["login"], "  openrouter-cli login [OPTIONS]\n"),
        (&["logout"], "  openrouter-cli logout [OPTIONS]\n"),
        (&["auth"], "  openrouter-cli auth COMMAND\n"),
        (&["auth", "set"], "  openrouter-cli auth set [OPTIONS]\n"),
        (&["status"], "  openrouter-cli status\n"),
        (&["account"], "  openrouter-cli account COMMAND\n"),
        (
            &["account", "balance"],
            "  openrouter-cli account balance\n",
        ),
        (&["account", "keys"], "  openrouter-cli account keys\n"),
        (
            &["account", "credits"],
            "  openrouter-cli account credits\n",
        ),
        (
            &["account", "activity"],
            "  openrouter-cli account activity [OPTIONS]\n",
        ),
    ];
    for (path, usage) in pages {
        let mut long_form = argv(path.iter().copied());
        long_form.push("--help".to_owned());
        let mut short_form = argv(path.iter().copied());
        short_form.push("-h".to_owned());
        let by_long = sandbox.run(long_form);
        let by_short = sandbox.run(short_form);
        check_eq!(by_long.code, EXIT_OK, "{usage}");
        check_eq!(by_short.code, EXIT_OK, "{usage}");
        check!(by_long.err.is_empty(), "{usage}{}", by_long.err);
        check_eq!(by_short.out, by_long.out, "{usage}");
        check!(
            by_long.out.contains(&format!("\nUSAGE\n{usage}")),
            "{usage}{}",
            by_long.out
        );
        check!(!by_long.out.contains('\x1b'), "{usage}");
    }

    let root = sandbox.run(["--help"]).out;
    check!(root.starts_with("openrouter-cli "), "{root}");
    check!(
        line_starting(&root, "  -h, --help ").ends_with("Show this help and exit"),
        "{root}"
    );
    check!(
        line_starting(&root, "  -v, --version ").ends_with("Show the version and exit"),
        "{root}"
    );
    let by_v = sandbox.run(["-v"]);
    check_eq!(by_v.code, EXIT_OK, "{}", by_v.err);
    check!(by_v.out.starts_with("openrouter-cli "), "{}", by_v.out);
    check_eq!(by_v.out, sandbox.run(["--version"]).out);
    check!(
        line_starting(&root, "  -m, --model MODEL[:TAG] ").contains("Model alias, id,"),
        "{root}"
    );
    let spaced = single_spaced(&root);
    check!(spaced.contains("-q, --query TEXT"), "{spaced}");
    check!(
        spaced.contains("-Q, --quant, --quantization FORMAT"),
        "{spaced}"
    );
    check!(
        spaced.contains("Add :TAG to select one provider."),
        "{spaced}"
    );
    check!(
        spaced.contains("Ask a saved group. One billed call per member."),
        "{spaced}"
    );
    check!(
        spaced.contains("Skip the provider pin. Privacy rules still apply."),
        "{spaced}"
    );
    check!(!root.contains("expect-model-id"), "{root}");
    for example in [
        r#"openrouter-cli -m openai/gpt-4o "What is fp8?""#,
        r#"openrouter-cli -q "Why fp8?" -m qwen/qwen3-32b -Q fp8"#,
        "openrouter-cli show qwen/qwen3-32b -Q fp8 --zdr on",
        "openrouter-cli show qwen/qwen3-32b --zdr off",
    ] {
        check!(root.contains(&format!("\n    {example}\n")), "{example}");
    }
    // Example commands are never wrapped, so each must fit a 60-column page as written.
    for line in lines_of(&root) {
        if line.starts_with("    openrouter-cli ") {
            check!(line.len() <= 4 + 56, "{line}");
        }
    }
    check!(
        spaced.contains(
            "Use -q or -- before a question that starts with - or matches a command name."
        ),
        "{spaced}"
    );
    check!(
        spaced.contains("Output tokens, including reasoning. Default: 64000."),
        "{spaced}"
    );
    check!(spaced.contains("Default: high."), "{spaced}");
    check!(spaced.contains("Default: zdr"), "{spaced}");
    check!(spaced.contains("--role plain|review"), "{spaced}");
    check!(spaced.contains("Default: plain."), "{spaced}");
    check!(
        root.find("\nEXAMPLES\n") < root.find("\nQUESTION OPTIONS\n"),
        "{root}"
    );
    check!(root.contains("\nREASONING AND ROUTING\n"), "{root}");
    check!(root.contains("--hide-reasoning"), "{root}");
    check!(!root.contains("--show-reasoning"), "{root}");
    check!(root.contains("\n  account COMMAND "), "{root}");
    check!(!root.contains("\n  account activity "), "{root}");
    for (args, expected) in [
        (&["spend", "--help"][..], "Default: all."),
        (&["health", "--help"][..], "--privacy zdr|no-training"),
        (&["health", "--help"][..], "1 to 120 seconds. Default: 15."),
        (&["show", "--help"][..], "Default: all precisions."),
        (&["account", "activity", "--help"][..], "Default: 30."),
        (&["auth", "set", "--help"][..], "Default: API key."),
    ] {
        let page = sandbox.run(args.iter().copied()).out;
        check!(single_spaced(&page).contains(expected), "{page}");
    }
    check!(!root.contains("HELP"), "{root}");
    check!(!root.contains("VERSION"), "{root}");
    check!(root.contains("\nEXAMPLES\n"), "{root}");
    // The short commands are the listed spelling; the models group still documents itself.
    check!(
        line_starting(&root, "  save ALIAS MODEL_ID ").ends_with("Save an alias for a model id"),
        "{root}"
    );
    check!(
        line_starting(&root, "  list ").ends_with("List saved aliases and providers"),
        "{root}"
    );
    check!(root.contains("  find [OPTIONS] NAME "), "{root}");
    check!(root.contains("  show [OPTIONS] MODEL "), "{root}");
    check!(root.contains("  remove ALIAS "), "{root}");
    check!(root.contains("  -s, --system-prompt TEXT "), "{root}");
    check!(!root.contains("\n  models"), "{root}");
    check!(!root.contains("models save"), "{root}");
    let models_page = sandbox.run(["models", "--help"]).out;
    for row in [
        "  health [OPTIONS] MODEL ",
        "  find [OPTIONS] NAME ",
        "  show [OPTIONS] MODEL ",
        "  save ALIAS MODEL_ID ",
        "  remove ALIAS ",
        "  list ",
    ] {
        check!(models_page.contains(row), "{row}");
    }
    let find_page = sandbox.run(["models", "find", "--help"]).out;
    check!(
        line_starting(&find_page, "      --refresh ").ends_with("Refetch the catalog first"),
        "{find_page}"
    );
    check!(!find_page.contains("REFRESH"), "{find_page}");

    for width in [60_usize, 80, 100] {
        let sized = sandbox.run_with(Launch {
            args: argv(["--help"]),
            extra_env: vec![format!("COLUMNS={width}")],
            ..Launch::default()
        });
        check_eq!(sized.code, EXIT_OK, "{width}");
        for line in lines_of(&sized.out) {
            check!(line.len() <= width, "{width}: {line}");
        }
    }
    // Example commands are never broken, so only they may run past a 40-column page.
    const NARROW: usize = 40;
    let narrow_page = sandbox.run_with(Launch {
        args: argv(["--help"]),
        extra_env: argv(["COLUMNS=40"]),
        ..Launch::default()
    });
    for line in lines_of(&narrow_page.out) {
        if !line.starts_with("    openrouter-cli ") && !line.starts_with("    git diff ") {
            check!(line.len() <= NARROW, "{line}");
        }
    }

    let forced = sandbox.run_with(Launch {
        args: argv(["--help"]),
        extra_env: argv(["CLICOLOR_FORCE=1"]),
        ..Launch::default()
    });
    check_eq!(forced.code, EXIT_OK, "{}", forced.err);
    check!(forced.out.contains("\x1b["));
    check_eq!(strip_escapes(&forced.out), root);
    let refused = sandbox.run_with(Launch {
        args: argv(["--help"]),
        extra_env: argv(["NO_COLOR=1", "CLICOLOR_FORCE=1"]),
        ..Launch::default()
    });
    check!(!refused.out.contains('\x1b'));
    check_eq!(refused.out, root);

    check!(server.requests().is_empty(), "{:?}", server.requests());
}
