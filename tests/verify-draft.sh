#!/usr/bin/env bash
# No network credentials or GitHub writes. Exercise the exact publish script.
set -euo pipefail
script="$(cd "$(dirname "$0")/.." && pwd)/scripts/verify-draft.sh"
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
cd "$root"
mkdir -p bin docs
cat >bin/gh <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
# Record attempts before validation, including unknown/mutating commands.
printf '%s %s\n' "$1" "${2:-}" >> calls
case "$1 $2" in
  "api "*) [[ "$#" == 4 && "$2" == "repos/$GH_REPO/commits/$GITHUB_REF_NAME" && "$3" == --jq && "$4" == .sha ]]; git rev-parse HEAD ;;
  "release view") cat existing.json ;;
  "release create")
    test ! -f existing.json
    shift 2
    while [[ "$1" != "--notes-file" ]]; do shift; done
    python3 - "$2" <<'PY'
import json,sys
with open("existing.json","w") as f:
    json.dump({"tagName":"v0.4.0","isDraft":True,"body":open(sys.argv[1]).read()},f)
PY
    ;;
  "release download")
    if test -e offline; then echo 'mock: download offline' >&2; exit 75; fi
    archive="CodexUsageMonitor-$GITHUB_REF_NAME-windows-x64.zip"
    cp "$archive" "$archive.sha256" "${!#}/"
    if test -e bad; then printf "damaged\n" > "${!#}/$archive"; fi ;;
  *) exit 99 ;;
esac
MOCK
chmod +x bin/gh
export PATH="$root/bin:$PATH" GH_REPO=example/test GITHUB_REF_NAME=v0.4.0 RUNNER_TEMP="$root" GITHUB_RUN_ID=123
git init -q
git -c user.name=test -c user.email=test@example.invalid commit --allow-empty -qm initial
echo notes > docs/RELEASE_NOTES.md
archive=CodexUsageMonitor-v0.4.0-windows-x64.zip
echo content > "$archive"
sha256sum "$archive" > "$archive.sha256"
# Per-scenario traces disallow any extra gh calls, even ones that fail
# harmlessly in the mock (e.g. edit/upload/delete of a published release).
export LC_ALL=C
assert_calls() {
    printf '%s\n' "api repos/$GH_REPO/commits/$GITHUB_REF_NAME" "$@" > expected
    diff -u expected calls
    : > calls
}
expect_failure() {
    local expected=$1 fragment=$2 actual=0
    shift 2
    "$@" > result.log 2>&1 || actual=$?
    if [[ $actual != "$expected" ]] || ! grep -Fq -- "$fragment" result.log; then
        cat result.log >&2
        printf 'expected status %s (%s), got %s\n' "$expected" "$fragment" "$actual" >&2
        exit 1
    fi
}
touch offline
expect_failure 75 'mock: download offline' bash "$script"
assert_calls 'release view' 'release create' 'release download'
test -s existing.json
rm offline
bash "$script"           # retry: same draft, no write
assert_calls 'release view' 'release download'
touch bad
expect_failure 1 ' differ: ' bash "$script"
assert_calls 'release view' 'release download'
rm bad
refusal='Refusing to reuse a published release or a draft from another run'
expect_failure 1 "$refusal" env GITHUB_RUN_ID=124 bash "$script"
assert_calls 'release view'
python3 -c 'import json; p="existing.json"; x=json.load(open(p)); x["isDraft"]=False; json.dump(x,open(p,"w"))'
expect_failure 1 "$refusal" bash "$script"
assert_calls 'release view'
echo "draft verification scenarios passed"
