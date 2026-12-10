use repose_core::*;
use rext_core::{
    BufferId, BufferSnapshot, Cmd, DiagnosticsStore, DiffStore, IgnoreStack, LspManager,
    ResolvedTask, SyntaxRegistry, TaskContext, TaskInventory, Workspace, WorktreeWatcher,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::keymap;

pub type SessionRef = Rc<Session>;

pub struct Session {
    pub ws: RefCell<Workspace>,
    pub rev: Mutable<u64>,
    /// Data-driven keybindings (Zed keymap): defaults plus the user
    /// `keymap.json`, reloaded on change.
    pub keymap: RefCell<keymap::Keymap>,
    pub keymap_path: PathBuf,
    pub keymap_mtime: RefCell<Option<std::time::SystemTime>>,
    pub keymap_errors: RefCell<Vec<String>>,
    /// Most recent keymap load error, surfaced in the status bar (Zed
    /// keymap notification on partial load).
    pub keymap_notice: Mutable<String>,
    pub palette_open: Mutable<bool>,
    pub palette_query: Mutable<String>,
    pub palette_sel: Mutable<usize>,
    pub palette_search_mode: Mutable<bool>,
    /// Diff-tab caret for the unified diff view (Zed excerpt caret):
    /// (file path, work-buffer row, column). Keystrokes route into the
    /// real file buffer at the mapped row.
    pub diff_caret_state: RefCell<Option<(std::path::PathBuf, usize, usize)>>,
    /// Git History tab open (Zed GitPanelTab::History) + cached log.
    pub git_history_open: Mutable<bool>,
    pub git_history: RefCell<Vec<rext_core::git::CommitEntry>>,
    /// Commit chevron menu open (Zed render_git_commit_menu).
    pub git_commit_menu_open: Mutable<bool>,
    /// Remote chevron dropup open (Zed render_git_action_menu).
    pub git_remote_menu_open: Mutable<bool>,
    /// Diff view style (Zed editor.diff_view_style): true = split default.
    pub diff_split: Mutable<bool>,
    /// Split divider ratio (Zed SplitEditorState left_ratio, 0.1–0.9).
    pub diff_split_ratio: Mutable<f32>,
    /// Measured diff viewport rows (Zed Fit autoscroll reads this).
    pub diff_vis_rows: Mutable<usize>,
    /// Last measured diff-canvas width (for split divider hit-testing).
    pub diff_pane_w: Mutable<f32>,
    /// Lathe Git-panel toggle target: node 2 switches to PANEL_GIT when
    /// true, back to PANEL_FILES when false. Consumed by the shell.
    pub git_focus_requested: Mutable<Option<bool>>,
    /// Mirror of the last requested left-dock side (shell can't report
    /// the active tab back). Drives the Ctrl+Shift+G toggle direction.
    pub git_panel_shown: Mutable<bool>,
    pub tree: RefCell<Vec<TreeEntry>>,
    recent: RefCell<Vec<String>>,
    search_history: RefCell<Vec<String>>,
    search_history_idx: RefCell<Option<usize>>,
    pub diagnostics: RefCell<DiagnosticsStore>,
    pub tasks: RefCell<TaskInventory>,
    pub pending_spawns: RefCell<Vec<ResolvedTask>>,
    pub diffs: RefCell<DiffStore>,
    pub find_open: Mutable<bool>,
    pub find_query: Mutable<String>,
    pub find_match_idx: Mutable<usize>,
    pub find_case: Mutable<bool>,
    pub find_word: Mutable<bool>,
    pub find_regex: Mutable<bool>,
    /// Zed BufferSearchBar replace row open (ctrl-h): find-bar
    /// replacement field + ReplaceNext/ReplaceAll.
    pub find_replace_open: Mutable<bool>,
    /// Find-bar replacement text (Zed replacement editor; separate from
    /// the project search tab's field).
    pub find_replace: Mutable<String>,
    pub search_query: Mutable<String>,
    pub search_case: Mutable<bool>,
    pub search_word: Mutable<bool>,
    pub search_regex: Mutable<bool>,
    pub search_replace: Mutable<String>,
    pub search_include: Mutable<String>,
    pub search_exclude: Mutable<String>,
    pub search_filters_open: Mutable<bool>,
    pub search_replace_open: Mutable<bool>,
    pub soft_wrap: Mutable<bool>,
    pub syntax: SyntaxRegistry,
    pub lsp: RefCell<LspManager>,
    pub lsp_enabled: Mutable<bool>,
    pub git_entries: RefCell<Vec<rext_core::git::GitEntry>>,
    pub git_stash: RefCell<Vec<rext_core::git::StashEntry>>,
    pub git_head: RefCell<rext_core::git::HeadInfo>,
    pub git_commit_msg: Mutable<String>,
    pub git_amend: Mutable<bool>,
    pub git_signoff: Mutable<bool>,
    pub git_skip_hooks: Mutable<bool>,
    pub git_selected: Mutable<Option<usize>>,
    pub git_expanded: RefCell<std::collections::HashSet<std::path::PathBuf>>,
    pub git_collapsed: RefCell<std::collections::HashSet<GitSection>>,
    pub git_group: Mutable<GitGroup>,
    pub git_sort: Mutable<GitSort>,
    pub git_tree_view: Mutable<bool>,
    pub git_remote_busy: Mutable<bool>,
    pub git_stash_msg: Mutable<String>,
    pub git_filter: Mutable<String>,
    watcher: RefCell<Option<WorktreeWatcher>>,
    ignore: RefCell<IgnoreStack>,
    syntax_cache:
        RefCell<HashMap<BufferId, (u64, Vec<(std::ops::Range<usize>, rext_core::Scope)>)>>,
    bracket_cache: RefCell<
        HashMap<
            BufferId,
            (
                u64,
                Vec<(std::ops::Range<usize>, std::ops::Range<usize>, usize)>,
            ),
        >,
    >,
}

#[derive(Clone, Debug)]
pub struct TreeEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GitSection {
    Conflict,
    Staged,
    Unstaged,
    Tracked,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitGroup {
    Staging,
    Status,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSort {
    Path,
    Name,
}

impl Session {
    pub fn bump(&self) {
        self.rev.update(|r| *r = r.wrapping_add(1));
    }

    /// Zed keymap file watcher: reload the user keymap when the file
    /// changed since the last lookup. Runs on each keypress, so the check
    /// is a single mtime stat.
    pub fn maybe_reload_keymap(&self) {
        let current = keymap::keymap_mtime(&self.keymap_path);
        if current == *self.keymap_mtime.borrow() {
            return;
        }
        *self.keymap_mtime.borrow_mut() = current;
        let (sections, mut errors) = keymap::load_user_file(&self.keymap_path);
        let mut apply_errors = self.keymap.borrow_mut().set_user_bindings(sections);
        errors.append(&mut apply_errors);
        *self.keymap_errors.borrow_mut() = errors.clone();
        self.keymap_notice.set(keymap_load_notice(&errors));
        self.bump();
    }

    /// Zed `zed_actions::OpenKeymapFile`: write the starter template when
    /// missing, then reveal the user keymap in the editor.
    pub fn open_keymap_file(&self) {
        if !self.keymap_path.exists() {
            if let Some(parent) = self.keymap_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = std::fs::write(&self.keymap_path, keymap::initial_keymap_text()) {
                self.ws.borrow_mut().status = format!("keymap: {err}");
                self.bump();
                return;
            }
        }
        self.open_file(&self.keymap_path);
    }

    /// Palette hint for an action's current binding (follows user
    /// overrides). Empty when unbound.
    pub fn binding_hint(&self, action: &str) -> String {
        self.keymap.borrow().hint_for(action).unwrap_or_default()
    }

    pub fn record_command(&self, label: &str) {
        let mut recent = self.recent.borrow_mut();
        recent.retain(|r| r != label);
        recent.insert(0, label.to_string());
        recent.truncate(8);
    }

    pub fn recent_commands(&self) -> Vec<String> {
        self.recent.borrow().clone()
    }

    pub fn push_search_history(&self, q: &str) {
        if q.is_empty() {
            return;
        }
        let mut h = self.search_history.borrow_mut();
        h.retain(|x| x != q);
        h.insert(0, q.to_string());
        h.truncate(64);
        *self.search_history_idx.borrow_mut() = None;
    }

    /// Lathe NextHistoryQuery / PreviousHistoryQuery.
    pub fn search_history_step(&self, newer: bool) {
        let len = self.search_history.borrow().len();
        if len == 0 {
            return;
        }
        let next = match *self.search_history_idx.borrow() {
            None => {
                if newer {
                    None
                } else {
                    Some(0)
                }
            }
            Some(i) => {
                if newer {
                    if i == 0 { None } else { Some(i - 1) }
                } else {
                    Some((i + 1).min(len - 1))
                }
            }
        };
        *self.search_history_idx.borrow_mut() = next;
        let text = next
            .and_then(|i| self.search_history.borrow().get(i).cloned())
            .unwrap_or_default();
        self.search_query.set(text);
    }

    /// Project search over open buffers + disk (used by replace-all,
    /// select-all; the Search dock tab was removed, Ctrl+F covers buffer).
    pub fn run_search(&self) -> Vec<rext_core::SearchHit> {
        use rext_core::{SearchOptions, SearchQuery};
        let q = self.search_query.get().clone();
        if q.is_empty() {
            return Vec::new();
        }
        let opts = SearchOptions {
            case_sensitive: *self.search_case.get(),
            whole_word: *self.search_word.get(),
            regex: *self.search_regex.get(),
            include_globs: self.search_include.get().clone(),
            exclude_globs: self.search_exclude.get().clone(),
            ..Default::default()
        };
        let query = if opts.regex {
            SearchQuery::regex(&q, opts)
        } else {
            SearchQuery::text(&q, opts)
        };
        let Ok(query) = query else {
            return Vec::new();
        };
        let ws = self.ws.borrow();
        let open: Vec<(std::path::PathBuf, String)> = ws
            .buffers
            .values()
            .filter_map(|h| {
                h.buffer.path().map(|p| {
                    (
                        p.to_path_buf(),
                        (0..h.buffer.len_lines())
                            .map(|r| h.buffer.line(r))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                })
            })
            .collect();
        let root = ws.root.clone();
        drop(ws);
        rext_core::search_project(&root, &query, &open)
    }

    /// Lathe ReplaceAll: apply `replacement` to every current project hit.
    /// Each touched buffer gets one undoable "replace" transaction.
    /// Returns (files_touched, replacements).
    pub fn search_replace_all(&self) -> (usize, usize) {
        use rext_core::{Edit, SearchOptions, SearchQuery};
        let hits = self.run_search();
        if hits.is_empty() {
            return (0, 0);
        }
        let replacement = self.search_replace.get().clone();
        let q = self.search_query.get().clone();
        let opts = SearchOptions {
            case_sensitive: *self.search_case.get(),
            whole_word: *self.search_word.get(),
            regex: *self.search_regex.get(),
            include_globs: self.search_include.get().clone(),
            exclude_globs: self.search_exclude.get().clone(),
            ..Default::default()
        };
        let query = if opts.regex {
            SearchQuery::regex(&q, opts)
        } else {
            SearchQuery::text(&q, opts)
        };
        let Ok(query) = query else {
            return (0, 0);
        };
        // Group hits per file; resolve buffer or open from disk.
        let mut by_path: std::collections::HashMap<std::path::PathBuf, Vec<&rext_core::SearchHit>> =
            std::collections::HashMap::new();
        for h in &hits {
            by_path.entry(h.path.clone()).or_default().push(h);
        }
        let mut files = 0usize;
        let mut count = 0usize;
        let mut ws = self.ws.borrow_mut();
        for (path, path_hits) in by_path {
            let id = match ws.open_path(&path) {
                Ok(id) => id,
                Err(_) => continue,
            };
            let Some(h) = ws.buffers.get_mut(&id) else {
                continue;
            };
            // Byte ranges per hit, converted to char cols (buffer
            // offsets are char-based; find_bar uses the same conversion).
            let mut edits: Vec<(usize, usize, String)> = Vec::new();
            for hit in path_hits {
                let line = h.buffer.line(hit.row);
                let to_col = |b: usize| {
                    line.as_bytes()[..b.min(line.len())]
                        .iter()
                        .filter(|&&c| (c & 0xC0) != 0x80)
                        .count()
                };
                let line_start = h.buffer.offset_of(rext_core::Point {
                    row: hit.row,
                    column: 0,
                });
                for r in &hit.ranges {
                    let Some(rep) = query.replacement_for(&line, r.clone(), &replacement) else {
                        continue;
                    };
                    edits.push((
                        line_start + to_col(r.start),
                        line_start + to_col(r.end),
                        rep,
                    ));
                }
            }
            if edits.is_empty() {
                continue;
            }
            edits.sort_by(|a, b| b.0.cmp(&a.0));
            let caret = h.head();
            h.history.begin("replace", caret);
            for (s, e, rep) in &edits {
                let old = h.buffer.slice_chars(*s, *e);
                h.history
                    .apply(&mut h.buffer, Edit::Delete { at: *s, text: old });
                h.history.apply(
                    &mut h.buffer,
                    Edit::Insert {
                        at: *s,
                        text: rep.clone(),
                    },
                );
                count += 1;
            }
            h.history.commit(caret);
            files += 1;
        }
        drop(ws);
        self.refresh_diffs();
        self.bump();
        (files, count)
    }

    /// Lathe SelectAllMatches: multi-cursor on every current hit in the
    /// active buffer. Primary = last (rotation convention).
    pub fn search_select_all(&self) {
        use rext_core::Selection;
        let active_path = self
            .ws
            .borrow()
            .active()
            .and_then(|h| h.buffer.path().map(|p| p.to_path_buf()));
        let Some(active_path) = active_path else {
            return;
        };
        let hits = self.run_search();
        let mut ws = self.ws.borrow_mut();
        let active = match ws.active_id() {
            Some(id) => id,
            None => return,
        };
        let Some(h) = ws.buffers.get_mut(&active) else {
            return;
        };
        let mut sels: Vec<Selection> = Vec::new();
        for hit in hits.iter().filter(|x| x.path == active_path) {
            let line = h.buffer.line(hit.row);
            let to_col = |b: usize| {
                line.as_bytes()[..b.min(line.len())]
                    .iter()
                    .filter(|&&c| (c & 0xC0) != 0x80)
                    .count()
            };
            for r in &hit.ranges {
                let s = rext_core::Point {
                    row: hit.row,
                    column: to_col(r.start),
                };
                let e = rext_core::Point {
                    row: hit.row,
                    column: to_col(r.end),
                };
                let mut sel = Selection::caret(s);
                sel.set_head(e, rext_core::SelectionGoal::None);
                sels.push(sel);
            }
        }
        if sels.is_empty() {
            return;
        }
        h.history.seal();
        h.selections.replace_all_no_merge(sels);
        drop(ws);
        self.bump();
    }

    pub fn dispatch(&self, cmd: Cmd, extend: bool) {
        use Cmd::{Copy, Cut, Paste};
        // Clipboard touches platform IO — intercept before `Workspace::exec`.
        match cmd {
            Copy | Cut | Paste => {
                if self.clipboard_cmd(cmd) {
                    self.bump();
                }
                return;
            }
            _ => {}
        }
        let is_save = matches!(cmd, Cmd::Save);
        let active_before = self.ws.borrow().active_id();
        let changed = self.ws.borrow_mut().exec(cmd, extend);
        if changed {
            self.bump();
            if let Some(id) = self.ws.borrow().active_id() {
                let _ = active_before;
                self.lsp_change(id);
            }
            if is_save {
                self.refresh_diffs();
                if let Some(id) = self.ws.borrow().active_id() {
                    self.lsp_save(id);
                }
            }
        }
    }

    /// Copy / Cut / Paste via the platform-registered clipboard fns
    /// (`repose_core::clipboard`). Returns true if model state changed.
    /// Cut the selections of a specific buffer (diff-view path).
    pub fn clipboard_cut(&self, id: rext_core::BufferId) {
        use rext_core::{Edit, Selection};
        let mut ws = self.ws.borrow_mut();
        let Some(h) = ws.buffers.get_mut(&id) else {
            return;
        };
        let ranges = h.selections.ranges(&h.buffer);
        let non_empty: Vec<(usize, usize)> = ranges.into_iter().filter(|(a, b)| a != b).collect();
        if non_empty.is_empty() {
            return;
        }
        let text = non_empty
            .iter()
            .map(|(a, b)| h.buffer.slice_chars(*a, *b))
            .collect::<Vec<_>>()
            .join("\n");
        repose_core::clipboard::copy_to_clipboard(&text);
        repose_core::clipboard::set_primary_selection(&text);
        let head = h.head();
        h.history.begin("cut", head);
        let mut sorted = non_empty;
        sorted.sort_by(|a, b| b.0.cmp(&a.0));
        let min_start = sorted.iter().map(|(a, _)| *a).min().unwrap_or(0);
        for (a, b) in sorted {
            let t = h.buffer.slice_chars(a, b);
            h.history
                .apply(&mut h.buffer, Edit::Delete { at: a, text: t });
        }
        let np = h.buffer.point_of(min_start);
        h.selections
            .replace_all(&h.buffer, vec![Selection::caret(np)]);
        h.history.commit(np);
        h.goal_column = None;
        ws.status = "cut".into();
        drop(ws);
        self.lsp_change(id);
        self.bump();
    }

    /// Paste clipboard into a specific buffer at its selections.
    pub fn clipboard_paste_into(&self, id: rext_core::BufferId) {
        let Some(text) = repose_core::clipboard::paste_text() else {
            self.ws.borrow_mut().status = "clipboard empty".into();
            self.bump();
            return;
        };
        if text.is_empty() {
            return;
        }
        self.ws
            .borrow_mut()
            .exec_on_buffer(id, Cmd::Insert(text), false);
        self.lsp_change(id);
        self.bump();
    }

    fn clipboard_cmd(&self, cmd: Cmd) -> bool {
        use rext_core::{Edit, Selection};
        let mut ws = self.ws.borrow_mut();
        let Some(h) = ws.active_mut() else {
            return false;
        };
        match cmd {
            Cmd::Copy => {
                let ranges = h.selections.ranges(&h.buffer);
                let non_empty: Vec<(usize, usize)> =
                    ranges.into_iter().filter(|(a, b)| a != b).collect();
                if non_empty.is_empty() {
                    ws.status = "nothing selected".into();
                    return true; // status changed → recompose
                }
                let text = non_empty
                    .iter()
                    .map(|(a, b)| h.buffer.slice_chars(*a, *b))
                    .collect::<Vec<_>>()
                    .join("\n");
                repose_core::clipboard::copy_to_clipboard(&text);
                repose_core::clipboard::set_primary_selection(&text);
                ws.status = format!(
                    "copied {} chars ({} selections)",
                    text.chars().count(),
                    non_empty.len()
                );
                true
            }
            Cmd::Cut => {
                let ranges = h.selections.ranges(&h.buffer);
                let non_empty: Vec<(usize, usize)> =
                    ranges.into_iter().filter(|(a, b)| a != b).collect();
                if non_empty.is_empty() {
                    return false;
                }
                let text = non_empty
                    .iter()
                    .map(|(a, b)| h.buffer.slice_chars(*a, *b))
                    .collect::<Vec<_>>()
                    .join("\n");
                repose_core::clipboard::copy_to_clipboard(&text);
                repose_core::clipboard::set_primary_selection(&text);
                let head = h.head();
                h.history.begin("cut", head);
                let mut sorted = non_empty;
                sorted.sort_by(|a, b| b.0.cmp(&a.0));
                let min_start = sorted.iter().map(|(a, _)| *a).min().unwrap_or(0);
                for (a, b) in sorted {
                    let t = h.buffer.slice_chars(a, b);
                    h.history
                        .apply(&mut h.buffer, Edit::Delete { at: a, text: t });
                }
                let np = h.buffer.point_of(min_start);
                h.selections
                    .replace_all(&h.buffer, vec![Selection::caret(np)]);
                h.history.commit(np);
                h.goal_column = None;
                ws.status = "cut".into();
                true
            }
            Cmd::Paste => {
                let Some(text) = repose_core::clipboard::paste_text() else {
                    ws.status = "clipboard empty".into();
                    return true;
                };
                if text.is_empty() {
                    return false;
                }
                // Reuse the insert path (handles selection replace + history).
                drop(ws);
                self.ws.borrow_mut().exec(Cmd::Insert(text), false);
                true
            }
            _ => false,
        }
    }

    pub fn open_file(&self, path: &Path) {
        // Bind first: matching directly on `self.ws.borrow_mut().open_path()`
        // keeps the RefMut alive through the arms, and refresh_diffs()
        // borrows ws again → panic.
        let result = self.ws.borrow_mut().open_path(path);
        match result {
            Ok(id) => {
                self.bump();
                self.refresh_diffs();
                self.lsp_open(id);
            }
            Err(e) => {
                self.ws.borrow_mut().status = format!("{e}");
                self.bump();
            }
        }
    }

    fn lang_of(&self, path: &Path) -> Option<&'static str> {
        self.syntax.language_for_path(path)
    }

    fn server_name_for(&self, language: &str) -> String {
        match language {
            "rust" => "rust-analyzer".into(),
            other => format!("lsp:{other}"),
        }
    }

    pub fn set_lsp_enabled(&self, on: bool) {
        self.lsp_enabled.set(on);
        self.ws.borrow_mut().status = if on {
            "lsp: enabled (rust-analyzer)".into()
        } else {
            "lsp: disabled".into()
        };
        self.bump();
    }

    pub fn lsp_open(&self, id: BufferId) {
        if !*self.lsp_enabled.get() {
            return;
        }
        let (root, lang) = {
            let ws = self.ws.borrow();
            let Some(h) = ws.buffers.get(&id) else { return };
            let Some(p) = h.buffer.path() else { return };
            let Some(lang) = self.lang_of(p) else { return };
            (ws.root.clone(), lang)
        };
        let ws = self.ws.borrow();
        let Some(h) = ws.buffers.get(&id) else { return };
        let res = self.lsp.borrow_mut().did_open(id, &h.buffer, lang, &root);
        drop(ws);
        match res {
            Ok(()) => self.bump(),
            Err(e) => {
                self.ws.borrow_mut().status = format!("lsp: {e}");
                self.bump();
            }
        }
    }

    pub fn lsp_change(&self, id: BufferId) {
        if !*self.lsp_enabled.get() {
            return;
        }
        let lang = {
            let ws = self.ws.borrow();
            let Some(h) = ws.buffers.get(&id) else { return };
            let Some(p) = h.buffer.path() else { return };
            match self.lang_of(p) {
                Some(l) => l,
                None => return,
            }
        };
        let ws = self.ws.borrow();
        let Some(h) = ws.buffers.get(&id) else { return };
        self.lsp.borrow_mut().did_change(id, &h.buffer, lang);
    }

    pub fn lsp_save(&self, id: BufferId) {
        if !*self.lsp_enabled.get() {
            return;
        }
        let lang = {
            let ws = self.ws.borrow();
            let Some(h) = ws.buffers.get(&id) else { return };
            let Some(p) = h.buffer.path() else { return };
            match self.lang_of(p) {
                Some(l) => l,
                None => return,
            }
        };
        let ws = self.ws.borrow();
        let Some(h) = ws.buffers.get(&id) else { return };
        self.lsp.borrow().did_save(&h.buffer, lang);
    }

    /// Drain server-pushed diagnostics into the store. Called every frame
    /// from the Problems panel (same slot as refresh_lints). No-op unless
    /// the user opted in via `LSP: Enable` — servers never spawn otherwise.
    pub fn poll_lsp(&self) {
        if !*self.lsp_enabled.get() {
            return;
        }
        let root = self.ws.borrow().root.clone();
        let unopened: Vec<(BufferId, &'static str)> = {
            let ws = self.ws.borrow();
            let lsp = self.lsp.borrow();
            ws.buffers
                .iter()
                .filter_map(|(id, h)| {
                    let p = h.buffer.path()?;
                    let lang = self.lang_of(p)?;
                    if lsp.is_open(p) {
                        None
                    } else {
                        Some((*id, lang))
                    }
                })
                .collect()
        };
        for (id, lang) in unopened {
            let ws = self.ws.borrow();
            let Some(h) = ws.buffers.get(&id) else {
                continue;
            };
            let _ = self.lsp.borrow_mut().did_open(id, &h.buffer, lang, &root);
        }
        let lookup: std::collections::HashMap<BufferId, BufferSnapshot> = {
            let ws = self.ws.borrow();
            ws.buffers
                .iter()
                .filter_map(|(id, h)| {
                    let p = h.buffer.path()?;
                    let lang = self.lang_of(p)?;
                    Some((
                        *id,
                        BufferSnapshot::of(*id, &h.buffer, &self.server_name_for(lang)),
                    ))
                })
                .collect()
        };
        self.lsp
            .borrow()
            .apply_pending(&mut self.diagnostics.borrow_mut(), &lookup);
    }

    pub fn add_cursor(&self, point: rext_core::Point) {
        use rext_core::{Selection, clamp_point_pub};
        let mut ws = self.ws.borrow_mut();
        let Some(h) = ws.active_mut() else {
            return;
        };
        h.history.seal();
        let point = clamp_point_pub(&h.buffer, point);
        h.selections.add(&h.buffer, Selection::caret(point));
        h.goal_column = None;
        drop(ws);
        self.bump();
    }

    pub fn toggle_dir(&self, idx: usize) {
        let mut tree = self.tree.borrow_mut();
        let Some(entry) = tree.get(idx).cloned() else {
            return;
        };
        if !entry.is_dir {
            return;
        }
        if entry.expanded {
            tree[idx].expanded = false;
            let mut end = idx + 1;
            while end < tree.len() && tree[end].depth > entry.depth {
                end += 1;
            }
            tree.drain(idx + 1..end);
        } else {
            tree[idx].expanded = true;
            let root = self.ws.borrow().root.clone();
            let stack = stack_for_path(&root, &entry.path);
            let children = list_dir_filtered(&entry.path, entry.depth + 1, &stack);
            let tail = tree.split_off(idx + 1);
            tree.extend(children);
            tree.extend(tail);
        }
        drop(tree);
        self.bump();
    }

    /// Re-read the root directory, preserving expansion state.
    pub fn refresh_tree(&self) {
        // Rebuild the root ignore stack first (.gitignore may have changed).
        let root = self.ws.borrow().root.clone();
        *self.ignore.borrow_mut() = rext_core::stack_for_root(&root);
        let expanded: std::collections::HashSet<PathBuf> = self
            .tree
            .borrow()
            .iter()
            .filter(|e| e.is_dir && e.expanded)
            .map(|e| e.path.clone())
            .collect();
        let mut tree = list_dir(&root, 0);
        // Re-expand previously open dirs (one level deep each; deeper state
        // is rebuilt on demand as the user opens).
        let mut i = 0;
        while i < tree.len() {
            if tree[i].is_dir && expanded.contains(&tree[i].path) {
                tree[i].expanded = true;
                let stack = stack_for_path(&root, &tree[i].path);
                let children = list_dir_filtered(&tree[i].path, tree[i].depth + 1, &stack);
                let tail = tree.split_off(i + 1);
                tree.extend(children);
                tree.extend(tail);
            }
            i += 1;
        }
        *self.tree.borrow_mut() = tree;
        self.bump();
    }

    /// Drain pending filesystem events; refresh the tree if anything
    /// changed. Called every compose of the file tree panel.
    pub fn poll_watch(&self) {
        let changed = self
            .watcher
            .borrow()
            .as_ref()
            .map(|w| w.drain())
            .unwrap_or(0);
        if changed > 0 {
            self.refresh_tree();
            self.refresh_git();
        }
    }

    pub fn refresh_git(&self) {
        let root = self.ws.borrow().root.clone();
        let Some(mut repo) = rext_core::git::open_repo(&root) else {
            *self.git_entries.borrow_mut() = Vec::new();
            *self.git_stash.borrow_mut() = Vec::new();
            *self.git_head.borrow_mut() = rext_core::git::HeadInfo::default();
            return;
        };
        let (entries, stash, head) = rext_core::git::scan(&mut repo, &root);
        *self.git_entries.borrow_mut() = entries;
        *self.git_stash.borrow_mut() = stash;
        *self.git_head.borrow_mut() = head;
    }

    fn git_root(&self) -> Option<PathBuf> {
        let root = self.ws.borrow().root.clone();
        rext_core::git::open_repo(&root).map(|_| root)
    }

    /// Flush an open buffer to disk (hunk/stage ops compute from disk).
    fn save_open_buffer(&self, abs: &Path) {
        let mut ws = self.ws.borrow_mut();
        if let Some((_, h)) = ws
            .buffers
            .iter_mut()
            .find(|(_, h)| h.buffer.path() == Some(abs))
        {
            h.buffer.save().ok();
        }
    }

    pub fn git_op(&self, what: &str, f: impl FnOnce(&Path) -> anyhow::Result<()>) {
        let Some(root) = self.git_root() else {
            self.ws.borrow_mut().status = "not a git repo".into();
            self.bump();
            return;
        };
        if let Err(e) = f(&root) {
            self.ws.borrow_mut().status = format!("git {what}: {e:#}");
        } else {
            self.ws.borrow_mut().status = format!("git {what}");
        }
        self.refresh_git();
        self.refresh_diffs();
        self.refresh_tree();
        self.bump();
    }

    pub fn git_toggle_file(&self, path: &std::path::Path, stage: bool) {
        let rel = path.to_path_buf();
        if stage {
            self.git_op("stage", |r| rext_core::git::stage_paths(r, &[rel.clone()]));
        } else {
            self.git_op("unstage", |r| {
                rext_core::git::unstage_paths(r, &[rel.clone()])
            });
        }
    }

    pub fn git_stage_all(&self) {
        let rels: Vec<PathBuf> = self
            .git_entries
            .borrow()
            .iter()
            .filter(|e| e.staging.has_unstaged() && !e.status.is_conflicted())
            .map(|e| e.path.clone())
            .collect();
        self.git_op("stage all", |r| rext_core::git::stage_paths(r, &rels));
    }

    pub fn git_unstage_all(&self) {
        let rels: Vec<PathBuf> = self
            .git_entries
            .borrow()
            .iter()
            .filter(|e| e.staging.has_staged())
            .map(|e| e.path.clone())
            .collect();
        self.git_op("unstage all", |r| rext_core::git::unstage_paths(r, &rels));
    }

    pub fn git_discard_file(&self, path: &std::path::Path) {
        let rel = path.to_path_buf();
        let is_untracked = self
            .git_entries
            .borrow()
            .iter()
            .find(|e| e.path == rel)
            .is_some_and(|e| e.status.is_untracked());
        if is_untracked {
            self.git_op("trash", |r| {
                rext_core::git::trash_untracked(r, &[rel.clone()])
            });
        } else {
            self.git_op("discard", |r| {
                rext_core::git::discard_tracked(r, &[rel.clone()])
            });
        }
    }

    pub fn git_toggle_hunk(&self, path: &std::path::Path, hunk_idx: usize, stage: bool) {
        let Some(root) = self.git_root() else { return };
        let rel = path.to_path_buf();
        // Hunk patches compute from disk: flush the live buffer first so
        // unsaved keystrokes are included (Zed saves dirty buffers first).
        self.save_open_buffer(&root.join(&rel));
        let Some(view) = rext_core::git::hunk_view(&root, &rel) else {
            return;
        };
        let Some(h) = view.hunks.hunks.get(hunk_idx).cloned() else {
            return;
        };
        let what = if stage { "stage hunk" } else { "unstage hunk" };
        self.git_op(what, |r| rext_core::git::apply_hunk(r, &rel, &h, stage));
    }

    pub fn git_discard_hunk(&self, path: &std::path::Path, hunk_idx: usize) {
        // Restore = replace worktree range with base lines via undoable edit.
        use rext_core::Edit;
        let Some(root) = self.git_root() else { return };
        let rel = path.to_path_buf();
        self.save_open_buffer(&root.join(&rel));
        let Some(view) = rext_core::git::hunk_view(&root, &rel) else {
            return;
        };
        let (Some(h), base) = (
            view.hunks.hunks.get(hunk_idx).cloned(),
            view.base_lines.join("\n"),
        ) else {
            return;
        };
        let _ = base;
        let base_lines = view.base_lines;
        // Map work range -> char offsets through the open buffer if present,
        // else rewrite the file on disk.
        let abs = root.join(&rel);
        let id = self.ws.borrow_mut().open_path(&abs).ok();
        if let Some(id) = id {
            let saved = {
                let mut ws = self.ws.borrow_mut();
                let Some(hh) = ws.buffers.get_mut(&id) else {
                    return;
                };
                let n_lines = hh.buffer.len_lines();
                let n_chars = hh.buffer.len_chars();
                let s_row = h.buffer_rows.start.min(n_lines.saturating_sub(1));
                let s = hh.buffer.offset_of(rext_core::Point {
                    row: s_row,
                    column: 0,
                });
                let e_row = h.buffer_rows.end.min(n_lines);
                let e = if e_row >= n_lines {
                    n_chars
                } else {
                    hh.buffer.offset_of(rext_core::Point {
                        row: e_row,
                        column: 0,
                    })
                };
                let rep = base_lines
                    .get(h.base_rows.clone())
                    .map(|s| s.join("\n"))
                    .unwrap_or_default();
                let rep = if h.buffer_rows.is_empty() {
                    if rep.is_empty() {
                        String::new()
                    } else {
                        rep + "\n"
                    }
                } else if e == n_chars {
                    rep
                } else {
                    rep + "\n"
                };
                let caret = hh.head();
                hh.history.begin("discard hunk", caret);
                let old = hh.buffer.slice_chars(s, e.min(n_chars));
                hh.history
                    .apply(&mut hh.buffer, Edit::Delete { at: s, text: old });
                hh.history.apply(
                    &mut hh.buffer,
                    Edit::Insert {
                        at: s,
                        text: rep.clone(),
                    },
                );
                hh.history.commit(caret);
                hh.buffer.save().ok()
            };
            let _ = saved;
            self.ws.borrow_mut().status = "git discard hunk".into();
            self.refresh_git();
            self.refresh_diffs();
            self.bump();
            return;
        }
        // Not open: splice lines on disk.
        let work = view.work_lines;
        let mut out = work[..h.buffer_rows.start.min(work.len())].to_vec();
        out.extend_from_slice(
            &base_lines
                [h.base_rows.start.min(base_lines.len())..h.base_rows.end.min(base_lines.len())],
        );
        out.extend_from_slice(&work[h.buffer_rows.end.min(work.len())..]);
        let text = if out.is_empty() {
            String::new()
        } else {
            out.join("\n") + "\n"
        };
        if std::fs::write(&abs, text).is_ok() {
            self.ws.borrow_mut().status = "git discard hunk".into();
            self.refresh_git();
            self.refresh_diffs();
            self.refresh_tree();
            self.bump();
        }
    }

    /// Palette entry point for `git::Restore` / `git::RestoreAndNext`:
    /// resolve the hunk under the diff caret in the active diff tab and
    /// discard it; with `and_next`, move to the next hunk with wrap-around
    /// (Zed `restore_and_next` shape).
    pub fn dispatch_restore(self: &Rc<Self>, and_next: bool) {
        use crate::panels::split_diff::{self, DiffTarget};
        let tab = self.ws.borrow().active_tab().cloned();
        let (target, only) = match tab {
            Some(rext_core::EditorTab::Uncommitted) => (DiffTarget::Uncommitted, None),
            Some(rext_core::EditorTab::Staged) => (DiffTarget::Staged, None),
            Some(rext_core::EditorTab::Unstaged) => (DiffTarget::Unstaged, None),
            Some(rext_core::EditorTab::Solo(p)) => (DiffTarget::Solo, Some(p)),
            Some(rext_core::EditorTab::Commit { sha, file }) => (DiffTarget::Commit(sha), file),
            Some(rext_core::EditorTab::Stash { index, file }) => (DiffTarget::Stash(index), file),
            _ => return,
        };
        let files = split_diff::collect(self, &target, only.as_ref());
        if files.is_empty() {
            return;
        }
        let expanded = std::collections::HashSet::new();
        let flat = split_diff::flatten(&files, &expanded);
        let split = *self.diff_split.get();
        let (caret_row, hunk) = if split {
            let pairs = split_diff::pair_split(&files, &flat);
            let row = split_diff::caret_pair_row(self, &files, &pairs).unwrap_or_else(|| {
                pairs
                    .iter()
                    .position(|r| matches!(r, split_diff::SplitRow::Change { .. }))
                    .unwrap_or(0)
            });
            (row, split_diff::hunk_at_pair(&files, &pairs, row))
        } else {
            let row = split_diff::caret_flat_row(self, &files, &flat).unwrap_or_else(|| {
                flat.iter()
                    .position(|r| {
                        matches!(
                            r,
                            split_diff::FlatRow::Del { .. } | split_diff::FlatRow::Add { .. }
                        )
                    })
                    .unwrap_or(0)
            });
            (row, split_diff::hunk_at(&files, &flat, row))
        };
        let _ = caret_row;
        if let Some((file, hi)) = hunk {
            self.git_discard_hunk(&files[file].path, hi);
            if and_next {
                // Fresh rows: hunk indices shift after the discard; jump
                // to the next hunk after the preserved caret position.
                let fresh = split_diff::collect(self, &target, only.as_ref());
                if !fresh.is_empty() {
                    let flat = split_diff::flatten(&fresh, &expanded);
                    let at = if split {
                        let pairs = split_diff::pair_split(&fresh, &flat);
                        let r = split_diff::caret_pair_row(self, &fresh, &pairs).unwrap_or(0);
                        split_diff::hunk_at_pair(&fresh, &pairs, r)
                    } else {
                        let r = split_diff::caret_flat_row(self, &fresh, &flat).unwrap_or(0);
                        split_diff::hunk_at(&fresh, &flat, r)
                    };
                    match at {
                        Some((ff, fh)) => split_diff::go_hunk(self, &fresh, ff, fh, 1),
                        None => split_diff::go_first_hunk(self, &fresh),
                    }
                }
            }
        }
    }

    pub fn git_commit(&self) {
        let msg = self.git_commit_msg.get().trim().to_string();
        if msg.is_empty() {
            self.ws.borrow_mut().status = "no commit message".into();
            self.bump();
            return;
        }
        let amend = *self.git_amend.get();
        let signoff = *self.git_signoff.get();
        if !amend {
            // Lathe "Commit Tracked": stage tracked modifications first.
            let rels: Vec<PathBuf> = self
                .git_entries
                .borrow()
                .iter()
                .filter(|e| !e.status.is_created() && e.staging.has_unstaged())
                .map(|e| e.path.clone())
                .collect();
            if !rels.is_empty() {
                let Some(root) = self.git_root() else { return };
                let _ = rext_core::git::stage_paths(&root, &rels);
            }
        }
        self.git_op("commit", |r| {
            rext_core::git::commit(r, &msg, amend, signoff)
        });
        if self.ws.borrow().status == "git commit" {
            self.git_commit_msg.set(String::new());
            self.git_amend.set(false);
        }
    }

    pub fn git_stash_push(&self, kind: rext_core::git::StashKind) {
        let msg = self.git_stash_msg.get().trim().to_string();
        let msg = if msg.is_empty() { None } else { Some(msg) };
        self.git_op("stash", |r| {
            rext_core::git::stash_push(r, kind, msg.as_deref())
        });
        self.git_stash_msg.set(String::new());
    }

    pub fn git_stash_pop(&self, index: usize) {
        self.git_op("stash pop", |r| rext_core::git::stash_pop(r, index));
    }

    pub fn git_stash_apply(&self, index: usize) {
        self.git_op("stash apply", |r| rext_core::git::stash_apply(r, index));
    }

    pub fn git_stash_drop(&self, index: usize) {
        self.git_op("stash drop", |r| rext_core::git::stash_drop(r, index));
    }

    pub fn git_remote(&self, op: &str) {
        let Some(root) = self.git_root() else { return };
        self.git_remote_busy.set(true);
        self.bump();
        let res = match op {
            "push" => rext_core::git::push(&root),
            "pull" => rext_core::git::pull(&root),
            "force-push" => rext_core::git::force_push(&root),
            "publish" => {
                let branch = self.git_head.borrow().branch.clone().unwrap_or_default();
                rext_core::git::push_upstream(&root, &branch)
            }
            _ => rext_core::git::fetch(&root),
        };
        match res {
            Ok(out) => {
                let first = out.lines().next().unwrap_or(op).to_string();
                self.ws.borrow_mut().status = format!("git {op}: {first}");
            }
            Err(e) => self.ws.borrow_mut().status = format!("git {op} failed: {e:#}"),
        }
        self.git_remote_busy.set(false);
        self.refresh_git();
        self.refresh_diffs();
        self.bump();
    }

    pub fn open_split_diff(&self) {
        self.refresh_diffs();
        self.ws
            .borrow_mut()
            .open_virtual(rext_core::EditorTab::Uncommitted);
        self.bump();
    }

    /// Zed `deploy_at` variants: open the diff tab for one target.
    pub fn open_diff_tab(&self, tab: rext_core::EditorTab) {
        self.refresh_diffs();
        self.refresh_git();
        self.ws.borrow_mut().open_virtual(tab);
        self.bump();
    }

    /// Zed buffer fold-state API for diff tabs (the "way to set them"):
    /// fold (hide a file's rows under its header), unfold, toggle, and
    /// collapse-all/expand-all. State lives in per-tab remembered cells
    /// keyed like the panel (`rext:udiff_folded:{key}`) so palette/keys
    /// and the panel share one source of truth.
    fn diff_fold_key(&self) -> Option<String> {
        use super::panels::split_diff::tab_key_for;
        let tab = self.ws.borrow().active_tab().cloned()?;
        let (target, only) = match tab {
            rext_core::EditorTab::Uncommitted => {
                (super::panels::split_diff::DiffTarget::Uncommitted, None)
            }
            rext_core::EditorTab::Staged => (super::panels::split_diff::DiffTarget::Staged, None),
            rext_core::EditorTab::Unstaged => {
                (super::panels::split_diff::DiffTarget::Unstaged, None)
            }
            rext_core::EditorTab::Solo(p) => (super::panels::split_diff::DiffTarget::Solo, Some(p)),
            rext_core::EditorTab::Commit { sha, file } => {
                (super::panels::split_diff::DiffTarget::Commit(sha), file)
            }
            rext_core::EditorTab::Stash { index, file } => {
                (super::panels::split_diff::DiffTarget::Stash(index), file)
            }
            _ => return None,
        };
        Some(tab_key_for(&target, only.as_ref()))
    }

    /// Fold set for the active diff tab (Zed Editor::folded_buffers).
    pub fn diff_folded_files(&self) -> std::collections::HashSet<std::path::PathBuf> {
        use repose_core::prelude::remember_with_key;
        let Some(key) = self.diff_fold_key() else {
            return Default::default();
        };
        let cell: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<std::path::PathBuf>>> =
            remember_with_key(format!("rext:udiff_folded:{key}"), || {
                std::cell::RefCell::new(Default::default())
            });
        cell.borrow().clone()
    }

    /// Zed Editor::fold_buffer / unfold_buffer.
    pub fn set_diff_file_folded(&self, path: &std::path::Path, folded: bool) {
        use repose_core::prelude::remember_with_key;
        let Some(key) = self.diff_fold_key() else {
            return;
        };
        let cell: std::rc::Rc<std::cell::RefCell<std::collections::HashSet<std::path::PathBuf>>> =
            remember_with_key(format!("rext:udiff_folded:{key}"), || {
                std::cell::RefCell::new(Default::default())
            });
        {
            let mut f = cell.borrow_mut();
            if folded {
                f.insert(path.to_path_buf());
            } else {
                f.remove(path);
            }
        }
        self.bump();
    }

    /// Zed editor::ToggleFold on the file at the caret.
    pub fn toggle_diff_file_fold(&self) {
        let Some((path, _, _)) = self.diff_caret() else {
            return;
        };
        let folded = self.diff_folded_files();
        self.set_diff_file_folded(&path, !folded.contains(&path));
    }

    /// Zed toggle_fold_all: any open file → fold all, else unfold all.
    pub fn toggle_all_diff_files(self: &SessionRef) {
        use super::panels::split_diff::{DiffTarget, collect};
        let tab = self.ws.borrow().active_tab().cloned();
        let Some(tab) = tab else {
            return;
        };
        let (target, only) = match &tab {
            rext_core::EditorTab::Uncommitted => (DiffTarget::Uncommitted, None),
            rext_core::EditorTab::Staged => (DiffTarget::Staged, None),
            rext_core::EditorTab::Unstaged => (DiffTarget::Unstaged, None),
            rext_core::EditorTab::Solo(p) => (DiffTarget::Solo, Some(p.clone())),
            rext_core::EditorTab::Commit { sha, file } => {
                (DiffTarget::Commit(sha.clone()), file.clone())
            }
            rext_core::EditorTab::Stash { index, file } => {
                (DiffTarget::Stash(*index), file.clone())
            }
            _ => return,
        };
        let files = collect(self, &target, only.as_ref());
        if files.is_empty() {
            return;
        }
        let folded = self.diff_folded_files();
        let all_folded = files.iter().all(|f| folded.contains(&f.path));
        for f in &files {
            self.set_diff_file_folded(&f.path, !all_folded);
        }
    }

    /// Zed ProjectSearchView toggle-all (collapse/expand all result files)
    /// for the active search tab.
    pub fn toggle_all_search_results(self: &SessionRef) {
        use std::collections::HashSet;
        let tab = self.ws.borrow().active_tab().cloned();
        let Some(rext_core::EditorTab::Search(query)) = tab else {
            return;
        };
        let tab_key = format!("search:{query}");
        let collapsed: std::rc::Rc<std::cell::RefCell<HashSet<std::path::PathBuf>>> =
            repose_core::prelude::remember_with_key(
                format!("rext:search_collapsed:{tab_key}"),
                || std::cell::RefCell::new(HashSet::new()),
            );
        let hits = self.run_search();
        super::panels::search_view::toggle_all_files(self, &hits, &collapsed);
    }

    /// Diff-tab caret (Zed excerpt caret): (file path, work-buffer row, col).
    pub fn diff_caret(&self) -> Option<(std::path::PathBuf, usize, usize)> {
        self.diff_caret_state.borrow().clone()
    }

    pub fn set_diff_caret(&self, caret: Option<(std::path::PathBuf, usize, usize)>) {
        *self.diff_caret_state.borrow_mut() = caret;
    }

    /// Focused diff file (Zed move_to_entry): the file the caret is in.
    pub fn diff_focus_file(&self) -> Option<std::path::PathBuf> {
        self.diff_caret_state
            .borrow()
            .as_ref()
            .map(|(p, _, _)| p.clone())
    }

    /// Zed History tab log refresh.
    pub fn git_history_refresh(&self) {
        let root = self.ws.borrow().root.clone();
        *self.git_history.borrow_mut() = rext_core::git::log(&root, 100);
    }

    /// Lathe Ctrl+Shift+G: focus the Git tab (true) or back to Project (false).
    pub fn focus_git_panel(&self, git: bool) {
        self.git_focus_requested.set(Some(git));
        self.bump();
    }

    pub fn toggle_wrap(&self) {
        self.soft_wrap.update(|v| *v = !*v);
        self.ws.borrow_mut().status = if *self.soft_wrap.get() {
            "soft wrap: on".into()
        } else {
            "soft wrap: off".into()
        };
        self.bump();
    }

    /// Collapse every expanded directory.
    pub fn collapse_all(&self) {
        let mut tree = self.tree.borrow_mut();
        tree.retain(|e| e.depth == 0);
        for e in tree.iter_mut() {
            e.expanded = false;
        }
        drop(tree);
        self.bump();
    }

    /// Expand ancestors of the active buffer's path and select it.
    /// Returns the tree index to scroll to (unused for now).
    pub fn reveal_active(&self) {
        let path = self
            .ws
            .borrow()
            .active()
            .and_then(|h| h.buffer.path().map(|p| p.to_path_buf()));
        let Some(path) = path else {
            return;
        };
        // Walk up from the file, expanding each ancestor dir row.
        let mut ancestors: Vec<PathBuf> = Vec::new();
        let mut cur = path.parent().map(|p| p.to_path_buf());
        let root = self.ws.borrow().root.clone();
        while let Some(c) = cur {
            if c == root {
                break;
            }
            ancestors.push(c.clone());
            cur = c.parent().map(|p| p.to_path_buf());
            if ancestors.len() > 32 {
                break;
            }
        }
        for anc in ancestors.into_iter().rev() {
            let idx = self
                .tree
                .borrow()
                .iter()
                .position(|e| e.is_dir && e.path == anc && !e.expanded);
            if let Some(i) = idx {
                // expand without bumping per step
                let mut tree = self.tree.borrow_mut();
                tree[i].expanded = true;
                let stack = stack_for_path(&root, &tree[i].path);
                let children = list_dir_filtered(&tree[i].path, tree[i].depth + 1, &stack);
                let tail = tree.split_off(i + 1);
                tree.extend(children);
                tree.extend(tail);
            }
        }
        self.bump();
    }
}

/// Zed keymap partial-load notice: first error, or a count.
fn keymap_load_notice(errors: &[String]) -> String {
    match errors {
        [] => String::new(),
        [first] => format!("keymap: {first}"),
        [first, rest @ ..] => format!("keymap: {first} (+{} more)", rest.len()),
    }
}

/// Ignore stack for `dir`: root stack + each `.gitignore` down the path.
fn stack_for_path(root: &Path, dir: &Path) -> IgnoreStack {
    let mut stack = rext_core::stack_for_root(root);
    let Ok(rel) = dir.strip_prefix(root) else {
        return stack;
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        if cur.is_dir() {
            stack = rext_core::stack_for_dir(&stack, &cur);
        }
    }
    stack
}

pub fn list_dir(dir: &Path, depth: usize) -> Vec<TreeEntry> {
    list_dir_filtered(dir, depth, &rext_core::stack_for_root(dir))
}

fn list_dir_filtered(dir: &Path, depth: usize, stack: &IgnoreStack) -> Vec<TreeEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut v: Vec<_> = rd
        .flatten()
        .filter(|e| {
            let p = e.path();
            let is_dir = p.is_dir();
            !stack.is_abs_path_ignored(&p, is_dir)
        })
        .map(|e| {
            let p = e.path();
            TreeEntry {
                name: e.file_name().to_string_lossy().into_owned(),
                is_dir: p.is_dir(),
                path: p,
                depth,
                expanded: false,
            }
        })
        .collect();
    v.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    v
}

pub fn use_session() -> SessionRef {
    remember_with_key("rext:session", || {
        let arg = std::env::args().nth(1).map(PathBuf::from);
        let (root, initial) = match arg {
            Some(p) if p.is_file() => (
                p.parent().map(|x| x.to_path_buf()).unwrap_or_default(),
                Some(p),
            ),
            Some(p) => (p, None),
            None => (std::env::current_dir().unwrap_or_default(), None),
        };
        let tree = list_dir(&root, 0);
        let mut inventory = TaskInventory::default();
        inventory.refresh(&root);
        let ignore = rext_core::stack_for_root(&root);
        let watcher = WorktreeWatcher::watch(&root, || {
            #[cfg(target_arch = "wasm32")]
            repose_core::request_frame();
            #[cfg(not(target_arch = "wasm32"))]
            repose_platform::wake_event_loop();
        })
        .ok();
        // NOTE: plain `Mutable::new` here, NOT `remember_mutable_with_key`:
        // this closure already runs inside `remember_with_key`'s init, which
        // holds the composer borrow - a nested remember would panic with
        // "RefCell already borrowed". The Session itself is remembered, so
        // these Mutables persist across frames anyway.
        // Load the user keymap once (Zed keymap file): parse + apply
        // errors surface in the status bar; valid bindings still apply.
        let keymap_path = keymap::keymap_path();
        let (keymap_sections, mut keymap_errors) = keymap::load_user_file(&keymap_path);
        let mut keymap = keymap::Keymap::with_defaults();
        let mut apply_errors = keymap.set_user_bindings(keymap_sections);
        keymap_errors.append(&mut apply_errors);
        let keymap_notice = keymap_load_notice(&keymap_errors);
        Session {
            rev: Mutable::new(0u64),
            keymap: RefCell::new(keymap),
            keymap_path: keymap_path.clone(),
            keymap_mtime: RefCell::new(keymap::keymap_mtime(&keymap_path)),
            keymap_errors: RefCell::new(keymap_errors),
            keymap_notice: Mutable::new(keymap_notice),
            palette_open: Mutable::new(false),
            palette_query: Mutable::new(String::new()),
            palette_sel: Mutable::new(0usize),
            palette_search_mode: Mutable::new(false),
            diff_caret_state: RefCell::new(None),
            git_history_open: Mutable::new(false),
            git_history: RefCell::new(Vec::new()),
            git_commit_menu_open: Mutable::new(false),
            git_remote_menu_open: Mutable::new(false),
            diff_split: Mutable::new(true),
            diff_split_ratio: Mutable::new(0.5),
            diff_vis_rows: Mutable::new(24),
            diff_pane_w: Mutable::new(800.0),
            git_focus_requested: Mutable::new(None),
            git_panel_shown: Mutable::new(false),
            recent: RefCell::new(Vec::new()),
            search_history: RefCell::new(Vec::new()),
            search_history_idx: RefCell::new(None),
            tree: RefCell::new(tree),
            diagnostics: RefCell::new(DiagnosticsStore::default()),
            tasks: RefCell::new(inventory),
            pending_spawns: RefCell::new(Vec::new()),
            diffs: RefCell::new(DiffStore::default()),
            find_open: Mutable::new(false),
            find_query: Mutable::new(String::new()),
            find_match_idx: Mutable::new(0usize),
            find_case: Mutable::new(false),
            find_word: Mutable::new(false),
            find_regex: Mutable::new(false),
            find_replace_open: Mutable::new(false),
            find_replace: Mutable::new(String::new()),
            search_query: Mutable::new(String::new()),
            search_case: Mutable::new(false),
            search_word: Mutable::new(false),
            search_regex: Mutable::new(false),
            search_replace: Mutable::new(String::new()),
            search_include: Mutable::new(String::new()),
            search_exclude: Mutable::new(String::new()),
            search_filters_open: Mutable::new(false),
            search_replace_open: Mutable::new(false),
            soft_wrap: Mutable::new(std::env::var("REXT_WRAP").is_ok_and(|v| v == "1")),
            git_entries: RefCell::new(Vec::new()),
            git_stash: RefCell::new(Vec::new()),
            git_head: RefCell::new(rext_core::git::HeadInfo::default()),
            git_commit_msg: Mutable::new(String::new()),
            git_amend: Mutable::new(false),
            git_signoff: Mutable::new(false),
            git_skip_hooks: Mutable::new(false),
            git_selected: Mutable::new(None),
            git_expanded: RefCell::new(std::collections::HashSet::new()),
            git_collapsed: RefCell::new(std::collections::HashSet::new()),
            git_group: Mutable::new(GitGroup::Staging),
            git_sort: Mutable::new(GitSort::Path),
            git_tree_view: Mutable::new(false),
            git_remote_busy: Mutable::new(false),
            git_stash_msg: Mutable::new(String::new()),
            git_filter: Mutable::new(String::new()),
            syntax: SyntaxRegistry::new(),
            lsp: RefCell::new(LspManager::new()),
            lsp_enabled: Mutable::new(false),
            watcher: RefCell::new(watcher),
            ignore: RefCell::new(ignore),
            syntax_cache: RefCell::new(HashMap::new()),
            bracket_cache: RefCell::new(HashMap::new()),
            ws: RefCell::new(Workspace::new(root, initial)),
        }
    })
}

impl Session {
    pub fn highlight_spans(
        &self,
        id: BufferId,
        version: u64,
        lang: Option<&str>,
        text: &str,
    ) -> Vec<(std::ops::Range<usize>, rext_core::Scope)> {
        if let Some((v, spans)) = self.syntax_cache.borrow().get(&id) {
            if *v == version {
                return spans.clone();
            }
        }
        let spans = lang
            .map(|l| self.syntax.highlight(l, text))
            .unwrap_or_default();
        self.syntax_cache
            .borrow_mut()
            .insert(id, (version, spans.clone()));
        spans
    }

    pub fn bracket_pairs(
        &self,
        id: BufferId,
        version: u64,
        lang: Option<&str>,
        text: &str,
    ) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>, usize)> {
        if let Some((v, pairs)) = self.bracket_cache.borrow().get(&id) {
            if *v == version {
                return pairs.clone();
            }
        }
        let pairs = lang
            .map(|l| self.syntax.bracket_pairs(l, text))
            .unwrap_or_default();
        self.bracket_cache
            .borrow_mut()
            .insert(id, (version, pairs.clone()));
        pairs
    }

    pub fn refresh_tasks(&self) {
        let root = self.ws.borrow().root.clone();
        self.tasks.borrow_mut().refresh(&root);
    }

    pub fn refresh_diffs(&self) {
        use rext_core::{git_head_version, open_repo};
        let ws = self.ws.borrow();
        let root = ws.root.clone();
        let repo = open_repo(&root);
        let mut diffs = self.diffs.borrow_mut();
        for (id, handle) in ws.buffers.iter() {
            let base = match (&repo, handle.buffer.path()) {
                (Some(r), Some(p)) => git_head_version(r, &root, p),
                _ => None,
            };
            diffs.update(*id, base, &handle.buffer);
        }
    }

    /// Buffer-aware work text for the diff view: open buffer wins over
    /// disk, so unsaved keystrokes are visible (Zed multibuffer reads the
    /// same `Entity<Buffer>` the editor writes).
    pub fn work_text_of(&self, rel: &Path) -> Option<String> {
        let ws = self.ws.borrow();
        let abs = ws.root.join(rel);
        if let Some(h) = ws
            .buffers
            .values()
            .find(|h| h.buffer.path() == Some(abs.as_path()))
        {
            return Some(
                (0..h.buffer.len_lines())
                    .map(|r| h.buffer.line(r))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        std::fs::read_to_string(&abs).ok()
    }

    pub fn task_context(&self) -> TaskContext {
        use rext_core::VariableName;
        let ws = self.ws.borrow();
        let mut cx = TaskContext::default();
        cx.vars
            .insert(VariableName::WorktreeRoot, ws.root.display().to_string());
        if let Some(h) = ws.active() {
            if let Some(p) = h.buffer.path() {
                cx.vars.insert(VariableName::File, p.display().to_string());
                if let Ok(rel) = p.strip_prefix(&ws.root) {
                    cx.vars
                        .insert(VariableName::RelativeFile, rel.display().to_string());
                    if let Some(parent) = rel.parent() {
                        cx.vars
                            .insert(VariableName::RelativeDir, parent.display().to_string());
                    }
                }
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    cx.vars.insert(VariableName::Filename, name.to_string());
                    cx.vars.insert(
                        VariableName::Stem,
                        name.rsplit_once('.')
                            .map(|(s, _)| s)
                            .unwrap_or(name)
                            .to_string(),
                    );
                }
                if let Some(dir) = p.parent() {
                    cx.vars
                        .insert(VariableName::Dirname, dir.display().to_string());
                }
            }
            let (a, b) = h.selections.primary().range_offsets(&h.buffer);
            if a != b {
                cx.vars
                    .insert(VariableName::SelectedText, h.buffer.slice_chars(a, b));
            }
        }
        cx
    }

    pub fn schedule_task(&self, template_idx: usize) {
        let root = self.ws.borrow().root.clone();
        let cx = self.task_context();
        let template = match self.tasks.borrow().templates.get(template_idx).cloned() {
            Some(t) => t,
            None => return,
        };
        let resolved: ResolvedTask = self.tasks.borrow_mut().schedule(&template, &root, &cx);
        self.pending_spawns.borrow_mut().push(resolved);
        self.bump();
    }

    pub fn refresh_lints(&self) {
        use crate::panels::problems::lint_buffer;
        use rext_core::DiagnosticSet;
        let ws = self.ws.borrow();
        let mut store = self.diagnostics.borrow_mut();
        store.clear_source("rext-lint");
        for (id, handle) in ws.buffers.iter() {
            let entries = lint_buffer(*id, &handle.buffer);
            if !entries.is_empty() {
                let mut set = store.get(id).cloned().unwrap_or_default();
                set.merge(entries);
                store.set(*id, set);
            }
        }
    }

    pub fn problem_counts(&self) -> (usize, usize) {
        self.diagnostics.borrow().total_counts()
    }

    pub fn problem_items(&self) -> Vec<crate::panels::problems::ProblemItem> {
        let ws = self.ws.borrow();
        let store = self.diagnostics.borrow();
        store
            .all_entries()
            .into_iter()
            .map(|(id, e)| {
                let title = ws
                    .buffers
                    .get(&id)
                    .map(|h| h.buffer.title())
                    .unwrap_or_else(|| "?".into());
                crate::panels::problems::ProblemItem {
                    severity: e.diagnostic.severity,
                    message: e.diagnostic.message.clone(),
                    location: format!(
                        "{}:{}:{}",
                        title,
                        e.range.start.row + 1,
                        e.range.start.column + 1
                    ),
                    target: Some((id, e.range.start)),
                }
            })
            .collect()
    }

    pub fn jump_to(&self, id: rext_core::BufferId, point: rext_core::Point) {
        use rext_core::Selection;
        let mut ws = self.ws.borrow_mut();
        if let Some(idx) = ws.tab_order.iter().position(|t| t.buffer_id() == Some(id)) {
            ws.active = idx;
        }
        if let Some(h) = ws.active_mut() {
            h.selections
                .replace_all(&h.buffer, vec![Selection::caret(point)]);
            let vis = 40;
            let dp = h.display.point_to_display(&h.buffer, point);
            if dp.row < h.scroll_row {
                h.scroll_row = dp.row;
            } else if dp.row >= h.scroll_row + vis {
                h.scroll_row = dp.row + 1 - vis;
            }
        }
        drop(ws);
        self.bump();
    }

    pub fn jump_to_active(&self, point: rext_core::Point) {
        let id = self.ws.borrow().active_id();
        if let Some(id) = id {
            self.jump_to(id, point);
        }
    }
}
