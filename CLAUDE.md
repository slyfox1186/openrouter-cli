# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

`openrouter-cli` is a Linux x86-64 command-line client for OpenRouter written in C++26 and
built with the newest Clang on `PATH`. It asks one model, or a named group of models, a question,
streams the answer, and records what each call cost. `README.md` is the user manual: it covers
every command, option, environment variable and exit code. `skill/openrouter-cli/SKILL.md` is
the agent skill that drives the CLI, and it has to keep matching the CLI's behavior.
`commands/LLM_PLAN_SIGNOFF.md` is a Claude Code slash command whose text Jeff supplies; it calls
`openrouter-cli` with `--session`, `-m`, `--role review`, `-e` and repeated `-f`, so a change to
those options has to keep that call valid. Both are installed by hand or by
`./build.sh --with-skills` as the README's "Using it with Claude Code or Codex" section says.

## Build, lint and test

- `./build.sh` is run by the maintainer, not by an agent: give the command instead of running
  it. It picks the Clang pair, configures `build/release-clang-<ver>` (or
  `build/debug-clang-<ver>`), writes `build/logs/latest.log` and installs to `~/.local/bin`.
  - With no options it builds release with `BUILD_TESTING=OFF`, checks linkage and installs.
  - `--test` also builds and runs the offline tests.
  - `--check` adds `clang-format --dry-run`, the ASan+UBSan debug build and its tests,
    `clang-tidy` and `cppcheck` on `src/`, and treats warnings as errors.
  - `--no-install` skips the install step.
  - After a run, read `build/logs/latest.log`.
- Test binaries exist only in a build directory configured with `BUILD_TESTING=ON`: the debug
  directory, or release after `--test` or `--check`. To rebuild and run one target:
  `cmake --build build/debug-clang-<ver> --target unit_tests` then
  `build/debug-clang-<ver>/tests/unit_tests -tc="<test case name>"`. The tests use doctest, so
  `-tc`, `-sf=<file glob>` and `-ltc` apply. `integration_tests` works the same way and
  launches the `openrouter-cli` binary from its own build directory.
- `ctest --test-dir <dir> -R <unit|integration|installer|download_headers> --output-on-failure`
  runs one suite. `installer` is `bash tests/shell/test_build.sh`; it runs `build.sh`'s
  functions with stubs and never builds anything.
- Lint: `.clang-tidy` sets `WarningsAsErrors: '*'` and `.clang-format` sets `ColumnLimit: 100`.
  `shellcheck build.sh tests/*.sh tests/shell/*.sh` covers the shell code. Fix each finding
  at its cause; never add suppressions.
- Every tracked test, the integration suite included, runs offline. They never send a real key or
  make a billed call.
  - Each integration test runs the CLI in a sandbox: `OPENROUTER_CLI_HOME` points at a temporary
    directory, and that directory's `.env` points `OPENROUTER_CLI_BASE_URL` at the cpp-httplib
    mock in `tests/mock/`.
  - `tests/fake_systemd_creds.sh` stands in for `systemd-creds`.
  - Add a new server behavior as a `Scenario` in the mock.
- The version lives only in `project(openrouter_cli VERSION x.y.z ...)` in `CMakeLists.txt`,
  which reaches `--version` as `ORCLI_VERSION`. Any change a user would notice bumps it in the
  same commit: patch for fixes, minor for features. Also update the README version badge and
  the "You should see `openrouter-cli x.y.z`" line.

## Architecture

- **Targets.**
  - `orcli_core` (every `src/*.cpp` except `main.cpp` and `help.cpp`) holds the logic and is
    linked by both test executables.
  - `orcli_help` renders the CLI11 help pages, so unit tests can render them without
    `main.cpp`.
  - `openrouter-cli` is `src/main.cpp` alone. It owns the grammar and dispatch, plus the
    commands that are not account or auth commands: questions, groups, models, `spend`.
  - Account and auth commands live in `account_commands.cpp` and `auth_commands.cpp`, behind
    `commands.hpp`.
  - Dependencies come from `FetchContent` with pinned SHA-256 hashes: libcurl, which is built
    static with the same hardening flags, plus nlohmann_json and CLI11, and doctest and
    cpp-httplib for the tests only. OpenSSL and `systemd-creds` come from the system.
- **Errors.** Everything returns `Result<T>`, which is `std::expected<T, Error>` from
  `common.hpp`. `Error` carries an `Exit` code (0 and 2 to 9) that becomes the process exit
  status, and `report()` prints it.
  - Exit 9 (`persist`) means the call may have been billed but its answer, cost record or
    session could not be saved. Callers must never retry automatically on it.
  - Command output goes through `out`/`out_line`/`write_stdout`/`diagnostic`, which never throw.
    Never call `std::print` directly to stdout: it throws on a closed pipe.
- **A question** (`cmd_ask` in `main.cpp`) runs in this order:
  1. Resolve the model through `models.cpp` and the cached catalog.
  2. Build the request in `request.cpp`; `context.cpp` packs attached files with line numbers.
  3. Stream the answer with `Http::post_stream`, using the SSE decoder in `sse.cpp`; `progress.cpp`
     prints the status lines.
  4. `judge` turns the transfer outcome into an exit code.
  5. `record_outcome` saves the answer, appends the cost to `costs.jsonl` (`costlog.cpp`) and
     looks the cost up through `/generation`.
  6. Costs not known yet are filled in later by `spend --resolve`.
- **Groups.** `-g NAME` re-executes `/proc/self/exe` once per member as a child process
  (`posix_spawn` in `group.cpp`), each with `-m MODEL --expect-model-id ID`, and collects their
  output.
  - Group sessions: each member gets its own derived session name, and a marker under
    `group-sessions/` records which group owns the conversation.
  - Saved groups and provider pins live in `registry.cpp` (`groups.json`, `providers.json`).
- **Storage.**
  - The state directory is `$XDG_STATE_HOME/openrouter-cli`. It holds answers, sessions, the
    catalog, locks, `groups.json` and `providers.json`.
  - Settings are read from `$XDG_CONFIG_HOME/openrouter-cli/config.env`.
  - `OPENROUTER_CLI_HOME` moves settings to `$OPENROUTER_CLI_HOME/.env` and state to `state/`,
    but `costs.jsonl` always stays under the XDG state root.
  - Every file and directory must be owner-only. Read them through `read_private_*` and write
    them through `atomic_write` and the `flock` helpers in `fsutil.cpp`.
- **Keys.** Keys are kept only as `systemd-creds` ciphertext (`credentials.cpp`) and handled
  in memory as `SecretString`, which is cleansed when released.
  - `KeyKind::inference` is sent to completions, `/generation` and `/key`; `KeyKind::management`
    is sent to `/keys`, `/credits` and `/activity`.
  - A plaintext key line in the settings file blocks every command until it is moved.
  - `login` is OAuth PKCE (`auth.cpp`).
- **Signals.** `install_signal_handlers()` (`http.cpp`) runs first in `run()`. SIGINT, SIGTERM
  and SIGHUP set a flag that aborts transfers and gives exit 8. SIGPIPE and SIGXFSZ are ignored.
