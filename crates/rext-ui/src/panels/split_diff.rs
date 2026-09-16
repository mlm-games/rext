#![allow(non_snake_case)]
//! Unified diff viewer, fully editable like Zed's `ProjectDiff` /
//! `UnstagedDiff`:
//!
//! - one section per changed file (Zed `DiffMultibuffer` excerpts), each
//!   hunk with ±3 context lines (Zed `build_excerpt_ranges`);
//! - unchanged gaps collapse into click-to-expand rows (Zed `ExpandExcerpt`,
//!   Shift+Enter expands the gap at the caret);
//! - the working-copy side is editable: caret/selection paint on Add/Same
//!   rows, typing routes into the real file buffer at the mapped row
//!   (Zed `MultiBuffer::edit` → same `Entity<Buffer>`), deleted (base-only)
//!   rows are read-only (Zed non-main `DeletedHunk` regions are no-ops);
//! - word-level highlights inside Modified hunks (Zed `word_diff_ranges`,
//!   0.35 / 0.80 alpha washes);
//! - per-hunk controls: stage / unstage / restore + prev/next arrows
//!   (Zed `render_diff_hunk_controls`, `stage_or_unstage_diff_hunks`);
//! - hunk navigation: F8 / Shift+F8 with wrap-around, centered
//!   (Zed `go_to_hunk_before_or_after_position`);
//! - hunk keys: Alt+Y stage+next, Alt+Shift+Y unstage+next,
//!   Ctrl+Alt+Y toggle, Ctrl+K Ctrl+R restore (Zed `GitDiff` keymap);
//! - clicking a file header opens that file in the editor.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use rext_core::{Cmd, Point};
use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::*;

use crate::chrome::{layout::*, zed_chrome};
use crate::keymap::{self, AppAction};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;
use crate::symbols::tip_box;

const CTX: usize = 3;

#[derive(Clone)]
enum DiffRow {
    Same { text: String, work_row: usize, base_row: usize },
    Del { text: String, hunk: usize, base_row: usize },
    Add { text: String, work_row: usize },
    Gap { hidden: Vec<(String, usize, usize)> },
}

struct FileDiff {
    path: PathBuf,
    rows: Vec<DiffRow>,
    /// Hunk index per Del/Add row position (parallel to rows).
    hunks: Vec<rext_core::DiffHunk>,
    staged: Vec<bool>,
}

fn file_diff(root: &std::path::Path, rel: &PathBuf) -> FileDiff {
    let mut rows: Vec<DiffRow> = Vec::new();
    let (hunks, staged, base, work) = match rext_core::git::hunk_view(root, rel) {
        Some(view) => (view.hunks.hunks, view.staged, view.base_lines, view.work_lines),
        None => {
            return FileDiff { path: rel.clone(), rows, hunks: Vec::new(), staged: Vec::new() };
        }
    };
    let mut order: Vec<usize> = (0..hunks.len()).collect();
    order.sort_by_key(|&i| hunks[i].buffer_rows.start);
    let mut work_cur = 0usize;
    let mut base_cur = 0usize;
    for &hi in &order {
        let hunk = &hunks[hi];
        let same_work = work_cur..hunk.buffer_rows.start.min(work.len());
        let same_list: Vec<(String, usize, usize)> = same_work
            .filter_map(|r| {
                work.get(r).cloned().map(|t| {
                    let b = base_cur + (r - work_cur);
                    (t, r, b)
                })
            })
            .collect();
        if same_list.len() > 2 * CTX {
            for (t, r, b) in same_list.iter().take(CTX) {
                rows.push(DiffRow::Same { text: t.clone(), work_row: *r, base_row: *b });
            }
            rows.push(DiffRow::Gap {
                hidden: same_list
                    .iter()
                    .skip(CTX)
                    .take(same_list.len().saturating_sub(2 * CTX))
                    .cloned()
                    .collect(),
            });
            for (t, r, b) in same_list.iter().skip(same_list.len().saturating_sub(CTX)) {
                rows.push(DiffRow::Same { text: t.clone(), work_row: *r, base_row: *b });
            }
        } else {
            for (t, r, b) in same_list {
                rows.push(DiffRow::Same { text: t, work_row: r, base_row: b });
            }
        }
        work_cur = hunk.buffer_rows.end;
        base_cur = hunk.base_rows.end;
        for r in hunk.base_rows.clone() {
            if let Some(l) = base.get(r) {
                rows.push(DiffRow::Del { text: l.clone(), hunk: hi, base_row: r });
            }
        }
        for r in hunk.buffer_rows.clone() {
            if let Some(l) = work.get(r) {
                rows.push(DiffRow::Add { text: l.clone(), work_row: r });
            }
        }
    }
    let base0 = base_cur;
    let tail: Vec<(String, usize, usize)> = work
        .iter()
        .enumerate()
        .skip(work_cur)
        .map(|(r, t)| (t.clone(), r, base0 + (r - work_cur)))
        .collect();
    if tail.len() > CTX {
        for (t, r, b) in tail.iter().take(CTX) {
            rows.push(DiffRow::Same { text: t.clone(), work_row: *r, base_row: *b });
        }
        rows.push(DiffRow::Gap { hidden: tail.iter().skip(CTX).cloned().collect() });
    } else {
        for (t, r, b) in tail {
            rows.push(DiffRow::Same { text: t, work_row: r, base_row: b });
        }
    }
    // Fold the leading head: keep only trailing CTX context lines.
    let mut head_same = 0usize;
    for r in &rows {
        if matches!(r, DiffRow::Same { .. }) {
            head_same += 1;
        } else {
            break;
        }
    }
    if head_same > CTX {
        let rest: Vec<DiffRow> = rows.drain(head_same - CTX..).collect();
        let hidden: Vec<(String, usize, usize)> = rows
            .drain(..)
            .filter_map(|r| match r {
                DiffRow::Same { text, work_row, base_row } => Some((text, work_row, base_row)),
                _ => None,
            })
            .collect();
        let mut folded = Vec::new();
        if !hidden.is_empty() {
            folded.push(DiffRow::Gap { hidden });
        }
        folded.extend(rest);
        rows = folded;
    }
    FileDiff { path: rel.clone(), rows, hunks, staged }
}

fn collect(session: &SessionRef) -> Vec<FileDiff> {
    session.refresh_git();
    let root = session.ws.borrow().root.clone();
    let entries = session.git_entries.borrow().clone();
    let mut files: Vec<FileDiff> = Vec::new();
    for e in entries
        .iter()
        .filter(|e| e.staging.has_unstaged() || e.status.is_created())
    {
        let fd = file_diff(&root, &e.path);
        if fd.rows.iter().any(|r| matches!(r, DiffRow::Del { .. } | DiffRow::Add { .. })) {
            files.push(fd);
        }
    }
    files
}

/// Flat paint row with its source location.
#[derive(Clone)]
enum FlatRow {
    FileHeader(PathBuf),
    Same { text: String, file: usize, work_row: usize, base_row: usize },
    Del { text: String, file: usize, hunk: usize, base_row: usize },
    Add { text: String, file: usize, work_row: usize },
    Gap { file: usize, gap: usize, hidden: Vec<(String, usize, usize)> },
}

fn flatten(files: &[FileDiff], expanded: &HashSet<(PathBuf, usize)>) -> Vec<FlatRow> {
    let mut out = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        out.push(FlatRow::FileHeader(f.path.clone()));
        let mut gap_idx = 0usize;
        for r in &f.rows {
            match r {
                DiffRow::Gap { hidden } => {
                    if expanded.contains(&(f.path.clone(), gap_idx)) {
                        for (t, wr, br) in hidden {
                            out.push(FlatRow::Same { text: t.clone(), file: fi, work_row: *wr, base_row: *br });
                        }
                    } else {
                        out.push(FlatRow::Gap { file: fi, gap: gap_idx, hidden: hidden.clone() });
                    }
                    gap_idx += 1;
                }
                DiffRow::Same { text, work_row, base_row } => {
                    out.push(FlatRow::Same { text: text.clone(), file: fi, work_row: *work_row, base_row: *base_row })
                }
                DiffRow::Del { text, hunk, base_row } => {
                    out.push(FlatRow::Del { text: text.clone(), file: fi, hunk: *hunk, base_row: *base_row })
                }
                DiffRow::Add { text, work_row } => {
                    out.push(FlatRow::Add { text: text.clone(), file: fi, work_row: *work_row })
                }
            }
        }
    }
    out
}

/// Hunk index + file for the flat row (Del/Add rows carry it; Same rows
/// resolve via work_row → hunk containing it).
fn hunk_at(files: &[FileDiff], flat: &[FlatRow], row: usize) -> Option<(usize, usize)> {
    match flat.get(row)? {
        FlatRow::Del { file, hunk, .. } => Some((*file, *hunk)),
        FlatRow::Add { file, work_row, .. } => {
            files.get(*file)?.hunks.iter().position(|h| h.buffer_rows.contains(work_row)).map(|hi| (*file, hi))
        }
        FlatRow::Same { file, work_row, .. } => {
            files.get(*file)?.hunks.iter().position(|h| {
                h.buffer_rows.contains(work_row)
                    || (!h.buffer_rows.is_empty()
                        && *work_row >= h.buffer_rows.start.saturating_sub(CTX)
                        && *work_row < h.buffer_rows.end + CTX)
            }).map(|hi| (*file, hi))
        }
        _ => None,
    }
}

pub fn SplitDiffPanel(session: SessionRef) -> View {
    let th = theme();
    let chrome = zed_chrome();
    session.refresh_diffs();
    let files = Rc::new(collect(&session));
    if files.is_empty() {
        return Column(Modifier::new()
            .fill_max_size()
            .background(th.surface_container_low))
        .child(
            Box(Modifier::new().fill_max_size().padding(Dp(16.0))).child(
                Text("No uncommitted changes.".to_string())
                    .size(Sp(12.5))
                    .color(th.on_surface_variant),
            ),
        );
    }

    // Expanded gaps persist across recompose (Zed excerpt expansion).
    let expanded: Rc<RefCell<HashSet<(PathBuf, usize)>>> =
        remember_with_key("rext:udiff_expanded", || RefCell::new(HashSet::new()));
    let scroll: Rc<Cell<usize>> = remember_with_key("rext:udiff_scroll", || Cell::new(0));
    let metrics: Rc<RefCell<LineMetricsCache>> =
        remember_with_key("rext:udiff_metrics", || RefCell::new(LineMetricsCache::default()));
    // Diff-tab selection (char offsets into the flat visible text).
    // Zed selections live in the multibuffer; ours map back to the file.
    let diff_sel: Rc<RefCell<Option<(usize, usize)>>> =
        remember_with_key("rext:udiff_sel", || RefCell::new(None));

    let page_rows = 24usize;
    let split = *session.diff_split.get();
    let s_toggle = session.clone();
    let header = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(10.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER))
    .child((
        Text(format!("{} files", files.len()))
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        Spacer(),
        // Zed DiffStyleControls: Split / Unified toggle.
        {
            let s = s_toggle.clone();
            tip_box(
                "diff_style_split".to_string(),
                "Split view (HEAD ↔ working copy)",
                Box(Modifier::new()
                    .padding(Dp(4.0))
                    .clip_rounded(Dp(4.0))
                    .background(if split { th.secondary_container } else { Color::TRANSPARENT })
                    .on_click(move || {
                        s.diff_split.set(true);
                        s.bump();
                    }))
                .child(
                    Text("Split".to_string())
                        .size(Sp(10.5))
                        .color(if split { th.on_surface } else { th.on_surface_variant }),
                ),
            )
        },
        {
            let s = s_toggle.clone();
            tip_box(
                "diff_style_unified".to_string(),
                "Unified view",
                Box(Modifier::new()
                    .padding(Dp(4.0))
                    .clip_rounded(Dp(4.0))
                    .background(if !split { th.secondary_container } else { Color::TRANSPARENT })
                    .on_click(move || {
                        s.diff_split.set(false);
                        s.bump();
                    }))
                .child(
                    Text("Unified".to_string())
                        .size(Sp(10.5))
                        .color(if !split { th.on_surface } else { th.on_surface_variant }),
                ),
            )
        },
    ));

    let f_paint = files.clone();
    let e_paint = expanded.clone();
    let s_paint = scroll.clone();
    let m_paint = metrics.clone();
    let sel_paint = diff_sel.clone();
    let sess_paint = session.clone();
    let f_down = files.clone();
    let e_down = expanded.clone();
    let s_down = scroll.clone();
    let sel_down = diff_sel.clone();
    let s_open_down = session.clone();
    let m_hit_down = metrics.clone();
    let f_move = files.clone();
    let e_move = expanded.clone();
    let s_move = scroll.clone();
    let sel_move = diff_sel.clone();
    let s_open_move = session.clone();
    let m_hit_move = metrics.clone();
    let s_scroll = scroll.clone();
    let s_key = session.clone();
    let f_key = files.clone();
    let e_key = expanded.clone();
    let s_key2 = scroll.clone();
    let sel_key = diff_sel.clone();

    // Map a flat row + x offset to (file, work row, column).
    // `x_shift` moves into the right pane in split mode (0 = unified).
    let hit_for = {
        let m_hit2 = m_hit_down.clone();
        move |f_hit: &Rc<Vec<FileDiff>>, e_hit: &RefCell<HashSet<(PathBuf, usize)>>, s_hit: &Cell<usize>, x: f32, y: f32, x_shift: f32| -> Option<(usize, usize, usize)> {
            let flat = flatten(f_hit, &e_hit.borrow());
            let row = (y / LINE_H) as usize + s_hit.get();
            let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
            let local_x = (x - x_shift - gutter_w - TEXT_PAD).max(0.0);
            match flat.get(row) {
                Some(FlatRow::Same { text, file, work_row, .. })
                | Some(FlatRow::Add { text, file, work_row, .. }) => {
                    let mut mc = m_hit2.borrow_mut();
                    let m = mc.metrics(1, row, text, FONT_PX);
                    let col = LineMetricsCache::col_for_x(m, local_x).min(text.chars().count());
                    Some((*file, *work_row, col))
                }
                _ => None,
            }
        }
    };
    // Divider drag state (Zed SplitEditorState ratio 0.1–0.9).
    let drag: Rc<Cell<bool>> = remember_with_key("rext:diff_divdrag", || Cell::new(false));
    let last_x: Rc<Cell<f32>> = remember_with_key("rext:diff_divx", || Cell::new(0.0));
    let drag_down = drag.clone();
    let last_down = last_x.clone();
    let drag_move = drag.clone();
    let last_move = last_x.clone();
    let drag_up = drag;

    let body = Canvas(
        Modifier::new()
            .fill_max_size()
            .background(chrome.editor_bg)
            .focusable(true)
            .on_scroll(move |delta: Vec2| {
                let rows = (delta.y / LINE_H).round() as isize;
                if rows != 0 {
                    let cur = s_scroll.get() as isize;
                    s_scroll.set((cur + rows).max(0) as usize);
                    repose_core::request_frame();
                }
                Vec2::ZERO
            })
            .on_pointer_down(move |ev: PointerEvent| {
                if !matches!(ev.event, PointerEventKind::Down(PointerButton::Primary)) {
                    return;
                }
                // Split divider drag (Zed split-resize-handle).
                let split_mode = *s_open_down.diff_split.get();
                let div_x = s_open_down.diff_pane_w.with(|v| *v) * split_ratio(&s_open_down);
                if split_mode && (ev.position.x - div_x).abs() < 6.0 {
                    drag_down.set(true);
                    last_down.set(ev.position.x);
                    ev.consume();
                    return;
                }
                let x_shift = if split_mode { div_x + DIV_W } else { 0.0 };
                // In split mode the left pane is read-only base text; clicks
                // left of the divider only expand gaps / open file headers.
                if split_mode && ev.position.x < div_x - 6.0 {
                    let flat = flatten(&f_down, &e_down.borrow());
                    let row = (ev.position.y / LINE_H) as usize + s_down.get();
                    match flat.get(row).cloned() {
                        Some(FlatRow::Gap { file, gap, .. }) => {
                            let key = f_down[file].path.clone();
                            e_down.borrow_mut().insert((key, gap));
                            repose_core::request_frame();
                            ev.consume();
                        }
                        Some(FlatRow::FileHeader(path)) => {
                            let root = s_open_down.ws.borrow().root.clone();
                            s_open_down.open_file(&root.join(&path));
                            ev.consume();
                        }
                        _ => {}
                    }
                    return;
                }
                let flat = flatten(&f_down, &e_down.borrow());
                // Hunk control buttons live in the gutter gutter zone.
                let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
                if ev.position.x - x_shift < gutter_w {
                    let row = (ev.position.y / LINE_H) as usize + s_down.get();
                    if let Some((file, hi)) = hunk_at(&f_down, &flat, row) {
                        hunk_button_click(&s_open_down, &f_down, file, hi, ev.position.x - x_shift);
                        return;
                    }
                }
                let row = (ev.position.y / LINE_H) as usize + s_down.get();
                match flat.get(row).cloned() {
                    Some(FlatRow::Gap { file, gap, .. }) => {
                        let key = f_down[file].path.clone();
                        e_down.borrow_mut().insert((key, gap));
                        repose_core::request_frame();
                        ev.consume();
                    }
                    Some(FlatRow::FileHeader(path)) => {
                        let root = s_open_down.ws.borrow().root.clone();
                        s_open_down.open_file(&root.join(&path));
                        ev.consume();
                    }
                    _ => {
                        // Caret into the working-copy text (Zed excerpt caret).
                        if let Some((file, work_row, col)) = hit_for(&f_down, &e_down, &s_down, ev.position.x, ev.position.y, x_shift) {
                            let path = f_down[file].path.clone();
                            s_open_down.set_diff_caret(Some((path.clone(), work_row, col)));
                            // Mirror into the real buffer selection.
                            place_real_caret(&s_open_down, &path, work_row, col, ev.modifiers.shift);
                            // Selection anchor = flat char offset.
                            let off = flat_offset(&flat, row, col);
                            if ev.modifiers.shift {
                                let mut s = sel_down.borrow_mut();
                                if let Some((a, _)) = *s {
                                    *s = Some((a, off));
                                } else {
                                    *s = Some((off, off));
                                }
                            } else {
                                *sel_down.borrow_mut() = Some((off, off));
                            }
                            ev.consume();
                        } else {
                            s_open_down.set_diff_caret(None);
                            *sel_down.borrow_mut() = None;
                        }
                    }
                }
            })
            .on_pointer_move(move |ev: PointerEvent| {
                // Divider drag resizes panes (Zed SplitEditorState).
                if drag_move.get() {
                    let w = s_open_move.diff_pane_w.with(|v| *v).max(1.0);
                    let dx = ev.position.x - last_move.get();
                    last_move.set(ev.position.x);
                    let r = (split_ratio(&s_open_move) + dx / w).clamp(0.1, 0.9);
                    s_open_move.diff_split_ratio.set(r);
                    repose_core::request_frame();
                    return;
                }
                // Drag-select in flat space; mirror head into real buffer.
                let sel = sel_move.borrow().clone();
                let Some((anchor, _)) = sel else { return };
                let split_mode = *s_open_move.diff_split.get();
                let div_x = s_open_move.diff_pane_w.with(|v| *v) * split_ratio(&s_open_move);
                let x_shift = if split_mode { div_x + DIV_W } else { 0.0 };
                let flat = flatten(&f_move, &e_move.borrow());
                let row = ((ev.position.y / LINE_H) as usize + s_move.get()).min(flat.len().saturating_sub(1));
                let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
                let local_x = (ev.position.x - x_shift - gutter_w - TEXT_PAD).max(0.0);
                let (text, file, work_row) = match flat.get(row) {
                    Some(FlatRow::Same { text, file, work_row, .. }) => (text.clone(), *file, *work_row),
                    Some(FlatRow::Add { text, file, work_row, .. }) => (text.clone(), *file, *work_row),
                    _ => return,
                };
                let mut mc = m_hit_move.borrow_mut();
                let m = mc.metrics(1, row, &text, FONT_PX);
                let col = LineMetricsCache::col_for_x(m, local_x).min(text.chars().count());
                let off = flat_offset(&flat, row, col);
                drop(mc);
                *sel_move.borrow_mut() = Some((anchor, off));
                let path = f_move[file].path.clone();
                s_open_move.set_diff_caret(Some((path.clone(), work_row, col)));
                place_real_caret(&s_open_move, &path, work_row, col, true);
            })
            .on_pointer_up(move |_ev: PointerEvent| {
                drag_up.set(false);
            })
            .on_key_event(move |ev: KeyEvent| {
                diff_key(&s_key, &f_key, &e_key, &s_key2, &sel_key, page_rows, &ev)
            }),
        move |scope: &mut DrawScope| {
            let flat = flatten(&f_paint, &e_paint.borrow());
            if *sess_paint.diff_split.get() {
                paint_split(
                    scope,
                    &sess_paint,
                    &f_paint,
                    &flat,
                    &chrome,
                    s_paint.get(),
                    &sel_paint.borrow().clone(),
                    &mut m_paint.borrow_mut(),
                    split_ratio(&sess_paint),
                    &sess_paint,
                );
            } else {
                paint_unified(
                    scope,
                    &sess_paint,
                    &f_paint,
                    &flat,
                    &chrome,
                    s_paint.get(),
                    &sel_paint.borrow().clone(),
                    &mut m_paint.borrow_mut(),
                );
            }
        },
    );

    Column(Modifier::new().fill_max_size()).child((header, body))
}

/// Split ratio 0.1–0.9 (Zed SplitEditorState clamp), persisted on session.
fn split_ratio(session: &SessionRef) -> f32 {
    session.diff_split_ratio.with(|v| *v).clamp(0.1, 0.9)
}

/// Flat char offset of (flat row, col): rows joined with \n.
fn flat_offset(flat: &[FlatRow], row: usize, col: usize) -> usize {
    let mut off = 0usize;
    for (i, r) in flat.iter().enumerate() {
        let len = flat_text(r).chars().count();
        if i == row {
            return off + col.min(len);
        }
        off += len + 1;
    }
    off
}

fn flat_text(r: &FlatRow) -> String {
    match r {
        FlatRow::FileHeader(p) => p.display().to_string(),
        FlatRow::Same { text, .. } => text.clone(),
        FlatRow::Del { text, .. } => text.clone(),
        FlatRow::Add { text, .. } => text.clone(),
        FlatRow::Gap { hidden, .. } => format!("{} unchanged lines", hidden.len()),
    }
}

/// Mirror the diff caret into the real file buffer (open silently if needed).
fn place_real_caret(session: &SessionRef, path: &PathBuf, work_row: usize, col: usize, extend: bool) {
    use rext_core::Selection;
    let root = session.ws.borrow().root.clone();
    let abs = root.join(path);
    let mut ws = session.ws.borrow_mut();
    // Find or open the buffer without disturbing the active tab.
    let id = ws.tab_order.iter().find_map(|id| {
        ws.buffers.get(id).and_then(|h| {
            if h.buffer.path() == Some(abs.as_path()) { Some(*id) } else { None }
        })
    }).or_else(|| {
        rext_core::Buffer::open(&abs).ok().map(|b| {
            let id = b.id;
            ws.buffers.insert(id, rext_core::BufferHandle::new(b));
            id
        })
    });
    let Some(id) = id else { return };
    let Some(h) = ws.buffers.get_mut(&id) else { return };
    let point = Point {
        row: work_row.min(h.buffer.len_lines().saturating_sub(1)),
        column: col.min(h.buffer.line_len(work_row.min(h.buffer.len_lines().saturating_sub(1)))),
    };
    let point = rext_core::clamp_point_pub(&h.buffer, point);
    h.history.seal();
    if extend {
        h.selections.primary_mut().set_head(point, rext_core::SelectionGoal::None);
    } else {
        h.selections.replace_all(&h.buffer, vec![Selection::caret(point)]);
    }
    drop(ws);
    session.lsp_change(id);
}

/// Gutter click on a hunk control: x < 14 = stage/unstage toggle,
/// else prev/next hunk (left/right half of the ‹› zone). Restore via
/// Ctrl+K Ctrl+R chord.
fn hunk_button_click(session: &SessionRef, files: &[FileDiff], file: usize, hi: usize, x: f32) {
    let path = files[file].path.clone();
    if x < 14.0 {
        let staged = files[file].staged.get(hi).copied().unwrap_or(false);
        session.git_toggle_hunk(&path, hi, !staged);
    } else if x < 26.0 {
        go_hunk(session, files, file, hi, -1);
    } else {
        go_hunk(session, files, file, hi, 1);
    }
}

/// Zed `go_to_hunk_before_or_after_position`: jump caret to the next/prev
/// hunk start with wrap-around.
fn go_hunk(session: &SessionRef, files: &[FileDiff], file: usize, hi: usize, dir: i32) {
    let n = files[file].hunks.len() as i32;
    if n == 0 {
        return;
    }
    let next = (hi as i32 + dir).rem_euclid(n) as usize;
    let hunk = &files[file].hunks[next];
    let work_row = hunk.buffer_rows.start;
    let path = files[file].path.clone();
    session.set_diff_caret(Some((path.clone(), work_row, 0)));
    place_real_caret(session, &path, work_row, 0, false);
    session.bump();
}

/// Zed hunk keys + editing. Returns true when consumed.
fn diff_key(
    session: &SessionRef,
    files: &Rc<Vec<FileDiff>>,
    expanded: &Rc<RefCell<HashSet<(PathBuf, usize)>>>,
    scroll: &Rc<Cell<usize>>,
    diff_sel: &Rc<RefCell<Option<(usize, usize)>>>,
    page_rows: usize,
    ev: &KeyEvent,
) -> bool {
    // Ctrl+K arms restore; the next Ctrl+R restores the hunk at caret.
    if ev.modifiers.ctrl && !ev.modifiers.alt {
        if let Key::Character('k') | Key::Character('K') = ev.key {
            session.diff_restore_armed.set(true);
            return true;
        }
        if let Key::Character('r') | Key::Character('R') = ev.key {
            if *session.diff_restore_armed.get() {
                session.diff_restore_armed.set(false);
                if let Some((p, _, _)) = session.diff_caret() {
                    let flat = flatten(files, &expanded.borrow());
                    let row = caret_flat_row(session, files, &flat).unwrap_or(0);
                    if let Some((file, hi)) = hunk_at(files, &flat, row) {
                        session.git_discard_hunk(&files[file].path, hi);
                        let _ = p;
                        return true;
                    }
                }
                return true;
            }
        }
        session.diff_restore_armed.set(false);
    }
    let Some(act) = keymap::translate(ev, page_rows) else {
        return false;
    };
    // Caret position in flat space (falls back to first hunk).
    let flat = flatten(files, &expanded.borrow());
    let caret_row = caret_flat_row(session, files, &flat).unwrap_or_else(|| {
        flat.iter().position(|r| matches!(r, FlatRow::Del { .. } | FlatRow::Add { .. })).unwrap_or(0)
    });
    match act.app {
        Some(AppAction::GoToHunk) => {
            if let Some((file, hi)) = hunk_at(files, &flat, caret_row) {
                go_hunk(session, files, file, hi, 1);
            } else {
                // No hunk at caret: jump to the first hunk.
                for (fi, f) in files.iter().enumerate() {
                    if !f.hunks.is_empty() {
                        go_hunk(session, files, fi, f.hunks.len() - 1, 1);
                        break;
                    }
                }
            }
            true
        }
        Some(AppAction::GoToPrevHunk) => {
            if let Some((file, hi)) = hunk_at(files, &flat, caret_row) {
                go_hunk(session, files, file, hi, -1);
            } else {
                for (fi, f) in files.iter().enumerate() {
                    if !f.hunks.is_empty() {
                        go_hunk(session, files, fi, 0, -1);
                        break;
                    }
                }
            }
            true
        }
        Some(AppAction::ExpandGap) => {
            // Shift+Enter: expand the gap at/after the caret (Zed ExpandExcerpts).
            for (i, r) in flat.iter().enumerate().skip(caret_row) {
                if let FlatRow::Gap { file, gap, .. } = r {
                    expanded.borrow_mut().insert((files[*file].path.clone(), *gap));
                    session.bump();
                    return true;
                }
                let _ = i;
            }
            // Wrap: first gap in the view.
            for r in &flat {
                if let FlatRow::Gap { file, gap, .. } = r {
                    expanded.borrow_mut().insert((files[*file].path.clone(), *gap));
                    session.bump();
                    return true;
                }
            }
            false
        }
        Some(AppAction::StageHunk) => {
            if let Some((file, hi)) = hunk_at(files, &flat, caret_row) {
                session.git_toggle_hunk(&files[file].path, hi, true);
                go_hunk(session, files, file, hi, 1);
            }
            true
        }
        Some(AppAction::UnstageHunk) => {
            if let Some((file, hi)) = hunk_at(files, &flat, caret_row) {
                session.git_toggle_hunk(&files[file].path, hi, false);
                go_hunk(session, files, file, hi, 1);
            }
            true
        }
        Some(AppAction::OpenExcerpts) => {
            // Alt+Enter: open the focused file (Zed OpenExcerpts).
            if let Some(path) = session.diff_focus_file() {
                let root = session.ws.borrow().root.clone();
                session.open_file(&root.join(&path));
            }
            true
        }
        Some(AppAction::ClosePalette) | Some(AppAction::TogglePalette)
        | Some(AppAction::ToggleProjectSearch) | Some(AppAction::ToggleFind)
        | Some(AppAction::FindNext) | Some(AppAction::FindPrev)
        | Some(AppAction::ToggleGitPanel) | Some(AppAction::RestoreHunk) => false,
        None => {
            // Buffer edit: route into the real file buffer at the caret.
            diff_edit(session, files, &flat, diff_sel, scroll, act.cmd, act.extend)
        }
    }
}

/// Flat row of the diff caret.
fn caret_flat_row(session: &SessionRef, files: &[FileDiff], flat: &[FlatRow]) -> Option<usize> {
    let (path, work_row, _) = session.diff_caret()?;
    let fi = files.iter().position(|f| f.path == path)?;
    flat.iter().position(|r| match r {
        FlatRow::Same { file, work_row: w, .. } | FlatRow::Add { file, work_row: w, .. } => {
            *file == fi && *w == work_row
        }
        FlatRow::Del { file, .. } => *file == fi,
        _ => false,
    })
}

/// Route a buffer command into the real file buffer at the diff caret.
/// Deleted (base-only) rows are read-only: no-op like Zed's non-main
/// `DeletedHunk` regions. Save + re-diff after edits (Zed refreshes the
/// diff on save; live recompute happens on every keystroke here because
/// the view re-derives from the buffer each frame).
fn diff_edit(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    diff_sel: &Rc<RefCell<Option<(usize, usize)>>>,
    scroll: &Rc<Cell<usize>>,
    cmd: Cmd,
    extend: bool,
) -> bool {
    use rext_core::Selection;
    let Some((path, work_row, col)) = session.diff_caret() else {
        return false;
    };
    let fi = match files.iter().position(|f| f.path == path) {
        Some(i) => i,
        None => return false,
    };
    // Movements that stay inside the diff view (don't touch the buffer).
    match cmd {
        Cmd::MoveUp | Cmd::MoveDown | Cmd::MovePageUp(_) | Cmd::MovePageDown(_)
        | Cmd::MoveDocStart | Cmd::MoveDocEnd => {
            return diff_move(session, files, flat, scroll, diff_sel, cmd, extend);
        }
        Cmd::MoveLeft | Cmd::MoveRight | Cmd::MoveHome | Cmd::MoveEnd
        | Cmd::MoveWordLeft | Cmd::MoveWordRight => {
            return diff_move(session, files, flat, scroll, diff_sel, cmd, extend);
        }
        Cmd::SelectAll => {
            // Select the focused file's visible text.
            let mut start = None;
            let mut end = 0usize;
            let mut off = 0usize;
            for r in flat {
                let len = flat_text(r).chars().count();
                let in_file = matches!(r,
                    FlatRow::Same { file, .. } | FlatRow::Add { file, .. } | FlatRow::Del { file, .. } if *file == fi);
                if in_file && start.is_none() {
                    start = Some(off);
                }
                if in_file {
                    end = off + len;
                }
                off += len + 1;
            }
            if let Some(s) = start {
                *diff_sel.borrow_mut() = Some((s, end));
            }
            return true;
        }
        Cmd::Copy => {
            if let Some((a, b)) = *diff_sel.borrow() {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                if lo < hi {
                    let text = flat_slice(flat, lo, hi);
                    repose_core::clipboard::copy_to_clipboard(&text);
                    repose_core::clipboard::set_primary_selection(&text);
                }
            }
            return true;
        }
        Cmd::Save => {
            // Zed saves dirty buffers before staging; here save the file.
            let root = session.ws.borrow().root.clone();
            let abs = root.join(&path);
            let mut ws = session.ws.borrow_mut();
            if let Some(id) = ws.tab_order.iter().find_map(|id| {
                ws.buffers.get(id).and_then(|h| {
                    if h.buffer.path() == Some(abs.as_path()) { Some(*id) } else { None }
                })
            }) {
                if let Some(h) = ws.buffers.get_mut(&id) {
                    match h.buffer.save() {
                        Ok(()) => ws.status = "saved".into(),
                        Err(e) => ws.status = format!("save: {e}"),
                    }
                }
            }
            drop(ws);
            session.refresh_diffs();
            session.refresh_git();
            session.bump();
            return true;
        }
        Cmd::Cut | Cmd::Paste => {}
        _ => {}
    }
    // Text edits go to the real buffer. Deleted rows are read-only.
    let flat_row = caret_flat_row(session, files, flat).unwrap_or(0);
    if matches!(flat.get(flat_row), Some(FlatRow::Del { .. })) {
        return true; // consume: no-op like Zed's DeletedHunk regions.
    }
    if matches!(flat.get(flat_row), Some(FlatRow::FileHeader(_) | FlatRow::Gap { .. })) {
        return false;
    }
    // Open (silently) + apply the command to the real buffer.
    let root = session.ws.borrow().root.clone();
    let abs = root.join(&path);
    let id = {
        let mut ws = session.ws.borrow_mut();
        match ws.tab_order.iter().find_map(|id| {
            ws.buffers.get(id).and_then(|h| {
                if h.buffer.path() == Some(abs.as_path()) { Some(*id) } else { None }
            })
        }) {
            Some(id) => id,
            None => match rext_core::Buffer::open(&abs) {
                Ok(b) => {
                    let id = b.id;
                    ws.buffers.insert(id, rext_core::BufferHandle::new(b));
                    id
                }
                Err(_) => return false,
            },
        }
    };
    // Sync the real selection to the diff caret first.
    {
        let mut ws = session.ws.borrow_mut();
        let Some(h) = ws.buffers.get_mut(&id) else { return false };
        let prow = work_row.min(h.buffer.len_lines().saturating_sub(1));
        let point = rext_core::clamp_point_pub(
            &h.buffer,
            Point { row: prow, column: col.min(h.buffer.line_len(prow)) },
        );
        h.selections.replace_all(&h.buffer, vec![Selection::caret(point)]);
    }
    match cmd {
        Cmd::Cut => {
            session.clipboard_cut(id);
        }
        Cmd::Paste => {
            session.clipboard_paste_into(id);
        }
        _ => {
            let mut ws = session.ws.borrow_mut();
            let changed = ws.exec_on_buffer(id, cmd, extend);
            drop(ws);
            if !changed {
                return true;
            }
        }
    }
    // Read back the new caret + save + re-diff (Zed live recompute).
    let (new_row, new_col) = {
        let ws = session.ws.borrow();
        let Some(h) = ws.buffers.get(&id) else { return true };
        let head = h.head();
        (head.row, head.column)
    };
    {
        let mut ws = session.ws.borrow_mut();
        if let Some(h) = ws.buffers.get_mut(&id) {
            h.buffer.save().ok();
        }
    }
    session.lsp_change(id);
    session.refresh_diffs();
    session.refresh_git();
    session.set_diff_caret(Some((path, new_row, new_col)));
    *diff_sel.borrow_mut() = None;
    session.bump();
    true
}

/// Caret motion inside the diff view (flat rows; skips headers).
fn diff_move(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
    diff_sel: &Rc<RefCell<Option<(usize, usize)>>>,
    cmd: Cmd,
    extend: bool,
) -> bool {
    let Some((path, work_row, col)) = session.diff_caret() else {
        return false;
    };
    let fi = match files.iter().position(|f| f.path == path) {
        Some(i) => i,
        None => return false,
    };
    let cur = caret_flat_row(session, files, flat).unwrap_or(0);
    let editable = |i: usize| matches!(flat.get(i), Some(FlatRow::Same { .. } | FlatRow::Add { .. }));
    let next_editable = |mut i: isize, dir: isize| -> Option<usize> {
        while i >= 0 && (i as usize) < flat.len() {
            if editable(i as usize) {
                return Some(i as usize);
            }
            i += dir;
        }
        None
    };
    let target = match cmd {
        Cmd::MoveUp => next_editable(cur as isize - 1, -1),
        Cmd::MoveDown => next_editable(cur as isize + 1, 1),
        Cmd::MovePageUp(n) => next_editable(cur as isize - n as isize, -1),
        Cmd::MovePageDown(n) => next_editable(cur as isize + n as isize, 1),
        Cmd::MoveDocStart => (0..flat.len()).find(|&i| editable(i)),
        Cmd::MoveDocEnd => (0..flat.len()).rev().find(|&i| editable(i)),
        Cmd::MoveLeft => {
            if col > 0 {
                session.set_diff_caret(Some((files[fi].path.clone(), work_row, col - 1)));
                place_real_caret(session, &files[fi].path, work_row, col - 1, extend);
                session.bump();
                return true;
            }
            next_editable(cur as isize - 1, -1).map(|t| {
                let (tw, tc) = flat_work_col(&flat[t]);
                session.set_diff_caret(Some((files[fi].path.clone(), tw, tc)));
                place_real_caret(session, &files[fi].path, tw, tc, extend);
                session.bump();
            });
            return true;
        }
        Cmd::MoveRight => {
            let len = flat_text(&flat[cur]).chars().count();
            if col < len {
                session.set_diff_caret(Some((files[fi].path.clone(), work_row, col + 1)));
                place_real_caret(session, &files[fi].path, work_row, col + 1, extend);
                session.bump();
                return true;
            }
            next_editable(cur as isize + 1, 1).map(|t| {
                let (tw, _) = flat_work_col(&flat[t]);
                session.set_diff_caret(Some((files[fi].path.clone(), tw, 0)));
                place_real_caret(session, &files[fi].path, tw, 0, extend);
                session.bump();
            });
            return true;
        }
        Cmd::MoveHome => {
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, 0)));
            place_real_caret(session, &files[fi].path, work_row, 0, extend);
            session.bump();
            return true;
        }
        Cmd::MoveEnd => {
            let len = flat_text(&flat[cur]).chars().count();
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, len)));
            place_real_caret(session, &files[fi].path, work_row, len, extend);
            session.bump();
            return true;
        }
        Cmd::MoveWordLeft | Cmd::MoveWordRight => {
            // Word motion inside the current line text.
            let text = flat_text(&flat[cur]);
            let chars: Vec<char> = text.chars().collect();
            let is_word = |c: char| c.is_alphanumeric() || c == '_';
            let mut c = col;
            if matches!(cmd, Cmd::MoveWordLeft) {
                while c > 0 && !is_word(chars[c - 1]) { c -= 1; }
                while c > 0 && is_word(chars[c - 1]) { c -= 1; }
            } else {
                while c < chars.len() && !is_word(chars[c]) { c += 1; }
                while c < chars.len() && is_word(chars[c]) { c += 1; }
            }
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, c)));
            place_real_caret(session, &files[fi].path, work_row, c, extend);
            session.bump();
            return true;
        }
        _ => None,
    };
    if let Some(t) = target {
        let (tw, _) = flat_work_col(&flat[t]);
        // Keep column when moving vertically (sticky like the editor).
        let tlen = flat_text(&flat[t]).chars().count();
        let tc = col.min(tlen);
        session.set_diff_caret(Some((files[fi].path.clone(), tw, tc)));
        place_real_caret(session, &files[fi].path, tw, tc, extend);
        // Center the target row (Zed Autoscroll::center).
        let vis = 24usize;
        scroll.set(t.saturating_sub(vis / 2));
        if extend {
            let off = flat_offset(flat, t, tc);
            let mut s = diff_sel.borrow_mut();
            if let Some((a, _)) = *s {
                *s = Some((a, off));
            } else {
                *s = Some((off, off));
            }
        } else {
            *diff_sel.borrow_mut() = None;
        }
        session.bump();
    }
    true
}

fn flat_work_col(r: &FlatRow) -> (usize, usize) {
    match r {
        FlatRow::Same { work_row, text, .. } => (*work_row, text.chars().count()),
        FlatRow::Add { work_row, .. } => (*work_row, 0),
        _ => (0, 0),
    }
}

fn flat_slice(flat: &[FlatRow], lo: usize, hi: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut off = 0usize;
    for r in flat {
        let t = flat_text(r);
        let len = t.chars().count();
        let s = lo.saturating_sub(off);
        let e = hi.saturating_sub(off).min(len);
        if s < e {
            parts.push(t.chars().skip(s).take(e - s).collect());
        }
        off += len + 1;
        if off >= hi {
            break;
        }
    }
    parts.join("\n")
}

fn paint_unified(
    scope: &mut DrawScope,
    session: &SessionRef,
    files: &[FileDiff],
    rows: &[FlatRow],
    chrome: &crate::chrome::EditorChrome,
    scroll: usize,
    diff_sel: &Option<(usize, usize)>,
    cache: &mut LineMetricsCache,
) {
    let th = theme();
    let w = scope.size.width;
    let h = scope.size.height;
    let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
    let text_x = gutter_w + TEXT_PAD;
    let baseline = (LINE_H - FONT_PX) * 0.5;
    let visible = (h / LINE_H).ceil() as usize + 1;

    scope.draw_rect(
        Rect { x: 0.0, y: 0.0, w: gutter_w, h },
        chrome.gutter_bg,
        Px(0.0),
    );

    // Word-diff cache per (file, hunk): computed lazily each frame is too
    // slow, so compute inline — hunks are small (gated ≤512B/8 lines).
    let caret = session.diff_caret();
    // Flat offsets for selection paint.
    let mut row_off = 0usize;
    let mut offsets: Vec<usize> = Vec::with_capacity(rows.len());
    for r in rows {
        offsets.push(row_off);
        row_off += flat_text(r).chars().count() + 1;
    }

    for (i, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let flat_idx = scroll + i;
        let y = i as f32 * LINE_H;
        match row {
            FlatRow::FileHeader(path) => {
                scope.draw_rect(
                    Rect { x: 0.0, y, w, h: LINE_H },
                    th.surface_container_high,
                    Px(0.0),
                );
                scope.draw_text(
                    path.display().to_string(),
                    Vec2 { x: text_x, y: y + baseline },
                    th.on_surface,
                    Px(FONT_PX * 0.9),
                );
            }
            FlatRow::Gap { hidden, .. } => {
                scope.draw_text(
                    format!("{} unchanged lines — click to expand", hidden.len()),
                    Vec2 { x: text_x, y: y + baseline },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                scope.draw_text(
                    "…".to_string(),
                    Vec2 { x: GUTTER_PAD, y: y + baseline },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
            }
            FlatRow::Same { text, .. } | FlatRow::Del { text, .. } | FlatRow::Add { text, .. } => {
                let (sign, wash, sign_color) = match row {
                    FlatRow::Same { .. } => (" ", None, chrome.gutter_fg),
                    FlatRow::Del { .. } => ("-", Some(chrome.diff_deleted_bg), chrome.diff_deleted),
                    FlatRow::Add { .. } => ("+", Some(chrome.diff_added_bg), chrome.diff_added),
                    _ => unreachable!(),
                };
                if let Some(bg) = wash {
                    scope.draw_rect(
                        Rect { x: gutter_w, y, w: (w - gutter_w).max(0.0), h: LINE_H },
                        bg,
                        Px(0.0),
                    );
                    scope.draw_rect(
                        Rect { x: gutter_w - 4.0, y: y + 3.0, w: 3.0, h: LINE_H - 6.0 },
                        sign_color,
                        Px(0.0),
                    );
                }
                // Word highlights inside Modified hunks (Zed, modified only).
                if let FlatRow::Del { file, hunk, .. } = row {
                    paint_word_diffs(scope, session, files, *file, *hunk, text, text_x, y + baseline, chrome);
                } else if let FlatRow::Add { file, work_row, .. } = row {
                    paint_word_for_add(scope, session, files, *file, *work_row, text, text_x, y + baseline, chrome);
                }
                scope.draw_text(
                    sign.to_string(),
                    Vec2 { x: gutter_w - GUTTER_PAD - FONT_PX * 0.55, y: y + baseline },
                    sign_color,
                    Px(FONT_PX * 0.85),
                );
                // Selection wash (flat-space range).
                if let Some((a, b)) = *diff_sel {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    let start = offsets[flat_idx];
                    let len = text.chars().count();
                    let s = lo.saturating_sub(start).min(len);
                    let e = hi.saturating_sub(start).min(len);
                    if s < e {
                        let m = cache.metrics(1, flat_idx, text, FONT_PX);
                        let x0 = text_x + LineMetricsCache::x_for_col(m, s);
                        let x1 = text_x + LineMetricsCache::x_for_col(m, e);
                        scope.draw_rect(
                            Rect { x: x0, y, w: (x1 - x0).max(2.0), h: LINE_H },
                            chrome.selection,
                            Px(0.0),
                        );
                    }
                }
                if !text.is_empty() {
                    scope.draw_text_with_family(
                        text.clone(),
                        Vec2 { x: text_x, y: y + baseline },
                        chrome.text,
                        Px(FONT_PX),
                        CODE_FAMILY,
                    );
                }
                // Caret.
                if let Some((ref cp, cw, cc)) = caret {
                    let here = match row {
                        FlatRow::Same { file, work_row, .. } | FlatRow::Add { file, work_row, .. } => {
                            files[*file].path == *cp && *work_row == cw
                        }
                        _ => false,
                    };
                    if here {
                        let m = cache.metrics(1, flat_idx, text, FONT_PX);
                        let cx = text_x + LineMetricsCache::x_for_col(m, cc.min(text.chars().count()));
                        scope.draw_rect(
                            Rect { x: cx, y: y + 2.0, w: 2.0, h: LINE_H - 4.0 },
                            chrome.caret,
                            Px(0.0),
                        );
                    }
                }
                // Hunk controls: stage/unstage + prev/next in the gutter
                // (Zed render_diff_hunk_controls shape, gutter-dense).
                if let FlatRow::Del { file, hunk, .. } = row {
                    paint_hunk_controls(scope, files, *file, *hunk, y, chrome);
                }
            }
        }
    }

    scope.draw_rect(
        Rect { x: gutter_w, y: 0.0, w: 1.0, h },
        chrome.border,
        Px(0.0),
    );
}

/// Divider width between split panes (Zed 1px line + 8px handle).
const DIV_W: f32 = 9.0;

/// Right-pane visible text for selection offsets (Zed RHS hides deleted
/// hunks: Del slots are empty, marked by a gutter pill instead).
fn rhs_text(r: &FlatRow) -> String {
    match r {
        FlatRow::FileHeader(p) => p.display().to_string(),
        FlatRow::Same { text, .. } => text.clone(),
        FlatRow::Add { text, .. } => text.clone(),
        FlatRow::Del { .. } => String::new(),
        FlatRow::Gap { hidden, .. } => format!("{} unchanged lines", hidden.len()),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_split(
    scope: &mut DrawScope,
    session: &SessionRef,
    files: &[FileDiff],
    rows: &[FlatRow],
    chrome: &crate::chrome::EditorChrome,
    scroll: usize,
    diff_sel: &Option<(usize, usize)>,
    cache: &mut LineMetricsCache,
    ratio: f32,
    pane_session: &SessionRef,
) {
    let th = theme();
    let w = scope.size.width;
    let h = scope.size.height;
    pane_session.diff_pane_w.set(w);
    let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
    let left_w = (w * ratio).clamp(80.0, (w - 80.0).max(80.0));
    let right_x = left_w + DIV_W;
    let l_text_x = gutter_w + TEXT_PAD;
    let r_gutter_x = right_x;
    let r_text_x = right_x + gutter_w + TEXT_PAD;
    let baseline = (LINE_H - FONT_PX) * 0.5;
    let visible = (h / LINE_H).ceil() as usize + 1;

    // Pane backgrounds + gutters.
    scope.draw_rect(Rect { x: 0.0, y: 0.0, w: left_w, h }, chrome.editor_bg, Px(0.0));
    scope.draw_rect(Rect { x: 0.0, y: 0.0, w: gutter_w, h }, chrome.gutter_bg, Px(0.0));
    scope.draw_rect(Rect { x: right_x, y: 0.0, w: gutter_w, h }, chrome.gutter_bg, Px(0.0));
    // Divider line (Zed split-resize-handle).
    scope.draw_rect(Rect { x: left_w, y: 0.0, w: 1.0, h }, chrome.border, Px(0.0));

    let caret = session.diff_caret();
    // Right-pane offsets for selection paint.
    let mut row_off = 0usize;
    let mut offsets: Vec<usize> = Vec::with_capacity(rows.len());
    for r in rows {
        offsets.push(row_off);
        row_off += rhs_text(r).chars().count() + 1;
    }

    // Track Del runs for the RHS pill (Zed zero-height deleted marker).
    let mut prev_del_hunk: Option<(usize, usize)> = None;

    for (i, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let flat_idx = scroll + i;
        let y = i as f32 * LINE_H;
        match row {
            FlatRow::FileHeader(path) => {
                prev_del_hunk = None;
                scope.draw_rect(Rect { x: 0.0, y, w, h: LINE_H }, th.surface_container_high, Px(0.0));
                scope.draw_text(
                    path.display().to_string(),
                    Vec2 { x: l_text_x, y: y + baseline },
                    th.on_surface,
                    Px(FONT_PX * 0.9),
                );
            }
            FlatRow::Gap { hidden, .. } => {
                prev_del_hunk = None;
                let label = format!("{} unchanged lines — click to expand", hidden.len());
                scope.draw_text(label.clone(), Vec2 { x: l_text_x, y: y + baseline }, chrome.gutter_fg, Px(FONT_PX * 0.85));
                scope.draw_text(label, Vec2 { x: r_text_x, y: y + baseline }, chrome.gutter_fg, Px(FONT_PX * 0.85));
            }
            FlatRow::Same { text, base_row, work_row, .. } => {
                prev_del_hunk = None;
                // Left: base line number + text.
                scope.draw_text(
                    format!("{}", base_row + 1),
                    Vec2 { x: gutter_w - GUTTER_PAD - 20.0, y: y + baseline },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                scope.draw_text_with_family(text.clone(), Vec2 { x: l_text_x, y: y + baseline }, chrome.text, Px(FONT_PX), CODE_FAMILY);
                // Right: work number + sign + text + caret/selection.
                scope.draw_text(
                    format!("{}", work_row + 1),
                    Vec2 { x: r_gutter_x + GUTTER_PAD, y: y + baseline },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                paint_rhs_text(scope, session, files, row, flat_idx, text, r_text_x, y + baseline, chrome, scroll, diff_sel, cache, &offsets, &caret);
            }
            FlatRow::Del { text, file, hunk, base_row, .. } => {
                let first = prev_del_hunk != Some((*file, *hunk));
                prev_del_hunk = Some((*file, *hunk));
                // Left: base number, deleted wash + text, hunk controls.
                scope.draw_rect(Rect { x: gutter_w, y, w: (left_w - gutter_w).max(0.0), h: LINE_H }, chrome.diff_deleted_bg, Px(0.0));
                scope.draw_rect(Rect { x: gutter_w - 4.0, y: y + 3.0, w: 3.0, h: LINE_H - 6.0 }, chrome.diff_deleted, Px(0.0));
                scope.draw_text(format!("{}", base_row + 1), Vec2 { x: gutter_w - GUTTER_PAD - 20.0, y: y + baseline }, chrome.diff_deleted, Px(FONT_PX * 0.85));
                paint_word_diffs(scope, session, files, *file, *hunk, text, l_text_x, y + baseline, chrome);
                if !text.is_empty() {
                    scope.draw_text_with_family(text.clone(), Vec2 { x: l_text_x, y: y + baseline }, chrome.text, Px(FONT_PX), CODE_FAMILY);
                }
                paint_hunk_controls(scope, files, *file, *hunk, y, chrome);
                // Right: Zed hides deleted text; pill marker on first row.
                if first {
                    scope.draw_rect(
                        Rect { x: r_gutter_x + 2.0, y: y + LINE_H / 2.0 - 3.0, w: 12.0, h: 6.0 },
                        chrome.diff_deleted,
                        Px(3.0),
                    );
                }
            }
            FlatRow::Add { text, work_row, .. } => {
                prev_del_hunk = None;
                // Right: work number, added wash + highlights + text + caret.
                scope.draw_rect(Rect { x: right_x + gutter_w, y, w: (w - right_x - gutter_w).max(0.0), h: LINE_H }, chrome.diff_added_bg, Px(0.0));
                scope.draw_rect(Rect { x: right_x + gutter_w - 4.0, y: y + 3.0, w: 3.0, h: LINE_H - 6.0 }, chrome.diff_added, Px(0.0));
                scope.draw_text(format!("{}", work_row + 1), Vec2 { x: r_gutter_x + GUTTER_PAD, y: y + baseline }, chrome.diff_added, Px(FONT_PX * 0.85));
                scope.draw_text("+".to_string(), Vec2 { x: right_x + gutter_w - GUTTER_PAD - FONT_PX * 0.55, y: y + baseline }, chrome.diff_added, Px(FONT_PX * 0.85));
                if let FlatRow::Add { file, work_row, .. } = row {
                    paint_word_for_add(scope, session, files, *file, *work_row, text, r_text_x, y + baseline, chrome);
                }
                paint_rhs_text(scope, session, files, row, flat_idx, text, r_text_x, y + baseline, chrome, scroll, diff_sel, cache, &offsets, &caret);
            }
        }
    }

    scope.draw_rect(Rect { x: right_x + gutter_w, y: 0.0, w: 1.0, h }, chrome.border, Px(0.0));
}

/// Right-pane text + selection + caret for one row (shared by Same/Add).
#[allow(clippy::too_many_arguments)]
fn paint_rhs_text(
    scope: &mut DrawScope,
    session: &SessionRef,
    files: &[FileDiff],
    row: &FlatRow,
    flat_idx: usize,
    text: &str,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
    _scroll: usize,
    diff_sel: &Option<(usize, usize)>,
    cache: &mut LineMetricsCache,
    offsets: &[usize],
    caret: &Option<(PathBuf, usize, usize)>,
) {
    let y = baseline_y - (LINE_H - FONT_PX) * 0.5;
    if let Some((a, b)) = *diff_sel {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let start = offsets.get(flat_idx).copied().unwrap_or(0);
        let len = text.chars().count();
        let s = lo.saturating_sub(start).min(len);
        let e = hi.saturating_sub(start).min(len);
        if s < e {
            let m = cache.metrics(2, flat_idx, text, FONT_PX);
            let x0 = text_x + LineMetricsCache::x_for_col(m, s);
            let x1 = text_x + LineMetricsCache::x_for_col(m, e);
            scope.draw_rect(Rect { x: x0, y, w: (x1 - x0).max(2.0), h: LINE_H }, chrome.selection, Px(0.0));
        }
    }
    if !text.is_empty() {
        scope.draw_text_with_family(text.to_string(), Vec2 { x: text_x, y: baseline_y }, chrome.text, Px(FONT_PX), CODE_FAMILY);
    }
    if let Some((cp, cw, cc)) = caret {
        let here = match row {
            FlatRow::Same { file, work_row, .. } | FlatRow::Add { file, work_row, .. } => {
                files[*file].path == *cp && *work_row == *cw
            }
            _ => false,
        };
        if here {
            let m = cache.metrics(2, flat_idx, text, FONT_PX);
            let cx = text_x + LineMetricsCache::x_for_col(m, (*cc).min(text.chars().count()));
            scope.draw_rect(Rect { x: cx, y: y + 2.0, w: 2.0, h: LINE_H - 4.0 }, chrome.caret, Px(0.0));
        }
    }
    let _ = session;
}

/// Word highlights for a Del row: per-row diff against the work row at
/// the same hunk-relative index (Zed highlights word diffs; modified
/// hunks only — the caller gates on kind).
fn paint_word_diffs(
    scope: &mut DrawScope,
    _session: &SessionRef,
    files: &[FileDiff],
    file: usize,
    hi: usize,
    row_text: &str,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
) {
    let Some(f) = files.get(file) else { return };
    let Some(h) = f.hunks.get(hi) else { return };
    if h.kind != rext_core::HunkKind::Modified {
        return;
    }
    let del_rows: Vec<String> = f.rows.iter().filter_map(|r| match r {
        DiffRow::Del { text, hunk, .. } if *hunk == hi => Some(text.clone()),
        _ => None,
    }).collect();
    let add_rows: Vec<String> = f.rows.iter().filter_map(|r| match r {
        DiffRow::Add { text, .. } => Some(text.clone()),
        _ => None,
    }).collect();
    let idx = del_rows.iter().position(|t| t == row_text).unwrap_or(0);
    let work_row = add_rows.get(idx).cloned().unwrap_or_default();
    let (ranges, _) = rext_core::word_ranges(row_text, &work_row);
    paint_word_rects(scope, ranges, text_x, baseline_y, chrome.diff_word_deleted_bg);
}

/// Word highlights for an Add row: per-row diff against the base row at
/// the same hunk-relative index.
fn paint_word_for_add(
    scope: &mut DrawScope,
    _session: &SessionRef,
    files: &[FileDiff],
    file: usize,
    work_row: usize,
    text: &str,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
) {
    let Some(f) = files.get(file) else { return };
    let Some(hi) = f.hunks.iter().position(|h| h.buffer_rows.contains(&work_row)) else { return };
    let h = &f.hunks[hi];
    if h.kind != rext_core::HunkKind::Modified {
        return;
    }
    let idx = f.rows.iter().filter_map(|r| match r {
        DiffRow::Add { text: t, .. } => Some(t.clone()),
        _ => None,
    }).position(|t| t == *text).unwrap_or(0);
    let base_row = f.rows.iter().filter_map(|r| match r {
        DiffRow::Del { text: t, hunk, .. } if *hunk == hi => Some(t.clone()),
        _ => None,
    }).nth(idx).unwrap_or_default();
    let (_, row_ranges) = rext_core::word_ranges(&base_row, text);
    paint_word_rects(scope, row_ranges, text_x, baseline_y, chrome.diff_word_added_bg);
}

fn paint_word_rects(
    scope: &mut DrawScope,
    ranges: Vec<std::ops::Range<usize>>,
    text_x: f32,
    baseline_y: f32,
    color: Color,
) {
    let adv = FONT_PX * 0.6;
    for r in ranges {
        scope.draw_rect(
            Rect {
                x: text_x + r.start as f32 * adv,
                y: baseline_y + (FONT_PX - LINE_H) * 0.5,
                w: ((r.end - r.start) as f32 * adv).max(2.0),
                h: LINE_H,
            },
            color,
            Px(0.0),
        );
    }
}

/// Gutter hunk controls: stage/unstage marker + prev/next arrows, drawn
/// in the line-number area (left of the -/+ sign column).
fn paint_hunk_controls(
    scope: &mut DrawScope,
    files: &[FileDiff],
    file: usize,
    hi: usize,
    y: f32,
    chrome: &crate::chrome::EditorChrome,
) {
    let staged = files[file].staged.get(hi).copied().unwrap_or(false);
    let baseline = y + (LINE_H - FONT_PX) * 0.5;
    // Line-number slot, then the sign column keeps its -/+ marker.
    scope.draw_text(
        if staged { "–" } else { "+" }.to_string(),
        Vec2 { x: 2.0, y: baseline },
        chrome.gutter_fg_active,
        Px(FONT_PX * 0.8),
    );
    scope.draw_text(
        "‹›".to_string(),
        Vec2 { x: 14.0, y: baseline },
        chrome.gutter_fg,
        Px(FONT_PX * 0.75),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_files() -> Vec<FileDiff> {
        vec![FileDiff {
            path: PathBuf::from("f.txt"),
            rows: vec![
                DiffRow::Same { text: "alpha".into(), work_row: 0, base_row: 0 },
                DiffRow::Del { text: "beta".into(), hunk: 0, base_row: 1 },
                DiffRow::Add { text: "BETA".into(), work_row: 1 },
                DiffRow::Same { text: "gamma".into(), work_row: 2, base_row: 2 },
                DiffRow::Gap { hidden: vec![("delta".into(), 3, 3), ("eps".into(), 4, 4)] },
                DiffRow::Same { text: "zeta".into(), work_row: 5, base_row: 5 },
            ],
            hunks: vec![rext_core::DiffHunk {
                buffer_rows: 1..2,
                base_rows: 1..2,
                kind: rext_core::HunkKind::Modified,
            }],
            staged: vec![false],
        }]
    }

    #[test]
    fn flat_offsets_are_stable() {
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        // header + 4 rows + gap + 1 = 7 flat rows
        assert_eq!(flat.len(), 7);
        assert_eq!(flat_offset(&flat, 1, 2), "f.txt".len() + 1 + 2);
        // Gap expands.
        let mut ex = HashSet::new();
        ex.insert((PathBuf::from("f.txt"), 0));
        let flat2 = flatten(&files, &ex);
        assert_eq!(flat2.len(), 8);
        assert!(matches!(flat2[5], FlatRow::Same { .. }));
    }

    #[test]
    fn hunk_lookup_finds_del_and_add() {
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        assert_eq!(hunk_at(&files, &flat, 2), Some((0, 0)));
        assert_eq!(hunk_at(&files, &flat, 3), Some((0, 0)));
        // Context rows within CTX resolve to the adjacent hunk (Zed stages
        // the hunk under the caret, context included).
        assert_eq!(hunk_at(&files, &flat, 1), Some((0, 0)));
        assert_eq!(hunk_at(&files, &flat, 0), None);
    }

    #[test]
    fn flat_slice_roundtrip() {
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        let all = flat_slice(&flat, 0, usize::MAX);
        assert!(all.contains("BETA"));
        let line = flat_slice(&flat, flat_offset(&flat, 3, 0), flat_offset(&flat, 3, 4));
        assert_eq!(line, "BETA");
    }
}
