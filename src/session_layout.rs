//! Session layout capture, periodic/shutdown persistence, and reserved-slot restoration.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use conchy_ipc::ColumnDisplay;
use conchy_wm_config::PresetSize;
use serde::{Deserialize, Serialize};
use smithay::desktop::Window;

use crate::layout::scrolling::ColumnWidth;
use crate::layout::workspace::WorkspaceId;
use crate::layout::Layout;
use crate::utils::with_toplevel_role;
use crate::window::Mapped;

pub const DEFAULT_SLOT_TIMEOUT_SECS: u64 = 20;
pub const AUTO_SAVE_INTERVAL_SECS: u64 = 30;
const RESTORE_TEMP_WS_PREFIX: &str = "__conchy-restore-ws-";

pub fn default_excluded_app_ids() -> Vec<String> {
    vec![
        "conchy-shell".into(),
        "conchy-lock".into(),
        "conchy-greet".into(),
        "xdg-desktop-portal-conchy".into(),
        "conchy-shot".into(),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestorePolicyMode {
    Off,
    #[default]
    Ask,
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePolicy {
    pub mode: RestorePolicyMode,
    pub slot_timeout_secs: u64,
    pub exclude: Vec<String>,
}

impl Default for RestorePolicy {
    fn default() -> Self {
        Self {
            mode: RestorePolicyMode::Ask,
            slot_timeout_secs: DEFAULT_SLOT_TIMEOUT_SECS,
            exclude: default_excluded_app_ids(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLayoutSnapshot {
    pub version: u32,
    pub saved_at_unix: u64,
    pub monitors: Vec<SavedMonitor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedMonitor {
    pub output_name: Option<String>,
    pub active_workspace_idx: usize,
    pub workspaces: Vec<SavedWorkspace>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub idx: usize,
    pub name: Option<String>,
    pub columns: Vec<SavedColumn>,
    pub floating: Vec<SavedFloatingWindow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedColumn {
    pub width_fixed: Option<f64>,
    pub width_proportion: Option<f64>,
    pub is_full_width: bool,
    pub display_mode: String,
    pub windows: Vec<SavedWindow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub launch_command: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedFloatingWindow {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub launch_command: Vec<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone)]
pub struct ReservedWindowSlot {
    pub output_name: Option<String>,
    pub workspace_idx: usize,
    pub workspace_name: Option<String>,
    pub column_idx: usize,
    pub tile_idx: usize,
    pub width_fixed: Option<f64>,
    pub width_proportion: Option<f64>,
    pub is_full_width: bool,
    pub floating_xy: Option<(f64, f64)>,
    pub app_id: Option<String>,
    pub title: Option<String>,
}

impl ReservedWindowSlot {
    pub fn preset_width(&self) -> Option<PresetSize> {
        if let Some(p) = self.width_proportion {
            Some(PresetSize::Proportion(p))
        } else {
            self.width_fixed
                .map(|w| PresetSize::Fixed(w.round().clamp(64.0, 8192.0) as i32))
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlacedRestoredWindow {
    pub window: Window,
    pub workspace_id: WorkspaceId,
    pub column_idx: usize,
    pub tile_idx: usize,
}

#[derive(Debug, Default)]
pub struct SessionRestoreQueue {
    pending: Vec<ReservedWindowSlot>,
    placed: HashMap<Window, PlacedRestoredWindow>,
    deadline: Option<Instant>,
    pub last_saved_body: Option<String>,
}

impl SessionRestoreQueue {
    pub fn arm(&mut self, snapshot: &SavedLayoutSnapshot, timeout: Duration, exclude: &[String]) {
        self.pending.clear();
        self.placed.clear();

        for mon in &snapshot.monitors {
            for ws in &mon.workspaces {
                for (col_idx, col) in ws.columns.iter().enumerate() {
                    for (tile_idx, win) in col.windows.iter().enumerate() {
                        if is_excluded(win.app_id.as_deref(), exclude) {
                            continue;
                        }
                        self.pending.push(ReservedWindowSlot {
                            output_name: mon.output_name.clone(),
                            workspace_idx: ws.idx,
                            workspace_name: ws.name.clone(),
                            column_idx: col_idx,
                            tile_idx,
                            width_fixed: col.width_fixed,
                            width_proportion: col.width_proportion,
                            is_full_width: col.is_full_width,
                            floating_xy: None,
                            app_id: win.app_id.clone(),
                            title: win.title.clone(),
                        });
                    }
                }
                for (f_idx, fl) in ws.floating.iter().enumerate() {
                    if is_excluded(fl.app_id.as_deref(), exclude) {
                        continue;
                    }
                    self.pending.push(ReservedWindowSlot {
                        output_name: mon.output_name.clone(),
                        workspace_idx: ws.idx,
                        workspace_name: ws.name.clone(),
                        column_idx: usize::MAX,
                        tile_idx: f_idx,
                        width_fixed: Some(fl.width),
                        width_proportion: None,
                        is_full_width: false,
                        floating_xy: Some((fl.x, fl.y)),
                        app_id: fl.app_id.clone(),
                        title: fl.title.clone(),
                    });
                }
            }
        }

        if !self.pending.is_empty() {
            self.deadline = Some(Instant::now() + timeout);
        } else {
            self.deadline = None;
        }
    }

    pub fn is_active(&self) -> bool {
        self.deadline
            .is_some_and(|d| Instant::now() < d && !self.pending.is_empty())
    }

    pub fn claim_slot(
        &mut self,
        app_id: Option<&str>,
        title: Option<&str>,
    ) -> Option<ReservedWindowSlot> {
        let deadline = self.deadline?;
        if Instant::now() >= deadline {
            self.pending.clear();
            self.deadline = None;
            return None;
        }
        let target_app = app_id?.trim();
        if target_app.is_empty() {
            return None;
        }

        // First prefer exact case-insensitive app_id + matching title (disambiguates multiple terminals).
        let idx = if let Some(t) = title.filter(|s| !s.is_empty()) {
            self.pending
                .iter()
                .position(|s| {
                    s.app_id
                        .as_deref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(target_app))
                        && s.title.as_deref() == Some(t)
                })
                .or_else(|| {
                    self.pending.iter().position(|s| {
                        s.app_id
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(target_app))
                    })
                })
        } else {
            self.pending.iter().position(|s| {
                s.app_id
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(target_app))
            })
        }?;

        Some(self.pending.remove(idx))
    }

    pub fn sibling_in_same_column(&self, ws_id: WorkspaceId, column_idx: usize) -> Option<Window> {
        self.placed
            .values()
            .find(|p| p.workspace_id == ws_id && p.column_idx == column_idx)
            .map(|p| p.window.clone())
    }

    pub fn record_placed(
        &mut self,
        window: Window,
        workspace_id: WorkspaceId,
        column_idx: usize,
        tile_idx: usize,
    ) {
        self.placed.insert(
            window.clone(),
            PlacedRestoredWindow {
                window,
                workspace_id,
                column_idx,
                tile_idx,
            },
        );
    }

    pub fn column_key_for(&self, win: &Window) -> Option<usize> {
        self.placed.get(win).map(|p| p.column_idx)
    }

    pub fn finish_if_empty(&mut self) -> bool {
        if self.pending.is_empty() {
            self.deadline = None;
            return true;
        }
        false
    }

    pub fn expire(&mut self) {
        self.pending.clear();
        self.placed.clear();
        self.deadline = None;
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }
}

pub fn default_layout_path() -> Option<PathBuf> {
    if let Some(ovr) = env::var_os("CONCHY_SESSION_LAYOUT_FILE") {
        return Some(PathBuf::from(ovr));
    }
    let state_dir = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state_dir.join("conchy/session-layout.json"))
}

pub fn load_restore_policy() -> RestorePolicy {
    let cfg_path = env::var_os("CONCHY_SESSION_CONFIG")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .map(|d| d.join("conchy/session.kdl"))
        });
    let Some(path) = cfg_path else {
        return RestorePolicy::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return RestorePolicy::default();
    };
    parse_restore_policy_from_kdl(&raw)
}

pub fn parse_restore_policy_from_kdl(raw: &str) -> RestorePolicy {
    let mut policy = RestorePolicy::default();
    let mut in_block = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if !in_block {
            if trimmed.starts_with("session-restore") && trimmed.contains('{') {
                in_block = true;
            }
            continue;
        }
        if trimmed.starts_with('}') {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("mode") {
            if let Some(val) = first_quoted_string(rest) {
                policy.mode = match val.as_str() {
                    "off" => RestorePolicyMode::Off,
                    "always" => RestorePolicyMode::Always,
                    _ => RestorePolicyMode::Ask,
                };
            }
        } else if let Some(rest) = trimmed.strip_prefix("slot-timeout") {
            if let Some(tok) = rest.split_whitespace().next() {
                if let Ok(secs) = tok.parse::<u64>() {
                    policy.slot_timeout_secs = secs.max(1);
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("exclude") {
            let items = all_quoted_strings(rest);
            if !items.is_empty() {
                policy.exclude = items;
            }
        }
    }
    policy
}

fn first_quoted_string(s: &str) -> Option<String> {
    all_quoted_strings(s).into_iter().next()
}

fn all_quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut buf = String::new();
            while let Some(inner) = chars.next() {
                if inner == '\\' {
                    if let Some(esc) = chars.next() {
                        buf.push(esc);
                    }
                } else if inner == '"' {
                    break;
                } else {
                    buf.push(inner);
                }
            }
            out.push(buf);
        }
    }
    out
}

pub fn is_excluded(app_id: Option<&str>, exclude: &[String]) -> bool {
    let Some(id) = app_id else {
        return false;
    };
    let lower = id.to_ascii_lowercase();
    exclude.iter().any(|e| {
        let e_low = e.to_ascii_lowercase();
        lower == e_low || lower.ends_with(&format!(".{e_low}"))
    })
}

pub fn capture_snapshot(layout: &Layout<Mapped>, exclude: &[String]) -> SavedLayoutSnapshot {
    let mut monitors: Vec<SavedMonitor> = Vec::new();

    for (mon, ws_idx, ws) in layout.workspaces() {
        let ws_name = ws
            .name()
            .filter(|n| !n.starts_with(RESTORE_TEMP_WS_PREFIX))
            .cloned();

        let mut columns = Vec::new();
        for col in ws.scrolling().columns() {
            let mut windows = Vec::new();
            for tile in col.column_tiles() {
                let mapped = tile.window();
                let (app_id, title) =
                    with_toplevel_role(mapped.toplevel(), |r| (r.app_id.clone(), r.title.clone()));
                if is_excluded(app_id.as_deref(), exclude) {
                    continue;
                }
                let pid = mapped.credentials().map(|c| c.pid);
                let launch_command = resolve_launch_command(app_id.as_deref(), pid);
                windows.push(SavedWindow {
                    app_id,
                    title,
                    launch_command,
                });
            }
            if windows.is_empty() {
                continue;
            }
            let (width_fixed, width_proportion) = match col.column_width() {
                ColumnWidth::Fixed(px) => (Some(px), None),
                ColumnWidth::Proportion(p) => (None, Some(p)),
            };
            columns.push(SavedColumn {
                width_fixed,
                width_proportion,
                is_full_width: col.is_full_width(),
                display_mode: match col.display_mode() {
                    ColumnDisplay::Normal => "Normal".into(),
                    ColumnDisplay::Tabbed => "Tabbed".into(),
                },
                windows,
            });
        }

        let mut floating = Vec::new();
        for (tile, pos) in ws.floating().tiles_with_offsets() {
            let mapped = tile.window();
            let (app_id, title) =
                with_toplevel_role(mapped.toplevel(), |r| (r.app_id.clone(), r.title.clone()));
            if is_excluded(app_id.as_deref(), exclude) {
                continue;
            }
            let pid = mapped.credentials().map(|c| c.pid);
            let launch_command = resolve_launch_command(app_id.as_deref(), pid);
            let sz = tile.window_size();
            floating.push(SavedFloatingWindow {
                app_id,
                title,
                launch_command,
                x: pos.x,
                y: pos.y,
                width: sz.w,
                height: sz.h,
            });
        }

        if columns.is_empty() && floating.is_empty() && ws_name.is_none() {
            continue;
        }

        let out_name = mon.map(|m| m.output().name().clone());
        let saved_ws = SavedWorkspace {
            idx: ws_idx + 1,
            name: ws_name,
            columns,
            floating,
        };

        if let Some(existing_mon) = monitors.iter_mut().find(|m| m.output_name == out_name) {
            existing_mon.workspaces.push(saved_ws);
        } else {
            monitors.push(SavedMonitor {
                output_name: out_name,
                active_workspace_idx: mon.map_or(0, |m| m.active_workspace_idx()) + 1,
                workspaces: vec![saved_ws],
            });
        }
    }

    let saved_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    SavedLayoutSnapshot {
        version: 1,
        saved_at_unix,
        monitors,
    }
}

pub fn save_snapshot_if_changed(
    path: &Path,
    snap: &SavedLayoutSnapshot,
    queue: &mut SessionRestoreQueue,
) -> std::io::Result<bool> {
    // Compare layout structure without timestamp to avoid spurious rewrites every 30s.
    let mut stable = snap.clone();
    stable.saved_at_unix = 0;
    let comparable = serde_json::to_string(&stable).unwrap_or_default();
    if queue.last_saved_body.as_deref() == Some(comparable.as_str()) {
        return Ok(false);
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(snap).unwrap_or_default();
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, path)?;
    queue.last_saved_body = Some(comparable);
    Ok(true)
}

pub fn load_snapshot_file(path: &Path) -> std::io::Result<SavedLayoutSnapshot> {
    let raw = fs::read_to_string(path)?;
    serde_json::from_str(&raw).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn collect_launch_commands(snap: &SavedLayoutSnapshot, exclude: &[String]) -> Vec<Vec<String>> {
    let mut cmds = Vec::new();
    for mon in &snap.monitors {
        for ws in &mon.workspaces {
            for col in &ws.columns {
                for w in &col.windows {
                    if !w.launch_command.is_empty() && !is_excluded(w.app_id.as_deref(), exclude) {
                        cmds.push(w.launch_command.clone());
                    }
                }
            }
            for f in &ws.floating {
                if !f.launch_command.is_empty() && !is_excluded(f.app_id.as_deref(), exclude) {
                    cmds.push(f.launch_command.clone());
                }
            }
        }
    }
    cmds
}

/// Resolves a launch command from `.desktop` (`app_id`) or falls back to `/proc/<pid>/cmdline`.
pub fn resolve_launch_command(app_id: Option<&str>, pid: Option<i32>) -> Vec<String> {
    if let Some(id) = app_id.filter(|s| !s.is_empty()) {
        if let Some(cmd) = lookup_desktop_exec(id) {
            return cmd;
        }
    }
    if let Some(pid) = pid {
        if pid > 0 {
            if let Some(cmd) = read_proc_cmdline(pid) {
                return cmd;
            }
        }
    }
    app_id
        .filter(|s| !s.is_empty())
        .map(|id| vec![id.to_string()])
        .unwrap_or_default()
}

pub fn read_proc_cmdline(pid: i32) -> Option<Vec<String>> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}

fn desktop_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for d in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(d).join("applications"));
    }
    dirs
}

pub fn lookup_desktop_exec(app_id: &str) -> Option<Vec<String>> {
    lookup_desktop_exec_in(&desktop_app_dirs(), app_id)
}

pub fn lookup_desktop_exec_in(dirs: &[PathBuf], app_id: &str) -> Option<Vec<String>> {
    let target_filename = format!("{app_id}.desktop");
    for dir in dirs {
        let direct = dir.join(&target_filename);
        if direct.is_file() {
            if let Some(cmd) = parse_desktop_exec_file(&direct) {
                return Some(cmd);
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("desktop") {
                    continue;
                }
                let file_stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                if file_stem.eq_ignore_ascii_case(app_id) {
                    if let Some(cmd) = parse_desktop_exec_file(&path) {
                        return Some(cmd);
                    }
                }
                if let Ok(content) = fs::read_to_string(&path) {
                    if content.lines().any(|l| {
                        l.strip_prefix("StartupWMClass=")
                            .is_some_and(|w| w.trim().eq_ignore_ascii_case(app_id))
                    }) {
                        if let Some(cmd) = parse_desktop_exec_from_str(&content) {
                            return Some(cmd);
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_desktop_exec_file(path: &Path) -> Option<Vec<String>> {
    let raw = fs::read_to_string(path).ok()?;
    parse_desktop_exec_from_str(&raw)
}

fn parse_desktop_exec_from_str(content: &str) -> Option<Vec<String>> {
    let mut in_desktop_entry = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_desktop_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if in_desktop_entry {
            if let Some(exec_val) = trimmed.strip_prefix("Exec=") {
                let tokens = split_desktop_exec(exec_val.trim());
                if !tokens.is_empty() {
                    return Some(tokens);
                }
            }
        }
    }
    None
}

fn split_desktop_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if !in_single => {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        args.push(cur);
    }
    args.into_iter()
        .filter(|a| {
            !matches!(
                a.as_str(),
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
            )
        })
        .collect()
}

impl crate::niri::Niri {
    pub fn save_session_layout(&mut self) {
        self.xdg_session_management_state
            .sync_from_layout(&self.layout);
        let policy = load_restore_policy();
        if policy.mode == RestorePolicyMode::Off {
            return;
        }
        let Some(path) = default_layout_path() else {
            return;
        };
        let snap = capture_snapshot(&self.layout, &policy.exclude);
        if let Err(err) = save_snapshot_if_changed(&path, &snap, &mut self.session_restore) {
            warn!(
                "failed to save session layout to {}: {err:?}",
                path.display()
            );
        }
    }

    pub fn restore_session_layout(&mut self, launch: bool) {
        let policy = load_restore_policy();
        if policy.mode == RestorePolicyMode::Off {
            return;
        }
        let Some(path) = default_layout_path() else {
            return;
        };
        let Ok(snap) = load_snapshot_file(&path) else {
            return;
        };
        let timeout_secs = policy.slot_timeout_secs.max(1);
        self.session_restore
            .arm(&snap, Duration::from_secs(timeout_secs), &policy.exclude);
        if self.session_restore.pending_count() == 0 {
            return;
        }
        if launch {
            for cmd in collect_launch_commands(&snap, &policy.exclude) {
                crate::utils::spawning::spawn(cmd, None);
            }
        }
        if let Err(err) = self.event_loop.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_secs(
                timeout_secs,
            )),
            |_, _, state| {
                if !state.niri.session_restore.is_active() {
                    state.niri.session_restore.expire();
                    state.niri.layout.finalize_restore_workspaces();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        ) {
            warn!("failed to schedule session restore cleanup timer: {err:?}");
        }
    }
}
