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
case "$1 $2" in
  "api "*) git rev-parse HEAD ;;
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
    echo create >> actions ;;
  "release download")
    test ! -e offline
    archive="CodexUsageMonitor-$GITHUB_REF_NAME-windows-x64.zip"
    cp "$archive" "$archive.sha256" "${!#}/"
    if test -e bad; then echo oops >> "${!#}/$archive"; fi ;;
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
touch offline
if bash "$script"; then exit 1; fi
test -s existing.json
rm offline
bash "$script"           # retry: same draft, no write
touch bad
if bash "$script"; then exit 1; fi  # mismatched asset not accepted
rm bad
if GITHUB_RUN_ID=124 bash "$script"; then exit 1; fi  # not our draft
python3 -c 'import json; p="existing.json"; x=json.load(open(p)); x["isDraft"]=False; json.dump(x,open(p,"w"))'
if bash "$script"; then exit 1; fi  # published release must never be altered
test "$(cat actions)" = create
echo "draft verification scenarios passed"
