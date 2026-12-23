#!/bin/sh
# Installs k1ss from a release archive checked against SHA256SUMS.
# Usage: sh install.sh [--version X.Y.Z]
set -eu
export LC_ALL=C

repository=https://github.com/pierregueroult/k1ss
destination=/usr/local/bin/k1ss
# The controller service checks the releases it hands to its agents against
# the SHA256SUMS kept here, rather than against a copy downloaded again.
sums_dir=/etc/k1ss/releases
guide=https://github.com/pierregueroult/k1ss/blob/main/docs/getting-started/install.md
# Largest archive and binary accepted, 128 MiB.
max_bytes=134217728
work=
staged=
staged_sums=

fail() {
    echo "install.sh: $*" >&2
    exit 1
}

cleanup() {
    if [ -n "$staged" ]; then rm -f "$staged"; fi
    if [ -n "$staged_sums" ]; then rm -f "$staged_sums"; fi
    if [ -n "$work" ]; then rm -rf "$work"; fi
}

https() {
    curl --proto '=https' --tlsv1.2 --connect-timeout 30 --max-time 300 "$@"
}

# fetch URL FILE [curl options]
fetch() {
    url=$1
    file=$2
    shift 2
    case $url in
        # file:// is only reachable through K1SS_RELEASE_BASE, for the tests.
        file://*) curl --connect-timeout 30 --max-time 300 "$@" -fsSL -o "$file" "$url" ;;
        *) https "$@" -fsSL -o "$file" "$url" ;;
    esac
}

latest_version() {
    url=$(https -fsSLI -o /dev/null -w '%{url_effective}' \
        "$repository/releases/latest") || fail "cannot find the latest release"
    tag=${url##*/}
    case $tag in
        v*) echo "${tag#v}" ;;
        *) fail "no published release found, pass --version" ;;
    esac
}

check_sum() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum -c "$1" >/dev/null
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -c "$1" >/dev/null
    else
        fail "sha256sum or shasum is required"
    fi
}

main() {
    version=
    while [ $# -gt 0 ]; do
        case $1 in
            --version)
                { [ $# -ge 2 ] && [ -n "$2" ]; } || fail "--version needs a value"
                version=$2
                shift 2
                ;;
            *) fail "usage: sh install.sh [--version X.Y.Z]" ;;
        esac
    done

    [ "$(id -u)" -eq 0 ] || fail "run this script as root"
    arch=$(uname -m)
    case $arch in
        x86_64 | aarch64) ;;
        *) fail "unsupported architecture $arch, k1ss is built for x86_64 and aarch64" ;;
    esac
    command -v curl >/dev/null 2>&1 || fail "curl is required"

    base=${K1SS_RELEASE_BASE:-$repository/releases/download}
    base=${base%/}
    if [ -z "$version" ]; then
        version=$(latest_version)
    fi
    case $version in
        '' | [!0-9]* | *[!0-9A-Za-z.+-]*) fail "invalid version: $version" ;;
    esac
    archive=k1ss-$version-$arch-linux.tar.gz

    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    work=$(mktemp -d)
    cd "$work"

    fetch "$base/v$version/SHA256SUMS" SHA256SUMS --max-filesize 65536 ||
        fail "cannot download SHA256SUMS of $version"
    awk -v name="$archive" '$0 == $1 "  " name' SHA256SUMS >archive.sum
    [ "$(wc -l <archive.sum)" -eq 1 ] || fail "SHA256SUMS lists no archive for $arch"
    fetch "$base/v$version/$archive" "$archive" --max-filesize "$max_bytes" ||
        fail "cannot download $archive"
    check_sum archive.sum || fail "checksum verification of $archive failed"

    [ "$(tar -tzf "$archive")" = k1ss ] || fail "$archive must hold a single file named k1ss"
    # tar only writes to a pipe, cut one byte after the limit.
    { tar -xzOf "$archive" k1ss || : >extraction-failed; } | head -c $((max_bytes + 1)) >binary
    [ "$(wc -c <binary)" -le "$max_bytes" ] || fail "k1ss in $archive is too large"
    [ ! -e extraction-failed ] || fail "cannot extract $archive"
    [ -s binary ] || fail "k1ss in $archive is empty or not a regular file"

    mkdir -p "${destination%/*}"
    staged=$(mktemp "${destination%/*}/.k1ss.XXXXXX")
    cp binary "$staged"
    chmod 0755 "$staged"
    mv -f "$staged" "$destination"
    staged=

    [ -d "${sums_dir%/*}" ] || mkdir -m 0755 "${sums_dir%/*}"
    [ -d "$sums_dir" ] || mkdir -m 0755 "$sums_dir"
    staged_sums=$(mktemp "$sums_dir/.SHA256SUMS.XXXXXX")
    cp SHA256SUMS "$staged_sums"
    chmod 0644 "$staged_sums"
    mv -f "$staged_sums" "$sums_dir/$version.SHA256SUMS"
    staged_sums=

    cat <<NEXT
k1ss $version is installed in $destination.

On the controller, as the guide explains:
  sudo k1ss configure --domain <domain> --acme-contact mailto:<address> --staging
  add the [wireguard] endpoint "<public address>:<port>" to /etc/k1ss/config.toml
  sudo k1ss start
  sudo k1ss configure && sudo k1ss restart, once the staging certificate is ready
  sudo k1ss init-owner --name <name> --email <email>

On a server joining a controller:
  sudo k1ss agent join --controller <url> --name <name> --hostname <hostname>

Guide: $guide
NEXT
}

main "$@"
