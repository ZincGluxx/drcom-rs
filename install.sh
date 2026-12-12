#!/usr/bin/env bash
# Linux release downloader; installs GUI + CLI + daemon via package installer.
# Inspect this script locally. v1.6+ requires Ed25519, size and SHA256 verification.
set -euo pipefail
repo='ZincGluxx/drcom-rs'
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
      'DRCOM_INSTALL_BASE_URL can point to an asset directory (requires --version).' \
      'Stable v1.6+ requires Python 3 and OpenSSL 3 to verify the Ed25519 signature.' \
      'Explicit older versions rely on SHA256 alone. Account data is retained.'
}
while [ "$#" -gt 0 ]; do
    case "$1" in
        --version) [ "$#" -ge 2 ] || fail '--version needs a value'; version="${2#v}"; shift 2 ;;
        --mirror) [ "$#" -ge 2 ] || fail '--mirror needs a prefix'; mirror="${2%/}"; shift 2 ;;
        --no-mirror) mirror=''; shift ;;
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
# This is the raw Ed25519 public key (base64). Release CI checks it against
# the key compiled into the desktop and CLI binaries. Never trust a download
# or a runtime environment variable as the source of this key.
release_key_b64=''
if [ -n "$base_url" ]; then
    [ "$version" != latest ] || fail 'Custom asset directories require --version'
    [[ "$base_url" =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?(/[a-zA-Z0-9._/-]+)?$ ]] || fail 'Invalid HTTPS directory'
    [ -z "$mirror" ] || fail 'Choose either an asset directory or a mirror'
fi
if [ -n "$mirror" ]; then
    [[ "$mirror" =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?$ ]] || fail 'Mirror must be an HTTPS origin without credentials'
fi
legacy=0
if [ "$version" != latest ]; then
    [[ "$version" =~ ^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$ ]] || fail 'Expected a stable version or latest'
    if (( BASH_REMATCH[1] == 0 || (BASH_REMATCH[1] == 1 && BASH_REMATCH[2] < 6) )); then
        legacy=1
        printf 'Warning: explicit legacy version, no signed manifest. Verifying SHA256 only.\n' >&2
    fi
fi
temp="$(mktemp -d "${TMPDIR:-/tmp}/drcom-install.XXXXXXXX")"
if [ -z "$temp" ] || [ ! -d "$temp" ]; then
    fail 'Cannot create temporary directory'
fi
trap 'rm -rf -- "$temp"' EXIT
fetch() {
    local url="$1" output="$2" limit="$3"
    if [ -n "$base_url" ]; then url="${base_url%/}/${url##*/}"
    elif [ -n "$prefix" ]; then url="$prefix/$url"
    fi
    curl -q -fLsS --proto '=https' --proto-redir '=https' --max-redirs 6 \
      --connect-timeout 5 --max-time 300 --speed-limit 1 --speed-time 30 --max-filesize "$limit" --output "$output" "$url"
}
verify_manifest() {
    python3 -I - "$temp" "$release_key_b64" "$repo" "$version" "$asset_arch" <<'PY'
import base64, datetime, json, pathlib, re, subprocess, sys

directory, encoded, repo, version, arch = sys.argv[1:]
root = pathlib.Path(directory)
raw = (root / "manifest").read_bytes()
if len(raw) > 1024 * 1024:
    sys.exit("Manifest too large")
meta = json.loads(raw)
if type(meta["schema"]) is not int or meta["schema"] != 1 or meta["key_id"] != "release-2026-01":
    sys.exit("Unknown schema or key")
key = base64.b64decode(encoded, validate=True)
if len(key) != 32 or not any(key):
    sys.exit("Release key unavailable")
(root / "key").write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
payload = base64.b64decode(meta["payload"], validate=True)
(root / "payload").write_bytes(payload)
(root / "signature").write_bytes(base64.b64decode(meta["signature"], validate=True))
subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                "-inkey", str(root/"key"), "-in", str(root/"payload"),
                "-sigfile", str(root/"signature")], check=True, stdout=subprocess.DEVNULL)
data = json.loads(payload)
datetime.datetime.strptime(data["published_at"], "%Y-%m-%dT%H:%M:%SZ")
v = data["version"]
if (data["repository"] != repo or data["channel"] != "stable" or
        not re.fullmatch(r"[a-f0-9]{40}", data["revision"]) or
        not re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", v) or
        tuple(map(int, v.split("."))) < (1, 6, 0) or version not in ("latest", v)):
    sys.exit("Wrong repository, version or release channel")
if len(data["assets"]) != 17 or len({a["filename"] for a in data["assets"]}) != 17:
    sys.exit("Invalid release asset set")
asset, = [a for a in data["assets"] if a["target"] == arch + "-unknown-linux-gnu" and a["kind"] == "tar_gz"]
if (asset["filename"] != f"drcom-campus-linux-{arch}-v{v}.tar.gz" or
        not re.fullmatch("[a-f0-9]{64}", asset["sha256"]) or
        type(asset["size"]) is not int or not 0 < asset["size"] <= 512 * 1024 * 1024):
    sys.exit("Invalid release asset")
print(v, asset["sha256"], asset["size"])
PY
}
sources=('')
if [ -n "$mirror" ]; then sources+=("$mirror"); fi
if [ "$legacy" = 0 ]; then
    [ -n "$release_key_b64" ] || fail 'This development script has no pinned public key. Use the official signed release script.'
    for tool in python3 openssl; do command -v "$tool" >/dev/null || fail "Missing tool: $tool"; done
    manifest="https://github.com/$repo/releases/download/v$version/update-v1.json"
    if [ "$version" = latest ]; then manifest="https://github.com/$repo/releases/latest/download/update-v1.json"; fi
    verified=0
    for prefix in "${sources[@]}"; do
        if fetch "$manifest" "$temp/manifest" 1048576 && verify_manifest >"$temp/selected"; then
            read -r version expected size <"$temp/selected"
            verified=1
            break
        fi
    done
    [ "$verified" = 1 ] || fail 'Cannot authenticate the signed release manifest'
fi
stem="drcom-campus-linux-$asset_arch-v$version"
asset="$stem.tar.gz"
url="https://github.com/$repo/releases/download/v$version/$asset"
printf 'Downloading DrCom Campus v%s (Linux %s)\n' "$version" "$asset_arch"
verified=0
for prefix in "${sources[@]}"; do
    if [ "$legacy" = 1 ]; then
        fetch "$url.sha256" "$temp/checksum" 4096 || continue
        read -r expected filename <"$temp/checksum" || continue
        if [[ ! "$expected" =~ ^[0-9a-fA-F]{64}$ || "$filename" != "$asset" ]]; then
            continue
        fi
        size=536870912
    fi
    fetch "$url" "$temp/$asset" "$size" || continue
    if [ "$legacy" = 0 ] && [ "$(wc -c <"$temp/$asset")" -ne "$size" ]; then continue; fi
    if [ "$hash_command" = sha256sum ]; then actual="$(sha256sum "$temp/$asset")"
    else actual="$(shasum -a 256 "$temp/$asset")"; fi
    if [ "${actual%% *}" = "$expected" ]; then verified=1; break; fi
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
