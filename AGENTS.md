# AGENTS.md — `conchy-wm`

Guidance for AI coding agents and contributors working in `/home/michael/Projects/conchy/conchy-wm`.

---

## 1. Shared Conchy OS Rules

- **Rolling release**: Conchy OS is a rolling distribution with date-based packaging (`YYYYMMDD`) and no semantic distro or package version numbers. Do not introduce release version tags, versioned changelogs, or release workflows. *(Note: `Cargo.toml` keeps the inherited upstream `niri` workspace `version = "26.4.0"` solely as a Cargo manifest field; do not invent new release versions.)*
- **Rust-only for our own code**: All core Conchy OS components are implemented in pure Rust with no GTK or Qt dependencies. *(Note: the workspace member `conchy-visual-tests` uses `gtk4` / `libadwaita` strictly as an interactive visual test harness; never introduce GTK or Qt into `conchy-wm`, `conchy-wm-config`, or `conchy-ipc`.)*
- **One utility = one task**: `conchy-wm` is strictly responsible for the scrollable-tiling Wayland compositor, IPC server/client (`conchy-wm msg`), and KDL config validation (`conchy-wm validate`). Bar/dock/launcher/notifications belong in `conchy-shell`, config persistence and `org.conchy.Config` in `conchy-config`, session supervision in `conchy-session`, portal backends in `conchy-portal`, screen locking in `conchy-lock`, and screenshots in `conchy-shot`.
- **Target distributions**: **Void Linux (`glibc` / `runit` / `xbps`) first**, **Arch Linux second**. Keep the `systemd` Cargo feature disabled by default (`runit` / non-systemd init).
- **Git workflow**: Single long-lived branch `main`. Create short-lived PR branches and delete them after merge. Never force-push `main`, and do not run `git commit` or `git push` unless explicitly instructed.
- **Roadmap workflow**: Project-wide tasks, `depends`, architectural `decisions`, and `done_when` criteria are tracked in [`../conchy-os/ROADMAP.md`](../conchy-os/ROADMAP.md) and [`../conchy-os/roadmap.json`](../conchy-os/roadmap.json); follow [`../conchy-os/.agents/skills/conchy-dev/SKILL.md`](../conchy-os/.agents/skills/conchy-dev/SKILL.md). Verify `done_when` criteria before completing work, and update status in `roadmap.json` (plus rebuild `docs/roadmap.html` via `./scripts/build-roadmap.py`) in the same PR when instructed.
- **Mandatory zero-warning verification gate**: Every Rust change must pass all three checks cleanly:
  ```sh
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```

---

## 2. Safety & Session Isolation Rules

- **Never touch the live user desktop session**:
  - Do **NOT** run `hyprctl` or any IPC command against the live compositor or shell.
  - Do **NOT** kill, signal, or restart running user session processes (`conchy-wm`, `conchy-shell`, `conchy-session`, etc.).
  - Do **NOT** run `conchy-wm --session` on a live desktop — `--session` strips `DISPLAY`/`WAYLAND_DISPLAY`/`WAYLAND_SOCKET` (outside WSL), sets `XDG_CURRENT_DESKTOP=conchy` and `XDG_SESSION_TYPE=wayland`, claims TTY/DRM/D-Bus services, and exports variables to the user session environment.
  - Do **NOT** edit `~/.config`, `~/.local`, system paths (`/usr`, `/etc`), or sibling repositories (including `../smithay`) when working on `conchy-wm`.
- **Isolate `XDG_CONFIG_HOME` (and D-Bus)**:
  - Whenever running tests or CLI commands that touch config paths, isolate `XDG_CONFIG_HOME` in a temporary directory (`mktemp -d` in shell or `tempfile` in Rust) and clean it up afterward.
  - **The `dconf` / `gsettings` trap**: Isolating `XDG_CONFIG_HOME` alone does not prevent GLib/GTK/`dconf` processes (such as `conchy-visual-tests` or portal-interacting tools) from talking to the host user's `dconf` daemon over `DBUS_SESSION_BUS_ADDRESS`. Unset `DBUS_SESSION_BUS_ADDRESS` (`env -u DBUS_SESSION_BUS_ADDRESS`) and/or set `GSETTINGS_BACKEND=memory` when isolating GLib/GTK tools.
- **Process cleanup safety**: Never use `pkill -f` with a pattern that can match your own shell or command line.
- **No unverified `.so` files**: Never load unverified `.so` shared libraries (for example via `LD_PRELOAD`) or install untested binaries/libraries into `/usr` or `/etc`.

---

## 3. Repository Specifics (`conchy-wm`)

### Workspace Layout & Patch Setup
- **Root package**: `conchy-wm` (`src/`, binary `conchy-wm`).
- **Workspace members** (`Cargo.toml`):
  - `conchy-wm-config` — KDL parser (`knuffel`), defaults, and configuration structs (`~/.config/conchy/wm.kdl` and `/etc/conchy/wm.kdl`, overridable via `CONCHY_CONFIG` with `NIRI_CONFIG` fallback).
  - `conchy-ipc` — IPC message types, `CONCHY_SOCKET` (`NIRI_SOCKET` fallback) helpers, and `clap` CLI definitions.
  - `conchy-visual-tests` — `gtk4` / `libadwaita` visual test harness only.
- **Local Smithay patch**: `Cargo.toml` patches upstream Smithay via:
  ```toml
  [patch."https://github.com/Smithay/smithay.git"]
  smithay = { path = "../smithay" }
  smithay-drm-extras = { path = "../smithay/smithay-drm-extras" }
  ```
  Do **not** modify `../smithay` when working on `conchy-wm` unless explicitly asked.
- **Features & resources**:
  - `default = ["dbus", "screencast"]`. Keep `systemd` optional and **off by default** (Void/runit).
  - `resources/conchy-portals.conf` configures `xdg-desktop-portal` backends for `conchy`.
  - `resources/default-config.kdl` provides the default `wm.kdl` config template.

### Style, Formatting, and Linting
- **Comment & docstring language**: **English**. Preserve existing unrelated comments and docstrings, and write all new Rust comments and docstrings in English.
- **Formatting (`rustfmt.toml`)**: `rustfmt.toml` includes nightly-only options (`imports_granularity`, `group_imports`, `wrap_comments`, `comment_width`) that stable `rustfmt` ignores with warnings (`Warning: can't set ...`). Those warnings are expected on stable toolchains; `cargo fmt --all -- --check` must still pass on stable `rustfmt`.
- **Clippy (`clippy.toml`)**: Configures `ignore-interior-mutability` for `smithay::desktop::Window`, `smithay::output::Output`, and `wayland_server::backend::ClientId`.

---

## 4. Void Linux Build Dependencies

On Void Linux (`glibc`), install the required build toolchain and development headers:

```sh
xbps-install -y \
  pkg-config gcc clang cmake python3 ninja \
  libdrm-devel libgbm-devel libinput-devel libseat-devel \
  eudev-libudev-devel libdisplay-info-devel wayland-devel \
  libxkbcommon-devel pixman-devel MesaLib-devel libglvnd-devel \
  pipewire-devel pango-devel cairo-devel glib-devel dbus-devel \
  gtk4-devel libadwaita-devel shaderc
```

Minimal/CI containers starting from `ghcr.io/void-linux/void-glibc-full:latest` also need `rust cargo git bash zstd`, and `SHADERC_LIB_DIR=/usr/lib` tells `shaderc-sys` to link Void's `shaderc` package instead of compiling bundled C++ shaderc via CMake.

---

## 5. Testing & Safe Workflows

### Verification Suite
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Safe Config Validation
Validate a config file without touching `~/.config/conchy/`:

```sh
tmp=$(mktemp -d)
cp resources/default-config.kdl "$tmp/wm.kdl"
XDG_CONFIG_HOME="$tmp" cargo run -- validate --config "$tmp/wm.kdl"
rm -rf "$tmp"
```

### Nested Compositor Testing
To test `conchy-wm` interactively inside a nested Wayland window without interfering with the host compositor (`Mod = Alt`), use the helper script in `conchy-os`:

```sh
../conchy-os/scripts/run-nested.sh
```

Never launch `conchy-wm --session` on a live desktop session.

### Void CI
[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs on `push` and `pull_request` to `main` inside `ghcr.io/void-linux/void-glibc-full:latest`, checks out both `conchy-wm` and `conchy-os/smithay`, and enforces `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
