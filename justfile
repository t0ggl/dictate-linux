set shell := ["bash", "-euo", "pipefail", "-c"]

# List available recipes
default:
    @just --list

# Check Rust formatting
fmt:
    cargo fmt --all -- --check

# Apply Rust formatting
fmt-fix:
    cargo fmt --all

# Run all checks (fmt, clippy, test, version parity, packaging script syntax, systemd unit)
check: fmt _clippy _test _check-versions _check-scripts _check-systemd

[private]
_clippy:
    cargo clippy --locked --all-targets

[private]
_test:
    cargo test --locked

[private]
_check-versions:
    #!/usr/bin/env bash
    set -euo pipefail
    CARGO_VER="$(awk -F'"' '/^version[[:space:]]*=/ { print $2; exit }' Cargo.toml)"
    LOCK_VER="$(awk '
      $0 == "name = \"dictate-linux\"" { found = 1; next }
      found && /^version = "/ { gsub(/"/, "", $3); print $3; exit }
    ' Cargo.lock)"
    ARCH_VER="$(awk -F'=' '/^pkgver=/ { print $2; exit }' packaging/arch/PKGBUILD)"
    AUR_VER="$(awk -F'=' '/^pkgver=/ { print $2; exit }' packaging/arch/aur/PKGBUILD)"
    RPM_VER="$(awk '/^Version:/ { print $2; exit }' packaging/fedora/dictate-linux.spec)"

    echo "Cargo.toml:   ${CARGO_VER}"
    echo "Cargo.lock:   ${LOCK_VER}"
    echo "PKGBUILD:     ${ARCH_VER}"
    echo "AUR PKGBUILD: ${AUR_VER}"
    echo "RPM spec:     ${RPM_VER}"

    test "${CARGO_VER}" = "${LOCK_VER}"
    test "${CARGO_VER}" = "${ARCH_VER}"
    test "${CARGO_VER}" = "${AUR_VER}"
    test "${CARGO_VER}" = "${RPM_VER}"

[private]
_check-scripts:
    bash -n packaging/debian/build-deb.sh packaging/fedora/build-rpm.sh packaging/arch/check-aur-sync.sh

[private]
_check-systemd:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v systemd-analyze >/dev/null 2>&1; then
      echo "systemd-analyze not found; skipping unit verification."
      exit 0
    fi
    TMP="$(mktemp -d)"
    trap 'rm -rf "${TMP}"' EXIT
    sed 's|^ExecStart=.*|ExecStart=/bin/true|' systemd/dictate.service > "${TMP}/dictate.service"
    systemd-analyze verify "${TMP}/dictate.service"

[private]
_check-arch:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ "$(id -u)" -eq 0 ]]; then
      id builder >/dev/null 2>&1 || useradd -m builder
      WORK="$(mktemp -d)"
      trap 'rm -rf "${WORK}"' EXIT
      cp -a . "${WORK}/"
      chown -R builder:builder "${WORK}"
      su - builder -c "'${WORK}/packaging/arch/check-aur-sync.sh'"
    else
      ./packaging/arch/check-aur-sync.sh
    fi

[private]
_check-fedora:
    #!/usr/bin/env bash
    set -euo pipefail
    OUT="$(mktemp)"
    trap 'rm -f "${OUT}"' EXIT
    rpmspec --parse packaging/fedora/dictate-linux.spec > "${OUT}"
    test -s "${OUT}"

# Bump version across all 5 tracked version locations (e.g. just bump 1.3.0)
bump version:
    #!/usr/bin/env bash
    set -euo pipefail
    NEW_VERSION="{{version}}"
    if [[ ! "${NEW_VERSION}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
      echo "error: version '${NEW_VERSION}' must match X.Y.Z (e.g. 1.3.0)" >&2
      exit 1
    fi

    echo "==> Bumping version to ${NEW_VERSION}"

    awk -v ver="${NEW_VERSION}" '
      /^\[package\]/ { in_pkg = 1 }
      /^\[/ && !/^\[package\]/ { in_pkg = 0 }
      in_pkg && /^version[[:space:]]*=/ && !done {
        print "version = \"" ver "\""
        done = 1
        next
      }
      { print }
    ' Cargo.toml > Cargo.toml.tmp
    mv Cargo.toml.tmp Cargo.toml

    cargo update -p dictate-linux --offline
    sed -i -E "s|^pkgver=.*|pkgver=${NEW_VERSION}|" packaging/arch/PKGBUILD
    sed -i -E "s|^pkgver=.*|pkgver=${NEW_VERSION}|" packaging/arch/aur/PKGBUILD
    sed -i -E "s|^(Version:[[:space:]]*).*|\\1${NEW_VERSION}|" packaging/fedora/dictate-linux.spec

    if command -v makepkg >/dev/null 2>&1 && [[ "$(id -u)" -ne 0 ]]; then
      echo "==> Running packaging/arch/check-aur-sync.sh"
      ./packaging/arch/check-aur-sync.sh
    fi

    echo "==> Updated files:"
    git diff --stat
    echo "==> Done. Review with 'git diff', commit on a branch, and open a PR."

# Build release binaries
build-release:
    cargo build --locked --release

# Smoke-test built release binaries
smoke-test:
    ./target/release/dictate --help
    ./target/release/dictate example-config > /dev/null
    test -x ./target/release/dictate-settings
    test -f packaging/dictate-settings.desktop

# Package Ubuntu (.deb) into dist/
package-ubuntu: build-release smoke-test
    #!/usr/bin/env bash
    set -euo pipefail
    ./packaging/debian/build-deb.sh --bin target/release/dictate --gui-bin target/release/dictate-settings
    mkdir -p dist
    cp packaging/debian/build/*.deb dist/

# Package Arch (.pkg.tar.*) into dist/
package-arch:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p dist
    if [[ "$(id -u)" -eq 0 ]]; then
      id builder >/dev/null 2>&1 || useradd -m builder
      mkdir -p /home/builder/.cargo
      chown -R builder:builder /home/builder/.cargo
      WORK="$(mktemp -d)"
      cp -a . "${WORK}/"
      chown -R builder:builder "${WORK}"
      su - builder -c "'${WORK}/packaging/arch/check-aur-sync.sh'"
      su - builder -c "cd '${WORK}/packaging/arch' && makepkg --noconfirm"
      find "${WORK}/packaging/arch" -maxdepth 1 -type f -name '*.pkg.tar.*' -exec cp {} dist/ \;
    else
      ./packaging/arch/check-aur-sync.sh
      (cd packaging/arch && makepkg --noconfirm)
      find packaging/arch -maxdepth 1 -type f -name '*.pkg.tar.*' -exec cp {} dist/ \;
    fi

# Package Fedora RPM & SRPM into dist/
package-fedora:
    #!/usr/bin/env bash
    set -euo pipefail
    ./packaging/fedora/build-rpm.sh
    mkdir -p dist
    find packaging/fedora/build/RPMS packaging/fedora/build/SRPMS -type f -name '*.rpm' -exec cp {} dist/ \;
