#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
APP_ID="io.github.noyrayzz.Vuly"
MANIFEST="${SCRIPT_DIR}/${APP_ID}.yml"
BUILD_DIR="${REPO_ROOT}/target/flatpak-build"
REPO_DIR="${REPO_ROOT}/target/flatpak-repo"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "${REPO_ROOT}/Cargo.toml" | head -n1)"

MODE="${1:-install}"

flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo

if [[ "${MODE}" == "bundle" ]]; then
  mkdir -p "${REPO_ROOT}/dist"
  flatpak-builder --user --force-clean --disable-rofiles-fuse --install-deps-from=flathub \
    --repo="${REPO_DIR}" "${BUILD_DIR}" "${MANIFEST}"
  BUNDLE_PATH="${REPO_ROOT}/dist/vuly-${VERSION}-x86_64.flatpak"
  flatpak build-bundle \
    --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo \
    "${REPO_DIR}" "${BUNDLE_PATH}" "${APP_ID}"
  echo "Built Flatpak bundle: ${BUNDLE_PATH}"
else
  flatpak-builder --user --install --force-clean --disable-rofiles-fuse --install-deps-from=flathub \
    "${BUILD_DIR}" "${MANIFEST}"
  echo "Installed ${APP_ID}. Run it with: flatpak run ${APP_ID}"
fi
