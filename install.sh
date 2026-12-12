#!/usr/bin/env bash
# Linux release downloader; installs GUI + CLI + daemon via package installer.
# Inspect this script locally. Release versions and checksums come only from GitHub.
set -euo pipefail
releases='https://github.com/ZincGluxx/drcom-rs/releases'
version=latest
base_url="${DRCOM_INSTALL_BASE_URL:-}"
mirror=''
args=()
bin_dir="${XDG_BIN_HOME:-${HOME:?HOME must be set}/.local/bin}"
uninstall=0
fail() { printf 'Error: %s\n' "$*" >&2; exit 1; }
usage() {
    printf '%s\n' 'Usage: bash install.sh [--version VERSION|latest] [--mirror HTTPS_PREFIX]' \
      '                       [--no-mirror] [--autostart|--no-autostart]' \
      '                       [--bin-dir PATH] [--no-modify-path] [--uninstall]' \
      'Default: latest non-prerelease on GitHub. No third-party mirror is used by default.' \
      'DRCOM_INSTALL_BASE_URL can provide a fallback archive directory with --version.' \
      'An official GitHub SHA256 checksum is required. Account data is retained.'
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) [ "$#" -ge 2 ] || fail '--version needs a value'; version="${2#v}"; shift 2 ;;
        --mirror) [ "$#" -ge 2 ] || fail '--mirror needs a prefix'; mirror="${2%/}"; shift 2 ;;
        --no-mirror) mirror=''; base_url=''; shift ;;
        --bin-dir) [ "$#" -ge 2 ] || fail '--bin-dir needs a path'; bin_dir="$2"; args+=("$1" "$2"); shift 2 ;;
        --autostart|--no-autostart|--no-modify-path) args+=("$1"); shift ;;
        --uninstall) uninstall=1; shift ;;
        --yes|-y) shift ;;
        --help|-h) usage; exit 0 ;;
        *) fail "Unknown option: $1" ;;
    esac
done
[ "$(uname -s)" = Linux ] || fail 'This installer supports Linux only'
machine="$(uname -m)"
case "$machine" in
    x86_64) asset_arch=x86_64 ;;
    aarch64|arm64) asset_arch=aarch64 ;;
    *) fail 'Only Linux x86_64 and aarch64 release assets are provided' ;;
esac
case "$bin_dir" in /*) ;; *) fail '--bin-dir must be absolute' ;; esac
bin_dir="${bin_dir%/}"
[ -n "$bin_dir" ] || fail 'Refusing to install into /'
if [ "$uninstall" = 1 ]; then
    data="${XDG_DATA_HOME:-$HOME/.local/share}"
    config="${XDG_CONFIG_HOME:-$HOME/.config}"
    # Only explicit installed files; never remove account data or arbitrary trees.
    rm -f -- "$bin_dir/drcom-campus" "$bin_dir/drcom-cli" "$bin_dir/drcom-daemon" \
      "$bin_dir/drcom-campus.build-info.json" \
      "$data/applications/drcom-campus.desktop" \
      "$data/icons/hicolor/128x128/apps/drcom-campus.png" \
      "$config/autostart/drcom-campus.desktop"
    printf 'Programs removed; account data retained under %s/drcom-campus\n' "$data"
    exit 0
fi
for tool in curl tar mktemp; do command -v "$tool" >/dev/null || fail "Missing tool: $tool"; done
if command -v sha256sum >/dev/null 2>&1; then
    hash_command=sha256sum
elif command -v shasum >/dev/null 2>&1; then
    hash_command=shasum
else
    fail 'Install sha256sum (coreutils) or shasum; refusing an unchecked download'
fi
if [ -n "$base_url" ]; then
    [ "$version" != latest ] || fail 'Custom asset directories require --version'
    [[ "$base_url" =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?(/[a-zA-Z0-9._/-]+)?$ ]] || fail 'Invalid HTTPS directory'
    [ -z "$mirror" ] || fail 'Choose either an asset directory or a mirror'
fi
if [ -n "$mirror" ]; then
    [[ "$mirror" =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?$ ]] || fail 'Mirror must be an HTTPS origin without credentials'
fi
fetch() {
    curl -q -fLsS --proto '=https' --proto-redir '=https' --max-redirs 6 \
      --connect-timeout 5 --speed-limit 1 --speed-time 30 "$@"
}
if [ "$version" = latest ]; then
    effective="$(fetch --max-time 15 --head -o /dev/null -w '%{url_effective}' "$releases/latest")" \
      || fail 'Cannot resolve the latest GitHub release'
    case "$effective" in
        "$releases/tag/v"*) version="${effective#"$releases/tag/v"}" ;;
        *) fail 'Unexpected GitHub release location' ;;
    esac
fi
[[ "$version" =~ ^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$ ]] || fail 'Expected a stable version or latest'
temp="$(mktemp -d "${TMPDIR:-/tmp}/drcom-install.XXXXXXXX")"
if [ -z "$temp" ] || [ ! -d "$temp" ]; then
    fail 'Cannot create temporary directory'
fi
trap 'rm -rf -- "$temp"' EXIT
stem="drcom-campus-linux-$asset_arch-v$version"
asset="$stem.tar.gz"
url="$releases/download/v$version/$asset"
# Never ask a fallback to vouch for the archive it serves.
fetch --max-time 15 --max-filesize 4096 --output "$temp/checksum" "$url.sha256" \
  || fail 'Cannot retrieve the official GitHub SHA256 checksum'
[ "$(wc -c <"$temp/checksum")" -le 4096 ] || fail 'Oversized checksum file'
mapfile -t checksums <"$temp/checksum"
[ "${#checksums[@]}" -eq 1 ] || fail 'Expected a single GitHub checksum'
read -r expected filename <<<"${checksums[0]}"
[[ "$expected" =~ ^[0-9a-fA-F]{64}$ ]] || fail 'Invalid SHA256 digest'
[ "$filename" = "$asset" ] || fail 'Unexpected filename in GitHub checksum'
sources=("$url")
if [ -n "$mirror" ]; then sources+=("$mirror/$url"); fi
if [ -n "$base_url" ]; then sources+=("${base_url%/}/$asset"); fi
printf 'Downloading DrCom Campus v%s (Linux %s)\n' "$version" "$asset_arch"
verified=0
for source in "${sources[@]}"; do
    fetch --max-time 300 --max-filesize 536870912 --output "$temp/$asset" "$source" || continue
    if [ "$hash_command" = sha256sum ]; then actual="$(sha256sum "$temp/$asset")"
    else actual="$(shasum -a 256 "$temp/$asset")"; fi
    if [ "${actual%% *}" = "${expected,,}" ]; then verified=1; break; fi
done
[ "$verified" = 1 ] || fail 'Download or SHA256 verification failed'
printf 'SHA256 verified.\n'
# Check member paths before extraction. Official packages contain regular files
# and directories only; reject links/devices as well as traversal paths.
tar -tzf "$temp/$asset" >"$temp/members"
while IFS= read -r member; do
    case "$member" in "$stem"|"$stem/"*) ;; *) fail "Unsafe archive member: $member" ;; esac
    case "/$member/" in *'/../'*|*'/./'*) fail "Unsafe archive member: $member" ;; esac
done <"$temp/members"
tar -tvzf "$temp/$asset" >"$temp/member-types"
if grep -Ev '^[-d]' "$temp/member-types" >/dev/null; then
    fail 'Archive contains unsupported links/devices'
fi
tar -xzf "$temp/$asset" --no-same-owner -C "$temp"
[ -f "$temp/$stem/install.sh" ] || fail 'Missing package installer'
bash "$temp/$stem/install.sh" "${args[@]}"
