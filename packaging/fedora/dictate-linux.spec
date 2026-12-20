%global debug_package %{nil}
# Disable LTO to avoid C/C++ linkage issues with ort-sys/aws-lc-sys/onig_sys.
%undefine _lto_cflags

Name:           dictate-linux
Version:        0.1.0
Release:        1%{?dist}
Summary:        Local, real-time push-to-talk dictation for Linux Wayland
License:        MIT
URL:            https://github.com/t0ggl/dictate-linux
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  cmake
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  rust
BuildRequires:  pkgconf-pkg-config
BuildRequires:  cairo-devel
BuildRequires:  glib2-devel
BuildRequires:  libevdev-devel
BuildRequires:  openssl-devel
BuildRequires:  pango-devel
BuildRequires:  systemd-rpm-macros
BuildRequires:  wayland-devel
BuildRequires:  wayland-protocols-devel

Requires:       cairo
Requires:       libevdev
Requires:       libwayland-client
Requires:       pango
Requires:       pipewire-utils
Requires:       pulseaudio-utils
Requires:       wireplumber
Requires:       wl-clipboard

Suggests:       sound-theme-freedesktop
Suggests:       wtype

%description
Local, real-time push-to-talk dictation for Linux Wayland (Hyprland & KDE
Plasma first, designed modularly so other backends can be added later).

Uses Nemotron 0.6B streaming for live captions in a non-focus-stealing
zwlr_layer_shell_v1 overlay and Parakeet TDT 0.6B for the polished final
transcript, inserting via zwp_input_method_manager_v2 or clipboard+paste
fallback.

%prep
%autosetup -n %{name}-%{version}

%build
cargo build --locked --release

%check
cargo test --locked

%install
install -Dm755 target/release/dictate %{buildroot}%{_bindir}/dictate

# Install the systemd user unit pointing at /usr/bin/dictate.
install -Dm644 systemd/dictate.service %{buildroot}%{_userunitdir}/dictate.service
sed -i 's|^ExecStart=.*|ExecStart=%{_bindir}/dictate daemon|' \
    %{buildroot}%{_userunitdir}/dictate.service

install -Dm644 config/config.example.toml %{buildroot}%{_docdir}/%{name}/config.example.toml
install -Dm644 README.md %{buildroot}%{_docdir}/%{name}/README.md

%post
%systemd_user_post dictate.service
if [ "$1" -eq 1 ]; then
  cat <<'EOF'
==> dictate-linux installed.

Next steps (run as your regular user, not root):
  1. Ensure your user is in the `input` group for evdev hotkeys (Right Alt):
       sudo usermod -aG input "$USER"
     (log out and back in if you were just added)

  2. Models (~1.5 GB total) are downloaded automatically on first daemon start.
     To pre-fetch them manually beforehand:
       dictate download-models

  3. Optional config (uses built-in defaults if omitted):
       mkdir -p ~/.config/dictate
       cp %{_docdir}/%{name}/config.example.toml ~/.config/dictate/config.toml

  4. Enable and start the systemd user service:
       systemctl --user daemon-reload
       systemctl --user enable --now dictate.service
EOF
fi

%preun
%systemd_user_preun dictate.service

%files
%{_docdir}/%{name}/README.md
%{_docdir}/%{name}/config.example.toml
%{_bindir}/dictate
%{_userunitdir}/dictate.service

%changelog
* Sat Dec 19 2026 t0ggl - 0.1.0-1
- Initial Fedora RPM spec for dictate-linux v0.1.0
