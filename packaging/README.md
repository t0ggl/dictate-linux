# Packaging

Distro-specific build and install files live in subdirectories here so the repository root stays clean.

All distro packages install:
- `/usr/bin/dictate`
- `/usr/bin/dictate-settings` (GTK4 / libadwaita settings GUI; `gtk4` and `libadwaita` are optional runtime deps)
- `/usr/share/applications/dictate-settings.desktop`
- `/usr/lib/systemd/user/dictate.service` (rewritten from `systemd/dictate.service` to use `ExecStart=/usr/bin/dictate daemon`)
- `/usr/share/doc/dictate-linux/README.md`
- `/usr/share/doc/dictate-linux/config.example.toml`

## Arch Linux (`arch/`)

```sh
cd packaging/arch
makepkg -si
```

Then enable the user service:

```sh
systemctl --user daemon-reload
systemctl --user enable --now dictate.service
```

## Debian / Ubuntu (`debian/`)

Install build dependencies:

```sh
sudo apt-get install build-essential cmake pkg-config dpkg \
  libcairo2-dev libglib2.0-dev libevdev-dev libpango1.0-dev \
  libssl-dev libwayland-dev wayland-protocols
```

Build the `.deb` package:

```sh
./packaging/debian/build-deb.sh
```

(Pass `--bin path/to/dictate` to package an already-built binary.)

Install the built package:

```sh
sudo apt install ./packaging/debian/build/dictate-linux_*.deb
systemctl --user daemon-reload
systemctl --user enable --now dictate.service
```

## Fedora (`fedora/`)

Install build dependencies:

```sh
sudo dnf install rpm-build cargo rust cmake gcc gcc-c++ pkgconf-pkg-config \
  cairo-devel cairo-gobject-devel glib2-devel libevdev-devel openssl-devel pango-devel \
  systemd-rpm-macros wayland-devel wayland-protocols-devel
```

Build the RPM from this repo checkout (note: `build-rpm.sh` archives committed `HEAD`):

```sh
./packaging/fedora/build-rpm.sh
```

Install the built package:

```sh
sudo dnf install packaging/fedora/build/RPMS/x86_64/dictate-linux-*.rpm
systemctl --user daemon-reload
systemctl --user enable --now dictate.service
```

> **Note:** `dictate-linux.spec` runs `cargo build --locked --release` (which fetches crates from crates.io if not vendored). For offline builders such as Mock or COPR, vendor dependencies into `vendor/` and add a `.cargo/config.toml` source replacement.
