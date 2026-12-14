//! A command line described as data (commands, options and positionals) and the parser over
//! that description. The help renderer reads the same description, so a page cannot drift
//! from what the parser accepts.

use std::collections::VecDeque;

/// What an option's value must look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Text,
    OneOf(&'static [&'static str]),
    /// Matched without regard to case and stored in the listed spelling.
    OneOfAnyCase(&'static [&'static str]),
    WholeNumber {
        min: i64,
        max: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Plain,
    Help,
    Version,
}

#[derive(Debug, Clone)]
pub struct Opt {
    pub short: Option<char>,
    /// Long names without their dashes; the first is the one messages use.
    pub long: Vec<&'static str>,
    pub takes_value: bool,
    strict_value: bool,
    pub repeatable: bool,
    /// The value's name on a help page; the first long name in capitals when unset.
    pub value_name: Option<&'static str>,
    pub help: String,
    /// The help section the option is listed under; an empty group hides it.
    pub group: &'static str,
    pub check: Check,
    pub role: Role,
}

impl Opt {
    fn new(names: &'static str, help: impl Into<String>, takes_value: bool) -> Self {
        let mut short = None;
        let mut long = Vec::new();
        for name in names.split(',') {
            if let Some(name) = name.strip_prefix("--") {
                long.push(name);
            } else if let Some(name) = name.strip_prefix('-') {
                short = name.chars().next();
            }
        }
        Self {
            short,
            long,
            takes_value,
            strict_value: false,
            repeatable: false,
            value_name: None,
            help: help.into(),
            group: "OPTIONS",
            check: Check::Text,
            role: Role::Plain,
        }
    }

    /// An option that takes one value. `names` is written as on a help page: `-m,--model`.
    #[must_use]
    pub fn value(names: &'static str, help: impl Into<String>) -> Self {
        Self::new(names, help, true)
    }

    /// Require a space after the short name and preserve an explicit empty long value.
    /// Older options accept attached text and treat an empty assignment as omitted.
    #[must_use]
    pub const fn strict_value(mut self) -> Self {
        self.strict_value = true;
        self
    }

    #[must_use]
    pub fn flag(names: &'static str, help: impl Into<String>) -> Self {
        Self::new(names, help, false)
    }

    #[must_use]
    pub fn help_flag(group: &'static str) -> Self {
        Self::flag("-h,--help", "Show this help and exit")
            .role(Role::Help)
            .group(group)
    }

    #[must_use]
    pub const fn value_name(mut self, name: &'static str) -> Self {
        self.value_name = Some(name);
        self
    }

    #[must_use]
    pub const fn group(mut self, group: &'static str) -> Self {
        self.group = group;
        self
    }

    #[must_use]
    pub const fn check(mut self, check: Check) -> Self {
        self.check = check;
        self
    }

    /// Each occurrence adds one value instead of being an error after the first.
    #[must_use]
    pub const fn repeatable(mut self) -> Self {
        self.repeatable = true;
        self
    }

    #[must_use]
    pub const fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    /// The name error messages use: the first long name, else the short one.
    #[must_use]
    pub fn name(&self) -> String {
        match (self.long.first(), self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => String::new(),
        }
    }

    fn type_label(&self) -> String {
        match self.check {
            Check::Text => "TEXT".to_owned(),
            Check::OneOf(set) | Check::OneOfAnyCase(set) => format!("TEXT:{}", braced(set)),
            Check::WholeNumber {
                min: 1,
                max: i64::MAX,
            } => "INT:POSITIVE".to_owned(),
            Check::WholeNumber { min, max } => format!("INT:INT in [{min} - {max}]"),
        }
    }
}

fn braced(set: &[&str]) -> String {
    format!("{{{}}}", set.join(","))
}

#[derive(Debug, Clone)]
pub struct Positional {
    pub name: &'static str,
    /// Text shown in place of the name in capitals, such as `TAG...` or `[MODELS]`.
    pub display: Option<&'static str>,
    pub help: &'static str,
    pub required: bool,
    /// Takes every remaining argument instead of one.
    pub many: bool,
}

impl Positional {
    #[must_use]
    pub const fn new(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            display: None,
            help,
            required: false,
            many: false,
        }
    }

    #[must_use]
    pub const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    #[must_use]
    pub const fn many(mut self) -> Self {
        self.many = true;
        self
    }

    #[must_use]
    pub const fn display(mut self, text: &'static str) -> Self {
        self.display = Some(text);
        self
    }
}

#[derive(Debug, Clone)]
pub struct Command {
    pub name: &'static str,
    pub about: String,
    pub options: Vec<Opt>,
    pub positionals: Vec<Positional>,
    pub commands: Vec<Command>,
    /// False keeps the command, and every command under it, off its parent's help page.
    pub listed: bool,
    /// The command only groups others, so one of them must follow it.
    pub command_required: bool,
}

impl Command {
    /// A command with the help flag every command has, listed under `help_group`.
    #[must_use]
    pub fn new(name: &'static str, about: impl Into<String>, help_group: &'static str) -> Self {
        Self {
            name,
            about: about.into(),
            options: vec![Opt::help_flag(help_group)],
            positionals: Vec::new(),
            commands: Vec::new(),
            listed: true,
            command_required: false,
        }
    }

    #[must_use]
    pub fn option(mut self, option: Opt) -> Self {
        self.options.push(option);
        self
    }

    #[must_use]
    pub fn positional(mut self, positional: Positional) -> Self {
        self.positionals.push(positional);
        self
    }

    #[must_use]
    pub fn command(mut self, command: Self) -> Self {
        self.commands.push(command);
        self
    }

    #[must_use]
    pub const fn unlisted(mut self) -> Self {
        self.listed = false;
        self
    }

    #[must_use]
    pub const fn command_required(mut self) -> Self {
        self.command_required = true;
        self
    }
}

/// A command line that cannot be run as written. The text is complete; it names no program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

#[derive(Debug)]
struct Extra {
    text: String,
    /// A `--` that was kept only so the message can show where it stood.
    mark: bool,
}

/// What one command received, and the command given after it when there is one.
#[derive(Debug)]
pub struct Matches<'a> {
    pub command: &'a Command,
    /// The program name and every command name down to this one, separated by spaces.
    pub path: String,
    options: Vec<Vec<String>>,
    positionals: Vec<Vec<String>>,
    extras: Vec<Extra>,
    pub child: Option<Box<Self>>,
}

#[derive(Debug)]
pub enum Parsed<'a> {
    Run(Matches<'a>),
    /// Help was asked for; the page is the one for this command and path.
    Help(&'a Command, String),
    Version,
}

enum Token<'t> {
    Mark,
    Long {
        name: &'t str,
        value: Option<&'t str>,
    },
    Short {
        name: char,
        rest: &'t str,
    },
    Word,
}

/// Space and `!` cannot start an option name, and a third dash makes the word plain text.
const fn starts_a_name(first: char) -> bool {
    first != '-' && first > '!'
}

impl<'a> Matches<'a> {
    fn new(command: &'a Command, path: String) -> Self {
        Self {
            command,
            path,
            options: vec![Vec::new(); command.options.len()],
            positionals: vec![Vec::new(); command.positionals.len()],
            extras: Vec::new(),
            child: None,
        }
    }

    fn classify<'t>(&self, token: &'t str) -> Token<'t> {
        if token == "--" {
            return Token::Mark;
        }
        if let Some(body) = token.strip_prefix("--")
            && body.chars().next().is_some_and(starts_a_name)
        {
            return match body.split_once('=') {
                Some((name, value)) => Token::Long {
                    name,
                    value: Some(value),
                },
                None => Token::Long {
                    name: body,
                    value: None,
                },
            };
        }
        if let Some(body) = token.strip_prefix('-')
            && let Some(name) = body.chars().next()
            && starts_a_name(name)
        {
            let rest = &body[name.len_utf8()..];
            // A negative number is text unless the command really has a digit option.
            let numeric = name.is_ascii_digit()
                || (name == '.' && rest.starts_with(|next: char| next.is_ascii_digit()));
            if numeric
                && !self
                    .command
                    .options
                    .iter()
                    .any(|option| option.short == Some(name))
            {
                return Token::Word;
            }
            return Token::Short { name, rest };
        }
        Token::Word
    }

    fn take_positional(&mut self, token: String) {
        let slots = self.command.positionals.iter().zip(&mut self.positionals);
        for (positional, values) in slots {
            if values.is_empty() || positional.many {
                values.push(token);
                return;
            }
        }
        self.extras.push(Extra {
            text: token,
            mark: false,
        });
    }

    /// An option that takes a value always takes the next argument, whatever it looks like,
    /// so a value may start with a dash.
    fn take_option(
        &mut self,
        index: usize,
        inline: Option<&str>,
        args: &mut VecDeque<String>,
    ) -> Result<(), UsageError> {
        let option = &self.command.options[index];
        let inline = inline.filter(|value| option.strict_value || !value.is_empty());
        let value = match (option.takes_value, inline) {
            (_, Some(value)) => value.to_owned(),
            (false, None) => "true".to_owned(),
            (true, None) => args.pop_front().ok_or_else(|| {
                UsageError(format!(
                    "{}: 1 required {} missing",
                    option.name(),
                    option.type_label()
                ))
            })?,
        };
        self.options[index].push(value);
        Ok(())
    }

    fn parse(
        command: &'a Command,
        path: String,
        args: &mut VecDeque<String>,
        root: bool,
    ) -> Result<Self, UsageError> {
        let mut matches = Self::new(command, path);
        let mut positional_only = false;
        while let Some(token) = args.pop_front() {
            if positional_only {
                matches.take_positional(token);
                continue;
            }
            match matches.classify(&token) {
                Token::Mark => {
                    positional_only = true;
                    // A command with nothing left to fill hands the rest back to its parent.
                    if !root && !matches.positionals.iter().any(Vec::is_empty) {
                        break;
                    }
                    matches.extras.push(Extra {
                        text: token,
                        mark: true,
                    });
                }
                Token::Word => {
                    let named = command.commands.iter().find(|child| child.name == token);
                    match named {
                        Some(child) if matches.child.is_none() => {
                            let path = format!("{} {}", matches.path, child.name);
                            let parsed = Self::parse(child, path, args, false)?;
                            matches.child = Some(Box::new(parsed));
                        }
                        _ => matches.take_positional(token),
                    }
                }
                Token::Long { name, value } => {
                    match command
                        .options
                        .iter()
                        .position(|option| option.long.contains(&name))
                    {
                        Some(index) => matches.take_option(index, value, args)?,
                        None => matches.extras.push(Extra {
                            text: token,
                            mark: false,
                        }),
                    }
                }
                Token::Short { name, rest } => {
                    let found = command
                        .options
                        .iter()
                        .position(|option| option.short == Some(name));
                    match found {
                        Some(index) if command.options[index].takes_value => {
                            let attached = (!rest.is_empty()).then_some(rest);
                            if command.options[index].strict_value && attached.is_some() {
                                return Err(UsageError(format!(
                                    "use -{name} followed by a space and a value"
                                )));
                            }
                            matches.take_option(index, attached, args)?;
                        }
                        Some(index) => {
                            matches.options[index].push("true".to_owned());
                            if !rest.is_empty() {
                                args.push_front(format!("-{rest}"));
                            }
                        }
                        None => matches.extras.push(Extra {
                            text: token,
                            mark: false,
                        }),
                    }
                }
            }
        }
        Ok(matches)
    }

    /// The last command given: this one, or the deepest one after it.
    #[must_use]
    pub fn leaf(&self) -> &Self {
        let mut current = self;
        while let Some(child) = &current.child {
            current = child;
        }
        current
    }

    fn given(&self, role: Role) -> bool {
        let options = self.command.options.iter().zip(&self.options);
        options
            .into_iter()
            .any(|(option, values)| option.role == role && !values.is_empty())
    }

    fn help_requested(&self) -> bool {
        self.given(Role::Help)
            || self
                .child
                .as_ref()
                .is_some_and(|child| child.help_requested())
    }

    /// Checks and normalizes every value given, this command's before its child's.
    fn check_values(&mut self) -> Result<(), UsageError> {
        for (option, values) in self.command.options.iter().zip(&mut self.options) {
            if values.is_empty() {
                continue;
            }
            let name = option.name();
            if !option.takes_value {
                let last = values.last().map(String::as_str).unwrap_or_default();
                let Some(on) = flag_value(last) else {
                    return Err(UsageError(format!("Could not convert: {name} = {last}")));
                };
                *values = vec![on.to_string()];
                continue;
            }
            if !option.repeatable && values.len() > 1 {
                let count = values.len();
                return Err(UsageError(format!(
                    "{name}: At most 1 required but received {count}"
                )));
            }
            for value in values {
                check_value(&name, option.check, value)?;
            }
        }
        match &mut self.child {
            Some(child) => child.check_values(),
            None => Ok(()),
        }
    }

    fn check_required(&self) -> Result<(), UsageError> {
        for (positional, values) in self.command.positionals.iter().zip(&self.positionals) {
            if positional.required && values.is_empty() {
                return Err(UsageError(format!("{} is required", positional.name)));
            }
        }
        match &self.child {
            Some(child) => child.check_required(),
            None if self.command.command_required => {
                Err(UsageError("A subcommand is required".to_owned()))
            }
            None => Ok(()),
        }
    }

    fn check_extras(&self) -> Result<(), UsageError> {
        let unexpected = self.extras.iter().filter(|extra| !extra.mark).count();
        if unexpected > 0 {
            let texts: Vec<&str> = self
                .extras
                .iter()
                .map(|extra| extra.text.as_str())
                .collect();
            let lead = if texts.len() > 1 {
                "The following arguments were not expected"
            } else {
                "The following argument was not expected"
            };
            return Err(UsageError(format!(
                "{}: {lead}: {}",
                self.command.name,
                texts.join(" ")
            )));
        }
        match &self.child {
            Some(child) => child.check_extras(),
            None => Ok(()),
        }
    }

    fn option_values(&self, name: &str) -> &[String] {
        let options = self.command.options.iter().zip(&self.options);
        for (option, values) in options {
            if option.long.contains(&name) {
                return values;
            }
        }
        let positionals = self.command.positionals.iter().zip(&self.positionals);
        for (positional, values) in positionals {
            if positional.name == name {
                return values;
            }
        }
        &[]
    }

    /// Every value given for the option or positional with this name (a long name, no dashes).
    #[must_use]
    pub fn values(&self, name: &str) -> Vec<String> {
        self.option_values(name).to_vec()
    }

    /// The value given, or an empty string.
    #[must_use]
    pub fn value(&self, name: &str) -> String {
        self.option_values(name).last().cloned().unwrap_or_default()
    }

    #[must_use]
    pub fn given_count(&self, name: &str) -> usize {
        self.option_values(name).len()
    }

    #[must_use]
    pub fn flag(&self, name: &str) -> bool {
        self.option_values(name)
            .last()
            .is_some_and(|value| value == "true")
    }
}

/// The words a flag written as `--flag=WORD` accepts; a whole number counts as its sign.
fn flag_value(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "enable" | "t" | "y" | "+" => Some(true),
        "false" | "off" | "no" | "disable" | "f" | "n" | "-" => Some(false),
        number => number.parse::<i64>().ok().map(|count| count > 0),
    }
}

fn check_value(name: &str, check: Check, value: &mut String) -> Result<(), UsageError> {
    match check {
        Check::Text => Ok(()),
        Check::OneOf(set) if set.contains(&value.as_str()) => Ok(()),
        Check::OneOfAnyCase(set) => {
            let Some(listed) = set.iter().find(|listed| listed.eq_ignore_ascii_case(value)) else {
                return Err(UsageError(format!(
                    "{name}: {value} not in {}",
                    braced(set)
                )));
            };
            *value = (*listed).to_owned();
            Ok(())
        }
        Check::OneOf(set) => Err(UsageError(format!(
            "{name}: {value} not in {}",
            braced(set)
        ))),
        Check::WholeNumber { min, max } => {
            // Decimal digits, with the padding and plus sign a shell variable can carry. The
            // stored value becomes the bare digits so every reader converts it the same way.
            // A leading zero is refused: version 0.1.14 read such a number as octal, and a
            // silent change of its value would change what a call may cost.
            let trimmed = value.trim_ascii();
            let digits = trimmed.strip_prefix('+').unwrap_or(trimmed);
            let plain = !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'));
            match digits.parse::<i64>() {
                Ok(number) if plain && (min..=max).contains(&number) => {
                    *value = number.to_string();
                    Ok(())
                }
                _ => Err(UsageError(format!(
                    "{name}: Value {value} not in range [{min} - {max}]"
                ))),
            }
        }
    }
}

/// Parses `args` (without the program name) against `root`.
///
/// Help wins over every error found after the arguments are read, and the version flag over
/// every error but help, so `--help` works on a line that is otherwise wrong.
pub fn parse(root: &Command, args: Vec<String>) -> Result<Parsed<'_>, UsageError> {
    let mut args = VecDeque::from(args);
    let mut matches = Matches::parse(root, root.name.to_owned(), &mut args, true)?;
    if matches.help_requested() {
        let leaf = matches.leaf();
        return Ok(Parsed::Help(leaf.command, leaf.path.clone()));
    }
    if matches.given(Role::Version) {
        return Ok(Parsed::Version);
    }
    matches.check_values()?;
    matches.check_required()?;
    matches.check_extras()?;
    Ok(Parsed::Run(matches))
}

#[cfg(test)]
mod tests;
