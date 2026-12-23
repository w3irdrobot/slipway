# Slipway

A Linux-first tray and desktop app for your Tailscale tailnet: see peers,
switch exit nodes, and rotate them on a schedule. Built in Rust with GPUI
(via `gpui-kit`) and a native KDE tray icon (via `ksni`). Slipway talks only
to the local `tailscaled` socket and session D-Bus — zero outbound network
calls.

The Tailnet view shows live device and peer status, the active exit node,
and connection controls. Search peers by name, address, OS, or tag, and
click an address to copy it. Exit-node groups and rotation are planned.

## Building

Rust 1.100 or later is required (the `gpui-kit` dependency graph needs it).

### Nix

```sh
nix develop
cargo build --workspace
```

The dev shell pins the Rust toolchain (via [fenix](https://github.com/figsoda/fenix))
and provides the native libraries the GUI stack links on Linux:
fontconfig, freetype, libxkbcommon, the Vulkan loader, Wayland, and
libxcb. D-Bus needs no library — the tray stack (`ksni`/`zbus`) is pure
Rust.

### Fedora 45 (native, no Nix)

```sh
sudo dnf install gcc clang pkgconf fontconfig-devel freetype-devel \
  libxkbcommon-devel libxkbcommon-x11-devel vulkan-loader-devel \
  wayland-devel libxcb-devel
cargo build --workspace
```

Running the app needs a Wayland or X11 session with a working Vulkan driver.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Running

```sh
cargo run -p slipway-app -- [--minimized]
```

The window follows the system light/dark theme. Closing the window sends
the app to the tray; the tray menu (Connect/Disconnect, Rotate Now, Open
Slipway, Quit) reopens or quits it. `--minimized` starts with only the
tray icon.
