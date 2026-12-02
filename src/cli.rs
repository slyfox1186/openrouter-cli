//! The command line of openrouter-cli: its grammar, its help text and the typed result of
//! parsing it.

use crate::args::{Check, Command, Matches, Opt, Parsed, Positional, Role, UsageError, parse};
use crate::config::DEFAULT_MAX_OUTPUT_TOKENS;
use crate::help::{HelpContent, HelpExample, HelpNoteSection, detect_help_style, render_help};

pub const PROGRAM: &str = "openrouter-cli";
pub const VERSION_TEXT: &str = concat!("openrouter-cli ", env!("CARGO_PKG_VERSION"));
pub const DEFAULT_ACTIVITY_DAYS: i32 = 30;
const MAX_ACTIVITY_DAYS: i64 = 30;
const QUANTIZATIONS: &[&str] = &[
    "int4", "int8", "fp4", "mxfp4", "nvfp4", "fp6", "fp8", "mxfp8", "fp16", "bf16", "fp32",
    "unknown",
];
/// Root options that belong to a question; none may be combined with a command.
const QUESTION_INPUTS: &[&str] = &[
    "model",
    "file",
    "role",
    "system-prompt",
    "effort",
    "max-output-tokens",
    "privacy",
    "provider",
    "any-provider",
    "group",
    "expect-model-id",
    "session",
    "query",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskArgs {
    pub model: String,
    pub files: Vec<String>,
    pub role: String,
    pub role_given: bool,
    pub system: String,
    pub effort: String,
    /// 0 when the option was not given.
    pub max_output_tokens: i64,
    pub privacy: String,
    pub providers: Vec<String>,
    pub any_provider: bool,
    pub group: String,
    /// Internal: a group member refuses to send unless -m resolves to exactly this id.
    pub expect_model_id: String,
    pub session: String,
    pub query: String,
}

impl AskArgs {
    /// The role as the request module names it; anything but `review` asks as written.
    #[must_use]
    pub fn is_review(&self) -> bool {
        self.role == "review"
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShowFilters {
    pub zdr: String,
    pub quantization: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Ask(Box<AskArgs>),
    Find {
        name: String,
        refresh: bool,
    },
    Show {
        name: String,
        filters: ShowFilters,
    },
    Save {
        alias: String,
        model_id: String,
    },
    Remove {
        alias: String,
    },
    List,
    Pin {
        name: String,
        tags: Vec<String>,
    },
    Unpin {
        name: String,
    },
    GroupAdd {
        name: String,
        list: String,
    },
    GroupRemove {
        name: String,
        list: String,
        list_given: bool,
    },
    GroupList,
    Spend {
        since: String,
        resolve: bool,
    },
    Login {
        replace: bool,
    },
    Logout {
        management: bool,
    },
    AuthSet {
        management: bool,
        replace: bool,
    },
    Status,
    AccountBalance,
    AccountKeys,
    AccountCredits,
    AccountActivity {
        days: i32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandLine {
    Run(Invocation),
    /// A help page or the version line: written to stdout, exit 0.
    Print(String),
}

/// A command line that cannot be run; both kinds exit with the usage code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A malformed line; shown as written, followed by the pointer to --help.
    Syntax(String),
    /// A well-formed line that asks for something contradictory; shown as an error.
    Grammar(String),
}

fn model_commands() -> Vec<Command> {
    let help = "OPTIONS";
    vec![
        Command::new("find", "List models matching words", help)
            .option(Opt::flag("--refresh", "Refetch the catalog first"))
            .positional(Positional::new("name", "Words to match").required()),
        Command::new(
            "show",
            "Model prices, limits, efforts and providers. Filter by zero data retention with \
             --zdr on or --zdr off, and by precision with -q or --quant.",
            help,
        )
        .positional(Positional::new("model", "Alias, id or name").required())
        .option(
            Opt::value(
                "--zdr",
                "Show compatible endpoints (on) or incompatible endpoints (off). Omit to list \
                 all. Changes the listing only.",
            )
            .check(Check::OneOf(&["on", "off"]))
            .value_name("on|off"),
        )
        .option(
            Opt::value(
                "-q,--quant,--quantization",
                "List endpoints with this precision, e.g. fp8 (8-bit float), fp4, mxfp4 or \
                 unknown. See the QUANTIZATION column. Combine with --zdr.",
            )
            .check(Check::OneOfAnyCase(QUANTIZATIONS))
            .value_name("FORMAT"),
        ),
        Command::new("save", "Save an alias for a model id", help)
            .positional(Positional::new("alias", "Alias to save").required())
            .positional(Positional::new("model_id", "Exact model id").required()),
        Command::new("remove", "Delete a saved alias", help)
            .positional(Positional::new("alias", "Alias to delete").required()),
        Command::new("list", "List saved aliases and providers", help),
        Command::new(
            "pin",
            "Save a provider for a model: every later question to it uses only these tags \
             (replaces earlier tags)",
            help,
        )
        .positional(Positional::new("model", "Alias, id, or a name in quotes").required())
        .positional(
            Positional::new("tags", "Provider tags from `show MODEL` (one or more)")
                .required()
                .many()
                .display("TAG..."),
        ),
        Command::new(
            "unpin",
            "Clear a model's saved provider (exit 4 when none is saved)",
            help,
        )
        .positional(Positional::new("model", "Alias, id, name, or an id from `list`").required()),
    ]
}

fn question_options() -> Vec<Opt> {
    let group = "QUESTION OPTIONS";
    vec![
        Opt::value(
            "-m,--model",
            "Model alias, id, ~author/family-latest, or name; :TAG uses only that provider for \
             this question",
        )
        .value_name("MODEL[:TAG]"),
        Opt::value(
            "-g,--group",
            "Ask every model in a saved group at once; one billed call per member",
        )
        .value_name("NAME"),
        Opt::value(
            "-f,--file",
            "File or quoted pattern to attach with line numbers (repeatable)",
        )
        .repeatable(),
        Opt::value(
            "--role",
            "plain (default) asks as written; review adds reviewer instructions",
        )
        .check(Check::OneOf(&["review", "plain"])),
        Opt::value("-s,--system-prompt", "Extra system prompt text, or @FILE").value_name("TEXT"),
        Opt::value(
            "-e,--effort",
            "Reasoning effort: max, xhigh, high, medium, low, minimal, none",
        )
        .value_name("LEVEL"),
        Opt::value(
            "--max-output-tokens",
            format!(
                "Output budget including reasoning (built-in default \
                 {DEFAULT_MAX_OUTPUT_TOKENS}; `show MODEL` prints the configured budget)"
            ),
        )
        .check(Check::WholeNumber {
            min: 1,
            max: i64::MAX,
        })
        .value_name("N"),
        Opt::value(
            "-p,--provider",
            "Use only this provider (endpoint tag from `show`; repeatable); replaces a saved \
             provider for this question",
        )
        .repeatable()
        .value_name("TAG"),
        Opt::flag(
            "--any-provider",
            "Ignore the saved provider for this question; privacy settings still apply",
        ),
        Opt::value(
            "--privacy",
            "Require zero data retention (zdr, default) or allow retention (no-training)",
        )
        .check(Check::OneOf(&["zdr", "no-training"]))
        .value_name("MODE"),
        Opt::value("--session", "Keep history under this name for follow-ups").value_name("NAME"),
    ]
    .into_iter()
    .map(|option| option.group(group))
    // A group parent passes this to each member; an empty group keeps it out of help.
    .chain([Opt::value("--expect-model-id", "").group("")])
    .collect()
}

/// The whole grammar. The model commands exist under two parents: at the top level, and
/// under `models`, the earlier spelling, which stays off the top-level page.
#[must_use]
pub fn grammar() -> Command {
    let help = "OPTIONS";
    let mut root = Command::new(
        PROGRAM,
        "Ask any OpenRouter model a question, or have it review a plan or code.",
        "GENERAL",
    )
    .option(
        Opt::flag("-v,--version", "Show the version and exit")
            .role(Role::Version)
            .group("GENERAL"),
    )
    .positional(Positional::new(
        "query",
        "The question; - reads it from stdin",
    ));
    root.options.extend(question_options());
    root.commands.extend(model_commands());

    let mut models = Command::new("models", "Find, inspect and save model ids", help)
        .command_required()
        .unlisted();
    models.commands.extend(model_commands());

    let group = Command::new(
        "group",
        "Save groups of models and ask them all with -g NAME (one billed call each)",
        help,
    )
    .command_required()
    .command(
        Command::new(
            "add",
            "Create a group or add models to it: one argument, models separated by commas \
             (quote it when it has spaces); MODEL:TAG pins that member's provider; at most 8",
            help,
        )
        .positional(Positional::new("name", "Group name").required())
        .positional(
            Positional::new("models", "AUTHOR/A,AUTHOR/B (aliases and names work)")
                .required()
                .display("MODELS"),
        ),
    )
    .command(
        Command::new(
            "remove",
            "Remove the listed members (as `group list` prints them), or the whole group when \
             none are given",
            help,
        )
        .positional(Positional::new("name", "Group name").required())
        .positional(Positional::new("models", "Members separated by commas").display("[MODELS]")),
    )
    .command(Command::new(
        "list",
        "Every group and its members (offline)",
        help,
    ));

    let auth = Command::new(
        "auth",
        "Store an API or Management key you already have",
        help,
    )
    .command_required()
    .command(
        Command::new(
            "set",
            "Store an existing key, read from a hidden prompt or from stdin",
            help,
        )
        .option(Opt::flag("--management", "The key is a Management key"))
        .option(Opt::flag(
            "--replace",
            "Replace a stored key of the same kind",
        )),
    );

    let account = Command::new("account", "OpenRouter account information", help)
        .command_required()
        .command(Command::new(
            "balance",
            "Usage and limit of the stored API key",
            help,
        ))
        .command(Command::new(
            "keys",
            "Every API key (needs a Management key)",
            help,
        ))
        .command(Command::new(
            "credits",
            "Credits bought and used (needs a Management key)",
            help,
        ))
        .command(
            Command::new(
                "activity",
                "Usage per day, model and provider (needs a Management key)",
                help,
            )
            .option(
                Opt::value("--days", "Completed UTC days to show, 1 to 30 (default 30)")
                    .check(Check::WholeNumber {
                        min: 1,
                        max: MAX_ACTIVITY_DAYS,
                    })
                    .value_name("N"),
            ),
        );

    root.command(models)
        .command(group)
        .command(
            Command::new("spend", "Totals from the global cost log", help)
                .option(
                    Opt::value("--since", "today, 7d, 30d or all")
                        .check(Check::OneOf(&["today", "7d", "30d", "all"]))
                        .value_name("PERIOD"),
                )
                .option(Opt::flag(
                    "--resolve",
                    "Look up the charge of earlier calls whose cost is still unknown (free)",
                )),
        )
        .command(
            Command::new(
                "login",
                "Sign in with your OpenRouter account in a browser; stores a new API key",
                help,
            )
            .option(Opt::flag("--replace", "Replace the stored API key")),
        )
        .command(
            Command::new("logout", "Delete the stored keys from this PC", help)
                .option(Opt::flag("--management", "Delete only the Management key")),
        )
        .command(auth)
        .command(Command::new(
            "status",
            "Who is logged in: account identity, key usage and limits",
            help,
        ))
        .command(account)
}

fn note(title: &str, entries: &[(&str, &str)]) -> HelpNoteSection {
    HelpNoteSection {
        title: title.to_owned(),
        entries: entries
            .iter()
            .map(|(label, text)| ((*label).to_owned(), (*text).to_owned()))
            .collect(),
    }
}

fn example(caption: &str, command: &str) -> HelpExample {
    HelpExample {
        caption: caption.to_owned(),
        commands: vec![command.to_owned()],
    }
}

/// Example commands are copied verbatim and must fit a 60-column terminal.
#[must_use]
pub fn root_help() -> HelpContent {
    HelpContent {
        title: VERSION_TEXT.to_owned(),
        examples: vec![
            example(
                "Ask a question",
                r#"openrouter-cli -m openai/gpt-4o "What is FP8?""#,
            ),
            example(
                "List FP8 endpoints with zero data retention",
                "openrouter-cli show qwen/qwen3-32b -q fp8 --zdr on",
            ),
            example(
                "List endpoints outside the ZDR list",
                "openrouter-cli show qwen/qwen3-32b --zdr off",
            ),
        ],
        notes: vec![
            note(
                "QUERY SYNTAX",
                &[
                    (
                        "Options",
                        "Place question options before the query. Subcommands use their own \
                         options.",
                    ),
                    (
                        "--",
                        "Use before a query that starts with - or matches a command name.",
                    ),
                ],
            ),
            note(
                "API KEY",
                &[
                    (
                        "login",
                        "Sign in and store a key encrypted (systemd 256 or newer).",
                    ),
                    (
                        "OPENROUTER_API_KEY",
                        "Environment variable used when no key is stored.",
                    ),
                ],
            ),
            note(
                "PROVIDER SELECTION",
                &[
                    (
                        "pin MODEL TAG",
                        "Use this provider for every question to the model, including session \
                         follow-ups.",
                    ),
                    (
                        "-m MODEL:TAG or -p TAG",
                        "Override the pin for one question. Choose one of these forms.",
                    ),
                    ("--any-provider", "Ignore the pin for one question."),
                ],
            ),
            note(
                "MODEL SUFFIXES",
                &[
                    ("AUTHOR/MODEL:free", "Use the exact ID from the catalog."),
                    (
                        "Unsupported variants",
                        ":nitro, :floor, :exacto, :online, :thinking, :extended, :batch",
                    ),
                    (
                        "Other suffixes",
                        "The text after the last colon selects the provider tag.",
                    ),
                ],
            ),
            note(
                "GROUP REQUESTS",
                &[
                    (
                        "-g NAME",
                        "Ask all members at once. Each member incurs one billed call.",
                    ),
                    (
                        "Output",
                        "Each answer appears under ===== MEMBER ===== as it finishes.",
                    ),
                    ("--session NAME", "Each member keeps its own history."),
                    ("Follow-up", "Repeat -g and --session. Omit --role and -s."),
                ],
            ),
        ],
    }
}

fn ask_args(root: &Matches<'_>) -> AskArgs {
    let role = root.value("role");
    AskArgs {
        model: root.value("model"),
        files: root.values("file"),
        role_given: root.given_count("role") > 0,
        role: if role.is_empty() {
            "plain".to_owned()
        } else {
            role
        },
        system: root.value("system-prompt"),
        effort: root.value("effort"),
        max_output_tokens: root.value("max-output-tokens").parse().unwrap_or(0),
        privacy: root.value("privacy"),
        providers: root.values("provider"),
        any_provider: root.flag("any-provider"),
        group: root.value("group"),
        expect_model_id: root.value("expect-model-id"),
        session: root.value("session"),
        query: root.value("query"),
    }
}

/// Question options and subcommands are separate grammars; mixing them is almost always a
/// query that happens to be a subcommand name.
fn check_grammar(root: &Matches<'_>, ask: &AskArgs) -> Result<(), Refusal> {
    let command_used = root.child.is_some();
    let question_used = QUESTION_INPUTS
        .iter()
        .any(|name| root.given_count(name) > 0);
    if command_used && question_used {
        return Err(Refusal::Grammar(
            "question options cannot be combined with a subcommand; put a query that is a \
             subcommand name after --"
                .to_owned(),
        ));
    }
    if !command_used && ask.query.is_empty() {
        return Err(Refusal::Grammar("missing query; see --help".to_owned()));
    }
    // An empty value would silently mean "no session" or "no group", which is not what was
    // asked.
    for (name, value) in [("session", &ask.session), ("group", &ask.group)] {
        if root.given_count(name) > 0 && value.is_empty() {
            return Err(Refusal::Grammar(format!("--{name} needs a name")));
        }
    }
    Ok(())
}

fn invocation(root: &Matches<'_>, ask: AskArgs) -> Invocation {
    let leaf = root.leaf();
    let names: Vec<&str> = leaf.path.split(' ').skip(1).collect();
    let names = match names.as_slice() {
        ["models", rest @ ..] => rest,
        all => all,
    };
    let since = leaf.value("since");
    match names {
        ["find"] => Invocation::Find {
            name: leaf.value("name"),
            refresh: leaf.flag("refresh"),
        },
        ["show"] => Invocation::Show {
            name: leaf.value("model"),
            filters: ShowFilters {
                zdr: leaf.value("zdr"),
                quantization: leaf.value("quant"),
            },
        },
        ["save"] => Invocation::Save {
            alias: leaf.value("alias"),
            model_id: leaf.value("model_id"),
        },
        ["remove"] => Invocation::Remove {
            alias: leaf.value("alias"),
        },
        ["list"] => Invocation::List,
        ["pin"] => Invocation::Pin {
            name: leaf.value("model"),
            tags: leaf.values("tags"),
        },
        ["unpin"] => Invocation::Unpin {
            name: leaf.value("model"),
        },
        ["group", "add"] => Invocation::GroupAdd {
            name: leaf.value("name"),
            list: leaf.value("models"),
        },
        ["group", "remove"] => Invocation::GroupRemove {
            name: leaf.value("name"),
            list: leaf.value("models"),
            list_given: leaf.given_count("models") > 0,
        },
        ["group", "list"] => Invocation::GroupList,
        ["spend"] => Invocation::Spend {
            since: if since.is_empty() {
                "all".to_owned()
            } else {
                since
            },
            resolve: leaf.flag("resolve"),
        },
        ["login"] => Invocation::Login {
            replace: leaf.flag("replace"),
        },
        ["logout"] => Invocation::Logout {
            management: leaf.flag("management"),
        },
        ["auth", "set"] => Invocation::AuthSet {
            management: leaf.flag("management"),
            replace: leaf.flag("replace"),
        },
        ["status"] => Invocation::Status,
        ["account", "balance"] => Invocation::AccountBalance,
        ["account", "keys"] => Invocation::AccountKeys,
        ["account", "credits"] => Invocation::AccountCredits,
        ["account", "activity"] => Invocation::AccountActivity {
            days: leaf.value("days").parse().unwrap_or(DEFAULT_ACTIVITY_DAYS),
        },
        _ => Invocation::Ask(Box::new(ask)),
    }
}

/// Reads a command line (without the program name).
pub fn parse_command_line(args: Vec<String>) -> Result<CommandLine, Refusal> {
    let grammar = grammar();
    let matches = match parse(&grammar, args) {
        Ok(Parsed::Run(matches)) => matches,
        Ok(Parsed::Help(command, path)) => {
            let content = root_help();
            let content = std::ptr::eq(command, &raw const grammar).then_some(&content);
            return Ok(CommandLine::Print(render_help(
                command,
                &path,
                content,
                detect_help_style(),
            )));
        }
        Ok(Parsed::Version) => return Ok(CommandLine::Print(format!("{VERSION_TEXT}\n"))),
        Err(UsageError(text)) => return Err(Refusal::Syntax(text)),
    };
    let ask = ask_args(&matches);
    check_grammar(&matches, &ask)?;
    Ok(CommandLine::Run(invocation(&matches, ask)))
}

#[cfg(test)]
mod tests;
