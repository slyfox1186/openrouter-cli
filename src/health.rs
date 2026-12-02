//! Public endpoint measurements and the routing restrictions a single question can use.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::account::format_usd;
use crate::cli::HealthArgs;
use crate::config::Config;
use crate::error::{Exit, Result, fail};
use crate::http::{Http, http_success};
use crate::lookup::{catalog_for, endpoint_path, resolve_choice};
use crate::models::{
    Endpoint, ModelInfo, Percentiles, check_provider_tag, mark_endpoints_by_zdr, read_endpoints,
    render_table,
};
use crate::term::{diagnostic, display_metadata, out, out_line};
use crate::time::utc_now_iso;
use crate::types::Privacy;

const METADATA_BUDGET: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Health {
    Healthy,
    Degraded,
    Unhealthy,
    Unknown,
}

impl Health {
    fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
            Self::Unknown => "unknown",
        }
    }
}

fn assessment(endpoint: &Endpoint) -> (Health, &'static str) {
    match (endpoint.uptime_last_5m, endpoint.status) {
        (Some(uptime), _) if uptime < 80.0 => (Health::Unhealthy, "low_5m_uptime"),
        (Some(uptime), _) if uptime < 98.0 => (Health::Degraded, "reduced_5m_uptime"),
        (_, Some(status)) if status != 0 => (Health::Degraded, "abnormal_status"),
        (Some(_), Some(0)) => (Health::Healthy, "normal_status_and_high_5m_uptime"),
        _ => (Health::Unknown, "insufficient_recent_metrics"),
    }
}

fn classify(endpoint: &Endpoint) -> Health {
    assessment(endpoint).0
}

fn get(http: &Http<'_>, path: &str, deadline: Instant) -> Result<Vec<u8>> {
    let response = http.health_get(path, deadline)?;
    if !http_success(response.status) {
        return fail(Exit::Api, format!("GET {path}: HTTP {}", response.status));
    }
    Ok(response.body)
}

fn endpoints(http: &Http<'_>, model: &ModelInfo, deadline: Instant) -> Result<Vec<Endpoint>> {
    let bytes = get(http, &endpoint_path(&model.id)?, deadline)?;
    read_endpoints(&bytes, Some(&model.id))
}

fn load_zdr(
    http: &Http<'_>,
    rows: &mut [Endpoint],
    model: &ModelInfo,
    deadline: Instant,
) -> Result<()> {
    mark_endpoints_by_zdr(rows, &get(http, "/endpoints/zdr", deadline)?, &model.id)
}

fn matches(selector: &str, tag: &str) -> bool {
    same_tag(selector, tag)
        || tag
            .strip_prefix(selector)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn same_tag(a: &str, b: &str) -> bool {
    a == b
        || a.strip_suffix("/fast")
            .is_some_and(|base| b.strip_suffix("/priority") == Some(base))
        || b.strip_suffix("/fast")
            .is_some_and(|base| a.strip_suffix("/priority") == Some(base))
}

fn selected(providers: &[String], tag: &str) -> bool {
    providers.is_empty() || providers.iter().any(|selector| matches(selector, tag))
}

/// Workspace defaults are private. Evaluate standard routing here and let the original
/// provider restrictions continue to enforce the account policy on the eventual question.
fn in_standard_pool(endpoint: &Endpoint, providers: &[String], model: &ModelInfo) -> bool {
    if providers.iter().any(|tag| same_tag(tag, &endpoint.tag)) {
        return true;
    }
    let suffix = endpoint.tag.rsplit_once('/').map(|(_, tier)| tier);
    let tier = endpoint.service_tier.as_deref().or(suffix);
    match tier {
        Some("flex") => model.id.ends_with(":floor"),
        Some("ultrafast") => false,
        Some("priority" | "fast" | "turbo" | "highspeed" | "prime") => {
            model.open_weights != Some(false) || model.id.ends_with(":nitro")
        }
        _ => true,
    }
}

fn endpoint_json(endpoint: &Endpoint) -> Value {
    let (state, reason) = assessment(endpoint);
    json!({
        "tag":endpoint.tag, "provider_name":endpoint.provider_name, "status":endpoint.status,
        "state":state.as_str(), "reason":reason, "evidence":"public_endpoint_metadata", "zdr":endpoint.zdr,
        "safety_retention":endpoint.zdr.filter(|&compatible| compatible).map(|_| endpoint.safety_retention),
        "uptime_last_5m":endpoint.uptime_last_5m, "uptime_last_30m":endpoint.uptime_last_30m,
        "uptime_last_1d":endpoint.uptime_last_1d, "latency_last_30m":endpoint.latency_last_30m,
        "throughput_last_30m":endpoint.throughput_last_30m,
    })
}

fn cell<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "N/A".into(), |v| v.to_string())
}

fn percentiles_cell(p: Percentiles) -> String {
    [p.p50, p.p75, p.p90, p.p99].map(cell).join("/")
}

fn table(rows: &[Endpoint]) -> String {
    let mut lines = vec![
        [
            "TAG",
            "PROVIDER",
            "HEALTH",
            "STATUS",
            "ZDR",
            "UP 5M%",
            "UP 30M%",
            "UP 1D%",
            "LATENCY 30M (S)",
            "THROUGHPUT 30M (TOK/S)",
        ]
        .map(str::to_owned),
    ];
    for e in rows {
        lines.push([
            e.tag.clone(),
            e.provider_name.clone(),
            classify(e).as_str().into(),
            cell(e.status),
            cell(e.zdr),
            cell(e.uptime_last_5m),
            cell(e.uptime_last_30m),
            cell(e.uptime_last_1d),
            percentiles_cell(e.latency_last_30m),
            percentiles_cell(e.throughput_last_30m),
        ]);
    }
    render_table(&lines) + "Latency and throughput columns show p50/p75/p90/p99.\n"
}

fn probe_summary(result: &Value) -> String {
    let field = |key: &str| display_metadata(result[key].as_str().unwrap_or("unknown"));
    let cost = result["cost"]
        .as_f64()
        .map_or_else(|| "unknown".into(), format_usd);
    format!(
        "Probe {} ({}) in {} ms. Attribution {}. Cost {}. Call {}.",
        field("state"),
        field("reason"),
        cell(result["duration_ms"].as_u64()),
        field("attribution"),
        cost,
        field("call_id")
    )
}

pub fn run(config: &Config, http: &Http<'_>, args: &HealthArgs, privacy: Privacy) -> Result<i32> {
    let choice = catalog_for(config, http, false)
        .and_then(|catalog| resolve_choice(config, &catalog, &args.name));
    let model_id = choice.as_ref().ok().map(|choice| choice.model.id.clone());
    let result = choice.and_then(|choice| run_for(config, http, args, privacy, choice));
    if let Err(error) = &result {
        error_json(args, Some(privacy), model_id.as_deref(), error);
    }
    result
}

pub(crate) fn error_json(
    args: &HealthArgs,
    privacy: Option<Privacy>,
    model_id: Option<&str>,
    error: &crate::error::Error,
) {
    if args.json {
        let reason = match error.code {
            Exit::Api => "metadata_or_route_unavailable",
            Exit::Usage => "invalid_target",
            Exit::Model => "model_lookup_failed",
            Exit::Config => "configuration_error",
            Exit::Interrupted => "interrupted",
            Exit::Persist => "accounting_persistence_failed",
            _ => "health_check_failed",
        };
        out_line(
            &json!({"schema_version":1, "model":model_id, "timestamp":utc_now_iso(),
                "privacy":privacy.map(Privacy::as_str), "mode":if args.probe { "probe" } else { "passive" },
                "endpoints":[], "result":{"state":"error","reason":reason}
            })
            .to_string(),
        );
    }
}

fn run_for(
    config: &Config,
    http: &Http<'_>,
    args: &HealthArgs,
    privacy: Privacy,
    choice: crate::lookup::Choice,
) -> Result<i32> {
    if choice.tag.is_some() && !args.tags.is_empty() {
        return fail(Exit::Usage, "MODEL:TAG and -p cannot be combined");
    }
    let tags = choice
        .tag
        .as_ref()
        .map_or(args.tags.as_slice(), std::slice::from_ref);
    for tag in tags {
        check_provider_tag(tag)?;
    }
    if args.probe && tags.len() != 1 {
        return fail(
            Exit::Usage,
            "--probe requires exactly one full provider tag",
        );
    }
    let model = choice.model;
    let deadline = Instant::now() + METADATA_BUDGET;
    let mut rows = endpoints(http, &model, deadline)?;
    rows.retain(|endpoint| selected(tags, &endpoint.tag));
    if rows.is_empty() && !tags.is_empty() {
        return fail(Exit::Api, "no endpoints match the requested provider tags");
    }
    if args.probe && (rows.len() != 1 || rows[0].tag != tags[0]) {
        return fail(
            Exit::Usage,
            "--probe requires one unambiguous full tag from the model endpoints list",
        );
    }
    if let Err(error) = load_zdr(http, &mut rows, &model, deadline) {
        if error.code != Exit::Api || (args.probe && privacy == Privacy::Zdr) {
            return Err(error);
        }
        diagnostic(&format!(
            "openrouter-cli: ZDR metadata unavailable: {error}"
        ));
    }
    rows.sort_by(|a, b| {
        a.tag.cmp(&b.tag).then_with(|| {
            endpoint_json(a)
                .to_string()
                .cmp(&endpoint_json(b).to_string())
        })
    });
    let timestamp = utc_now_iso();
    let (result, code) = if args.probe {
        if privacy == Privacy::Zdr && rows[0].zdr != Some(true) {
            return fail(Exit::Api, "the selected endpoint is not listed for ZDR");
        }
        diagnostic(
            "openrouter-cli: sending one paid provider probe; a timeout can still incur a charge",
        );
        crate::probe::probe(config, http, &model, &rows[0], privacy, args.timeout)?
    } else {
        (
            json!({"state":"listed", "evidence":"public_endpoint_metadata", "reason":"public_metrics_only"}),
            Exit::Ok.code(),
        )
    };
    if args.json {
        out_line(&json!({
            "schema_version":1, "model":model.id, "timestamp":timestamp, "privacy":privacy.as_str(),
            "mode":if args.probe { "probe" } else { "passive" },
            "endpoints":rows.iter().map(endpoint_json).collect::<Vec<_>>(), "result":result,
        }).to_string());
    } else {
        out_line(&format!(
            "{}  public metadata fetched {}  privacy {}",
            display_metadata(&model.id),
            timestamp,
            privacy.as_str()
        ));
        out(&table(&rows));
        out_line("Metrics describe recent traffic. Account settings may further restrict routing.");
        if args.probe {
            out_line(&probe_summary(&result));
        }
    }
    Ok(code)
}

fn check_candidates(rows: &[Endpoint]) -> Result<()> {
    if rows.is_empty() {
        return fail(Exit::Api, "preflight found no eligible provider endpoints");
    }
    if rows.iter().all(|e| classify(e) == Health::Unhealthy) {
        return fail(
            Exit::Api,
            "preflight found every eligible endpoint unhealthy",
        );
    }
    Ok(())
}

fn unavailable(error: crate::error::Error, strict: bool) -> Result<()> {
    if strict || error.code != Exit::Api {
        return Err(error);
    }
    diagnostic(&format!(
        "openrouter-cli: preflight metadata unavailable: {error}; keeping the requested routing"
    ));
    Ok(())
}

pub fn preflight(
    http: &Http<'_>,
    model: &ModelInfo,
    providers: &[String],
    privacy: Privacy,
    strict: bool,
    body: &mut Value,
) -> Result<()> {
    let deadline = Instant::now() + METADATA_BUDGET;
    let mut rows = match endpoints(http, model, deadline) {
        Ok(rows) => rows,
        Err(error) => return unavailable(error, strict),
    };
    rows.retain(|e| selected(providers, &e.tag));
    let mut excluded_tiers = Vec::new();
    rows.retain(|e| {
        let eligible = in_standard_pool(e, providers, model);
        if !eligible && strict && classify(e) != Health::Healthy {
            excluded_tiers.push(e.tag.clone());
        }
        eligible
    });
    check_candidates(&rows)?;
    if privacy == Privacy::Zdr {
        if let Err(error) = load_zdr(http, &mut rows, model, deadline) {
            return unavailable(error, strict);
        }
        rows.retain(|e| e.zdr == Some(true));
        check_candidates(&rows)?;
    }
    restrict(&rows, providers, strict, &mut body["provider"])?;
    if let Some(only) = body["provider"]["only"].as_array() {
        // A workspace can opt into a tier absent from the default pool. A retained parent
        // selector must still exclude any such tier with insufficient health evidence.
        excluded_tiers.retain(|tier| {
            only.iter()
                .filter_map(Value::as_str)
                .any(|p| matches(p, tier))
        });
    }
    if !excluded_tiers.is_empty() {
        excluded_tiers.sort();
        excluded_tiers.dedup();
        diagnostic(&format!(
            "openrouter-cli: preflight excludes {}",
            excluded_tiers.join(", ")
        ));
        body["provider"]["ignore"] = json!(excluded_tiers);
    }
    Ok(())
}

fn restrict(
    rows: &[Endpoint],
    providers: &[String],
    strict: bool,
    provider: &mut Value,
) -> Result<()> {
    let mut ignore = BTreeSet::new();
    if strict {
        let mut only = BTreeSet::new();
        for selector in providers {
            let mut covered = rows.iter().filter(|e| matches(selector, &e.tag)).peekable();
            if covered.peek().is_some() && covered.all(|e| classify(e) == Health::Healthy) {
                only.insert(selector);
            }
        }
        for e in rows.iter().filter(|e| classify(e) == Health::Healthy) {
            if only.iter().any(|selector| matches(selector, &e.tag)) {
                continue;
            }
            // Pinning a regional or tier variant can enable a route outside standard routing.
            // Only a previously selected full tag, a base tag or a known non-premium suffix
            // may be narrowed to an exact tag.
            let safe = !e.tag.contains('/')
                || providers.contains(&e.tag)
                || e.tag.split('/').skip(1).all(|part| {
                    matches!(
                        part,
                        "fp8" | "fp4" | "mxfp4" | "fp16" | "bf16" | "int8" | "int4" | "global"
                    )
                });
            if !safe
                || rows.iter().any(|sibling| {
                    matches(&e.tag, &sibling.tag) && classify(sibling) != Health::Healthy
                })
            {
                continue;
            }
            only.insert(&e.tag);
        }
        if only.is_empty() {
            return fail(
                Exit::Api,
                "preflight found no healthy endpoint it can select within the requested routing",
            );
        }
        diagnostic(&format!(
            "openrouter-cli: preflight allows {}",
            only.iter()
                .map(|tag| tag.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        provider["only"] = json!(only);
    } else {
        for e in rows.iter().filter(|e| classify(e) == Health::Unhealthy) {
            if rows.iter().any(|sibling| {
                matches(&e.tag, &sibling.tag) && classify(sibling) != Health::Unhealthy
            }) {
                diagnostic(&format!(
                    "openrouter-cli: cannot exclude {} without excluding a sibling or duplicate endpoint",
                    e.tag
                ));
            } else {
                ignore.insert(e.tag.as_str());
            }
        }
    }
    if !ignore.is_empty() {
        diagnostic(&format!(
            "openrouter-cli: preflight excludes {}",
            ignore.iter().copied().collect::<Vec<_>>().join(", ")
        ));
        provider["ignore"] = json!(ignore);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
