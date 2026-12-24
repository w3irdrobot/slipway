# Slipway

A Linux-first tray and desktop app for your Tailscale tailnet: see peers,
switch exit nodes, and rotate them on a schedule. Built in Rust with GPUI
(via `gpui-kit`) and a native KDE tray icon (via `ksni`). Slipway talks only
to the local `tailscaled` socket and session D-Bus — zero outbound network
calls.

The Tailnet view shows live device and peer status, the active exit node,
and connection controls. Search peers by name, address, OS, or tag, and
click an address to copy it. In Exit Nodes, combine pinned servers and
filters into groups. Rotation & Settings can switch within a group at an
interval (like `1h 30m`) or on a five-field cron schedule in local time.

## Build, run, and check — all through Nix

Nix is the one supported way to build and test Slipway: the flake pins the
Rust toolchain (via [fenix](https://github.com/figsoda/fenix), Rust 1.100+
for the `gpui-kit` dependency graph) and every native library, on any
Linux distro with Nix installed.

```sh
nix build                     # result/bin/slipway
nix run .                     # launch straight from the checkout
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

## Fedora 45 KDE Plasma

With Nix flakes enabled and Tailscale running, run the following once from
the checkout as your desktop user. Operator access lets Slipway change
Tailscale settings without asking for a password on each switch.

```sh
nix profile install .
sudo tailscale set --operator=$USER
slipway
```

In **Rotation & Settings**, enable **Show tray icon** to keep the scheduler
running when you close the window. The tray menu lets you connect or
disconnect, rotate now, reopen Slipway, or quit. A gray minus means
disconnected, a green check means connected, and a blue arrow means an
active exit node. Hover over the orange exclamation mark for the warning.
Turn off the tray icon to quit on close. `slipway --minimized` opens the
window if the tray is disabled or unavailable.

**Start Slipway at login** writes `$XDG_CONFIG_HOME/autostart/slipway.desktop`
with `--minimized`. It prefers the matching installed wrapper at
`~/.nix-profile/bin/slipway`. When running another build it uses that
build's absolute launcher path. After installing or upgrading, start the
installed version and toggle login off and on if the entry points into
`/nix/store`. The profile path follows upgrades and survives garbage collection.

## Rotate from a shell or timer

`slipway rotate` requests one switch using your configured group and
strategy. It forwards to the open app or runs on its own and exits.
If Tailscale is disconnected or no candidate is online, it leaves the
current routing in place. Picking an exit node manually pauses the
built-in schedule until you resume it.

For rotation while the GUI is closed, turn off scheduled rotation in
Slipway to avoid duplicate switches and create these two user units.

`~/.config/systemd/user/slipway-rotate.service`

```ini
[Unit]
Description=Switch Slipway exit node

[Service]
Type=oneshot
ExecStart=%h/.nix-profile/bin/slipway rotate
```

`~/.config/systemd/user/slipway-rotate.timer`

```ini
[Unit]
Description=Rotate Slipway exit node every 30 minutes

[Timer]
OnStartupSec=30min
OnUnitActiveSec=30min

[Install]
WantedBy=timers.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now slipway-rotate.timer
```

## Files and troubleshooting

- Settings and groups live in `$XDG_CONFIG_HOME/slipway/config.toml`
  (default `~/.config/slipway/config.toml`). The tray defaults to
  `tray_enabled = true`. Autostart uses the same config root.
- Rotation progress lives in `$XDG_STATE_HOME/slipway/state.toml`
  (default `~/.local/state/slipway/state.toml`).
- The running instance listens at `$XDG_RUNTIME_DIR/slipway/ipc.sock`.
  Set `TS_SOCKET` to override `/run/tailscale/tailscaled.sock`.

Errors print to stderr. Raise the verbosity with `RUST_LOG=debug slipway`.
