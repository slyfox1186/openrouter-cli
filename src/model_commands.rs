//! `find`, `show`, `save`, `remove`, `list`, `pin` and `unpin`: the catalog and what is saved
//! about its models.

use crate::cli::ShowFilters;
use crate::config::Config;
use crate::error::{Exit, Result, fail};
use crate::http::{Auth, GetOptions, Http};
use crate::lookup::{catalog_for, resolve_or_report};
use crate::models::{
    Resolution, check_provider_tag, filter_endpoints_by_zdr, format_candidates, format_endpoints,
    format_model, load_aliases, normalize_alias, parse_endpoints, remove_alias, resolve,
    save_alias, search,
};
use crate::registry::{load_groups, load_providers, remove_provider, save_provider};
use crate::term::{display_metadata, out};

fn tag_phrase(tags: &[String]) -> String {
    let noun = if tags.len() == 1 {
        "provider"
    } else {
        "providers"
    };
    format!("{noun} {}", display_metadata(&tags.join(", ")))
}

pub fn find(config: &Config, http: &Http<'_>, name: &str, refresh: bool) -> Result<()> {
    let catalog = catalog_for(config, http, refresh)?;
    let matches = search(name, &catalog.models);
    if matches.is_empty() {
        return fail(Exit::Model, format!("no model matches \"{name}\""));
    }
    out(&format_candidates(&matches));
    Ok(())
}

pub fn show(config: &Config, http: &Http<'_>, name: &str, filters: &ShowFilters) -> Result<()> {
    let catalog = catalog_for(config, http, false)?;
    let model = resolve_or_report(config, &catalog, name)?;
    let saved = load_providers(&config.state_dir)?;
    let pinned = saved
        .get(&model.id)
        .map_or(&[][..], |entry| entry.tags.as_slice());
    out(&format_model(
        &model,
        &catalog.fetched_at,
        config.max_output_tokens,
        pinned,
    ));
    let public = GetOptions::with_auth(Auth::None);
    let mut endpoints =
        parse_endpoints(&http.get(&format!("/models/{}/endpoints", model.id), public)?)?;
    if !filters.zdr.is_empty() {
        let compatible = filters.zdr == "on";
        let listed = http.get("/endpoints/zdr", public)?;
        filter_endpoints_by_zdr(&mut endpoints, &listed, &model.id, compatible)?;
        out(&format!(
            "\nZDR compatible: {}\n",
            if compatible { "Yes" } else { "No" }
        ));
    }
    if !filters.quantization.is_empty() {
        endpoints.retain(|endpoint| endpoint.quantization == filters.quantization);
    }
    let filtered = !filters.zdr.is_empty() || !filters.quantization.is_empty();
    if endpoints.is_empty() && filtered {
        let part = |flag: &str, value: &str| {
            if value.is_empty() {
                String::new()
            } else {
                format!(" {flag} {value}")
            }
        };
        out(&format!(
            "No provider endpoints match{}{}.\n",
            part("--zdr", &filters.zdr),
            part("--quant", &filters.quantization)
        ));
        return Ok(());
    }
    out(&format!("\n{}", format_endpoints(&endpoints)));
    Ok(())
}

pub fn save(config: &Config, http: &Http<'_>, alias: &str, model_id: &str) -> Result<()> {
    let catalog = catalog_for(config, http, false)?;
    // A ~...-latest id whose target left the catalog is listed but cannot answer a question.
    let usable = catalog.models.iter().any(|model| model.id == model_id)
        && matches!(
            resolve(model_id, &catalog.models, &Default::default()),
            Resolution::Found(_)
        );
    if !usable {
        return fail(
            Exit::Model,
            format!("\"{model_id}\" is not a model id in the catalog; use `openrouter-cli find`"),
        );
    }
    let name = normalize_alias(alias);
    if name.is_empty() {
        return fail(Exit::Usage, "the alias has no letters or digits");
    }
    let replaced = save_alias(&config.state_dir, &name, model_id)?;
    let mut text = format!(
        "saved alias {} -> {}\n",
        display_metadata(&name),
        display_metadata(model_id)
    );
    for old_alias in &replaced {
        text.push_str(&format!(
            "removed alias {} (a model keeps one alias)\n",
            display_metadata(old_alias)
        ));
    }
    out(&text);
    Ok(())
}

pub fn remove(config: &Config, alias: &str) -> Result<()> {
    let name = normalize_alias(alias);
    if name.is_empty() {
        return fail(Exit::Usage, "the alias has no letters or digits");
    }
    let Some(entry) = remove_alias(&config.state_dir, &name)? else {
        return fail(
            Exit::Model,
            format!("no saved alias is named \"{name}\"; see `openrouter-cli list`"),
        );
    };
    out(&format!(
        "removed alias {} (was {})\n",
        display_metadata(&name),
        display_metadata(&entry.model_id)
    ));
    Ok(())
}

pub fn list(config: &Config) -> Result<()> {
    let aliases = load_aliases(&config.state_dir)?;
    let providers = load_providers(&config.state_dir)?;
    let groups = load_groups(&config.state_dir)?;
    let mut text = String::new();
    if aliases.is_empty() && providers.is_empty() {
        text.push_str("no saved aliases or providers yet\n");
    }
    for (alias, entry) in &aliases {
        text.push_str(&format!(
            "{} -> {} (saved {})\n",
            display_metadata(alias),
            display_metadata(&entry.model_id),
            display_metadata(&entry.saved)
        ));
    }
    if !providers.is_empty() {
        text.push_str(if aliases.is_empty() {
            "Saved providers:\n"
        } else {
            "\nSaved providers:\n"
        });
        for (model_id, entry) in &providers {
            text.push_str(&format!(
                "{}: {} (saved {})\n",
                display_metadata(model_id),
                display_metadata(&entry.tags.join(", ")),
                display_metadata(&entry.saved)
            ));
        }
    }
    if !groups.is_empty() {
        text.push_str("\nGroups: see openrouter-cli group list\n");
    }
    out(&text);
    Ok(())
}

/// pin MODEL TAG...: saved for every later question to that model, replacing earlier tags.
pub fn pin(config: &Config, http: &Http<'_>, name: &str, tags: &[String]) -> Result<()> {
    let mut unique: Vec<String> = Vec::new();
    for tag in tags {
        check_provider_tag(tag)?;
        if !unique.contains(tag) {
            unique.push(tag.clone());
        }
    }
    let catalog = catalog_for(config, http, false)?;
    let model = resolve_or_report(config, &catalog, name)?;
    let replaced = save_provider(&config.state_dir, &model.id, &unique)?;
    let mut text = format!(
        "saved {} for {}\n",
        tag_phrase(&unique),
        display_metadata(&model.id)
    );
    if !replaced.is_empty() {
        text.push_str(&format!(
            "replaced {}\n",
            display_metadata(&replaced.join(", "))
        ));
    }
    out(&text);
    Ok(())
}

/// unpin MODEL: an exact saved id is cleared without the catalog, so a retired model can be;
/// anything else resolves the way pin does, so pin X and unpin X reach the same model.
pub fn unpin(config: &Config, http: &Http<'_>, name: &str) -> Result<()> {
    let saved = load_providers(&config.state_dir)?;
    let model_id = if saved.contains_key(name) {
        name.to_owned()
    } else {
        let catalog = catalog_for(config, http, false)?;
        resolve_or_report(config, &catalog, name)?.id
    };
    let Some(removed) = remove_provider(&config.state_dir, &model_id)? else {
        return fail(
            Exit::Model,
            format!(
                "no saved provider for {}; see `openrouter-cli list`",
                display_metadata(name)
            ),
        );
    };
    out(&format!(
        "removed saved {} for {}\n",
        tag_phrase(&removed.tags),
        display_metadata(&model_id)
    ));
    Ok(())
}
