#![allow(non_snake_case)]
//! Unified diff viewer (Zed `ProjectDiff` shape): one section per changed
//! file (Zed `DiffMultibuffer` excerpts), each hunk with ±3 context lines
//! (Zed `build_excerpt_ranges`), unchanged gaps collapsed into click-to-
//! expand rows (Zed `ExpandExcerpt`). Hunk washes use the translucent bg
//! variants so full-brightness text stays readable. Clicking a file header
//! opens that file in the editor.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::*;

use crate::chrome::{layout::*, zed_chrome};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;

const CTX: usize = 3;

#[derive(Clone)]
enum DiffRow {
    FileHeader(PathBuf),
    Same(String),
    Del(String),
    Add(String),
    Gap { hidden: Vec<String> },
}

struct FileDiff {
    path: PathBuf,
    rows: Vec<DiffRow>,
}

fn file_diff(root: &std::path::Path, rel: &PathBuf) -> FileDiff {
    let mut rows: Vec<DiffRow> = Vec::new();
    let Some(view) = rext_core::git::hunk_view(root, rel) else {
        return FileDiff { path: rel.clone(), rows };
    };
    let base = view.base_lines;
    let work = view.work_lines;
    let mut hunks: Vec<&rext_core::DiffHunk> = view.hunks.hunks.iter().collect();
    hunks.sort_by_key(|h| h.buffer_rows.start);
    let mut work_cur = 0usize;
    for hunk in hunks {
        let same_work = work_cur..hunk.buffer_rows.start.min(work.len());
        let same_list: Vec<String> = same_work
            .filter_map(|r| work.get(r).cloned())
            .collect();
        if same_list.len() > 2 * CTX {
            for l in same_list.iter().take(CTX) {
                rows.push(DiffRow::Same(l.clone()));
            }
            rows.push(DiffRow::Gap {
                hidden: same_list
                    .iter()
                    .skip(CTX)
                    .take(same_list.len().saturating_sub(2 * CTX))
                    .cloned()
                    .collect(),
            });
            for l in same_list.iter().skip(same_list.len().saturating_sub(CTX)) {
                rows.push(DiffRow::Same(l.clone()));
            }
        } else {
            for l in same_list {
                rows.push(DiffRow::Same(l));
            }
        }
        work_cur = hunk.buffer_rows.end;
        for r in hunk.base_rows.clone() {
            if let Some(l) = base.get(r) {
                rows.push(DiffRow::Del(l.clone()));
            }
        }
        for r in hunk.buffer_rows.clone() {
            if let Some(l) = work.get(r) {
                rows.push(DiffRow::Add(l.clone()));
            }
        }
    }
    let tail: Vec<String> = work.get(work_cur..).unwrap_or(&[]).iter().cloned().collect();
    if tail.len() > CTX {
        for l in tail.iter().take(CTX) {
            rows.push(DiffRow::Same(l.clone()));
        }
        rows.push(DiffRow::Gap { hidden: tail.iter().skip(CTX).cloned().collect() });
    } else {
        for l in tail {
            rows.push(DiffRow::Same(l));
        }
    }
    // Fold the leading head: keep only trailing CTX context lines.
    let mut head_same = 0usize;
    for r in &rows {
        if matches!(r, DiffRow::Same(_)) {
            head_same += 1;
        } else {
            break;
        }
    }
    if head_same > CTX {
        let rest: Vec<DiffRow> = rows.drain(head_same - CTX..).collect();
        let hidden: Vec<String> = rows
            .drain(..)
            .filter_map(|r| match r {
                DiffRow::Same(l) => Some(l),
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
    FileDiff { path: rel.clone(), rows }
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
        if fd.rows.iter().any(|r| matches!(r, DiffRow::Del(_) | DiffRow::Add(_))) {
            files.push(fd);
        }
    }
    files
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
    // Keyed by (file path, gap index within that file).
    let expanded: Rc<RefCell<HashSet<(PathBuf, usize)>>> =
        remember_with_key("rext:udiff_expanded", || RefCell::new(HashSet::new()));
    let scroll: Rc<Cell<usize>> = remember_with_key("rext:udiff_scroll", || Cell::new(0));
    let metrics: Rc<RefCell<LineMetricsCache>> =
        remember_with_key("rext:udiff_metrics", || RefCell::new(LineMetricsCache::default()));

    let header = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(10.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER))
    .child((
        Text(format!("{} files — unified diff", files.len()))
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        Spacer(),
        Text("uncommitted changes".to_string())
            .size(Sp(11.0))
            .color(th.on_surface_variant),
    ));

    let f_paint = files.clone();
    let e_paint = expanded.clone();
    let s_paint = scroll.clone();
    let m_paint = metrics.clone();
    let f_click = files.clone();
    let e_click = expanded.clone();
    let s_scroll_click = scroll.clone();
    let s_click = scroll.clone();
    let s_open = session.clone();
    let body = Canvas(
        Modifier::new()
            .fill_max_size()
            .background(chrome.editor_bg)
            .overflow(repose_core::Overflow::Clip)
            .focusable(true)
            .on_scroll(move |delta: Vec2| {
                let rows = (delta.y / LINE_H).round() as isize;
                if rows != 0 {
                    let cur = s_scroll_click.get() as isize;
                    s_scroll_click.set((cur + rows).max(0) as usize);
                    repose_core::request_frame();
                }
                Vec2::ZERO
            })
            .on_pointer_down(move |ev: PointerEvent| {
                if !matches!(ev.event, PointerEventKind::Down(PointerButton::Primary)) {
                    return;
                }
                let row = (ev.position.y / LINE_H) as usize + s_click.get();
                let flat = flatten(&f_click, &e_click.borrow());
                match flat.get(row) {
                    Some(DiffRow::Gap { .. }) => {
                        if let Some(key) = gap_key(&f_click, &e_click.borrow(), row) {
                            e_click.borrow_mut().insert(key);
                            repose_core::request_frame();
                            ev.consume();
                        }
                    }
                    Some(DiffRow::FileHeader(path)) => {
                        let root = s_open.ws.borrow().root.clone();
                        s_open.open_file(&root.join(path));
                        ev.consume();
                    }
                    _ => {}
                }
            }),
        move |scope: &mut DrawScope| {
            paint_unified(
                scope,
                &flatten(&f_paint, &e_paint.borrow()),
                &chrome,
                s_paint.get(),
                &mut m_paint.borrow_mut(),
            );
        },
    );

    Column(Modifier::new().fill_max_size()).child((header, body))
}

/// (path, gap-index) key for the gap visible at `flat_row`.
fn gap_key(files: &[FileDiff], expanded: &HashSet<(PathBuf, usize)>, flat_row: usize) -> Option<(PathBuf, usize)> {
    let mut flat = 0usize;
    for f in files {
        flat += 1; // header
        let mut gap_idx = 0usize;
        for r in &f.rows {
            match r {
                DiffRow::Gap { hidden } => {
                    if expanded.contains(&(f.path.clone(), gap_idx)) {
                        flat += hidden.len();
                    } else {
                        if flat == flat_row {
                            return Some((f.path.clone(), gap_idx));
                        }
                        flat += 1;
                    }
                    gap_idx += 1;
                }
                _ => flat += 1,
            }
        }
    }
    None
}

fn flatten(files: &[FileDiff], expanded: &HashSet<(PathBuf, usize)>) -> Vec<DiffRow> {
    let mut out = Vec::new();
    for f in files {
        out.push(DiffRow::FileHeader(f.path.clone()));
        let mut gap_idx = 0usize;
        for r in &f.rows {
            match r {
                DiffRow::Gap { hidden } => {
                    if expanded.contains(&(f.path.clone(), gap_idx)) {
                        out.extend(hidden.iter().cloned().map(DiffRow::Same));
                    } else {
                        out.push(r.clone());
                    }
                    gap_idx += 1;
                }
                _ => out.push(r.clone()),
            }
        }
    }
    out
}

fn paint_unified(
    scope: &mut DrawScope,
    rows: &[DiffRow],
    chrome: &crate::chrome::EditorChrome,
    scroll: usize,
    _cache: &mut LineMetricsCache,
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

    for (i, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let y = i as f32 * LINE_H;
        match row {
            DiffRow::FileHeader(path) => {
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
            DiffRow::Gap { hidden } => {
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
            DiffRow::Same(_) | DiffRow::Del(_) | DiffRow::Add(_) => {
                let (sign, wash, sign_color) = match row {
                    DiffRow::Same(_) => (" ", None, chrome.gutter_fg),
                    DiffRow::Del(_) => ("-", Some(chrome.diff_deleted_bg), chrome.diff_deleted),
                    DiffRow::Add(_) => ("+", Some(chrome.diff_added_bg), chrome.diff_added),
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
                scope.draw_text(
                    sign.to_string(),
                    Vec2 { x: GUTTER_PAD, y: y + baseline },
                    sign_color,
                    Px(FONT_PX * 0.85),
                );
                let text = match row {
                    DiffRow::Same(l) | DiffRow::Del(l) | DiffRow::Add(l) => l,
                    _ => unreachable!(),
                };
                if !text.is_empty() {
                    scope.draw_text_with_family(
                        text.clone(),
                        Vec2 { x: text_x, y: y + baseline },
                        chrome.text,
                        Px(FONT_PX),
                        CODE_FAMILY,
                    );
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
