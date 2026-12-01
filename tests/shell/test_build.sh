#!/usr/bin/env bash
# Offline installer regressions; all mutations remain inside the disposable directory.
set -uo pipefail
if [[ "${1:-}" != --isolated ]]; then
    TEST_SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/orcli install's tests.XXXXXX")" || exit 1
    trap 'rm -rf -- "$TEST_SCRATCH"' EXIT
    env HOME="$TEST_SCRATCH/home" bash "$0" --isolated "$TEST_SCRATCH"
    exit "$?"
fi
SOURCE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)" || exit 1
source "$SOURCE_ROOT/build.sh"
SCRATCH="$2"
ROOT="$SCRATCH/project"
mkdir -p "$ROOT/skills/openrouter-cli" "$HOME" || exit 1
printf 'skill\n' > "$ROOT/skills/openrouter-cli/SKILL.md"
BINARY="$SCRATCH/release"
printf 'release one\n' > "$BINARY"
failures=0

check() {
    local label="$1"
    shift
    if "$@"; then
        printf 'PASS %s\n' "$label"
    else
        printf 'FAIL %s\n' "$label" >&2
        failures=$((failures + 1))
    fi
}
reject() { if "$@"; then return 1; else return 0; fi; }

check 'reject missing bin-dir' reject parse_options --bin-dir
check 'reject option as bin-dir' reject parse_options --bin-dir --force
check 'reject empty bin-dir' reject parse_options --bin-dir=
check 'no-skill only applies to uninstall' reject parse_options --no-skill
check 'default options parse' parse_options
check 'tests are opt in' test "$TEST" = 0
check 'skills opt in' test "$INSTALL_SKILL" = 0
check 'relative binary directory parses' parse_options --bin-dir caller-bin
check 'relative binary directory uses caller cwd' test "$BIN_DIR" = "$PWD/caller-bin"
check 'test option parses' parse_options --test
check 'test option enables tests' test "$TEST" = 1
check 'test option still installs' test "$INSTALL" = 1
check 'check parses' parse_options --check
check 'check runs the tests' test "$TEST" = 1
check 'uninstall accepts force' parse_options --uninstall --force --no-skill
check 'uninstall binary only' test "$REMOVE_SKILL" = 0
check 'skills option parses' parse_options --with-skills
check 'skills enabled explicitly' test "$INSTALL_SKILL" = 1
check 'portable option parses' parse_options --portable
check 'portable selected' test "$PORTABLE" = 1
check 'next parse returns to native' parse_options
check 'native is the default' test "$PORTABLE" = 0
check 'portable conflicts with uninstall' reject parse_options --uninstall --portable

# Isolate discovery from both the host compiler versions and the host PATH.
compiler_dir="$SCRATCH/compilers"
mkdir -p "$compiler_dir"
ln -s "$(command -v sort)" "$compiler_dir/sort"
for driver in gcc-16 g++-16 clang-23 clang++-23; do
    case "$driver" in
        clang*) banner=clang; version=23 ;;
        *) banner='Free Software Foundation'; version=16.2 ;;
    esac
    cat > "$compiler_dir/$driver" <<EOF
#!/bin/sh
case "\$1" in --version) echo "$banner";; *) echo "$version";; esac
EOF
    chmod +x "$compiler_dir/$driver"
done
parse_options
candidates="$(PATH="$compiler_dir" sorted_candidates)"
check 'default prefers Clang' test "${candidates%%$'\n'*}" = \
    "23"$'\t'"$compiler_dir/clang-23"$'\t'"$compiler_dir/clang++-23"
gcc_row="16.2"$'\t'"$compiler_dir/gcc-16"$'\t'"$compiler_dir/g++-16"
parse_options --gcc
check 'forced GCC excludes Clang' test "$(PATH="$compiler_dir" sorted_candidates)" = "$gcc_row"
rm -- "$compiler_dir/clang++-23"
parse_options
check 'default uses GCC without a Clang pair' test "$(PATH="$compiler_dir" sorted_candidates)" = "$gcc_row"
parse_options --gcc
rm -- "$compiler_dir/g++-16"
check 'forced GCC needs its C++ driver' test -z "$(PATH="$compiler_dir" sorted_candidates)"

# CMake arguments: native or portable code, and ccache as launcher only for unwrapped compilers.
has_arg() {
    local wanted="$1" arg
    for arg in "${COMMON_ARGS[@]}"; do [[ "$arg" == "$wanted" ]] && return 0; done
    return 1
}
tools="$SCRATCH/tools"
mkdir -p "$tools/wrappers" || exit 1
printf '#!/bin/sh\n' > "$tools/ccache" && chmod +x "$tools/ccache"
printf '#!/bin/sh\n' > "$tools/clang-99" && chmod +x "$tools/clang-99"
ln -s ../ccache "$tools/wrappers/clang"
saved_path="$PATH"
LINKER_TYPE=DEFAULT FRESH=0 CHECK=0
PORTABLE=0 CC_PATH="$tools/clang-99" CXX_PATH="$tools/wrappers/clang"
PATH="$tools:$saved_path" set_common_args
check 'native code by default' has_arg -DORCLI_NATIVE=ON
check 'warnings do not fail a normal build' has_arg -DORCLI_WERROR=OFF
check 'unwrapped compiler gets ccache' has_arg "-DCMAKE_C_COMPILER_LAUNCHER=$tools/ccache"
check 'ccache wrapper is not wrapped again' has_arg -DCMAKE_CXX_COMPILER_LAUNCHER=
PORTABLE=1
find_tool() { return 1; }
set_common_args
check 'portable turns native off' has_arg -DORCLI_NATIVE=OFF
check 'no ccache leaves the launcher empty' has_arg -DCMAKE_C_COMPILER_LAUNCHER=
check 'fresh is off unless asked' reject has_arg --fresh
CHECK=1
set_common_args
check 'check builds treat warnings as errors' has_arg -DORCLI_WERROR=ON
check 'check builds pass one warning setting' reject has_arg -DORCLI_WERROR=OFF
CHECK=0
unset -f find_tool has_arg
source "$SOURCE_ROOT/build.sh"

# CET property check against stubbed readelf output.
readelf_output="" readelf_status=0
readelf() { printf '%s\n' "$readelf_output"; return "$readelf_status"; }
quiet_cet() { cet_check > /dev/null; }
readelf_output='      Properties: x86 feature: IBT, SHSTK, x86 ISA needed: x86-64-v4, x86 feature used: x86'
check 'CET property accepted' quiet_cet
readelf_output='      Properties: x86 feature: IBT, x86 ISA needed: x86-64-baseline'
check 'missing SHSTK rejected' reject quiet_cet
readelf_output='      Properties: x86 ISA needed: x86-64-baseline, x86 feature used: x86, IBT, SHSTK'
check 'feature-used list is not the CET property' reject quiet_cet
readelf_output='      Properties: x86 feature: IBT, SHSTK' readelf_status=1
check 'readelf failure rejected' reject quiet_cet
unset -f readelf quiet_cet

parse_options --bin-dir "$SCRATCH/bin"
check 'first binary install' install_binary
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
ln -s /dev/null "$BIN_DIR/.openrouter-cli.sha256"
FORCE=1
check 'unsafe receipt refused' reject install_binary
rm -- "$BIN_DIR/.openrouter-cli.sha256"

FORCE=0
check 'optional skills install' install_skill
check 'owned skills uninstall' uninstall
mkdir -p "$HOME/.agents/skills/openrouter-cli"
printf 'real skill\n' > "$HOME/.agents/skills/openrouter-cli/SKILL.md"
FORCE=1
check 'real skill directory protected on install' reject install_skill
check 'failed primary skill link stops secondary link' test ! -L "$HOME/.claude/skills/openrouter-cli"
check 'real skill directory protected on uninstall' reject uninstall
check 'real skill contents retained' test -f "$HOME/.agents/skills/openrouter-cli/SKILL.md"

# The warning note counts compiler diagnostics only, colored or not.
note_for() { LOG="$SCRATCH/note.log"; printf '%b' "$1" > "$LOG"; warning_note; }
check 'compiler warning noted' test "$(note_for 'src/a.cpp:1:2: warning: x\n')" != ''
check 'warnings counted' test "$(note_for 'a.cpp:1:2: warning: x\nb.c:3:4: warning: y\n')" = \
    "note: 2 compiler warnings in this build (see the log); --check fails on warnings in this project's own code"
check 'colored compiler warning noted' \
    test "$(note_for '\e[1msrc/a.cpp:1:2: \e[0;1;35mwarning: \e[0mx\n')" != ''
check 'driver warning not counted' test "$(note_for 'clang++: warning: argument unused\n')" = ''
check 'linker warning not counted' test "$(note_for 'ld.lld: warning: x\n')" = ''
check 'clean log gives no note' test "$(note_for 'compiling\n')" = ''
unset -f note_for

LOG=/dev/full
check 'logging failure reported' reject run_logged printf 'cannot log this\n'
LOG="$SCRATCH/check.log"
check 'failed command remains failed through logging' reject run_logged false
check 'successful command and log succeed' run_logged printf 'saved\n'

# Static analysis reads the debug compile database, so it must not run on one a failed configure
# left behind. cmake, ctest and the checks are stubs; nothing is built.
analyzer_marker="$SCRATCH/analyzers-called"
fail_debug_step=""
cmake() {
    if [[ "$1" == --preset && "$2" == debug && "$fail_debug_step" == configure ]]; then return 1; fi
    if [[ "$1" == --build && "$2" == "$DEBUG_DIR" && "$fail_debug_step" == build ]]; then return 1; fi
    return 0
}
ctest() { return 0; }
format_check() { return 0; }
linkage_check() { return 0; }
tidy_check() { printf 'tidy\n' >> "$analyzer_marker"; }
cppcheck_check() { printf 'cppcheck\n' >> "$analyzer_marker"; }
quiet_checks() { run_checks > /dev/null; }
CHECK=1 TEST=1 JOBS=1 DEBUG_DIR="$SCRATCH/debug" RELEASE_DIR="$SCRATCH/release-dir"
COMMON_ARGS=()
fail_debug_step=configure
check 'failed debug configure fails the checks' reject quiet_checks
check 'failed debug configure skips static analysis' test ! -e "$analyzer_marker"
fail_debug_step=build
check 'failed debug build fails the checks' reject quiet_checks
check 'failed debug build still runs both analyzers' test "$(wc -l < "$analyzer_marker")" -eq 2
rm -f -- "$analyzer_marker"
fail_debug_step=""
check 'passing stub checks pass' quiet_checks
check 'passing checks run both analyzers' test "$(wc -l < "$analyzer_marker")" -eq 2
unset -f cmake ctest format_check linkage_check tidy_check cppcheck_check quiet_checks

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

run_checks() { printf 'src/a.cpp:1:2: warning: x\n'; }
LOG="$SCRATCH/warned.log"
CHECK=0
check 'normal run notes warnings' test "$(complete_run)" != "$(printf 'src/a.cpp:1:2: warning: x')"
CHECK=1
: > "$LOG"
check 'check run adds no note' test "$(complete_run)" = "$(printf 'src/a.cpp:1:2: warning: x')"

exit "$((failures > 0))"
