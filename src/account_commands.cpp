#include "commands.hpp"

#include "account.hpp"
#include "common.hpp"
#include "config.hpp"
#include "costlog.hpp"
#include "credentials.hpp"
#include "display.hpp"
#include "http.hpp"

#include <algorithm>
#include <chrono>
#include <cstddef>
#include <expected>
#include <format>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace orcli {
namespace {

constexpr long http_unauthorized = 401;
constexpr long http_forbidden = 403;
constexpr long http_not_found = 404;
// Both paged lists stop here so a server that never returns an empty page cannot loop forever.
constexpr int max_pages = 50;
constexpr int members_page_size = 100;
constexpr std::size_t date_length = 10; // YYYY-MM-DD

constexpr std::string_view login_replace_hint = "openrouter-cli login --replace";
constexpr std::string_view management_replace_hint =
    "openrouter-cli auth set --management --replace";
// OpenRouter has answered 401 "User not found." once for a key that worked minutes later, so a
// single 401 is not proof that the key must be replaced.
constexpr std::string_view retry_then = "try again, and if it is rejected again, run";
constexpr std::string_view management_keys_url = "https://openrouter.ai/settings/management-keys";
constexpr std::string_view seen_by_organization = " (as seen by the Management key's organization)";
constexpr std::string_view not_available = "n/a";

Http inference_http(const Config& config, SecretString key) {
    return {config, HttpKeys{.inference = std::move(key), .management = SecretString{}}};
}

Http management_http(const Config& config, SecretString key) {
    return {config, HttpKeys{.inference = SecretString{}, .management = std::move(key)}};
}

GetOptions with_auth(Auth auth) {
    return GetOptions{.auth = auth, .retry_404_for = std::chrono::seconds{0}};
}

// GET for the account commands: the 2xx body, or Exit::api naming the endpoint, the status and
// OpenRouter's reason, with the fix for a refused key.
Result<std::string> fetch_body(const Http& http, std::string_view path, Auth auth) {
    const auto response = http.fetch(path, with_auth(auth));
    if (!response) {
        return std::unexpected(response.error());
    }
    if (http_success(response->status)) {
        return response->body;
    }
    const std::string_view endpoint = path.substr(0, path.find('?'));
    const std::optional<std::string> reason = provider_reason(response->body);
    const std::string status = reason.has_value()
                                   ? std::format("HTTP {}: {}", response->status, *reason)
                                   : std::format("HTTP {}", response->status);
    const bool management = auth == Auth::management;
    if (response->status == http_unauthorized) {
        return fail(Exit::api,
                    std::format("OpenRouter rejected the {} for GET {} ({}); {} `{}`{}",
                                management ? "stored Management key" : "API key", endpoint, status,
                                retry_then,
                                management ? management_replace_hint : login_replace_hint,
                                management ? "" : ", or correct OPENROUTER_API_KEY if you use it"));
    }
    // OpenRouter's docs disagree on whether Management keys can be workspace-scoped, so the
    // advice covers both causes instead of declaring the key wrong.
    if (response->status == http_forbidden && management) {
        return fail(Exit::api,
                    std::format("OpenRouter refused the stored Management key for GET {} ({}). If "
                                "it is not a Management key, or is a workspace key without this "
                                "permission, store an account Management key from {} with `{}`",
                                endpoint, status, management_keys_url, management_replace_hint));
    }
    return fail(Exit::api, std::format("GET {} failed ({})", endpoint, status));
}

// Every page of GET /keys. Nothing is returned unless the listing ended with an empty page, so
// a partial list is never printed as if it were complete.
Result<std::vector<KeyEntry>> fetch_all_keys(const Http& http) {
    std::vector<KeyEntry> keys;
    for (int page = 0; page < max_pages; ++page) {
        const std::string path =
            std::format("/keys?include_disabled=true&include_expired=true&offset={}", keys.size());
        const auto rows = fetch_body(http, path, Auth::management).and_then(parse_keys_page);
        if (!rows) {
            return std::unexpected(rows.error());
        }
        if (rows->empty()) {
            return keys;
        }
        keys.append_range(*rows);
    }
    return fail(Exit::api, std::format("GET /keys did not finish within {} pages; no keys printed",
                                       max_pages));
}

// ----- status ------------------------------------------------------------------------------

std::string text_or(const std::optional<std::string>& text, std::string_view fallback) {
    return text.has_value() ? display_metadata(*text) : std::string(fallback);
}

std::string usd_or(const std::optional<double>& amount, std::string_view fallback) {
    return amount.has_value() ? format_usd(*amount) : std::string(fallback);
}

void print_key_lines(const KeyStatus& status) {
    out_line("logged in: yes");
    out_line("key creator: {}", text_or(status.creator_user_id, not_available));
    if (status.organization_id.has_value()) {
        out_line("owner: organization {}", display_metadata(*status.organization_id));
    } else {
        out_line("owner: individual account");
    }
    out_line("workspace: {}", text_or(status.workspace_id, not_available));
    out_line("key label: {}", display_metadata(status.label));
    out_line("key expires: {}", text_or(status.expires_at, "never"));
    out_line("free tier: {}", status.is_free_tier ? "yes" : "no");
    out_line("usage today: {}", usd_or(status.usage_daily, not_available));
    out_line("usage this week: {}", usd_or(status.usage_weekly, not_available));
    out_line("usage this month: {}", usd_or(status.usage_monthly, not_available));
    out_line("usage total: {}", usd_or(status.usage, not_available));
    // No limit means nothing remains to count down, so all three lines say "none".
    const bool limited = status.limit.has_value();
    out_line("limit: {}", usd_or(status.limit, "none"));
    out_line("limit remaining: {}",
             limited ? usd_or(status.limit_remaining, not_available) : std::string("none"));
    out_line("limit reset: {}", text_or(status.limit_reset, "none"));
}

// An interrupted request ends `status` at once: no further lines, exit 8.
bool interrupted(const Error& error) {
    return error.code == Exit::interrupted;
}

// "HTTP 403" plus OpenRouter's own reason when the body carries one.
std::string status_reason(const HttpResponse& response) {
    const std::optional<std::string> reason = provider_reason(response.body);
    return std::format("HTTP {}{}", response.status, reason.has_value() ? ": " + *reason : "");
}

struct LoginOutcome {
    int code = 0;
    // Set only when GET /key answered; the members lookup needs its creator id.
    std::optional<KeyStatus> status;
};

LoginOutcome show_login(const Config& config) {
    LoginOutcome outcome;
    const auto from_environment = uses_environment_key(config);
    if (!from_environment) {
        outcome.code = report(from_environment.error());
        return outcome;
    }
    const auto present = key_stored(config.state_dir, KeyKind::inference);
    if (!present) {
        outcome.code = report(present.error());
        return outcome;
    }
    if (*from_environment) {
        out_line("API key: from {}", api_key_variable);
    } else if (!*present) {
        out_line("logged in: no (run `openrouter-cli login`, or set {})", api_key_variable);
        return outcome;
    }
    auto key = load_inference_key(config);
    if (!key) {
        outcome.code = report(key.error());
        return outcome;
    }
    const Http http = inference_http(config, std::move(*key));
    const auto response = http.fetch("/key", with_auth(Auth::inference));
    if (!response) {
        if (!interrupted(response.error())) {
            out_line("logged in: unknown (lookup failed: {})", response.error().message);
        }
        outcome.code = exit_code(response.error().code);
        return outcome;
    }
    if (response->status == http_unauthorized) {
        out_line("logged in: key rejected; {} {}, or correct {} if you use it", retry_then,
                 login_replace_hint, api_key_variable);
        outcome.code = exit_code(Exit::api);
        return outcome;
    }
    if (!http_success(response->status)) {
        out_line("logged in: unknown (lookup failed: {})", status_reason(*response));
        outcome.code = exit_code(Exit::api);
        return outcome;
    }
    auto status = parse_key_status(response->body);
    if (!status) {
        out_line("logged in: unknown (lookup failed: {})", status.error().message);
        outcome.code = exit_code(Exit::api);
        return outcome;
    }
    print_key_lines(*status);
    outcome.status = std::move(*status);
    return outcome;
}

std::string full_name(const MemberEntry& member) {
    const std::string first = member.first_name.value_or(std::string{});
    const std::string last = member.last_name.value_or(std::string{});
    if (first.empty() || last.empty()) {
        const std::string name = first + last;
        return name.empty() ? std::string(not_available) : name;
    }
    return std::format("{} {}", first, last);
}

void print_member(const MemberEntry& member) {
    out_line("email: {}{}", display_metadata(member.email), seen_by_organization);
    out_line("name: {}{}", display_metadata(full_name(member)), seen_by_organization);
    out_line("role: {}{}", display_metadata(member.role), seen_by_organization);
}

// The page's members, or why the search cannot continue (another non-2xx status or a body that
// does not parse).
Result<std::vector<MemberEntry>> members_from(const HttpResponse& response) {
    if (!http_success(response.status)) {
        const std::optional<std::string> reason = provider_reason(response.body);
        return fail(Exit::api, reason.has_value()
                                   ? std::format("HTTP {}: {}", response.status, *reason)
                                   : std::format("HTTP {}", response.status));
    }
    return parse_members_page(response.body);
}

int print_management_rejected() {
    out_line("management key: stored but rejected; {} {}", retry_then, management_replace_hint);
    return exit_code(Exit::api);
}

int print_email_lookup_failed(std::string_view reason) {
    out_line("email: lookup failed ({})", reason);
    return exit_code(Exit::api);
}

// Pages GET /organization/members for the key's creator. Only an explicit "no access" (403,
// 404) or a complete listing without a match is "not available"; anything that stopped the
// search early is "lookup failed", never reported as no match.
int show_creator(const Http& http, const std::string& creator_id) {
    std::size_t offset = 0;
    for (int page = 0; page < max_pages; ++page) {
        const auto response = http.fetch(
            std::format("/organization/members?limit={}&offset={}", members_page_size, offset),
            with_auth(Auth::management));
        if (!response) {
            if (interrupted(response.error())) {
                return exit_code(Exit::interrupted);
            }
            return std::max(print_email_lookup_failed(response.error().message),
                            exit_code(response.error().code));
        }
        if (response->status == http_unauthorized) {
            return print_management_rejected();
        }
        if (response->status == http_forbidden || response->status == http_not_found) {
            out_line("email: not available");
            return exit_code(Exit::ok);
        }
        const auto members = members_from(*response);
        if (!members) {
            return print_email_lookup_failed(members.error().message);
        }
        if (members->empty()) {
            out_line("email: not available");
            return exit_code(Exit::ok);
        }
        const auto match = std::ranges::find(*members, creator_id, &MemberEntry::id);
        if (match != members->end()) {
            print_member(*match);
            return exit_code(Exit::ok);
        }
        offset += members->size();
    }
    return print_email_lookup_failed(
        std::format("no match in the first {} pages of GET /organization/members", max_pages));
}

int show_management(const Config& config, const std::optional<KeyStatus>& login) {
    const auto present = key_stored(config.state_dir, KeyKind::management);
    if (!present) {
        return report(present.error());
    }
    if (!*present) {
        out_line("management key: not stored (add one with openrouter-cli auth set "
                 "--management to see credits, email and name)");
        return exit_code(Exit::ok);
    }
    auto key = load_stored_key(config, KeyKind::management);
    if (!key) {
        return report(key.error());
    }
    const Http http = management_http(config, std::move(*key));
    const auto response = http.fetch("/credits", with_auth(Auth::management));
    if (!response) {
        if (!interrupted(response.error())) {
            out_line("management key: stored (credits lookup failed: {})",
                     response.error().message);
        }
        return exit_code(response.error().code);
    }
    if (response->status == http_unauthorized) {
        return print_management_rejected();
    }
    if (!http_success(response->status)) {
        out_line("management key: stored (credits lookup failed: {})", status_reason(*response));
        return exit_code(Exit::api);
    }
    const auto credits = parse_credits(response->body);
    if (!credits) {
        out_line("management key: stored (credits lookup failed: {})", credits.error().message);
        return exit_code(Exit::api);
    }
    out_line("management key: stored");
    out_line("credits remaining (Management key's account): {}",
             format_usd(remaining_credit(*credits)));
    if (!login.has_value()) {
        return exit_code(Exit::ok);
    }
    if (!login->creator_user_id.has_value()) {
        out_line("email: not available (the key has no creator id)");
        return exit_code(Exit::ok);
    }
    return show_creator(http, *login->creator_user_id);
}

} // namespace

int cmd_status(const Config& config) {
    if (!uses_environment_key(config).value_or(false)) {
        out_line("credentials: systemd-creds --user on {}", host_name());
    }
    const LoginOutcome login = show_login(config);
    if (login.code == exit_code(Exit::interrupted) || interrupt_requested()) {
        return exit_code(Exit::interrupted);
    }
    const int management = show_management(config, login.status);
    // Exit codes are ordered by severity (config 7 over api 5 over ok 0), so the highest wins.
    return std::max(login.code, management);
}

int cmd_account_balance(const Config& config) {
    auto key = load_inference_key(config);
    if (!key) {
        return report(key.error());
    }
    const Http http = inference_http(config, std::move(*key));
    const auto status = fetch_body(http, "/key", Auth::inference).and_then(parse_key_status);
    if (!status) {
        return report(status.error());
    }
    out("{}", format_key_status(*status));
    return exit_code(Exit::ok);
}

int cmd_account_keys(const Config& config) {
    auto key = load_stored_key(config, KeyKind::management);
    if (!key) {
        return report(key.error());
    }
    const Http http = management_http(config, std::move(*key));
    const auto keys = fetch_all_keys(http);
    if (!keys) {
        return report(keys.error());
    }
    out("{}", format_keys(*keys));
    return exit_code(Exit::ok);
}

int cmd_account_credits(const Config& config) {
    auto key = load_stored_key(config, KeyKind::management);
    if (!key) {
        return report(key.error());
    }
    const Http http = management_http(config, std::move(*key));
    const auto credits = fetch_body(http, "/credits", Auth::management).and_then(parse_credits);
    if (!credits) {
        return report(credits.error());
    }
    out("{}", format_credits(*credits));
    return exit_code(Exit::ok);
}

int cmd_account_activity(const Config& config, int days) {
    auto key = load_stored_key(config, KeyKind::management);
    if (!key) {
        return report(key.error());
    }
    const Http http = management_http(config, std::move(*key));
    const auto rows = fetch_body(http, "/activity", Auth::management).and_then(parse_activity);
    if (!rows) {
        return report(rows.error());
    }
    const std::string today = utc_now_iso().substr(0, date_length);
    out("{}", format_activity(*rows, days, today));
    return exit_code(Exit::ok);
}

} // namespace orcli
