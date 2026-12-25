#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
SPEC_FILE="${SCRIPT_DIR}/dictate-linux.spec"
BUILD_ROOT="${SCRIPT_DIR}/build"

if ! command -v rpmbuild >/dev/null 2>&1; then
  echo "error: rpmbuild not found. Install build deps on Fedora with:" >&2
  echo "  sudo dnf install rpm-build cargo rust cmake gcc gcc-c++ pkgconf-pkg-config \\" >&2
  echo "    cairo-devel cairo-gobject-devel glib2-devel gtk4-devel libadwaita-devel \\" >&2
  echo "    libevdev-devel openssl-devel pango-devel systemd-rpm-macros wayland-devel wayland-protocols-devel" >&2
  exit 1
fi

VERSION="$(awk -F'"' '/^version[[:space:]]*=/ { print $2; exit }' "${REPO_ROOT}/Cargo.toml")"
NAME="dictate-linux"

if [ -n "$(git -C "${REPO_ROOT}" status --porcelain)" ]; then
  echo "warning: working tree has uncommitted changes; packaging committed HEAD only." >&2
fi

rm -rf "${BUILD_ROOT}"
mkdir -p "${BUILD_ROOT}"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}

git -C "${REPO_ROOT}" archive \
  --format=tar.gz \
  --prefix="${NAME}-${VERSION}/" \
  -o "${BUILD_ROOT}/SOURCES/${NAME}-${VERSION}.tar.gz" \
  HEAD

cp "${SPEC_FILE}" "${BUILD_ROOT}/SPECS/${NAME}.spec"

rpmbuild \
  --define "_topdir ${BUILD_ROOT}" \
  -ba "${BUILD_ROOT}/SPECS/${NAME}.spec"

echo
echo "Built RPMs:"
find "${BUILD_ROOT}/RPMS" "${BUILD_ROOT}/SRPMS" -type f -name '*.rpm' | sort
