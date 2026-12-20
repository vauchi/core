#!/bin/sh

# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later

# Behaviour of scripts/bump-consumer-pins.sh (bump:consumer-pins, #434):
# local bare repos stand in for the consumers, and fake curl / cargo
# record what the script asks of GitLab and Cargo.
#
# Needs CORE_PINS (path to vauchi/scripts' scripts/core-pins.py).

set -eu

CORE_PINS=${CORE_PINS:?set CORE_PINS to vauchi/scripts/scripts/core-pins.py}
HERE=$(cd "$(dirname "$0")/../.." && pwd)
python3 - "$HERE/ci/consumer-pins.json" "$HERE/ci/publish-and-trigger.yml" <<'PY'
import json
from pathlib import Path
import sys

consumers = json.loads(Path(sys.argv[1]).read_text())["consumers"]
cargo_consumers = {entry["repo"] for entry in consumers if entry["kind"] == "cargo"}
assert "linux-app" in cargo_consumers, "linux-app must receive Core version bumps"
assert "gtk-display" not in cargo_consumers, "the GTK display depends on the contract alone"
repos = {entry["repo"] for entry in consumers}
assert "qt-display" not in repos, "the Qt display replays its contract's fixtures from contract-ref, so no Core release bumps it (ADR-078 decision 10, private#1029)"
assert not repos & {"linux-gtk", "linux-qt"}, "GitLab's API does not find a project by its earlier path"
assert "windows-app" in repos and "windows" not in repos, "the Windows app's CABI pin is bumped under its project name (ADR-078 step 4)"
assert "cli-display" not in repos and "cli" not in repos, "cli-display holds only its contract-only display library (ADR-078 step 3, private#1233)"
assert not {"tui", "tui-display"} & repos, "tui-display holds only its display library, which links no Core (owner, 2026-11-24, private#1233)"
android = {entry["repo"] for entry in consumers if entry["kind"] == "gradle"}
assert android == {"android-app"}, "the renamed Android application is the Gradle Core consumer"
trigger = Path(sys.argv[2]).read_text().split("trigger:android:\n", 1)[1]
assert "    project: vauchi/android-app\n" in trigger, "Android release notification must use the current project path"
matrix = [line for line in Path(sys.argv[2]).read_text().splitlines() if "DOWNSTREAM:" in line]
assert all("vauchi/gtk-display" not in line for line in matrix), "Core RC verification must not target the display"
assert all("vauchi/cli" not in line and "vauchi/tui" not in line for line in matrix), "Core RC verification targets apps, not terminal display libraries"
PY
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

git_quiet() { git -c init.defaultBranch=main -c user.name=t -c user.email=t@example.invalid "$@" >/dev/null 2>&1; }

remote() {
    name=$1
    shift
    git_quiet init -q "$T/src/$name"
    while [ "$#" -gt 1 ]; do
        mkdir -p "$(dirname "$T/src/$name/$1")"
        printf '%s' "$2" > "$T/src/$name/$1"
        shift 2
    done
    git_quiet -C "$T/src/$name" add -A
    git_quiet -C "$T/src/$name" commit -q -m init
    git_quiet clone -q --bare "$T/src/$name" "$T/remotes/$name.git"
}

CARGO_TOML='[dependencies]
vauchi-core = { git = "https://gitlab.com/vauchi/core.git", tag = "v0.69.0", version = "=0.69.0" }
vauchi-app = { git = "https://gitlab.com/vauchi/core.git", tag = "v0.69.0", version = "=0.69.0" }
'
mkdir -p "$T/remotes" "$T/bin"
remote cli Cargo.toml "$CARGO_TOML
[workspace]
members = [\"cli-display\"]
" cli-display/Cargo.toml '[package]
name = "cli-display"
version = "0.1.0"
[dependencies]
vauchi-contract = { git = "https://gitlab.com/vauchi/contract.git", tag = "v0.1.0", version = "=0.1.0" }
' Cargo.lock "# lock
" supply-chain/config.toml "# vet
"
remote qt-display core-ref "v0.70.0
"
remote tui Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"
git_quiet -C "$T/src/tui" push -q "$T/remotes/tui.git" HEAD:refs/heads/chore/bump-core-0.70.0
remote e2e README.md "no manifest
"
remote relay Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"
git_quiet -C "$T/src/relay" push -q "$T/remotes/relay.git" HEAD:refs/heads/chore/bump-core-0.70.0
# web-demo: GitLab refuses the MR. gtk-display: cargo update fails.
remote web-demo Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"
remote gtk-display Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"

cat > "$T/table.json" <<'EOF'
{ "consumers": [
  { "repo": "cli", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "qt-display", "kind": "ref-file", "file": "core-ref", "bumped_by": "bump:consumer-pins" },
  { "repo": "tui", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "e2e", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "relay", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "web-demo", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "gtk-display", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "android", "kind": "gradle", "file": "app/build.gradle.kts", "bumped_by": "trigger:android" }
] }
EOF

# Fake curl: answers the GitLab calls the script makes and logs them.
# tui has an open MR for its branch; relay's branch has none. cli has a
# ready MR (!3) with a running pipeline, so its bump MR must queue behind
# it (ready queue, vauchi/private#1179).
cat > "$T/bin/curl" <<'EOF'
#!/bin/sh
out=""; method=GET; url=""; data=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift ;;
        --request) method=$2; shift ;;
        --data) data=$2; shift ;;
        -w|--header) shift ;;
        -*) ;;
        *) url=$1 ;;
    esac
    shift
done
printf '%s\n' "$method $url $data" >> "$FAKE_LOG"
case "$method $url" in
    "GET "*/user) [ -n "${FAKE_USER_STATUS:-}" ] && { printf '%s' '{}' > "$out"; printf '%s' "$FAKE_USER_STATUS"; exit 0; }
        body='{"name":"Vauchi Bot","email":"bot@example.invalid"}'; status=200 ;;
    "GET "*vauchi%2Ftui/merge_requests*) body='[{"web_url":"https://gitlab.example/tui/-/merge_requests/7"}]'; status=200 ;;
    "GET "*vauchi%2Fcli/merge_requests\?state=opened\&per_page=100)
        body='[{"iid":3,"draft":false},{"iid":41,"draft":true}]'; status=200 ;;
    "GET "*vauchi%2Fcli/merge_requests/3) body='{"iid":3,"head_pipeline":{"status":"running"}}'; status=200 ;;
    "GET "*/merge_requests\?state=opened\&per_page=100) body='[{"iid":41,"draft":true}]'; status=200 ;;
    "GET "*/merge_requests*) body='[]'; status=200 ;;
    "POST "*vauchi%2Fweb-demo/merge_requests) body='{"message":"500 Internal Server Error"}'; status=500 ;;
    "POST "*/merge_requests) body='{"iid":41,"web_url":"https://gitlab.example/mr/new"}'; status=201 ;;
    "POST "*/merge_requests/*/notes) body='{"id":1}'; status=201 ;;
    "PUT "*/merge_requests/41) body='{"iid":41}'; status=200 ;;
    *) body='{}'; status=404 ;;
esac
printf '%s' "$body" > "$out"
printf '%s' "$status"
EOF
cat > "$T/bin/cargo" <<'EOF'
#!/bin/sh
echo "cargo $* (in $(basename "$PWD"))" >> "$FAKE_LOG"
# cargo-vet (private#1183): in cli, the bump brings two crates nothing
# vets; FAKE_NO_VET stands for a runner without cargo-vet.
if [ "$1" = vet ]; then
    [ -z "${FAKE_NO_VET:-}" ] || { echo "error: no such command: vet" >&2; exit 101; }
    [ "${2:-}" = --version ] && { echo "cargo-vet 0.10.0"; exit 0; }
    case "$PWD" in
        */cli) printf 'Vetting Failed!\n\n2 unvetted dependencies:\n  libsqlite3-sys:0.39.1 missing ["safe-to-deploy"]\n  rusqlite:0.41.1 missing ["safe-to-deploy"]\n'; exit 255 ;;
    esac
    echo "Vetting Succeeded (3 fully audited)"; exit 0
fi
case "$PWD" in */gtk-display) echo "error: failed to select a version" >&2; exit 101 ;; esac
if [ -f cli-display/Cargo.toml ]; then
    grep -q "tag = \"$EXPECTED_CONTRACT_TAG\"" cli-display/Cargo.toml \
        || { echo "contract pin must align before Cargo resolves" >&2; exit 101; }
fi
printf '# lock updated\n' > Cargo.lock
EOF
chmod +x "$T/bin/curl" "$T/bin/cargo"
EXPECTED_CONTRACT_TAG=$(python3 -c 'import sys,tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["workspace"]["dependencies"]["vauchi-contract"]["tag"])' "$HERE/Cargo.toml")
export EXPECTED_CONTRACT_TAG

status=0
PATH="$T/bin:$PATH" FAKE_LOG="$T/log" PROJECT_ACCESS_TOKEN=token \
    CI_API_V4_URL=https://gitlab.example/api/v4 CONSUMER_GIT_BASE="$T/remotes" \
    bash "$HERE/scripts/bump-consumer-pins.sh" v0.70.0 "$T/table.json" "$CORE_PINS" \
    > "$T/out" 2>&1 || status=$?
cat "$T/out"

[ "$status" -ne 0 ] || fail "a consumer that cannot be bumped (e2e) must make the job red"
grep -qx "Not bumped: e2e relay web-demo gtk-display" "$T/out" \
    || fail "the failure summary must name exactly e2e, relay, web-demo and gtk-display"
grep -q "web-demo: ERROR: pushed chore/bump-core-0.70.0 but opening the MR failed (HTTP 500)" "$T/out" \
    || fail "a refused MR must be reported with its HTTP status"
if git -C "$T/remotes/gtk-display.git" rev-parse -q --verify "refs/heads/chore/bump-core-0.70.0" >/dev/null; then
    fail "a failed cargo update must push nothing"
fi
grep -q 'vauchi%2Fgtk-display/merge_requests' "$T/log" && fail "a failed cargo update must open no MR"
grep -q 'vauchi%2Fe2e/merge_requests' "$T/log" && fail "e2e has no manifest and must get no MR"
if git -C "$T/remotes/e2e.git" rev-parse -q --verify "refs/heads/chore/bump-core-0.70.0" >/dev/null; then
    fail "e2e must get no branch"
fi

branch=chore/bump-core-0.70.0
git_quiet clone -q --branch "$branch" "$T/remotes/cli.git" "$T/check-cli" || fail "cli must get branch $branch"
grep -q 'tag = "v0.70.0", version = "=0.70.0"' "$T/check-cli/Cargo.toml" || fail "cli's Cargo.toml must pin v0.70.0"
grep -q '# lock updated' "$T/check-cli/Cargo.lock" || fail "cli's Cargo.lock must be committed with the bump"
grep -q "tag = \"$EXPECTED_CONTRACT_TAG\"" "$T/check-cli/cli-display/Cargo.toml" \
    || fail "the display contract pin must match the released Core contract"
[ "$(git -C "$T/check-cli" log -1 --format=%ae)" = bot@example.invalid ] || fail "the commit must be authored by the bot identity"
grep -q "cargo update --workspace (in cli)" "$T/log" || fail "cargo update must re-resolve the bumped manifest"
# e2e locks relay's vauchi-protocol beside its own (#558): a -p by name is
# ambiguous there, and the bump is only the manifest change anyway.
grep -q "cargo update.* -p " "$T/log" && fail "cargo update must not name crates"
[ "$(grep -c '^POST .*vauchi%2Fcli/merge_requests {' "$T/log")" -eq 1 ] || fail "cli must get exactly one MR"
grep '^POST .*vauchi%2Fcli/merge_requests {' "$T/log" | grep -q '"title": *"Draft: chore: pin Core to v0.70.0"' \
    || fail "a bump MR must open as a Draft"
grep -q '^PUT .*vauchi%2Fcli/merge_requests/41' "$T/log" \
    && fail "cli's bump MR is behind ready !3 and must stay Draft"
grep '^POST .*vauchi%2Fcli/merge_requests/41/notes' "$T/log" | grep -q 'ready-queue: waiting behind !3' \
    || fail "cli's bump MR must say it waits behind !3"
grep '^POST .*vauchi%2Fcli/merge_requests/3/notes' "$T/log" | grep -q '!41 waits for this MR' \
    || fail "!3 must say that the bump MR waits for it"
# A bump that brings crates nothing vets says so on its MR, so a red
# security:vet explains itself (maintainer, 2026-11-09): new dependencies
# get their exemptions by hand, after review.
vet_note=$(grep '^POST .*vauchi%2Fcli/merge_requests/41/notes' "$T/log" | grep 'cargo-vet' || true)
[ -n "$vet_note" ] || fail "cli's bump MR must name the crates cargo-vet does not cover"
for crate in 'libsqlite3-sys 0.39.1' 'rusqlite 0.41.1' 'exemptions' 'never'; do
    printf '%s' "$vet_note" | grep -qF -- "$crate" || fail "the cargo-vet note must mention: $crate"
done
grep "cargo vet --locked (in cli)" "$T/log" > /dev/null || fail "cargo vet must run on the bumped lockfile"
grep '^POST .*vauchi%2Fqt-display/merge_requests/41/notes' "$T/log" | grep -q 'cargo-vet' \
    && fail "a consumer without supply-chain/ must get no cargo-vet note"
grep -q "cli: opened https://gitlab.example/mr/new (Draft, waiting behind !3)" "$T/out" \
    || fail "the job must say cli's bump MR is waiting"
grep '^POST .*vauchi%2Fcli/merge_requests' "$T/log" | grep -q '"source_branch": *"chore/bump-core-0.70.0"' \
    || fail "cli's MR must come from the bump branch"
grep '^POST .*vauchi%2Fcli/merge_requests' "$T/log" | grep -q '"target_branch": *"main"' \
    || fail "cli's MR must target main"

if git -C "$T/remotes/qt-display.git" rev-parse -q --verify "refs/heads/$branch" >/dev/null; then
    fail "qt-display already pins v0.70.0 and must get no branch"
fi
grep -q 'vauchi%2Fqt-display/merge_requests' "$T/log" && fail "qt-display must get no MR"

grep -q '^POST .*vauchi%2Ftui/merge_requests' "$T/log" && fail "tui already has an open MR and must not get another"
grep -q "merge_requests/7" "$T/out" || fail "the job must point at tui's open MR"

grep -q '^POST .*vauchi%2Frelay/merge_requests' "$T/log" && fail "relay's orphan branch must not be overwritten"
grep -q "relay" "$T/out" || fail "relay's orphan branch must be reported"

grep -q 'android' "$T/log" && fail "android is bumped by trigger:android, not this job"

for repo in cli qt-display tui relay; do
    [ "$(git -C "$T/remotes/$repo.git" rev-parse main)" = "$(git -C "$T/src/$repo" rev-parse HEAD)" ] \
        || fail "$repo's main must be untouched"
done

# Without a bot identity nothing may be pushed: commits would carry no
# verified author and the pre-receive hook would reject them anyway.
remote gtk2 Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"
printf '%s\n' '{ "consumers": [ { "repo": "gtk2", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" } ] }' > "$T/table2.json"
status=0
PATH="$T/bin:$PATH" FAKE_LOG="$T/log2" FAKE_USER_STATUS=401 PROJECT_ACCESS_TOKEN=token \
    CI_API_V4_URL=https://gitlab.example/api/v4 CONSUMER_GIT_BASE="$T/remotes" \
    bash "$HERE/scripts/bump-consumer-pins.sh" v0.70.0 "$T/table2.json" "$CORE_PINS" \
    > "$T/out2" 2>&1 || status=$?
[ "$status" -ne 0 ] || fail "an unresolvable bot identity must make the job red"
grep -q "cannot resolve the bot identity" "$T/out2" || fail "the identity failure must be named"
if git -C "$T/remotes/gtk2.git" rev-parse -q --verify "refs/heads/chore/bump-core-0.70.0" >/dev/null; then
    fail "without a bot identity nothing may be pushed"
fi

# GitLab's pre-receive call can fail for one push and pass the next
# (cli, Core 0.84.1: "calling pre_receive endpoint: http post to gitlab
# api /pre_receive endpoint"). A declined push is retried, so one blip does
# not leave a consumer unbumped.
remote flaky supply-chain/config.toml "# vet
" Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
"
cat > "$T/remotes/flaky.git/hooks/pre-receive" <<HOOK
#!/bin/sh
[ -f "$T/flaky-declined" ] && exit 0
: > "$T/flaky-declined"
echo "calling pre_receive endpoint: http post to gitlab api /pre_receive endpoint" >&2
exit 1
HOOK
chmod +x "$T/remotes/flaky.git/hooks/pre-receive"
printf '%s\n' '{ "consumers": [ { "repo": "flaky", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" } ] }' > "$T/table3.json"
status=0
PATH="$T/bin:$PATH" FAKE_LOG="$T/log3" PROJECT_ACCESS_TOKEN=token PUSH_RETRY_DELAY=0 FAKE_NO_VET=1 \
    CI_API_V4_URL=https://gitlab.example/api/v4 CONSUMER_GIT_BASE="$T/remotes" \
    bash "$HERE/scripts/bump-consumer-pins.sh" v0.70.0 "$T/table3.json" "$CORE_PINS" \
    > "$T/out3" 2>&1 || status=$?
cat "$T/out3"
[ "$status" -eq 0 ] || fail "a push declined once must be retried and the job stay green"
git -C "$T/remotes/flaky.git" rev-parse -q --verify "refs/heads/chore/bump-core-0.70.0" >/dev/null \
    || fail "the retried push must land the bump branch"
[ "$(grep -c '^POST .*vauchi%2Fflaky/merge_requests {' "$T/log3")" -eq 1 ] || fail "flaky must get exactly one MR"
grep '^PUT .*vauchi%2Fflaky/merge_requests/41' "$T/log3" | grep -q '"title": *"chore: pin Core to v0.70.0"' \
    || fail "with no ready MR ahead, the bump MR must be marked ready"
grep -q 'flaky: cargo-vet is not installed here; security:vet will tell' "$T/out3" \
    || fail "a runner without cargo-vet must say the bump was not vetted"
grep -q '^POST .*vauchi%2Fflaky/merge_requests/41/notes' "$T/log3" \
    && fail "an unvetted check must not post a cargo-vet note"

# A consumer can list several pin files (private#1034): e2e pins Core in
# Cargo.toml and names the same tag in ci/pins.env, the Core tag of its
# pinned set. Both move in one clone, one commit, one branch and one MR;
# a second MR for the same repo would find the first branch and skip.
remote pinset Cargo.toml "$CARGO_TOML" Cargo.lock "# lock
" ci/pins.env "# set
CORE_TAG=v0.69.0
RELAY_SHA=5f3fff43919199602aa316ed6bc68d3ac25bfaef
"
cat > "$T/table4.json" <<'TABLE'
{ "consumers": [
  { "repo": "pinset", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" },
  { "repo": "pinset", "kind": "pins-env", "file": "ci/pins.env", "bumped_by": "bump:consumer-pins" }
] }
TABLE
status=0
PATH="$T/bin:$PATH" FAKE_LOG="$T/log4" PROJECT_ACCESS_TOKEN=token \
    CI_API_V4_URL=https://gitlab.example/api/v4 CONSUMER_GIT_BASE="$T/remotes" \
    bash "$HERE/scripts/bump-consumer-pins.sh" v0.70.0 "$T/table4.json" "$CORE_PINS" \
    > "$T/out4" 2>&1 || status=$?
cat "$T/out4"
[ "$status" -eq 0 ] || fail "a consumer with two pin files must be bumped"
git_quiet clone -q --branch "$branch" "$T/remotes/pinset.git" "$T/check-pinset" \
    || fail "pinset must get branch $branch"
grep -q 'tag = "v0.70.0", version = "=0.70.0"' "$T/check-pinset/Cargo.toml" \
    || fail "pinset's Cargo.toml must pin v0.70.0"
grep -qx 'CORE_TAG=v0.70.0' "$T/check-pinset/ci/pins.env" || fail "pinset's ci/pins.env must name v0.70.0"
grep -qx 'RELAY_SHA=5f3fff43919199602aa316ed6bc68d3ac25bfaef' "$T/check-pinset/ci/pins.env" \
    || fail "the bump must leave pins.env's commit pins alone"
[ "$(git -C "$T/check-pinset" rev-list --count origin/main..HEAD)" -eq 1 ] \
    || fail "both pin files must move in one commit"
[ "$(grep -c '^POST .*vauchi%2Fpinset/merge_requests' "$T/log4")" -eq 1 ] || fail "pinset must get exactly one MR"

current_core=$(printf '%s' "$CARGO_TOML" | sed 's/0.69.0/0.70.0/g')
remote repair Cargo.toml "$current_core
[workspace]
members = [\"cli-display\"]
" cli-display/Cargo.toml "$(cat "$T/src/cli/cli-display/Cargo.toml")" Cargo.lock "# lock
"
printf '%s\n' '{ "consumers": [ { "repo": "repair", "kind": "cargo", "file": "Cargo.toml", "bumped_by": "bump:consumer-pins" } ] }' > "$T/table5.json"
PATH="$T/bin:$PATH" FAKE_LOG="$T/log5" PROJECT_ACCESS_TOKEN=token \
    CI_API_V4_URL=https://gitlab.example/api/v4 CONSUMER_GIT_BASE="$T/remotes" \
    bash "$HERE/scripts/bump-consumer-pins.sh" v0.70.0 "$T/table5.json" "$CORE_PINS" \
    > "$T/out5" 2>&1 || { cat "$T/out5"; fail "current Core with a stale contract must be repaired"; }
git_quiet clone -q --branch "$branch" "$T/remotes/repair.git" "$T/check-repair" \
    || fail "stale contract must get a repair branch even when Core is current"
grep -q "tag = \"$EXPECTED_CONTRACT_TAG\"" "$T/check-repair/cli-display/Cargo.toml" \
    || fail "repair branch must align the stale contract"
grep -q '# lock updated' "$T/check-repair/Cargo.lock" || fail "contract repair must resolve its lockfile"
[ "$(grep -c '^POST .*vauchi%2Frepair/merge_requests' "$T/log5")" -eq 1 ] || fail "repair must get exactly one MR"

python3 "$HERE/ci/tests/contract-pins.test.py"
echo "consumer-pins-bump: OK"
