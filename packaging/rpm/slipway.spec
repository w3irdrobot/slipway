%global debug_package %{nil}
%global _clamp_mtime_to_source_date_epoch 1
%global use_source_date_epoch_as_buildtime 1

Name:           slipway
Version:        %{?slipway_version}%{!?slipway_version:0.1.0}
Release:        1%{?dist}
Summary:        Linux tray and desktop app for a Tailscale tailnet

License:        AGPL-3.0-only
URL:            https://github.com/w3irdrobot/slipway
Source0:        %{name}-%{version}.tar.gz

ExclusiveArch:  x86_64

BuildRequires:  cargo >= 1.100
BuildRequires:  desktop-file-utils
BuildRequires:  fontconfig-devel
BuildRequires:  freetype-devel
BuildRequires:  gcc
BuildRequires:  libxcb-devel
BuildRequires:  libxkbcommon-devel
BuildRequires:  libxkbcommon-x11-devel
BuildRequires:  pkgconf-pkg-config
BuildRequires:  rust >= 1.100
BuildRequires:  vulkan-loader-devel
BuildRequires:  wayland-devel

Requires:       fontconfig
Requires:       hicolor-icon-theme
Requires:       libwayland-client
Requires:       vulkan-loader
Recommends:     jetbrains-mono-fonts
Suggests:       tailscale

%description
Slipway is a Linux-first tray and desktop app for viewing your Tailscale
tailnet, switching exit nodes, and rotating them on a schedule. It talks
only to the local tailscaled socket and session D-Bus with zero outbound
network calls.

%prep
%autosetup -n %{name}-%{version}

%build
# Debuginfo subpackages are disabled, so skip emitting DWARF that brp-strip discards.
RUSTFLAGS="-Copt-level=3 -Cdebuginfo=0 -Cforce-frame-pointers=yes -Clink-arg=-specs=/usr/lib/rpm/redhat/redhat-package-notes --cap-lints=warn" \
  cargo build --release --locked --bin slipway

%install
install -Dm0755 target/release/slipway %{buildroot}%{_bindir}/slipway
install -Dm0644 assets/slipway.desktop %{buildroot}%{_datadir}/applications/slipway.desktop
install -Dm0644 assets/slipway.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/slipway.svg

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/slipway.desktop

%files
%license LICENSE
%doc README.md
%{_bindir}/slipway
%{_datadir}/applications/slipway.desktop
%{_datadir}/icons/hicolor/scalable/apps/slipway.svg

%changelog
* Mon Dec 28 2026 Slipway Release <noreply@github.com> - 0.1.0-1
- See GitHub Releases for the full changelog.
