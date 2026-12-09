//! `xdg-session-management-v1` protocol handler and persistent session store.
//!
//! Persists application session tokens and per-toplevel placement metadata alongside
//! `session_layout.rs` (`$XDG_STATE_HOME/conchy/xdg-sessions.json`, overridable via
//! `CONCHY_XDG_SESSIONS_FILE`).

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use conchy_wm_config::PresetSize;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel;
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::layout::scrolling::ColumnWidth;
use crate::layout::{Layout, LayoutElement};
use crate::niri::State;
use crate::protocols::raw::xdg_session_management::v1::server::xdg_session_manager_v1::{
    self, XdgSessionManagerV1,
};
use crate::protocols::raw::xdg_session_management::v1::server::xdg_session_v1::{
    self, XdgSessionV1,
};
use crate::protocols::raw::xdg_session_management::v1::server::xdg_toplevel_session_v1::{
    self, XdgToplevelSessionV1,
};
use crate::window::Mapped;

const VERSION: u32 = 1;
const MAX_PROTOCOL_STRING_LEN: usize = 4096;

/// On-disk container for all `xdg-session-management-v1` sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedXdgSessions {
    pub version: u32,
    pub sessions: HashMap<String, PersistedSession>,
}

impl Default for PersistedXdgSessions {
    fn default() -> Self {
        Self {
            version: 1,
            sessions: HashMap::new(),
        }
    }
}

/// Persisted metadata for a single `xdg_session_v1` session token.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedSession {
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    pub toplevels: HashMap<String, PersistedToplevelState>,
}

/// Persisted placement and sizing state for a named toplevel in a session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedToplevelState {
    pub output_name: Option<String>,
    pub workspace_idx: Option<usize>,
    pub workspace_name: Option<String>,
    pub width_fixed: Option<f64>,
    pub width_proportion: Option<f64>,
    pub is_full_width: bool,
    pub is_floating: bool,
    pub floating_xy: Option<(f64, f64)>,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
}

impl PersistedToplevelState {
    pub fn preset_width(&self) -> Option<PresetSize> {
        if let Some(p) = self.width_proportion {
            Some(PresetSize::Proportion(p))
        } else {
            self.width_fixed
                .map(|w| PresetSize::Fixed(w.round().clamp(64.0, 8192.0) as i32))
        }
    }
}

/// Default persistence path (`$XDG_STATE_HOME/conchy/xdg-sessions.json`).
pub fn default_xdg_sessions_path() -> Option<PathBuf> {
    if let Some(ovr) = env::var_os("CONCHY_XDG_SESSIONS_FILE") {
        return Some(PathBuf::from(ovr));
    }
    let state_dir = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state_dir.join("conchy/xdg-sessions.json"))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_valid_protocol_string(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_PROTOCOL_STRING_LEN && !s.contains('\0')
}

/// Persistent storage backing `xdg-session-management-v1`.
#[derive(Debug, Default)]
pub struct SessionStore {
    path: Option<PathBuf>,
    data: PersistedXdgSessions,
}

impl SessionStore {
    pub fn load_or_default(path: Option<PathBuf>) -> Self {
        let data = path
            .as_deref()
            .and_then(|p| Self::load_file(p).ok())
            .unwrap_or_default();
        Self { path, data }
    }

    pub fn load_file(path: &Path) -> std::io::Result<PersistedXdgSessions> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(&self.data).unwrap_or_default();
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn save_logged(&self) {
        if let Err(err) = self.save() {
            warn!("failed to persist xdg-session-management store: {err:?}");
        }
    }

    pub fn has_session(&self, session_id: &str) -> bool {
        self.data.sessions.contains_key(session_id)
    }

    pub fn create_session(&mut self) -> String {
        let mut token = generate_session_token();
        while self.data.sessions.contains_key(&token) {
            token = generate_session_token();
        }
        let now = now_unix_secs();
        self.data.sessions.insert(
            token.clone(),
            PersistedSession {
                created_at_unix: now,
                updated_at_unix: now,
                toplevels: HashMap::new(),
            },
        );
        self.save_logged();
        token
    }

    pub fn remove_session(&mut self, session_id: &str) -> bool {
        let removed = self.data.sessions.remove(session_id).is_some();
        if removed {
            self.save_logged();
        }
        removed
    }

    pub fn get_toplevel(&self, session_id: &str, name: &str) -> Option<&PersistedToplevelState> {
        self.data
            .sessions
            .get(session_id)
            .and_then(|s| s.toplevels.get(name))
    }

    pub fn has_toplevel(&self, session_id: &str, name: &str) -> bool {
        self.get_toplevel(session_id, name).is_some()
    }

    pub fn upsert_toplevel(
        &mut self,
        session_id: &str,
        name: String,
        state: PersistedToplevelState,
    ) -> bool {
        let Some(session) = self.data.sessions.get_mut(session_id) else {
            return false;
        };
        session.toplevels.insert(name, state);
        session.updated_at_unix = now_unix_secs();
        self.save_logged();
        true
    }

    pub fn remove_toplevel(&mut self, session_id: &str, name: &str) -> bool {
        let Some(session) = self.data.sessions.get_mut(session_id) else {
            return false;
        };
        let removed = session.toplevels.remove(name).is_some();
        if removed {
            session.updated_at_unix = now_unix_secs();
            self.save_logged();
        }
        removed
    }

    pub fn rename_toplevel(&mut self, session_id: &str, old_name: &str, new_name: String) -> bool {
        let Some(session) = self.data.sessions.get_mut(session_id) else {
            return false;
        };
        if session.toplevels.contains_key(&new_name) {
            return false;
        }
        let state = session.toplevels.remove(old_name).unwrap_or_default();
        session.toplevels.insert(new_name, state);
        session.updated_at_unix = now_unix_secs();
        self.save_logged();
        true
    }

    pub fn session_count(&self) -> usize {
        self.data.sessions.len()
    }
}

fn generate_session_token() -> String {
    let hi = fastrand::u64(..);
    let lo = fastrand::u64(..);
    format!("{hi:016x}{lo:016x}")
}

struct ActiveToplevel {
    resource: XdgToplevelSessionV1,
    surface: WlSurface,
}

struct ActiveSession {
    resource: XdgSessionV1,
    client_id: ClientId,
    _reason: xdg_session_manager_v1::Reason,
    toplevels: HashMap<String, ActiveToplevel>,
}

/// Pending restoration info for a toplevel created via `xdg_session_v1.restore_toplevel`.
#[derive(Debug, Clone)]
pub struct PendingToplevelRestore {
    resource: XdgToplevelSessionV1,
    pub state: PersistedToplevelState,
    restored_emitted: bool,
}

/// Compositor state for `xdg-session-management-v1`.
pub struct XdgSessionManagementState {
    store: SessionStore,
    active_sessions: HashMap<String, ActiveSession>,
    surface_to_binding: HashMap<WlSurface, (String, String)>,
    pending_restores: HashMap<WlSurface, PendingToplevelRestore>,
}

impl XdgSessionManagementState {
    pub fn new(display: &DisplayHandle) -> Self {
        display
            .create_global::<State, XdgSessionManagerV1, _>(VERSION, XdgSessionManagerGlobalData);
        let path = if cfg!(test) {
            env::var_os("CONCHY_XDG_SESSIONS_FILE").map(PathBuf::from)
        } else {
            default_xdg_sessions_path()
        };
        Self {
            store: SessionStore::load_or_default(path),
            active_sessions: HashMap::new(),
            surface_to_binding: HashMap::new(),
            pending_restores: HashMap::new(),
        }
    }

    /// Emits `xdg_toplevel_session_v1.restored` right before the first `xdg_toplevel.configure`.
    pub fn emit_restored_for_toplevel(&mut self, surface: &WlSurface) {
        if let Some(pending) = self.pending_restores.get_mut(surface) {
            if !pending.restored_emitted {
                pending.resource.restored();
                pending.restored_emitted = true;
            }
        }
    }

    /// Takes pending restored placement metadata when a restored toplevel is mapped.
    pub fn take_pending_restore(&mut self, surface: &WlSurface) -> Option<PersistedToplevelState> {
        self.pending_restores.remove(surface).map(|p| p.state)
    }

    /// Snapshots all currently mapped session-tracked toplevels into the persistent store.
    pub fn sync_from_layout(&mut self, layout: &Layout<Mapped>) {
        let mut dirty = false;
        let bindings: Vec<(WlSurface, String, String)> = self
            .surface_to_binding
            .iter()
            .map(|(s, (sid, name))| (s.clone(), sid.clone(), name.clone()))
            .collect();

        for (surface, session_id, name) in bindings {
            if let Some(captured) = capture_toplevel_state(layout, &surface) {
                if let Some(session) = self.store.data.sessions.get_mut(&session_id) {
                    if session.toplevels.get(&name) != Some(&captured) {
                        session.toplevels.insert(name, captured);
                        session.updated_at_unix = now_unix_secs();
                        dirty = true;
                    }
                }
            }
        }

        if dirty {
            self.store.save_logged();
        }
    }

    /// Captures final state and releases active tracking when a toplevel is destroyed.
    pub fn on_toplevel_destroyed(&mut self, surface: &WlSurface, layout: &Layout<Mapped>) {
        self.pending_restores.remove(surface);
        let Some((session_id, name)) = self.surface_to_binding.remove(surface) else {
            return;
        };

        if let Some(captured) = capture_toplevel_state(layout, surface) {
            self.store
                .upsert_toplevel(&session_id, name.clone(), captured);
        }

        if let Some(active) = self.active_sessions.get_mut(&session_id) {
            if let Some(entry) = active.toplevels.remove(&name) {
                if let Some(data) = entry.resource.data::<XdgToplevelSessionData>() {
                    data.mark_inert();
                }
            }
        }
    }

    fn release_active_session(&mut self, session_id: &str, resource_id: &ObjectId) {
        let is_current = self
            .active_sessions
            .get(session_id)
            .is_some_and(|s| s.resource.id() == *resource_id);
        if !is_current {
            return;
        }
        if let Some(active) = self.active_sessions.remove(session_id) {
            for (_, entry) in active.toplevels {
                self.surface_to_binding.remove(&entry.surface);
                self.pending_restores.remove(&entry.surface);
                if let Some(data) = entry.resource.data::<XdgToplevelSessionData>() {
                    data.mark_inert();
                }
            }
        }
    }
}

fn capture_toplevel_state(
    layout: &Layout<Mapped>,
    surface: &WlSurface,
) -> Option<PersistedToplevelState> {
    for (mon, ws_idx, ws) in layout.workspaces() {
        let output_name = mon.map(|m| m.output().name().clone());
        let workspace_name = ws.name().cloned();

        for col in ws.scrolling().columns() {
            for tile in col.column_tiles() {
                if tile.window().toplevel().wl_surface() == surface {
                    let (width_fixed, width_proportion) = match col.column_width() {
                        ColumnWidth::Fixed(px) => (Some(px), None),
                        ColumnWidth::Proportion(p) => (None, Some(p)),
                    };
                    let sizing = tile.window().sizing_mode();
                    return Some(PersistedToplevelState {
                        output_name,
                        workspace_idx: Some(ws_idx + 1),
                        workspace_name,
                        width_fixed,
                        width_proportion,
                        is_full_width: col.is_full_width(),
                        is_floating: false,
                        floating_xy: None,
                        is_maximized: sizing.is_maximized(),
                        is_fullscreen: sizing.is_fullscreen(),
                    });
                }
            }
        }

        for (tile, pos) in ws.floating().tiles_with_offsets() {
            if tile.window().toplevel().wl_surface() == surface {
                let sz = tile.window_size();
                let sizing = tile.window().sizing_mode();
                return Some(PersistedToplevelState {
                    output_name,
                    workspace_idx: Some(ws_idx + 1),
                    workspace_name,
                    width_fixed: Some(sz.w),
                    width_proportion: None,
                    is_full_width: false,
                    is_floating: true,
                    floating_xy: Some((pos.x, pos.y)),
                    is_maximized: sizing.is_maximized(),
                    is_fullscreen: sizing.is_fullscreen(),
                });
            }
        }
    }
    None
}

fn find_toplevel_surface(state: &State, toplevel: &XdgToplevel) -> Option<(WlSurface, bool)> {
    for (wl_surface, unmapped) in &state.niri.unmapped_windows {
        if unmapped
            .window
            .toplevel()
            .is_some_and(|t| t.xdg_toplevel() == toplevel)
        {
            let already_mapped_or_committed = !unmapped.needs_initial_configure();
            return Some((wl_surface.clone(), already_mapped_or_committed));
        }
    }
    for (_, mapped) in state.niri.layout.windows() {
        if mapped.toplevel().xdg_toplevel() == toplevel {
            return Some((mapped.toplevel().wl_surface().clone(), true));
        }
    }
    None
}

pub struct XdgSessionManagerGlobalData;

pub struct XdgSessionManagerData;

struct XdgSessionDataInner {
    session_id: String,
    inert: bool,
}

pub struct XdgSessionData {
    inner: Mutex<XdgSessionDataInner>,
}

impl XdgSessionData {
    fn new(session_id: String) -> Self {
        Self {
            inner: Mutex::new(XdgSessionDataInner {
                session_id,
                inert: false,
            }),
        }
    }

    fn mark_inert(&self) {
        self.inner.lock().unwrap().inert = true;
    }

    fn session_id_if_active(&self) -> Option<String> {
        let guard = self.inner.lock().unwrap();
        if guard.inert {
            None
        } else {
            Some(guard.session_id.clone())
        }
    }

    fn session_id(&self) -> String {
        self.inner.lock().unwrap().session_id.clone()
    }
}

struct XdgToplevelSessionDataInner {
    session: XdgSessionV1,
    session_id: String,
    name: String,
    surface: Option<WlSurface>,
    inert: bool,
}

pub struct XdgToplevelSessionData {
    inner: Mutex<XdgToplevelSessionDataInner>,
}

impl XdgToplevelSessionData {
    fn new(
        session: XdgSessionV1,
        session_id: String,
        name: String,
        surface: Option<WlSurface>,
    ) -> Self {
        Self {
            inner: Mutex::new(XdgToplevelSessionDataInner {
                session,
                session_id,
                name,
                surface,
                inert: false,
            }),
        }
    }

    fn inert(session: XdgSessionV1, session_id: String, name: String) -> Self {
        Self {
            inner: Mutex::new(XdgToplevelSessionDataInner {
                session,
                session_id,
                name,
                surface: None,
                inert: true,
            }),
        }
    }

    fn mark_inert(&self) {
        self.inner.lock().unwrap().inert = true;
    }
}

impl GlobalDispatch2<XdgSessionManagerV1, State> for XdgSessionManagerGlobalData {
    fn bind(
        &self,
        _state: &mut State,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgSessionManagerV1>,
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, XdgSessionManagerData);
    }
}

impl Dispatch2<XdgSessionManagerV1, State> for XdgSessionManagerData {
    fn request(
        &self,
        state: &mut State,
        client: &Client,
        resource: &XdgSessionManagerV1,
        request: xdg_session_manager_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            xdg_session_manager_v1::Request::Destroy => {}
            xdg_session_manager_v1::Request::GetSession {
                id,
                reason,
                session_id,
            } => {
                let reason = match reason {
                    WEnum::Value(r) => r,
                    WEnum::Unknown(raw) => {
                        resource.post_error(
                            xdg_session_manager_v1::Error::InvalidReason,
                            format!("invalid session reason: {raw}"),
                        );
                        return;
                    }
                };

                if let Some(ref sid) = session_id {
                    if !is_valid_protocol_string(sid) {
                        resource.post_error(
                            xdg_session_manager_v1::Error::InvalidSessionId,
                            "invalid session identifier",
                        );
                        return;
                    }
                }

                let mgr = &mut state.niri.xdg_session_management_state;
                let client_id = client.id();

                if let Some(requested_id) = session_id.filter(|sid| mgr.store.has_session(sid)) {
                    if let Some(existing) = mgr.active_sessions.get(&requested_id) {
                        if existing.client_id == client_id {
                            resource.post_error(
                                xdg_session_manager_v1::Error::InUse,
                                "session is already in use by this client",
                            );
                            return;
                        }
                    }

                    // If another client was using this session, replace it.
                    if let Some(old_active) = mgr.active_sessions.remove(&requested_id) {
                        if let Some(old_data) = old_active.resource.data::<XdgSessionData>() {
                            old_data.mark_inert();
                        }
                        for (_, entry) in old_active.toplevels {
                            mgr.surface_to_binding.remove(&entry.surface);
                            mgr.pending_restores.remove(&entry.surface);
                            if let Some(data) = entry.resource.data::<XdgToplevelSessionData>() {
                                data.mark_inert();
                            }
                        }
                        old_active.resource.replaced();
                    }

                    let session_res = data_init.init(id, XdgSessionData::new(requested_id.clone()));
                    mgr.active_sessions.insert(
                        requested_id,
                        ActiveSession {
                            resource: session_res.clone(),
                            client_id,
                            _reason: reason,
                            toplevels: HashMap::new(),
                        },
                    );
                    session_res.restored();
                } else {
                    let new_id = mgr.store.create_session();
                    let session_res = data_init.init(id, XdgSessionData::new(new_id.clone()));
                    mgr.active_sessions.insert(
                        new_id.clone(),
                        ActiveSession {
                            resource: session_res.clone(),
                            client_id,
                            _reason: reason,
                            toplevels: HashMap::new(),
                        },
                    );
                    session_res.created(new_id);
                }
            }
        }
    }
}

impl Dispatch2<XdgSessionV1, State> for XdgSessionData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        resource: &XdgSessionV1,
        request: xdg_session_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            xdg_session_v1::Request::Destroy => {
                if let Some(session_id) = self.session_id_if_active() {
                    self.mark_inert();
                    state
                        .niri
                        .xdg_session_management_state
                        .sync_from_layout(&state.niri.layout);
                    state
                        .niri
                        .xdg_session_management_state
                        .release_active_session(&session_id, &resource.id());
                }
            }
            xdg_session_v1::Request::Remove => {
                if let Some(session_id) = self.session_id_if_active() {
                    self.mark_inert();
                    let mgr = &mut state.niri.xdg_session_management_state;
                    mgr.release_active_session(&session_id, &resource.id());
                    mgr.store.remove_session(&session_id);
                }
            }
            xdg_session_v1::Request::AddToplevel { id, toplevel, name } => {
                let Some(session_id) = self.session_id_if_active() else {
                    data_init.init(
                        id,
                        XdgToplevelSessionData::inert(resource.clone(), self.session_id(), name),
                    );
                    return;
                };

                if !is_valid_protocol_string(&name) {
                    resource
                        .post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }

                let Some((surface, _)) = find_toplevel_surface(state, &toplevel) else {
                    data_init.init(
                        id,
                        XdgToplevelSessionData::inert(resource.clone(), session_id, name),
                    );
                    return;
                };

                let mgr = &mut state.niri.xdg_session_management_state;
                if mgr.surface_to_binding.contains_key(&surface) {
                    resource.post_error(
                        xdg_session_v1::Error::AlreadyAdded,
                        "toplevel is already added to a session",
                    );
                    return;
                }

                let name_already_known = mgr.store.has_toplevel(&session_id, &name)
                    || mgr
                        .active_sessions
                        .get(&session_id)
                        .is_some_and(|s| s.toplevels.contains_key(&name));
                if name_already_known {
                    resource.post_error(
                        xdg_session_v1::Error::NameInUse,
                        "toplevel name is already in use in this session",
                    );
                    return;
                }

                let initial_state =
                    capture_toplevel_state(&state.niri.layout, &surface).unwrap_or_default();
                let toplevel_session = data_init.init(
                    id,
                    XdgToplevelSessionData::new(
                        resource.clone(),
                        session_id.clone(),
                        name.clone(),
                        Some(surface.clone()),
                    ),
                );

                mgr.store
                    .upsert_toplevel(&session_id, name.clone(), initial_state);
                mgr.surface_to_binding
                    .insert(surface.clone(), (session_id.clone(), name.clone()));
                if let Some(active) = mgr.active_sessions.get_mut(&session_id) {
                    active.toplevels.insert(
                        name,
                        ActiveToplevel {
                            resource: toplevel_session,
                            surface,
                        },
                    );
                }
            }
            xdg_session_v1::Request::RestoreToplevel { id, toplevel, name } => {
                let Some(session_id) = self.session_id_if_active() else {
                    data_init.init(
                        id,
                        XdgToplevelSessionData::inert(resource.clone(), self.session_id(), name),
                    );
                    return;
                };

                if !is_valid_protocol_string(&name) {
                    resource
                        .post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }

                let Some((surface, already_mapped)) = find_toplevel_surface(state, &toplevel)
                else {
                    data_init.init(
                        id,
                        XdgToplevelSessionData::inert(resource.clone(), session_id, name),
                    );
                    return;
                };

                if already_mapped {
                    resource.post_error(
                        xdg_session_v1::Error::AlreadyMapped,
                        "restore_toplevel must be called prior to initial commit",
                    );
                    return;
                }

                let mgr = &mut state.niri.xdg_session_management_state;
                if mgr.surface_to_binding.contains_key(&surface) {
                    resource.post_error(
                        xdg_session_v1::Error::AlreadyAdded,
                        "toplevel is already added to a session",
                    );
                    return;
                }

                if mgr
                    .active_sessions
                    .get(&session_id)
                    .is_some_and(|s| s.toplevels.contains_key(&name))
                {
                    resource.post_error(
                        xdg_session_v1::Error::NameInUse,
                        "toplevel name is already granted to another toplevel",
                    );
                    return;
                }

                let saved_state = mgr.store.get_toplevel(&session_id, &name).cloned();
                let toplevel_session = data_init.init(
                    id,
                    XdgToplevelSessionData::new(
                        resource.clone(),
                        session_id.clone(),
                        name.clone(),
                        Some(surface.clone()),
                    ),
                );

                if let Some(saved) = saved_state {
                    mgr.pending_restores.insert(
                        surface.clone(),
                        PendingToplevelRestore {
                            resource: toplevel_session.clone(),
                            state: saved,
                            restored_emitted: false,
                        },
                    );
                } else {
                    // Per spec: unknown name behaves like add_toplevel with no restored event.
                    mgr.store.upsert_toplevel(
                        &session_id,
                        name.clone(),
                        PersistedToplevelState::default(),
                    );
                }

                mgr.surface_to_binding
                    .insert(surface.clone(), (session_id.clone(), name.clone()));
                if let Some(active) = mgr.active_sessions.get_mut(&session_id) {
                    active.toplevels.insert(
                        name,
                        ActiveToplevel {
                            resource: toplevel_session,
                            surface,
                        },
                    );
                }
            }
            xdg_session_v1::Request::RemoveToplevel { name } => {
                let Some(session_id) = self.session_id_if_active() else {
                    return;
                };
                if !is_valid_protocol_string(&name) {
                    resource
                        .post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }

                let mgr = &mut state.niri.xdg_session_management_state;
                if let Some(active) = mgr.active_sessions.get_mut(&session_id) {
                    if let Some(entry) = active.toplevels.remove(&name) {
                        mgr.surface_to_binding.remove(&entry.surface);
                        mgr.pending_restores.remove(&entry.surface);
                        if let Some(data) = entry.resource.data::<XdgToplevelSessionData>() {
                            data.mark_inert();
                        }
                    }
                }
                mgr.store.remove_toplevel(&session_id, &name);
            }
        }
    }

    fn destroyed(&self, state: &mut State, _client: ClientId, resource: &XdgSessionV1) {
        if let Some(session_id) = self.session_id_if_active() {
            self.mark_inert();
            state
                .niri
                .xdg_session_management_state
                .sync_from_layout(&state.niri.layout);
            state
                .niri
                .xdg_session_management_state
                .release_active_session(&session_id, &resource.id());
        }
    }
}

impl Dispatch2<XdgToplevelSessionV1, State> for XdgToplevelSessionData {
    fn request(
        &self,
        state: &mut State,
        _client: &Client,
        _resource: &XdgToplevelSessionV1,
        request: xdg_toplevel_session_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        match request {
            xdg_toplevel_session_v1::Request::Destroy => {}
            xdg_toplevel_session_v1::Request::Rename { name: new_name } => {
                let mut guard = self.inner.lock().unwrap();
                if guard.inert {
                    return;
                }
                if !is_valid_protocol_string(&new_name) {
                    guard
                        .session
                        .post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }
                if guard.name == new_name {
                    return;
                }

                let mgr = &mut state.niri.xdg_session_management_state;
                let conflict = mgr.store.has_toplevel(&guard.session_id, &new_name)
                    || mgr
                        .active_sessions
                        .get(&guard.session_id)
                        .is_some_and(|s| s.toplevels.contains_key(&new_name));
                if conflict {
                    guard.session.post_error(
                        xdg_session_v1::Error::NameInUse,
                        "toplevel name is already in use in this session",
                    );
                    return;
                }

                let old_name = std::mem::replace(&mut guard.name, new_name.clone());
                mgr.store
                    .rename_toplevel(&guard.session_id, &old_name, new_name.clone());
                if let Some(surface) = &guard.surface {
                    mgr.surface_to_binding.insert(
                        surface.clone(),
                        (guard.session_id.clone(), new_name.clone()),
                    );
                }
                if let Some(active) = mgr.active_sessions.get_mut(&guard.session_id) {
                    if let Some(entry) = active.toplevels.remove(&old_name) {
                        active.toplevels.insert(new_name, entry);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store_path(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "conchy-xdg-session-test-{tag}-{}-{}",
            std::process::id(),
            fastrand::u64(..)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("xdg-sessions.json")
    }

    #[test]
    fn session_token_creation_is_unique_and_persisted() {
        let path = temp_store_path("create");
        let mut store = SessionStore::load_or_default(Some(path.clone()));

        let token_a = store.create_session();
        let token_b = store.create_session();

        assert_eq!(token_a.len(), 32);
        assert_eq!(token_b.len(), 32);
        assert_ne!(token_a, token_b);
        assert!(store.has_session(&token_a));
        assert!(store.has_session(&token_b));
        assert!(path.exists());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn session_persistence_and_restore_roundtrip() {
        let path = temp_store_path("persist");
        let mut store = SessionStore::load_or_default(Some(path.clone()));
        let token = store.create_session();

        let placement = PersistedToplevelState {
            output_name: Some("DP-1".into()),
            workspace_idx: Some(2),
            workspace_name: Some("work".into()),
            width_fixed: None,
            width_proportion: Some(0.5),
            is_full_width: false,
            is_floating: false,
            floating_xy: None,
            is_maximized: false,
            is_fullscreen: false,
        };
        assert!(store.upsert_toplevel(&token, "main-window".into(), placement.clone()));

        // Reload into a brand-new store simulating a compositor restart.
        let reloaded = SessionStore::load_or_default(Some(path.clone()));
        assert!(reloaded.has_session(&token));
        assert_eq!(
            reloaded.get_toplevel(&token, "main-window"),
            Some(&placement)
        );
        assert_eq!(
            reloaded
                .get_toplevel(&token, "main-window")
                .unwrap()
                .preset_width(),
            Some(PresetSize::Proportion(0.5))
        );
        assert_eq!(reloaded.get_toplevel(&token, "unknown"), None);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn session_rename_and_removal_persist_cleanly() {
        let path = temp_store_path("remove");
        let mut store = SessionStore::load_or_default(Some(path.clone()));
        let token = store.create_session();

        let state = PersistedToplevelState {
            output_name: Some("eDP-1".into()),
            workspace_idx: Some(1),
            is_floating: true,
            floating_xy: Some((120.0, 80.0)),
            width_fixed: Some(800.0),
            ..Default::default()
        };
        assert!(store.upsert_toplevel(&token, "editor".into(), state.clone()));
        assert!(store.rename_toplevel(&token, "editor", "editor-primary".into()));
        assert!(!store.has_toplevel(&token, "editor"));
        assert_eq!(store.get_toplevel(&token, "editor-primary"), Some(&state));

        // Remove individual toplevel.
        assert!(store.remove_toplevel(&token, "editor-primary"));
        assert!(!store.has_toplevel(&token, "editor-primary"));
        assert!(store.has_session(&token));

        // Remove entire session and confirm persistence.
        assert!(store.remove_session(&token));
        assert!(!store.has_session(&token));
        assert_eq!(store.session_count(), 0);

        let reloaded = SessionStore::load_or_default(Some(path.clone()));
        assert!(!reloaded.has_session(&token));
        assert_eq!(reloaded.session_count(), 0);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
