#!/bin/sh
# Tests for ../install.sh: successful install/upgrade, tamper
# rejection, and staged-temp cleanup on failure/interruption.
#
# A fake release (synthetic binary + dashboard tarball + SHA256SUMS,
# exactly the layout install.sh consumes) is served over file://.
# Disk-full and interruption are simulated with PATH shims for
# curl/wget/cp/tar/cat/mv/mktemp that write a partial output and
# then fail with ENOSPC (or sleep, for signal tests) -- this
# simulates the failure modes, it is not a real full filesystem.
# Every case plants sentinel files that look like staged temps
# (plus unrelated files) in the install/bin/tmp dirs and asserts
# they survive and no staged leftovers remain.
#
# Usage: sh tests/install.test.sh
#   INSTALLER_SH=bash sh tests/install.test.sh   # test under bash
#   INSTALL_SH_UNDER_TEST=/path/to/install.sh    # test another copy
#   KEEP_SANDBOX=1                               # keep scratch dir

set -u
umask 022

test_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(CDPATH= cd -- "$test_dir/.." && pwd)
install_sh=${INSTALL_SH_UNDER_TEST:-$repo_root/install.sh}
installer_shell_name=${INSTALLER_SH:-sh}
installer_shell=$(command -v "$installer_shell_name") \
    || { echo "installer shell not found: $installer_shell_name" >&2; exit 2; }
[ -f "$install_sh" ] || { echo "install.sh not found: $install_sh" >&2; exit 2; }

orig_path=$PATH
sandbox=$(mktemp -d "${TMPDIR:-/tmp}/openproxy-install-test.XXXXXX") \
    || { echo "mktemp failed" >&2; exit 2; }
echo "sandbox: $sandbox"
echo "installer: $installer_shell $install_sh"

cleanup_sandbox() {
    if [ "${KEEP_SANDBOX:-0}" = 1 ]; then
        echo "keeping sandbox: $sandbox"
    else
        rm -rf "$sandbox"
    fi
}
trap cleanup_sandbox EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

pass_count=0
fail_count=0
skip_count=0

ok() {
    pass_count=$((pass_count + 1))
    printf 'ok %d - %s\n' $((pass_count + fail_count)) "$1"
}

not_ok() {
    fail_count=$((fail_count + 1))
    printf 'not ok %d - %s\n' $((pass_count + fail_count)) "$1"
    [ $# -ge 2 ] && printf '    %s\n' "$2"
}

skip() {
    skip_count=$((skip_count + 1))
    printf 'skip - %s\n' "$1"
}

assert_eq() { # $1 label, $2 expected, $3 actual
    if [ "$2" = "$3" ]; then ok "$1"; else not_ok "$1" "expected [$2] got [$3]"; fi
}

assert_rc_zero() { # $1 label, $2 rc
    if [ "$2" -eq 0 ]; then ok "$1"; else not_ok "$1" "expected rc 0 got $2; output: $(cat "$case_out" 2>/dev/null)"; fi
}

assert_rc_nonzero() { # $1 label, $2 rc
    if [ "$2" -ne 0 ]; then ok "$1"; else not_ok "$1" "expected nonzero rc; output: $(cat "$case_out" 2>/dev/null)"; fi
}

assert_contains() { # $1 label, $2 file, $3 needle
    if grep -qF "$3" "$2" 2>/dev/null; then ok "$1"; else not_ok "$1" "[$3] not in $2: $(cat "$2" 2>/dev/null)"; fi
}

assert_file_eq() { # $1 label, $2 file, $3 expected content (no trailing NL)
    actual=$(cat "$2" 2>/dev/null)
    assert_eq "$1" "$3" "$actual"
}

assert_exists() { # $1 label, $2 path
    if [ -e "$2" ] || [ -L "$2" ]; then ok "$1"; else not_ok "$1" "missing: $2"; fi
}

assert_not_exists() { # $1 label, $2 path
    if [ -e "$2" ] || [ -L "$2" ]; then not_ok "$1" "should not exist: $2"; else ok "$1"; fi
}

# --- fake release -----------------------------------------------------

release_root=$sandbox/release

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

make_release() { # $1 version
    rel_dir=$release_root/v$1
    mkdir -p "$rel_dir"
    cat > "$rel_dir/openproxy-server-linux-x86_64" <<EOF
#!/bin/sh
echo "openproxy-server $1"
EOF
    chmod 755 "$rel_dir/openproxy-server-linux-x86_64"
    dist_src=$sandbox/dist-src-$1
    mkdir -p "$dist_src/dist/assets"
    printf '<html>dashboard %s</html>\n' "$1" > "$dist_src/dist/index.html"
    printf 'app %s\n' "$1" > "$dist_src/dist/assets/app.js"
    tar -czf "$rel_dir/openproxy-web-dist-$1.tar.gz" -C "$dist_src" dist
    {
        printf '%s  %s\n' "$(sha256_of "$rel_dir/openproxy-server-linux-x86_64")" \
            openproxy-server-linux-x86_64
        printf '%s  %s\n' "$(sha256_of "$rel_dir/openproxy-web-dist-$1.tar.gz")" \
            "openproxy-web-dist-$1.tar.gz"
    } > "$rel_dir/SHA256SUMS"
}

make_release 0.2.0
make_release 0.3.0
# Tampered copy of 0.3.0: one appended byte after checksums were made.
mkdir -p "$sandbox/release-tampered"
cp -R "$release_root/v0.3.0" "$sandbox/release-tampered/v0.3.0"
printf 'x' >> "$sandbox/release-tampered/v0.3.0/openproxy-server-linux-x86_64"

# --- PATH shims -------------------------------------------------------
# Each shim passes through to the real tool unless FAKE_FAIL /
# FAKE_SLEEP_ON selects it, in which case it writes a partial
# output and fails with ENOSPC / sleeps (writing its pid to
# $FAKE_MARKER first, so signal tests can check it was reaped).

shims=$sandbox/shims
mkdir -p "$shims"
for tool in cp tar cat mv mktemp; do
    eval "REAL_$(printf '%s' "$tool" | tr '[:lower:]' '[:upper:]')=\$(command -v $tool)"
done
export REAL_CP REAL_TAR REAL_CAT REAL_MV REAL_MKTEMP

cat > "$shims/curl" <<'EOF'
#!/bin/sh
dest= url=
while [ $# -gt 0 ]; do
    case $1 in
        -o) dest=$2; shift 2 ;;
        --retry|-w|-H) shift 2 ;;
        -*) shift ;;
        *) url=$1; shift ;;
    esac
done
asset=${url##*/}
case $asset in
    openproxy-server-*) kind=binary ;;
    openproxy-web-dist-*) kind=web ;;
    SHA256SUMS) kind=sums ;;
    *) kind=other ;;
esac
if [ "${FAKE_SLEEP_ON:-}" = "download-$kind" ]; then
    printf 'partial-download' > "$dest"
    printf '%s\n' "$$" > "$FAKE_MARKER"
    exec sleep 30
fi
if [ "${FAKE_FAIL:-}" = "download-$kind" ]; then
    printf 'partial-download' > "$dest"
    echo "curl: (23) Failure writing output to destination" >&2
    echo "curl: No space left on device" >&2
    exit 23
fi
src=${url#file://}
exec "$REAL_CP" "$src" "$dest"
EOF

cat > "$shims/wget" <<'EOF'
#!/bin/sh
dest= url=
while [ $# -gt 0 ]; do
    case $1 in
        -O) dest=$2; shift 2 ;;
        -qO-) dest=-; shift ;;
        --header=*) shift ;;
        -*) shift ;;
        *) url=$1; shift ;;
    esac
done
src=${url#file://}
if [ "$dest" = - ]; then
    exec "$REAL_CAT" "$src"
fi
exec "$REAL_CP" "$src" "$dest"
EOF

cat > "$shims/cp" <<'EOF'
#!/bin/sh
src= dest=
for a in "$@"; do src=$dest; dest=$a; done
case $dest in
    */.openproxy-server.tmp.*) kind=cp-binary ;;
    */.dist.new.*|*/.dist.new.*/) kind=cp-dist ;;
    *) kind=other ;;
esac
if [ "${FAKE_SLEEP_ON:-}" = "$kind" ]; then
    if [ "$kind" = cp-dist ]; then
        printf 'partial' > "${dest%/}/partial-file"
    else
        printf 'partial' > "$dest"
    fi
    printf '%s\n' "$$" > "$FAKE_MARKER"
    exec sleep 30
fi
if [ "${FAKE_FAIL:-}" = "$kind" ]; then
    if [ "$kind" = cp-dist ]; then
        printf 'partial' > "${dest%/}/partial-file"
    else
        printf 'partial' > "$dest"
    fi
    echo "cp: error writing '$dest': No space left on device" >&2
    exit 1
fi
exec "$REAL_CP" "$@"
EOF

cat > "$shims/tar" <<'EOF'
#!/bin/sh
case $1 in
    *x*) kind=extract ;;
    *) kind=list ;;
esac
if [ "$kind" = extract ] && { [ "${FAKE_FAIL:-}" = extract ] || [ "${FAKE_SLEEP_ON:-}" = extract ]; }; then
    cdir=
    while [ $# -gt 0 ]; do
        case $1 in
            -C) cdir=$2; shift 2 ;;
            *) shift ;;
        esac
    done
    mkdir -p "$cdir/dist"
    printf 'partial' > "$cdir/dist/partial-file"
    if [ "${FAKE_SLEEP_ON:-}" = extract ]; then
        printf '%s\n' "$$" > "$FAKE_MARKER"
        exec sleep 30
    fi
    echo "tar: dist/index.html: Cannot write: No space left on device" >&2
    exit 1
fi
exec "$REAL_TAR" "$@"
EOF

cat > "$shims/cat" <<'EOF'
#!/bin/sh
if [ "${FAKE_FAIL:-}" = wrapper-cat ]; then
    "$REAL_CAT" > /dev/null
    printf '#!/bin/sh\npartial-wrapper'
    echo "cat: write error: No space left on device" >&2
    exit 1
fi
exec "$REAL_CAT" "$@"
EOF

cat > "$shims/mv" <<'EOF'
#!/bin/sh
src= dest=
for a in "$@"; do src=$dest; dest=$a; done
kind=other
case $src in
    */.dist.new.*) kind=mv-dist ;;
    */.openproxy-server.tmp.*)
        if [ "$dest" = "${FAKE_BIN_DIR:-}/openproxy-server" ]; then
            kind=mv-wrapper
        else
            kind=mv-binary
        fi
        ;;
    */.openproxy-version.tmp.*) kind=mv-version ;;
esac
if [ "${FAKE_FAIL:-}" = "$kind" ]; then
    echo "mv: cannot move '$src' to '$dest': No space left on device" >&2
    exit 1
fi
exec "$REAL_MV" "$@"
EOF

cat > "$shims/mktemp" <<'EOF'
#!/bin/sh
template=
for a in "$@"; do template=$a; done
kind=other
case $template in
    */.dist.new.*) kind=mktemp-dist-stage ;;
    */.dist.old.*) kind=mktemp-dist-old ;;
    */.openproxy-server.tmp.*) kind=mktemp-server-tmp ;;
    */.openproxy-version.tmp.*) kind=mktemp-version-tmp ;;
    */openproxy-install.*) kind=mktemp-tmpdir ;;
esac
if [ "${FAKE_FAIL:-}" = "$kind" ]; then
    echo "mktemp: failed to create file via template '$template': No space left on device" >&2
    exit 1
fi
exec "$REAL_MKTEMP" "$@"
EOF

chmod 755 "$shims"/*

# Python launcher for process-group signal tests: resets SIGINT to
# default (a background job without job control inherits it ignored,
# and a shell cannot trap a signal ignored on entry) and starts a
# new session so the test can signal the whole group, like Ctrl-C.
cat > "$sandbox/launch.py" <<'EOF'
import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
signal.signal(signal.SIGTERM, signal.SIG_DFL)
signal.signal(signal.SIGHUP, signal.SIG_DFL)
os.setsid()
os.execvp(sys.argv[1], sys.argv[1:])
EOF

# --- case plumbing ----------------------------------------------------

case_name=
case_dir=
case_install=
case_bin=
case_tmp=
case_out=
case_release_base=
case_tmpdir_override=
fake_fail=
fake_sleep_on=
installer_path=

setup_case() { # $1 name
    case_name=$1
    case_dir=$sandbox/cases/$1
    case_install=$case_dir/share
    case_bin=$case_dir/bin
    case_tmp=$case_dir/tmp
    case_out=$case_dir/installer.out
    case_release_base="file://$release_root"
    case_tmpdir_override=
    fake_fail=
    fake_sleep_on=
    installer_path="$shims:$orig_path"
    mkdir -p "$case_tmp"
}

# Sentinels: pre-existing files that look like staged temps, plus
# unrelated files, in every dir the installer writes to. Cleanup
# must never remove these.
plant_sentinels() {
    mkdir -p "$case_install/web/.dist.new.99999" \
        "$case_install/web/.dist.old.99999" \
        "$case_bin" "$case_tmp/openproxy-install.99999"
    printf 'keep-install\n' > "$case_install/keep.txt"
    printf 'keep-server-tmp\n' > "$case_install/.openproxy-server.tmp.99999"
    printf 'keep-version-tmp\n' > "$case_install/.openproxy-version.tmp.99999"
    printf 'keep-dist-new\n' > "$case_install/web/.dist.new.99999/keep.txt"
    printf 'keep-dist-old\n' > "$case_install/web/.dist.old.99999/keep.txt"
    printf 'keep-bin\n' > "$case_bin/keep.txt"
    printf 'keep-bin-tmp\n' > "$case_bin/.openproxy-server.tmp.99999"
    printf 'keep-tmp\n' > "$case_tmp/keep.txt"
    printf 'keep-tmpdir\n' > "$case_tmp/openproxy-install.99999/keep.txt"
}

assert_sentinels_intact() { # $1 label prefix
    assert_file_eq "$1: sentinel install keep.txt intact" \
        "$case_install/keep.txt" "keep-install"
    assert_file_eq "$1: sentinel staged-looking binary tmp intact" \
        "$case_install/.openproxy-server.tmp.99999" "keep-server-tmp"
    assert_file_eq "$1: sentinel staged-looking VERSION tmp intact" \
        "$case_install/.openproxy-version.tmp.99999" "keep-version-tmp"
    assert_file_eq "$1: sentinel staged-looking .dist.new intact" \
        "$case_install/web/.dist.new.99999/keep.txt" "keep-dist-new"
    assert_file_eq "$1: sentinel staged-looking .dist.old intact" \
        "$case_install/web/.dist.old.99999/keep.txt" "keep-dist-old"
    assert_file_eq "$1: sentinel bin keep.txt intact" \
        "$case_bin/keep.txt" "keep-bin"
    assert_file_eq "$1: sentinel staged-looking wrapper tmp intact" \
        "$case_bin/.openproxy-server.tmp.99999" "keep-bin-tmp"
    assert_file_eq "$1: sentinel tmp keep.txt intact" \
        "$case_tmp/keep.txt" "keep-tmp"
    assert_file_eq "$1: sentinel staged-looking tmpdir intact" \
        "$case_tmp/openproxy-install.99999/keep.txt" "keep-tmpdir"
}

# No staged leftovers beyond the planted 99999 sentinels.
assert_no_staged_leftovers() { # $1 label prefix
    leftovers=$(find "$case_install" "$case_bin" "$case_tmp" \
        \( -name '.openproxy-server.tmp.*' \
        -o -name '.openproxy-version.tmp.*' \
        -o -name '.dist.new.*' \
        -o -name '.dist.old.*' \
        -o -name 'openproxy-install.*' \) \
        ! -name '*.99999' 2>/dev/null)
    assert_eq "$1: no staged temp leftovers" "" "$leftovers"
}

assert_clean_case() { # $1 label prefix
    assert_sentinels_intact "$1"
    assert_no_staged_leftovers "$1"
}

# Run the installer in the foreground; sets installer_rc.
run_installer() { # $1 version, extra args passed through
    version_arg=$1
    shift
    env PATH="$installer_path" \
        HOME="$case_dir/home" \
        TMPDIR="${case_tmpdir_override:-$case_tmp}" \
        OPENPROXY_OS=Linux OPENPROXY_ARCH=x86_64 \
        OPENPROXY_RELEASE_BASE_URL="$case_release_base" \
        FAKE_FAIL="$fake_fail" FAKE_SLEEP_ON="$fake_sleep_on" \
        FAKE_MARKER="$case_dir/marker" FAKE_BIN_DIR="$case_bin" \
        "$installer_shell" "$install_sh" \
        --version "$version_arg" \
        --install-dir "$case_install" --bin-dir "$case_bin" "$@" \
        > "$case_out" 2>&1
    installer_rc=$?
}

# Install 0.2.0 successfully, plant sentinels, and a stale dist
# file; a later failed 0.3.0 upgrade must leave all of it intact.
setup_old_install() { # $1 label prefix
    run_installer 0.2.0
    assert_rc_zero "$1: setup install 0.2.0" "$installer_rc"
    plant_sentinels
    printf 'stale\n' > "$case_install/web/dist/stale.txt"
}

assert_old_install_intact() { # $1 label prefix
    assert_file_eq "$1: VERSION still 0.2.0" "$case_install/VERSION" "0.2.0"
    assert_file_eq "$1: dashboard still 0.2.0" \
        "$case_install/web/dist/index.html" "<html>dashboard 0.2.0</html>"
    assert_exists "$1: stale dist file still present" \
        "$case_install/web/dist/stale.txt"
    wrapper_version=$("$case_bin/openproxy-server" --version 2>/dev/null)
    assert_eq "$1: wrapper/binary still 0.2.0" \
        "openproxy-server 0.2.0" "$wrapper_version"
}

assert_new_install() { # $1 label prefix
    assert_file_eq "$1: VERSION is 0.3.0" "$case_install/VERSION" "0.3.0"
    assert_file_eq "$1: dashboard is 0.3.0" \
        "$case_install/web/dist/index.html" "<html>dashboard 0.3.0</html>"
    wrapper_version=$("$case_bin/openproxy-server" --version 2>/dev/null)
    assert_eq "$1: wrapper/binary is 0.3.0" \
        "openproxy-server 0.3.0" "$wrapper_version"
}

mode_of() { # portable-ish permission bits
    if stat -c %a "$1" >/dev/null 2>&1; then
        stat -c %a "$1"
    else
        stat -f %Lp "$1"
    fi
}

# --- cases: help / dry-run / bad args write nothing -------------------

setup_case meta
"$installer_shell" "$install_sh" --help > "$case_out" 2>&1
assert_rc_zero "help: exits 0" "$?"
assert_contains "help: prints usage" "$case_out" "Usage: install.sh"
"$installer_shell" "$install_sh" --bogus > "$case_out" 2>&1
assert_eq "unknown arg: exits 2" "2" "$?"
run_installer 0.3.0 --dry-run
assert_rc_zero "dry-run: exits 0" "$installer_rc"
assert_contains "dry-run: prints plan" "$case_out" "dry run"
assert_not_exists "dry-run: install dir not created" "$case_install"
assert_not_exists "dry-run: bin dir not created" "$case_bin"
assert_eq "dry-run: tmp dir untouched" "" "$(ls -A "$case_tmp")"

# --- case: fresh install ----------------------------------------------

setup_case fresh
plant_sentinels
run_installer 0.3.0
assert_rc_zero "fresh install: exits 0" "$installer_rc"
assert_new_install "fresh install"
assert_eq "fresh install: dashboard dir mode follows umask (not mktemp 700)" \
    "755" "$(mode_of "$case_install/web/dist")"
assert_eq "fresh install: VERSION mode follows umask (not mktemp 600)" \
    "644" "$(mode_of "$case_install/VERSION")"
assert_clean_case "fresh install"

# --- case: upgrade replaces binary/dashboard, drops stale dist --------

setup_case upgrade
setup_old_install "upgrade"
run_installer 0.3.0
assert_rc_zero "upgrade: exits 0" "$installer_rc"
assert_new_install "upgrade"
assert_not_exists "upgrade: stale dist file gone" \
    "$case_install/web/dist/stale.txt"
assert_clean_case "upgrade"
# Idempotent re-run.
run_installer 0.3.0
assert_rc_zero "upgrade: same-version re-run exits 0" "$installer_rc"
assert_new_install "upgrade re-run"
assert_clean_case "upgrade re-run"

# --- case: bin dir == install dir (wrapper skipped) -------------------

setup_case same-dir
plant_sentinels
case_bin=$case_install
run_installer 0.3.0
assert_rc_zero "bin==install: exits 0" "$installer_rc"
assert_file_eq "bin==install: VERSION is 0.3.0" "$case_install/VERSION" "0.3.0"
binary_version=$("$case_install/openproxy-server" --version 2>/dev/null)
assert_eq "bin==install: real binary in place (not wrapper)" \
    "openproxy-server 0.3.0" "$binary_version"
# case_bin == case_install here, so the bin sentinels live in the
# original (unused) bin dir; check the install/tmp sentinels and
# staged leftovers directly instead of assert_clean_case.
assert_file_eq "bin==install: sentinel staged-looking binary tmp intact" \
    "$case_install/.openproxy-server.tmp.99999" "keep-server-tmp"
assert_file_eq "bin==install: sentinel staged-looking .dist.new intact" \
    "$case_install/web/.dist.new.99999/keep.txt" "keep-dist-new"
assert_no_staged_leftovers "bin==install"

# --- case: wget downloader (no curl on PATH) --------------------------

setup_case wget
plant_sentinels
restricted=$sandbox/restricted-bin
mkdir -p "$restricted"
for tool in uname mkdir sha256sum shasum awk tr sed head tail chmod rm \
        gzip sleep basename dirname stat ls grep find; do
    tool_path=$(command -v "$tool" 2>/dev/null) \
        && ln -s "$tool_path" "$restricted/$tool"
done
for tool in wget cp tar cat mv mktemp; do
    cp "$shims/$tool" "$restricted/$tool"
    chmod 755 "$restricted/$tool"
done
installer_path=$restricted
run_installer 0.3.0
assert_rc_zero "wget install: exits 0" "$installer_rc"
assert_new_install "wget install"
assert_clean_case "wget install"

# --- case: tampered asset rejected, old install intact ----------------

setup_case tamper
setup_old_install "tamper"
case_release_base="file://$sandbox/release-tampered"
run_installer 0.3.0
assert_rc_nonzero "tamper: exits nonzero" "$installer_rc"
assert_contains "tamper: SHA-256 mismatch reported" \
    "$case_out" "SHA-256 mismatch"
assert_old_install_intact "tamper"
assert_clean_case "tamper"

# --- cases: simulated disk-full / failure at each phase ---------------
# Each runs as a 0.2.0 -> 0.3.0 upgrade; every pre-commit failure
# must leave the whole previous install intact with no staged
# leftovers and all sentinels untouched.

for fail_mode in download-binary download-web download-sums extract \
        cp-binary cp-dist wrapper-cat mktemp-dist-stage \
        mktemp-server-tmp mktemp-version-tmp mv-binary; do
    setup_case "fail-$fail_mode"
    setup_old_install "fail $fail_mode"
    fake_fail=$fail_mode
    run_installer 0.3.0
    assert_rc_nonzero "fail $fail_mode: exits nonzero" "$installer_rc"
    assert_old_install_intact "fail $fail_mode"
    assert_clean_case "fail $fail_mode"
done

# Commit-phase rename failures: staged temps are still cleaned and
# VERSION (renamed last) still claims the old version. An
# already-renamed binary/dashboard is not rolled back (documented
# in install.sh), but a moved-aside previous dashboard must be
# restored when the dashboard rename itself fails.
setup_case fail-mv-dist
setup_old_install "fail mv-dist"
fake_fail=mv-dist
run_installer 0.3.0
assert_rc_nonzero "fail mv-dist: exits nonzero" "$installer_rc"
assert_file_eq "fail mv-dist: previous dashboard restored" \
    "$case_install/web/dist/index.html" "<html>dashboard 0.2.0</html>"
assert_exists "fail mv-dist: stale dist file restored with it" \
    "$case_install/web/dist/stale.txt"
assert_file_eq "fail mv-dist: VERSION still 0.2.0" \
    "$case_install/VERSION" "0.2.0"
assert_clean_case "fail mv-dist"

setup_case fail-mv-wrapper
setup_old_install "fail mv-wrapper"
fake_fail=mv-wrapper
run_installer 0.3.0
assert_rc_nonzero "fail mv-wrapper: exits nonzero" "$installer_rc"
assert_file_eq "fail mv-wrapper: VERSION still 0.2.0" \
    "$case_install/VERSION" "0.2.0"
assert_clean_case "fail mv-wrapper"

setup_case fail-mv-version
setup_old_install "fail mv-version"
fake_fail=mv-version
run_installer 0.3.0
assert_rc_nonzero "fail mv-version: exits nonzero" "$installer_rc"
assert_file_eq "fail mv-version: VERSION still 0.2.0" \
    "$case_install/VERSION" "0.2.0"
assert_clean_case "fail mv-version"

setup_case fail-mktemp-dist-old
setup_old_install "fail mktemp-dist-old"
fake_fail=mktemp-dist-old
run_installer 0.3.0
assert_rc_nonzero "fail mktemp-dist-old: exits nonzero" "$installer_rc"
assert_file_eq "fail mktemp-dist-old: previous dashboard left in place" \
    "$case_install/web/dist/index.html" "<html>dashboard 0.2.0</html>"
assert_file_eq "fail mktemp-dist-old: VERSION still 0.2.0" \
    "$case_install/VERSION" "0.2.0"
assert_clean_case "fail mktemp-dist-old"

# --- case: TMPDIR unusable (mktemp cannot create download dir) --------

setup_case bad-tmpdir
plant_sentinels
case_tmpdir_override=$case_dir/no-such-dir
run_installer 0.3.0
assert_rc_nonzero "bad TMPDIR: exits nonzero" "$installer_rc"
assert_contains "bad TMPDIR: error names temp dir" \
    "$case_out" "could not create a temporary directory"
assert_not_exists "bad TMPDIR: no binary installed" \
    "$case_install/openproxy-server"
assert_not_exists "bad TMPDIR: no VERSION installed" "$case_install/VERSION"
assert_not_exists "bad TMPDIR: no dashboard installed" \
    "$case_install/web/dist"
assert_clean_case "bad TMPDIR"

# --- case: destination is a pre-existing directory --------------------

setup_case dest-is-dir
setup_old_install "dest-is-dir"
rm "$case_install/openproxy-server"
mkdir -p "$case_install/openproxy-server"
printf 'user-data\n' > "$case_install/openproxy-server/keep.txt"
run_installer 0.3.0
assert_rc_nonzero "dest-is-dir: exits nonzero" "$installer_rc"
assert_contains "dest-is-dir: refusal reported" \
    "$case_out" "is a directory; refusing to overwrite"
assert_file_eq "dest-is-dir: user directory contents intact" \
    "$case_install/openproxy-server/keep.txt" "user-data"
assert_file_eq "dest-is-dir: VERSION still 0.2.0" \
    "$case_install/VERSION" "0.2.0"
assert_file_eq "dest-is-dir: dashboard still 0.2.0" \
    "$case_install/web/dist/index.html" "<html>dashboard 0.2.0</html>"
assert_clean_case "dest-is-dir"

# --- cases: interruption (INT/TERM/HUP) mid-phase ---------------------
# $1 label, $2 signal, $3 pid|group, $4 FAKE_SLEEP_ON phase,
# $5 expected exit code. "pid" signals only the installer process
# (like `kill <pid>` / timeout); "group" signals its whole process
# group (like Ctrl-C) via the python launcher.

run_interrupt_case() {
    label=$1 signal=$2 mode=$3 phase=$4 expected_rc=$5
    setup_case "interrupt-$label"
    setup_old_install "interrupt $label"
    if [ "$mode" = group ] && ! command -v python3 >/dev/null 2>&1; then
        skip "interrupt $label: python3 not available for process-group launch"
        return 0
    fi
    fake_sleep_on=$phase
    rm -f "$case_dir/marker"
    if [ "$mode" = group ]; then
        env PATH="$installer_path" \
            HOME="$case_dir/home" TMPDIR="$case_tmp" \
            OPENPROXY_OS=Linux OPENPROXY_ARCH=x86_64 \
            OPENPROXY_RELEASE_BASE_URL="$case_release_base" \
            FAKE_FAIL= FAKE_SLEEP_ON="$fake_sleep_on" \
            FAKE_MARKER="$case_dir/marker" FAKE_BIN_DIR="$case_bin" \
            python3 "$sandbox/launch.py" \
            "$installer_shell" "$install_sh" --version 0.3.0 \
            --install-dir "$case_install" --bin-dir "$case_bin" \
            > "$case_out" 2>&1 &
    else
        env PATH="$installer_path" \
            HOME="$case_dir/home" TMPDIR="$case_tmp" \
            OPENPROXY_OS=Linux OPENPROXY_ARCH=x86_64 \
            OPENPROXY_RELEASE_BASE_URL="$case_release_base" \
            FAKE_FAIL= FAKE_SLEEP_ON="$fake_sleep_on" \
            FAKE_MARKER="$case_dir/marker" FAKE_BIN_DIR="$case_bin" \
            "$installer_shell" "$install_sh" --version 0.3.0 \
            --install-dir "$case_install" --bin-dir "$case_bin" \
            > "$case_out" 2>&1 &
    fi
    installer_pid=$!
    # Wait until the shim is mid-phase (partial output written).
    waited=0
    while [ ! -f "$case_dir/marker" ] && [ "$waited" -lt 100 ]; do
        sleep 0.1
        waited=$((waited + 1))
    done
    if [ ! -f "$case_dir/marker" ]; then
        not_ok "interrupt $label: shim reached $phase phase" \
            "marker never appeared; output: $(cat "$case_out")"
        kill -9 "$installer_pid" 2>/dev/null
        wait "$installer_pid" 2>/dev/null
        return 0
    fi
    shim_pid=$(cat "$case_dir/marker")
    if [ "$mode" = group ]; then
        kill -"$signal" -"$installer_pid"
    else
        kill -"$signal" "$installer_pid"
    fi
    # Poll for exit; a zombie still answers kill -0 until waited
    # for, so check /proc state where available.
    waited=0
    while [ "$waited" -lt 100 ]; do
        if [ -r "/proc/$installer_pid/stat" ]; then
            proc_state=$(awk '{print $3}' "/proc/$installer_pid/stat" 2>/dev/null)
            [ "$proc_state" = Z ] && break
            [ -z "$proc_state" ] && break
        elif ! kill -0 "$installer_pid" 2>/dev/null; then
            break
        fi
        sleep 0.1
        waited=$((waited + 1))
    done
    if [ "$waited" -ge 100 ]; then
        not_ok "interrupt $label: installer exits promptly on $signal" \
            "still running after 10s"
        kill -9 -"$installer_pid" 2>/dev/null
        kill -9 "$installer_pid" 2>/dev/null
    fi
    wait "$installer_pid" 2>/dev/null
    installer_rc=$?
    assert_eq "interrupt $label: exit code $expected_rc" \
        "$expected_rc" "$installer_rc"
    if kill -0 "$shim_pid" 2>/dev/null; then
        not_ok "interrupt $label: phase child reaped (no orphan)" \
            "shim pid $shim_pid still alive"
        kill -9 "$shim_pid" 2>/dev/null
    else
        ok "interrupt $label: phase child reaped (no orphan)"
    fi
    assert_old_install_intact "interrupt $label"
    assert_clean_case "interrupt $label"
}

run_interrupt_case term-download TERM pid download-binary 143
run_interrupt_case int-cp-binary INT group cp-binary 130
run_interrupt_case term-cp-dist TERM pid cp-dist 143
run_interrupt_case hup-extract HUP pid extract 129
run_interrupt_case int-download INT group download-web 130

# --- case: piped in (curl | sh), spaces in paths, TMPDIR slash --------
# The installer's stdin is the script itself; backgrounded phase
# commands must not consume it, and staged paths with spaces must
# still be created, renamed, and cleaned up correctly.

setup_case piped-spaces
case_install="$case_dir/share dir"
case_bin="$case_dir/bin dir"
case_tmpdir_override="$case_tmp/"
plant_sentinels
"$REAL_CAT" "$install_sh" | env PATH="$installer_path" \
    HOME="$case_dir/home" TMPDIR="$case_tmpdir_override" \
    OPENPROXY_OS=Linux OPENPROXY_ARCH=x86_64 \
    OPENPROXY_RELEASE_BASE_URL="$case_release_base" \
    FAKE_FAIL= FAKE_SLEEP_ON= \
    FAKE_MARKER="$case_dir/marker" FAKE_BIN_DIR="$case_bin" \
    "$installer_shell" -s -- --version 0.3.0 \
    --install-dir "$case_install" --bin-dir "$case_bin" \
    > "$case_out" 2>&1
installer_rc=$?
assert_rc_zero "piped-spaces: exits 0" "$installer_rc"
assert_new_install "piped-spaces"
assert_clean_case "piped-spaces"

# --- summary ----------------------------------------------------------

echo
echo "install.sh tests: $pass_count passed, $fail_count failed, $skip_count skipped"
[ "$fail_count" -eq 0 ]
