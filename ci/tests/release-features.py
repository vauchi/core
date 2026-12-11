#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The features a release build of Core's app and binding crates turns on.

Release builds take default features: the Rust shells build vauchi-app
with its defaults, and the release bindings build vauchi-cabi and
vauchi-platform with theirs (scripts/build-bindings.sh, ci/package.yml).
This follows each of the three defaults through the [features] tables of
vauchi-cabi, vauchi-platform, vauchi-app and vauchi-core, and through the
features a crate asks of another in [dependencies], as cargo resolves
them, and prints one `ok:` or `FAIL:` line per rule (vauchi/private#1568):

- the build has the cohort runtime: vauchi-app's notice-core, and
  vauchi-core's notice-core and network-http, without which vauchi-core
  builds notice-core code but no cohort runtime and does not compile;
- it reaches no dev-build, the marker every dev-only feature implies and
  vauchi-app/build.rs refuses in a tag pipeline (private#794);
- it turns on only features of RELEASE below. Every other feature counts
  as not for release: the test-only ones (testing, test-kdf,
  test-support), the tooling ones (schema-gen, diagnostic-*, flame) and
  any feature added later, until someone adds it here on purpose;
- the dev-only features of the bindings still imply dev-build.

Usage: release-features.py ROOT [CRATE=MANIFEST ...]
ROOT is the core checkout; a CRATE=MANIFEST pair reads that file in place
of ROOT/CRATE/Cargo.toml (the fixtures of notice-core-hosts.test.sh).

What it does not model: target-specific dependency tables, dependencies
renamed with `package =`, and a member's `default-features` without a
workspace entry that also turns them off; none occurs among these four.
"""

import sys
import tomllib
from pathlib import Path

CRATES = ("vauchi-cabi", "vauchi-platform", "vauchi-app", "vauchi-core")

RELEASE = {
    "vauchi-cabi": {"default", "notice-core"},
    "vauchi-platform": {"default", "content-updates", "notice-core"},
    "vauchi-app": {
        "default", "storage", "network-rustls", "network-http",
        "content-updates", "notice-core",
    },
    "vauchi-core": {
        "storage", "network", "network-rustls", "network-http", "notice-core",
    },
}

DEV_FEATURES = (
    ("vauchi-app", "dev-local-content"),
    ("vauchi-cabi", "dev-logging"),
    ("vauchi-platform", "dev-logging"),
    ("vauchi-platform", "dev-local-content"),
)


def load(root, overrides):
    manifests = {
        crate: tomllib.loads(Path(overrides.get(crate, root / crate / "Cargo.toml")).read_text())
        for crate in CRATES
    }
    workspace = tomllib.loads((root / "Cargo.toml").read_text())
    return manifests, workspace.get("workspace", {}).get("dependencies", {})


def asks(manifests, workspace_deps, crate, dep):
    """What `crate` asks of `dep` in [dependencies]: (defaults on, features)."""
    entry = manifests[crate].get("dependencies", {}).get(dep)
    if entry is None:
        return None
    if not isinstance(entry, dict):
        return True, []
    defaults = entry.get("default-features", True)
    features = list(entry.get("features", []))
    if entry.get("workspace"):
        shared = workspace_deps.get(dep, {})
        if isinstance(shared, dict):
            defaults = defaults and shared.get("default-features", True)
            features += shared.get("features", [])
    return defaults, features


def resolve(manifests, workspace_deps, crate, wanted):
    on = {name: set() for name in CRATES}
    built = set()
    queue = [(crate, feature) for feature in wanted]

    def build(name):
        if name in built:
            return
        built.add(name)
        for dep in CRATES:
            asked = asks(manifests, workspace_deps, name, dep)
            if asked is None:
                continue
            defaults, features = asked
            queue.extend((dep, feature) for feature in (["default"] if defaults else []) + features)

    build(crate)
    while queue:
        name, feature = queue.pop()
        build(name)
        table = manifests[name].get("features", {})
        if feature in on[name] or (feature != "default" and feature not in table):
            continue  # done, or the implicit feature of an optional dependency
        on[name].add(feature)
        for item in table.get(feature, []):
            if item.startswith("dep:"):
                continue
            if "/" in item:
                dep, dep_feature = item.split("/", 1)
                dep = dep.rstrip("?")
                if dep in on:
                    queue.append((dep, dep_feature))
            else:
                queue.append((name, item))
    return on


def main(argv):
    root = Path(argv[1])
    overrides = dict(arg.split("=", 1) for arg in argv[2:])
    manifests, workspace_deps = load(root, overrides)
    failed = False

    def rule(holds, what, detail=""):
        nonlocal failed
        if holds:
            print(f"ok: {what}")
        else:
            print(f"FAIL: {what}{': ' + detail if detail else ''}")
            failed = True

    for crate in ("vauchi-app", "vauchi-cabi", "vauchi-platform"):
        on = resolve(manifests, workspace_deps, crate, ["default"])
        rule(
            "notice-core" in on["vauchi-app"] and {"notice-core", "network-http"} <= on["vauchi-core"],
            f"{crate}'s default builds the cohort runtime",
        )
        rule("dev-build" not in on["vauchi-app"], f"{crate}'s default reaches no dev-build")
        extra = sorted(f"{name}/{feature}" for name in CRATES for feature in on[name] - RELEASE[name])
        rule(not extra, f"{crate}'s default turns on only release features", " ".join(extra))

    for crate, feature in DEV_FEATURES:
        on = resolve(manifests, workspace_deps, crate, [feature])
        rule("dev-build" in on["vauchi-app"], f"{crate}'s {feature} implies dev-build")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
