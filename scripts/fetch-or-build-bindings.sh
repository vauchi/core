#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Fetch prebuilt platform bindings or build from source.
#
# Supply-chain boundary (vauchi/private#807 Step 2):
#   The `vauchi-prebuild` generic package registry is writable by Developer
#   pipelines and its tarballs are unsigned. Fast-forward merges preserve
#   commit SHAs, so a release tag pipeline MUST NOT trust unsigned prebuild
#   artifacts.
#
#   - Stable (`vX.Y.Z`), RC (`vX.Y.Z-rc.N`), unset, or malformed tags always
#     build cleanly from source via `./scripts/build-bindings.sh`.
#   - Strict dev tags (`vX.Y.Z-dev.N`) may reuse the prebuild cache and fall
#     back to `./scripts/build-bindings.sh` on a miss or incomplete archive.

set -eu

usage() {
    echo "Usage: $0 --apple | --android" >&2
    exit 2
}

if [ "$#" -ne 1 ]; then
    usage
fi

case "$1" in
    --apple)   platform="apple" ;;
    --android) platform="android" ;;
    *)         usage ;;
esac

is_uint() {
    case "$1" in
        ""|*[!0-9]*) return 1 ;;
        *) return 0 ;;
    esac
}

is_dev_tag() {
    # Strict v<major>.<minor>.<patch>-dev.<num>, immune to newlines/suffixes.
    case "$1" in
        v*.*.*-dev.*) ;;
        *) return 1 ;;
    esac
    rest=${1#v}
    semver=${rest%%-dev.*}
    devnum=${rest#*-dev.}
    [ "${semver}-dev.${devnum}" = "$rest" ] || return 1
    major=${semver%%.*}
    rem=${semver#*.}
    minor=${rem%%.*}
    patch=${rem#*.}
    [ "${major}.${minor}.${patch}" = "$semver" ] || return 1
    is_uint "$major" && is_uint "$minor" && is_uint "$patch" && is_uint "$devnum"
}

tag=${CI_COMMIT_TAG:-}

if ! is_dev_tag "$tag"; then
    echo "Building ${platform} bindings from source (tag '${tag:-<unset>}' does not trust unsigned vauchi-prebuild cache; private#807)."
    exec ./scripts/build-bindings.sh "--${platform}"
fi

tarball="bindings-${platform}.tar.gz"
url="${CI_API_V4_URL}/projects/${CI_PROJECT_ID}/packages/generic/vauchi-prebuild/${CI_COMMIT_SHA}/${tarball}"

echo "Dev tag ${tag}: checking for prebuild ${platform} bindings at SHA ${CI_COMMIT_SHA}..."
http_code=$(curl -s -o "$tarball" -w "%{http_code}" \
    --header "JOB-TOKEN: ${CI_JOB_TOKEN}" \
    "$url" || true)

if [ "$http_code" != "200" ]; then
    rm -f "$tarball"
    echo "No prebuild found (HTTP ${http_code:-000}) — building ${platform} from scratch."
    exec ./scripts/build-bindings.sh "--${platform}"
fi

echo "Found prebuild ${platform} bindings — extracting."
mkdir -p target/bindings
if ! tar xzf "$tarball" -C target/bindings; then
    rm -f "$tarball"
    echo "Prebuild archive extraction failed — building ${platform} from scratch."
    exec ./scripts/build-bindings.sh "--${platform}"
fi
rm -f "$tarball"

if [ "$platform" = "apple" ]; then
    # Prebuild uses --release-only (device ARM64 only, for speed).
    # Tag pipelines need sim lib too for xcframework packaging.
    # Self-healing: rebuild all targets if prebuild is incomplete.
    if [ ! -f "target/bindings/ios/libs/libvauchi_platform_sim.a" ]; then
        echo "Prebuild lacks simulator library — rebuilding full Apple targets..."
        exec ./scripts/build-bindings.sh --apple
    fi
    echo "Prebuild complete (device + simulator)."
fi
