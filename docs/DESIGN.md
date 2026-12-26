# Slipway

A Linux-first desktop utility and status bar app for viewing your Tailscale tailnet, switching exit nodes (including Mullvad), organizing exit nodes into hybrid groups, and rotating exit nodes on a schedule. Built in Rust with GPUI and `gpui-kit`, talking directly to `tailscaled`'s local Unix socket with zero outbound network calls.

Status: accepted direction; ticket plan drafted in Anytype (`slipway-v1`).

Expected size: about 11,000 changed lines across the full v1 feature (including Rust source, tests, `flake.nix`, `flake.lock`, and `Cargo.lock` for the `gpui-kit` dependency tree; excluding design docs).

## The problem

Tailscale does not ship an official Linux GUI. Community Linux GUIs exist, but running an unvetted third-party app next to your network daemon requires more trust than necessary, and none of them cleanly solve daily exit-node workflows on a tailnet with Mullvad enabled:

- Checking which tailnet peers are online, their OS/tags, and which nodes advertise exit-node or subnet-router capabilities without living in `tailscale status`.
- Managing 100+ Mullvad exit nodes whose individual server hostnames rotate over time, alongside your own self-hosted exit nodes.
- Grouping approved exit nodes (for example, "Mullvad Switzerland" or "Trusted US + Homelab") and rotating between them automatically on an interval or cron schedule without accidentally dropping exit routing when a server goes offline.
- Having a lightweight, optional KDE Plasma status bar icon for quick connect/disconnect and one-click rotation without burning GPU memory when the main window is closed.

## What using it looks like

You launch `slipway` (or start it with `slipway --minimized` via KDE Autostart). A compact status-aware icon sits in the KDE Plasma panel showing whether Tailscale is disconnected, connected, routing through an exit node, or reporting a rotation warning. Clicking it opens a minimal menu: Open Slipway, Rotate Now, and Disconnect while connected, or Open Slipway and Connect otherwise, with Quit at the bottom.

Clicking Open Slipway opens a compact `gpui-kit` window that follows your KDE light/dark theme with three navigation views:

1. **Tailnet:** Shows your device's live state, active exit node, Connect/Disconnect toggle, and a searchable list of peers with online/offline status, last-seen time, OS, tags, exit-node/subnet badges, and click-to-copy Tailscale IPs. If your user isn't set as the `tailscaled` operator yet, mutation controls run in read-only mode with a copyable `sudo tailscale set --operator=$USER` banner. If Tailscale reports `NeedsLogin`, a button opens the `AuthURL` in your default browser.
2. **Exit Nodes:** Offers one-click None and Tailscale Suggested shortcuts, an Allow LAN Access toggle persisted across switches, your named exit-node groups (combining pinned node IDs and dynamic rules such as Mullvad country/city or self-hosted only), and the full list of available exit nodes split into Own vs. Mullvad.
3. **Rotation & Settings:** Lets you enable or pause scheduled rotation for a chosen group, pick either a simple interval (for example `30m`) or a 5-field cron expression, choose random (no immediate repeat) or round-robin selection, trigger Rotate Now, toggle the tray icon on or off, and configure desktop notifications.

Closing the window hides or tears down the GPUI window to free GPU memory while the tray icon and rotation scheduler keep running. If you disable the tray icon in Settings, closing the window quits Slipway cleanly. You can also trigger a rotation from a terminal or systemd timer with `slipway rotate`.

## Boundaries and trust

**Deliberately out of scope for v1:**

- Tailnet administration (ACLs, DNS settings, user/device approval, key rotation, Tailscale admin console API).
- Tailscale Serve, Funnel, Taildrop file transfers, Shields Up, Accept Routes/Accept DNS toggles, multi-account profile switching, DERP/latency ping tools, and per-device endpoint detail drawers.
- Automatic privilege escalation (`pkexec`, `sudo`, polkit helpers). Slipway never elevates privileges; write operations rely solely on `tailscaled`'s own operator setting (`sudo tailscale set --operator=$USER`).
- Outbound network requests, telemetry, crash reporting, update checks, or external IP echo verification.
- macOS and Windows builds in v1. Core traits keep transports and tray backends replaceable so other platforms can be added later without redesigning `slipway-core`, but v1 targets Linux (developed on headless Debian 13, daily-driven on Fedora 45 KDE Wayland).

**Trust model:**

- **Trusted inputs:** The local `tailscaled` daemon over `/run/tailscale/tailscaled.sock` (or `TS_SOCKET`), the local user's TOML config at `$XDG_CONFIG_HOME/slipway/config.toml`, persisted scheduler state at `$XDG_STATE_HOME/slipway/state.toml`, and local single-instance IPC over `$XDG_RUNTIME_DIR/slipway/ipc.sock` (user-private directory).
- **External / untrusted inputs to handle defensively:** Peer display names, hostnames, tags, and `AuthURL` values returned by `tailscaled` are rendered as plain text (never passed to a shell); `AuthURL` is validated to `https://` before handing to `xdg-open`. Config and state parsing fails cleanly with clear error messages rather than panicking or overwriting user files on syntax errors.
- **Safety invariants QA must hold the build to:**
  - Zero outbound network calls from Slipway itself.
  - Fail-closed rotation: if zero online candidates exist in the active group, Slipway must keep the current exit node and warn rather than clearing the exit node.
  - Manual exit-node selection pauses active rotation so the scheduler never fights the user.
  - Rotation skips ticks while Tailscale is disconnected; it never auto-connects Tailscale just to rotate.
  - Automated tests on Linux build hosts must run exclusively against a mock LocalAPI Unix socket and never mutate the host's live `tailscaled` state.

## The approach

### Workspace layout

```text
slipway/
  flake.nix                 # Pinned Linux devShell + build deps (Wayland, Vulkan, xkbcommon, fontconfig, D-Bus)
  Cargo.toml                # Workspace manifest (standard Cargo build also works natively on Fedora 45)
  crates/
    slipway-core/           # TailscaleClient trait + Linux LocalAPI client, domain models,
                            # hybrid group resolver, TOML config/state, rotation engine, IPC protocol
    slipway-app/            # Binary `slipway`: GPUI + gpui-kit UI, TrayBackend trait + ksni Linux impl,
                            # scheduler runtime, D-Bus notifications, CLI (`--minimized`, `rotate`)
  docs/
    DESIGN.md               # This lasting design document
```

Separating `slipway-core` from `slipway-app` keeps all LocalAPI protocol handling, Mullvad rule matching, cron/interval math, and state persistence decoupled from GPUI and D-Bus. Workers on headless Linux hosts can thoroughly unit- and integration-test `slipway-core` without a Wayland compositor or live Tailscale mutations.

### Tailscale LocalAPI integration (`slipway-core`)

`slipway-core` defines an async `TailscaleClient` trait backed on Linux by an HTTP/1.1 client over the Unix domain socket at `/run/tailscale/tailscaled.sock` (overridable via `TS_SOCKET`, with `Host: local-tailscaled.sock`).

- **State hydration and live push:** Seed with `GET /localapi/v0/status` and `GET /localapi/v0/prefs`, then stream real-time updates from `GET /localapi/v0/watch-ipn-bus` (reconnecting with bounded backoff if `tailscaled` restarts).
- **Mutations:** `PATCH /localapi/v0/prefs` using Tailscale's `MaskedPrefs` contract (`WantRunning` + `WantRunningSet`, `ExitNodeID` + `ExitNodeIDSet`, `ExitNodeAllowLANAccess` + `ExitNodeAllowLANAccessSet`). Empty `ExitNodeID` clears the active exit node.
- **Helpers:** `POST /localapi/v0/suggest-exit-node` for the Suggested shortcut and `POST /localapi/v0/login-interactive` when `BackendState == "NeedsLogin"`.
- **Operator detection:** `/localapi/v0/prefs` omits `OperatorUser` when unset. Slipway treats the session as read-only when running non-root and either `OperatorUser` does not match the current username or a write returns HTTP 403 / `access denied`, surfacing the exact `sudo tailscale set --operator=$USER` setup command.
- **Mullvad and peer modeling:** Peers are parsed from the `Peer` map (nullable/empty when solo or disconnected). Exit-node candidates have `ExitNodeOption == true`; Mullvad nodes are identified by `Location` metadata (`Country`, `CountryCode`, `City`, `CityCode`, `Priority`) and `.mullvad.ts.net` DNS suffix or Mullvad tag.

### Hybrid exit-node groups and config

Config lives at `$XDG_CONFIG_HOME/slipway/config.toml` (written atomically via temp file + rename). Each group contains:

- `name` and stable `id`
- `pinned`: list of `{ node_id, last_known_name }` entries for explicit picks
- `rules`: list of dynamic filter rules matching live exit-node peers by `kind` (`mullvad`, `owned`, or `any`), optional `country_code`, optional `city`, and optional `tags`

Evaluating a group unions `pinned` and `rules`, deduplicates by stable `node_id`, keeps peers advertising `ExitNodeOption`, and classifies each entry as online, offline (shown dimmed, skipped by rotation), or missing (pinned ID absent from current netmap, surfaced as a non-fatal warning).

### Rotation engine, persistence, and CLI coordination

Scheduler state lives at `$XDG_STATE_HOME/slipway/state.toml` (atomic write): `paused`, `last_rotated_at`, `last_node_id`, and `round_robin_index`.

- **Schedules:** Either a simple duration interval (for example `15m`, `2h`) or a standard 5-field cron expression in local time.
- **Selection:** `random` (excludes the current exit node whenever at least two online candidates exist) or `round_robin` (deterministic ordering by stable `node_id`, advancing from `round_robin_index`).
- **Wake and restart catch-up:** On startup or after system suspend/wake (detected via wall-clock vs. monotonic elapsed jump), if rotation is enabled and unpaused, Tailscale is connected, and the next scheduled tick passed while asleep/closed, Slipway waits a short settle delay (default 5 seconds) and performs one catch-up rotation.
- **Single-instance IPC:** A Unix socket at `$XDG_RUNTIME_DIR/slipway/ipc.sock` enforces a single GUI/tray instance. Re-running `slipway` sends `OpenWindow` to the running instance and exits. Running `slipway rotate` sends `RotateNow` to the running instance if alive (keeping scheduler state synchronized), or runs one standalone rotation directly against `tailscaled` and updates `state.toml` when no GUI instance is running.

### KDE Plasma tray, notifications, and GPUI lifecycle

- **Tray backend (`TrayBackend` trait):** Implemented on Linux using `ksni` (pure-Rust `StatusNotifierItem` + `DBusMenu` over `zbus`, no GTK dependency, decoupled from `gpui-kit`'s pinned `gpui` crate version). Runs on its own background task and sends typed `TrayCommand` events over a channel into the app runtime.
- **Minimal tray menu:** opens on left-click. Open Slipway, Rotate Now, Disconnect while connected; Open Slipway, Connect otherwise; Quit after a separator (D-013). Icon changes across four states: Disconnected, Connected, Exit Node Active, Warning/Error.
- **Window lifecycle:** When the tray icon setting is enabled, closing the main window hides or destroys the GPUI window to free GPU memory while keeping the tray and scheduler alive; Open Slipway reopens/focuses it. When the tray icon setting is disabled, closing the window quits cleanly. `--minimized` starts directly in the tray with no initial window.
- **Notifications:** Sent over session D-Bus (`org.freedesktop.Notifications`) for rotation errors and empty/offline group warnings by default, with an opt-in setting for successful rotation notifications.

### Build and host execution policy

- **Target runtime:** Fedora 45 KDE Plasma (Wayland).
- **Development and CI/Capstan host:** Linux only (`agent-node`, Debian 13 headless VM). Every Capstan ticket is tagged `os: linux`, and macOS builds/QA are skipped for v1. Because `agent-node` has no Wayland compositor or KDE session and its live Tailscale config must remain untouched, the ticket plan reaches a thin live trial on Fedora 45 KDE right after the first three tickets (`001`–`003`) before widening into groups, rotation, and tray polish.

## Tradeoffs

- **LocalAPI over CLI shelling:** Slightly more upfront JSON/HTTP code than shelling out to `tailscale`, in exchange for typed responses, real-time push updates via `watch-ipn-bus`, zero subprocess churn, and a clean trait seam for future platforms.
- **Operator setting instead of `pkexec`:** Requires a one-time `sudo tailscale set --operator=$USER` command, in exchange for zero privilege-escalation code and a tiny auditable trust surface.
- **`ksni` instead of `gpui-tray`:** Decouples the tray from `gpui-kit`'s exact bundled `gpui` version and avoids GTK, at the cost of a small channel bridge and maintaining our own `TrayBackend` trait for future macOS/Windows support.
- **In-process scheduler + `slipway rotate` CLI instead of managing systemd timers in v1:** Portable and simple while the tray app runs, while leaving headless systemd timer usage possible via `slipway rotate` without building systemd unit management in v1.

## Open questions

- **GPUI zero-window behavior on Linux Wayland (resolved in Ticket `001`):** Does `gpui-kit`'s bundled `gpui` allow keeping the application loop alive with zero open windows on Wayland (destroying the window on close and creating a fresh one on reopen), or does Linux GPUI exit when the last window closes and require hiding the window or restarting the GPUI loop from a tray supervisor? Ticket `001` must verify the cleanest approach and record it in the decision log.
- **Fedora 45 native build dependencies (verified in the live trial of `001`–`003`):** Confirm the exact Fedora 45 RPM package names needed for building outside Nix (Vulkan/Wayland/xkbcommon/fontconfig/libxcb) alongside `flake.nix`.
- **Mullvad peer field edge cases (verified in the live trial of `001`–`003`):** Verify Mullvad peer JSON fields (`Location`, `Tags`, `DNSName`, `ShareeNode`) against the user's real Mullvad-enabled tailnet during the first live trial.

## Supporting documents

- Feature decisions and ticket plan live in Anytype (`Personal` space, project `slipway`, feature `slipway-v1`), managed via `capstan-ticket`.
