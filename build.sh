#!/usr/bin/env bash
# Release checks finish and their log is closed successfully before installation starts.

help_color() {
    if [[ -n "${NO_COLOR:-}" ]]; then
        return 1
    fi
    if [[ -n "${CLICOLOR_FORCE:-}" && "$CLICOLOR_FORCE" != 0 ]]; then
        return 0
    fi
    [[ -t 1 && -n "${TERM:-}" && "$TERM" != dumb ]]
}

# help_row SHORT LONG METAVAR DESCRIPTION [MORE_LINES...]
# Pads on the plain text, then adds the color codes set by usage (bash's dynamic scope).
help_row() {
    local short="$1" long="$2" metavar="$3" plain styled line
    shift 3
    if [[ -n "$short" ]]; then
        plain="$short, $long"
        styled="$literal$short$reset, $literal$long$reset"
    else
        plain="    $long"
        styled="    $literal$long$reset"
    fi
    if [[ -n "$metavar" ]]; then
        plain+=" $metavar"
        styled+=" $placeholder$metavar$reset"
    fi
    printf '  %s%*s%s\n' "$styled" "$((HELP_COLUMN - ${#plain}))" '' "$1"
    shift
    for line in "$@"; do
        printf '  %*s%s\n' "$HELP_COLUMN" '' "$line"
    done
}

usage() {
    local title="" header="" literal="" placeholder="" reset=""
    if help_color; then
        title=$'\e[1m'
        header=$'\e[1;32m'
        literal=$'\e[1;36m'
        placeholder=$'\e[36m'
        reset=$'\e[0m'
    fi
    printf '%s\n' "${title}build.sh${reset}"
    printf '%s\n\n' "Builds and installs openrouter-cli with Cargo."
    printf '%s\n' "${header}USAGE${reset}"
    printf '  %s %s\n\n' "${literal}./build.sh${reset}" "${placeholder}[OPTIONS]${reset}"
    printf '%s\n' "With no options it builds release, checks linkage and installs the binary." \
        "--test adds the offline tests; --check adds them with formatting and lint checks."
    printf '\n%s\n' "${header}OPTIONS${reset}"
    help_row "" --test "" "Also build and run the offline tests before installing"
    help_row "" --check "" "Run the tests, the formatting check and Clippy, and" \
        "treat compiler warnings as errors"
    help_row "" --force "" "Replace or remove an unrecognized file or symlink"
    help_row "" --bin-dir DIR "Binary directory (default ~/.local/bin)"
    help_row "" --global "" "Use sudo to install or remove the binary in /usr/local/bin"
    help_row "" --with-skills "" "Also install the optional agent skill links"
    help_row "" --no-skill "" "With --uninstall, leave all skill links in place"
    help_row "" --no-install "" "Run the selected checks and build; install nothing"
    help_row "" --uninstall "" "Remove owned binary and skill links without building"
    help_row "" --fresh "" "Discard earlier build output and build from scratch"
    help_row "" --jobs N "Parallel build jobs (default: number of CPUs)"
    help_row -h --help "" "Show this help and exit"
    printf '\n%s\n' "${header}LOGS${reset}"
    printf '  %s\n' "Each run: build/logs/build-<UTC time>-<unique>.log" "Newest run: build/logs/latest.log"
}

usage_error() {
    printf 'build.sh: %s (see --help)\n' "$1" >&2
    return 2
}

parse_options() {
    FORCE=0 BIN_DIR="${HOME:-}/.local/bin" INSTALL_SKILL=0 REMOVE_SKILL=1
    INSTALL=1 TEST=0 CHECK=0 FRESH=0 JOBS="" UNINSTALL=0 HELP=0 GLOBAL=0
    local build_option="" no_skill=0 custom_bin_dir=0
    while [[ $# -gt 0 ]]; do
        case "$1" in
        --force) FORCE=1 ;;
        --global) GLOBAL=1 ;;
        --bin-dir)
            if [[ $# -lt 2 || -z "$2" || "$2" == --* ]]; then
                usage_error "--bin-dir needs a directory"; return 2
            fi
            BIN_DIR="$2"; custom_bin_dir=1; shift ;;
        --bin-dir=*)
            BIN_DIR="${1#*=}"; custom_bin_dir=1
            [[ -n "$BIN_DIR" ]] || { usage_error "--bin-dir needs a directory"; return 2; } ;;
        --with-skills) INSTALL_SKILL=1; build_option="$1" ;;
        --no-skill) REMOVE_SKILL=0; no_skill=1 ;;
        --no-install) INSTALL=0; build_option="$1" ;;
        --uninstall) UNINSTALL=1 ;;
        --test) TEST=1; build_option="$1" ;;
        --check) CHECK=1; build_option="$1" ;;
        --fresh) FRESH=1; build_option="$1" ;;
        --jobs)
            [[ $# -ge 2 ]] || { usage_error "--jobs needs a number"; return 2; }
            JOBS="$2"; build_option="$1"; shift ;;
        --jobs=*) JOBS="${1#*=}"; build_option="--jobs" ;;
        --gcc|--list-compilers|--portable)
            usage_error "$1 was removed in 0.1.15: the build needs only Cargo and adds no CPU-specific options"
            return 2 ;;
        -h|--help) HELP=1 ;;
        *) usage_error "unknown option: $1"; return 2 ;;
        esac
        shift
    done
    if [[ "$GLOBAL" == 1 ]]; then
        if [[ "$custom_bin_dir" == 1 ]]; then
            usage_error "--global cannot be combined with --bin-dir"; return 2
        fi
        BIN_DIR=/usr/local/bin
    fi
    if [[ "$UNINSTALL" == 1 && -n "$build_option" ]]; then
        usage_error "--uninstall cannot be combined with $build_option"; return 2
    fi
    if [[ "$no_skill" == 1 && "$UNINSTALL" == 0 ]]; then
        usage_error "--no-skill applies only to --uninstall; skills are opt-in"; return 2
    fi
    if [[ -n "$JOBS" && ! "$JOBS" =~ ^[1-9][0-9]*$ ]]; then
        usage_error "--jobs must be a positive whole number"; return 2
    fi
    if [[ "$CHECK" == 1 ]]; then TEST=1; fi
    if [[ "$BIN_DIR" != /* ]]; then BIN_DIR="$PWD/$BIN_DIR"; fi
}

visible() {
    local dir="$1"
    local -A followed=()
    while [[ ! -e "$dir" ]]; do
        # A link here may point beneath an unsearchable directory, so the walk continues at
        # its target. A loop of links counts as not visible; GNU readlink -m can return a
        # path inside the loop instead of failing, hence the record of links followed.
        if [[ -L "$dir" ]]; then
            if [[ -n "${followed[$dir]:-}" ]]; then
                return 1
            fi
            followed[$dir]=1
            dir="$(readlink -m -- "$dir")" || return 1
            continue
        fi
        case "$dir" in
        */*) dir="${dir%/*}" ;;
        *) dir=. ;;
        esac
        if [[ -z "$dir" ]]; then
            dir=/
        fi
    done
    [[ -d "$dir" && -x "$dir" ]]
}

binary_digest() {
    local line
    line="$(sha256sum -- "$1")" || return 1
    printf '%s\n' "${line%% *}"
}

owned_binary() {
    local path="$1" receipt="$BIN_DIR/.openrouter-cli.sha256" recorded actual target
    if [[ -L "$path" ]]; then
        # A link someone made into this project's own build output is theirs to replace: the
        # C++ layout of 0.1.14 and earlier, or Cargo's. The script itself installs a copy.
        target="$(readlink -m -- "$path")" || return 1
        [[ "$target" == "$ROOT"/build/release-clang-*/openrouter-cli ||
            "$target" == "$ROOT"/target/*/release/openrouter-cli ]]
        return
    fi
    [[ -f "$path" ]] || return 1
    if [[ -f "$receipt" && ! -L "$receipt" ]]; then
        IFS= read -r recorded < "$receipt" || return 1
        [[ "$recorded" =~ ^[0-9a-f]{64}$ ]] || return 1
        actual="$(binary_digest "$path")" || return 1
        [[ "$recorded" == "$actual" ]] && return 0
    fi
    [[ -n "${BINARY:-}" && -f "$BINARY" ]] && cmp -s -- "$BINARY" "$path"
}

remove_installed() {
    local path="$1" kind="$2" expected="${3:-}" owned=0
    if [[ ! -e "$path" && ! -L "$path" ]]; then
        visible "${path%/*}" || { echo "cannot inspect $path"; return 1; }
        echo "absent   $path"; return 0
    fi
    if [[ "$kind" == skill ]]; then
        [[ -L "$path" ]] || { echo "refusing to remove real skill file or directory: $path"; return 1; }
        [[ "$(readlink -m -- "$path")" == "$(readlink -m -- "$expected")" ]] && owned=1
    else
        [[ -L "$path" || -f "$path" ]] || { echo "refusing nonregular binary: $path"; return 1; }
        owned_binary "$path" && owned=1
    fi
    if [[ "$owned" == 0 && "$FORCE" != 1 ]]; then
        echo "refusing unrecognized $path; pass --force"; return 1
    fi
    rm -- "$path" || return 1
    echo "removed  $path"
}

uninstall_binary() {
    local receipt="$BIN_DIR/.openrouter-cli.sha256"
    remove_installed "$BIN_DIR/openrouter-cli" binary || return 1
    if [[ -e "$receipt" || -L "$receipt" ]]; then
        [[ -f "$receipt" && ! -L "$receipt" ]] || { echo "refusing unsafe install receipt: $receipt"; return 1; }
        rm -- "$receipt" || return 1
    fi
}

run_binary_action() {
    if [[ "$GLOBAL" == 1 ]]; then
        sudo -- /bin/bash -c '
            source "$1" || exit 1
            ROOT="$2" BIN_DIR="$3" BINARY="$4" FORCE="$5"
            "$6"
        ' openrouter-cli-global "$ROOT/build.sh" "$ROOT" "$BIN_DIR" "${BINARY:-}" "$FORCE" "$1"
    else
        "$1"
    fi
}

uninstall() {
    local status=0
    run_binary_action uninstall_binary || status=1
    if [[ "$REMOVE_SKILL" == 1 ]]; then
        remove_installed "$HOME/.claude/skills/openrouter-cli" skill "$HOME/.agents/skills/openrouter-cli" || status=1
        remove_installed "$HOME/.agents/skills/openrouter-cli" skill "$ROOT/skills/openrouter-cli" || status=1
    fi
    return "$status"
}

install_binary() {
    local dest="$BIN_DIR/openrouter-cli" receipt="$BIN_DIR/.openrouter-cli.sha256"
    local temp receipt_temp digest
    mkdir -p -- "$BIN_DIR" || return 1
    if [[ -e "$dest" && ! -L "$dest" && ! -f "$dest" ]]; then
        echo "refusing nonregular binary destination: $dest"; return 1
    fi
    if [[ -e "$receipt" || -L "$receipt" ]]; then
        [[ -f "$receipt" && ! -L "$receipt" ]] || { echo "refusing unsafe install receipt: $receipt"; return 1; }
    fi
    if [[ -e "$dest" || -L "$dest" ]]; then
        if ! owned_binary "$dest" && [[ "$FORCE" != 1 ]]; then
            echo "refusing unrecognized $dest; pass --force"; return 1
        fi
    fi
    digest="$(binary_digest "$BINARY")" || return 1
    temp="$(mktemp "$BIN_DIR/.openrouter-cli.XXXXXX")" || return 1
    receipt_temp="$(mktemp "$BIN_DIR/.openrouter-cli-receipt.XXXXXX")" || { rm -- "$temp"; return 1; }
    if ! cp -- "$BINARY" "$temp" || ! chmod 0755 "$temp" ||
        ! printf '%s\n' "$digest" > "$receipt_temp" ||
        ! mv -fT -- "$temp" "$dest" || ! mv -fT -- "$receipt_temp" "$receipt"; then
        rm -f -- "$temp" "$receipt_temp"
        echo "installing $dest or its ownership receipt failed"; return 1
    fi
    echo "installed $dest"
}

link() {
    local target="$1"
    local link_path="$2"
    if [[ -L "$link_path" ]]; then
        if [[ "$(readlink "$link_path")" == "$target" ]]; then
            echo "ok       $link_path -> $target"
            return 0
        fi
        if [[ "$FORCE" != 1 ]]; then
            echo "refusing to change $link_path: it points to $(readlink "$link_path"); pass --force"
            return 1
        fi
        ln -sfnT "$target" "$link_path" || return 1
        echo "updated  $link_path -> $target"
        return 0
    fi
    if [[ -e "$link_path" ]]; then
        echo "refusing to replace $link_path: it is a real file or directory"
        return 1
    fi
    mkdir -p "$(dirname "$link_path")" || return 1
    ln -s "$target" "$link_path" || return 1
    echo "created  $link_path -> $target"
}

install_skill() {
    if [[ ! -f "$ROOT/skills/openrouter-cli/SKILL.md" ]]; then
        echo "missing $ROOT/skills/openrouter-cli/SKILL.md"
        return 1
    fi
    link "$ROOT/skills/openrouter-cli" "$HOME/.agents/skills/openrouter-cli" || return 1
    link "../../.agents/skills/openrouter-cli" "$HOME/.claude/skills/openrouter-cli"
}

begin() { printf '\n==== %s ====\n' "$1"; }
finish() {
    if [[ "$2" == 0 ]]; then
        printf -- '---- %s: ok\n' "$1"
        return 0
    fi
    printf -- '---- %s: FAILED\n' "$1"
    FAILED+=("$1")
    return 1
}
step() {
    local name="$1" status
    shift
    begin "$name"
    "$@"; status=$?
    finish "$name" "$status"
}
skipped() {
    printf '\n==== %s: skipped (%s) ====\n' "$1" "$2"
    FAILED+=("$1 (not run)")
}

# Wait for tee explicitly. Process-substitution logging cannot report its exit status.
run_logged() {
    local -a statuses
    "$@" 2>&1 | tee --output-error=exit -a "$LOG"
    statuses=("${PIPESTATUS[@]}")
    if [[ "${statuses[1]}" != 0 ]]; then
        echo "build.sh: logging failed" >&2
        return 1
    fi
    return "${statuses[0]}"
}

# The version in Cargo.toml is the only place it is written; the binary must report it.
manifest_version() {
    local line
    while IFS= read -r line; do
        if [[ "$line" =~ ^version[[:space:]]*=[[:space:]]*\"([0-9]+\.[0-9]+\.[0-9]+)\"$ ]]; then
            printf '%s\n' "${BASH_REMATCH[1]}"
            return 0
        fi
    done < "$ROOT/Cargo.toml"
    return 1
}

# The binary may load only the C runtime the system already has: TLS and cryptography are
# compiled in, so nothing else has to be installed beside it.
linkage_check() {
    local header dynamic segments stack deps line needed expected reported
    header="$(LC_ALL=C readelf -hW -- "$BINARY")" || return 1
    [[ "$header" == *'DYN (Position-Independent Executable file)'* ]] || {
        echo "the binary is not position independent"; return 1;
    }
    dynamic="$(LC_ALL=C readelf -dW -- "$BINARY")" || return 1
    if [[ "$dynamic" == *'(RPATH)'* || "$dynamic" == *'(RUNPATH)'* ]]; then
        echo "embedded RPATH/RUNPATH is not permitted"; return 1
    fi
    [[ "$dynamic" == *BIND_NOW* ]] || { echo "the binary is not linked with full RELRO"; return 1; }
    while IFS= read -r line; do
        [[ "$line" == *'(NEEDED)'* ]] || continue
        needed="${line#*[}"; needed="${needed%%]*}"
        case "$needed" in
        libc.so.*|libm.so.*|libgcc_s.so.*|libdl.so.*|libpthread.so.*|librt.so.*|ld-linux*.so.*) ;;
        *) echo "unexpected direct shared dependency: $needed"; return 1 ;;
        esac
    done <<< "$dynamic"
    segments="$(LC_ALL=C readelf -lW -- "$BINARY")" || return 1
    [[ "$segments" == *GNU_RELRO* ]] || { echo "the binary has no RELRO segment"; return 1; }
    # Without a GNU_STACK entry the kernel makes the stack executable.
    stack="$(grep GNU_STACK <<< "$segments")" || {
        echo "the binary does not mark its stack as non-executable"; return 1;
    }
    # The flags are the three characters after the two sizes, such as "RW " or "R E".
    [[ "$stack" =~ GNU_STACK([[:space:]]+0x[0-9a-f]+){5}[[:space:]]([R ][W ][E ]) ]] || {
        echo "the stack flags of the binary could not be read"; return 1;
    }
    [[ "${BASH_REMATCH[2]}" != *E* ]] || { echo "the binary has an executable stack"; return 1; }
    # Ignore session loader overrides: the binary must work with the normal system loader.
    deps="$(env -u LD_LIBRARY_PATH -u LD_PRELOAD ldd "$BINARY" 2>&1)" || return 1
    printf '%s\n' "$deps"
    [[ "$deps" != *'not found'* ]] || return 1
    expected="openrouter-cli $(manifest_version)" || return 1
    reported="$("$BINARY" --version)" || return 1
    printf '%s\n' "$reported"
    [[ "$reported" == "$expected" ]] || { echo "expected $expected"; return 1; }
}

format_check() { cargo fmt --check; }
# Every build step names the target, which overrides a `build.target` in the caller's Cargo
# configuration, so the binary is always written where the checks and the install read it.
lint_check() { cargo clippy --locked --target "$TARGET" --all-targets -j "$JOBS" -- -D warnings; }
# The whole suite on the debug build, which keeps overflow and debug assertions on.
debug_tests() { cargo test --locked --target "$TARGET" -j "$JOBS"; }
unit_tests() { cargo test --locked --target "$TARGET" -j "$JOBS" --lib; }
release_build() { cargo build --locked --target "$TARGET" --release -j "$JOBS"; }
# The integration suite again, this time driving the binary that will be installed.
release_binary_tests() {
    local binary="$ROOT/$BINARY"
    ORCLI_TEST_BINARY="$binary" cargo test --locked --target "$TARGET" -j "$JOBS" --test cli
}

run_checks() {
    FAILED=()
    local release_built=0
    if [[ "$FRESH" == 1 ]]; then step "discard earlier build output" cargo clean; fi
    if [[ "$CHECK" == 1 ]]; then
        step "format check" format_check
        step "clippy" lint_check
        step "tests (debug)" debug_tests
    elif [[ "$TEST" == 1 ]]; then
        step "unit tests" unit_tests
    fi
    if step "build release" release_build; then release_built=1; fi
    if [[ "$release_built" == 1 ]]; then
        if [[ "$TEST" == 1 ]]; then
            step "tests (release binary)" release_binary_tests
        fi
        step "linkage check" linkage_check
    else
        skipped "release checks" "release build failed"
    fi
    if [[ ${#FAILED[@]} != 0 ]]; then
        printf 'failed: %s\n' "${FAILED[@]}"; return 1
    fi
    echo "all selected build checks passed"
}

run_install() {
    run_binary_action install_binary || return 1
    if [[ "$INSTALL_SKILL" == 1 ]]; then install_skill || return 1; fi
    if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then echo "note: $BIN_DIR is not on PATH"; fi
}

complete_run() {
    if ! run_logged run_checks; then
        echo "build.sh: checks or logging failed; nothing installed" >&2; return 1
    fi
    if [[ "$INSTALL" == 1 ]]; then run_logged run_install || return 1; fi
}

main() {
    set -Euo pipefail
    ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || return 1
    HELP_COLUMN=22
    parse_options "$@" || return $?
    if [[ "$HELP" == 1 ]]; then usage; return; fi
    if [[ "$UNINSTALL" == 1 ]]; then uninstall; return; fi
    cd "$ROOT" || return 1
    if ! command -v cargo > /dev/null 2>&1; then
        echo "cargo was not found on PATH; install Rust from your distribution or https://rustup.rs" >&2
        return 1
    fi
    [[ -n "$JOBS" ]] || JOBS="$(nproc)"
    TARGET="$(cargo -vV | sed -n 's/^host: //p')"
    [[ -n "$TARGET" ]] || { echo "cargo did not report its host target" >&2; return 1; }
    BINARY="target/$TARGET/release/openrouter-cli"
    # Every cargo step writes under this directory, whatever the caller's environment or Cargo
    # configuration names, so the checks never judge an earlier build's binary.
    CARGO_TARGET_DIR="$ROOT/target"
    export CARGO_TARGET_DIR
    local log_dir="$ROOT/build/logs"
    mkdir -p -- "$log_dir" || return 1
    LOG="$(mktemp "$log_dir/build-$(date -u +%Y-%m-%dT%H%M%SZ)-XXXXXX.log")" || return 1
    ln -sfnT -- "${LOG##*/}" "$log_dir/latest.log" || return 1
    printf 'toolchain: %s; jobs: %s; log: %s\n' "$(cargo --version)" "$JOBS" "$LOG"
    complete_run || return 1
    echo "completed; log: $LOG"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
