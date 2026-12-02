//! The program: read the command line, load the settings and run the command.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use crate::account_commands::{
    cmd_account_activity, cmd_account_balance, cmd_account_credits, cmd_account_keys, cmd_status,
};
use crate::ask::cmd_ask;
use crate::auth_commands::{cmd_auth_set, cmd_login, cmd_logout};
use crate::cli::{CommandLine, Invocation, Refusal, parse_command_line};
use crate::commands::{load_inference_key, warn_plaintext_keys};
use crate::config::{Config, default_home, load_config};
use crate::error::{EXIT_INTERNAL, Error, Exit, Result};
use crate::http::{Http, HttpKeys};
use crate::secret::SecretString;
use crate::spend::{cmd_spend, cmd_spend_resolve};
use crate::term::{report, write_stderr, write_stdout};
use crate::{group_commands, model_commands, signals};

fn finish(result: Result<()>) -> i32 {
    match result {
        Ok(()) => Exit::Ok.code(),
        Err(error) => report(&error),
    }
}

fn ask(args: &crate::cli::AskArgs, config: &Config) -> i32 {
    let key = match load_inference_key(config) {
        Ok(key) => key,
        Err(error) => return report(&error),
    };
    let http = Http::new(
        config,
        HttpKeys {
            inference: key,
            management: SecretString::default(),
        },
    );
    if args.group.is_empty() {
        return cmd_ask(args, config, &http);
    }
    group_commands::ask(args, config, &http).unwrap_or_else(|error| report(&error))
}

fn setup_failure(invocation: &Invocation, config: Option<&Config>, error: &Error) -> i32 {
    if let Invocation::Health(args) = invocation {
        let privacy = config.map(|c| crate::ask::selected_privacy(&args.privacy, c));
        crate::health::error_json(args, privacy, None, error);
    }
    report(error)
}

fn dispatch(invocation: &Invocation, config: &Config) -> i32 {
    // Commands that never touch a decrypted key or the plaintext guard come first: set and
    // login are how keys move out of the settings file, logout is how stored keys are removed.
    match invocation {
        Invocation::Login { replace } => return cmd_login(config, *replace),
        Invocation::AuthSet {
            management,
            replace,
        } => {
            return cmd_auth_set(config, *management, *replace);
        }
        Invocation::Logout { management } => return cmd_logout(config, *management),
        _ => {}
    }
    if warn_plaintext_keys(config) {
        return setup_failure(
            invocation,
            Some(config),
            &Error::new(
                Exit::Config,
                "refusing to run while .env holds a plaintext key; keys are stored only encrypted",
            ),
        );
    }
    let public = || Http::new(config, HttpKeys::default());
    match invocation {
        Invocation::Login { .. } | Invocation::AuthSet { .. } | Invocation::Logout { .. } => {
            Exit::Ok.code()
        }
        Invocation::Status => cmd_status(config),
        Invocation::AccountBalance => cmd_account_balance(config),
        Invocation::AccountKeys => cmd_account_keys(config),
        Invocation::AccountCredits => cmd_account_credits(config),
        Invocation::AccountActivity { days } => cmd_account_activity(config, *days),
        Invocation::Spend {
            since,
            resolve: true,
        } => cmd_spend_resolve(config, since),
        Invocation::Spend {
            since,
            resolve: false,
        } => cmd_spend(config, since),
        Invocation::Find { name, refresh } => {
            finish(model_commands::find(config, &public(), name, *refresh))
        }
        Invocation::Health(args) => {
            let mut keys = HttpKeys::default();
            if args.probe {
                keys.inference = match load_inference_key(config) {
                    Ok(key) => key,
                    Err(error) => return setup_failure(invocation, Some(config), &error),
                };
            }
            let privacy = crate::ask::selected_privacy(&args.privacy, config);
            crate::health::run(config, &Http::new(config, keys), args, privacy)
                .unwrap_or_else(|error| report(&error))
        }
        Invocation::Show { name, filters } => {
            finish(model_commands::show(config, &public(), name, filters))
        }
        Invocation::Save { alias, model_id } => {
            finish(model_commands::save(config, &public(), alias, model_id))
        }
        Invocation::Remove { alias } => finish(model_commands::remove(config, alias)),
        Invocation::List => finish(model_commands::list(config)),
        Invocation::Pin { name, tags } => {
            finish(model_commands::pin(config, &public(), name, tags))
        }
        Invocation::Unpin { name } => finish(model_commands::unpin(config, &public(), name)),
        Invocation::GroupAdd { name, list } => {
            finish(group_commands::add(config, &public(), name, list))
        }
        Invocation::GroupRemove {
            name,
            list,
            list_given,
        } => finish(group_commands::remove(
            config,
            name,
            list_given.then_some(list.as_str()),
        )),
        Invocation::GroupList => finish(group_commands::list(config)),
        Invocation::Ask(args) => ask(args, config),
    }
}

/// A failure nobody planned for ends with one fixed line and exit 1. The line never holds the
/// failure's own text, which could carry provider or key material.
fn report_internal_errors() {
    std::panic::set_hook(Box::new(|_| {
        let _ = std::io::stderr().write_all(b"openrouter-cli: internal error\n");
        std::process::exit(EXIT_INTERNAL);
    }));
}

/// The arguments as text. One that is not UTF-8 is refused: read as text with its odd bytes
/// replaced, it could name a different file than the one the user meant.
fn text_arguments(args: Vec<OsString>) -> Result<Vec<String>> {
    args.into_iter()
        .enumerate()
        .map(|(index, arg)| {
            arg.into_string().map_err(|_| {
                let place = index + 1;
                Error::new(
                    Exit::Usage,
                    format!("argument {place} is not valid UTF-8 text"),
                )
            })
        })
        .collect()
}

/// A directory named by the environment, with exactly the bytes it was given.
fn environment_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Runs the command line `args` (without the program name) and returns the exit status.
#[must_use]
pub fn run(args: Vec<OsString>) -> i32 {
    report_internal_errors();
    // Before parsing, so help, version and usage errors written to a closed pipe end with an
    // exit code instead of a signal.
    if let Err(error) = signals::install() {
        return report(&error);
    }
    let args = match text_arguments(args) {
        Ok(args) => args,
        Err(error) => return report(&error),
    };
    let invocation = match parse_command_line(args) {
        Ok(CommandLine::Run(invocation)) => invocation,
        Ok(CommandLine::Print(text)) => {
            write_stdout(&text);
            return Exit::Ok.code();
        }
        Err(Refusal::Syntax(text)) => {
            write_stderr(&format!("{text}\nRun with --help for more information.\n"));
            return Exit::Usage.code();
        }
        Err(Refusal::Grammar(text)) => return report(&Error::new(Exit::Usage, text)),
    };

    // A crash must not leave a core dump holding a decrypted key, so a failure here stops the
    // command before any key is read.
    if nix::sys::prctl::set_dumpable(false).is_err() {
        return report(&Error::new(
            Exit::Config,
            "could not disable core dumps (prctl PR_SET_DUMPABLE); refusing to handle keys",
        ));
    }
    let config = load_config(
        default_home().as_deref(),
        &environment_path("HOME"),
        &environment_path("XDG_STATE_HOME"),
        &environment_path("XDG_CONFIG_HOME"),
    );
    match config {
        Ok(config) => dispatch(&invocation, &config),
        Err(error) => setup_failure(&invocation, None, &error),
    }
}

#[cfg(test)]
mod tests;
