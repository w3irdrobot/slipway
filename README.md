# Slipway

A Linux-first tray and desktop app for your Tailscale tailnet: see peers,
switch exit nodes, and rotate them on a schedule. Built in Rust with GPUI
(via `gpui-kit`) and a native KDE tray icon (via `ksni`). Slipway talks only
to the local `tailscaled` socket and session D-Bus — zero outbound network
calls.

The sidebar shows your connection and lets you connect, disconnect, or sign
in from any screen. In **Tailnet**, search devices by name, address, OS, or
tag. Click an address to copy it. Hover over **IPv6** to see the full
address, or click to copy it.

In **Exit Nodes**, **All** lists your own nodes, nodes shared with you, and
Mullvad servers grouped by location. Select a group card on the right to
pin nodes to it from the main list. Hover over the card’s summary to see
all its rules. Use the pencil to rename the group, remove missing pins,
or edit rules.

When adding a rule, type a country name or code and pick a suggestion with a
click or **↓** then **Enter**. The field shows the name and code, like
`Switzerland (CH)`, and the rule saves `CH`. You can also enter a two-letter
code directly or leave the field blank to match any country.

**Rotation & Settings** can switch within a group at an interval (like
`1h 30m`) or on a five-field cron schedule in local time.

Under **Appearance**, Slipway follows the system theme by default. Choose
**Light** or **Dark** to override it. Turn on **Compact lists** for single-line
device and exit node rows. Widen the window to enlarge text and form fields.
Hover over an info icon for details.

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

Closing the window doesn't stop Slipway. With the tray icon on (the
default), the app keeps running in the system tray, and scheduled rotation
keeps switching exit nodes while the window is closed. In the tray menu,
**Open Slipway** brings the window back and **Quit** stops the app and its
schedule. The menu also lets you connect or disconnect and rotate now.

The Slipway tray icon is gray when disconnected, green when connected, and
blue when using an exit node. Orange means a warning. Hover for details.
If you turn off **Show tray icon** in **Rotation & Settings**,
closing the window quits Slipway, and rotation stops with it.

**Start Slipway at login** launches Slipway minimized to the tray when you
log in, so rotation starts without opening the window. Turn it on from the
copy you installed with `nix profile install .`: that copy runs from
`~/.nix-profile/bin/slipway`, a path that stays put across upgrades. A copy
started with `nix run` lives at a `/nix/store/...` path that changes on every
rebuild, so a login entry made from it eventually breaks.

## Rotate from a shell

`slipway rotate` asks for one switch now, using your configured group and
strategy. If Slipway is running, the command hands the request to it.
Otherwise it switches once and exits. If Tailscale is disconnected or no
candidate is online, it leaves the current routing in place. Picking an exit
node manually pauses the built-in schedule until you resume it.

You don't need a timer or systemd unit for scheduled rotation; the running
app handles it.

## Files and troubleshooting

- Settings and groups live in `$XDG_CONFIG_HOME/slipway/config.toml`
  (default `~/.config/slipway/config.toml`). The top-level defaults include
  `tray_enabled = true`, `theme = "system"` (also `"light"` or `"dark"`),
  and `compact_lists = false`. Autostart uses the same config root.
- Rotation progress lives in `$XDG_STATE_HOME/slipway/state.toml`
  (default `~/.local/state/slipway/state.toml`).
- The running instance listens at `$XDG_RUNTIME_DIR/slipway/ipc.sock`.
  Set `TS_SOCKET` to override `/run/tailscale/tailscaled.sock`.

Errors print to stderr. Raise the verbosity with `RUST_LOG=debug slipway`.
