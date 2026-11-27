#ifndef ORCLI_SSE_HPP
#define ORCLI_SSE_HPP

#include "common.hpp"

#include <cstddef>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace orcli {

inline constexpr std::size_t default_max_event_bytes = std::size_t{16} << 20U;

// Server-sent events decoder. Accepts bytes split anywhere (inside UTF-8 sequences, line
// endings or field names), LF or CRLF line endings, multi-line `data` fields and `:` comment
// lines.
class SseParser {
public:
    explicit SseParser(std::size_t max_event_bytes = default_max_event_bytes);

    // Appends the joined `data` payload of every event this call completes. Exit::api when one
    // event grows past max_event_bytes or a line holds a NUL; events completed earlier in the
    // same call are still appended.
    Result<void> feed(std::string_view bytes, std::vector<std::string>& events);

private:
    std::size_t max_event_bytes_;
    std::string line_;
    std::string data_;
    bool has_data_ = false;
    bool pending_cr_ = false;
};

struct StreamOutcome {
    std::string text;
    std::optional<std::string> finish_reason;
    std::optional<std::string> native_finish_reason;
    std::optional<std::string> generation_id;
    std::optional<std::string> served_model;
    std::optional<std::string> provider;
    std::optional<std::string> error_code;
    std::optional<std::string> error_type;
    std::optional<std::string>
        error_message; // OpenRouter's message, or a fallback when it had none
    Usage usage;
    bool done = false;
};

// Non-empty text, finish_reason "stop", [DONE] received and no error.
[[nodiscard]] bool stream_complete(const StreamOutcome& outcome);

// Interprets OpenRouter Chat Completions stream payloads.
class ChatStream {
public:
    // Applies one `data` payload ("[DONE]" or a JSON chunk) and returns the answer text it
    // added. A chunk with a top-level `error` records the error; later chunks are still read so
    // trailing usage is captured. Exit::api only for a payload that is not valid JSON.
    Result<std::string> on_data(std::string_view payload);

    [[nodiscard]] const StreamOutcome& outcome() const { return outcome_; }

private:
    StreamOutcome outcome_;
};

// Reads a non-streamed error body (HTTP error status or a JSON body without SSE framing) into
// the error fields of an outcome. Returns false when the body is not a recognizable error.
bool parse_error_body(std::string_view body, StreamOutcome& outcome);

} // namespace orcli

#endif // ORCLI_SSE_HPP
