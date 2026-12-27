//! Finding the model a name refers to: the cached catalog and name resolution, with the
//! messages every command reports the same way.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::auth::percent_encode;
use crate::config::Config;
use crate::error::{Exit, Result, fail};
use crate::http::{Auth, GetOptions, Http};
use crate::models::{
    AliasEntry, Catalog, ModelInfo, Resolution, format_candidates, load_aliases, load_catalog,
    resolve, split_model_choice,
};
use crate::term::{diagnostic, display_metadata, write_stderr};

const SECONDS_PER_HOUR: u64 = 3600;

/// The endpoint API takes exactly two path segments. A catalog id is remote data and cannot
/// supply URL delimiters or dot segments.
pub(crate) fn endpoint_path(model_id: &str) -> Result<String> {
    let valid = |value: &str| !matches!(value, "" | "." | "..") && !value.contains('/');
    let Some((author, slug)) = model_id
        .split_once('/')
        .filter(|(author, slug)| valid(author) && valid(slug))
    else {
        return fail(
            Exit::Api,
            "the model id does not contain valid author and slug segments",
        );
    };
    Ok(format!(
        "/models/{}/{}/endpoints",
        percent_encode(author),
        percent_encode(slug)
    ))
}

/// The catalog from the cache, refetched when it is older than the configured age. A cache
/// used because the refetch failed is announced, and so is a new catalog that was not cached.
pub fn catalog_for(config: &Config, http: &Http<'_>, refresh: bool) -> Result<Catalog> {
    let ttl = Duration::from_secs(u64::from(config.catalog_ttl_hours) * SECONDS_PER_HOUR);
    let fetch = |path: &str| http.get(path, GetOptions::with_auth(Auth::None));
    let catalog = load_catalog(&config.state_dir, ttl, &fetch, refresh)?;
    if catalog.stale {
        diagnostic(&format!(
            "openrouter-cli: catalog refresh failed; using cached catalog from {}",
            display_metadata(&catalog.fetched_at)
        ));
    }
    if let Some(reason) = &catalog.save_error {
        diagnostic(&format!(
            "openrouter-cli: warning: using the downloaded model list, but saving it failed: {}",
            display_metadata(reason)
        ));
    }
    Ok(catalog)
}

/// Resolves a name for display or saving; ambiguity and misses are reported with candidates.
pub fn resolve_with_aliases(
    aliases: &BTreeMap<String, AliasEntry>,
    catalog: &Catalog,
    name: &str,
) -> Result<ModelInfo> {
    match resolve(name, &catalog.models, aliases) {
        Resolution::Found(model) => Ok(*model),
        Resolution::Ambiguous(candidates) => {
            write_stderr(&format_candidates(&candidates));
            fail(
                Exit::Model,
                format!(
                    "\"{name}\" matches {} models; pass one exact id from the list above",
                    candidates.len()
                ),
            )
        }
        Resolution::None => fail(
            Exit::Model,
            format!("no model matches \"{name}\"; try `openrouter-cli find <words>`"),
        ),
    }
}

pub fn resolve_or_report(config: &Config, catalog: &Catalog, name: &str) -> Result<ModelInfo> {
    resolve_with_aliases(&load_aliases(&config.state_dir)?, catalog, name)
}

/// A -m value resolved to a catalog model, with the provider tag that followed its last
/// colon.
#[derive(Debug, Clone)]
pub struct Choice {
    pub model: ModelInfo,
    pub tag: Option<String>,
}

pub fn resolve_choice_with_aliases(
    aliases: &BTreeMap<String, AliasEntry>,
    catalog: &Catalog,
    value: &str,
) -> Result<Choice> {
    let split = split_model_choice(value, &catalog.models)?;
    let model = resolve_with_aliases(aliases, catalog, &split.model)?;
    Ok(Choice {
        model,
        tag: split.provider,
    })
}

pub fn resolve_choice(config: &Config, catalog: &Catalog, value: &str) -> Result<Choice> {
    resolve_choice_with_aliases(&load_aliases(&config.state_dir)?, catalog, value)
}
