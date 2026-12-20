#!/usr/bin/env bash
# Offline installer regressions; all mutations remain inside the disposable directory.
set -uo pipefail
SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/orcli install's tests.XXXXXX")" || exit 1
readonly SCRATCH
trap 'rm -rf -- "$SCRATCH"' EXIT
# Under sudo the installer otherwise defaults to the system directory even without --global.
unset SUDO_UID
RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
HOME="$SCRATCH/home"
export HOME RUSTUP_HOME
SOURCE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)" || exit 1
source "$SOURCE_ROOT/build.sh" || exit 1
ROOT="$SCRATCH/project"
mkdir -p "$ROOT/skills/openrouter-cli" "$HOME" || exit 1
printf 'skill\n' > "$ROOT/skills/openrouter-cli/SKILL.md"
BINARY="$SCRATCH/release"
printf 'release one\n' > "$BINARY"
failures=0

check() {
    local label
    label="$1"
    shift
    if "$@"; then
        printf 'PASS %s\n' "$label"
    else
        printf 'FAIL %s\n' "$label" >&2
        failures=$((failures + 1))
    fi
}
reject() { if "$@"; then return 1; else return 0; fi; }

delete_copies() (
    local user_binary system_binary
    user_binary="$SCRATCH/user bin/openrouter-cli"
    system_binary="$SCRATCH/system bin/openrouter-cli"
    mkdir -p -- "${user_binary%/*}" "${system_binary%/*}" || return 1
    printf 'user\n' > "$user_binary" || return 1
    ln -s -- "$BINARY" "$system_binary" || return 1
    sudo() {
        [[ "$1" == -- && "$2" == rm && "$3" == -- && "$4" == "$system_binary" ]] || return 1
        rm -- "$4"
    }
    delete_binaries "$user_binary" "$system_binary" &&
        test ! -e "$user_binary" &&
        test ! -L "$system_binary" &&
        test -f "$BINARY" &&
        delete_binaries "$user_binary" "$system_binary" &&
        mkdir -- "$system_binary" &&
        printf 'user\n' > "$user_binary" &&
        reject delete_binaries "$user_binary" "$system_binary" &&
        test ! -e "$user_binary" &&
        test -d "$system_binary"
)
delete_dispatch() (
    delete_binaries() {
        [[ "$#" == 2 && "$1" == "$HOME/.local/bin/openrouter-cli" &&
            "$2" == /usr/local/bin/openrouter-cli ]]
    }
    main --delete
)
check 'delete mode takes no value' parse_options --delete
check 'delete rejects a value' reject parse_options --delete "$SCRATCH/release"
check 'delete rejects install flags' reject parse_options --delete --global
check 'delete removes both copies and preserves the symlink target' delete_copies
check 'delete dispatches the fixed install paths without building' delete_dispatch

check 'reject missing bin-dir' reject parse_options --bin-dir
check 'reject option as bin-dir' reject parse_options --bin-dir --force
check 'reject empty bin-dir' reject parse_options --bin-dir=
check 'no-skill only applies to uninstall' reject parse_options --no-skill
check 'default options parse' parse_options
check 'tests are opt in' test "$TEST" = 0
check 'skills opt in' test "$INSTALL_SKILL" = 0
check 'relative binary directory parses' parse_options --bin-dir caller-bin
check 'relative binary directory uses caller cwd' test "$BIN_DIR" = "$PWD/caller-bin"
check 'global options parse' parse_options --global
check 'global binary directory' test "$BIN_DIR" = /usr/local/bin
check 'global and bin-dir conflict' reject parse_options --global --bin-dir "$SCRATCH/bin"
check 'bin-dir and global conflict' reject parse_options --bin-dir="$SCRATCH/bin" --global
check 'test option parses' parse_options --test
check 'test option enables tests' test "$TEST" = 1
check 'test option still installs' test "$INSTALL" = 1
check 'check parses' parse_options --check
check 'check runs the tests' test "$TEST" = 1
check 'uninstall accepts force' parse_options --uninstall --force --no-skill
check 'uninstall binary only' test "$REMOVE_SKILL" = 0
check 'skills option parses' parse_options --with-skills
check 'jobs option parses' parse_options --jobs 3
check 'jobs value kept' test "$JOBS" = 3
check 'reject jobs that is not a number' reject parse_options --jobs many
check 'removed compiler option is refused' reject parse_options --gcc
check 'removed portable option is refused' reject parse_options --portable
check 'check conflicts with uninstall' reject parse_options --uninstall --check

# The version comes from the manifest alone.
printf '[package]\nname = "openrouter-cli"\nversion = "9.8.7"\nedition = "2024"\n\n[[bin]]\nname = "openrouter-cli"\npath = "main.rs"\n' > "$ROOT/Cargo.toml"
printf 'fn main() {}\n' > "$ROOT/main.rs"
printf 'version = 4\n\n[[package]]\nname = "openrouter-cli"\nversion = "9.8.7"\n' > "$ROOT/Cargo.lock"
check 'manifest version read' test "$(manifest_version)" = 9.8.7
printf '[package]\nname = "openrouter-cli"\n' > "$ROOT/Cargo.toml"
check 'missing manifest version rejected' reject manifest_version

parse_options || exit 1
[[ "$BIN_DIR" == "$HOME/.local/bin" ]] || { fail "default install escaped the test home"; exit 1; }
check 'default binary directory is missing before install' test ! -e "$HOME/.local/bin"
check 'first binary install creates the default directory' run_install
check 'binary installed at the default path' cmp -s -- "$BINARY" "$HOME/.local/bin/openrouter-cli"
check 'owned binary recognized' owned_binary "$BIN_DIR/openrouter-cli"
printf 'release two\n' > "$BINARY"
check 'owned binary upgrade' install_binary
check 'new binary is installed' cmp -s -- "$BINARY" "$BIN_DIR/openrouter-cli"
printf 'unrelated\n' > "$BIN_DIR/openrouter-cli"
check 'different binary protected' reject install_binary
check 'unrecognized uninstall protected' reject uninstall
FORCE=1
check 'force permits regular binary replacement' install_binary
check 'known binary uninstall' uninstall
check 'binary was removed' test ! -e "$BIN_DIR/openrouter-cli"
check 'receipt was removed' test ! -e "$BIN_DIR/.openrouter-cli.sha256"

mkfifo "$BIN_DIR/openrouter-cli"
check 'FIFO refused even with force' reject install_binary
check 'FIFO uninstall refused even with force' reject uninstall
rm -- "$BIN_DIR/openrouter-cli"
mkdir "$BIN_DIR/openrouter-cli"
check 'directory refused even with force' reject install_binary
check 'directory uninstall refused even with force' reject uninstall
rmdir "$BIN_DIR/openrouter-cli"
ln -s /dev/null "$BIN_DIR/openrouter-cli"
FORCE=0
check 'unrelated link protected' reject install_binary
check 'unrelated link uninstall protected' reject uninstall
rm -- "$BIN_DIR/openrouter-cli"
for built in "$ROOT/target/x86_64-unknown-linux-gnu/release" "$ROOT/build/release-clang-23.1.5"; do
    ln -s "$built/openrouter-cli" "$BIN_DIR/openrouter-cli"
    check "link into ${built#"$ROOT"/} recognized" owned_binary "$BIN_DIR/openrouter-cli"
    rm -- "$BIN_DIR/openrouter-cli"
done
ln -s /dev/null "$BIN_DIR/.openrouter-cli.sha256"
FORCE=1
check 'unsafe receipt refused' reject install_binary
rm -- "$BIN_DIR/.openrouter-cli.sha256"

global_install_round_trip() (
    local -a sudo_actions=()
    cp -- "$SOURCE_ROOT/build.sh" "$ROOT/build.sh" || return 1
    SCRIPT="$ROOT/build.sh"
    sudo() {
        [[ "$EUID" != 0 && "$1" == -- && "$2" == /bin/bash && "$3" == -c &&
            "$8" == "$SCRATCH/global/bin" ]] || return 1
        sudo_actions+=("${11}")
        shift
        "$@"
    }
    # Root skips sudo. Redirect both actions before the installer chooses either path.
    parse_options --global &&
        BIN_DIR="$SCRATCH/global/bin" run_install &&
        cmp -s -- "$BINARY" "$SCRATCH/global/bin/openrouter-cli" &&
        test -f "$SCRATCH/global/bin/.openrouter-cli.sha256" &&
        parse_options --global --uninstall --no-skill &&
        BIN_DIR="$SCRATCH/global/bin" uninstall &&
        test ! -e "$SCRATCH/global/bin/openrouter-cli" &&
        test ! -e "$SCRATCH/global/bin/.openrouter-cli.sha256" &&
        [[ "$EUID" == 0 || "${sudo_actions[*]}" == "install_binary uninstall_binary" ]]
)
check 'global binary and receipt install and uninstall in scratch' global_install_round_trip

FORCE=0
check 'optional skills install' install_skill
check 'owned skills uninstall' uninstall
mkdir -p "$HOME/.codex/skills/openrouter-cli"
printf 'real skill\n' > "$HOME/.codex/skills/openrouter-cli/SKILL.md"
FORCE=1
check 'real skill directory protected on install' reject install_skill
check 'failed primary skill link stops secondary link' test ! -L "$HOME/.claude/skills/openrouter-cli"
check 'real skill directory protected on uninstall' reject uninstall
check 'real skill contents retained' test -f "$HOME/.codex/skills/openrouter-cli/SKILL.md"

LOG=/dev/full
check 'logging failure reported' reject run_logged printf 'cannot log this\n'
LOG="$SCRATCH/check.log"
check 'failed command remains failed through logging' reject run_logged false
check 'successful command and log succeed' run_logged printf 'saved\n'

# Which steps a run selects, and that a failed release build skips what depends on it. cargo and
# the linkage check are stubs; nothing is built.
steps="$SCRATCH/steps"
fail_release=0
format_check() { printf 'format\n' >> "$steps"; }
lint_check() { printf 'clippy\n' >> "$steps"; }
debug_tests() { printf 'debug-tests\n' >> "$steps"; }
release_build() { printf 'release\n' >> "$steps"; return "$fail_release"; }
release_binary_tests() { printf 'binary-tests\n' >> "$steps"; }
linkage_check() { printf 'linkage\n' >> "$steps"; }
cargo() { printf 'cargo %s\n' "$*" >> "$steps"; }
steps_of() {
    local status
    rm -f -- "$steps"
    run_checks > /dev/null
    status=$?
    tr '\n' ' ' < "$steps"
    return "$status"
}
JOBS=1 FRESH=0 CHECK=0 TEST=0 CARGO_VERSION='stub cargo' TARGET=test-triple
check 'plain run builds and checks linkage' test "$(steps_of)" = 'release linkage '
TEST=1
check 'test run adds debug and binary tests' test "$(steps_of)" = 'debug-tests release binary-tests linkage '
CHECK=1
check 'check run adds format, clippy and the debug suite' test "$(steps_of)" = \
    'format clippy debug-tests release binary-tests linkage '
CHECK=0 TEST=0 FRESH=1
check 'fresh discards build output first' test "$(steps_of)" = "cargo clean --manifest-path $ROOT/Cargo.toml release linkage "
FRESH=0 TEST=1 fail_release=1
check 'failed release build fails the checks' reject steps_of
check 'failed release build skips its tests and linkage' test "$(steps_of)" = 'debug-tests release '
fail_release=0 TEST=0
unset -f format_check lint_check debug_tests release_build release_binary_tests \
    linkage_check cargo steps_of
source "$SOURCE_ROOT/build.sh"

# The linkage check on stubbed tool output: each missing protection, and a tool that fails,
# must fail the check.
elf_header='Type: DYN (Position-Independent Executable file)'
elf_dynamic='0x1e (FLAGS) BIND_NOW
0x01 (NEEDED) Shared library: [libc.so.6]'
relro_line='  INTERP
  GNU_RELRO      0x2ae140 0x00000000002b0140 0x00000000002b0140 0x00cc60 0x00cec0 R   0x1'
stack_line() { printf '  GNU_STACK      0x000000 0x0000000000000000 0x0000000000000000 0x000000 0x000000 %s 0x10' "$1"; }
elf_segments="$relro_line
$(stack_line 'RW ')"
readelf_status=0
readelf() {
    case "$1" in
    -hW) printf '%s\n' "$elf_header" ;;
    -dW) printf '%s\n' "$elf_dynamic" ;;
    -lW) printf '%s\n' "$elf_segments"; return "$readelf_status" ;;
    esac
}
# The check starts ldd through env, so its stand-in has to be a program on PATH.
mkdir -p "$SCRATCH/tools" || exit 1
printf '#!/bin/sh\necho "libc.so.6 => /usr/lib/libc.so.6"\n' > "$SCRATCH/tools/ldd"
chmod 700 "$SCRATCH/tools/ldd"
saved_path="$PATH"
PATH="$SCRATCH/tools:$PATH"
manifest_version() { printf '9.9.9\n'; }
linked="$SCRATCH/linked"
printf '#!/bin/sh\necho "openrouter-cli 9.9.9"\n' > "$linked"
chmod 700 "$linked"
saved_binary="$BINARY"
BINARY="$linked"
linkage() { linkage_check > /dev/null; }
check 'hardened binary passes the linkage check' linkage
elf_segments="$(stack_line 'RW ')"
check 'missing RELRO segment fails' reject linkage
elf_segments="$relro_line"
check 'missing stack marking fails' reject linkage
for flags in 'RWE' 'R E' '  E'; do
    elf_segments="$relro_line
$(stack_line "$flags")"
    check "executable stack ($flags) fails" reject linkage
done
elf_segments="$relro_line
  GNU_STACK      unreadable"
check 'unreadable stack flags fail' reject linkage
elf_segments="$relro_line
$(stack_line 'RW ')"
readelf_status=1
check 'unreadable segment table fails' reject linkage
readelf_status=0
elf_dynamic='0x01 (NEEDED) Shared library: [libc.so.6]'
check 'lazy binding fails' reject linkage
elf_dynamic='0x1e (FLAGS) BIND_NOW
0x01 (NEEDED) Shared library: [libssl.so.3]'
check 'unexpected shared library fails' reject linkage
BINARY="$saved_binary"
PATH="$saved_path"
unset -f readelf linkage stack_line
source "$SOURCE_ROOT/build.sh"

# Every build step names the target, so a target set in a Cargo configuration file cannot move
# the binary away from where the checks and the install read it.
cargo() { printf '%s\n' "$*" >> "$steps"; }
rm -f -- "$steps"
JOBS=1 TARGET=test-triple
CARGO_ARGS=(--manifest-path "$ROOT/Cargo.toml" --locked --target "$TARGET" --jobs "$JOBS")
CARGO_TARGET_DIR="$SCRATCH/target"
mkdir -p -- "$CARGO_TARGET_DIR/$TARGET/release" || exit 1
cp -- "$BINARY" "$CARGO_TARGET_DIR/$TARGET/release/openrouter-cli" || exit 1
chmod +x -- "$CARGO_TARGET_DIR/$TARGET/release/openrouter-cli" || exit 1
lint_check && debug_tests && release_build && release_binary_tests || exit 1
check 'every build step names the target' test "$(grep -c -- '--target test-triple' "$steps")" = 4
unset -f cargo

# Exercise the production check-to-install boundary without invoking builds.
install_marker="$SCRATCH/install-called"
run_install() { printf 'installed\n' > "$install_marker"; }
run_checks() { printf 'checks passed\n'; }
INSTALL=1
LOG=/dev/full
check 'failed check logging blocks installation' reject complete_run
check 'install was not called' test ! -e "$install_marker"
LOG="$SCRATCH/check.log"
run_checks() { printf 'checks failed\n'; return 1; }
check 'failed checks block installation' reject complete_run
check 'install still was not called' test ! -e "$install_marker"

run_checks() { printf 'checks passed\n'; }
check 'passing checks reach installation' complete_run
check 'installation observation works' test -f "$install_marker"

exit "$((failures > 0))"
