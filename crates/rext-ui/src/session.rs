use rext_core::{BufferId, BufferSnapshot, Cmd, DiagnosticsStore, DiffStore, IgnoreStack, LspManager, ResolvedTask, SyntaxRegistry, TaskContext, TaskInventory, Workspace, WorktreeWatcher};
use repose_core::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub type SessionRef = Rc<Session>;

pub struct Session {
    pub ws: RefCell<Workspace>,
    pub rev: Mutable<u64>,
    pub palette_open: Mutable<bool>,
    pub palette_query: Mutable<String>,
    pub palette_sel: Mutable<usize>,
    pub palette_search_mode: Mutable<bool>,
    pub diff_focus_requested: Mutable<bool>,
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
    watcher: RefCell<Option<WorktreeWatcher>>,
    ignore: RefCell<IgnoreStack>,
    syntax_cache: RefCell<HashMap<BufferId, (u64, Vec<(std::ops::Range<usize>, rext_core::Scope)>)>>,
    bracket_cache: RefCell<HashMap<BufferId, (u64, Vec<(std::ops::Range<usize>, std::ops::Range<usize>, usize)>)>>,
}

#[derive(Clone, Debug)]
pub struct TreeEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
}

impl Session {
    pub fn bump(&self) {
        self.rev.update(|r| *r = r.wrapping_add(1));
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
                    let Some(rep) =
                        query.replacement_for(&line, r.clone(), &replacement)
                    else {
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
                h.history.apply(&mut h.buffer, Edit::Delete { at: *s, text: old });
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
                    h.history.apply(&mut h.buffer, Edit::Delete { at: a, text: t });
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
                    if lsp.is_open(p) { None } else { Some((*id, lang)) }
                })
                .collect()
        };
        for (id, lang) in unopened {
            let ws = self.ws.borrow();
            let Some(h) = ws.buffers.get(&id) else { continue };
            let _ = self.lsp.borrow_mut().did_open(id, &h.buffer, lang, &root);
        }
        let lookup: std::collections::HashMap<BufferId, BufferSnapshot> = {
            let ws = self.ws.borrow();
            ws.buffers
                .iter()
                .filter_map(|(id, h)| {
                    let p = h.buffer.path()?;
                    let lang = self.lang_of(p)?;
                    Some((*id, BufferSnapshot::of(*id, &h.buffer, &self.server_name_for(lang))))
                })
                .collect()
        };
        self.lsp.borrow().apply_pending(&mut self.diagnostics.borrow_mut(), &lookup);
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
        }
    }

    pub fn open_split_diff(&self) {
        self.refresh_diffs();
        self.diff_focus_requested.set(true);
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

fn list_dir_filtered(dir: &Path, depth: usize, stack: &IgnoreStack) -> Vec<TreeEntry> {    let Ok(rd) = std::fs::read_dir(dir) else {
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
        Session {
            rev: Mutable::new(0u64),
            palette_open: Mutable::new(false),
            palette_query: Mutable::new(String::new()),
            palette_sel: Mutable::new(0usize),
            palette_search_mode: Mutable::new(false),
            diff_focus_requested: Mutable::new(false),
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

    pub fn task_context(&self) -> TaskContext {
        use rext_core::VariableName;
        let ws = self.ws.borrow();
        let mut cx = TaskContext::default();
        cx.vars.insert(
            VariableName::WorktreeRoot,
            ws.root.display().to_string(),
        );
        if let Some(h) = ws.active() {
            if let Some(p) = h.buffer.path() {
                cx.vars.insert(VariableName::File, p.display().to_string());
                if let Ok(rel) = p.strip_prefix(&ws.root) {
                    cx.vars.insert(
                        VariableName::RelativeFile,
                        rel.display().to_string(),
                    );
                    if let Some(parent) = rel.parent() {
                        cx.vars.insert(
                            VariableName::RelativeDir,
                            parent.display().to_string(),
                        );
                    }
                }
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    cx.vars.insert(VariableName::Filename, name.to_string());
                    cx.vars.insert(
                        VariableName::Stem,
                        name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string(),
                    );
                }
                if let Some(dir) = p.parent() {
                    cx.vars.insert(
                        VariableName::Dirname,
                        dir.display().to_string(),
                    );
                }
            }
            let (a, b) = h.selections.primary().range_offsets(&h.buffer);
            if a != b {
                cx.vars.insert(
                    VariableName::SelectedText,
                    h.buffer.slice_chars(a, b),
                );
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
        let resolved: ResolvedTask =
            self.tasks.borrow_mut().schedule(&template, &root, &cx);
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
        if let Some(idx) = ws.tab_order.iter().position(|b| *b == id) {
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
