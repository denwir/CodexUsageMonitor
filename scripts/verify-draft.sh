#!/usr/bin/env bash
# Run only after the independent build digest and its sidecar are verified.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
archive="CodexUsageMonitor-$tag-windows-x64.zip"
sha=$(git rev-parse HEAD)
test "$(gh api "repos/${GH_REPO:?}/commits/$tag" --jq .sha)" = "$sha"
work=$(mktemp -d "${RUNNER_TEMP:?}/verify-draft.XXXXXXXX")
# RUN_ID is stable across reruns; never edit, replace or delete an earlier draft.
marker="<!-- verified-by: release-run ${GITHUB_RUN_ID:?} $sha -->"
if gh release view "$tag" --json isDraft,tagName,body > "$work/existing.json"; then
  python3 - "$work/existing.json" "$tag" "$marker" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as source:
    draft = json.load(source)
if not (draft["isDraft"] and draft["tagName"] == sys.argv[2] and
        sys.argv[3] in draft["body"].splitlines()):
    sys.exit("Refusing to reuse a published release or a draft from another run")
PY
else
  { cat docs/RELEASE_NOTES.md; printf '\n%s\n' "$marker"; } > "$work/notes.md"
  gh release create "$tag" "$archive" "$archive.sha256" --verify-tag \
    --notes-file "$work/notes.md" --title "Codex Usage Monitor $tag" --draft
fi
# A transient failure leaves the draft unpublished; a rerun repeats just these
# reads. A permanently missing/mismatched asset requires explicit owner review.
gh release download "$tag" --pattern "$archive" --pattern "$archive.sha256" --dir "$work"
cmp "$archive" "$work/$archive"
cmp "$archive.sha256" "$work/$archive.sha256"
