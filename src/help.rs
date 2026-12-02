//! Help pages with aligned two-column sections, leaf commands listed by path, examples on the
//! top-level page, and color that never changes the plain layout.

use std::io::IsTerminal;

use crate::args::{Command, Opt, Positional, Role};
use crate::term::{Stream, environment, paint, stream_color};

#[derive(Debug, Clone, Default)]
pub struct HelpExample {
    pub caption: String,
    /// Never wrapped, so they stay copyable.
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct HelpNoteSection {
    pub title: String,
    pub entries: Vec<(String, String)>,
}

/// Material shown only on the top-level page.
#[derive(Debug, Clone, Default)]
pub struct HelpContent {
    /// Replaces the program path as the page title.
    pub title: String,
    /// Show command groups on the overview; their own pages list the subcommands.
    pub summarize_commands: bool,
    pub examples: Vec<HelpExample>,
    pub notes: Vec<HelpNoteSection>,
}

pub const DEFAULT_HELP_WIDTH: usize = 80;
const MIN_HELP_WIDTH: usize = 40;
const MAX_HELP_WIDTH: usize = 100;
const PAGE_INDENT: usize = 2;
const EXAMPLE_INDENT: usize = 4;
const STACKED_INDENT: usize = 6;
const COLUMN_GAP: usize = 2;
/// A wider left cell moves its description to the next line instead of widening the column
/// for every row on the page.
const MAX_LEFT_CELL: usize = 30;
/// Narrower description columns wrap into a ragged strip, so rows stack instead.
const MIN_DESCRIPTION_ROOM: usize = 24;
const MIN_WRAP_WIDTH: usize = 10;
/// Long names of options without a short name line up under those that have one ("-m, ").
const SHORT_NAME_SLOT: &str = "    ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpStyle {
    pub color: bool,
    pub width: usize,
}

impl Default for HelpStyle {
    fn default() -> Self {
        Self {
            color: false,
            width: DEFAULT_HELP_WIDTH,
        }
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Plain,
    Title,
    Header,
    Literal,
    Placeholder,
    Caption,
}

impl Tone {
    /// SGR codes from the terminal's own 16-color palette, so they follow its light or dark
    /// theme.
    const fn sgr(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Title => "1",
            Self::Header => "1;32",
            Self::Literal => "1;36",
            Self::Placeholder => "36",
            Self::Caption => "2",
        }
    }
}

/// One output line. Its width counts only visible characters, so padding and wrapping come
/// out the same with and without color.
#[derive(Clone)]
struct Line {
    color: bool,
    text: String,
    width: usize,
}

impl Line {
    const fn new(color: bool) -> Self {
        Self {
            color,
            text: String::new(),
            width: 0,
        }
    }

    fn add(mut self, text: &str, tone: Tone) -> Self {
        self.text.push_str(&paint(tone.sgr(), text, self.color));
        self.width += text.len();
        self
    }

    fn plain(self, text: &str) -> Self {
        self.add(text, Tone::Plain)
    }

    fn append(mut self, other: &Self) -> Self {
        self.text.push_str(&other.text);
        self.width += other.width;
        self
    }

    fn pad_to(mut self, column: usize) -> Self {
        if self.width < column {
            self.text.push_str(&" ".repeat(column - self.width));
            self.width = column;
        }
        self
    }

    fn emit(&self, out: &mut String) {
        out.push_str(&self.text);
        out.push('\n');
    }
}

struct Row {
    left: Line,
    description: String,
}

struct Section {
    title: String,
    rows: Vec<Row>,
}

/// Where descriptions start on a page; stacked pages put every description under its cell.
struct Geometry {
    width: usize,
    column: usize,
    stacked: bool,
}

/// Greedy word wrap; a word longer than the width gets a line of its own.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        if !current.is_empty() && current.len() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn render_paragraph(out: &mut String, text: &str, indent: usize, tone: Tone, style: HelpStyle) {
    let room = style.width.saturating_sub(indent).max(MIN_WRAP_WIDTH);
    for piece in wrap(text, room) {
        Line::new(style.color)
            .pad_to(indent)
            .add(&piece, tone)
            .emit(out);
    }
}

fn render_header(out: &mut String, title: &str, color: bool) {
    Line::new(color).add(title, Tone::Header).emit(out);
}

fn placeholder_name(name: &str) -> String {
    name.to_ascii_uppercase().replace('-', "_")
}

fn option_placeholder(option: &Opt) -> String {
    match (option.value_name, option.long.first(), option.short) {
        (Some(text), _, _) => text.to_owned(),
        (None, Some(long), _) => placeholder_name(long),
        (None, None, Some(short)) => placeholder_name(&short.to_string()),
        (None, None, None) => String::new(),
    }
}

fn positional_name(positional: &Positional) -> String {
    positional
        .display
        .map_or_else(|| placeholder_name(positional.name), str::to_owned)
}

fn has_options(command: &Command) -> bool {
    command
        .options
        .iter()
        .any(|option| option.role != Role::Help && !option.group.is_empty())
}

fn listed_commands(command: &Command) -> impl DoubleEndedIterator<Item = &Command> {
    command.commands.iter().filter(|child| child.listed)
}

/// The command path, then [OPTIONS] and positional placeholders. A positional is bracketed
/// only through its display text, since the question's own QUERY is optional to the parser
/// but required to ask.
fn command_cell(command: &Command, path: &str, color: bool) -> Line {
    let mut cell = Line::new(color).add(path, Tone::Literal);
    if has_options(command) {
        cell = cell.plain(" ").add("[OPTIONS]", Tone::Placeholder);
    }
    for positional in &command.positionals {
        cell = cell
            .plain(" ")
            .add(&positional_name(positional), Tone::Placeholder);
    }
    cell
}

fn option_cell(option: &Opt, color: bool) -> Line {
    let mut cell = Line::new(color);
    let mut first = true;
    if let Some(short) = option.short {
        cell = cell.add(&format!("-{short}"), Tone::Literal);
        first = false;
    } else {
        cell = cell.plain(SHORT_NAME_SLOT);
    }
    for name in &option.long {
        if !first {
            cell = cell.plain(", ");
        }
        cell = cell.add(&format!("--{name}"), Tone::Literal);
        first = false;
    }
    if option.takes_value {
        cell = cell
            .plain(" ")
            .add(&option_placeholder(option), Tone::Placeholder);
    }
    cell
}

/// Leaf commands in definition order, each with its path relative to the page; commands that
/// only group others get no row.
fn command_rows(command: &Command, color: bool, summarize: bool) -> Vec<Row> {
    let mut stack: Vec<(&Command, String)> = listed_commands(command)
        .rev()
        .map(|child| (child, child.name.to_owned()))
        .collect();
    let mut rows = Vec::new();
    while let Some((next, path)) = stack.pop() {
        let left = if listed_commands(next).next().is_some() {
            if !summarize {
                let children = listed_commands(next).rev();
                stack.extend(children.map(|child| (child, format!("{path} {}", child.name))));
                continue;
            }
            Line::new(color)
                .add(&path, Tone::Literal)
                .plain(" ")
                .add("COMMAND", Tone::Placeholder)
        } else {
            command_cell(next, &path, color)
        };
        rows.push(Row {
            left,
            description: next.about.clone(),
        });
    }
    rows
}

fn group_section(command: &Command, group: &str, color: bool) -> Section {
    let options = command
        .options
        .iter()
        .filter(|option| option.group == group);
    Section {
        title: group.to_ascii_uppercase(),
        rows: options
            .map(|option| Row {
                left: option_cell(option, color),
                description: option.help.clone(),
            })
            .collect(),
    }
}

/// Arguments, the option groups, the commands, then the group holding the help flag, so the
/// options that apply everywhere come last.
fn sections_of(command: &Command, color: bool, summarize: bool) -> Vec<Section> {
    let arguments = Section {
        title: "ARGUMENTS".to_owned(),
        rows: command
            .positionals
            .iter()
            .map(|positional| Row {
                left: Line::new(color).add(&positional_name(positional), Tone::Placeholder),
                description: positional.help.to_owned(),
            })
            .collect(),
    };
    let mut sections = vec![arguments];
    let help_group = command
        .options
        .iter()
        .find(|option| option.role == Role::Help)
        .map_or("", |help| help.group);
    let mut groups: Vec<&str> = Vec::new();
    for option in &command.options {
        if !option.group.is_empty() && option.group != help_group && !groups.contains(&option.group)
        {
            groups.push(option.group);
        }
    }
    sections.extend(
        groups
            .into_iter()
            .map(|group| group_section(command, group, color)),
    );
    sections.push(Section {
        title: "COMMANDS".to_owned(),
        rows: command_rows(command, color, summarize),
    });
    if !help_group.is_empty() {
        sections.push(group_section(command, help_group, color));
    }
    sections.retain(|section| !section.rows.is_empty());
    sections
}

fn geometry_of(sections: &[Section], width: usize) -> Geometry {
    let widths = sections
        .iter()
        .flat_map(|section| &section.rows)
        .map(|row| row.left.width);
    let widest = widths
        .filter(|width| *width <= MAX_LEFT_CELL)
        .max()
        .unwrap_or(0);
    let column = PAGE_INDENT + widest + COLUMN_GAP;
    if width < column + MIN_DESCRIPTION_ROOM {
        return Geometry {
            width,
            column: STACKED_INDENT,
            stacked: true,
        };
    }
    Geometry {
        width,
        column,
        stacked: false,
    }
}

fn render_row(out: &mut String, row: &Row, geometry: &Geometry, color: bool) {
    let mut line = Line::new(color).pad_to(PAGE_INDENT).append(&row.left);
    let room = geometry
        .width
        .saturating_sub(geometry.column)
        .max(MIN_WRAP_WIDTH);
    let pieces = wrap(&row.description, room);
    let mut remaining = pieces.as_slice();
    let beside = !geometry.stacked && line.width + COLUMN_GAP <= geometry.column;
    if beside && let Some((first, rest)) = remaining.split_first() {
        line = line.pad_to(geometry.column).plain(first);
        remaining = rest;
    }
    line.emit(out);
    for piece in remaining {
        Line::new(color)
            .pad_to(geometry.column)
            .plain(piece)
            .emit(out);
    }
}

fn render_usage(out: &mut String, command: &Command, path: &str, color: bool) {
    render_header(out, "USAGE", color);
    let has_commands = listed_commands(command).next().is_some();
    if !command.positionals.is_empty() || !has_commands {
        Line::new(color)
            .pad_to(PAGE_INDENT)
            .append(&command_cell(command, path, color))
            .emit(out);
    }
    if has_commands {
        Line::new(color)
            .pad_to(PAGE_INDENT)
            .add(path, Tone::Literal)
            .plain(" ")
            .add("COMMAND", Tone::Placeholder)
            .emit(out);
    }
}

fn render_examples(out: &mut String, examples: &[HelpExample], style: HelpStyle) {
    if examples.is_empty() {
        return;
    }
    out.push('\n');
    render_header(out, "EXAMPLES", style.color);
    for (index, example) in examples.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        render_paragraph(out, &example.caption, PAGE_INDENT, Tone::Caption, style);
        for command in &example.commands {
            Line::new(style.color)
                .pad_to(EXAMPLE_INDENT)
                .plain(command)
                .emit(out);
        }
    }
}

fn render_command_hint(out: &mut String, path: &str, style: HelpStyle) {
    out.push('\n');
    render_paragraph(out, "For details on a command, run:", 0, Tone::Plain, style);
    Line::new(style.color)
        .pad_to(PAGE_INDENT)
        .add(path, Tone::Literal)
        .plain(" ")
        .add("COMMAND", Tone::Placeholder)
        .plain(" ")
        .add("--help", Tone::Literal)
        .emit(out);
}

/// The terminal's width when known and above 0, else COLUMNS when it is a whole number above
/// 0, else `DEFAULT_HELP_WIDTH`; clamped to 40..100.
#[must_use]
pub fn help_width(terminal_columns: Option<usize>, columns_env: &str) -> usize {
    let digits = !columns_env.is_empty() && columns_env.bytes().all(|byte| byte.is_ascii_digit());
    let from_env = || columns_env.parse::<usize>().ok().filter(|_| digits);
    let columns = terminal_columns
        .filter(|columns| *columns > 0)
        .or_else(from_env);
    columns
        .filter(|columns| *columns > 0)
        .unwrap_or(DEFAULT_HELP_WIDTH)
        .clamp(MIN_HELP_WIDTH, MAX_HELP_WIDTH)
}

/// `stream_color` and `help_width` applied to the environment and stdout.
#[must_use]
pub fn detect_help_style() -> HelpStyle {
    let stdout = std::io::stdout();
    let terminal_columns = stdout
        .is_terminal()
        .then(|| rustix::termios::tcgetwinsize(&stdout).ok())
        .flatten()
        .map(|size| usize::from(size.ws_col));
    HelpStyle {
        color: stream_color(Stream::Stdout),
        width: help_width(terminal_columns, &environment("COLUMNS")),
    }
}

/// The help page for `command`, reached as `path` (the program name and the command names
/// down to it). `content` is given for the top-level page only.
#[must_use]
pub fn render_help(
    command: &Command,
    path: &str,
    content: Option<&HelpContent>,
    style: HelpStyle,
) -> String {
    let mut out = String::new();
    let title = content
        .map(|content| content.title.as_str())
        .filter(|title| !title.is_empty());
    Line::new(style.color)
        .add(title.unwrap_or(path), Tone::Title)
        .emit(&mut out);
    render_paragraph(&mut out, &command.about, 0, Tone::Plain, style);
    out.push('\n');
    render_usage(&mut out, command, path, style.color);

    if let Some(content) = content {
        render_examples(&mut out, &content.examples, style);
    }
    let summarize = content.is_some_and(|content| content.summarize_commands);
    let sections = sections_of(command, style.color, summarize);
    let geometry = geometry_of(&sections, style.width);
    for section in &sections {
        out.push('\n');
        render_header(&mut out, &section.title, style.color);
        for row in &section.rows {
            render_row(&mut out, row, &geometry, style.color);
        }
    }

    if let Some(content) = content {
        for section in &content.notes {
            out.push('\n');
            render_header(&mut out, &section.title, style.color);
            for (label, description) in &section.entries {
                let row = Row {
                    left: Line::new(style.color).add(label, Tone::Literal),
                    description: description.clone(),
                };
                render_row(&mut out, &row, &geometry, style.color);
            }
        }
    }
    if listed_commands(command).next().is_some() {
        render_command_hint(&mut out, path, style);
    }
    out
}

#[cfg(test)]
mod tests;
