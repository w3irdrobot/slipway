# Slipway

A Linux-first tray and desktop app for your Tailscale tailnet: see peers,
switch exit nodes, and rotate them on a schedule. Built in Rust with GPUI
(via `gpui-kit`) and a native KDE tray icon (via `ksni`). Slipway talks only
to the local `tailscaled` socket and session D-Bus — zero outbound network
calls.

The Tailnet view shows live device and peer status, the active exit node,
and connection controls. Search peers by name, address, OS, or tag, and
click an address to copy it. Exit-node groups and rotation are planned.

## Build, run, and check — all through Nix

Nix is the one supported way to build and test Slipway: the flake pins the
Rust toolchain (via [fenix](https://github.com/figsoda/fenix), Rust 1.100+
for the `gpui-kit` dependency graph) and every native library, on any
Linux distro with Nix installed.

```sh
nix build                     # result/bin/slipway
nix run . -- --minimized      # launch straight from the checkout
nix flake check               # cargo fmt --check, clippy -D warnings, tests
```

Tests run against a mock `tailscaled` socket only — never the real daemon
or the network.

The package wraps the binary so it finds the Wayland, Vulkan, XKB, and
font libraries at runtime without a dev shell. On a non-NixOS host it also
points the Vulkan loader at the flake's Mesa, because a host driver's
libraries don't fit a Nix-built binary. Anything you set yourself wins:
`VK_DRIVER_FILES` / `VK_ICD_FILENAMES` keep precedence, NixOS's
`/run/opengl-driver` is left alone, and `VK_LOADER_LAYERS_DISABLE` is only
set to quiet the host's broken `VK_LAYER_MESA_device_select` when you
haven't configured it.

For iterative work:

```sh
nix develop
cargo build --workspace
cargo test --workspace
```

The dev shell provides the same pinned toolchain, libraries, and Vulkan
setup as the package.

## Running

The window follows the system light/dark theme. Closing the window sends
the app to the tray; the tray menu (Connect/Disconnect, Rotate Now, Open
Slipway, Quit) reopens or quits it. `--minimized` starts with only the
tray icon.

Errors print to stderr; raise the verbosity with `RUST_LOG` (for example
`RUST_LOG=debug nix run .`).
