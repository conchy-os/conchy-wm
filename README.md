# Conchy WM

Open windows in a horizontal strip of columns. Drag the strip with **Mod + middle mouse** or move the focus one column at a time. Workspaces stack vertically, and minimized windows stay within reach in the dock.

[Conchy OS](https://github.com/conchy-os/conchy-os) · [Shell](https://github.com/conchy-os/conchy-shell) · [Session](https://github.com/conchy-os/conchy-session) · [Configuration](https://github.com/conchy-os/conchy-config)

![Scrolling from a folder in Conchy Files to a koi illustration in Conchy View](docs/media/scroll.gif)

## Build

Conchy WM is a fork of [niri](https://github.com/niri-wm/niri). Its Cargo workspace uses the Conchy fork of Smithay from a sibling checkout. Install the [Void development dependencies](.github/workflows/ci.yml) and a Rust toolchain, then build from a fresh directory.

```sh
git clone https://github.com/conchy-os/smithay.git
git clone https://github.com/conchy-os/conchy-wm.git
cd conchy-wm
cargo build --locked --release --bin conchy-wm
target/release/conchy-wm validate --config resources/default-config.kdl
```

### Try it in a window

From the same directory, inside a graphical session, run the nested compositor with the distribution's [test bindings](https://github.com/conchy-os/conchy-os/blob/main/scripts/nested-config.kdl). The test setup calls Ghostty, Hyprpaper and Conchy Shell from your PATH.

```sh
git clone https://github.com/conchy-os/conchy-os.git ../conchy-os
dbus-run-session -- ../conchy-os/scripts/run-nested.sh
```

Use **Alt+Enter** for Ghostty, **Alt+H/L** to focus a column, **Alt+O** for the overview and **Alt+Shift+E** to quit. Reserve `--session` for a real login.

## Configuration and IPC

Start with [default-config.kdl](resources/default-config.kdl). User settings live in `~/.config/conchy/wm.kdl`. Use `CONCHY_CONFIG` to specify another file. The [inherited wiki](docs/wiki/README.md) covers the underlying layout and configuration concepts.

Inside Conchy WM, the CLI connects to `$CONCHY_SOCKET`. The legacy `NIRI_CONFIG` and `NIRI_SOCKET` names also work.

```sh
conchy-wm msg outputs
conchy-wm msg workspaces
conchy-wm msg windows
conchy-wm msg action focus-column-right
```

## Rendering and development

The compositor implements color management, HDR, explicit sync and tearing control. Direct scanout and asynchronous flips depend on the display, driver and surface. The software renderer disables blur and animations.

- [conchy-wm-config](conchy-wm-config) parses KDL.
- [conchy-ipc](conchy-ipc) defines requests, replies and events.
- [conchy-visual-tests](conchy-visual-tests) exercises the layout using mock windows.

[GPL-3.0-or-later](LICENSE)
