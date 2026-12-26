#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Stable and RC release tags must never trust unsigned vauchi-prebuild tarballs
# from the generic package registry (private#807 Step 2): any Developer pipeline
# can upload to that registry, and fast-forward merges preserve commit SHAs.

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
SCRIPT="$ROOT/scripts/fetch-or-build-bindings.sh"
BUILD_YML="$ROOT/ci/build.yml"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT HUP INT TERM

failures=0
fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

# 1. Verify ci/build.yml delegates both build:apple and build:android to the helper
#    and contains no direct unsigned vauchi-prebuild download.
job_block() {
    awk -v job="$1" '
        $0 == job ":" { in_job = 1 }
        in_job && $0 != job ":" && /^[^[:space:]#]/ { exit }
        in_job { print }
    ' "$BUILD_YML"
}

apple_job=$(job_block build:apple)
android_job=$(job_block build:android)

printf '%s\n' "$apple_job" | grep -qE '^[[:space:]]*-[[:space:]]*\./scripts/fetch-or-build-bindings\.sh --apple$' \
    || fail "build:apple must delegate to ./scripts/fetch-or-build-bindings.sh --apple"
printf '%s\n' "$android_job" | grep -qE '^[[:space:]]*-[[:space:]]*\./scripts/fetch-or-build-bindings\.sh --android$' \
    || fail "build:android must delegate to ./scripts/fetch-or-build-bindings.sh --android"
if printf '%s\n%s\n' "$apple_job" "$android_job" | grep -q 'vauchi-prebuild'; then
    fail "build:apple/build:android must not inline direct vauchi-prebuild downloads"
fi

if [ ! -x "$SCRIPT" ]; then
    fail "helper script missing or not executable: $SCRIPT"
    exit 1
fi

# 2. Behavioral tests against stubbed curl + build-bindings.sh.
mkdir -p "$TMP/bin" "$TMP/work/scripts"
cp "$SCRIPT" "$TMP/work/scripts/fetch-or-build-bindings.sh"

cat > "$TMP/work/scripts/build-bindings.sh" <<'EOF'
#!/bin/sh
set -eu
printf 'build %s\n' "$*" >> "$TRACE_LOG"
EOF
chmod +x "$TMP/work/scripts/build-bindings.sh"

cat > "$TMP/bin/curl" <<'EOF'
#!/bin/sh
set -eu
printf 'curl %s\n' "$*" >> "$TRACE_LOG"
out=""
while [ "$#" -gt 0 ]; do
    if [ "$1" = "-o" ]; then
        out="$2"
        shift 2
        continue
    fi
    shift
done
if [ "${FAKE_CURL_HTTP:-404}" = "200" ] && [ -n "$out" ]; then
    cp "$FAKE_TARBALL" "$out"
fi
printf '%s' "${FAKE_CURL_HTTP:-404}"
EOF
chmod +x "$TMP/bin/curl"

# Prepare valid prebuild tarballs for dev-tag fast-path test.
mkdir -p "$TMP/tar_apple/ios/libs" "$TMP/tar_apple/macos" \
         "$TMP/tar_apple_nosim/ios/libs" "$TMP/tar_apple_nosim/macos" \
         "$TMP/tar_android/android"
: > "$TMP/tar_apple/ios/libs/libvauchi_platform_sim.a"
: > "$TMP/tar_apple_nosim/ios/libs/libvauchi_platform_device.a"
: > "$TMP/tar_android/android/marker"
tar czf "$TMP/apple.tar.gz" -C "$TMP/tar_apple" ios macos
tar czf "$TMP/apple-nosim.tar.gz" -C "$TMP/tar_apple_nosim" ios macos
tar czf "$TMP/android.tar.gz" -C "$TMP/tar_android" android

run_case() {
    desc=$1
    platform=$2
    tag=$3
    expect_curl=$4
    expect_build=$5
    fake_http=${6:-200}
    tarball=${7:-$TMP/apple.tar.gz}

    rm -rf "$TMP/work/target" "$TMP/trace.log"
    : > "$TMP/trace.log"
    (
        cd "$TMP/work"
        PATH="$TMP/bin:$PATH" \
        TRACE_LOG="$TMP/trace.log" \
        FAKE_CURL_HTTP="$fake_http" \
        FAKE_TARBALL="$tarball" \
        CI_COMMIT_TAG="$tag" \
        CI_COMMIT_SHA="deadbeef1234" \
        CI_API_V4_URL="https://gitlab.example/api/v4" \
        CI_PROJECT_ID="123" \
        CI_JOB_TOKEN="test-token" \
            sh ./scripts/fetch-or-build-bindings.sh "--$platform" >/dev/null
    )

    got_curl=$(grep -c '^curl ' "$TMP/trace.log" || true)
    got_build=$(grep -c "^build --$platform\$" "$TMP/trace.log" || true)
    if [ "$got_curl" -ne "$expect_curl" ] || [ "$got_build" -ne "$expect_build" ]; then
        fail "$desc (expected curl=$expect_curl build=$expect_build, got curl=$got_curl build=$got_build)"
    else
        echo "PASS: $desc"
    fi
}

for p in apple android; do
    run_case "stable tag v0.114.0 ($p) never fetches unsigned prebuild" "$p" "v0.114.0" 0 1
    run_case "RC tag v0.114.0-rc.1 ($p) never fetches unsigned prebuild" "$p" "v0.114.0-rc.1" 0 1
    run_case "unset tag ($p) fails closed and builds from source" "$p" "" 0 1
    run_case "malformed dev tag v0.114.0-dev.1-evil ($p) fails closed" "$p" "v0.114.0-dev.1-evil" 0 1
done

run_case "dev tag v0.114.0-dev.7 (apple) uses complete prebuild" apple "v0.114.0-dev.7" 1 0 200 "$TMP/apple.tar.gz"
run_case "dev tag v0.114.0-dev.7 (apple) rebuilds when sim lib missing" apple "v0.114.0-dev.7" 1 1 200 "$TMP/apple-nosim.tar.gz"
run_case "dev tag v0.114.0-dev.7 (android) uses prebuild" android "v0.114.0-dev.7" 1 0 200 "$TMP/android.tar.gz"
run_case "dev tag v0.114.0-dev.7 (android) rebuilds on 404 miss" android "v0.114.0-dev.7" 1 1 404 "$TMP/android.tar.gz"
run_case "newline-injected tag fails closed" apple "$(printf 'v0.114.0-rc.1\nv0.114.0-dev.1')" 0 1

# Invalid platform argument exits non-zero without curling or building.
rm -f "$TMP/trace.log"
: > "$TMP/trace.log"
if (cd "$TMP/work" && PATH="$TMP/bin:$PATH" TRACE_LOG="$TMP/trace.log" sh ./scripts/fetch-or-build-bindings.sh --windows 2>/dev/null); then
    fail "invalid platform argument must fail"
elif [ -s "$TMP/trace.log" ]; then
    fail "invalid platform argument must not invoke curl or build-bindings.sh"
else
    echo "PASS: invalid platform argument rejected"
fi

if [ "$failures" -ne 0 ]; then
    echo "$failures failure(s)" >&2
    exit 1
fi
