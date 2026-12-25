#!/usr/bin/env bash
set -euo pipefail

# Checks that packaging/arch/ (local/CI checkout PKGBUILD) and
# packaging/arch/aur/ (AUR tarball PKGBUILD) stay in sync.
#
# Pass --verify-source to also download the AUR tarball and verify sha256sums.

VERIFY_SOURCE=0
if [[ "${1:-}" == "--verify-source" ]]; then
  VERIFY_SOURCE=1
elif [[ -n "${1:-}" ]]; then
  echo "usage: $0 [--verify-source]" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCAL_DIR="${SCRIPT_DIR}"
AUR_DIR="${SCRIPT_DIR}/aur"

echo "==> Checking dictate-linux.install parity"
diff -u "${LOCAL_DIR}/dictate-linux.install" "${AUR_DIR}/dictate-linux.install"

echo "==> Checking PKGBUILD metadata parity (excluding source & sha256sums)"
LOCAL_SRCINFO="$(mktemp)"
AUR_SRCINFO="$(mktemp)"
trap 'rm -f "${LOCAL_SRCINFO}" "${AUR_SRCINFO}"' EXIT

(cd "${LOCAL_DIR}" && makepkg --printsrcinfo) > "${LOCAL_SRCINFO}"
(cd "${AUR_DIR}" && makepkg --printsrcinfo) > "${AUR_SRCINFO}"

diff -u \
  <(grep -vE '^[[:space:]]*(source|sha256sums) =' "${LOCAL_SRCINFO}") \
  <(grep -vE '^[[:space:]]*(source|sha256sums) =' "${AUR_SRCINFO}")

echo "==> Checking packaging/arch/aur/.SRCINFO freshness"
diff -u "${AUR_DIR}/.SRCINFO" "${AUR_SRCINFO}"

if [[ "${VERIFY_SOURCE}" -eq 1 ]]; then
  echo "==> Verifying AUR tarball download and sha256sums"
  (cd "${AUR_DIR}" && makepkg --verifysource --noconfirm)
fi

echo "==> Arch & AUR packaging are in sync."
