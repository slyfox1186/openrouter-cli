//! End-to-end cases: each runs the finished binary in a private sandbox against a loopback
//! mock of the OpenRouter API, with a stand-in credential tool and no real key or network.

mod harness;
mod mock;

mod account;
mod commands;
mod edges;
mod groups;
mod health;
mod keys;
mod providers;
mod proxy;
mod questions;
mod saving;
