use super::*;
use crate::args::{Command, Opt, Positional};

const WIDE: usize = 80;
const NARROW: usize = 40;
const MIDDLE: usize = 90;
const TOO_NARROW: usize = 20;
const TOO_WIDE: usize = 200;

/// The shape of the real command line: question options and a query on the root, a command
/// group with leaves, a plain leaf, a hidden command, and one command name too long for the
/// left column.
fn fixture() -> Command {
    let group = "QUESTION OPTIONS";
    let models = Command::new("models", "Model commands", "OPTIONS")
        .command(
            Command::new("find", "List models matching words", "OPTIONS")
                .option(Opt::flag("--refresh", "Refetch first"))
                .positional(Positional::new("name", "Words to match").required()),
        )
        .command(
            Command::new("save", "Save an alias", "OPTIONS")
                .positional(Positional::new("alias", "Alias to save").required())
                .positional(Positional::new("model_id", "Exact model id").required()),
        );
    let legacy = Command::new("legacy", "Old spelling kept working", "OPTIONS")
        .command(Command::new(
            "leaf",
            "Reached only through the old spelling",
            "OPTIONS",
        ))
        .unlisted();
    Command::new("prog", "A test program.", "GENERAL")
        .option(Opt::value("-m,--model", "Model alias").group(group))
        .option(
            Opt::value(
                "--effort",
                "Reasoning effort with a long description that has to wrap across more than \
                 one line at eighty columns",
            )
            .value_name("LEVEL")
            .group(group),
        )
        .option(Opt::value("--secret", "Never shown").group(""))
        .positional(Positional::new("query", "The question"))
        .command(models)
        .command(Command::new("status", "Who is logged in", "OPTIONS"))
        .command(legacy)
        .command(Command::new(
            "a-very-long-command-name-that-overflows",
            "Overflowing row",
            "OPTIONS",
        ))
}

fn content() -> HelpContent {
    HelpContent {
        title: "prog 1.0".to_owned(),
        summarize_commands: false,
        examples: vec![HelpExample {
            caption: "Ask a question".to_owned(),
            commands: vec![r#"prog -m alias "A question""#.to_owned()],
        }],
        notes: vec![HelpNoteSection {
            title: "QUERY SYNTAX".to_owned(),
            entries: vec![("Options".to_owned(), "Options come first.".to_owned())],
        }],
    }
}

const fn style(color: bool, width: usize) -> HelpStyle {
    HelpStyle { color, width }
}

fn root_page(style: HelpStyle) -> String {
    render_help(&fixture(), "prog", Some(&content()), style)
}

fn child<'a>(command: &'a Command, name: &str) -> &'a Command {
    command
        .commands
        .iter()
        .find(|child| child.name == name)
        .expect("fixture command")
}

/// The first line that starts with `prefix`; empty when there is none.
fn line_starting<'a>(page: &'a str, prefix: &str) -> &'a str {
    page.lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_default()
}

fn strip_escapes(text: &str) -> String {
    let mut plain = String::new();
    let mut in_escape = false;
    for character in text.chars() {
        if in_escape {
            in_escape = character != 'm';
            continue;
        }
        if character == '\x1b' {
            in_escape = true;
            continue;
        }
        plain.push(character);
    }
    plain
}

#[test]
fn help_width_prefers_the_terminal_then_columns_then_80_clamped_to_40_through_100() {
    assert_eq!(help_width(None, ""), WIDE);
    assert_eq!(help_width(Some(0), ""), WIDE);
    assert_eq!(help_width(Some(0), "90"), MIDDLE);
    assert_eq!(help_width(Some(MIDDLE), "60"), MIDDLE);
    assert_eq!(help_width(None, "90"), MIDDLE);
    assert_eq!(help_width(None, "abc"), WIDE);
    assert_eq!(help_width(None, "0"), WIDE);
    assert_eq!(help_width(None, "-5"), WIDE);
    assert_eq!(help_width(None, "90x"), WIDE);
    assert_eq!(help_width(Some(TOO_NARROW), ""), NARROW);
    assert_eq!(help_width(Some(TOO_WIDE), ""), 100);
}

#[test]
fn top_level_page_lists_usage_aligned_sections_leaf_commands_and_examples() {
    let page = root_page(style(false, WIDE));

    assert!(!page.contains('\x1b'));
    assert!(page.starts_with(
        "prog 1.0\nA test program.\n\nUSAGE\n  prog [OPTIONS] QUERY\n  prog COMMAND\n"
    ));
    assert!(page.contains("\nARGUMENTS\n  QUERY "));
    assert!(page.contains("\nQUESTION OPTIONS\n  -m, --model MODEL "));
    assert!(page.contains("\n      --effort LEVEL "));
    assert!(!page.contains("--secret"));
    assert!(page.contains("\n  models find [OPTIONS] NAME "));
    assert!(page.contains("\n  models save ALIAS MODEL_ID "));
    assert!(page.contains("\n  status "));
    // A command that only groups others has no row of its own (it would be padded).
    assert!(!page.contains("\n  models  "));
    assert!(page.contains("\nGENERAL\n  -h, --help "));
    assert!(!page.contains("HELP"));
    assert!(page.find("COMMANDS") < page.find("GENERAL"));
    assert!(page.contains("\nEXAMPLES\n  Ask a question\n    prog -m alias \"A question\"\n"));
    assert!(page.contains("\nQUERY SYNTAX\n"));
    assert!(page.contains("Options come first."));
    assert!(page.ends_with("\nFor details on a command, run:\n  prog COMMAND --help\n"));

    for line in page.lines() {
        assert!(line.len() <= WIDE, "{line}");
    }

    // Every description on the page starts in one column.
    let column = line_starting(&page, "  QUERY")
        .find("The question")
        .expect("query row");
    assert_eq!(
        line_starting(&page, "  -m, --model").find("Model alias"),
        Some(column)
    );
    assert_eq!(
        line_starting(&page, "      --effort").find("Reasoning effort"),
        Some(column)
    );
    assert_eq!(
        line_starting(&page, "  models find").find("List models"),
        Some(column)
    );
    assert_eq!(
        line_starting(&page, "  -h, --help").find("Show this help"),
        Some(column)
    );

    // A wrapped description continues in the same column.
    let lines: Vec<&str> = page.lines().collect();
    let mut checked = 0;
    for pair in lines.windows(2) {
        if pair[0].starts_with("      --effort") {
            assert_eq!(pair[1].find(|character| character != ' '), Some(column));
            checked += 1;
        }
    }
    assert_eq!(checked, 1);

    // A left cell wider than the column cap puts its description on the next line.
    assert!(page.contains("\n  a-very-long-command-name-that-overflows\n"));
    let overflow = format!("{}Overflowing row", " ".repeat(column));
    assert_eq!(
        line_starting(&page, &overflow).len(),
        column + "Overflowing row".len()
    );
}

#[test]
fn color_wraps_finished_pieces_and_leaves_the_plain_layout_unchanged() {
    let plain_page = root_page(style(false, WIDE));
    let colored_page = root_page(style(true, WIDE));

    assert!(colored_page.contains("\x1b[1;32mUSAGE\x1b[0m"));
    assert!(
        colored_page.contains("\x1b[1;36m-m\x1b[0m, \x1b[1;36m--model\x1b[0m \x1b[36mMODEL\x1b[0m")
    );
    assert!(colored_page.contains("\x1b[1mprog 1.0\x1b[0m"));
    assert!(colored_page.contains("\x1b[2mAsk a question\x1b[0m"));
    assert_eq!(strip_escapes(&colored_page), plain_page);
}

#[test]
fn leaf_page_shows_its_own_usage_arguments_and_options() {
    let root = fixture();
    let models = child(&root, "models");
    let page = render_help(
        child(models, "find"),
        "prog models find",
        None,
        style(false, WIDE),
    );

    assert!(page.starts_with(
        "prog models find\nList models matching words\n\nUSAGE\n  prog models find [OPTIONS] NAME\n"
    ));
    assert!(page.contains("\nARGUMENTS\n  NAME "));
    assert!(page.contains("\nOPTIONS\n"));
    assert!(line_starting(&page, "      --refresh").ends_with("Refetch first"));
    assert!(!page.contains("REFRESH"));
    assert!(page.contains("\n  -h, --help "));
    assert!(!page.contains("EXAMPLES"));
    assert!(!page.contains("Options come first."));
    assert!(!page.contains("For details"));

    let save = child(models, "save");
    let save_page = render_help(save, "prog models save", None, style(false, WIDE));
    assert!(save_page.contains("USAGE\n  prog models save ALIAS MODEL_ID\n"));
}

#[test]
fn command_group_page_lists_its_leaves_relative_to_itself() {
    let root = fixture();
    let page = render_help(
        child(&root, "models"),
        "prog models",
        None,
        style(false, WIDE),
    );

    assert!(page.starts_with("prog models\nModel commands\n\nUSAGE\n  prog models COMMAND\n\n"));
    assert!(page.contains("\nCOMMANDS\n  find [OPTIONS] NAME "));
    assert!(page.contains("\n  save ALIAS MODEL_ID "));
    assert!(page.ends_with("\nFor details on a command, run:\n  prog models COMMAND --help\n"));
}

#[test]
fn narrow_page_stacks_every_description_under_its_cell() {
    let page = root_page(style(false, NARROW));

    assert!(page.contains("\n  -m, --model MODEL\n      Model alias\n"));
    assert!(page.contains("\n  status\n      Who is logged in\n"));
    for line in page.lines() {
        if !line.starts_with("  a-very-long-command-name") {
            assert!(line.len() <= NARROW, "{line}");
        }
    }
}

#[test]
fn unlisted_command_is_left_off_the_page_with_its_children() {
    let page = root_page(style(false, WIDE));

    assert!(!page.contains("legacy"));
    assert!(!page.contains("Old spelling kept working"));
    assert!(!page.contains("Reached only through the old spelling"));
    assert!(page.contains("status"));
}

#[test]
fn positional_display_text_replaces_its_name_in_usage_and_arguments() {
    let pin = Command::new("pin", "Save a provider", "OPTIONS")
        .positional(Positional::new("model", "The model").required())
        .positional(
            Positional::new("tags", "Tags")
                .required()
                .many()
                .display("TAG..."),
        );
    let remove = Command::new("remove", "Remove members", "OPTIONS")
        .positional(Positional::new("models", "Members").display("[MODELS]"));

    let page = render_help(&pin, "prog pin", None, style(false, WIDE));
    assert!(page.contains("USAGE\n  prog pin MODEL TAG...\n"));
    assert!(page.contains("\nARGUMENTS\n"));
    assert!(page.contains("  TAG... "));
    let remove_page = render_help(&remove, "prog remove", None, style(false, WIDE));
    assert!(remove_page.contains("USAGE\n  prog remove [MODELS]\n"));
}

#[test]
fn empty_content_title_falls_back_to_the_path() {
    let page = render_help(
        &fixture(),
        "prog",
        Some(&HelpContent::default()),
        style(false, WIDE),
    );
    assert!(page.starts_with("prog\nA test program.\n"));
    assert!(!page.contains("EXAMPLES"));
}
