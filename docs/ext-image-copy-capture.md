# Research: `ext-image-copy-capture-v1` in `conchy-wm` and `smithay`

**Roadmap task:** `5.5.1` (`5.5` — New screen capture protocol)  
**Target repos:** `conchy-wm`, `smithay` (consumers: `conchy-shot`, `conchy-rec`, `conchy-portal`)

---

## 1. Executive Summary & Decision

`conchy-wm` and `smithay` **already have working `ext-image-copy-capture-v1` support for outputs and pointer cursor sessions** (inherited from the `niri` base). What is missing is **toplevel (window) capture** (`ext-foreign-toplevel-image-capture-source-manager-v1`) and migrating Conchy OS first-party consumers (`conchy-shot`, future `conchy-rec`) onto the protocol.

### Decision

1. **Keep `ext-image-copy-capture-v1` in `conchy-wm` and extend it with foreign-toplevel capture sources in `5.5.2`.** Implement `ext_foreign_toplevel_image_capture_source_manager_v1` directly in `conchy-wm` against `ForeignToplevelManagerState` (`MappedId` / `WlSurface`) and reuse the existing `Mapped::render_for_screen_cast` / `WindowCastRenderElements` rendering pipeline.
2. **Do not modify `smithay` unless fixing minor protocol edge cases.** Smithay's `image_capture_source` and `image_copy_capture` modules are already feature-complete enough for output, cursor, and custom sources.
3. **Migrate `conchy-shot` (`5.5.2`) and target `conchy-rec` (`5.2.1`) to `ext-image-copy-capture-v1`.** This unlocks direct single-window capture (including occluded/off-screen windows) and separate cursor/content capture.
4. **Keep `org.gnome.Mutter.ScreenCast` in `conchy-wm` + `conchy-portal` for `xdg-desktop-portal` `ScreenCast`.** Moving PipeWire stream ownership out of `conchy-wm` into `conchy-portal` is possible later via `ext-image-copy-capture-v1`, but unnecessary today because `conchy-wm`'s PipeWire backend already provides DMA-BUF, window casts, dynamic cast targets, and `block-out-from "screencast"` rules.

---

## 2. Current Implementation Audit

### 2.1 `smithay` (`../smithay`)

Both protocol modules already exist in `smithay::wayland`:

- **`src/wayland/image_capture_source/mod.rs`** (`ext-image-capture-source-v1`, v1):
  - `ImageCaptureSourceState` + `ImageCaptureSourceHandler` (`source_destroyed`).
  - `OutputCaptureSourceState` + `OutputCaptureSourceHandler` (`ext_output_image_capture_source_manager_v1` v1).
  - `ToplevelCaptureSourceState` + `ToplevelCaptureSourceHandler` (`ext_foreign_toplevel_image_capture_source_manager_v1` v1).
  - `ImageCaptureSource::new()` + `UserDataMap` for compositor-defined custom capture sources.
- **`src/wayland/image_copy_capture/mod.rs`** (`ext-image-copy-capture-v1`, v1):
  - `ImageCopyCaptureState` + `ImageCopyCaptureHandler` for `ext_image_copy_capture_manager_v1` v1, sessions, cursor sessions, and frames.
  - Supports both **SHM** (`wl_shm::Format`) and **DMA-BUF** (`DmabufConstraints` with DRM render node `DrmNode` and `(Fourcc, Vec<Modifier>)`).
  - Supports `Options::PaintCursors`, separate `CursorSession` / `CursorSessionRef` (`enter`, `leave`, `position`, `hotspot`), client/compositor `damage` rectangles, and presentation timestamps.

**Observed Smithay limitations / edge cases:**

1. **Toplevel source state coupling:** `ToplevelCaptureSourceState` binds exclusively to `smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle`. As documented in `src/wayland/image_capture_source/mod.rs`, compositors with a custom foreign-toplevel implementation must handle `ExtForeignToplevelImageCaptureSourceManagerV1` themselves and create `ImageCaptureSource::new()`.
2. **Missing inner session `destroyed` callback for cursor sessions:** `Dispatch2<ExtImageCopyCaptureSessionV1, D> for CursorSessionData` does not implement `destroyed()`, so `ImageCopyCaptureHandler::cursor_session_destroyed` only fires when `ExtImageCopyCaptureCursorSessionV1` itself is destroyed (noted by a `FIXME` in `conchy-wm/src/handlers/image_copy_capture.rs`).
3. **Concurrent frame guard:** `ExtImageCopyCaptureSessionV1::create_frame` appends unconditionally to `active_frames` rather than enforcing `duplicate_frame`; `conchy-wm` works around this by rejecting a second concurrent frame in `ImageCopyCaptureHandler::frame`.

### 2.2 `conchy-wm`

`conchy-wm` already implements `ext-image-copy-capture-v1` for **outputs and cursor sessions**:

- **State & globals (`src/wm.rs`):** Registers `ImageCaptureSourceState`, `OutputCaptureSourceState`, and `ImageCopyCaptureState` (gated by `client_is_unrestricted`).
- **Handlers (`src/handlers/image_copy_capture.rs`):**
  - Implements `ImageCaptureSourceHandler`, `OutputCaptureSourceHandler`, and `ImageCopyCaptureHandler`.
  - Negotiates `wl_shm::Format::Xrgb8888` + primary-renderer DMA-BUF formats (`output_capture_constraints`, prioritizing `Xrgb8888` / `Argb8888`).
  - Negotiates `wl_shm::Format::Argb8888` for cursor sessions (`cursor_capture_constraints`).
- **Rendering & lifecycle (`src/wm.rs`):**
  - `refresh_image_copy_capture` drops sessions for removed outputs and renegotiates constraints on mode/size changes.
  - `render_for_image_copy_capture` renders with `RenderTarget::ScreenCapture` (honoring `block-out-from "screencast"` rules), tracks per-session damage via `OutputDamageTracker`, supports both `render_to_dmabuf` (with `SyncPoint` fencing via `frame_success_after_sync`) and `render_to_shm`, and passes HDR `reference_luminance`.
  - `render_for_image_copy_cursor_capture` + `refresh_image_copy_cursor_sessions` deliver separate cursor image frames and transformed buffer-space cursor positions/hotspots.
  - `src/ipc/server.rs` exposes active `image_copy_sessions` / `image_copy_cursor_sessions` via cast IPC queries.

**What is still missing in `conchy-wm`:**

- **Toplevel capture (`ext-foreign-toplevel-image-capture-source-manager-v1`):** `conchy-wm` implements `ExtForeignToplevelListV1` and `ZwlrForeignToplevelManagerV1` in a custom `ForeignToplevelManagerState` (`src/protocols/foreign_toplevel.rs`), so `ToplevelCaptureSourceState` is not wired up and `ImageCopySession` only recognizes `WeakOutput`.
- **Off-screen / minimized window capture parity:** As with PipeWire window casts (`render_windows_for_screen_cast` in `src/screencasting/mod.rs`), rendering a window that is currently unscheduled/off-output needs explicit redraw/frame-callback handling if standalone window capture is used while scrolled out of view.
- **Legacy protocol still present:** `zwlr_screencopy_manager_v1` (`src/protocols/screencopy.rs`) remains active alongside `ext-image-copy-capture-v1`.

---

## 3. What `ext-image-copy-capture-v1` Gives Each Consumer

| Consumer | Current mechanism | Benefits of `ext-image-copy-capture-v1` |
|---|---|---|
| **`conchy-shot`** | `libwayshot` (`0.7.3`) over `zwlr-screencopy-manager-v1` (`conchy-shot/src/capture.rs`), capturing every output twice (with/without pointer). | Enables true **single-window capture** (`ext-foreign-toplevel-image-capture-source-manager-v1`), avoids capturing occluded/overlapping windows, separates cursor from window/output pixels cleanly, and replaces unmaintained `wlr-screencopy` usage. |
| **`conchy-rec`** (`5.2.1`) | Not yet implemented (`D3` pending). | Zero-copy **DMA-BUF** frame capture, compositor-computed **damage rectangles** (skip unchanged frames), separate **cursor session** (cursor rendered only on shape change), and both monitor and window sources without D-Bus/`Mutter.ScreenCast` coupling. |
| **`conchy-portal`** (`ScreenCast`) | `xdg-desktop-portal-conchy` (`crates/daemon/src/screencast.rs`) invokes `org.gnome.Mutter.ScreenCast` in `conchy-wm`, which runs PipeWire (`src/screencasting/mod.rs`). | Long-term option to move PipeWire stream production out of `conchy-wm` into `conchy-portal`. Not urgent because `conchy-wm`'s PipeWire path already handles DMA-BUF, window casts, dynamic cast targets, and `block-out-from`. |
| **`wayvnc` / mirror tools** | `ext-image-copy-capture-v1` (or fallback `wlr-screencopy`). | Output + cursor sessions with damage tracking already work today in `conchy-wm`; toplevel capture unlocks single-window mirroring/sharing tools. |

---

## 4. Effort & Scope Estimate (for `5.5.2`)

### 4.1 `conchy-wm`: Toplevel Capture (~2–4 days)

1. **Foreign-toplevel capture source global (`src/protocols/foreign_toplevel.rs` / `src/handlers/image_copy_capture.rs`):**
   - Bind `ExtForeignToplevelImageCaptureSourceManagerV1` (v1) with `client_is_unrestricted`.
   - On `CreateSource { source, toplevel_handle }`, resolve the `WlSurface` / `MappedId` from `ForeignToplevelManagerState::toplevels` (`ext_list_instances`), construct `ImageCaptureSource::new()`, and store the window identifier (`MappedId`) in `source.user_data()`.
2. **Generalize `ImageCopySession` target:**
   - Replace `source_output`-only matching with `enum CaptureTarget { Output(WeakOutput), Toplevel(MappedId) }`.
   - Compute window `BufferConstraints` from `mapped.window.bbox_with_popups().to_physical_precise_up(scale)` (matching `cast_params_for_window` in `src/screencasting/mod.rs`).
   - Stop toplevel sessions automatically when the window closes (`refresh_image_copy_capture` + window unmap cleanup).
3. **Render toplevel frames:**
   - Reuse `Mapped::render_for_screen_cast` + `WindowCastRenderElements` + `OutputDamageTracker` (into `render_to_dmabuf` / `render_to_shm`), plus `pointer_pos_for_window_cast` for window-relative `CursorSession` coordinates.
   - Trigger redraw/capture even when a captured window is scrolled off-screen or covered by other columns.
4. *(Optional small fix in `smithay`)*: Add `destroyed` forwarding in `CursorSessionData`'s `ExtImageCopyCaptureSessionV1` dispatch to clear the `FIXME` in `conchy-wm/src/handlers/image_copy_capture.rs`.

### 4.2 `conchy-shot`: Client Migration (~2–3 days)

- Add a `wayland-client` + `wayland-protocols` capture backend in `conchy-shot/src/capture.rs` implementing `ext-image-copy-capture-manager-v1` + `ext-output-image-capture-source-manager-v1` + `ext-foreign-toplevel-image-capture-source-manager-v1` (with `PaintCursors` or separate cursor capture, keeping `wlr-screencopy` only as fallback if needed for older compositors).
- Expose single-window selection/capture using the foreign-toplevel source list.

### 4.3 `conchy-portal`: Deferred

- Do **not** couple `5.5.2` to rewriting `ScreenCast` in `conchy-portal`. Keep `Mutter.ScreenCast` for browser/OBS portals and revisit portal-side PipeWire only if removing PipeWire from `conchy-wm` becomes a separate goal.
