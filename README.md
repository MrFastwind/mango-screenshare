# mango-screenshare

An XDG Desktop Portal ScreenCast backend for MangoWM, with optional GTK4
display/window selection and PipeWire integration.

[![CI](https://github.com/MrFastwind/mango-screenshare/actions/workflows/ci.yml/badge.svg)](https://github.com/MrFastwind/mango-screenshare/actions/workflows/ci.yml)
[![AUR version](https://img.shields.io/aur/version/mango-screenshare)](https://aur.archlinux.org/packages/mango-screenshare)
[![License: GPL-3.0](https://img.shields.io/github/license/MrFastwind/mango-screenshare)](LICENSE)

It implements `org.freedesktop.impl.portal.ScreenCast` for Mango using
`ext-image-copy-capture` and PipeWire. This backend only owns ScreenCast.
Leave other portal interfaces on your existing backends, such as luminous,
generic, GTK, or KDE.

## install

### Arch Linux (AUR)

```sh
paru -S mango-screenshare
# or: yay -S mango-screenshare
```

The AUR package installs the **prebuilt Linux x86_64 binary** from GitHub Releases.
**Rust and Cargo are not required**. The package includes the portal, D-Bus and
systemd integration files. Runtime dependencies are installed by the package manager.

### Prebuilt GitHub release

Prebuilt Linux x86_64 archives and SHA-256 checksums are available on the
[GitHub Releases page](https://github.com/MrFastwind/mango-screenshare/releases).
Manual installation requires installing the matching portal, D-Bus and systemd
integration files from the release's source tree as well as the binary.

### Build from source

Build dependencies: Rust/Cargo, `pkg-config`, `libpipewire-0.3`, `libgbm`,
`libdrm`, `wayland`, and for the default build `gtk4` and `libadwaita`.

```sh
git clone https://github.com/MrFastwind/mango-screenshare
cd mango-screenshare
make install
```

Run `make install` as your normal user. It builds the release binary and uses
`sudo` only for the system files under `/usr`. It installs the portal, D-Bus and
systemd user integration files, then reloads and enables the user service.

For a per-user install under `~/.local` without `sudo`:

```sh
make install-local
```

User-level portal definitions require `xdg-desktop-portal >= 1.20.1`.

Other useful targets:

```sh
make build              # build only
make build-no-picker    # build without GTK picker
make check              # environment self-check
make uninstall          # remove system files installed by make install
make uninstall-local    # remove files installed by make install-local
make help
```

For packaging, stage the system install with `DESTDIR`:

```sh
make install DESTDIR="$pkgdir" SKIP_SERVICE=1
```

`PREFIX` defaults to `/usr`; override it with `PREFIX=/usr/local` if desired.
Both install targets substitute the binary path into the D-Bus and systemd
unit files automatically. Neither modifies your portal configuration.

## configuration

**This backend never modifies portal configuration files.** It installs a
`mango.portal` with `UseIn=mango`. You must explicitly opt in for ScreenCast.

Edit or create `~/.config/xdg-desktop-portal/mango-portals.conf` and put
`mango` first for ScreenCast while keeping your existing fallback:

```ini
[preferred]
org.freedesktop.impl.portal.ScreenCast=mango;luminous
```

Keep `default=gtk` or your existing defaults for all other interfaces. Do not
change the global `portals.conf` or `niri-portals.conf`; this keeps Mango
changes isolated from other desktops and portal backends.

Then restart the portal frontend for the new preference to take effect:

```sh
systemctl --user restart xdg-desktop-portal
```

Verify with:

```sh
mango-screenshare check
```

On NixOS, the module configures the Mango desktop preference declaratively:

```nix
services.mango-screenshare.enable = true;
```

## behavior

**picker mode (default)** — a GTK4 dialog with Displays / Windows tabs appears
when an app requests screen sharing (OBS, Discord, Firefox, etc.). Targets come
from Mango's `mmsg` IPC and capture uses the modern
`ext-image-copy-capture-v1` Wayland protocol. The user must explicitly approve
sharing even when only one target is available.

Set `MANGO_SCREENSHARE_NO_PICKER=1` to skip the dialog. Pickerless mode
auto-selects the focused monitor and supports monitor capture only. It does not
silently choose a window.

Cursor modes supported: Hidden and Embedded (including composite/overlay cursor
when Mango provides it). Metadata-only cursor streams are not advertised.

### env vars

| variable | effect |
|----------|--------|
| `MANGO_SCREENSHARE_NO_PICKER=1` | skip picker and auto-select the focused monitor |
| `MANGO_SCREENSHARE_DMABUF=1` | opt in to DMA-BUF capture; default is SHM for WebRTC/Discord color compatibility |
| `MANGO_MMSG_BIN=/path/to/mmsg` | override the `mmsg` binary path |
| `MANGO_INSTANCE_SIGNATURE` | Mango IPC socket; inherited from the Mango session |

`mmsg` and the Wayland connection (`WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`) must be
available to the portal service. Mango normally exports these to the systemd
user environment. If `mmsg` calls fail, check the Mango session environment.

### debug

Open the picker dialog standalone without starting a portal session:

```sh
mango-screenshare --debug-picker
```

Run basic environment checks:

```sh
mango-screenshare check
```

## how it works

```text
app -> xdg-desktop-portal -> mango-screenshare -> libwayshot (ext-image-copy-capture) -> PipeWire
```

1. an app calls `CreateSession` and `SelectSources` on the portal frontend
2. xdg-desktop-portal forwards the request to mango-screenshare
3. mango-screenshare lists Mango monitors/windows and asks for consent
4. the app calls `Start`; mango-screenshare starts a Wayland image copy session
5. captured buffers are delivered through a PipeWire `Video/Source` node
6. the PipeWire node id is returned to xdg-desktop-portal
7. xdg-desktop-portal exposes the appropriate PipeWire remote to the app

Pending calls export `org.freedesktop.impl.portal.Request`. An application's
`Request.Close` cancels its chooser or in-flight capture startup. Clicking
Cancel in the chooser also returns the portal's cancelled response. Closing a
portal session stops the PipeWire stream and destroys the capture session.
When the captured window closes or capture stops, the backend emits
`Session.Closed` and removes the session object.

## dependencies

- **runtime:** `xdg-desktop-portal`, `pipewire`/`libpipewire`, `mangowm`,
  `libdrm`, `mesa` (libgbm), `wayland`, and GTK4/libadwaita for the picker
- **build from source only:** Rust/Cargo, `pkg-config`, `libpipewire-0.3`,
  `libgbm`, `libdrm`, `wayland`, and for the picker `gtk4`, `libadwaita`

The test suite requires `dbus-daemon`. Its lifecycle tests create private buses
and do not use the desktop session bus or start a real screen capture. Live
capture tests are ignored by default and can be run inside a Mango session with
`cargo test --no-default-features live_ -- --ignored`.

## troubleshooting

**picker doesn't appear** — make sure you built with default features
(`cargo build --release`), ensure `MANGO_SCREENSHARE_NO_PICKER` is unset, and
check the service log:

```sh
journalctl --user -u mango-screenshare -n 20
```

**screen sharing silently uses another backend** — verify
`~/.config/xdg-desktop-portal/mango-portals.conf` contains
`org.freedesktop.impl.portal.ScreenCast=mango` before other backends, then
restart `xdg-desktop-portal`. Run `mango-screenshare check`.

**no displays or windows in picker** — verify `mmsg get all-monitors` and
`mmsg get all-clients` work in the same session environment as the service.

**window capture fails** — check that Mango advertises the
`ext-image-copy-capture` and foreign-toplevel capture protocols. The selected
window may also have closed before `Start`.

## license and credits

GPL-3.0-or-later. This is a Mango fork of
[niri-screenshare](https://github.com/pantarune/niri-screenshare) by pantarune.

- [pantarune](https://github.com/pantarune) — original niri-screenshare
- [Ly-sec](https://github.com/Ly-sec) — GTK4 picker, cancel fix, NixOS packaging
- [xdg-desktop-portal-luminous](https://github.com/waycrate/xdg-desktop-portal-luminous) — PipeWire screencast capture pattern (GPL-3.0-or-later)
