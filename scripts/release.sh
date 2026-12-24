#!/usr/bin/env bash
# Used by the release button (.github/workflows/release.yml).
#   check    can this version be released?
#   publish  release dist/Vidocq.exe and dist/Vidocq.exe.sha256
set -euo pipefail

stop() {
  echo "::error::$1"
  exit 1
}

[ "${GITHUB_REF:-}" = refs/heads/main ] || stop "Choose the branch main, then press Run workflow again."

version=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' crates/vidocq-app/Cargo.toml | head -n 1)
[ -n "$version" ] || stop "No version found in crates/vidocq-app/Cargo.toml."
tag=v$version

notes=docs/releases/$tag.md
[ -s "$notes" ] || stop "Write what is new in $notes first."

# A failed request must not look like "not released yet".
released=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases" --jq '.[].tag_name') ||
  stop "GitHub did not say which versions are already out. Try again later."
if grep -Fxq "$tag" <<<"$released"; then
  stop "$tag is already released. The next release needs a new version number."
fi

case "${1:-}" in
  check)
    echo "$tag can be released."
    ;;
  publish)
    (cd dist && sha256sum --check --strict Vidocq.exe.sha256) ||
      stop "Vidocq.exe does not match its checksum."
    # The files are uploaded before the release becomes visible.
    gh release create "$tag" dist/Vidocq.exe dist/Vidocq.exe.sha256 \
      --repo "$GITHUB_REPOSITORY" --target "$GITHUB_SHA" \
      --title "Vidocq $tag" --notes-file "$notes" --latest
    echo "$tag is out." >>"${GITHUB_STEP_SUMMARY:-/dev/stdout}"
    ;;
  *)
    stop "Use check or publish."
    ;;
esac
