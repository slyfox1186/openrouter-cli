//! The command line of openrouter-cli: its grammar, its help text and the typed result of
//! parsing it.

use crate::args::{Check, Command, Matches, Opt, Parsed, Positional, Role, UsageError, parse};
use crate::config::{DEFAULT_EFFORT, DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_PRIVACY};
use crate::help::{HelpContent, HelpExample, HelpNoteSection, detect_help_style, render_help};

pub const PROGRAM: &str = "openrouter-cli";
pub const VERSION_TEXT: &str = concat!("openrouter-cli ", env!("CARGO_PKG_VERSION"));
pub const DEFAULT_ACTIVITY_DAYS: i32 = 30;
const MAX_ACTIVITY_DAYS: i64 = 30;
const DEFAULT_ROLE: &str = "plain";
const DEFAULT_SPEND_PERIOD: &str = "all";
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
    "hide-reasoning",
    "show-reasoning",
    "max-output-tokens",
    "privacy",
    "zdr",
    "quant",
    "service-tier",
    "provider",
    "any-provider",
    "preflight",
    "preflight-strict",
    "group",
    "expect-model-id",
    "session",
    "query",
    "question",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskArgs {
    pub model: String,
    pub files: Vec<String>,
    pub role: String,
    pub role_given: bool,
    pub system: String,
    pub effort: String,
    pub hide_reasoning: bool,
    /// 0 when the option was not given.
    pub max_output_tokens: i64,
    pub privacy: String,
    /// Lowercase precision sent as provider.quantizations; empty for any precision.
    pub quantization: String,
    pub service_tier: String,
    pub providers: Vec<String>,
    pub any_provider: bool,
    pub preflight: bool,
    pub preflight_strict: bool,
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
pub struct HealthArgs {
    pub name: String,
    pub tags: Vec<String>,
    pub privacy: String,
    pub probe: bool,
    pub timeout: u64,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Ask(Box<AskArgs>),
    Health(HealthArgs),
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

fn quantization_option(action: &str) -> Opt {
    Opt::value(
        "-Q,--quant,--quantization",
        format!(
            "{action} by precision (case-insensitive): {}. Default: all precisions.",
            QUANTIZATIONS.join(", ")
        ),
    )
    .check(Check::OneOfAnyCase(QUANTIZATIONS))
    .value_name("FORMAT")
}

fn model_commands() -> Vec<Command> {
    let help = "OPTIONS";
    vec![
        Command::new(
            "health",
            "Show recent public endpoint metrics. Use --probe for a paid live check.",
            help,
        )
        .positional(
            Positional::new("model", "Model id, alias or name, optionally with :TAG").required(),
        )
        .option(
            Opt::value(
                "-p,--provider",
                "Filter by route tag or base provider. Repeat to list several.",
            )
            .repeatable()
            .value_name("TAG"),
        )
        .option(
            Opt::value(
                "--privacy",
                "Override the configured probe policy. Only zdr requires zero data retention.",
            )
            .check(Check::OneOf(&[DEFAULT_PRIVACY, "no-training"]))
            .value_name("zdr|no-training"),
        )
        .option(Opt::flag(
            "--probe",
            "Send one billable test. Choose one exact tag with -p or MODEL:TAG.",
        ))
        .option(
            Opt::value(
                "--timeout",
                "Time limit for --probe only, 1 to 120 seconds. Default: 15.",
            )
            .check(Check::WholeNumber { min: 1, max: 120 })
            .value_name("SECONDS"),
        )
        .option(Opt::flag("--json", "Print a versioned JSON report.")),
        Command::new("find", "List models matching words", help)
            .option(Opt::flag("--refresh", "Refetch the catalog first"))
            .positional(Positional::new("name", "Words to match").required()),
        Command::new(
            "show",
            "Model prices, limits, efforts and providers. Filter by zero data retention with \
             --zdr on or --zdr off, and by precision with -Q or --quant.",
            help,
        )
        .positional(Positional::new("model", "Alias, id or name").required())
        .option(
            Opt::value(
                "--zdr",
                "Show endpoints on the ZDR list (on) or outside it (off). Default: all endpoints.",
            )
            .check(Check::OneOf(&["on", "off"]))
            .value_name("on|off"),
        )
        .option(quantization_option("Filter endpoints")),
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
    let question = [
        Opt::value("-q,--query", "Place the question anywhere among options. Use -q - for stdin.")
            .strict_value()
            .value_name("TEXT"),
        Opt::value(
            "-m,--model",
            "Model alias, id, ~author/family-latest, or name. Add :TAG to select one provider.",
        )
        .value_name("MODEL[:TAG]"),
        Opt::value(
            "-g,--group",
            "Ask a saved group. One billed call per member. Omit -m and -p.",
        )
        .value_name("NAME"),
        Opt::value("-f,--file", "Attach one file or quoted pattern. Repeat -f for more.").repeatable(),
        Opt::value(
            "--role",
            format!("Ask as written (plain) or get a verdict and findings by severity (review). Default: {DEFAULT_ROLE}."),
        )
        .check(Check::OneOf(&["review", DEFAULT_ROLE]))
        .value_name("plain|review"),
        Opt::value("-s,--system-prompt", "Add system instructions from text or @FILE.").value_name("TEXT"),
    ];
    let routing = [
        Opt::value("-e,--effort", format!("Reasoning effort: max, xhigh, high, medium, low, minimal, none. Default: {DEFAULT_EFFORT}."))
            .value_name("LEVEL"),
        Opt::flag("--hide-reasoning", "Hide reasoning text and summaries normally shown on stderr."),
        Opt::value("--max-output-tokens", format!("Output tokens, including reasoning. Default: {DEFAULT_MAX_OUTPUT_TOKENS}. Positive integer, capped at the model's limit."))
            .check(Check::WholeNumber { min: 1, max: i64::MAX })
            .value_name("N"),
        Opt::value("-p,--provider", "Override the saved provider. Repeat for more tags from show. Omit :TAG and --any-provider.")
            .repeatable()
            .value_name("TAG"),
        Opt::flag("--preflight", "Check endpoint health before sending. Incompatible with -g and --service-tier."),
        Opt::flag("--preflight-strict", "Requires --preflight. Stop if the lookup fails or no healthy route is available."),
        Opt::flag("--any-provider", "Skip the provider pin. Privacy rules still apply."),
        Opt::value("--service-tier", "Request default, flex, priority (also called fast) or ultrafast.")
            .check(Check::OneOf(&["default", "flex", "priority", "fast", "ultrafast"]))
            .value_name("TIER"),
        Opt::value("--privacy", format!("Default: {DEFAULT_PRIVACY} (zero data retention). Use no-training to allow retention without training."))
            .check(Check::OneOf(&[DEFAULT_PRIVACY, "no-training"]))
            .value_name("zdr|no-training"),
        Opt::value("--zdr", "Use on for --privacy zdr or off for --privacy no-training. Both allow ZDR endpoints.")
            .check(Check::OneOf(&["on", "off"]))
            .value_name("on|off"),
        quantization_option("Select providers"),
    ];
    question
        .into_iter()
        .map(|option| option.group("QUESTION OPTIONS"))
        .chain(
            routing
                .into_iter()
                .map(|option| option.group("REASONING AND ROUTING")),
        )
        .chain([
            Opt::value(
                "--session",
                "Save or resume a conversation. Use 1 to 64 characters (53 max for groups) from A-Z, a-z, 0-9, dot, underscore and hyphen. Omit -s and --role on follow-ups.",
            )
            .value_name("NAME")
            .group("QUESTION OPTIONS"),
            // Older callers explicitly opted in to the current default.
            Opt::flag("--show-reasoning", "").group(""),
            // The group parent uses this option for its children.
            Opt::value("--expect-model-id", "").group(""),
        ])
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
    .positional(
        Positional::new(
            "question",
            "Give one question here or with -q. Use - for stdin.",
        )
        .display("[QUERY]"),
    );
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
        .positional(
            Positional::new(
                "models",
                "Comma-separated members. Omit to remove the group.",
            )
            .display("[MODELS]"),
        ),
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
        .option(Opt::flag(
            "--management",
            "Store a Management key. Default: API key.",
        ))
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
                Opt::value("--days", format!("Completed UTC days, 1 to {MAX_ACTIVITY_DAYS}. Default: {DEFAULT_ACTIVITY_DAYS}."))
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
                    Opt::value(
                        "--since",
                        format!("Show spending for today (since midnight UTC), the last 7d or 30d, or all time. Default: {DEFAULT_SPEND_PERIOD}."),
                    )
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
        summarize_commands: true,
        examples: vec![
            example(
                "Ask a question",
                r#"openrouter-cli -m openai/gpt-4o "What is fp8?""#,
            ),
            example(
                "Ask using fp8 endpoints",
                r#"openrouter-cli -q "Why fp8?" -m qwen/qwen3-32b -Q fp8"#,
            ),
            example(
                "Inspect recent provider health",
                "openrouter-cli health qwen/qwen3-32b --json",
            ),
            example(
                "List fp8 endpoints with zero data retention",
                "openrouter-cli show qwen/qwen3-32b -Q fp8 --zdr on",
            ),
            example(
                "List endpoints outside the ZDR list",
                "openrouter-cli show qwen/qwen3-32b --zdr off",
            ),
        ],
        notes: vec![note(
            "USING THE CLI",
            &[
                (
                    "--",
                    "Use -q or -- before a question that starts with - or matches a command name.",
                ),
                (
                    "Config",
                    "Settings can override the effort, output budget and privacy defaults.",
                ),
                ("OPENROUTER_API_KEY", "Used when no API key is stored."),
            ],
        )],
    }
}

fn ask_args(root: &Matches<'_>) -> AskArgs {
    let role = root.value("role");
    AskArgs {
        model: root.value("model"),
        files: root.values("file"),
        role_given: root.given_count("role") > 0,
        role: if role.is_empty() {
            DEFAULT_ROLE.to_owned()
        } else {
            role
        },
        system: root.value("system-prompt"),
        effort: root.value("effort"),
        hide_reasoning: root.flag("hide-reasoning"),
        max_output_tokens: root.value("max-output-tokens").parse().unwrap_or(0),
        privacy: match (root.value("privacy"), root.value("zdr").as_str()) {
            (privacy, _) if !privacy.is_empty() => privacy,
            (_, "on") => DEFAULT_PRIVACY.to_owned(),
            (_, "off") => "no-training".to_owned(),
            _ => String::new(),
        },
        quantization: root.value("quant").to_ascii_lowercase(),
        service_tier: root.value("service-tier"),
        providers: root.values("provider"),
        preflight: root.flag("preflight"),
        preflight_strict: root.flag("preflight-strict"),
        any_provider: root.flag("any-provider"),
        group: root.value("group"),
        expect_model_id: root.value("expect-model-id"),
        session: root.value("session"),
        query: if root.given_count("query") > 0 {
            root.value("query")
        } else {
            root.value("question")
        },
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
    if root.given_count("query") > 0 && root.given_count("question") > 0 {
        return Err(Refusal::Grammar(
            "give the query only once, with -q or as an argument. Use -Q for quantization".into(),
        ));
    }
    if ask.hide_reasoning && root.flag("show-reasoning") {
        return Err(Refusal::Grammar(
            "--hide-reasoning cannot be combined with --show-reasoning".into(),
        ));
    }
    let zdr = root.value("zdr");
    if !zdr.is_empty()
        && root.given_count("privacy") > 0
        && (zdr == "on") != (ask.privacy == DEFAULT_PRIVACY)
    {
        return Err(Refusal::Grammar(format!(
            "--zdr {zdr} contradicts --privacy {}",
            ask.privacy
        )));
    }
    if ask.preflight_strict && !ask.preflight {
        return Err(Refusal::Grammar(
            "--preflight-strict requires --preflight".into(),
        ));
    }
    if ask.preflight && !ask.service_tier.is_empty() {
        return Err(Refusal::Grammar(
            "--service-tier cannot be combined with --preflight".into(),
        ));
    }
    if ask.preflight && !ask.group.is_empty() {
        return Err(Refusal::Grammar(
            "--preflight is unavailable for group questions".into(),
        ));
    }
    let leaf = root.leaf();
    if leaf.path.ends_with(" health") {
        if leaf.given_count("timeout") > 0 && !leaf.flag("probe") {
            return Err(Refusal::Grammar("--timeout requires --probe".into()));
        }
        let provider_count = leaf.given_count("provider");
        if leaf.flag("probe")
            && (provider_count > 1 || (provider_count == 0 && !leaf.value("model").contains(':')))
        {
            return Err(Refusal::Grammar(
                "--probe requires an exact provider tag".into(),
            ));
        }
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
        ["health"] => Invocation::Health(HealthArgs {
            name: leaf.value("model"),
            tags: leaf.values("provider"),
            privacy: leaf.value("privacy"),
            timeout: leaf.value("timeout").parse().unwrap_or(15),
            probe: leaf.flag("probe"),
            json: leaf.flag("json"),
        }),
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
                DEFAULT_SPEND_PERIOD.to_owned()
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
