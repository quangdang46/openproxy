#!/bin/sh
# OpenProxy installer.
#
# Downloads a published GitHub release of quangdang46/openproxy --
# the raw `openproxy-server-<os>-<arch>` binary plus the
# `openproxy-web-dist-<version>.tar.gz` dashboard tarball that
# .github/workflows/release.yml publishes -- verifies both against
# the release's SHA256SUMS, and installs them without sudo:
#
#   $OPENPROXY_INSTALL_DIR/            (default ~/.local/share/openproxy)
#     openproxy-server                 the binary
#     web/dist/                        the dashboard (from the tarball)
#     VERSION                          installed version
#   $OPENPROXY_BIN_DIR/openproxy-server
#                                      (default ~/.local/bin/...)
#     small wrapper that execs the binary with
#     --web-dist $OPENPROXY_INSTALL_DIR/web/dist for plain server
#     starts (the binary's own default, web/dist, is cwd-relative),
#     and passes every other invocation through unchanged.
#
# Re-running upgrades in place; state in ~/.openproxy (DATA_DIR) is
# never touched. Downloads and staged copies live in temp files/dirs
# created by this run (mktemp) and registered for trap cleanup on
# EXIT/INT/TERM/HUP, so a failure or interruption -- including a
# disk-full download/extract/copy -- removes the partial staged
# artifacts instead of leaving them in the install/bin dirs, and
# never deletes pre-existing files. Supported platforms are
# exactly the ones the release workflow builds: linux x86_64,
# linux aarch64, and
# macos aarch64. Windows (openproxy-server-windows-x86_64.exe) and
# macOS x86_64 have no asset this script can install -- see
# docs/build-and-release.md.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | sh -s -- --dry-run
#   ./install.sh [--version X.Y.Z] [--install-dir DIR] [--bin-dir DIR] [--dry-run]

set -eu

REPO="quangdang46/openproxy"
DEFAULT_RELEASE_BASE_URL="https://github.com/$REPO/releases/download"
DEFAULT_API_URL="https://api.github.com/repos/$REPO/releases/latest"

usage() {
    cat <<'EOF'
Usage: install.sh [options]

Install OpenProxy from a published GitHub release of
quangdang46/openproxy (binary + dashboard tarball, verified
against the release SHA256SUMS). No sudo; installs under your
home directory by default.

Options:
  --version X.Y.Z    Install this version (leading "v" optional).
                     Default: latest published release.
  --install-dir DIR  Where the binary and dashboard go.
                     Default: ~/.local/share/openproxy
  --bin-dir DIR      Where the openproxy-server wrapper goes.
                     Default: ~/.local/bin
  --dry-run          Print what would be downloaded and installed;
                     change nothing (and make no network requests).
  -h, --help         Show this help.

Environment overrides (flags take precedence):
  OPENPROXY_VERSION            Same as --version.
  OPENPROXY_INSTALL_DIR        Same as --install-dir.
  OPENPROXY_BIN_DIR            Same as --bin-dir.
  OPENPROXY_RELEASE_BASE_URL   Download base; assets are fetched
                               from <base>/v<version>/<asset>.
                               Default: https://github.com/quangdang46/openproxy/releases/download
  OPENPROXY_GITHUB_API_URL     "Latest release" lookup endpoint.
                               Default: https://api.github.com/repos/quangdang46/openproxy/releases/latest
  OPENPROXY_OS, OPENPROXY_ARCH Override uname detection
                               (advanced/testing; a wrong value
                               installs a binary that cannot run).

Supported platforms (the release workflow's build matrix):
  linux x86_64, linux aarch64, macos aarch64 (Apple Silicon).
Windows and macOS x86_64 (Intel) are not installable by this
script; see docs/build-and-release.md for manual/Docker/source
options.
EOF
}

err() {
    printf 'install.sh: %s\n' "$*" >&2
}

die() {
    err "$*"
    exit 1
}

exists() {
    # True for a path that is present, including a dangling symlink.
    [ -e "$1" ] || [ -L "$1" ]
}

# --- staged-temp cleanup ---------------------------------------------
# Every temp file/dir this run creates -- the download tmp dir and
# the staged binary/dashboard/wrapper/VERSION copies next to their
# destinations -- is created with mktemp (so it can never be a
# pre-existing user file) and recorded in one of these variables.
# The EXIT/INT/TERM/HUP traps remove exactly those paths, so a
# failure or interruption at any point (download, checksum,
# extract, staged copy, rename) leaves no partial staged artifacts
# behind. A variable is cleared once its staged path has been
# renamed into place, so cleanup can never remove an installed
# file. (SIGKILL/power loss cannot run traps; a staged temp left
# by those is inert and can be deleted manually.)

install_dir=
bin_dir=
tmp_dir=
binary_tmp=
dist_stage=
dist_old_dir=
wrapper_tmp=
version_tmp=
child_pid=

remove_staged_file() {
    [ -n "$1" ] || return 0
    case $1 in
        */.openproxy-server.tmp.*|*/.openproxy-version.tmp.*) ;;
        *)
            err "warning: refusing to remove unexpected staged path $1" || true
            return 0
            ;;
    esac
    rm -f "$1" 2>/dev/null \
        || err "warning: could not remove staged temp file $1; remove it manually." \
        || true
}

remove_staged_dir() {
    [ -n "$1" ] || return 0
    case $1 in
        */openproxy-install.*|*/.dist.new.*|*/.dist.old.*) ;;
        *)
            err "warning: refusing to remove unexpected staged path $1" || true
            return 0
            ;;
    esac
    rm -rf "$1" 2>/dev/null \
        || err "warning: could not remove staged temp dir $1; remove it manually." \
        || true
}

cleanup_staged() {
    # Stop a still-running download/copy/extract child first, so it
    # cannot recreate staged files while they are being removed.
    if [ -n "$child_pid" ]; then
        kill "$child_pid" 2>/dev/null || true
        wait "$child_pid" 2>/dev/null || true
        child_pid=
    fi
    # If the dashboard swap was interrupted after the previous
    # dashboard was moved aside but before the new one landed, put
    # the previous one back rather than deleting the only copy.
    _keep_dist_old=0
    if [ -n "$dist_old_dir" ] && exists "$dist_old_dir/previous" \
        && ! exists "$install_dir/web/dist"; then
        if ! mv "$dist_old_dir/previous" "$install_dir/web/dist" 2>/dev/null; then
            err "warning: could not restore the previous dashboard; it is preserved at $dist_old_dir/previous" || true
            _keep_dist_old=1
        fi
    fi
    remove_staged_file "$binary_tmp"
    binary_tmp=
    remove_staged_file "$wrapper_tmp"
    wrapper_tmp=
    remove_staged_file "$version_tmp"
    version_tmp=
    remove_staged_dir "$dist_stage"
    dist_stage=
    if [ "$_keep_dist_old" -eq 0 ]; then
        remove_staged_dir "$dist_old_dir"
    fi
    dist_old_dir=
    remove_staged_dir "$tmp_dir"
    tmp_dir=
}

on_exit() {
    _exit_status=$?
    trap - EXIT INT TERM HUP
    cleanup_staged
    exit "$_exit_status"
}

on_signal() {
    trap - EXIT INT TERM HUP
    cleanup_staged
    exit "$1"
}

trap on_exit EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM
trap 'on_signal 129' HUP

# Run a long-running command (download, hash, extract, staged copy)
# in the background and wait for it. A trapped signal that arrives
# while the shell waits for a *foreground* child is deferred until
# that child exits -- so `kill <installer-pid>` (TERM to the shell
# only, not the process group) would not interrupt a download or
# copy until it finished. `wait` is interrupted by the trap
# immediately, and cleanup_staged kills and reaps the child.
# Stdin is /dev/null: none of these commands read it, and when the
# installer itself is piped in (`curl ... | sh`) a child must never
# consume the script. Do not use run() for commands that need stdin
# (e.g. the wrapper heredoc below stays foreground; it is tiny).
run() {
    "$@" </dev/null &
    child_pid=$!
    _run_rc=0
    wait "$child_pid" || _run_rc=$?
    child_pid=
    return "$_run_rc"
}

# --- arguments -----------------------------------------------------

dry_run=0
version=${OPENPROXY_VERSION:-}
install_dir=${OPENPROXY_INSTALL_DIR:-}
bin_dir=${OPENPROXY_BIN_DIR:-}
release_base_url=${OPENPROXY_RELEASE_BASE_URL:-$DEFAULT_RELEASE_BASE_URL}
api_url=${OPENPROXY_GITHUB_API_URL:-$DEFAULT_API_URL}

while [ $# -gt 0 ]; do
    case $1 in
        --dry-run)
            dry_run=1
            shift
            ;;
        --version)
            [ $# -ge 2 ] || { err "--version requires a value"; exit 2; }
            version=$2
            shift 2
            ;;
        --version=*)
            version=${1#--version=}
            shift
            ;;
        --install-dir)
            [ $# -ge 2 ] || { err "--install-dir requires a value"; exit 2; }
            install_dir=$2
            shift 2
            ;;
        --install-dir=*)
            install_dir=${1#--install-dir=}
            shift
            ;;
        --bin-dir)
            [ $# -ge 2 ] || { err "--bin-dir requires a value"; exit 2; }
            bin_dir=$2
            shift 2
            ;;
        --bin-dir=*)
            bin_dir=${1#--bin-dir=}
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            err "unknown argument \"$1\""
            usage >&2
            exit 2
            ;;
    esac
done

# Strip one trailing slash so "<base>/v<version>/<asset>" is clean.
release_base_url=${release_base_url%/}
[ -n "$release_base_url" ] || die "OPENPROXY_RELEASE_BASE_URL must not be empty"

# --- platform ------------------------------------------------------
# Asset names must match .github/workflows/release.yml exactly:
# openproxy-server-linux-x86_64, openproxy-server-linux-aarch64,
# openproxy-server-macos-aarch64 (and a Windows .exe this script
# deliberately does not install).

os_raw=${OPENPROXY_OS:-$(uname -s)}
arch_raw=${OPENPROXY_ARCH:-$(uname -m)}

case $os_raw in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    MINGW*|MSYS*|CYGWIN*|Windows*)
        die "Windows is not supported by install.sh. Download openproxy-server-windows-x86_64.exe and openproxy-web-dist-<version>.tar.gz from https://github.com/$REPO/releases, verify them against SHA256SUMS, and run the .exe with --web-dist pointing at the extracted dist directory (see docs/build-and-release.md)."
        ;;
    *)
        die "unsupported operating system \"$os_raw\". install.sh supports Linux and macOS (Apple Silicon); for other platforms use Docker or build from source (see docs/build-and-release.md)."
        ;;
esac

case $arch_raw in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *)
        die "unsupported architecture \"$arch_raw\" on $os_raw. Release assets exist for x86_64 and aarch64 (linux) and aarch64 (macos) only; use Docker or build from source (see docs/build-and-release.md)."
        ;;
esac

if [ "$os" = macos ] && [ "$arch" = x86_64 ]; then
    die "macOS x86_64 (Intel) has no release asset: the release workflow builds openproxy-server-macos-aarch64 only. Use Docker or build from source (see docs/build-and-release.md)."
fi

binary_asset="openproxy-server-$os-$arch"

# --- install locations ----------------------------------------------

if [ -z "$install_dir" ] || [ -z "$bin_dir" ]; then
    [ -n "${HOME:-}" ] || die "HOME is not set; pass --install-dir and --bin-dir (or set OPENPROXY_INSTALL_DIR / OPENPROXY_BIN_DIR)."
    [ -n "$install_dir" ] || install_dir="$HOME/.local/share/openproxy"
    [ -n "$bin_dir" ] || bin_dir="$HOME/.local/bin"
fi

# Absolutize: the wrapper embeds these paths and must work from any
# working directory.
case $install_dir in
    /*) ;;
    *) install_dir="$PWD/$install_dir" ;;
esac
case $bin_dir in
    /*) ;;
    *) bin_dir="$PWD/$bin_dir" ;;
esac
install_dir=${install_dir%/}
bin_dir=${bin_dir%/}
[ -n "$install_dir" ] || die "refusing to install into \"/\""
[ -n "$bin_dir" ] || die "refusing to use \"/\" as the bin directory"

# --- version ---------------------------------------------------------

validate_version() {
    # $1 = version without leading v. Release tags are vX.Y.Z with
    # an optional -prerelease suffix (no +build metadata; see
    # docs/build-and-release.md). Reject anything that could escape
    # the download path.
    case $1 in
        ''|*[!A-Za-z0-9.-]*|*..*|.*|*.|*-|*.-*|*-.*)
            die "invalid version \"$1\" (expected X.Y.Z or X.Y.Z-<prerelease>)"
            ;;
    esac
    # The core (before any -prerelease) must be exactly three
    # dot-separated numbers. A glob like [0-9]*.[0-9]*.[0-9]* does
    # not enforce that ([0-9] is one digit, * is anything), so it
    # would accept e.g. 0.3.0junk.
    _core=${1%%-*}
    case $_core in
        *[!0-9.]*|.*|*.|*..*)
            die "invalid version \"$1\" (expected X.Y.Z or X.Y.Z-<prerelease>)"
            ;;
    esac
    _rest=${_core#*.}
    case $_rest in
        *.*) ;;
        *)
            die "invalid version \"$1\" (expected X.Y.Z or X.Y.Z-<prerelease>)"
            ;;
    esac
    case ${_rest#*.} in
        *.*)
            die "invalid version \"$1\" (expected X.Y.Z or X.Y.Z-<prerelease>)"
            ;;
    esac
    # A prerelease suffix, when present, must be non-empty (the
    # trailing-dash case above already rejects "X.Y.Z-").
    case $1 in
        *-*)
            [ -n "${1#*-}" ] \
                || die "invalid version \"$1\" (expected X.Y.Z or X.Y.Z-<prerelease>)"
            ;;
    esac
}

if [ -n "$version" ]; then
    version=${version#v}
    validate_version "$version"
    tag="v$version"
    web_asset="openproxy-web-dist-$version.tar.gz"
else
    tag=""
    web_asset="openproxy-web-dist-<version>.tar.gz"
fi

# --- dry run ---------------------------------------------------------
# No network, no writes: with no pinned version the exact tag is
# only known after the latest-release lookup, so show the template.

if [ "$dry_run" -eq 1 ]; then
    printf 'OpenProxy install plan (dry run, nothing will be changed):\n'
    printf '  platform:    %s %s (%s / %s)\n' "$os" "$arch" "$os_raw" "$arch_raw"
    if [ -n "$version" ]; then
        printf '  version:     %s (tag %s)\n' "$version" "$tag"
        printf '  download:    %s/%s/%s\n' "$release_base_url" "$tag" "$binary_asset"
        printf '  download:    %s/%s/%s\n' "$release_base_url" "$tag" "$web_asset"
        printf '  download:    %s/%s/SHA256SUMS\n' "$release_base_url" "$tag"
    else
        printf '  version:     latest published release, resolved via %s\n' "$api_url"
        printf '  download:    %s/v<version>/%s\n' "$release_base_url" "$binary_asset"
        printf '  download:    %s/v<version>/%s\n' "$release_base_url" "$web_asset"
        printf '  download:    %s/v<version>/SHA256SUMS\n' "$release_base_url"
    fi
    printf '  verify:      SHA-256 of both downloads against SHA256SUMS (install aborts on mismatch)\n'
    printf '  install dir: %s (binary + web/dist + VERSION)\n' "$install_dir"
    if [ "$bin_dir" = "$install_dir" ]; then
        printf '  wrapper:     skipped (bin dir == install dir); run %s/openproxy-server --web-dist %s/web/dist\n' "$install_dir" "$install_dir"
    else
        printf '  wrapper:     %s/openproxy-server\n' "$bin_dir"
    fi
    printf '  sudo:        not used\n'
    exit 0
fi

# --- tools -----------------------------------------------------------

if command -v curl >/dev/null 2>&1; then
    downloader=curl
elif command -v wget >/dev/null 2>&1; then
    downloader=wget
else
    die "neither curl nor wget found; install one and re-run."
fi

if command -v sha256sum >/dev/null 2>&1; then
    sha256_cmd="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
    sha256_cmd="shasum -a 256"
else
    die "neither sha256sum nor shasum found; cannot verify downloads against SHA256SUMS, refusing to install unverified binaries."
fi

command -v tar >/dev/null 2>&1 || die "tar not found; it is required to unpack the dashboard tarball."

download() {
    # $1 = url, $2 = destination file (inside $tmp_dir, so a partial
    # download from a failure/interruption is trap-cleaned with it)
    if [ "$downloader" = curl ]; then
        run curl -fsSL --retry 3 -o "$2" "$1"
    else
        run wget -q -O "$2" "$1"
    fi
}

# --- resolve latest version ------------------------------------------

if [ -z "$version" ]; then
    printf 'Resolving latest OpenProxy release...\n'
    if [ "$downloader" = curl ]; then
        # Capture body + status so "no release published yet" (404)
        # gets an honest message instead of a bare curl failure.
        if ! response=$(curl -sSL --retry 3 -w '\n%{http_code}' \
                -H 'Accept: application/vnd.github+json' \
                -H 'User-Agent: openproxy-install.sh' "$api_url"); then
            die "could not reach $api_url; check your connection, or pin a version with --version X.Y.Z."
        fi
        http_code=$(printf '%s\n' "$response" | tail -n 1)
        body=$(printf '%s\n' "$response" | sed '$d')
        if [ "$http_code" = 404 ]; then
            die "no published release found for $REPO yet (the latest-release lookup returned 404), so there is nothing to install. Use Docker or build from source for now (see README.md), or re-run once a release is published / pin one with --version X.Y.Z."
        elif [ "$http_code" != 200 ]; then
            die "latest-release lookup failed: $api_url returned HTTP $http_code. Pin a version with --version X.Y.Z to skip the lookup."
        fi
    else
        if ! body=$(wget -qO- --header='Accept: application/vnd.github+json' \
                --header='User-Agent: openproxy-install.sh' "$api_url"); then
            die "latest-release lookup failed for $api_url (no published release yet, or no network). Use Docker or build from source for now (see README.md), or pin a version with --version X.Y.Z."
        fi
    fi
    tag=$(printf '%s\n' "$body" \
        | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' \
        | head -n 1)
    [ -n "$tag" ] || die "could not parse a release tag from $api_url; pin a version with --version X.Y.Z."
    version=${tag#v}
    validate_version "$version"
    tag="v$version"
    web_asset="openproxy-web-dist-$version.tar.gz"
fi

printf 'Installing OpenProxy %s (%s) for %s %s...\n' "$version" "$tag" "$os" "$arch"

# --- download + verify -------------------------------------------------

tmp_dir=$(mktemp -d "${TMPDIR:-/tmp}/openproxy-install.XXXXXX") \
    || die "could not create a temporary directory under ${TMPDIR:-/tmp} (disk full or not writable); aborting, nothing was installed."

base="$release_base_url/$tag"

printf 'Downloading %s...\n' "$binary_asset"
download "$base/$binary_asset" "$tmp_dir/$binary_asset" \
    || die "download failed: $base/$binary_asset (does release $tag exist for $REPO?)"
printf 'Downloading %s...\n' "$web_asset"
download "$base/$web_asset" "$tmp_dir/$web_asset" \
    || die "download failed: $base/$web_asset (does release $tag exist for $REPO?)"
printf 'Downloading SHA256SUMS...\n'
download "$base/SHA256SUMS" "$tmp_dir/SHA256SUMS" \
    || die "download failed: $base/SHA256SUMS; refusing to install without checksums."

verify_sha256() {
    # $1 = asset name; file is $tmp_dir/$1
    expected=$(awk -v name="$1" \
        '$2 == name || $2 == "*" name { print $1; exit }' \
        "$tmp_dir/SHA256SUMS") \
        || die "could not read $tmp_dir/SHA256SUMS; refusing to install."
    [ -n "$expected" ] \
        || die "SHA256SUMS has no entry for $1; refusing to install."
    # Hash via run() to a file in $tmp_dir so an interruption during
    # hashing is handled (and cleaned up) like any other phase.
    # shellcheck disable=SC2086 # $sha256_cmd is a fixed two-word command
    run $sha256_cmd "$tmp_dir/$1" > "$tmp_dir/.sha256-$1.txt" \
        || die "failed to hash downloaded $1; aborting, nothing was installed."
    actual=$(awk '{ print $1; exit }' "$tmp_dir/.sha256-$1.txt") \
        || die "could not read the computed hash for $1; aborting."
    expected=$(printf '%s' "$expected" | tr '[:upper:]' '[:lower:]')
    actual=$(printf '%s' "$actual" | tr '[:upper:]' '[:lower:]')
    if [ "$actual" != "$expected" ]; then
        die "SHA-256 mismatch for $1: SHA256SUMS says $expected, downloaded file is $actual. Aborting; nothing was installed."
    fi
    printf 'Verified %s (sha256 %s)\n' "$1" "$actual"
}

verify_sha256 "$binary_asset"
verify_sha256 "$web_asset"

# The tarball is `tar -czf ... -C web dist`, i.e. a single top-level
# dist/ directory. Reject absolute or parent-escaping entries before
# extracting anything.
run tar -tzf "$tmp_dir/$web_asset" > "$tmp_dir/tar-list.txt" \
    || die "$web_asset is not a readable gzip tarball; aborting, nothing was installed."
while IFS= read -r entry; do
    case $entry in
        dist|dist/|dist/*)
            case $entry in
                */../*|*/..)
                    die "unsafe path in $web_asset: $entry; aborting."
                    ;;
            esac
            ;;
        *)
            die "unexpected path in $web_asset: $entry (expected only dist/...); aborting."
            ;;
    esac
done < "$tmp_dir/tar-list.txt"

mkdir "$tmp_dir/extract" \
    || die "could not create $tmp_dir/extract (disk full or not writable); aborting, nothing was installed."
run tar -xzf "$tmp_dir/$web_asset" -C "$tmp_dir/extract" \
    || die "failed to extract $web_asset (disk full?); aborting, nothing was installed."
[ -f "$tmp_dir/extract/dist/index.html" ] \
    || die "$web_asset does not contain dist/index.html; aborting."

# --- install -----------------------------------------------------------
# Everything above happened in a temp dir; only verified artifacts
# reach the install dir. All four outputs (binary, dashboard,
# wrapper, VERSION) are first staged in mktemp files/dirs next to
# their destinations and registered for trap cleanup, and only then
# renamed into place. So a disk-full or interrupted copy happens
# before anything is replaced: the previous install stays intact
# and the partial staged copies are removed by the trap. The
# renames themselves are same-directory metadata operations; if
# one fails, the remaining staged copies are still trap-cleaned
# and a moved-aside previous dashboard is restored (see
# cleanup_staged), but an already-renamed binary/dashboard is not
# rolled back -- VERSION is renamed last so it never claims a
# version whose install did not complete.

mkdir -p "$install_dir" "$install_dir/web" \
    || die "could not create install directory $install_dir (disk full or not writable); aborting, nothing was installed."
if [ "$bin_dir" != "$install_dir" ]; then
    mkdir -p "$bin_dir" \
        || die "could not create bin directory $bin_dir (disk full or not writable); aborting, nothing was installed."
fi

# Refuse destinations that are directories: `mv staged dest` would
# nest the staged file inside them instead of replacing anything,
# and they are the user's files, not ours to remove.
for dest in "$install_dir/openproxy-server" "$install_dir/VERSION"; do
    if [ -d "$dest" ] && [ ! -L "$dest" ]; then
        die "$dest is a directory; refusing to overwrite it. Move it aside and re-run."
    fi
done
if [ "$bin_dir" != "$install_dir" ] \
    && [ -d "$bin_dir/openproxy-server" ] && [ ! -L "$bin_dir/openproxy-server" ]; then
    die "$bin_dir/openproxy-server is a directory; refusing to overwrite it. Move it aside and re-run."
fi

# mktemp creates files 0600 and dirs 0700; staged outputs that keep
# their staged mode (dashboard dir, VERSION) get the mode a plain
# mkdir/redirect would have produced under the caller's umask.
current_umask=$(umask)
dir_mode=$(printf '%o' $((0777 & ~0$current_umask)))
file_mode=$(printf '%o' $((0666 & ~0$current_umask)))

# --- stage everything (no destination touched yet) ---

binary_tmp=$(mktemp "$install_dir/.openproxy-server.tmp.XXXXXX") \
    || die "could not create a staged temp file in $install_dir (disk full or not writable); aborting, previous install left in place."
run cp "$tmp_dir/$binary_asset" "$binary_tmp" \
    || die "failed to copy $binary_asset into $install_dir (disk full?); aborting, previous install left in place."
chmod 755 "$binary_tmp" \
    || die "failed to make the staged binary executable; aborting, previous install left in place."

dist_stage=$(mktemp -d "$install_dir/web/.dist.new.XXXXXX") \
    || die "could not create a staged temp dir in $install_dir/web (disk full or not writable); aborting, previous install left in place."
chmod "$dir_mode" "$dist_stage" \
    || die "failed to set permissions on the staged dashboard dir; aborting, previous install left in place."
run cp -R "$tmp_dir/extract/dist/." "$dist_stage/" \
    || die "failed to stage the dashboard into $install_dir/web (disk full?); aborting, previous install left in place."

# The wrapper (skipped when the bin dir is the install dir, where
# it would overwrite the real binary) only injects --web-dist for
# plain server starts: no args, or only --host/--port/--data-dir
# flags. --help, --version, an explicit --web-dist, and every
# subcommand (settings/provider/...) pass through byte-for-byte.
if [ "$bin_dir" != "$install_dir" ]; then
    # Single-quote-escape the embedded paths for the wrapper script.
    esc_install_dir=$(printf '%s' "$install_dir" | sed "s/'/'\\\\''/g")
    wrapper_tmp=$(mktemp "$bin_dir/.openproxy-server.tmp.XXXXXX") \
        || die "could not create a staged temp file in $bin_dir (disk full or not writable); aborting, previous install left in place."
    cat > "$wrapper_tmp" <<EOF || die "failed to write the wrapper in $bin_dir (disk full?); aborting, previous install left in place."
#!/bin/sh
# Installed by OpenProxy install.sh -- wrapper around the real
# binary in $install_dir. Plain server starts get the installed
# dashboard via --web-dist; everything else passes through.
target='$esc_install_dir/openproxy-server'
web_dist='$esc_install_dir/web/dist'
inject=1
expect_value=0
for arg in "\$@"; do
    if [ "\$expect_value" -eq 1 ]; then
        expect_value=0
        continue
    fi
    case \$arg in
        --host|--port|--data-dir) expect_value=1 ;;
        --host=*|--port=*|--data-dir=*) ;;
        *) inject=0 ;;
    esac
done
if [ "\$inject" -eq 1 ]; then
    exec "\$target" --web-dist "\$web_dist" "\$@"
else
    exec "\$target" "\$@"
fi
EOF
    chmod 755 "$wrapper_tmp" \
        || die "failed to make the staged wrapper executable; aborting, previous install left in place."
fi

version_tmp=$(mktemp "$install_dir/.openproxy-version.tmp.XXXXXX") \
    || die "could not create a staged temp file in $install_dir (disk full or not writable); aborting, previous install left in place."
printf '%s\n' "$version" > "$version_tmp" \
    || die "failed to write the staged VERSION file in $install_dir (disk full?); aborting, previous install left in place."
chmod "$file_mode" "$version_tmp" \
    || die "failed to set permissions on the staged VERSION file; aborting, previous install left in place."

# --- commit: rename staged outputs into place ---

mv -f "$binary_tmp" "$install_dir/openproxy-server" \
    || die "failed to install the binary into $install_dir; aborting."
binary_tmp=

# The macOS binary is unsigned; clear quarantine if a browser (not
# curl) fetched it, so Gatekeeper does not block first run.
if [ "$os" = macos ] && command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$install_dir/openproxy-server" 2>/dev/null || true
fi

# Swap the dashboard: move the previous one into a mktemp holding
# dir (never a pre-existing path), then rename the staged one in.
# The holding dir stays registered for trap cleanup: on success
# the trap deletes the previous dashboard at exit; if a later step
# fails after the new dashboard landed it is likewise deleted; if
# the swap itself is interrupted before the new dashboard lands,
# cleanup_staged restores the previous one from it.
if exists "$install_dir/web/dist"; then
    dist_old_dir=$(mktemp -d "$install_dir/web/.dist.old.XXXXXX") \
        || die "could not create a temp dir in $install_dir/web to hold the previous dashboard (disk full or not writable); aborting, previous dashboard left in place."
    mv "$install_dir/web/dist" "$dist_old_dir/previous" \
        || die "failed to move the previous dashboard aside; aborting."
fi
mv "$dist_stage" "$install_dir/web/dist" \
    || die "failed to install the dashboard into $install_dir/web/dist; aborting."
dist_stage=

if [ "$bin_dir" != "$install_dir" ]; then
    mv -f "$wrapper_tmp" "$bin_dir/openproxy-server" \
        || die "failed to install the wrapper into $bin_dir; aborting."
    wrapper_tmp=
    run_cmd="$bin_dir/openproxy-server"
else
    run_cmd="$install_dir/openproxy-server --web-dist $install_dir/web/dist"
fi

mv -f "$version_tmp" "$install_dir/VERSION" \
    || die "failed to install the VERSION file into $install_dir; aborting."
version_tmp=

printf '\nInstalled OpenProxy %s:\n' "$version"
printf '  binary:    %s/openproxy-server\n' "$install_dir"
printf '  dashboard: %s/web/dist\n' "$install_dir"
if [ "$bin_dir" != "$install_dir" ]; then
    printf '  command:   %s/openproxy-server\n' "$bin_dir"
    case ":$PATH:" in
        *":$bin_dir:"*) ;;
        *)
            printf '\nNote: %s is not on your PATH. Add it, e.g.:\n' "$bin_dir"
            printf '  export PATH="%s:$PATH"\n' "$bin_dir"
            ;;
    esac
fi
printf '\nRun it (state lives in ~/.openproxy unless DATA_DIR is set):\n'
printf '  INITIAL_PASSWORD=<choose-a-password> %s --port 4623\n' "$run_cmd"
printf 'Then open http://127.0.0.1:4623 and log in.\n'
printf 'Upgrade later by re-running this installer; uninstall by removing\n'
printf '%s%s.\n' "$install_dir" \
    "$([ "$bin_dir" != "$install_dir" ] && printf ' and %s/openproxy-server' "$bin_dir")"
