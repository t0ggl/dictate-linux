#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
BUILD_ROOT="${SCRIPT_DIR}/build"
BIN_PATH=""
GUI_BIN_PATH=""

usage() {
  cat <<'EOF'
Usage: build-deb.sh [--bin <path-to-dictate-binary>] [--gui-bin <path-to-dictate-settings-binary>]

Builds a Debian/Ubuntu .deb package for dictate-linux under packaging/debian/build/.
If --bin is omitted, runs `cargo build --locked --release` first.
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --bin)
      if [ $# -lt 2 ]; then
        echo "error: --bin requires a path argument" >&2
        exit 1
      fi
      BIN_PATH="$2"
      shift 2
      ;;
    --gui-bin)
      if [ $# -lt 2 ]; then
        echo "error: --gui-bin requires a path argument" >&2
        exit 1
      fi
      GUI_BIN_PATH="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "error: dpkg-deb not found. Run this on Debian/Ubuntu (or install dpkg)." >&2
  exit 1
fi

NAME="dictate-linux"
VERSION="$(awk -F'"' '/^version[[:space:]]*=/ { print $2; exit }' "${REPO_ROOT}/Cargo.toml")"
ARCH="$(dpkg --print-architecture)"
PKG_DIR="${BUILD_ROOT}/${NAME}_${VERSION}_${ARCH}"
OUT_DEB="${BUILD_ROOT}/${NAME}_${VERSION}_${ARCH}.deb"

if [ -z "${BIN_PATH}" ]; then
  echo "Building release binaries..."
  cargo build --locked --release --manifest-path "${REPO_ROOT}/Cargo.toml"
  BIN_PATH="${REPO_ROOT}/target/release/dictate"
  if [ -z "${GUI_BIN_PATH}" ]; then
    GUI_BIN_PATH="${REPO_ROOT}/target/release/dictate-settings"
  fi
elif [ -z "${GUI_BIN_PATH}" ]; then
  CANDIDATE="$(dirname "${BIN_PATH}")/dictate-settings"
  if [ -f "${CANDIDATE}" ]; then
    GUI_BIN_PATH="${CANDIDATE}"
  fi
fi

if [ ! -f "${BIN_PATH}" ]; then
  echo "error: binary not found at ${BIN_PATH}" >&2
  exit 1
fi

rm -rf "${PKG_DIR}" "${OUT_DEB}"
mkdir -p \
  "${PKG_DIR}/DEBIAN" \
  "${PKG_DIR}/usr/bin" \
  "${PKG_DIR}/usr/lib/systemd/user" \
  "${PKG_DIR}/usr/share/applications" \
  "${PKG_DIR}/usr/share/doc/${NAME}"

install -Dm755 "${BIN_PATH}" "${PKG_DIR}/usr/bin/dictate"
if [ -n "${GUI_BIN_PATH}" ] && [ -f "${GUI_BIN_PATH}" ]; then
  install -Dm755 "${GUI_BIN_PATH}" "${PKG_DIR}/usr/bin/dictate-settings"
  install -Dm644 "${REPO_ROOT}/packaging/dictate-settings.desktop" \
    "${PKG_DIR}/usr/share/applications/dictate-settings.desktop"
fi

install -Dm644 "${REPO_ROOT}/systemd/dictate.service" \
  "${PKG_DIR}/usr/lib/systemd/user/dictate.service"
sed -i 's|^ExecStart=.*|ExecStart=/usr/bin/dictate daemon|' \
  "${PKG_DIR}/usr/lib/systemd/user/dictate.service"

install -Dm644 "${REPO_ROOT}/config/config.example.toml" \
  "${PKG_DIR}/usr/share/doc/${NAME}/config.example.toml"
install -Dm644 "${REPO_ROOT}/README.md" \
  "${PKG_DIR}/usr/share/doc/${NAME}/README.md"

cat > "${PKG_DIR}/DEBIAN/control" <<EOF
Package: ${NAME}
Version: ${VERSION}
Section: sound
Priority: optional
Architecture: ${ARCH}
Maintainer: t0ggl <https://github.com/t0ggl/dictate-linux>
Homepage: https://github.com/t0ggl/dictate-linux
Depends: libc6, libgcc-s1, libcairo2, libevdev2, libpango-1.0-0, libpangocairo-1.0-0, libwayland-client0, pipewire-bin, pulseaudio-utils, wireplumber, wl-clipboard
Recommends: libadwaita-1-0, libgtk-4-1, sound-theme-freedesktop, wtype
Description: Local, real-time push-to-talk dictation for Linux Wayland
 Local, real-time push-to-talk dictation for Linux Wayland (Hyprland and KDE
 Plasma first, designed modularly so other backends can be added later).
 .
 Uses Nemotron 0.6B streaming for live captions in a non-focus-stealing
 zwlr_layer_shell_v1 overlay and Parakeet TDT 0.6B for the polished final
 transcript, inserting via zwp_input_method_manager_v2 or clipboard+paste
 fallback.
EOF

cat > "${PKG_DIR}/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
  cat <<'MSG'
==> dictate-linux installed.

Next steps (run as your regular user, not root):
  1. Ensure your user is in the `input` group for evdev hotkeys (Right Alt):
       sudo usermod -aG input "$USER"
     (log out and back in if you were just added)

  2. Optional config (uses built-in defaults if omitted):
       mkdir -p ~/.config/dictate
       cp /usr/share/doc/dictate-linux/config.example.toml ~/.config/dictate/config.toml

  3. Enable and start the systemd user service:
       systemctl --user daemon-reload
       systemctl --user enable --now dictate.service

  Check status / logs:
       dictate status
       journalctl --user -u dictate.service -f
MSG
fi
exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/postinst"

cat > "${PKG_DIR}/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "remove" ]; then
  cat <<'MSG'
==> Before uninstalling, stop/disable the user service for each user:
  systemctl --user disable --now dictate.service
MSG
fi
exit 0
EOF
chmod 0755 "${PKG_DIR}/DEBIAN/prerm"

dpkg-deb --build --root-owner-group "${PKG_DIR}" "${OUT_DEB}"
rm -rf "${PKG_DIR}"

echo "Built Debian package:"
echo "  ${OUT_DEB}"
