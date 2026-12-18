#!/usr/bin/env bash
# Create/update a GitHub Release from local dist/*.zip.
# Pushing hifi-player-v* also starts the public-repo Actions build
# (Windows, Windows ASIO, macOS arm64 and Intel) and publishes that Release.
#   ./packaging/pack-macos.sh
#   ./packaging/release-local.sh
#   ./packaging/release-local.sh hifi-player-v0.2.7

set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

REPO="${REPO:-myddgithub/chifi-player}"
ver=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)
ver=${ver:-0.0.0}
TAG="${1:-hifi-player-v${ver}}"

shopt -s nullglob
zips=(dist/CHIFI-*.zip dist/HiFiPlayer-*.zip)
# Deduplicate if both globs hit nothing oddly
if [[ ${#zips[@]} -eq 0 ]]; then
  echo "No dist/CHIFI-*.zip — run ./packaging/pack-macos.sh (or pack-windows) first" >&2
  exit 1
fi

echo "==> tag $TAG"
if ! git rev-parse "$TAG" >/dev/null 2>&1; then
  git tag -a "$TAG" -m "hifi-player ${ver} (local release)"
fi
git push origin "$TAG" || true

notes_args=(--generate-notes)
if [[ -f CHANGELOG.txt ]]; then
  notes_args=(--notes-file CHANGELOG.txt)
fi

if [[ "$TAG" == hifi-player-v* ]]; then
  title_ver="${TAG#hifi-player-v}"
else
  title_ver="$ver"
fi
TITLE="CHIFI Player ${title_ver}"

echo "==> assets: ${zips[*]}"
if gh release view "$TAG" --repo "$REPO" >/dev/null 2>&1; then
  echo "==> release exists — uploading / replacing assets"
  gh release upload "$TAG" --repo "$REPO" --clobber "${zips[@]}"
  gh release edit "$TAG" --repo "$REPO" --title "$TITLE"
else
  echo "==> creating release"
  gh release create "$TAG" --repo "$REPO" --title "$TITLE" --verify-tag "${notes_args[@]}" "${zips[@]}"
fi

echo "==> OK  https://github.com/${REPO}/releases/tag/${TAG}"
