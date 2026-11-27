#!/usr/bin/env bash
# Usage: bash scripts/activity_shape.sh
#
# Prints the shape of OpenRouter's GET /activity reply for the Management key that
# openrouter-cli stores: field names, JSON types, the date's digit pattern and the row count.
# Use it when `account activity` reports an unexpected response, to see how the live reply
# differs from what src/account.cpp parses. The key is passed to curl on stdin, so it never
# appears in the process list or on screen, and no model name, cost or other value is printed.
set -euo pipefail

# The same state folder the CLI uses: OPENROUTER_CLI_HOME (absolute), then an absolute
# XDG_STATE_HOME, then an absolute HOME.
if [[ -n "${OPENROUTER_CLI_HOME:-}" ]]; then
    if [[ "$OPENROUTER_CLI_HOME" != /* ]]; then
        echo "error: OPENROUTER_CLI_HOME must be an absolute path" >&2
        exit 1
    fi
    state_dir="$OPENROUTER_CLI_HOME/state"
elif [[ "${XDG_STATE_HOME:-}" == /* ]]; then
    state_dir="$XDG_STATE_HOME/openrouter-cli"
elif [[ "${HOME:-}" == /* ]]; then
    state_dir="$HOME/.local/state/openrouter-cli"
else
    echo "error: HOME must be an absolute path when XDG_STATE_HOME is not" >&2
    exit 1
fi
cred="$state_dir/credentials/management-key.cred"
user_agent='Mozilla/5.0 (X11; Linux x86_64; rv:160.0) Gecko/20100101 Firefox/160.0'
url='https://openrouter.ai/api/v1/activity'

for tool in systemd-creds curl jq; do
    if ! command -v "$tool" >/dev/null; then
        echo "error: $tool is not installed" >&2
        exit 1
    fi
done
if [[ ! -f "$cred" ]]; then
    echo "error: no stored Management key at $cred" >&2
    exit 1
fi

body="$(mktemp)"
trap 'rm -f -- "$body"' EXIT

key="$(systemd-creds --user --no-ask-password --newline=no \
    --name=openrouter-cli-management-key decrypt "$cred" -)"
status="$(printf 'Authorization: Bearer %s\n' "$key" |
    curl -sS -A "$user_agent" -H @- -o "$body" -w '%{http_code}' -- "$url")"
unset key

echo "HTTP $status, $(wc -c <"$body") bytes"
# Exactly one JSON document; null and false are JSON, while an empty reply is not.
if ! jq -se 'length == 1' "$body" >/dev/null 2>&1; then
    echo "the reply is not one JSON document"
    exit 0
fi
# openrouter-cli reads counts as whole numbers only, so "integer" (as in 5) is told apart from
# "number" (as in 5.5 or 0.015). jq prints 5.0 and 5e0 as 5, so those count as integer here.
jq '
  def kind: if type == "number" and (tojson | test("^-?[0-9]+$")) then "integer" else type end;
  if type != "object" then {top: type}
  else {
    top: keys,
    data: (.data | type),
    rows: (if (.data | type) == "array" then (.data | length) else null end),
    fields: ([.data | arrays | .[] | if type == "object" then with_entries(.value |= kind) else type end] | unique),
    dates: ([.data | arrays | .[] | objects | .date
             | if type == "string" and test("^[0-9: T-]+$") then gsub("[0-9]"; "9") else "other" end]
            | unique)
  } end
' "$body"
