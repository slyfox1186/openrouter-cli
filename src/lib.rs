//! openrouter-cli: asks one OpenRouter model, or a saved group of models, a question, streams
//! the answer and records what each call cost.

pub mod account;
pub mod account_commands;
pub mod app;
pub mod args;
pub mod ask;
pub mod auth;
pub mod auth_commands;
pub mod cli;
pub mod commands;
pub mod config;
pub mod context;
pub mod costlog;
pub mod credentials;
pub mod error;
pub mod fsutil;
pub mod group;
pub mod group_commands;
mod health;
pub mod help;
pub mod http;
pub mod lookup;
pub mod model_commands;
pub mod models;
mod probe;
pub mod progress;
pub mod proxy;
pub mod registry;
pub mod request;
pub mod secret;
pub mod session;
pub mod signals;
pub mod spend;
pub mod sse;
pub mod term;
pub mod time;
pub mod types;
