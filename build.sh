#!/usr/bin/env bash
# Linux, Bash 4.4+, GNU utilities, util-linux flock, binutils, and Cargo.
# Checks and their logger must finish successfully before installation starts.

fail() {
    printf 'build.sh: %s\n' "$*" >&2
    return 1
}

require_commands() {
    local command missing
    missing=0
    for command in "$@"; do
        command -v "$command" >/dev/null 2>&1 || {
            fail "required command not found: $command"
            missing=1
        }
    done
    return "$missing"
}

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
    local short long metavar plain styled line padding
    short="$1" long="$2" metavar="$3"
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
    padding=$((HELP_COLUMN - ${#plain}))
    (( padding > 0 )) || padding=1
    printf '  %s%*s%s\n' "$styled" "$padding" '' "$1"
    shift
    for line in "$@"; do
        printf '  %*s%s\n' "$HELP_COLUMN" '' "$line"
    done
}

usage() {
    local title header literal placeholder reset
    title="" header="" literal="" placeholder="" reset=""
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
    help_row "" --check "" "Run tests, formatting checks and Clippy;" \
        "treat Clippy's compiler and lint warnings as errors"
    help_row "" --force "" "Replace/remove an unrecognized binary or skill symlink;" \
        "never replace real skill files or directories"
    help_row "" --bin-dir DIR "Binary directory (default ~/.local/bin)" \
        "With sudo, the default is /usr/local/bin"
    help_row "" --global "" "Use sudo to install or remove the binary in /usr/local/bin"
    help_row "" --with-skills "" "Also install the optional agent skill links"
    help_row "" --no-skill "" "With --uninstall, leave all skill links in place"
    help_row "" --no-install "" "Run the selected checks and build; install nothing"
    help_row "" --uninstall "" "Remove owned binary and skill links without building"
    help_row "" --delete "" "Delete openrouter-cli from ~/.local/bin and /usr/local/bin" \
        "if present. Use this option on its own."
    help_row "" --fresh "" "Discard earlier build output and build from scratch"
    help_row "" --jobs N "Parallel build jobs (default: number of CPUs)"
    help_row -h --help "" "Show this help and exit"
    printf '\n%s\n' "${header}LOGS${reset}"
    printf '  %s\n' "Each build: build/logs/build-<UTC time>-<unique>.log" "Newest build: build/logs/latest.log"
    printf '\n%s\n' "Requires Linux, Bash 4.4+, GNU utilities, flock, binutils and Cargo." \
        "--check also requires rustfmt and Clippy. Uninstall does not require Cargo."
}

usage_error() {
    printf 'build.sh: %s (see --help)\n' "$1" >&2
    return 2
}

parse_options() {
    FORCE=0 BIN_DIR="" INSTALL_SKILL=0 REMOVE_SKILL=1
    INSTALL=1 TEST=0 CHECK=0 FRESH=0 JOBS="" UNINSTALL=0 HELP=0 GLOBAL=0 DELETE=0
    local build_option no_skill custom_bin_dir option_count
    build_option="" no_skill=0 custom_bin_dir=0 option_count=$#
    while [[ $# -gt 0 ]]; do
        case "$1" in
        --force) FORCE=1 ;;
        --global) GLOBAL=1 ;;
        --bin-dir)
            if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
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
        --delete) DELETE=1 ;;
        --test) TEST=1; build_option="$1" ;;
        --check) CHECK=1; build_option="$1" ;;
        --fresh) FRESH=1; build_option="$1" ;;
        --jobs)
            [[ $# -ge 2 && "$2" =~ ^[1-9][0-9]*$ ]] || {
                usage_error "--jobs must be a positive whole number"; return 2;
            }
            JOBS="$2"; build_option="$1"; shift ;;
        --jobs=*)
            JOBS="${1#*=}"; build_option="--jobs"
            [[ "$JOBS" =~ ^[1-9][0-9]*$ ]] || {
                usage_error "--jobs must be a positive whole number"; return 2;
            } ;;
        --gcc|--list-compilers|--portable)
            usage_error "$1 was removed in 0.1.15: the build needs only Cargo and adds no CPU-specific options"
            return 2 ;;
        -h|--help) HELP=1 ;;
        *) usage_error "unknown option: $1"; return 2 ;;
        esac
        shift
    done
    [[ "$HELP" == 0 ]] || return 0
    if [[ "$DELETE" == 1 ]]; then
        [[ "$option_count" == 1 ]] || { usage_error "--delete must be used on its own"; return 2; }
        [[ "${HOME:-}" == /* ]] || { usage_error "HOME must be an absolute path for --delete"; return 2; }
        return 0
    fi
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
    if [[ "$INSTALL_SKILL" == 1 && "$INSTALL" == 0 ]]; then
        usage_error "--with-skills cannot be combined with --no-install"; return 2
    fi
    if [[ -z "$BIN_DIR" && "$EUID" == 0 && -n "${SUDO_UID:-}" ]]; then
        BIN_DIR=/usr/local/bin
    fi
    if [[ "$INSTALL_SKILL" == 1 || ( "$UNINSTALL" == 1 && "$REMOVE_SKILL" == 1 ) ||
          ( -z "$BIN_DIR" && ( "$INSTALL" == 1 || "$UNINSTALL" == 1 ) ) ]]; then
        [[ "${HOME:-}" == /* ]] || {
            usage_error "HOME must be an absolute path for home-based installation or skills"; return 2;
        }
    fi
    [[ -n "$BIN_DIR" ]] || BIN_DIR="${HOME:-}/.local/bin"
    if [[ "$CHECK" == 1 ]]; then TEST=1; fi
    if [[ "$BIN_DIR" != /* ]]; then BIN_DIR="$PWD/$BIN_DIR"; fi
}

visible() {
    local dir
    dir="$(readlink -m -- "$1")" || return 1
    while [[ ! -e "$dir" ]]; do
        [[ ! -L "$dir" && "$dir" != / ]] || return 1
        dir="${dir%/*}"
        [[ -n "$dir" ]] || dir=/
    done
    [[ -d "$dir" && -x "$dir" ]]
}

binary_digest() {
    local line
    # Hash stdin so unusual filenames cannot trigger sha256sum's escaping format.
    line="$(sha256sum < "$1")" || return 1
    printf '%s\n' "${line%% *}"
}

owned_binary() {
    local path receipt recorded actual target matched count
    path="$1" receipt="$BIN_DIR/.openrouter-cli.sha256" matched=0 count=0
    if [[ -L "$path" ]]; then
        # A link someone made into this project's own build output is theirs to replace: the
        # C++ layout of 0.1.14 and earlier, or Cargo's. The script itself installs a copy.
        target="$(readlink -m -- "$path")" || return 1
        [[ "$target" == "$ROOT"/build/release-clang-*/openrouter-cli ||
            "$target" == "$ROOT"/target/release/openrouter-cli ||
            "$target" == "$ROOT"/target/*/release/openrouter-cli ]]
        return
    fi
    [[ -f "$path" ]] || return 1
    if [[ -f "$receipt" && ! -L "$receipt" ]]; then
        actual="$(binary_digest "$path")" || return 1
        while IFS= read -r recorded || [[ -n "$recorded" ]]; do
            count=$((count + 1))
            [[ "$count" -le 2 && "$recorded" =~ ^[0-9a-f]{64}$ ]] || return 1
            [[ "$recorded" != "$actual" ]] || matched=1
        done < "$receipt"
        [[ "$matched" == 0 ]] || return 0
    fi
    [[ -n "${BINARY:-}" && -f "$BINARY" ]] && cmp -s -- "$BINARY" "$path"
}

same_target() {
    local actual expected
    actual="$(readlink -m -- "$1")" || return 1
    expected="$(readlink -m -- "$2")" || return 1
    [[ "$actual" == "$expected" ]]
}

check_binary_paths() {
    local dest receipt
    dest="$BIN_DIR/openrouter-cli" receipt="$BIN_DIR/.openrouter-cli.sha256"
    visible "$BIN_DIR" || { fail "cannot inspect binary directory: $BIN_DIR"; return 1; }
    if [[ -e "$dest" && ! -L "$dest" && ! -f "$dest" ]]; then
        fail "refusing nonregular binary destination: $dest"; return 1
    fi
    if [[ -e "$receipt" || -L "$receipt" ]]; then
        [[ -f "$receipt" && ! -L "$receipt" ]] || {
            fail "refusing unsafe install receipt: $receipt"; return 1;
        }
    fi
}

remove_installed() {
    local path kind expected owned
    path="$1" kind="$2" expected="${3:-}" owned=0
    if [[ ! -e "$path" && ! -L "$path" ]]; then
        visible "${path%/*}" || { echo "cannot inspect $path"; return 1; }
        echo "absent   $path"; return 0
    fi
    if [[ "$kind" == skill ]]; then
        [[ -L "$path" ]] || { echo "refusing to remove real skill file or directory: $path"; return 1; }
        same_target "$path" "$expected" && owned=1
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
    local receipt
    receipt="$BIN_DIR/.openrouter-cli.sha256"
    check_binary_paths || return 1
    remove_installed "$BIN_DIR/openrouter-cli" binary || return 1
    if [[ -e "$receipt" || -L "$receipt" ]]; then
        [[ -f "$receipt" && ! -L "$receipt" ]] || { echo "refusing unsafe install receipt: $receipt"; return 1; }
        rm -- "$receipt" || return 1
    fi
}

# Lock the destination directory too: different checkouts can install to the same place.
locked_binary_action() (
    local action lock_fd
    action="$1"
    check_binary_paths || return 1
    if [[ "$action" == uninstall_binary && ! -d "$BIN_DIR" ]]; then
        printf 'absent   %s\n' "$BIN_DIR/openrouter-cli"
        return 0
    fi
    mkdir -p -- "$BIN_DIR" || return 1
    exec {lock_fd}< "$BIN_DIR" || return 1
    flock -n "$lock_fd" || { fail "another installer is using $BIN_DIR"; return 1; }
    "$action"
)

run_binary_action() {
    if [[ "$GLOBAL" == 1 && "$EUID" != 0 ]]; then
        sudo -- /bin/bash -c '
            set -uo pipefail
            source "$1" || exit 1
            ROOT="$2" BIN_DIR="$3" BINARY="$4" FORCE="$5"
            locked_binary_action "$6"
        ' openrouter-cli-global "$SCRIPT" "$ROOT" "$BIN_DIR" "${BINARY:-}" "$FORCE" "$1"
    else
        locked_binary_action "$1"
    fi
}

uninstall() {
    local status
    status=0
    run_binary_action uninstall_binary || status=1
    if [[ "$REMOVE_SKILL" == 1 ]]; then
        remove_installed "$HOME/.claude/skills/openrouter-cli" skill "$HOME/.codex/skills/openrouter-cli" || status=1
        remove_installed "$HOME/.codex/skills/openrouter-cli" skill "$ROOT/skills/openrouter-cli" || status=1
    fi
    return "$status"
}

delete_binaries() {
    local path status
    status=0
    for path in "$1" "$2"; do
        if ! visible "${path%/*}"; then
            fail "cannot inspect binary path: $path"
        elif [[ ! -e "$path" && ! -L "$path" ]]; then
            continue
        elif [[ ! -L "$path" && ! -f "$path" ]]; then
            fail "refusing nonregular binary path: $path"
        elif [[ "$path" == "$2" && "$EUID" != 0 ]]; then
            if sudo -- rm -- "$path"; then
                printf 'removed  %s\n' "$path"
                continue
            fi
        elif rm -- "$path"; then
            printf 'removed  %s\n' "$path"
            continue
        fi
        status=1
    done
    return "$status"
}

install_binary() (
    local dest receipt stage digest previous
    dest="$BIN_DIR/openrouter-cli" receipt="$BIN_DIR/.openrouter-cli.sha256" previous=""
    check_binary_paths || return 1
    if [[ -e "$dest" || -L "$dest" ]]; then
        if ! owned_binary "$dest" && [[ "$FORCE" != 1 ]]; then
            echo "refusing unrecognized $dest; pass --force"; return 1
        fi
    fi
    stage="$(mktemp -d "$BIN_DIR/.openrouter-cli.XXXXXX")" || return 1
    trap 'rm -rf -- "$stage"' EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    cp -- "$BINARY" "$stage/binary" && chmod 0755 "$stage/binary" || return 1
    digest="$(binary_digest "$stage/binary")" || return 1
    if [[ -f "$dest" && ! -L "$dest" ]]; then
        previous="$(binary_digest "$dest")" || return 1
    fi
    printf '%s\n' "$digest" > "$stage/receipt" || return 1
    if [[ -n "$previous" && "$previous" != "$digest" ]]; then
        printf '%s\n' "$previous" >> "$stage/receipt" || return 1
    fi
    chmod 0644 "$stage/receipt" || return 1
    # Record both possible contents before replacing the executable. An interruption
    # between these same-filesystem renames leaves the remaining binary recognizable.
    if ! mv -fT -- "$stage/receipt" "$receipt" ||
        ! mv -fT -- "$stage/binary" "$dest"; then
        fail "installation failed: $dest"
        return 1
    fi
    printf 'installed %s\n' "$dest"
)

check_skill_link() {
    local target path
    target="$1" path="$2"
    visible "${path%/*}" || { fail "cannot inspect skill destination: $path"; return 1; }
    if [[ -L "$path" ]]; then
        same_target "$path" "$target" || [[ "$FORCE" == 1 ]] || {
            fail "refusing to change $path; pass --force"; return 1;
        }
    elif [[ -e "$path" ]]; then
        fail "refusing to replace real skill file or directory: $path"; return 1
    fi
}

check_skills() {
    [[ -f "$ROOT/skills/openrouter-cli/SKILL.md" ]] || {
        fail "missing $ROOT/skills/openrouter-cli/SKILL.md"; return 1;
    }
    check_skill_link "$ROOT/skills/openrouter-cli" "$HOME/.codex/skills/openrouter-cli" &&
        check_skill_link "$HOME/.codex/skills/openrouter-cli" "$HOME/.claude/skills/openrouter-cli"
}

link() {
    local target link_path expected
    target="$1" link_path="$2"
    expected="$target"
    [[ "$expected" == /* ]] || expected="${link_path%/*}/$expected"
    check_skill_link "$expected" "$link_path" || return 1
    if [[ -L "$link_path" ]]; then
        if same_target "$link_path" "$expected"; then
            echo "ok       $link_path -> $target"
            return 0
        fi
        if [[ "$FORCE" != 1 ]]; then
            echo "refusing to change $link_path: it points to $(readlink "$link_path"); pass --force"
            return 1
        fi
        ln -sfT -- "$target" "$link_path" || return 1
        echo "updated  $link_path -> $target"
        return 0
    fi
    if [[ -e "$link_path" ]]; then
        echo "refusing to replace $link_path: it is a real file or directory"
        return 1
    fi
    mkdir -p -- "${link_path%/*}" || return 1
    ln -sT -- "$target" "$link_path" || return 1
    echo "created  $link_path -> $target"
}

install_skill() {
    check_skills || return 1
    link "$ROOT/skills/openrouter-cli" "$HOME/.codex/skills/openrouter-cli" || return 1
    link "../../.codex/skills/openrouter-cli" "$HOME/.claude/skills/openrouter-cli"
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
    local name status
    name="$1"
    shift
    begin "$name"
    if "$@"; then status=0; else status=$?; fi
    finish "$name" "$status"
}
skipped() {
    printf '\n==== %s: skipped (%s) ====\n' "$1" "$2"
    FAILED+=("$1 (not run)")
}

# Wait for tee explicitly. Process-substitution logging cannot report its exit status.
run_logged() {
    local -a statuses=()
    "$@" 2>&1 | tee --output-error=exit -a -- "$LOG"
    statuses=("${PIPESTATUS[@]}")
    if [[ "${statuses[1]}" != 0 ]]; then
        echo "build.sh: logging failed" >&2
        return 1
    fi
    return "${statuses[0]}"
}

# Let Cargo resolve the version, including workspace inheritance and prereleases.
manifest_version() {
    local package_id version
    package_id="$(cargo pkgid --manifest-path "$ROOT/Cargo.toml" --locked --offline)" || return 1
    version="${package_id##*#}"
    version="${version##*@}"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]] || {
        fail "cannot determine package version from: $package_id"; return 1;
    }
    printf '%s\n' "$version"
}

normal_loader() (
    unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT LD_DEBUG LD_DEBUG_OUTPUT \
        LD_BIND_NOW LD_BIND_NOT LD_TRACE_LOADED_OBJECTS
    LC_ALL=C
    export LC_ALL
    "$@"
)

# The binary may load only the C runtime the system already has: TLS and cryptography are
# compiled in, so nothing else has to be installed beside it.
linkage_check() {
    local header dynamic segments stack deps line needed expected reported status bind_now
    stack="" bind_now=0
    header="$(LC_ALL=C readelf -hW -- "$BINARY")" || return 1
    [[ "$header" =~ Type:[[:space:]]+DYN([[:space:]]|$) ]] || {
        echo "the binary is not position independent"; return 1;
    }
    dynamic="$(LC_ALL=C readelf -dW -- "$BINARY")" || return 1
    if [[ "$dynamic" == *'(RPATH)'* || "$dynamic" == *'(RUNPATH)'* ]]; then
        echo "embedded RPATH/RUNPATH is not permitted"; return 1
    fi
    while IFS= read -r line; do
        if [[ "$line" == *BIND_NOW* ||
              ( "$line" == *'(FLAGS_1)'* && "$line" =~ (^|[[:space:]])NOW($|[[:space:]]) ) ]]; then
            bind_now=1
        fi
        [[ "$line" == *'(NEEDED)'* ]] || continue
        needed="${line#*[}"; needed="${needed%%]*}"
        case "$needed" in
        libc.so.*|libm.so.*|libgcc_s.so.*|libdl.so.*|libpthread.so.*|librt.so.*|ld-linux*.so.*) ;;
        *) echo "unexpected direct shared dependency: $needed"; return 1 ;;
        esac
    done <<< "$dynamic"
    [[ "$bind_now" == 1 ]] || { echo "the binary does not enable immediate binding"; return 1; }
    segments="$(LC_ALL=C readelf -lW -- "$BINARY")" || return 1
    [[ "$segments" == *GNU_RELRO* ]] || { echo "the binary has no RELRO segment"; return 1; }
    [[ "$segments" == *INTERP* ]] || { echo "the binary has no program interpreter"; return 1; }
    # Require an explicit non-executable stack marking.
    while IFS= read -r line; do
        [[ "$line" != *GNU_STACK* ]] || stack="$line"
    done <<< "$segments"
    # The flags are the three characters after the two sizes, such as "RW " or "R E".
    [[ "$stack" =~ GNU_STACK([[:space:]]+0x[0-9a-f]+){5}[[:space:]]([R ][W ][E ]) ]] || {
        echo "the stack flags of the binary could not be read"; return 1;
    }
    [[ "${BASH_REMATCH[2]}" != *E* ]] || { echo "the binary has an executable stack"; return 1; }
    # Ignore session loader overrides: the binary must work with the normal system loader.
    if deps="$(normal_loader ldd "$BINARY" 2>&1)"; then status=0; else status=$?; fi
    printf '%s\n' "$deps"
    [[ "$status" == 0 && "$deps" != *'not found'* ]] || return 1
    expected="openrouter-cli $(manifest_version)" || return 1
    reported="$(normal_loader "$BINARY" --version)" || return 1
    printf '%s\n' "$reported"
    [[ "$reported" == "$expected" ]] || { echo "expected $expected"; return 1; }
}

format_check() { cargo fmt --manifest-path "$ROOT/Cargo.toml" --check; }
# Every build step names the target, which overrides a `build.target` in the caller's Cargo
# configuration, so the binary is always written where the checks and the install read it.
lint_check() { cargo clippy "${CARGO_ARGS[@]}" --all-targets -- -D warnings; }
# The whole suite on the debug build, which keeps overflow and debug assertions on.
debug_tests() { cargo test "${CARGO_ARGS[@]}"; }
release_build() {
    cargo build "${CARGO_ARGS[@]}" --release --bin openrouter-cli || return 1
    local built
    built="$CARGO_TARGET_DIR/$TARGET/release/openrouter-cli"
    [[ -f "$built" && -x "$built" ]] || { fail "missing executable: $built"; return 1; }
    # Tests, ELF checks and installation all use this private copy.
    cp -- "$built" "$BINARY" && chmod 0755 "$BINARY"
}
# The integration suite again, this time driving the binary that will be installed.
release_binary_tests() {
    ORCLI_TEST_BINARY="$BINARY" cargo test "${CARGO_ARGS[@]}" --test cli
}

run_checks() {
    FAILED=()
    local release_built
    release_built=0
    printf 'toolchain: %s; target: %s; jobs: %s\nlog: %s\n' "$CARGO_VERSION" "$TARGET" "$JOBS" "$LOG"
    if [[ "$FRESH" == 1 ]]; then
        step "discard earlier build output" cargo clean --manifest-path "$ROOT/Cargo.toml" || return 1
    fi
    if [[ "$CHECK" == 1 ]]; then
        step "format check" format_check
        step "clippy" lint_check
    fi
    if [[ "$TEST" == 1 ]]; then step "tests (debug)" debug_tests; fi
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
    if [[ "$INSTALL_SKILL" == 1 ]]; then check_skills || return 1; fi
    run_binary_action install_binary || return 1
    if [[ "$INSTALL_SKILL" == 1 ]]; then install_skill || return 1; fi
    if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then echo "note: $BIN_DIR is not on PATH"; fi
}

complete_run() {
    if ! run_logged run_checks; then
        echo "build.sh: checks or logging failed; nothing installed" >&2; return 1
    fi
    if [[ "$INSTALL" == 1 ]]; then
        run_logged run_install || {
            fail "installation or its logging failed; some changes may already be complete"; return 1;
        }
    fi
}

main() (
    # Explicit checks preserve failure aggregation; errexit is deliberately disabled.
    set +e
    set -uo pipefail
    HELP_COLUMN=22
    parse_options "$@" || return $?
    if [[ "$HELP" == 1 ]]; then usage; return; fi
    (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )) || {
        fail "Bash 4.4 or newer is required"; return 1;
    }
    [[ "$OSTYPE" == linux* ]] || { fail "this script requires Linux and GNU utilities"; return 1; }
    if [[ "$DELETE" == 1 ]]; then
        require_commands readlink rm || return 1
        delete_binaries "$HOME/.local/bin/openrouter-cli" /usr/local/bin/openrouter-cli
        return
    fi
    require_commands readlink sha256sum cmp mkdir rm flock || return 1
    SCRIPT="$(readlink -f -- "${BASH_SOURCE[0]}")" || return 1
    ROOT="${SCRIPT%/*}"
    BIN_DIR="$(readlink -m -- "$BIN_DIR")" || return 1
    if [[ "$GLOBAL" == 1 && "$EUID" != 0 && ( "$INSTALL" == 1 || "$UNINSTALL" == 1 ) ]]; then
        require_commands sudo || return 1
    fi
    if [[ "$UNINSTALL" == 1 ]]; then uninstall; return; fi
    require_commands cargo nproc readelf ldd cp chmod mv mktemp tee date ln || return 1
    [[ -f "$ROOT/Cargo.toml" ]] || { fail "missing $ROOT/Cargo.toml"; return 1; }
    CDPATH='' cd -- "$ROOT" || return 1
    if [[ "$INSTALL_SKILL" == 1 ]]; then check_skills || return 1; fi
    if [[ "$INSTALL" == 1 && "$GLOBAL" == 0 ]]; then check_binary_paths || return 1; fi
    if [[ -z "$JOBS" ]]; then JOBS="$(nproc)" || return 1; fi
    [[ "$JOBS" =~ ^[1-9][0-9]*$ ]] || { fail "cannot determine build job count"; return 1; }
    local toolchain line build_lock log_dir lock_path build_stage
    toolchain="$(cargo -vV)" || return 1
    CARGO_VERSION="${toolchain%%$'\n'*}"
    TARGET=""
    while IFS= read -r line; do
        [[ "$line" != 'host: '* ]] || TARGET="${line#host: }"
    done <<< "$toolchain"
    [[ "$TARGET" =~ ^[A-Za-z0-9_]+(-[A-Za-z0-9_]+)+$ ]] || {
        fail "cargo did not report a valid host target"; return 1;
    }
    CARGO_ARGS=(--manifest-path "$ROOT/Cargo.toml" --locked --target "$TARGET" --jobs "$JOBS")
    # Every cargo step writes under this directory, whatever the caller's environment or Cargo
    # configuration names, so the checks never judge an earlier build's binary.
    CARGO_TARGET_DIR="$ROOT/target"
    export CARGO_TARGET_DIR
    CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR"
    export CARGO_BUILD_BUILD_DIR
    log_dir="$ROOT/build/logs"
    mkdir -p -- "$log_dir" || return 1
    # Keep this lock outside target/, which --fresh removes. Never unlink a lock file.
    lock_path="$ROOT/build/.build.lock"
    [[ ! -L "$lock_path" && ( ! -e "$lock_path" || -f "$lock_path" ) ]] || {
        fail "unsafe build lock: $lock_path"; return 1;
    }
    exec {build_lock}>> "$lock_path" || return 1
    flock -n "$build_lock" || { fail "another build is running in $ROOT"; return 1; }
    build_stage="$(mktemp -d "$ROOT/build/.build.XXXXXX")" || return 1
    trap 'rm -rf -- "$build_stage"' EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    BINARY="$build_stage/openrouter-cli"
    LOG="$(mktemp "$log_dir/build-$(date -u +%Y-%m-%dT%H%M%SZ)-XXXXXX.log")" || return 1
    ln -sfnT -- "${LOG##*/}" "$log_dir/latest.log" || return 1
    complete_run || return 1
    echo "completed; log: $LOG"
)

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
