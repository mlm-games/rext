use crate::buffer::{Buffer, BufferId, Point};
use crate::display_map::DisplayMap;
use crate::history::{Edit, History};
use crate::selection::{Selection, SelectionGoal, Selections};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct BufferHandle {
    pub buffer: Buffer,
    pub selections: Selections,
    pub history: History,
    /// First visible **display** row (soft-wrap aware; == buffer row when
    /// wrap is off).
    pub scroll_row: usize,
    pub goal_column: Option<usize>,
    pub display: DisplayMap,
}

impl BufferHandle {
    pub fn new(buffer: Buffer) -> Self {
        Self {
            buffer,
            selections: Selections::default(),
            history: History::default(),
            scroll_row: 0,
            goal_column: None,
            display: DisplayMap::default(),
        }
    }

    pub fn selection(&self) -> Selection {
        self.selections.primary()
    }

    pub fn head(&self) -> Point {
        self.selections.primary().head()
    }
}

#[derive(Clone, Debug)]
pub enum Cmd {
    Insert(String),
    Newline,
    Tab,
    Backspace,
    Delete,
    MoveLeft,
    MoveRight,
    MoveUp,
    MoveDown,
    MoveHome,
    MoveEnd,
    MoveDocStart,
    MoveDocEnd,
    MovePageUp(usize),
    MovePageDown(usize),
    SelectAll,
    Copy,
    Cut,
    Paste,
    MoveWordLeft,
    MoveWordRight,
    DeleteWordLeft,
    DeleteWordRight,
    ExpandSnippet(String),
    NextTabstop,
    PrevTabstop,
    Undo,
    Redo,
    Save,
    /// Click / programmatic caret.
    SetCaret {
        point: Point,
        extend: bool,
    },
    ScrollBy {
        rows: isize,
    },
}

pub struct Workspace {
    pub buffers: HashMap<BufferId, BufferHandle>,
    pub tab_order: Vec<EditorTab>,
    pub active: usize,
    pub root: PathBuf,
    pub status: String,
}

/// Editor tab (Zed pane `Item`): file buffers plus virtual diff/search
/// items. Virtual tabs carry no BufferHandle; their views derive from
/// git state each frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorTab {
    File(BufferId),
    /// Working-copy diff (Zed ProjectDiff/Uncommitted).
    Uncommitted,
    /// HEAD→index (Zed StagedDiff), index→workdir (Zed UnstagedDiff).
    Staged,
    Unstaged,
    /// Single-file working diff (Zed SoloDiffView).
    Solo(PathBuf),
    /// Past commit (Zed CommitView). Optional file filter (Zed file_filter).
    Commit {
        sha: String,
        file: Option<PathBuf>,
    },
    /// Stash entry (Zed CommitView with stash index).
    Stash {
        index: usize,
        file: Option<PathBuf>,
    },
    /// Project search results (Zed ProjectSearchView).
    Search(String),
}

impl EditorTab {
    pub fn title(&self, ws: &Workspace) -> String {
        match self {
            EditorTab::File(id) => ws
                .buffers
                .get(id)
                .map(|h| h.buffer.title())
                .unwrap_or_else(|| "untitled".into()),
            EditorTab::Uncommitted => "Uncommitted Changes".into(),
            EditorTab::Staged => "Staged Changes".into(),
            EditorTab::Unstaged => "Unstaged Changes".into(),
            EditorTab::Solo(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "diff".into()),
            EditorTab::Commit { sha, .. } => {
                format!("{}…", sha.chars().take(7).collect::<String>())
            }
            EditorTab::Stash { index, .. } => format!("stash@{{{index}}}"),
            EditorTab::Search(q) => format!("Search: {q}"),
        }
    }

    pub fn buffer_id(&self) -> Option<BufferId> {
        match self {
            EditorTab::File(id) => Some(*id),
            _ => None,
        }
    }
}

impl Workspace {
    pub fn new(root: PathBuf, initial: Option<PathBuf>) -> Self {
        let mut ws = Self {
            buffers: HashMap::new(),
            tab_order: vec![],
            active: 0,
            root,
            status: "ready".into(),
        };
        if let Some(p) = initial {
            let _ = ws.open_path(&p);
        }
        if ws.tab_order.is_empty() {
            ws.open_buffer(Buffer::from_str(WELCOME));
        }
        ws
    }

    pub fn active_id(&self) -> Option<BufferId> {
        self.active_tab()?.buffer_id()
    }

    pub fn active_tab(&self) -> Option<&EditorTab> {
        self.tab_order.get(self.active)
    }

    pub fn active_mut(&mut self) -> Option<&mut BufferHandle> {
        let id = self.active_id()?;
        self.buffers.get_mut(&id)
    }

    pub fn active(&self) -> Option<&BufferHandle> {
        let id = self.active_id()?;
        self.buffers.get(&id)
    }

    pub fn open_buffer(&mut self, buffer: Buffer) -> BufferId {
        let id = buffer.id;
        // Reuse an existing File tab for the same buffer id.
        if !self.tab_order.iter().any(|t| t.buffer_id() == Some(id)) {
            self.buffers.insert(id, BufferHandle::new(buffer));
            self.tab_order.push(EditorTab::File(id));
        } else {
            self.buffers.insert(id, BufferHandle::new(buffer));
        }
        self.active = self
            .tab_order
            .iter()
            .position(|t| t.buffer_id() == Some(id))
            .unwrap_or(0);
        id
    }

    pub fn open_path(&mut self, path: &Path) -> anyhow::Result<BufferId> {
        if let Some((i, id)) = self
            .tab_order
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.buffer_id().map(|id| (i, id)))
            .find(|(_, id)| self.buffers.get(id).and_then(|h| h.buffer.path()) == Some(path))
        {
            self.active = i;
            return Ok(id);
        }
        let b = Buffer::open(path)?;
        Ok(self.open_buffer(b))
    }

    /// Open or focus a virtual tab (Zed `open_or_focus` / `deploy_at`):
    /// existing tab with the same key is focused, else pushed.
    pub fn open_virtual(&mut self, tab: EditorTab) {
        if let Some(i) = self.tab_order.iter().position(|t| t == &tab) {
            self.active = i;
            return;
        }
        self.tab_order.push(tab);
        self.active = self.tab_order.len() - 1;
    }

    pub fn close_tab(&mut self, idx: usize) {
        if self.tab_order.len() <= 1 {
            return;
        }
        if idx >= self.tab_order.len() {
            return;
        }
        let tab = self.tab_order.remove(idx);
        if let EditorTab::File(id) = tab {
            // Drop the buffer only when no other File tab references it.
            if !self.tab_order.iter().any(|t| t.buffer_id() == Some(id)) {
                self.buffers.remove(&id);
            }
        }
        if self.active >= self.tab_order.len() {
            self.active = self.tab_order.len().saturating_sub(1);
        } else if idx < self.active {
            self.active -= 1;
        }
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx < self.tab_order.len() {
            self.active = idx;
        }
    }

    /// `extend` = shift for movement commands.
    pub fn exec(&mut self, cmd: Cmd, extend: bool) -> bool {
        match cmd {
            Cmd::Save => {
                if let Some(h) = self.active_mut() {
                    match h.buffer.save() {
                        Ok(()) => self.status = "saved".into(),
                        Err(e) => self.status = format!("save: {e}"),
                    }
                    return true;
                }
                false
            }
            Cmd::ScrollBy { rows } => {
                if let Some(h) = self.active_mut() {
                    let max = h.display.display_row_count(&h.buffer).saturating_sub(1);
                    h.scroll_row = (h.scroll_row as isize + rows).clamp(0, max as isize) as usize;
                    return true;
                }
                false
            }
            Cmd::SetCaret { point, extend } => {
                if let Some(h) = self.active_mut() {
                    h.history.seal();
                    let point = clamp_point(&h.buffer, point);
                    if extend {
                        h.selections
                            .primary_mut()
                            .set_head(point, SelectionGoal::None);
                    } else {
                        h.selections
                            .replace_all(&h.buffer, vec![Selection::caret(point)]);
                    }
                    h.goal_column = None;
                    ensure_visible(h, 40);
                    return true;
                }
                false
            }
            other => {
                let Some(h) = self.active_mut() else {
                    return false;
                };
                exec_on_handle(h, other, extend)
            }
        }
    }

    /// Run a command against a specific buffer (not the active tab).
    /// Used by the diff view: edits land in the real file buffer.
    pub fn exec_on_buffer(&mut self, id: crate::buffer::BufferId, cmd: Cmd, extend: bool) -> bool {
        match cmd {
            Cmd::Save => {
                if let Some(h) = self.buffers.get_mut(&id) {
                    match h.buffer.save() {
                        Ok(()) => self.status = "saved".into(),
                        Err(e) => self.status = format!("save: {e}"),
                    }
                    return true;
                }
                false
            }
            Cmd::ScrollBy { rows } => {
                if let Some(h) = self.buffers.get_mut(&id) {
                    let max = h.display.display_row_count(&h.buffer).saturating_sub(1);
                    h.scroll_row = (h.scroll_row as isize + rows).clamp(0, max as isize) as usize;
                    return true;
                }
                false
            }
            Cmd::SetCaret { point, extend } => {
                if let Some(h) = self.buffers.get_mut(&id) {
                    h.history.seal();
                    let point = clamp_point(&h.buffer, point);
                    if extend {
                        h.selections
                            .primary_mut()
                            .set_head(point, SelectionGoal::None);
                    } else {
                        h.selections
                            .replace_all(&h.buffer, vec![Selection::caret(point)]);
                    }
                    h.goal_column = None;
                    ensure_visible(h, 40);
                    return true;
                }
                false
            }
            other => {
                let Some(h) = self.buffers.get_mut(&id) else {
                    return false;
                };
                exec_on_handle(h, other, extend)
            }
        }
    }
}

fn exec_on_handle(h: &mut BufferHandle, cmd: Cmd, extend: bool) -> bool {
    use Cmd::*;
    match cmd {
        Insert(s) => replace_sel(h, &s, "type"),
        Newline => replace_sel(h, "\n", "newline"),
        Tab => replace_sel(h, "    ", "type"),
        Backspace => {
            if h.selections.all().iter().any(|s| !s.is_empty()) {
                replace_sel(h, "", "delete");
            } else {
                let head = h.head();
                let off = h.buffer.offset_of(head);
                if off == 0 {
                    return false;
                }
                h.history.begin("backspace", head);
                let text = h.buffer.slice_chars(off - 1, off);
                h.history
                    .apply(&mut h.buffer, Edit::Delete { at: off - 1, text });
                let np = h.buffer.point_of(off - 1);
                h.selections
                    .replace_all(&h.buffer, vec![Selection::caret(np)]);
                h.history.commit(np);
                h.goal_column = None;
            }
        }
        Delete => {
            if h.selections.all().iter().any(|s| !s.is_empty()) {
                replace_sel(h, "", "delete");
            } else {
                let head = h.head();
                let off = h.buffer.offset_of(head);
                if off >= h.buffer.len_chars() {
                    return false;
                }
                h.history.begin("delete", head);
                let text = h.buffer.slice_chars(off, off + 1);
                h.history
                    .apply(&mut h.buffer, Edit::Delete { at: off, text });
                h.history.commit(head);
                h.goal_column = None;
            }
        }
        MoveLeft | MoveRight | MoveUp | MoveDown | MoveHome | MoveEnd | MoveDocStart
        | MoveDocEnd | MovePageUp(_) | MovePageDown(_) | MoveWordLeft | MoveWordRight => {
            h.history.seal();
            let ids: Vec<usize> = h.selections.all().iter().map(|s| s.id).collect();
            let primary_id = h.selections.primary().id;
            if !extend {
                // Non-extend motion keeps primary only.
                let head = h.head();
                h.selections
                    .replace_all(&h.buffer, vec![Selection::caret(head)]);
                let target = motion_target(h, &cmd, head);
                h.selections
                    .primary_mut()
                    .collapse_to(target, SelectionGoal::None);
                if matches!(cmd, MoveUp | MoveDown | MovePageUp(_) | MovePageDown(_)) {
                    // keep sticky goal
                } else {
                    h.goal_column = None;
                }
            } else {
                for id in ids {
                    let cur = h
                        .selections
                        .all()
                        .into_iter()
                        .find(|s| s.id == id)
                        .map(|s| s.head())
                        .unwrap_or_else(|| h.head());
                    let target = motion_target(h, &cmd, cur);
                    if let Some(slot) = h.selections.iter_mut().find(|s| s.id == id) {
                        slot.set_head(target, SelectionGoal::None);
                    }
                }
                let _ = primary_id;
                if !matches!(cmd, MoveUp | MoveDown | MovePageUp(_) | MovePageDown(_)) {
                    h.goal_column = None;
                }
            }
        }
        DeleteWordLeft => {
            if h.selections.all().iter().any(|s| !s.is_empty()) {
                replace_sel(h, "", "delete-word");
            } else {
                let head = h.head();
                let off = h.buffer.offset_of(head);
                let start = word_start_before(h, off);
                if start == off {
                    return false;
                }
                delete_range(h, start, off, "delete-word");
            }
        }
        DeleteWordRight => {
            if h.selections.all().iter().any(|s| !s.is_empty()) {
                replace_sel(h, "", "delete-word");
            } else {
                let head = h.head();
                let off = h.buffer.offset_of(head);
                let end = word_end_after(h, off);
                if end == off {
                    return false;
                }
                delete_range(h, off, end, "delete-word");
            }
        }
        Copy | Cut | Paste => {
            // UI layer handles the clipboard IO via `repose_core::clipboard`
            // (needs the platform-registered fns); reaching here means the
            // UI forgot to intercept. No-op rather than silently dropping.
            return false;
        }
        SelectAll => {
            h.history.seal();
            let end = h.buffer.point_of(h.buffer.len_chars());
            let mut sel = Selection::caret(Point::default());
            sel.set_head(end, SelectionGoal::None);
            h.selections.replace_all(&h.buffer, vec![sel]);
        }
        ExpandSnippet(source) => {
            expand_snippet(h, &source);
        }
        NextTabstop | PrevTabstop => {
            cycle_tabstop(h, matches!(cmd, NextTabstop));
        }
        Undo => {
            if let Some(c) = h.history.undo(&mut h.buffer) {
                h.buffer.sync_dirty();
                h.selections
                    .replace_all(&h.buffer, vec![Selection::caret(c)]);
            } else {
                return false;
            }
        }
        Redo => {
            if let Some(c) = h.history.redo(&mut h.buffer) {
                h.buffer.sync_dirty();
                h.selections
                    .replace_all(&h.buffer, vec![Selection::caret(c)]);
            } else {
                return false;
            }
        }
        _ => return false,
    }
    ensure_visible(h, 40);
    true
}

fn replace_sel(h: &mut BufferHandle, s: &str, label: &'static str) {
    let primary = h.selections.primary();
    h.history.begin(label, primary.head());
    // Delete every non-empty selection range, highest offsets first so
    // earlier offsets stay valid.
    let mut ranges = h.selections.ranges(&h.buffer);
    ranges.sort_by(|a, b| b.0.cmp(&a.0));
    let mut caret_at: Option<usize> = None;
    for (a, b) in ranges {
        if a == b {
            caret_at = Some(a);
            continue;
        }
        let text = h.buffer.slice_chars(a, b);
        h.history.apply(&mut h.buffer, Edit::Delete { at: a, text });
        caret_at = Some(a);
    }
    let base = caret_at.unwrap_or_else(|| h.buffer.offset_of(primary.head()));
    if !s.is_empty() {
        // Insert at primary caret only (multi-cursor insert fans out later).
        h.history.apply(
            &mut h.buffer,
            Edit::Insert {
                at: base,
                text: s.to_string(),
            },
        );
        let np = h.buffer.point_of(base + s.chars().count());
        h.selections
            .replace_all(&h.buffer, vec![Selection::caret(np)]);
        h.history.commit(np);
    } else {
        let np = h.buffer.point_of(base);
        h.selections
            .replace_all(&h.buffer, vec![Selection::caret(np)]);
        h.history.commit(np);
    }
    h.goal_column = None;
}

fn delete_range(h: &mut BufferHandle, start: usize, end: usize, label: &'static str) {
    if start == end {
        return;
    }
    let head = h.head();
    h.history.begin(label, head);
    let text = h.buffer.slice_chars(start, end);
    h.history
        .apply(&mut h.buffer, Edit::Delete { at: start, text });
    let np = h.buffer.point_of(start);
    h.selections
        .replace_all(&h.buffer, vec![Selection::caret(np)]);
    h.history.commit(np);
    h.goal_column = None;
}

fn expand_snippet(h: &mut BufferHandle, source: &str) {
    use crate::snippet::Snippet;
    let Ok(snippet) = Snippet::parse(source) else {
        return;
    };
    let primary = h.selections.primary();
    h.history.begin("snippet", primary.head());
    let (a, b) = primary.range_offsets(&h.buffer);
    if a != b {
        let text = h.buffer.slice_chars(a, b);
        h.history.apply(&mut h.buffer, Edit::Delete { at: a, text });
    }
    let at = a.min(b);
    h.history.apply(
        &mut h.buffer,
        Edit::Insert {
            at,
            text: snippet.text.clone(),
        },
    );
    let tab_sels: Vec<Selection> = snippet
        .tabstops
        .iter()
        .filter_map(|ts| {
            ts.ranges.first().map(|r| {
                let s = h.buffer.point_of(at + r.start.max(0) as usize);
                let e = h.buffer.point_of(at + r.end.max(0) as usize);
                let mut sel = Selection::caret(s);
                sel.set_head(e, SelectionGoal::None);
                sel
            })
        })
        .collect();
    if tab_sels.is_empty() {
        let np = h.buffer.point_of(at + snippet.text.chars().count());
        h.selections
            .replace_all(&h.buffer, vec![Selection::caret(np)]);
        h.history.commit(np);
    } else {
        // Tab order [$1, $2, …, $0]; primary() is disjoint.last(), so rotate
        // left once: [$2, …, $0, $1] puts $1 last = primary.
        let mut ordered = tab_sels;
        ordered.rotate_left(1);
        let first_head = ordered.last().map(|s| s.head()).unwrap();
        h.selections.replace_all_no_merge(ordered);
        h.history.commit(first_head);
    }
    h.goal_column = None;
}

fn cycle_tabstop(h: &mut BufferHandle, forward: bool) {
    let all = h.selections.all();
    if all.len() < 2 {
        return;
    }
    // Primary is last; forward Tab rotates left ($2 becomes primary),
    // backward rotates right. Wraps naturally.
    let mut ordered = all;
    if forward {
        ordered.rotate_left(1);
    } else {
        ordered.rotate_right(1);
    }
    h.selections.replace_all_no_merge(ordered);
}

fn motion_target(h: &BufferHandle, cmd: &Cmd, from: Point) -> Point {
    match cmd {
        Cmd::MoveLeft => {
            let o = h.buffer.offset_of(from);
            h.buffer.point_of(o.saturating_sub(1))
        }
        Cmd::MoveRight => {
            let o = h.buffer.offset_of(from);
            h.buffer.point_of((o + 1).min(h.buffer.len_chars()))
        }
        Cmd::MoveWordLeft => {
            let o = h.buffer.offset_of(from);
            h.buffer.point_of(word_start_before(h, o))
        }
        Cmd::MoveWordRight => {
            let o = h.buffer.offset_of(from);
            h.buffer.point_of(word_end_after(h, o))
        }
        Cmd::MoveUp | Cmd::MoveDown | Cmd::MovePageUp(_) | Cmd::MovePageDown(_) => {
            let delta: isize = match cmd {
                Cmd::MoveUp => -1,
                Cmd::MoveDown => 1,
                Cmd::MovePageUp(n) => -(*n as isize),
                Cmd::MovePageDown(n) => *n as isize,
                _ => 0,
            };
            let goal = h.goal_column.unwrap_or(from.column);
            let max = h.buffer.len_lines().saturating_sub(1) as isize;
            let row = (from.row as isize + delta).clamp(0, max) as usize;
            Point {
                row,
                column: goal.min(h.buffer.line_len(row)),
            }
        }
        Cmd::MoveHome => Point {
            row: from.row,
            column: 0,
        },
        Cmd::MoveEnd => Point {
            row: from.row,
            column: h.buffer.line_len(from.row),
        },
        Cmd::MoveDocStart => Point::default(),
        Cmd::MoveDocEnd => h.buffer.point_of(h.buffer.len_chars()),
        _ => from,
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Char offset of the start of the word (or whitespace run) before `off`.
/// Mirrors `word_range` grapheme semantics from repose's textfield.
fn word_start_before(h: &BufferHandle, off: usize) -> usize {
    let total = h.buffer.len_chars();
    let off = off.min(total);
    if off == 0 {
        return 0;
    }
    let text = h.buffer.slice_chars(0, off);
    let chars: Vec<char> = text.chars().collect();
    let mut i = chars.len();
    // skip one class run of separators first (so Ctrl+Left from mid-word
    // jumps to word start, from word start jumps over whitespace to prev word)
    let mut skipped_newline = false;
    while i > 0 {
        let c = chars[i - 1];
        if c == '\n' {
            if skipped_newline {
                break;
            }
            skipped_newline = true;
            i -= 1;
            break;
        }
        if is_word_char(c) {
            break;
        }
        i -= 1;
    }
    let in_word = i > 0 && is_word_char(chars[i - 1]);
    while i > 0 {
        let c = chars[i - 1];
        if c == '\n' || is_word_char(c) != in_word {
            break;
        }
        i -= 1;
    }
    // map back: chars[..i] length in chars == char offset since slice started at 0
    i
}

/// Char offset of the end of the word (or whitespace run) after `off`.
fn word_end_after(h: &BufferHandle, off: usize) -> usize {
    let total = h.buffer.len_chars();
    let off = off.min(total);
    if off >= total {
        return total;
    }
    let text = h.buffer.slice_chars(off, total);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut skipped_newline = false;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            if skipped_newline {
                break;
            }
            skipped_newline = true;
            i += 1;
            break;
        }
        if is_word_char(c) {
            break;
        }
        i += 1;
    }
    let in_word = i < chars.len() && is_word_char(chars[i]);
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' || is_word_char(c) != in_word {
            break;
        }
        i += 1;
    }
    off + i
}

fn clamp_point(buf: &Buffer, p: Point) -> Point {
    clamp_point_pub(buf, p)
}

pub fn clamp_point_pub(buf: &Buffer, p: Point) -> Point {
    let row = p.row.min(buf.len_lines().saturating_sub(1));
    Point {
        row,
        column: p.column.min(buf.line_len(row)),
    }
}

fn ensure_visible(h: &mut BufferHandle, vis: usize) {
    let vis = vis.max(1);
    let dp = h.display.point_to_display(&h.buffer, h.head());
    if dp.row < h.scroll_row {
        h.scroll_row = dp.row;
    } else if dp.row >= h.scroll_row + vis {
        h.scroll_row = dp.row + 1 - vis;
    }
}

const WELCOME: &str = "\
// rext (dogfood for text-perf., currently zed-like)
//
// Ctrl+P  command palette
// Ctrl+S  save · Ctrl+Z / Ctrl+Shift+Z undo/redo
// Ctrl+A  select all
// Click tree to open · drag dock tabs to split

fn main() {
    println!(\"hello, repose\");
}
";

#[cfg(test)]
mod tests {
    use super::*;

    fn ws_with(text: &str) -> Workspace {
        let mut ws = Workspace::new(PathBuf::from("/tmp"), None);
        ws.tab_order.clear();
        ws.buffers.clear();
        ws.open_buffer(Buffer::from_str(text));
        ws
    }

    #[test]
    fn virtual_tabs_open_focus_close() {
        let mut ws = ws_with("hello");
        ws.open_virtual(EditorTab::Uncommitted);
        assert_eq!(ws.tab_order.len(), 2);
        assert_eq!(ws.active_tab(), Some(&EditorTab::Uncommitted));
        // Re-open focuses instead of duplicating.
        ws.open_virtual(EditorTab::Uncommitted);
        assert_eq!(ws.tab_order.len(), 2);
        ws.open_virtual(EditorTab::Commit {
            sha: "abc123".into(),
            file: None,
        });
        assert_eq!(ws.tab_order.len(), 3);
        // Closing a virtual tab keeps buffers; active tab is Commit.
        ws.select_tab(1);
        ws.close_tab(1);
        assert_eq!(ws.tab_order.len(), 2);
        assert_eq!(
            ws.active_tab(),
            Some(&EditorTab::Commit {
                sha: "abc123".into(),
                file: None
            })
        );
        assert!(ws.buffers.values().any(|h| h.buffer.line(0) == "hello"));
    }

    #[test]
    fn undo_to_save_clears_dirty() {
        let dir = std::env::temp_dir().join(format!("rext-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let mut ws = Workspace::new(dir.clone(), None);
        ws.tab_order.clear();
        ws.buffers.clear();
        let id = ws.open_buffer(crate::buffer::Buffer::open(&path).unwrap());
        assert!(!ws.buffers.get(&id).unwrap().buffer.dirty());
        ws.exec_on_buffer(id, Cmd::Insert("BETA".into()), false);
        assert!(ws.buffers.get(&id).unwrap().buffer.dirty());
        ws.exec_on_buffer(id, Cmd::Undo, false);
        assert!(!ws.buffers.get(&id).unwrap().buffer.dirty());
        ws.exec_on_buffer(id, Cmd::Redo, false);
        assert!(ws.buffers.get(&id).unwrap().buffer.dirty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_move_and_delete() {
        let mut ws = ws_with("hello world  foo");
        // fresh caret is at 0,0 → jump to end first
        ws.exec(Cmd::MoveDocEnd, false);
        // caret at end → Ctrl+Left lands on "foo" start (13)
        ws.exec(Cmd::MoveWordLeft, false);
        assert_eq!(ws.active().unwrap().head().column, 13);
        // again → "world" start (6)
        ws.exec(Cmd::MoveWordLeft, false);
        assert_eq!(ws.active().unwrap().head().column, 6);
        // Ctrl+Right from 6 → end of "world" (11)
        ws.exec(Cmd::MoveWordRight, false);
        assert_eq!(ws.active().unwrap().head().column, 11);
        // Ctrl+Backspace deletes "world"
        ws.exec(Cmd::DeleteWordLeft, false);
        assert_eq!(ws.active().unwrap().buffer.line(0), "hello   foo");
        // undo restores
        ws.exec(Cmd::Undo, false);
        assert_eq!(ws.active().unwrap().buffer.line(0), "hello world  foo");
    }

    #[test]
    fn copy_cut_paste_cmds_exist() {
        // Clipboard IO itself is platform-backed (tested manually); here we
        // assert the commands route without panicking on empty selection.
        let mut ws = ws_with("abc");
        ws.exec(Cmd::Copy, false);
        ws.exec(Cmd::Cut, false);
        // Cut with empty selection is a no-op returning false internally.
        assert_eq!(ws.active().unwrap().buffer.line(0), "abc");
    }

    #[test]
    fn snippet_expand_and_tab_cycle() {
        let mut ws = ws_with("");
        ws.exec(Cmd::ExpandSnippet("fn $1($2) {\n\t$0\n}".into()), false);
        let h = ws.active().unwrap();
        assert_eq!(h.buffer.line(0), "fn () {");
        assert_eq!(h.selections.count(), 3);
        let first = h.selections.primary().head();
        assert_eq!(first, Point { row: 0, column: 3 });
        ws.exec(Cmd::NextTabstop, false);
        let h = ws.active().unwrap();
        let primary = h.selections.primary();
        assert_eq!(primary.head(), Point { row: 0, column: 4 });
        ws.exec(Cmd::NextTabstop, false);
        let h = ws.active().unwrap();
        let primary = h.selections.primary();
        assert_eq!(primary.head(), Point { row: 1, column: 1 });
        let _ = first;
    }

    #[test]
    fn selections_merge_on_overlap() {
        use crate::selection::{Selection, Selections};
        let buf = Buffer::from_str("hello world");
        let mut sels = Selections::default();
        let a = Selection {
            id: 100,
            start: Point { row: 0, column: 0 },
            end: Point { row: 0, column: 5 },
            reversed: false,
            goal: crate::selection::SelectionGoal::None,
        };
        let b = Selection {
            id: 101,
            start: Point { row: 0, column: 3 },
            end: Point { row: 0, column: 8 },
            reversed: false,
            goal: crate::selection::SelectionGoal::None,
        };
        sels.replace_all(&buf, vec![a]);
        assert_eq!(sels.count(), 1);
        sels.add(&buf, b);
        assert_eq!(sels.count(), 1);
        assert_eq!(sels.primary().range_offsets(&buf), (0, 8));
    }

    #[test]
    fn cursor_at_boundary_merges() {
        use crate::selection::{Selection, Selections};
        let buf = Buffer::from_str("hello world");
        let mut sels = Selections::default();
        let range = Selection {
            id: 100,
            start: Point { row: 0, column: 0 },
            end: Point { row: 0, column: 5 },
            reversed: false,
            goal: crate::selection::SelectionGoal::None,
        };
        sels.replace_all(&buf, vec![range]);
        sels.add(&buf, Selection::caret(Point { row: 0, column: 5 }));
        assert_eq!(sels.count(), 1);
    }

    #[test]
    fn disjoint_cursors_stay_separate() {
        use crate::selection::{Selection, Selections};
        let buf = Buffer::from_str("hello world");
        let mut sels = Selections::default();
        sels.replace_all(
            &buf,
            vec![
                Selection::caret(Point { row: 0, column: 0 }),
                Selection::caret(Point { row: 0, column: 6 }),
            ],
        );
        assert_eq!(sels.count(), 2);
    }

    #[test]
    fn reversed_head_tail() {
        use crate::selection::Selection;
        let mut s = Selection::caret(Point { row: 0, column: 5 });
        s.set_head(
            Point { row: 0, column: 2 },
            crate::selection::SelectionGoal::None,
        );
        assert!(s.reversed);
        assert_eq!(s.head(), Point { row: 0, column: 2 });
        assert_eq!(s.tail(), Point { row: 0, column: 5 });
        s.set_head(
            Point { row: 0, column: 7 },
            crate::selection::SelectionGoal::None,
        );
        assert!(!s.reversed);
        assert_eq!(s.head(), Point { row: 0, column: 7 });
    }
}
