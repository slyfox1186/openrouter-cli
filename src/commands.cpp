#include "commands.hpp"

#include "common.hpp"
#include "config.hpp"
#include "credentials.hpp"
#include "terminal.hpp"

#include <array>
#include <cstddef>
#include <cstdio>
#include <expected>
#include <format>
#include <string>
#include <string_view>

#include <unistd.h>

namespace orcli {

namespace {

constexpr std::size_t host_name_bytes = 256;
constexpr long http_ok_min = 200;
constexpr long http_ok_max = 299;

bool write_all(std::FILE* stream, std::string_view text) noexcept {
    return (text.empty() || std::fwrite(text.data(), 1, text.size(), stream) == text.size()) &&
           std::fflush(stream) == 0;
}

} // namespace

int exit_code(Exit exit) {
    return static_cast<int>(exit);
}

bool write_stdout(std::string_view text) noexcept {
    return write_all(stdout, text);
}

bool write_stderr(std::string_view text) noexcept {
    return write_all(stderr, text);
}

int report(const Error& error) {
    diagnostic("openrouter-cli: {}", error.message);
    return exit_code(error.code);
}

std::string host_name() {
    std::array<char, host_name_bytes> buffer{};
    if (::gethostname(buffer.data(), buffer.size() - 1) != 0) {
        return "this PC";
    }
    const std::string name(buffer.data());
    return name.empty() ? std::string("this PC") : name;
}

Result<SecretString> load_stored_key(const Config& config, KeyKind kind) {
    return find_creds_tool().and_then(
        [&](const CredsTool& tool) { return load_key(tool, config.state_dir, kind); });
}

Result<bool> uses_environment_key(const Config& config) {
    return key_stored(config.state_dir, KeyKind::inference).transform([](bool stored) {
        return !stored && !environment(api_key_variable).empty();
    });
}

Result<SecretString> load_inference_key(const Config& config) {
    const auto from_environment = uses_environment_key(config);
    if (!from_environment) {
        return std::unexpected(from_environment.error());
    }
    if (!*from_environment) {
        return load_stored_key(config, KeyKind::inference);
    }
    const std::string_view key = environment(api_key_variable);
    if (!looks_like_openrouter_key(key) || !valid_key_text(key)) {
        return fail(Exit::config, std::format("{} is not an OpenRouter key; it must start with "
                                              "sk-or- and contain no spaces or control characters",
                                              api_key_variable));
    }
    return SecretString(std::string(key));
}

bool warn_plaintext_keys(const Config& config) {
    for (const auto& found : config.plaintext_keys) {
        const bool management = found.name == "OPENROUTER_MANAGEMENT_KEY";
        diagnostic("openrouter-cli: {} line {} still holds {} in plain text; store it with "
                   "`openrouter-cli auth set{}` and then delete that line",
                   config.env_file.string(), found.line, found.name,
                   management ? " --management" : "");
    }
    return !config.plaintext_keys.empty();
}

bool http_success(long status) {
    return status >= http_ok_min && status <= http_ok_max;
}

} // namespace orcli
