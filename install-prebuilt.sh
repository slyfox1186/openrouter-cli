#!/usr/bin/env bash
set -euo pipefail

die() { printf 'build.sh: %s\n' "$*" >&2; exit 1; }

remove_binary() {
    local path
    path="$1"
    shift
    if [[ -e "$path" || -L "$path" ]]; then
        [[ -f "$path" || -L "$path" ]] || { printf 'Refusing to remove %s\n' "$path" >&2; return 1; }
        "$@" rm -- "$path" || return 1
        printf 'Removed %s\n' "$path"
    fi
}

user_dir="$HOME/.local/bin"
system_dir=/usr/local/bin
sudo_cmd=()
if (( EUID != 0 )); then sudo_cmd=(sudo --); fi
if [[ "${1:-}" == --delete ]]; then
    (( $# == 1 )) || die '--delete must be used on its own'
    status=0
    remove_binary "$user_dir/openrouter-cli" || status=1
    remove_binary "$system_dir/openrouter-cli" "${sudo_cmd[@]}" || status=1
    exit "$status"
fi

dir="$user_dir"
if (( EUID == 0 )) && [[ -n "${SUDO_UID:-}" ]]; then dir="$system_dir"; fi
global=0 custom=0 force=0 action=install
while (( $# )); do
    case "$1" in
        --global) global=1 ;;
        --bin-dir) [[ -n "${2:-}" && "$2" != -* ]] || die '--bin-dir needs a directory'; dir="$2"; custom=1; shift ;;
        --bin-dir=*) dir="${1#*=}"; [[ -n "$dir" ]] || die '--bin-dir needs a directory'; custom=1 ;;
        --force) force=1 ;;
        --no-install) [[ "$action" != uninstall ]] || die '--no-install conflicts with --uninstall'; action=verify ;;
        --uninstall) [[ "$action" != verify ]] || die '--uninstall conflicts with --no-install'; action=uninstall ;;
        -h|--help)
            cat <<'EOF'
Usage: ./build.sh [options]

Installs into ~/.local/bin/. With sudo, the default is /usr/local/bin/.

  --global       Install or uninstall in /usr/local/bin using sudo
  --bin-dir DIR  Choose another directory
  --no-install   Verify the bundled binary
  --uninstall    Remove the installed binary and receipt
  --force        Replace or remove a copy without a matching receipt
  --delete       Remove both standard copies. Use on its own.
EOF
            exit 0 ;;
        *) die "unknown option: $1" ;;
    esac
    shift
done

privilege=()
if (( global )); then
    (( ! custom )) || die '--global conflicts with --bin-dir'
    dir="$system_dir"
    privilege=("${sudo_cmd[@]}")
fi
binary="$dir/openrouter-cli"
receipt="$dir/.openrouter-cli.sha256"

if [[ "$action" != uninstall ]]; then
    bundle="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
    (cd -- "$bundle" && sha256sum -c --strict openrouter-cli.sha256)
    [[ "$action" != verify ]] || exit 0
fi

if [[ -e "$binary" || -L "$binary" ]]; then
    [[ -f "$binary" || -L "$binary" ]] || die "refusing nonregular file: $binary"
    if (( ! force )); then
        [[ -f "$binary" && ! -L "$binary" && -f "$receipt" && ! -L "$receipt" ]] ||
            die "unrecognized $binary (use --force to replace or remove it)"
        installed="$(sha256sum < "$binary")"
        grep -Fxq -- "${installed%% *}" "$receipt" ||
            die "unrecognized $binary (use --force to replace or remove it)"
    fi
fi
[[ ! -L "$receipt" && ( ! -e "$receipt" || -f "$receipt" ) ]] || die "invalid receipt: $receipt"

if [[ "$action" == uninstall ]]; then
    "${privilege[@]}" rm -f -- "$binary" "$receipt"
    printf 'Removed %s\n' "$binary"
else
    read -r digest _ < "$bundle/openrouter-cli.sha256"
    "${privilege[@]}" install -D -m 755 -T -- "$bundle/openrouter-cli" "$binary"
    printf '%s\n' "$digest" | "${privilege[@]}" tee -- "$receipt" >/dev/null
    printf 'Installed %s\n' "$binary"
fi
