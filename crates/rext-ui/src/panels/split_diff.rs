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

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::*;
use rext_core::{Cmd, Point};

use crate::chrome::{layout::*, zed_chrome};
use crate::keymap::{self, AppAction};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;
use crate::symbols::{AppIcon, Symbols, tip_box};
use repose_ui::TextStyle;

/// Tab key for per-tab remembered state (scroll/expansion/selection).
/// Shared with the find bar so bar-driven jumps reveal in the same space.
pub fn tab_key_for(target: &DiffTarget, only: Option<&PathBuf>) -> String {
    match target {
        DiffTarget::Uncommitted => "uncommitted".to_string(),
        DiffTarget::Staged => "staged".to_string(),
        DiffTarget::Unstaged => "unstaged".to_string(),
        DiffTarget::Solo => format!(
            "solo:{}",
            only.map(|p| p.display().to_string()).unwrap_or_default()
        ),
        DiffTarget::Commit(sha) => format!("commit:{sha}"),
        DiffTarget::Stash(i) => format!("stash:{i}"),
    }
}

const CTX: usize = 3;

#[derive(Clone)]
enum DiffRow {
    Same {
        text: String,
        work_row: usize,
        base_row: usize,
    },
    Del {
        text: String,
        hunk: usize,
        base_row: usize,
    },
    Add {
        text: String,
        work_row: usize,
    },
    Gap {
        hidden: Vec<(String, usize, usize)>,
    },
}

pub struct FileDiff {
    pub path: PathBuf,
    rows: Vec<DiffRow>,
    /// Hunk index per Del/Add row position (parallel to rows).
    hunks: Vec<rext_core::DiffHunk>,
    staged: Vec<bool>,
    /// False for commit/stash changeviews (Zed read-only diff editor).
    editable: bool,
    /// Short label for the tab header (commit sha / stash name).
    origin: Option<String>,
}

/// Zed buffer-header hit zones on a file header row, left to right
/// (Zed render_buffer_header: chevron, stage checkbox, filename).
/// x is canvas px from the panel's left edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderHit {
    Fold,
    Stage,
    Open,
}

/// Classify an x position on a file header row (Zed header control
/// layout: chevron at the gutter slot, stage checkbox next, filename
/// fills the rest).
pub fn header_hit_at(x: f32) -> HeaderHit {
    if x < 22.0 {
        HeaderHit::Fold
    } else if x < 42.0 {
        HeaderHit::Stage
    } else {
        HeaderHit::Open
    }
}

/// Which side-pair the diff view shows (Zed DiffTarget / DiffBase).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffTarget {
    /// HEAD ↔ worktree (Zed ProjectDiff / Uncommitted).
    Uncommitted,
    /// HEAD ↔ index (Zed StagedDiff).
    Staged,
    /// index ↔ worktree (Zed UnstagedDiff).
    Unstaged,
    /// Single file working diff (Zed SoloDiffView).
    Solo,
    /// Past commit old ↔ new (Zed CommitView, read-only).
    Commit(String),
    /// Stash base ↔ stash (Zed CommitView stash, read-only).
    Stash(usize),
}

/// (hunks, staged flags, base lines, work lines) for one file.
fn diff_source(
    session: &SessionRef,
    target: &DiffTarget,
    root: &std::path::Path,
    rel: &PathBuf,
) -> Option<(
    Vec<rext_core::DiffHunk>,
    Vec<bool>,
    Vec<String>,
    Vec<String>,
)> {
    use rext_core::Buffer;
    match target {
        DiffTarget::Uncommitted | DiffTarget::Solo => {
            let view = rext_core::git::hunk_view(root, rel)?;
            let mut work = view.work_lines.clone();
            // Unsaved buffer wins over disk (Zed edits the live buffer).
            if let Some(live) = session.work_text_of(rel) {
                let live_lines: Vec<String> = live.lines().map(|s| s.to_string()).collect();
                if live_lines != work {
                    let base_text = view.base_lines.join("\n");
                    let buf = Buffer::from_str(&live);
                    let hunks = rext_core::compute_diff(&base_text, &buf);
                    let n = hunks.hunks.len();
                    work = live_lines;
                    return Some((hunks.hunks, vec![false; n], view.base_lines, work));
                }
            }
            Some((view.hunks.hunks, view.staged, view.base_lines, work))
        }
        DiffTarget::Staged => {
            let t = rext_core::git::file_texts(root, rel)?;
            let buf = Buffer::from_str(&t.index);
            let hunks = rext_core::compute_diff(&t.base, &buf);
            let (hunks, n) = split_hunks(hunks);
            let base = t.base.lines().map(|s| s.to_string()).collect();
            let work = t.index.lines().map(|s| s.to_string()).collect();
            Some((hunks, vec![true; n], base, work))
        }
        DiffTarget::Unstaged => {
            let t = rext_core::git::file_texts(root, rel)?;
            let mut work_text = t.work.clone();
            if let Some(live) = session.work_text_of(rel) {
                work_text = live;
            }
            let buf = Buffer::from_str(&work_text);
            let hunks = rext_core::compute_diff(&t.index, &buf);
            let (hunks, n) = split_hunks(hunks);
            let base = t.index.lines().map(|s| s.to_string()).collect();
            let work = work_text.lines().map(|s| s.to_string()).collect();
            Some((hunks, vec![false; n], base, work))
        }
        DiffTarget::Commit(sha) => {
            let old = rext_core::git::blob_at(root, sha, rel, true).unwrap_or_default();
            let new = rext_core::git::blob_at(root, sha, rel, false).unwrap_or_default();
            let buf = Buffer::from_str(&new);
            let hunks = rext_core::compute_diff(&old, &buf);
            let (hunks, n) = split_hunks(hunks);
            Some((
                hunks,
                vec![false; n],
                old.lines().map(|s| s.to_string()).collect(),
                new.lines().map(|s| s.to_string()).collect(),
            ))
        }
        DiffTarget::Stash(index) => {
            let files = rext_core::git::stash_files(root, *index);
            let f = files.iter().find(|f| &f.path == rel)?;
            let old = f.old_text.clone().unwrap_or_default();
            let new = f.new_text.clone().unwrap_or_default();
            let buf = Buffer::from_str(&new);
            let hunks = rext_core::compute_diff(&old, &buf);
            let (hunks, n) = split_hunks(hunks);
            Some((
                hunks,
                vec![false; n],
                old.lines().map(|s| s.to_string()).collect(),
                new.lines().map(|s| s.to_string()).collect(),
            ))
        }
    }
}

fn split_hunks(h: rext_core::BufferDiff) -> (Vec<rext_core::DiffHunk>, usize) {
    let n = h.hunks.len();
    (h.hunks, n)
}

fn file_diff(session: &SessionRef, target: &DiffTarget, rel: &PathBuf) -> FileDiff {
    let root = session.ws.borrow().root.clone();
    let (hunks, staged, base, work) = match diff_source(session, target, &root, rel) {
        Some(v) => v,
        None => {
            return FileDiff {
                path: rel.clone(),
                rows: Vec::new(),
                hunks: Vec::new(),
                staged: Vec::new(),
                editable: true,
                origin: None,
            };
        }
    };
    let mut rows: Vec<DiffRow> = Vec::new();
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
                rows.push(DiffRow::Same {
                    text: t.clone(),
                    work_row: *r,
                    base_row: *b,
                });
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
                rows.push(DiffRow::Same {
                    text: t.clone(),
                    work_row: *r,
                    base_row: *b,
                });
            }
        } else {
            for (t, r, b) in same_list {
                rows.push(DiffRow::Same {
                    text: t,
                    work_row: r,
                    base_row: b,
                });
            }
        }
        work_cur = hunk.buffer_rows.end;
        base_cur = hunk.base_rows.end;
        for r in hunk.base_rows.clone() {
            if let Some(l) = base.get(r) {
                rows.push(DiffRow::Del {
                    text: l.clone(),
                    hunk: hi,
                    base_row: r,
                });
            }
        }
        for r in hunk.buffer_rows.clone() {
            if let Some(l) = work.get(r) {
                rows.push(DiffRow::Add {
                    text: l.clone(),
                    work_row: r,
                });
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
            rows.push(DiffRow::Same {
                text: t.clone(),
                work_row: *r,
                base_row: *b,
            });
        }
        rows.push(DiffRow::Gap {
            hidden: tail.iter().skip(CTX).cloned().collect(),
        });
    } else {
        for (t, r, b) in tail {
            rows.push(DiffRow::Same {
                text: t,
                work_row: r,
                base_row: b,
            });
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
                DiffRow::Same {
                    text,
                    work_row,
                    base_row,
                } => Some((text, work_row, base_row)),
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
    FileDiff {
        path: rel.clone(),
        rows,
        hunks,
        staged,
        editable: true,
        origin: None,
    }
}

/// Attach target-derived flags (editability + origin label).
fn with_target(mut fd: FileDiff, target: &DiffTarget) -> FileDiff {
    match target {
        DiffTarget::Commit(sha) => {
            fd.editable = false;
            fd.origin = Some(sha.chars().take(7).collect());
        }
        DiffTarget::Stash(i) => {
            fd.editable = false;
            fd.origin = Some(format!("stash@{{{i}}}"));
        }
        _ => {}
    }
    fd
}

pub fn collect(session: &SessionRef, target: &DiffTarget, only: Option<&PathBuf>) -> Vec<FileDiff> {
    session.refresh_git();
    let root = session.ws.borrow().root.clone();
    let mut rels: Vec<PathBuf> = Vec::new();
    match target {
        DiffTarget::Uncommitted | DiffTarget::Staged | DiffTarget::Unstaged => {
            let entries = session.git_entries.borrow().clone();
            for e in entries.iter() {
                let has = match target {
                    DiffTarget::Staged => e.staging.has_staged(),
                    DiffTarget::Unstaged => e.staging.has_unstaged(),
                    // Zed DiffBase::Head: every changed entry (staged
                    // included) — `git stage .` must not empty the tab.
                    _ => {
                        e.staging.has_staged() || e.staging.has_unstaged() || e.status.is_created()
                    }
                };
                if has && only.is_none_or(|o| o == &e.path) {
                    rels.push(e.path.clone());
                }
            }
        }
        DiffTarget::Solo => {
            if let Some(o) = only {
                rels.push(o.clone());
            }
        }
        DiffTarget::Commit(sha) => {
            for f in rext_core::git::commit_files(&root, sha) {
                if f.old_text != f.new_text && only.is_none_or(|o| o == &f.path) {
                    rels.push(f.path);
                }
            }
        }
        DiffTarget::Stash(index) => {
            for f in rext_core::git::stash_files(&root, *index) {
                if only.is_none_or(|o| o == &f.path) {
                    rels.push(f.path);
                }
            }
        }
    }
    let mut files: Vec<FileDiff> = Vec::new();
    for rel in rels {
        let fd = with_target(file_diff(session, target, &rel), target);
        if fd
            .rows
            .iter()
            .any(|r| matches!(r, DiffRow::Del { .. } | DiffRow::Add { .. }))
        {
            files.push(fd);
        }
    }
    files
}

/// Flat paint row with its source location.
#[derive(Clone)]
pub enum FlatRow {
    FileHeader(PathBuf),
    Same {
        text: String,
        file: usize,
        work_row: usize,
        base_row: usize,
    },
    Del {
        text: String,
        file: usize,
        hunk: usize,
        base_row: usize,
    },
    Add {
        text: String,
        file: usize,
        work_row: usize,
    },
    Gap {
        file: usize,
        gap: usize,
        hidden: Vec<(String, usize, usize)>,
    },
}

pub fn flatten(files: &[FileDiff], expanded: &HashSet<(PathBuf, usize)>) -> Vec<FlatRow> {
    flatten_folded(files, expanded, &HashSet::new())
}

/// Zed fold_buffer-aware flatten: folded files emit their header only.
pub fn flatten_folded(
    files: &[FileDiff],
    expanded: &HashSet<(PathBuf, usize)>,
    folded: &HashSet<PathBuf>,
) -> Vec<FlatRow> {
    let mut out = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        out.push(FlatRow::FileHeader(f.path.clone()));
        // Zed fold_buffer: folded files hide all rows under the header.
        if folded.contains(&f.path) {
            continue;
        }
        let mut gap_idx = 0usize;
        for r in &f.rows {
            match r {
                DiffRow::Gap { hidden } => {
                    if expanded.contains(&(f.path.clone(), gap_idx)) {
                        for (t, wr, br) in hidden {
                            out.push(FlatRow::Same {
                                text: t.clone(),
                                file: fi,
                                work_row: *wr,
                                base_row: *br,
                            });
                        }
                    } else {
                        out.push(FlatRow::Gap {
                            file: fi,
                            gap: gap_idx,
                            hidden: hidden.clone(),
                        });
                    }
                    gap_idx += 1;
                }
                DiffRow::Same {
                    text,
                    work_row,
                    base_row,
                } => out.push(FlatRow::Same {
                    text: text.clone(),
                    file: fi,
                    work_row: *work_row,
                    base_row: *base_row,
                }),
                DiffRow::Del {
                    text,
                    hunk,
                    base_row,
                } => out.push(FlatRow::Del {
                    text: text.clone(),
                    file: fi,
                    hunk: *hunk,
                    base_row: *base_row,
                }),
                DiffRow::Add { text, work_row } => out.push(FlatRow::Add {
                    text: text.clone(),
                    file: fi,
                    work_row: *work_row,
                }),
            }
        }
    }
    out
}

/// Split-view row: Zed pairs LHS base excerpts with RHS work excerpts so a
/// modified line shares one screen row on both sides (5248 ↔ 5305), instead
/// of stacking Del blocks above Add blocks.
#[derive(Clone)]
pub enum SplitRow {
    Header(PathBuf),
    Gap {
        file: usize,
        gap: usize,
        hidden: Vec<(String, usize, usize)>,
    },
    Same {
        text: String,
        file: usize,
        work_row: usize,
        base_row: usize,
    },
    Change {
        del: Option<DelSide>,
        add: Option<AddSide>,
    },
}

#[derive(Clone)]
struct DelSide {
    text: String,
    file: usize,
    hunk: usize,
    base_row: usize,
}

#[derive(Clone)]
struct AddSide {
    text: String,
    file: usize,
    work_row: usize,
}

/// Zip flat Del/Add runs per hunk into shared screen rows (Zed LHS/RHS
/// excerpt pairing). Same/Header/Gap pass through; leftover dels (pure
/// deletion) and adds (pure addition) ride alone with an empty other side.
pub fn pair_split(files: &[FileDiff], flat: &[FlatRow]) -> Vec<SplitRow> {
    fn hunk_of_add(files: &[FileDiff], file: usize, work_row: usize) -> Option<usize> {
        files
            .get(file)?
            .hunks
            .iter()
            .position(|h| h.buffer_rows.contains(&work_row))
    }
    let mut out = Vec::new();
    // Pending dels per (file, hunk), in row order.
    let mut pending: Vec<((usize, usize), DelSide)> = Vec::new();
    let flush = |out: &mut Vec<SplitRow>, pending: &mut Vec<((usize, usize), DelSide)>| {
        for (_, d) in pending.drain(..) {
            out.push(SplitRow::Change {
                del: Some(d),
                add: None,
            });
        }
    };
    for r in flat {
        match r {
            FlatRow::FileHeader(p) => {
                flush(&mut out, &mut pending);
                out.push(SplitRow::Header(p.clone()));
            }
            FlatRow::Gap { file, gap, hidden } => {
                flush(&mut out, &mut pending);
                out.push(SplitRow::Gap {
                    file: *file,
                    gap: *gap,
                    hidden: hidden.clone(),
                });
            }
            FlatRow::Same {
                text,
                file,
                work_row,
                base_row,
            } => {
                flush(&mut out, &mut pending);
                out.push(SplitRow::Same {
                    text: text.clone(),
                    file: *file,
                    work_row: *work_row,
                    base_row: *base_row,
                });
            }
            FlatRow::Del {
                text,
                file,
                hunk,
                base_row,
            } => {
                pending.push((
                    (*file, *hunk),
                    DelSide {
                        text: text.clone(),
                        file: *file,
                        hunk: *hunk,
                        base_row: *base_row,
                    },
                ));
            }
            FlatRow::Add {
                text,
                file,
                work_row,
            } => {
                let key = hunk_of_add(files, *file, *work_row).map(|hi| (*file, hi));
                let pos = key.and_then(|k| pending.iter().position(|(pk, _)| *pk == k));
                let del = pos.map(|i| pending.remove(i).1);
                out.push(SplitRow::Change {
                    del,
                    add: Some(AddSide {
                        text: text.clone(),
                        file: *file,
                        work_row: *work_row,
                    }),
                });
            }
        }
    }
    flush(&mut out, &mut pending);
    out
}

/// Right-side visible text (Zed RHS hides deleted text; del-only rows are
/// empty, marked by a gutter pill instead).
fn split_right_text(r: &SplitRow) -> String {
    match r {
        SplitRow::Header(p) => p.display().to_string(),
        SplitRow::Same { text, .. } => text.clone(),
        SplitRow::Change { add, .. } => add.as_ref().map(|a| a.text.clone()).unwrap_or_default(),
        SplitRow::Gap { hidden, .. } => format!("{} unchanged lines", hidden.len()),
    }
}

/// Char offset of (pair row, col) in right-side space.
fn split_offset(pairs: &[SplitRow], row: usize, col: usize) -> usize {
    let mut off = 0usize;
    for (i, r) in pairs.iter().enumerate() {
        let len = split_right_text(r).chars().count();
        if i == row {
            return off + col.min(len);
        }
        off += len + 1;
    }
    off
}

/// (pair row, col) at a right-side offset.
fn split_point_at(pairs: &[SplitRow], off: usize) -> Option<(usize, usize)> {
    let mut cur = 0usize;
    for (i, r) in pairs.iter().enumerate() {
        let len = split_right_text(r).chars().count();
        if off <= cur + len {
            return Some((i, (off - cur).min(len)));
        }
        cur += len + 1;
    }
    None
}

/// Map a split-space selection to a buffer range (Zed excerpt selection
/// → real buffer). Endpoints on del-only rows clamp to the nearest editable
/// boundary in scan order.
fn split_range_to_buffer(pairs: &[SplitRow], lo: usize, hi: usize) -> Option<(Point, Point)> {
    let (r0, c0) = split_point_at(pairs, lo)?;
    let (r1, c1) = split_point_at(pairs, hi)?;
    let work_at = |r: usize| -> Option<(usize, usize)> {
        match pairs.get(r) {
            Some(SplitRow::Same { work_row, text, .. }) => Some((*work_row, text.chars().count())),
            Some(SplitRow::Change { add: Some(a), .. }) => {
                Some((a.work_row, a.text.chars().count()))
            }
            _ => None,
        }
    };
    let (sr, sc) = match work_at(r0) {
        Some((w, len)) => (w, c0.min(len)),
        None => {
            let nr = (r0..pairs.len()).find(|&i| work_at(i).is_some())?;
            (work_at(nr)?.0, 0)
        }
    };
    let (er, ec) = match work_at(r1) {
        Some((w, len)) => (w, c1.min(len)),
        None => {
            let nr = (0..=r1).rev().find(|&i| work_at(i).is_some())?;
            let (w, len) = work_at(nr)?;
            (w, if nr == r0 { c0.min(len) } else { len })
        }
    };
    let s = Point {
        row: sr,
        column: sc,
    };
    let e = Point {
        row: er,
        column: ec,
    };
    Some(if (sr, sc) <= (er, ec) { (s, e) } else { (e, s) })
}

fn split_slice(pairs: &[SplitRow], lo: usize, hi: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut off = 0usize;
    for r in pairs {
        let t = split_right_text(r);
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

/// Pair row of the diff caret (work-side only; del-only rows carry no caret).
pub fn caret_pair_row(
    session: &SessionRef,
    files: &[FileDiff],
    pairs: &[SplitRow],
) -> Option<usize> {
    let (path, work_row, _) = session.diff_caret()?;
    let fi = files.iter().position(|f| f.path == path)?;
    pairs.iter().position(|r| match r {
        SplitRow::Same {
            file, work_row: w, ..
        } => *file == fi && *w == work_row,
        SplitRow::Change { add: Some(a), .. } => a.file == fi && a.work_row == work_row,
        _ => false,
    })
}

/// Zed buffer search inside the diff: match list over the painted rows
/// (work-side text; base-only Del text is searchable too via the left
/// pane, but caret jumps land on the work side like Zed's RHS editor).
/// Each entry is (paint row, side, start col, end col, file, work row or
/// None). Side 0 = left/base (split) or single (unified), 1 = right/work.
/// Order per row is left-then-right so the paint loop's counter and the
/// step index agree on which match is active.
pub fn diff_find_matches(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    split: bool,
) -> Vec<(usize, u8, usize, usize, usize, Option<usize>)> {
    let Some(query) = find_search_query(session) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if split {
        let pairs = pair_split(files, flat);
        for (i, r) in pairs.iter().enumerate() {
            match r {
                SplitRow::Same {
                    text,
                    file,
                    work_row,
                    ..
                } => {
                    for m in query.find_in_line(text) {
                        out.push((
                            i,
                            0,
                            byte_to_col(text, m.start),
                            byte_to_col(text, m.end),
                            *file,
                            Some(*work_row),
                        ));
                    }
                    for m in query.find_in_line(text) {
                        out.push((
                            i,
                            1,
                            byte_to_col(text, m.start),
                            byte_to_col(text, m.end),
                            *file,
                            Some(*work_row),
                        ));
                    }
                }
                SplitRow::Change { del, add } => {
                    if let Some(d) = del {
                        for m in query.find_in_line(&d.text) {
                            out.push((
                                i,
                                0,
                                byte_to_col(&d.text, m.start),
                                byte_to_col(&d.text, m.end),
                                d.file,
                                None,
                            ));
                        }
                    }
                    if let Some(a) = add {
                        for m in query.find_in_line(&a.text) {
                            out.push((
                                i,
                                1,
                                byte_to_col(&a.text, m.start),
                                byte_to_col(&a.text, m.end),
                                a.file,
                                Some(a.work_row),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    } else {
        for (i, r) in flat.iter().enumerate() {
            let (text, file, work) = match r {
                FlatRow::Same {
                    text,
                    file,
                    work_row,
                    ..
                } => (text.clone(), *file, Some(*work_row)),
                FlatRow::Add {
                    text,
                    file,
                    work_row,
                    ..
                } => (text.clone(), *file, Some(*work_row)),
                FlatRow::Del { text, file, .. } => (text.clone(), *file, None),
                _ => continue,
            };
            for m in query.find_in_line(&text) {
                out.push((
                    i,
                    0,
                    byte_to_col(&text, m.start),
                    byte_to_col(&text, m.end),
                    file,
                    work,
                ));
            }
        }
    }
    out
}

/// Step the find match inside the diff (Zed next/prev match): move the
/// diff caret to the match, mirror into the real buffer, reveal the row.
pub fn step_diff_find(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
    split: bool,
    dir: i32,
) {
    let matches = diff_find_matches(session, files, flat, split);
    if matches.is_empty() {
        return;
    }
    let n = matches.len();
    let cur = (*session.find_match_idx.get()).min(n - 1);
    let next = ((cur as i32 + dir).rem_euclid(n as i32)) as usize;
    session.find_match_idx.set(next);
    jump_diff_to_match(session, files, flat, scroll, split, next);
}

/// Jump the diff caret to find match `idx` (work-side caret + real buffer
/// mirror + Fit reveal of the paint row).
pub fn jump_diff_to_match(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
    split: bool,
    idx: usize,
) {
    let matches = diff_find_matches(session, files, flat, split);
    let Some((paint_row, _, sc, _ec, file, work)) = matches.get(idx).cloned() else {
        return;
    };
    // Fit-reveal the paint row in the painted space (pairs in split,
    // flat in unified) — Zed autoscroll reveals the match even when the
    // caret can't move (read-only DeletedHunk regions).
    let vis = session.diff_vis_rows.with(|v| *v).max(1);
    scroll.set(fit_row(scroll.get(), vis, paint_row));
    let Some(work_row) = work else {
        return;
    };
    let path = files[file].path.clone();
    session.set_diff_caret(Some((path.clone(), work_row, sc)));
    place_real_caret(session, &path, work_row, sc, false);
    session.bump();
}

/// Zed search::SelectAllMatches inside the diff: every find match maps
/// back to a buffer selection (multi-cursor, primary = last); the diff
/// caret lands on the last match and the row reveals.
/// Shared with the find bar (Alt+Enter in the field).
pub fn select_all_diff_find(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    split: bool,
) {
    use rext_core::Selection;
    let matches = diff_find_matches(session, files, flat, split);
    if matches.is_empty() {
        return;
    }
    // Group work-side matches per file; base-only hits have no buffer
    // position and are skipped (read-only DeletedHunk regions).
    let mut per_file: std::collections::HashMap<usize, Vec<(usize, usize, usize)>> =
        std::collections::HashMap::new();
    for (_, _, sc, ec, file, work) in &matches {
        if let Some(w) = work {
            per_file.entry(*file).or_default().push((*w, *sc, *ec));
        }
    }
    if per_file.is_empty() {
        return;
    }
    let root = session.ws.borrow().root.clone();
    let mut last: Option<(PathBuf, usize, usize)> = None;
    {
        let mut ws = session.ws.borrow_mut();
        for (file, ranges) in per_file.iter() {
            let path = files[*file].path.clone();
            let abs = root.join(&path);
            let id = ws
                .buffers
                .iter()
                .find_map(|(id, h)| {
                    if h.buffer.path() == Some(abs.as_path()) {
                        Some(*id)
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    rext_core::Buffer::open(&abs).ok().map(|b| {
                        let id = b.id;
                        ws.buffers.insert(id, rext_core::BufferHandle::new(b));
                        id
                    })
                });
            let Some(id) = id else { continue };
            let Some(h) = ws.buffers.get_mut(&id) else {
                continue;
            };
            let mut sels = Vec::new();
            for (row, sc, ec) in ranges {
                let prow = (*row).min(h.buffer.len_lines().saturating_sub(1));
                let llen = h.buffer.line_len(prow);
                let s = Point {
                    row: prow,
                    column: (*sc).min(llen),
                };
                let e = Point {
                    row: prow,
                    column: (*ec).min(llen),
                };
                let s = rext_core::clamp_point_pub(&h.buffer, s);
                let e = rext_core::clamp_point_pub(&h.buffer, e);
                let mut sel = Selection::caret(s);
                sel.set_head(e, rext_core::SelectionGoal::None);
                sels.push(sel);
            }
            if sels.is_empty() {
                continue;
            }
            h.history.seal();
            h.selections.replace_all_no_merge(sels);
            if let Some((lr, lc, _)) = ranges.last() {
                last = Some((path.clone(), *lr, *lc));
            }
            let _ = path;
        }
    }
    // Caret + reveal follow the last match (Zed rotation convention:
    // primary = last).
    if let Some((path, row, col)) = last {
        session.set_diff_caret(Some((path.clone(), row, col)));
        place_real_caret(session, &path, row, col, false);
    }
    session.bump();
}

/// Open (silently) or resolve the buffer id for a diff file path,
/// without disturbing the active tab.
fn diff_buffer_id(
    session: &SessionRef,
    root: &std::path::Path,
    path: &PathBuf,
) -> Option<rext_core::BufferId> {
    let abs = root.join(path);
    let mut ws = session.ws.borrow_mut();
    ws.buffers
        .iter()
        .find_map(|(id, h)| {
            if h.buffer.path() == Some(abs.as_path()) {
                Some(*id)
            } else {
                None
            }
        })
        .or_else(|| {
            rext_core::Buffer::open(&abs).ok().map(|b| {
                let id = b.id;
                ws.buffers.insert(id, rext_core::BufferHandle::new(b));
                id
            })
        })
}

/// Zed search::ReplaceNext inside the diff: replace the active work-side
/// match with the find-bar replacement (one undoable transaction), then
/// advance. Base-only hits are read-only: revealed, caret untouched.
pub fn replace_diff_find(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
    split: bool,
) {
    use rext_core::Edit;
    let matches = diff_find_matches(session, files, flat, split);
    if matches.is_empty() {
        return;
    }
    let n = matches.len();
    let idx = (*session.find_match_idx.get()).min(n - 1);
    let Some((paint_row, _, sc, ec, file, work)) = matches.get(idx).cloned() else {
        return;
    };
    let vis = session.diff_vis_rows.with(|v| *v).max(1);
    scroll.set(fit_row(scroll.get(), vis, paint_row));
    let Some(work_row) = work else {
        return;
    };
    let replacement = session.find_replace.get().clone();
    let root = session.ws.borrow().root.clone();
    let path = files[file].path.clone();
    let id = match diff_buffer_id(session, &root, &path) {
        Some(id) => id,
        None => return,
    };
    // Compiled query for regex capture expansion.
    let q = session.find_query.get().clone();
    let opts = rext_core::SearchOptions {
        case_sensitive: *session.find_case.get(),
        whole_word: *session.find_word.get(),
        ..Default::default()
    };
    let query = if *session.find_regex.get() {
        rext_core::SearchQuery::regex(&q, opts)
    } else {
        rext_core::SearchQuery::text(&q, opts)
    };
    let Ok(query) = query else {
        return;
    };
    {
        let mut ws = session.ws.borrow_mut();
        let Some(h) = ws.buffers.get_mut(&id) else {
            return;
        };
        let prow = work_row.min(h.buffer.len_lines().saturating_sub(1));
        let line = h.buffer.line(prow);
        let to_byte = |c: usize| line.chars().take(c).map(|c| c.len_utf8()).sum::<usize>();
        let hit = to_byte(sc)..to_byte(ec);
        let Some(rep) = query.replacement_for(&line, hit, &replacement) else {
            return;
        };
        let line_start = h.buffer.offset_of(Point {
            row: prow,
            column: 0,
        });
        let llen = h.buffer.line_len(prow);
        let (s, e) = (line_start + sc.min(llen), line_start + ec.min(llen));
        let caret = h.head();
        h.history.begin("replace", caret);
        let old = h.buffer.slice_chars(s, e);
        h.history
            .apply(&mut h.buffer, Edit::Delete { at: s, text: old });
        h.history
            .apply(&mut h.buffer, Edit::Insert { at: s, text: rep });
        h.history.commit(caret);
    }
    // Advance past the replaced match (it rarely re-matches); the next
    // match slides into this index.
    session.set_diff_caret(Some((path.clone(), work_row, sc)));
    place_real_caret(session, &path, work_row, sc, false);
    session.refresh_diffs();
    session.bump();
}

/// Zed search::ReplaceAll inside the diff: replace every work-side match,
/// grouped per file with one undoable transaction each.
pub fn replace_all_diff_find(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    split: bool,
) {
    use rext_core::Edit;
    let matches = diff_find_matches(session, files, flat, split);
    if matches.is_empty() {
        return;
    }
    let replacement = session.find_replace.get().clone();
    let q = session.find_query.get().clone();
    let opts = rext_core::SearchOptions {
        case_sensitive: *session.find_case.get(),
        whole_word: *session.find_word.get(),
        ..Default::default()
    };
    let query = if *session.find_regex.get() {
        rext_core::SearchQuery::regex(&q, opts)
    } else {
        rext_core::SearchQuery::text(&q, opts)
    };
    let Ok(query) = query else {
        return;
    };
    let root = session.ws.borrow().root.clone();
    let mut per_file: std::collections::HashMap<usize, Vec<(usize, usize, usize)>> =
        std::collections::HashMap::new();
    for (_, _, sc, ec, file, work) in &matches {
        if let Some(w) = work {
            per_file.entry(*file).or_default().push((*w, *sc, *ec));
        }
    }
    let mut count = 0usize;
    let mut touched = 0usize;
    for (file, ranges) in per_file.iter() {
        let path = files[*file].path.clone();
        let id = match diff_buffer_id(session, &root, &path) {
            Some(id) => id,
            None => continue,
        };
        let mut ws = session.ws.borrow_mut();
        let Some(h) = ws.buffers.get_mut(&id) else {
            continue;
        };
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for (row, sc, ec) in ranges {
            let prow = (*row).min(h.buffer.len_lines().saturating_sub(1));
            let line = h.buffer.line(prow);
            let to_byte = |c: usize| line.chars().take(c).map(|c| c.len_utf8()).sum::<usize>();
            let hit = to_byte(*sc)..to_byte(*ec);
            let Some(rep) = query.replacement_for(&line, hit, &replacement) else {
                continue;
            };
            let line_start = h.buffer.offset_of(Point {
                row: prow,
                column: 0,
            });
            let llen = h.buffer.line_len(prow);
            edits.push((
                line_start + (*sc).min(llen),
                line_start + (*ec).min(llen),
                rep,
            ));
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
        }
        h.history.commit(caret);
        count += edits.len();
        touched += 1;
    }
    session.ws.borrow_mut().status = format!("replaced {count} in {touched} files");
    session.refresh_diffs();
    session.bump();
}

/// Hunk index + file for a pair row.
pub fn hunk_at_pair(files: &[FileDiff], pairs: &[SplitRow], row: usize) -> Option<(usize, usize)> {
    match pairs.get(row)? {
        SplitRow::Change { del: Some(d), .. } => Some((d.file, d.hunk)),
        SplitRow::Change {
            del: None,
            add: Some(a),
        } => files
            .get(a.file)?
            .hunks
            .iter()
            .position(|h| h.buffer_rows.contains(&a.work_row))
            .map(|hi| (a.file, hi)),
        SplitRow::Change {
            del: None,
            add: None,
        } => None,
        SplitRow::Same { file, work_row, .. } => files
            .get(*file)?
            .hunks
            .iter()
            .position(|h| {
                h.buffer_rows.contains(work_row)
                    || (!h.buffer_rows.is_empty()
                        && *work_row >= h.buffer_rows.start.saturating_sub(CTX)
                        && *work_row < h.buffer_rows.end + CTX)
            })
            .map(|hi| (*file, hi)),
        _ => None,
    }
}

/// Nearest editable (Same / Change-with-add) pair row at/around `row`.
fn nearest_editable_pair(pairs: &[SplitRow], row: usize) -> Option<(usize, usize, usize)> {
    let at = |i: usize| match pairs.get(i) {
        Some(SplitRow::Same { file, work_row, .. }) => Some((*file, *work_row, 0)),
        Some(SplitRow::Change { add: Some(a), .. }) => {
            Some((a.file, a.work_row, a.text.chars().count()))
        }
        _ => None,
    };
    if row < pairs.len() {
        if let Some(hit) = at(row) {
            return Some(hit);
        }
        let mut d = 1usize;
        while row + d < pairs.len() || d <= row {
            if row + d < pairs.len() {
                if let Some(hit) = at(row + d) {
                    return Some(hit);
                }
            }
            if d <= row {
                if let Some(hit) = at(row - d) {
                    return Some(hit);
                }
            }
            d += 1;
            if d > pairs.len() {
                break;
            }
        }
    }
    None
}

fn pair_work_col(r: &SplitRow) -> (usize, usize) {
    match r {
        SplitRow::Same { work_row, text, .. } => (*work_row, text.chars().count()),
        SplitRow::Change { add: Some(a), .. } => (a.work_row, 0),
        _ => (0, 0),
    }
}

/// Keep the split caret visible with Fit semantics (Zed autoscroll on
/// caret motion — never fights wheel position, only reveals).
fn fit_split_visible(
    session: &SessionRef,
    files: &[FileDiff],
    pairs: &[SplitRow],
    scroll: &Rc<Cell<usize>>,
) {
    let vis = session.diff_vis_rows.with(|v| *v).max(1);
    if let Some(row) = caret_pair_row(session, files, pairs) {
        scroll.set(fit_row(scroll.get(), vis, row));
    }
}
/// Hunk index + file for the flat row (Del/Add rows carry it; Same rows
/// resolve via work_row → hunk containing it).
pub fn hunk_at(files: &[FileDiff], flat: &[FlatRow], row: usize) -> Option<(usize, usize)> {
    match flat.get(row)? {
        FlatRow::Del { file, hunk, .. } => Some((*file, *hunk)),
        FlatRow::Add { file, work_row, .. } => files
            .get(*file)?
            .hunks
            .iter()
            .position(|h| h.buffer_rows.contains(work_row))
            .map(|hi| (*file, hi)),
        FlatRow::Same { file, work_row, .. } => files
            .get(*file)?
            .hunks
            .iter()
            .position(|h| {
                h.buffer_rows.contains(work_row)
                    || (!h.buffer_rows.is_empty()
                        && *work_row >= h.buffer_rows.start.saturating_sub(CTX)
                        && *work_row < h.buffer_rows.end + CTX)
            })
            .map(|hi| (*file, hi)),
        _ => None,
    }
}

/// Zed pane-item entry: renders the diff for one workspace tab.
pub fn DiffTabPanel(session: SessionRef, target: DiffTarget, only: Option<PathBuf>) -> View {
    SplitDiffPanel(session, target, only)
}

pub fn SplitDiffPanel(session: SessionRef, target: DiffTarget, only: Option<PathBuf>) -> View {
    let th = theme();
    let chrome = zed_chrome();
    session.refresh_diffs();
    let files = Rc::new(collect(&session, &target, only.as_ref()));
    if files.is_empty() {
        let empty = match &target {
            DiffTarget::Commit(_) | DiffTarget::Stash(_) => "No changes in this commit.",
            DiffTarget::Staged => "No staged changes.",
            DiffTarget::Unstaged => "No unstaged changes.",
            _ => "No uncommitted changes.",
        };
        return Column(
            Modifier::new()
                .fill_max_size()
                .background(th.surface_container_low),
        )
        .child(
            Box(Modifier::new().fill_max_size().padding(Dp(16.0))).child(
                Text(empty.to_string())
                    .size(Sp(12.5))
                    .color(th.on_surface_variant),
            ),
        );
    }

    // Per-tab view state (Zed per-item excerpt state): scroll, expansion
    // and selection are keyed by tab identity so switching tabs restores
    // each tab's position instead of sharing one global offset.
    let tab_key = tab_key_for(&target, only.as_ref());
    // Zed move_to_entry autoscroll: opening a tab lands the caret on the
    // first hunk of the focused file and centers it.
    let want_focus = only
        .clone()
        .or_else(|| files.first().map(|f| f.path.clone()));
    if let Some(focus) = want_focus {
        let caret_file = session.diff_caret().map(|(p, _, _)| p);
        if caret_file.as_ref() != Some(&focus) {
            let row = files
                .iter()
                .find(|f| f.path == focus)
                .and_then(|f| f.hunks.iter().map(|h| h.buffer_rows.start).min())
                .unwrap_or(0);
            session.set_diff_caret(Some((focus, row, 0)));
        }
    }
    let expanded: Rc<RefCell<HashSet<(PathBuf, usize)>>> =
        remember_with_key(format!("rext:udiff_expanded:{tab_key}"), || {
            RefCell::new(HashSet::new())
        });
    let scroll: Rc<Cell<usize>> =
        remember_with_key(format!("rext:udiff_scroll:{tab_key}"), || Cell::new(0));
    let metrics: Rc<RefCell<LineMetricsCache>> = remember_with_key("rext:udiff_metrics", || {
        RefCell::new(LineMetricsCache::default())
    });
    // Diff-tab selection (char offsets into the flat visible text).
    // Zed selections live in the multibuffer; ours map back to the file.
    let diff_sel: Rc<RefCell<Option<(usize, usize)>>> =
        remember_with_key(format!("rext:udiff_sel:{tab_key}"), || RefCell::new(None));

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
        // Zed DiffStyleControls: icon toggle (Split / Unified), joined
        // container with the active side highlighted.
        {
            let s = s_toggle.clone();
            Box(Modifier::new()
                .clip_rounded(Dp(8.0))
                .background(th.surface_container_high)
                .gap(Dp(1.0))
                .align_items(AlignItems::CENTER))
            .child(
                Row(Modifier::new().gap(Dp(1.0)).align_items(AlignItems::CENTER)).child((
                    {
                        let s = s.clone();
                        tip_box(
                            "diff_style_split".to_string(),
                            "Split view (HEAD ↔ working copy)",
                            Box(Modifier::new()
                                .size(Dp(26.0), Dp(24.0))
                                .clip_rounded(Dp(7.0))
                                .align_items(AlignItems::CENTER)
                                .justify_content(JustifyContent::CENTER)
                                .background(if split {
                                    th.secondary_container
                                } else {
                                    Color::TRANSPARENT
                                })
                                .on_click(move || {
                                    s.diff_split.set(true);
                                    s.bump();
                                }))
                            .child(
                                AppIcon(Symbols::vertical_split, 16.0).color(if split {
                                    th.on_surface
                                } else {
                                    th.on_surface_variant
                                }),
                            ),
                        )
                    },
                    {
                        let s = s.clone();
                        tip_box(
                            "diff_style_unified".to_string(),
                            "Unified view",
                            Box(Modifier::new()
                                .size(Dp(26.0), Dp(24.0))
                                .clip_rounded(Dp(7.0))
                                .align_items(AlignItems::CENTER)
                                .justify_content(JustifyContent::CENTER)
                                .background(if !split {
                                    th.secondary_container
                                } else {
                                    Color::TRANSPARENT
                                })
                                .on_click(move || {
                                    s.diff_split.set(false);
                                    s.bump();
                                }))
                            .child(
                                AppIcon(Symbols::splitscreen, 16.0).color(if !split {
                                    th.on_surface
                                } else {
                                    th.on_surface_variant
                                }),
                            ),
                        )
                    },
                )),
            )
        },
    ));

    let f_paint = files.clone();
    let e_paint = expanded.clone();
    let s_paint = scroll.clone();
    let m_paint = metrics.clone();
    let sel_paint = diff_sel.clone();
    let sess_paint = session.clone();
    // Last caret the paint loop centered (Zed autoscroll request): follow
    // only fires when the caret moves, so wheel position is never yanked.
    let followed: Rc<RefCell<Option<(PathBuf, usize, usize)>>> =
        remember_with_key(format!("rext:udiff_followed:{tab_key}"), || {
            RefCell::new(None)
        });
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
    let s_scroll_mode = session.clone();
    let f_wheel = files.clone();
    let e_wheel = expanded.clone();
    let s_key = session.clone();
    let drag_select: Rc<Cell<bool>> = remember_with_key("rext:diff_selecting", || Cell::new(false));
    // Press anchor in flat offsets (Zed selection anchor): captured on
    // every text press so drags always have a start; plain clicks collapse
    // it back to None on release (caret only, no phantom select).
    let drag_anchor: Rc<Cell<Option<usize>>> =
        remember_with_key("rext:diff_anchor", || Cell::new(None));
    let drag_select_down = drag_select.clone();
    let drag_anchor_down = drag_anchor.clone();
    let drag_select_move = drag_select.clone();
    let drag_anchor_move = drag_anchor.clone();
    let drag_select_up = drag_select.clone();
    let drag_anchor_up = drag_anchor.clone();
    let f_key = files.clone();
    let e_key = expanded.clone();
    let s_key2 = scroll.clone();
    let sel_key = diff_sel.clone();
    let t_key = target.clone();
    let o_key = only.clone();

    // Map a flat row + x offset to (file, work row, column).
    // `x_shift` moves into the right pane in split mode (0 = unified).
    // Split mode hit-tests paired screen rows; unified uses flat rows.
    let hit_for = {
        let m_hit2 = m_hit_down.clone();
        move |f_hit: &Rc<Vec<FileDiff>>,
              e_hit: &RefCell<HashSet<(PathBuf, usize)>>,
              s_hit: &Cell<usize>,
              x: f32,
              y: f32,
              x_shift: f32|
              -> Option<(usize, usize, usize)> {
            let flat = flatten(f_hit, &e_hit.borrow());
            let row = (y / LINE_H) as usize + s_hit.get();
            let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
            let local_x = (x - x_shift - gutter_w - TEXT_PAD).max(0.0);
            if x_shift > 0.0 {
                let pairs = pair_split(f_hit, &flat);
                return match pairs.get(row) {
                    Some(SplitRow::Same {
                        text,
                        file,
                        work_row,
                        ..
                    }) => {
                        let mut mc = m_hit2.borrow_mut();
                        let m = mc.metrics(1, row, text, FONT_PX);
                        let col = LineMetricsCache::col_for_x(m, local_x).min(text.chars().count());
                        Some((*file, *work_row, col))
                    }
                    Some(SplitRow::Change { add: Some(a), .. }) => {
                        let mut mc = m_hit2.borrow_mut();
                        let m = mc.metrics(1, row, &a.text, FONT_PX);
                        let col =
                            LineMetricsCache::col_for_x(m, local_x).min(a.text.chars().count());
                        Some((a.file, a.work_row, col))
                    }
                    _ => None,
                };
            }
            match flat.get(row) {
                Some(FlatRow::Same {
                    text,
                    file,
                    work_row,
                    ..
                })
                | Some(FlatRow::Add {
                    text,
                    file,
                    work_row,
                    ..
                }) => {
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
            .overflow(repose_core::Overflow::Clip)
            .focusable(true)
            .on_scroll(move |delta: Vec2| {
                let rows = (delta.y / LINE_H).round() as isize;
                if rows != 0 {
                    // Split scrolls paired screen rows, not flat rows.
                    let folded = s_scroll_mode.diff_folded_files();
                    let flat = flatten_folded(&f_wheel, &e_wheel.borrow(), &folded);
                    let len = if *s_scroll_mode.diff_split.get() {
                        pair_split(&f_wheel, &flat).len()
                    } else {
                        flat.len()
                    };
                    let max = len.saturating_sub(1);
                    let cur = s_scroll.get() as isize;
                    s_scroll.set((cur + rows).clamp(0, max as isize) as usize);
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
                    let folded = s_open_down.diff_folded_files();
                    let flat = flatten_folded(&f_down, &e_down.borrow(), &folded);
                    let pairs = pair_split(&f_down, &flat);
                    let row = (ev.position.y / LINE_H) as usize + s_down.get();
                    match pairs.get(row).cloned() {
                        Some(SplitRow::Gap { file, gap, .. }) => {
                            let key = f_down[file].path.clone();
                            e_down.borrow_mut().insert((key, gap));
                            repose_core::request_frame();
                            ev.consume();
                        }
                        Some(SplitRow::Header(path)) => {
                            // Same header zones as unified (fold / stage /
                            // open) — left-pane clicks land here.
                            match header_hit_at(ev.position.x) {
                                HeaderHit::Fold => {
                                    let folded = s_open_down.diff_folded_files();
                                    s_open_down
                                        .set_diff_file_folded(&path, !folded.contains(&path));
                                }
                                HeaderHit::Stage => {
                                    let staged = f_down
                                        .iter()
                                        .find(|f| f.path == path)
                                        .map(|f| f.staged.iter().all(|s| *s))
                                        .unwrap_or(false);
                                    s_open_down.git_toggle_file(&path, !staged);
                                }
                                HeaderHit::Open => {
                                    let root = s_open_down.ws.borrow().root.clone();
                                    s_open_down.open_file(&root.join(&path));
                                }
                            }
                            ev.consume();
                        }
                        _ => {}
                    }
                    return;
                }
                let folded = s_open_down.diff_folded_files();
                let flat = flatten_folded(&f_down, &e_down.borrow(), &folded);
                // Hunk control buttons live in the gutter gutter zone.
                let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
                if ev.position.x - x_shift < gutter_w {
                    let row = (ev.position.y / LINE_H) as usize + s_down.get();
                    let hit = if split_mode {
                        let pairs = pair_split(&f_down, &flat);
                        hunk_at_pair(&f_down, &pairs, row)
                    } else {
                        hunk_at(&f_down, &flat, row)
                    };
                    if let Some((file, hi)) = hit {
                        hunk_button_click(&s_open_down, &f_down, file, hi, ev.position.x - x_shift);
                        return;
                    }
                }
                let row = (ev.position.y / LINE_H) as usize + s_down.get();
                // Gap/header rows behave identically in both modes (split Gap
                // and Header share flat's file/gap/path payload).
                let gap_hit = {
                    let r = flat.get(row).cloned();
                    match r {
                        Some(FlatRow::Gap { file, gap, .. }) => {
                            Some((false, file, gap, PathBuf::new()))
                        }
                        Some(FlatRow::FileHeader(p)) => Some((true, 0, 0, p)),
                        _ => None,
                    }
                };
                match gap_hit {
                    Some((false, file, gap, _)) => {
                        let key = f_down[file].path.clone();
                        e_down.borrow_mut().insert((key, gap));
                        repose_core::request_frame();
                        ev.consume();
                    }
                    Some((true, _, _, path)) => {
                        // Zed buffer-header zones (chevron / stage checkbox
                        // / filename): fold or stage the file, else open it.
                        match header_hit_at(ev.position.x - x_shift) {
                            HeaderHit::Fold => {
                                let folded = s_open_down.diff_folded_files();
                                s_open_down.set_diff_file_folded(&path, !folded.contains(&path));
                            }
                            HeaderHit::Stage => {
                                let staged = f_down
                                    .iter()
                                    .find(|f| f.path == path)
                                    .map(|f| f.staged.iter().all(|s| *s))
                                    .unwrap_or(false);
                                s_open_down.git_toggle_file(&path, !staged);
                            }
                            HeaderHit::Open => {
                                let root = s_open_down.ws.borrow().root.clone();
                                s_open_down.open_file(&root.join(&path));
                            }
                        }
                        ev.consume();
                    }
                    None => {
                        // Caret into the working-copy text (Zed excerpt caret).
                        // Shift+click extends without re-arming drag; plain
                        // click places the caret without selecting.
                        if let Some((file, work_row, col)) = hit_for(
                            &f_down,
                            &e_down,
                            &s_down,
                            ev.position.x,
                            ev.position.y,
                            x_shift,
                        ) {
                            if !ev.modifiers.shift {
                                drag_select_down.set(true);
                            }
                            let path = f_down[file].path.clone();
                            s_open_down.set_diff_caret(Some((path.clone(), work_row, col)));
                            // Mirror into the real buffer selection.
                            place_real_caret(
                                &s_open_down,
                                &path,
                                work_row,
                                col,
                                ev.modifiers.shift,
                            );
                            // Anchor for a potential drag (Zed press anchor).
                            // Plain click: caret only — diff_sel stays None
                            // until the pointer actually moves. Split mode
                            // paints in paired right-side space, so the
                            // anchor must live there too.
                            let split_anchor = *s_open_down.diff_split.get();
                            let off = if split_anchor {
                                let pairs = pair_split(&f_down, &flat);
                                split_offset(&pairs, row, col)
                            } else {
                                flat_offset(&flat, row, col)
                            };
                            drag_anchor_down.set(Some(off));
                            if ev.modifiers.shift {
                                let mut s = sel_down.borrow_mut();
                                if let Some((a, _)) = *s {
                                    *s = Some((a, off));
                                } else {
                                    *s = Some((off, off));
                                }
                            } else {
                                *sel_down.borrow_mut() = None;
                            }
                            ev.consume();
                        } else {
                            let near = if split_mode {
                                let pairs = pair_split(&f_down, &flat);
                                nearest_editable_pair(&pairs, row)
                            } else {
                                nearest_editable(&f_down, &flat, row)
                            };
                            if let Some((file, work_row, col)) = near {
                                // Del/header/gutter clicks: land on the nearest
                                // editable row instead of killing the caret.
                                if !ev.modifiers.shift {
                                    drag_select_down.set(true);
                                }
                                let path = f_down[file].path.clone();
                                s_open_down.set_diff_caret(Some((path.clone(), work_row, col)));
                                place_real_caret(&s_open_down, &path, work_row, col, false);
                                *sel_down.borrow_mut() = None;
                                ev.consume();
                            } else {
                                s_open_down.set_diff_caret(None);
                                *sel_down.borrow_mut() = None;
                            }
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
                // Zed drag-select: only while a text press armed it. Plain
                // hover must never mutate the selection (phantom-select bug).
                if !drag_select_move.get() {
                    return;
                }
                // Anchor comes from the press, not diff_sel: plain clicks
                // leave diff_sel None until the pointer actually moves.
                let Some(anchor) = drag_anchor_move.get() else {
                    return;
                };
                let split_mode = *s_open_move.diff_split.get();
                let div_x = s_open_move.diff_pane_w.with(|v| *v) * split_ratio(&s_open_move);
                let x_shift = if split_mode { div_x + DIV_W } else { 0.0 };
                let folded = s_open_move.diff_folded_files();
                let flat = flatten_folded(&f_move, &e_move.borrow(), &folded);
                // Split drags index paired screen rows; unified uses flat.
                let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
                let local_x = (ev.position.x - x_shift - gutter_w - TEXT_PAD).max(0.0);
                let (text, file, work_row, row) = if split_mode {
                    let pairs = pair_split(&f_move, &flat);
                    let row = ((ev.position.y / LINE_H) as usize + s_move.get())
                        .min(pairs.len().saturating_sub(1));
                    match pairs.get(row) {
                        Some(SplitRow::Same {
                            text,
                            file,
                            work_row,
                            ..
                        }) => (text.clone(), *file, *work_row, row),
                        Some(SplitRow::Change { add: Some(a), .. }) => {
                            (a.text.clone(), a.file, a.work_row, row)
                        }
                        _ => return,
                    }
                } else {
                    let row = ((ev.position.y / LINE_H) as usize + s_move.get())
                        .min(flat.len().saturating_sub(1));
                    match flat.get(row) {
                        Some(FlatRow::Same {
                            text,
                            file,
                            work_row,
                            ..
                        })
                        | Some(FlatRow::Add {
                            text,
                            file,
                            work_row,
                            ..
                        }) => (text.clone(), *file, *work_row, row),
                        _ => return,
                    }
                };
                let mut mc = m_hit_move.borrow_mut();
                let m = mc.metrics(1, row, &text, FONT_PX);
                let col = LineMetricsCache::col_for_x(m, local_x).min(text.chars().count());
                let off = if split_mode {
                    let pairs = pair_split(&f_move, &flat);
                    split_offset(&pairs, row, col)
                } else {
                    flat_offset(&flat, row, col)
                };
                drop(mc);
                // Collapse taps back to caret-only (Zed: release without
                // movement = no selection); real drags keep the range.
                if off == anchor {
                    *sel_move.borrow_mut() = None;
                } else {
                    *sel_move.borrow_mut() = Some((anchor, off));
                }
                let path = f_move[file].path.clone();
                s_open_move.set_diff_caret(Some((path.clone(), work_row, col)));
                place_real_caret(&s_open_move, &path, work_row, col, true);
            })
            .on_pointer_up(move |_ev: PointerEvent| {
                drag_up.set(false);
                drag_select_up.set(false);
                drag_anchor_up.set(None);
            })
            .on_key_event(move |ev: KeyEvent| {
                diff_key(
                    &s_key,
                    &f_key,
                    &e_key,
                    &s_key2,
                    &sel_key,
                    &t_key,
                    o_key.clone(),
                    page_rows,
                    &ev,
                )
            }),
        move |scope: &mut DrawScope| {
            let folded = sess_paint.diff_folded_files();
            let flat = flatten_folded(&f_paint, &e_paint.borrow(), &folded);
            let vis = (scope.size.height / LINE_H).ceil() as usize + 1;
            sess_paint.diff_vis_rows.set(vis);
            let split_mode = *sess_paint.diff_split.get();
            // Split paint indexes paired screen rows, not flat rows: the
            // caret/scroll math must use the same space or every row after
            // the first Del hunk is off by the pairing.
            let pairs;
            let caret_row = if split_mode {
                pairs = pair_split(&f_paint, &flat);
                caret_pair_row(&sess_paint, &f_paint, &pairs)
            } else {
                caret_flat_row(&sess_paint, &f_paint, &flat)
            };
            // Zed autoscroll request: center the caret only when it moved
            // (tab open, hunk jump). Wheel position is never yanked back.
            let caret_now = sess_paint.diff_caret();
            if caret_now != *followed.borrow() {
                *followed.borrow_mut() = caret_now;
                if let Some(row) = caret_row {
                    let cur = s_paint.get();
                    if row < cur || row >= cur + vis {
                        s_paint.set(row.saturating_sub(vis / 2));
                    }
                }
            }
            if split_mode {
                let pairs = pair_split(&f_paint, &flat);
                paint_split(
                    scope,
                    &sess_paint,
                    &f_paint,
                    &pairs,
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

/// Nearest editable (Same/Add) row at/around `row`: the row itself,
/// else scanning outward. Used so Del/header clicks keep a live caret.
fn nearest_editable(
    _files: &[FileDiff],
    flat: &[FlatRow],
    row: usize,
) -> Option<(usize, usize, usize)> {
    let at = |i: usize| match flat.get(i) {
        Some(FlatRow::Same { file, work_row, .. }) => Some((*file, *work_row, 0)),
        Some(FlatRow::Add {
            file,
            work_row,
            text,
            ..
        }) => Some((*file, *work_row, text.chars().count())),
        _ => None,
    };
    if row < flat.len() {
        if let Some(hit) = at(row) {
            return Some(hit);
        }
        let mut d = 1usize;
        while row + d < flat.len() || d <= row {
            if row + d < flat.len() {
                if let Some(hit) = at(row + d) {
                    return Some(hit);
                }
            }
            if d <= row {
                if let Some(hit) = at(row - d) {
                    return Some(hit);
                }
            }
            d += 1;
            if d > flat.len() {
                break;
            }
        }
    }
    None
}

/// Flat char offset of (flat row, col): rows joined with \n.
fn flat_offset(flat: &[FlatRow], row: usize, col: usize) -> usize {
    row_offset(flat, row, col, flat_text)
}

fn row_offset(flat: &[FlatRow], row: usize, col: usize, text_of: fn(&FlatRow) -> String) -> usize {
    let mut off = 0usize;
    for (i, r) in flat.iter().enumerate() {
        let len = text_of(r).chars().count();
        if i == row {
            return off + col.min(len);
        }
        off += len + 1;
    }
    off
}

/// (flat row, col) at a flat-space offset (unified lengths).
fn flat_point_at(flat: &[FlatRow], off: usize) -> Option<(usize, usize)> {
    let mut cur = 0usize;
    for (i, r) in flat.iter().enumerate() {
        let len = flat_text(r).chars().count();
        if off <= cur + len {
            return Some((i, (off - cur).min(len)));
        }
        cur += len + 1;
    }
    None
}

/// Map a flat-space selection to a buffer range (Zed excerpt selection
/// → real buffer). Non-editable endpoints clamp to the nearest editable
/// boundary in scan order. Returns buffer (start, end) points.
fn flat_range_to_buffer(flat: &[FlatRow], lo: usize, hi: usize) -> Option<(Point, Point)> {
    let (r0, c0) = flat_point_at(flat, lo)?;
    let (r1, c1) = flat_point_at(flat, hi)?;
    let work_at = |r: usize| -> Option<(usize, usize)> {
        match flat.get(r) {
            Some(FlatRow::Same { work_row, text, .. })
            | Some(FlatRow::Add { work_row, text, .. }) => Some((*work_row, text.chars().count())),
            _ => None,
        }
    };
    let (sr, sc) = match work_at(r0) {
        Some((w, len)) => (w, c0.min(len)),
        None => {
            let nr = (r0..flat.len()).find(|&i| work_at(i).is_some())?;
            (work_at(nr)?.0, 0)
        }
    };
    let (er, ec) = match work_at(r1) {
        Some((w, len)) => (w, c1.min(len)),
        None => {
            let nr = (0..=r1).rev().find(|&i| work_at(i).is_some())?;
            let (w, len) = work_at(nr)?;
            (w, if nr == r0 { c0.min(len) } else { len })
        }
    };
    let s = Point {
        row: sr,
        column: sc,
    };
    let e = Point {
        row: er,
        column: ec,
    };
    Some(if (sr, sc) <= (er, ec) { (s, e) } else { (e, s) })
}

/// Zed Fit: minimal scroll so `row` is visible.
fn fit_row(cur: usize, vis: usize, row: usize) -> usize {
    let vis = vis.max(1);
    if row < cur {
        row
    } else if row >= cur + vis {
        row + 1 - vis
    } else {
        cur
    }
}

/// Keep the diff caret visible with Fit semantics (Zed autoscroll on
/// caret motion — never fights wheel position, only reveals).
fn fit_diff_visible(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
) {
    let vis = session.diff_vis_rows.with(|v| *v).max(1);
    if let Some(row) = caret_flat_row(session, files, flat) {
        scroll.set(fit_row(scroll.get(), vis, row));
    }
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
fn place_real_caret(
    session: &SessionRef,
    path: &PathBuf,
    work_row: usize,
    col: usize,
    extend: bool,
) {
    use rext_core::Selection;
    let root = session.ws.borrow().root.clone();
    let abs = root.join(path);
    let mut ws = session.ws.borrow_mut();
    // Find or open the buffer without disturbing the active tab.
    let id = ws
        .buffers
        .iter()
        .find_map(|(id, h)| {
            if h.buffer.path() == Some(abs.as_path()) {
                Some(*id)
            } else {
                None
            }
        })
        .or_else(|| {
            rext_core::Buffer::open(&abs).ok().map(|b| {
                let id = b.id;
                ws.buffers.insert(id, rext_core::BufferHandle::new(b));
                id
            })
        });
    let Some(id) = id else { return };
    let Some(h) = ws.buffers.get_mut(&id) else {
        return;
    };
    let point = Point {
        row: work_row.min(h.buffer.len_lines().saturating_sub(1)),
        column: col.min(
            h.buffer
                .line_len(work_row.min(h.buffer.len_lines().saturating_sub(1))),
        ),
    };
    let point = rext_core::clamp_point_pub(&h.buffer, point);
    h.history.seal();
    if extend {
        h.selections
            .primary_mut()
            .set_head(point, rext_core::SelectionGoal::None);
    } else {
        h.selections
            .replace_all(&h.buffer, vec![Selection::caret(point)]);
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
pub fn go_hunk(session: &SessionRef, files: &[FileDiff], file: usize, hi: usize, dir: i32) {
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

/// Wrap to the first hunk in the view (Zed go-to-next wrap-around when
/// the caret sits outside any hunk). No-op when there are no hunks.
pub fn go_first_hunk(session: &SessionRef, files: &[FileDiff]) {
    for (fi, f) in files.iter().enumerate() {
        if !f.hunks.is_empty() {
            go_hunk(session, files, fi, f.hunks.len() - 1, 1);
            break;
        }
    }
}

/// Zed hunk keys + editing. Returns true when consumed.
/// Find actions (Ctrl+F bar, F3/Shift+F3) route into the diff (Zed
/// SearchableItem on the diff editor), not the file buffer.
fn diff_key(
    session: &SessionRef,
    files: &Rc<Vec<FileDiff>>,
    expanded: &Rc<RefCell<HashSet<(PathBuf, usize)>>>,
    scroll: &Rc<Cell<usize>>,
    diff_sel: &Rc<RefCell<Option<(usize, usize)>>>,
    target: &DiffTarget,
    only: Option<PathBuf>,
    page_rows: usize,
    ev: &KeyEvent,
) -> bool {
    let outcome = keymap::translate(session, ev, &["Workspace", "Editor", "Diff"], page_rows);
    let Some(act) = (match outcome {
        keymap::TranslateOutcome::Action(act) => Some(act),
        keymap::TranslateOutcome::Pending => return true,
        keymap::TranslateOutcome::NoMatch => None,
    }) else {
        return false;
    };
    let split = *session.diff_split.get();
    // Caret position in the painted row space: paired screen rows in split
    // mode (falls back to first hunk). Folded files hide under headers.
    let folded = session.diff_folded_files();
    let flat = flatten_folded(files, &expanded.borrow(), &folded);
    let pairs;
    let caret_row = if split {
        pairs = pair_split(files, &flat);
        caret_pair_row(session, files, &pairs).unwrap_or_else(|| {
            pairs
                .iter()
                .position(|r| matches!(r, SplitRow::Change { .. }))
                .unwrap_or(0)
        })
    } else {
        caret_flat_row(session, files, &flat).unwrap_or_else(|| {
            flat.iter()
                .position(|r| matches!(r, FlatRow::Del { .. } | FlatRow::Add { .. }))
                .unwrap_or(0)
        })
    };
    // Hunk under the caret in the painted row space.
    let hunk_under = |row: usize| -> Option<(usize, usize)> {
        if split {
            let pairs = pair_split(files, &flat);
            hunk_at_pair(files, &pairs, row)
        } else {
            hunk_at(files, &flat, row)
        }
    };
    match act.app {
        Some(AppAction::GoToHunk) => {
            if let Some((file, hi)) = hunk_under(caret_row) {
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
            if let Some((file, hi)) = hunk_under(caret_row) {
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
            if split {
                let pairs = pair_split(files, &flat);
                for r in pairs.iter().skip(caret_row) {
                    if let SplitRow::Gap { file, gap, .. } = r {
                        expanded
                            .borrow_mut()
                            .insert((files[*file].path.clone(), *gap));
                        session.bump();
                        return true;
                    }
                }
                for r in &pairs {
                    if let SplitRow::Gap { file, gap, .. } = r {
                        expanded
                            .borrow_mut()
                            .insert((files[*file].path.clone(), *gap));
                        session.bump();
                        return true;
                    }
                }
                return false;
            }
            for (i, r) in flat.iter().enumerate().skip(caret_row) {
                if let FlatRow::Gap { file, gap, .. } = r {
                    expanded
                        .borrow_mut()
                        .insert((files[*file].path.clone(), *gap));
                    session.bump();
                    return true;
                }
                let _ = i;
            }
            // Wrap: first gap in the view.
            for r in &flat {
                if let FlatRow::Gap { file, gap, .. } = r {
                    expanded
                        .borrow_mut()
                        .insert((files[*file].path.clone(), *gap));
                    session.bump();
                    return true;
                }
            }
            false
        }
        Some(AppAction::StageHunk) => {
            if let Some((file, hi)) = hunk_under(caret_row) {
                session.git_toggle_hunk(&files[file].path, hi, true);
                go_hunk(session, files, file, hi, 1);
            }
            true
        }
        Some(AppAction::UnstageHunk) => {
            if let Some((file, hi)) = hunk_under(caret_row) {
                session.git_toggle_hunk(&files[file].path, hi, false);
                go_hunk(session, files, file, hi, 1);
            }
            true
        }
        Some(AppAction::RestoreHunk) => {
            // Zed git::Restore (Editor context): discard the hunk at the
            // caret, staying put (undoable buffer edit, like the gutter
            // path).
            if let Some((file, hi)) = hunk_under(caret_row) {
                session.git_discard_hunk(&files[file].path, hi);
            }
            true
        }
        Some(AppAction::RestoreHunkAndNext) => {
            // Zed git::RestoreAndNext (GitDiff context `ctrl-k ctrl-r`):
            // discard the hunk at the caret, then move to the next hunk
            // after the (preserved) caret position with wrap-around.
            // Re-collect after the discard: hunk indices shift, so the
            // next-hunk jump resolves against fresh rows from the caret.
            if let Some((file, hi)) = hunk_under(caret_row) {
                session.git_discard_hunk(&files[file].path, hi);
                let fresh = collect(session, target, only.as_ref());
                if !fresh.is_empty() {
                    let folded = session.diff_folded_files();
                    let flat = flatten_folded(&fresh, &expanded.borrow(), &folded);
                    let split = *session.diff_split.get();
                    let (row, at) = if split {
                        let pairs = pair_split(&fresh, &flat);
                        let r = caret_pair_row(session, &fresh, &pairs).unwrap_or(0);
                        (r, hunk_at_pair(&fresh, &pairs, r))
                    } else {
                        let r = caret_flat_row(session, &fresh, &flat).unwrap_or(0);
                        (r, hunk_at(&fresh, &flat, r))
                    };
                    let _ = row;
                    match at {
                        Some((ff, fh)) => go_hunk(session, &fresh, ff, fh, 1),
                        None => go_first_hunk(session, &fresh),
                    }
                }
            }
            true
        }
        Some(AppAction::OpenExcerpts) => {
            // Kept for palette/button callers (Zed OpenExcerpts).
            if let Some(path) = session.diff_focus_file() {
                let root = session.ws.borrow().root.clone();
                session.open_file(&root.join(&path));
            }
            true
        }
        Some(AppAction::ToggleFileFold) => {
            // Zed editor::ToggleFold (ctrl-{): fold/unfold the file at the
            // caret; alt variant would toggle all (Zed alt+click).
            session.toggle_diff_file_fold();
            true
        }
        Some(AppAction::ToggleAllSearchResults) => {
            // Zed ctrl-shift-enter in a diff tab (ProjectDiff has no
            // collapse-all of its own; BufferSearchBar ToggleFoldAll
            // folds/unfolds all excerpts): fold all files when any is
            // open, else unfold all.
            session.toggle_all_diff_files();
            true
        }
        Some(AppAction::SelectAllFindMatches) => {
            // Zed search::SelectAllMatches: every find match becomes a
            // selection in the diff (mapped back to the buffer) or in the
            // file buffer. Returns focus to the diff/file, not the bar.
            select_all_diff_find(session, files, &flat, split);
            true
        }
        Some(AppAction::ToggleFind) => {
            let was_open = *session.find_open.get();
            if !was_open {
                // Seed the bar from the diff selection (Zed seed query):
                // slice the active selection out of the painted text.
                let text = if split {
                    let pairs = pair_split(files, &flat);
                    pairs
                        .iter()
                        .map(|r| split_right_text(r))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    flat.iter().map(flat_text).collect::<Vec<_>>().join("\n")
                };
                if let Some((a, b)) = *diff_sel.borrow() {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    if lo < hi {
                        let chars: Vec<char> = text.chars().collect();
                        let t: String = chars
                            .get(lo..hi.min(chars.len()))
                            .map(|s| s.iter().collect())
                            .unwrap_or_default();
                        if !t.contains('\n') && !t.is_empty() && t.chars().count() <= 80 {
                            session.find_query.set(t);
                        }
                    }
                }
                session.find_match_idx.set(0);
            }
            session.find_open.set(!was_open);
            true
        }
        Some(AppAction::FindNext) => {
            step_diff_find(session, files, &flat, scroll, split, 1);
            true
        }
        Some(AppAction::FindPrev) => {
            step_diff_find(session, files, &flat, scroll, split, -1);
            true
        }
        Some(AppAction::ToggleReplace) => {
            session.find_replace_open.update(|v| *v = !*v);
            true
        }
        Some(AppAction::ReplaceNext) => {
            crate::panels::find_bar::find_replace_next(session);
            true
        }
        Some(AppAction::ReplaceAll) => {
            crate::panels::find_bar::find_replace_all(session);
            true
        }
        Some(_) => false,
        None => {
            // Buffer edit: route into the real file buffer at the caret.
            let split = *session.diff_split.get();
            diff_edit(
                session, files, &flat, diff_sel, scroll, act.cmd, act.extend, split,
            )
        }
    }
}

/// Flat row of the diff caret. Exact Same/Add matches only — the old Del
/// fallback matched any row of the file and shadowed exact matches later
/// in the list (caret painted on the wrong row, edits no-op'd as Del).
/// Pure-deletion positions have no work row; callers handle None.
pub fn caret_flat_row(session: &SessionRef, files: &[FileDiff], flat: &[FlatRow]) -> Option<usize> {
    let (path, work_row, _) = session.diff_caret()?;
    let fi = files.iter().position(|f| f.path == path)?;
    flat.iter().position(|r| match r {
        FlatRow::Same {
            file, work_row: w, ..
        }
        | FlatRow::Add {
            file, work_row: w, ..
        } => *file == fi && *w == work_row,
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
    split: bool,
) -> bool {
    use rext_core::Selection;
    let Some((path, work_row, col)) = session.diff_caret() else {
        return false;
    };
    let fi = match files.iter().position(|f| f.path == path) {
        Some(i) => i,
        None => return false,
    };
    // Space for selection offsets: split paints paired right-side text,
    // unified paints flat text.
    let pairs;
    let (space_rows, pairs_opt): (usize, Option<&[SplitRow]>) = if split {
        pairs = pair_split(files, flat);
        (pairs.len(), Some(&pairs))
    } else {
        (flat.len(), None)
    };
    let _ = space_rows;
    let row_off = |row: usize, col: usize| {
        if let Some(p) = pairs_opt {
            split_offset(p, row, col)
        } else {
            row_offset(flat, row, col, flat_text)
        }
    };
    let slice = |lo: usize, hi: usize| {
        if let Some(p) = pairs_opt {
            split_slice(p, lo, hi)
        } else {
            row_slice(flat, lo, hi, flat_text)
        }
    };
    // Movements that stay inside the diff view (don't touch the buffer).
    match cmd {
        Cmd::MoveUp
        | Cmd::MoveDown
        | Cmd::MovePageUp(_)
        | Cmd::MovePageDown(_)
        | Cmd::MoveDocStart
        | Cmd::MoveDocEnd => {
            return diff_move(session, files, flat, scroll, diff_sel, cmd, extend, split);
        }
        Cmd::MoveLeft
        | Cmd::MoveRight
        | Cmd::MoveHome
        | Cmd::MoveEnd
        | Cmd::MoveWordLeft
        | Cmd::MoveWordRight => {
            return diff_move(session, files, flat, scroll, diff_sel, cmd, extend, split);
        }
        Cmd::SelectAll => {
            // Select the focused file's visible text (paired rows in split).
            let mut start = None;
            let mut end = 0usize;
            let mut off = 0usize;
            if let Some(p) = pairs_opt {
                for r in p.iter() {
                    let len = split_right_text(r).chars().count();
                    let in_file = match r {
                        SplitRow::Same { file, .. } => *file == fi,
                        SplitRow::Change { del, add } => {
                            del.as_ref().is_some_and(|d| d.file == fi)
                                || add.as_ref().is_some_and(|a| a.file == fi)
                        }
                        _ => false,
                    };
                    if in_file && start.is_none() {
                        start = Some(off);
                    }
                    if in_file {
                        end = off + len;
                    }
                    off += len + 1;
                }
            } else {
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
                    let text = slice(lo, hi);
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
            if let Some(id) = ws.buffers.iter().find_map(|(id, h)| {
                if h.buffer.path() == Some(abs.as_path()) {
                    Some(*id)
                } else {
                    None
                }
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
        Cmd::Undo | Cmd::Redo => {
            // Zed undo chain has no diff branch: the buffer transaction
            // undoes, selections restore from it, and the diff caret
            // syncs back to the buffer head (paint-follow centers it).
            let root = session.ws.borrow().root.clone();
            let abs = root.join(&path);
            let id = session.ws.borrow().buffers.iter().find_map(|(id, h)| {
                if h.buffer.path() == Some(abs.as_path()) {
                    Some(*id)
                } else {
                    None
                }
            });
            if let Some(id) = id {
                let mut ws = session.ws.borrow_mut();
                let changed = ws.exec_on_buffer(id, cmd, extend);
                drop(ws);
                if changed {
                    session.lsp_change(id);
                    session.refresh_diffs();
                    let (nr, nc) = {
                        let ws = session.ws.borrow();
                        let h = ws.buffers.get(&id).unwrap();
                        let head = h.head();
                        (head.row, head.column)
                    };
                    session.set_diff_caret(Some((path.clone(), nr, nc)));
                    *diff_sel.borrow_mut() = None;
                    session.bump();
                }
            }
            return true;
        }
        _ => {}
    }
    // Text edits go to the real buffer. Deleted rows are read-only;
    // read-only changeviews (commit/stash) swallow all edits.
    // In split mode the guard indexes paired rows (del-only pairs are
    // read-only); unified uses flat Del rows.
    let editable = files.get(fi).is_some_and(|f| f.editable);
    if !editable {
        return true;
    }
    if split {
        let pairs = pair_split(files, flat);
        let pair_row = caret_pair_row(session, files, &pairs).unwrap_or(0);
        match pairs.get(pair_row) {
            Some(SplitRow::Change { add: None, .. }) => {
                return true; // consume: no-op like Zed's DeletedHunk regions.
            }
            Some(SplitRow::Header(_) | SplitRow::Gap { .. }) => return false,
            _ => {}
        }
    } else {
        let flat_row = caret_flat_row(session, files, flat).unwrap_or(0);
        if matches!(flat.get(flat_row), Some(FlatRow::Del { .. })) {
            return true; // consume: no-op like Zed's DeletedHunk regions.
        }
        if matches!(
            flat.get(flat_row),
            Some(FlatRow::FileHeader(_) | FlatRow::Gap { .. })
        ) {
            return false;
        }
    }
    // Open (silently) + apply the command to the real buffer.
    let root = session.ws.borrow().root.clone();
    let abs = root.join(&path);
    let id = {
        let mut ws = session.ws.borrow_mut();
        match ws.buffers.iter().find_map(|(id, h)| {
            if h.buffer.path() == Some(abs.as_path()) {
                Some(*id)
            } else {
                None
            }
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
    // Sync the real selection to the diff caret first. An active flat
    // selection maps back to the buffer so type/cut replaces the
    // selected text (Zed excerpt selection); otherwise collapse.
    {
        let mut ws = session.ws.borrow_mut();
        let Some(h) = ws.buffers.get_mut(&id) else {
            return false;
        };
        let prow = work_row.min(h.buffer.len_lines().saturating_sub(1));
        let point = rext_core::clamp_point_pub(
            &h.buffer,
            Point {
                row: prow,
                column: col.min(h.buffer.line_len(prow)),
            },
        );
        let mut replaced = false;
        if let Some((a, b)) = *diff_sel.borrow() {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            if lo < hi {
                let mapped = if split {
                    let pairs = pair_split(files, flat);
                    split_range_to_buffer(&pairs, lo, hi)
                } else {
                    flat_range_to_buffer(flat, lo, hi)
                };
                if let Some((s, e)) = mapped {
                    let mut sel = Selection::caret(s);
                    sel.set_head(e, rext_core::SelectionGoal::None);
                    h.selections.replace_all(&h.buffer, vec![sel]);
                    replaced = true;
                }
            }
        }
        if !replaced {
            h.selections
                .replace_all(&h.buffer, vec![Selection::caret(point)]);
        }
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
    // Read back the new caret (Zed live recompute: the view re-derives
    // from the buffer each frame, no save needed — Ctrl+S saves).
    let (new_row, new_col) = {
        let ws = session.ws.borrow();
        let Some(h) = ws.buffers.get(&id) else {
            return true;
        };
        let head = h.head();
        (head.row, head.column)
    };
    session.lsp_change(id);
    session.refresh_diffs();
    session.set_diff_caret(Some((path, new_row, new_col)));
    *diff_sel.borrow_mut() = None;
    if split {
        let pairs = pair_split(files, flat);
        fit_split_visible(session, files, &pairs, scroll);
    } else {
        fit_diff_visible(session, files, flat, scroll);
    }
    session.bump();
    true
}

/// Caret motion inside the diff view (paired rows in split, flat in
/// unified; skips headers).
fn diff_move(
    session: &SessionRef,
    files: &[FileDiff],
    flat: &[FlatRow],
    scroll: &Rc<Cell<usize>>,
    diff_sel: &Rc<RefCell<Option<(usize, usize)>>>,
    cmd: Cmd,
    extend: bool,
    split: bool,
) -> bool {
    let Some((path, work_row, col)) = session.diff_caret() else {
        return false;
    };
    let fi = match files.iter().position(|f| f.path == path) {
        Some(i) => i,
        None => return false,
    };
    // Row-space text: right-side text for paired rows, flat text unified.
    let pairs;
    let pairs_opt: Option<&[SplitRow]> = if split {
        pairs = pair_split(files, flat);
        Some(&pairs)
    } else {
        None
    };
    let cur_text = |i: usize| -> String {
        if let Some(p) = pairs_opt {
            split_right_text(&p[i])
        } else {
            flat_text(&flat[i])
        }
    };
    let space_len = pairs_opt.map(|p| p.len()).unwrap_or(flat.len());
    let cur = if split {
        caret_pair_row(session, files, pairs_opt.unwrap()).unwrap_or(0)
    } else {
        caret_flat_row(session, files, flat).unwrap_or(0)
    };
    let editable = |i: usize| {
        if let Some(p) = pairs_opt {
            matches!(
                p.get(i),
                Some(SplitRow::Same { .. }) | Some(SplitRow::Change { add: Some(_), .. })
            )
        } else {
            matches!(
                flat.get(i),
                Some(FlatRow::Same { .. } | FlatRow::Add { .. })
            )
        }
    };
    let next_editable = |mut i: isize, dir: isize| -> Option<usize> {
        while i >= 0 && (i as usize) < space_len {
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
        Cmd::MoveDocStart => (0..space_len).find(|&i| editable(i)),
        Cmd::MoveDocEnd => (0..space_len).rev().find(|&i| editable(i)),
        Cmd::MoveLeft => {
            if col > 0 {
                session.set_diff_caret(Some((files[fi].path.clone(), work_row, col - 1)));
                place_real_caret(session, &files[fi].path, work_row, col - 1, extend);
            } else {
                next_editable(cur as isize - 1, -1).map(|t| {
                    let (tw, tc) = if let Some(p) = pairs_opt {
                        pair_work_col(&p[t])
                    } else {
                        flat_work_col(&flat[t])
                    };
                    session.set_diff_caret(Some((files[fi].path.clone(), tw, tc)));
                    place_real_caret(session, &files[fi].path, tw, tc, extend);
                });
            }
            if split {
                fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
            } else {
                fit_diff_visible(session, files, flat, scroll);
            }
            session.bump();
            return true;
        }
        Cmd::MoveRight => {
            let len = cur_text(cur).chars().count();
            if col < len {
                session.set_diff_caret(Some((files[fi].path.clone(), work_row, col + 1)));
                place_real_caret(session, &files[fi].path, work_row, col + 1, extend);
            } else {
                next_editable(cur as isize + 1, 1).map(|t| {
                    let (tw, _) = if let Some(p) = pairs_opt {
                        pair_work_col(&p[t])
                    } else {
                        flat_work_col(&flat[t])
                    };
                    session.set_diff_caret(Some((files[fi].path.clone(), tw, 0)));
                    place_real_caret(session, &files[fi].path, tw, 0, extend);
                });
            }
            if split {
                fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
            } else {
                fit_diff_visible(session, files, flat, scroll);
            }
            session.bump();
            return true;
        }
        Cmd::MoveHome => {
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, 0)));
            place_real_caret(session, &files[fi].path, work_row, 0, extend);
            if split {
                fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
            } else {
                fit_diff_visible(session, files, flat, scroll);
            }
            session.bump();
            return true;
        }
        Cmd::MoveEnd => {
            let len = cur_text(cur).chars().count();
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, len)));
            place_real_caret(session, &files[fi].path, work_row, len, extend);
            if split {
                fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
            } else {
                fit_diff_visible(session, files, flat, scroll);
            }
            session.bump();
            return true;
        }
        Cmd::MoveWordLeft | Cmd::MoveWordRight => {
            // Word motion inside the current line text.
            let text = cur_text(cur);
            let chars: Vec<char> = text.chars().collect();
            let is_word = |c: char| c.is_alphanumeric() || c == '_';
            let mut c = col;
            if matches!(cmd, Cmd::MoveWordLeft) {
                while c > 0 && !is_word(chars[c - 1]) {
                    c -= 1;
                }
                while c > 0 && is_word(chars[c - 1]) {
                    c -= 1;
                }
            } else {
                while c < chars.len() && !is_word(chars[c]) {
                    c += 1;
                }
                while c < chars.len() && is_word(chars[c]) {
                    c += 1;
                }
            }
            session.set_diff_caret(Some((files[fi].path.clone(), work_row, c)));
            place_real_caret(session, &files[fi].path, work_row, c, extend);
            if split {
                fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
            } else {
                fit_diff_visible(session, files, flat, scroll);
            }
            session.bump();
            return true;
        }
        _ => None,
    };
    if let Some(t) = target {
        let (tw, _) = if let Some(p) = pairs_opt {
            pair_work_col(&p[t])
        } else {
            flat_work_col(&flat[t])
        };
        // Keep column when moving vertically (sticky like the editor).
        let tlen = if let Some(p) = pairs_opt {
            split_right_text(&p[t]).chars().count()
        } else {
            flat_text(&flat[t]).chars().count()
        };
        let tc = col.min(tlen);
        session.set_diff_caret(Some((files[fi].path.clone(), tw, tc)));
        place_real_caret(session, &files[fi].path, tw, tc, extend);
        if split {
            fit_split_visible(session, files, pairs_opt.unwrap(), scroll);
        } else {
            fit_diff_visible(session, files, flat, scroll);
        }
        if extend {
            let off = if let Some(p) = pairs_opt {
                split_offset(p, t, tc)
            } else {
                flat_offset(flat, t, tc)
            };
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
    row_slice(flat, lo, hi, flat_text)
}

fn row_slice(flat: &[FlatRow], lo: usize, hi: usize, text_of: fn(&FlatRow) -> String) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut off = 0usize;
    for r in flat {
        let t = text_of(r);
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

/// Zed `render_buffer_header` for one diff file: chevron (fold/unfold),
/// stage checkbox (GitPanelAddon header control), filename + parent path
/// (click opens the file), dirty dot (unsaved buffer), DiffStat (+/-),
/// lock for read-only commit/stash views. Hit zones match `header_hit_at`.
#[allow(clippy::too_many_arguments)]
fn paint_file_header(
    scope: &mut DrawScope,
    session: &SessionRef,
    files: &[FileDiff],
    path: &PathBuf,
    text_x: f32,
    y: f32,
    baseline: f32,
    w: f32,
    chrome: &crate::chrome::EditorChrome,
    th: &repose_core::Theme,
) {
    scope.draw_rect(
        Rect {
            x: 0.0,
            y,
            w,
            h: LINE_H,
        },
        th.surface_container_high,
        Px(0.0),
    );
    let folded = session.diff_folded_files().contains(path);
    // Chevron (Zed FileIcons chevron for folded state).
    scope.draw_text(
        if folded {
            "›".to_string()
        } else {
            "⌄".to_string()
        },
        Vec2 {
            x: 6.0,
            y: y + baseline,
        },
        chrome.gutter_fg_active,
        Px(FONT_PX * 0.9),
    );
    // Stage checkbox (Zed GitPanel stage-file checkbox): staged state
    // from the file's hunks; commit/stash views are read-only.
    let entry = files.iter().find(|f| &f.path == path);
    let editable = entry.map(|f| f.editable).unwrap_or(true);
    if editable {
        let staged = entry
            .map(|f| f.staged.iter().all(|s| *s) && !f.staged.is_empty())
            .unwrap_or(false);
        scope.draw_rect_stroke(
            Rect {
                x: 26.0,
                y: y + 5.0,
                w: 11.0,
                h: 11.0,
            },
            chrome.gutter_fg,
            Px(2.0),
            Px(1.0),
        );
        if staged {
            scope.draw_text(
                "✓".to_string(),
                Vec2 {
                    x: 26.5,
                    y: y + baseline - 1.0,
                },
                chrome.diff_added,
                Px(FONT_PX * 0.75),
            );
        }
    } else {
        scope.draw_text(
            "·".to_string(),
            Vec2 {
                x: 26.0,
                y: y + baseline,
            },
            chrome.gutter_fg,
            Px(FONT_PX * 0.75),
        );
    }
    // Filename + parent (Zed split path style); dirty dot after.
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let parent = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let label = if parent.is_empty() {
        name.clone()
    } else {
        format!("{name}  {parent}")
    };
    let deleted = session
        .git_entries
        .borrow()
        .iter()
        .find(|e| &e.path == path)
        .is_some_and(|e| e.status.is_deleted());
    let dirty = {
        let ws = session.ws.borrow();
        let abs = ws.root.join(path);
        ws.buffers
            .values()
            .any(|h| h.buffer.path() == Some(abs.as_path()) && h.buffer.dirty())
    };
    scope.draw_text(
        label.clone(),
        Vec2 {
            x: text_x,
            y: y + baseline,
        },
        if deleted {
            chrome.diff_deleted
        } else {
            th.on_surface
        },
        Px(FONT_PX * 0.9),
    );
    // Dirty dot (Zed Indicator::dot Accent for dirty buffers).
    if dirty {
        let lx = text_x + label.chars().count() as f32 * FONT_PX * 0.55 + 8.0;
        scope.draw_circle(
            Vec2 {
                x: lx,
                y: y + LINE_H / 2.0,
            },
            3.0,
            chrome.caret,
        );
    }
    // DiffStat (Zed buffer-header-diff-stat): +added / -removed.
    if let Some(f) = entry {
        let (mut added, mut removed) = (0usize, 0usize);
        for h in &f.hunks {
            use rext_core::HunkKind;
            match h.kind {
                HunkKind::Added => added += h.buffer_rows.len(),
                HunkKind::Deleted => removed += h.base_rows.len(),
                HunkKind::Modified => {
                    added += h.buffer_rows.len();
                    removed += h.base_rows.len();
                }
            }
        }
        if added > 0 || removed > 0 {
            let stat = format!("+{added} -{removed}");
            scope.draw_text(
                stat,
                Vec2 {
                    x: (w - 90.0).max(text_x + 40.0),
                    y: y + baseline,
                },
                chrome.diff_added,
                Px(FONT_PX * 0.8),
            );
        }
    }
    let _ = chrome;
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
        Rect {
            x: 0.0,
            y: 0.0,
            w: gutter_w,
            h,
        },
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
    // Find matches over the painted rows (Zed SearchableItem highlights):
    // per flat row, char-col ranges; the active one paints stronger.
    // Order matches diff_find_matches (unified: one entry per match).
    let find_ranges: Vec<Vec<(usize, usize, bool)>> = if find_search_query(session).is_some() {
        let ms = diff_find_matches(session, files, rows, false);
        let active = (*session.find_match_idx.get()).min(ms.len().saturating_sub(1));
        let mut per_row: Vec<Vec<(usize, usize, bool)>> = vec![Vec::new(); rows.len()];
        for (mi, (row, _, s, e, _, _)) in ms.iter().enumerate() {
            if let Some(slot) = per_row.get_mut(*row) {
                slot.push((*s, *e, mi == active && !ms.is_empty()));
            }
        }
        per_row
    } else {
        Vec::new()
    };

    for (i, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let flat_idx = scroll + i;
        let y = i as f32 * LINE_H;
        match row {
            FlatRow::FileHeader(path) => {
                paint_file_header(
                    scope, session, files, path, text_x, y, baseline, w, chrome, &th,
                );
            }
            FlatRow::Gap { hidden, .. } => {
                scope.draw_text(
                    format!("{} unchanged lines — click to expand", hidden.len()),
                    Vec2 {
                        x: text_x,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                scope.draw_text(
                    "…".to_string(),
                    Vec2 {
                        x: GUTTER_PAD,
                        y: y + baseline,
                    },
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
                        Rect {
                            x: gutter_w,
                            y,
                            w: (w - gutter_w).max(0.0),
                            h: LINE_H,
                        },
                        bg,
                        Px(0.0),
                    );
                    scope.draw_rect(
                        Rect {
                            x: gutter_w - 4.0,
                            y: y + 3.0,
                            w: 3.0,
                            h: LINE_H - 6.0,
                        },
                        sign_color,
                        Px(0.0),
                    );
                }
                // Word highlights inside Modified hunks (Zed, modified only).
                // Paired by hunk-relative row index (Zed word_diffs), not
                // by text equality (breaks on duplicate lines).
                if let FlatRow::Del {
                    file,
                    hunk,
                    base_row,
                    ..
                } = row
                {
                    paint_word_diffs(
                        scope,
                        files,
                        *file,
                        *hunk,
                        *base_row,
                        text,
                        flat_idx,
                        text_x,
                        y + baseline,
                        chrome,
                        cache,
                    );
                } else if let FlatRow::Add { file, work_row, .. } = row {
                    paint_word_for_add(
                        scope,
                        files,
                        *file,
                        *work_row,
                        text,
                        flat_idx,
                        text_x,
                        y + baseline,
                        chrome,
                        cache,
                    );
                }
                scope.draw_text(
                    sign.to_string(),
                    Vec2 {
                        x: gutter_w - GUTTER_PAD - FONT_PX * 0.55,
                        y: y + baseline,
                    },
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
                            Rect {
                                x: x0,
                                y,
                                w: (x1 - x0).max(2.0),
                                h: LINE_H,
                            },
                            chrome.selection,
                            Px(0.0),
                        );
                    }
                }
                if !text.is_empty() {
                    scope.draw_text_with_family(
                        text.clone(),
                        Vec2 {
                            x: text_x,
                            y: y + baseline,
                        },
                        chrome.text,
                        Px(FONT_PX),
                        CODE_FAMILY,
                    );
                }
                // Find-match underlines (Zed buffer-search style: all
                // subtle, active stronger).
                if let Some(ranges) = find_ranges.get(flat_idx) {
                    paint_find_underlines(scope, text, flat_idx, text_x, y, ranges, chrome, cache);
                }
                // Caret.
                if let Some((ref cp, cw, cc)) = caret {
                    let here = match row {
                        FlatRow::Same { file, work_row, .. }
                        | FlatRow::Add { file, work_row, .. } => {
                            files[*file].path == *cp && *work_row == cw
                        }
                        _ => false,
                    };
                    if here {
                        let m = cache.metrics(1, flat_idx, text, FONT_PX);
                        let cx =
                            text_x + LineMetricsCache::x_for_col(m, cc.min(text.chars().count()));
                        scope.draw_rect(
                            Rect {
                                x: cx,
                                y: y + 2.0,
                                w: 2.0,
                                h: LINE_H - 4.0,
                            },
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
        Rect {
            x: gutter_w,
            y: 0.0,
            w: 1.0,
            h,
        },
        chrome.border,
        Px(0.0),
    );
}

/// Divider width between split panes (Zed 1px line + 8px handle).
const DIV_W: f32 = 9.0;

/// Truncate text to fit `[x, max_x)` using measured advances, with an
/// ellipsis when clipped (split left-pane gate at the divider).
fn fit_text(
    cache: &mut LineMetricsCache,
    flat_idx: usize,
    text: &str,
    x: f32,
    max_x: f32,
    font_px: f32,
) -> String {
    let avail = max_x - x - 4.0;
    if avail <= 0.0 {
        return String::new();
    }
    let n = text.chars().count();
    if n == 0 {
        return String::new();
    }
    let m = cache.metrics(3, flat_idx, text, font_px);
    if LineMetricsCache::x_for_col(m, n) <= avail {
        return text.to_string();
    }
    // Binary-search the longest prefix that fits with room for "…".
    let ell_w = font_px * 0.6;
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if LineMetricsCache::x_for_col(m, mid) + ell_w <= avail {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = text.chars().take(lo).collect();
    out.push('…');
    out
}

/// Find-match washes on one painted line (Zed buffer-search style: all
/// subtle, active stronger). `ranges` are char cols into `text`.
fn paint_find_underlines(
    scope: &mut DrawScope,
    text: &str,
    flat_idx: usize,
    text_x: f32,
    y: f32,
    ranges: &[(usize, usize, bool)],
    chrome: &crate::chrome::EditorChrome,
    cache: &mut LineMetricsCache,
) {
    if ranges.is_empty() || text.is_empty() {
        return;
    }
    let m = cache.metrics(1, flat_idx, text, FONT_PX);
    for (s, e, is_active) in ranges {
        let x0 = text_x + LineMetricsCache::x_for_col(m, *s);
        let x1 = text_x + LineMetricsCache::x_for_col(m, *e);
        scope.draw_rect(
            Rect {
                x: x0,
                y: y + LINE_H - 3.0,
                w: (x1 - x0).max(2.0),
                h: if *is_active { 3.0 } else { 1.5 },
            },
            if *is_active {
                chrome.caret
            } else {
                chrome.gutter_fg
            },
            Px(0.0),
        );
    }
}

/// Zed buffer search inside the diff (SearchableItem on the diff
/// editor): compiled find query, or None when the bar is closed/empty.
fn find_search_query(session: &SessionRef) -> Option<rext_core::SearchQuery> {
    if !*session.find_open.get() {
        return None;
    }
    let q = session.find_query.get().clone();
    if q.is_empty() {
        return None;
    }
    let opts = rext_core::SearchOptions {
        case_sensitive: *session.find_case.get(),
        whole_word: *session.find_word.get(),
        ..Default::default()
    };
    let query = if *session.find_regex.get() {
        rext_core::SearchQuery::regex(&q, opts)
    } else {
        rext_core::SearchQuery::text(&q, opts)
    };
    query.ok()
}

fn byte_to_col(line: &str, b: usize) -> usize {
    line.as_bytes()[..b.min(line.len())]
        .iter()
        .filter(|&&c| (c & 0xC0) != 0x80)
        .count()
}

/// Char-col match ranges of the compiled find query in `text`.
fn find_cols_in(query: &rext_core::SearchQuery, text: &str) -> Vec<(usize, usize)> {
    query
        .find_in_line(text)
        .iter()
        .map(|m| (byte_to_col(text, m.start), byte_to_col(text, m.end)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn paint_split(
    scope: &mut DrawScope,
    session: &SessionRef,
    files: &[FileDiff],
    pairs: &[SplitRow],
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
    scope.draw_rect(
        Rect {
            x: 0.0,
            y: 0.0,
            w: left_w,
            h,
        },
        chrome.editor_bg,
        Px(0.0),
    );
    scope.draw_rect(
        Rect {
            x: 0.0,
            y: 0.0,
            w: gutter_w,
            h,
        },
        chrome.gutter_bg,
        Px(0.0),
    );
    scope.draw_rect(
        Rect {
            x: right_x,
            y: 0.0,
            w: gutter_w,
            h,
        },
        chrome.gutter_bg,
        Px(0.0),
    );
    // Divider line (Zed split-resize-handle).
    scope.draw_rect(
        Rect {
            x: left_w,
            y: 0.0,
            w: 1.0,
            h,
        },
        chrome.border,
        Px(0.0),
    );

    let caret = session.diff_caret();
    // Right-pane offsets for selection paint.
    let mut row_off = 0usize;
    let mut offsets: Vec<usize> = Vec::with_capacity(pairs.len());
    for r in pairs {
        offsets.push(row_off);
        row_off += split_right_text(r).chars().count() + 1;
    }
    // Find matches over the paired rows (Zed SearchableItem): the
    // compiled query + active index; per-row washes paint inline below so
    // left/right sides stay side-aware. Order matches diff_find_matches
    // (left-then-right per pair row).
    let find_query = find_search_query(session);
    let find_total = find_query
        .as_ref()
        .map(|q| {
            pairs
                .iter()
                .map(|r| match r {
                    SplitRow::Same { text, .. } => 2 * q.find_in_line(text).len(),
                    SplitRow::Change { del, add } => {
                        del.as_ref()
                            .map(|d| q.find_in_line(&d.text).len())
                            .unwrap_or(0)
                            + add
                                .as_ref()
                                .map(|a| q.find_in_line(&a.text).len())
                                .unwrap_or(0)
                    }
                    _ => 0,
                })
                .sum::<usize>()
        })
        .unwrap_or(0);
    let find_active = (*session.find_match_idx.get()).min(find_total.saturating_sub(1));
    // Global match counter across paint rows, same order as
    // diff_find_matches (left-then-right per pair row).
    let mut find_counter = 0usize;

    for (i, row) in pairs.iter().skip(scroll).take(visible).enumerate() {
        let flat_idx = scroll + i;
        let y = i as f32 * LINE_H;
        match row {
            SplitRow::Header(path) => {
                paint_file_header(
                    scope, session, files, path, l_text_x, y, baseline, w, chrome, &th,
                );
            }
            SplitRow::Gap { hidden, .. } => {
                let label = format!("{} unchanged lines — click to expand", hidden.len());
                scope.draw_text(
                    fit_text(cache, flat_idx, &label, l_text_x, left_w, FONT_PX * 0.85),
                    Vec2 {
                        x: l_text_x,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                scope.draw_text(
                    label,
                    Vec2 {
                        x: r_text_x,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
            }
            // Zed LHS base excerpt: unchanged lines render text on both
            // sides (5247/5304, 5250/5307), not just line numbers.
            SplitRow::Same {
                text,
                base_row,
                work_row,
                ..
            } => {
                // Left: base line number + text, gated at the divider
                // (panel-edge clip) so long base lines never bleed right.
                scope.draw_text(
                    format!("{}", base_row + 1),
                    Vec2 {
                        x: gutter_w - GUTTER_PAD - 20.0,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                scope.draw_text_with_family(
                    fit_text(cache, flat_idx, text, l_text_x, left_w, FONT_PX),
                    Vec2 {
                        x: l_text_x,
                        y: y + baseline,
                    },
                    chrome.text,
                    Px(FONT_PX),
                    CODE_FAMILY,
                );
                if let Some(q) = find_query.as_ref() {
                    let ranges: Vec<(usize, usize, bool)> = find_cols_in(q, text)
                        .iter()
                        .map(|(s, e)| {
                            let active = find_counter == find_active;
                            find_counter += 1;
                            (*s, *e, active)
                        })
                        .collect();
                    paint_find_underlines(
                        scope, text, flat_idx, l_text_x, y, &ranges, chrome, cache,
                    );
                }
                // Right: work number + sign + text + caret/selection.
                scope.draw_text(
                    format!("{}", work_row + 1),
                    Vec2 {
                        x: r_gutter_x + GUTTER_PAD,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                paint_split_rhs(
                    scope,
                    files,
                    text,
                    flat_idx,
                    row,
                    r_text_x,
                    y + baseline,
                    chrome,
                    diff_sel,
                    cache,
                    &offsets,
                    &caret,
                );
                if let Some(q) = find_query.as_ref() {
                    let ranges: Vec<(usize, usize, bool)> = find_cols_in(q, text)
                        .iter()
                        .map(|(s, e)| {
                            let active = find_counter == find_active;
                            find_counter += 1;
                            (*s, *e, active)
                        })
                        .collect();
                    paint_find_underlines(
                        scope, text, flat_idx, r_text_x, y, &ranges, chrome, cache,
                    );
                }
            }
            // Zed modified pair: old text left (red wash) + new text right
            // (green wash) on ONE screen row (5248 ↔ 5305). Del-only rows
            // keep the deleted wash left with a gutter pill right; add-only
            // rows leave the left side blank.
            SplitRow::Change { del, add } => {
                // Left (base) side.
                if let Some(d) = del {
                    scope.draw_rect(
                        Rect {
                            x: gutter_w,
                            y,
                            w: (left_w - gutter_w).max(0.0),
                            h: LINE_H,
                        },
                        chrome.diff_deleted_bg,
                        Px(0.0),
                    );
                    scope.draw_rect(
                        Rect {
                            x: gutter_w - 4.0,
                            y: y + 3.0,
                            w: 3.0,
                            h: LINE_H - 6.0,
                        },
                        chrome.diff_deleted,
                        Px(0.0),
                    );
                    scope.draw_text(
                        format!("{}", d.base_row + 1),
                        Vec2 {
                            x: gutter_w - GUTTER_PAD - 20.0,
                            y: y + baseline,
                        },
                        chrome.diff_deleted,
                        Px(FONT_PX * 0.85),
                    );
                    paint_word_diffs(
                        scope,
                        files,
                        d.file,
                        d.hunk,
                        d.base_row,
                        &d.text,
                        flat_idx,
                        l_text_x,
                        y + baseline,
                        chrome,
                        cache,
                    );
                    if !d.text.is_empty() {
                        scope.draw_text_with_family(
                            fit_text(cache, flat_idx, d.text.as_str(), l_text_x, left_w, FONT_PX),
                            Vec2 {
                                x: l_text_x,
                                y: y + baseline,
                            },
                            chrome.text,
                            Px(FONT_PX),
                            CODE_FAMILY,
                        );
                    }
                    paint_hunk_controls(scope, files, d.file, d.hunk, y, chrome);
                    if let Some(q) = find_query.as_ref() {
                        let ranges: Vec<(usize, usize, bool)> = find_cols_in(q, &d.text)
                            .iter()
                            .map(|(s, e)| {
                                let active = find_counter == find_active;
                                find_counter += 1;
                                (*s, *e, active)
                            })
                            .collect();
                        paint_find_underlines(
                            scope, &d.text, flat_idx, l_text_x, y, &ranges, chrome, cache,
                        );
                    }
                }
                // Right (work) side.
                if let Some(a) = add {
                    scope.draw_rect(
                        Rect {
                            x: right_x + gutter_w,
                            y,
                            w: (w - right_x - gutter_w).max(0.0),
                            h: LINE_H,
                        },
                        chrome.diff_added_bg,
                        Px(0.0),
                    );
                    scope.draw_rect(
                        Rect {
                            x: right_x + gutter_w - 4.0,
                            y: y + 3.0,
                            w: 3.0,
                            h: LINE_H - 6.0,
                        },
                        chrome.diff_added,
                        Px(0.0),
                    );
                    scope.draw_text(
                        format!("{}", a.work_row + 1),
                        Vec2 {
                            x: r_gutter_x + GUTTER_PAD,
                            y: y + baseline,
                        },
                        chrome.diff_added,
                        Px(FONT_PX * 0.85),
                    );
                    scope.draw_text(
                        "+".to_string(),
                        Vec2 {
                            x: right_x + gutter_w - GUTTER_PAD - FONT_PX * 0.55,
                            y: y + baseline,
                        },
                        chrome.diff_added,
                        Px(FONT_PX * 0.85),
                    );
                    paint_word_for_add(
                        scope,
                        files,
                        a.file,
                        a.work_row,
                        &a.text,
                        flat_idx,
                        r_text_x,
                        y + baseline,
                        chrome,
                        cache,
                    );
                    paint_split_rhs(
                        scope,
                        files,
                        a.text.as_str(),
                        flat_idx,
                        row,
                        r_text_x,
                        y + baseline,
                        chrome,
                        diff_sel,
                        cache,
                        &offsets,
                        &caret,
                    );
                    if let Some(q) = find_query.as_ref() {
                        let ranges: Vec<(usize, usize, bool)> = find_cols_in(q, &a.text)
                            .iter()
                            .map(|(s, e)| {
                                let active = find_counter == find_active;
                                find_counter += 1;
                                (*s, *e, active)
                            })
                            .collect();
                        paint_find_underlines(
                            scope, &a.text, flat_idx, r_text_x, y, &ranges, chrome, cache,
                        );
                    }
                } else {
                    // Zed zero-height deleted marker on the right gutter.
                    scope.draw_rect(
                        Rect {
                            x: r_gutter_x + 2.0,
                            y: y + LINE_H / 2.0 - 3.0,
                            w: 12.0,
                            h: 6.0,
                        },
                        chrome.diff_deleted,
                        Px(3.0),
                    );
                }
            }
        }
    }

    scope.draw_rect(
        Rect {
            x: right_x + gutter_w,
            y: 0.0,
            w: 1.0,
            h,
        },
        chrome.border,
        Px(0.0),
    );
}

/// Right-pane text + selection + caret for one pair row (Zed RHS editor:
/// `text` is the work-side text, `row` the whole split row for offsets).
#[allow(clippy::too_many_arguments)]
fn paint_split_rhs(
    scope: &mut DrawScope,
    files: &[FileDiff],
    text: &str,
    flat_idx: usize,
    row: &SplitRow,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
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
            scope.draw_rect(
                Rect {
                    x: x0,
                    y,
                    w: (x1 - x0).max(2.0),
                    h: LINE_H,
                },
                chrome.selection,
                Px(0.0),
            );
        }
    }
    if !text.is_empty() {
        scope.draw_text_with_family(
            text.to_string(),
            Vec2 {
                x: text_x,
                y: baseline_y,
            },
            chrome.text,
            Px(FONT_PX),
            CODE_FAMILY,
        );
    }
    if let Some((cp, cw, cc)) = caret {
        let here = match row {
            SplitRow::Same { file, work_row, .. } => files[*file].path == *cp && *work_row == *cw,
            SplitRow::Change { add: Some(a), .. } => {
                a.file < files.len() && files[a.file].path == *cp && a.work_row == *cw
            }
            _ => false,
        };
        if here {
            let m = cache.metrics(2, flat_idx, text, FONT_PX);
            let cx = text_x + LineMetricsCache::x_for_col(m, (*cc).min(text.chars().count()));
            scope.draw_rect(
                Rect {
                    x: cx,
                    y: y + 2.0,
                    w: 2.0,
                    h: LINE_H - 4.0,
                },
                chrome.caret,
                Px(0.0),
            );
        }
    }
}

/// Word highlights for a Del row: per-row diff against the Add row at
/// the same hunk-relative index (Zed highlights word diffs; modified
/// hunks only). Positions are measured, not estimated.
fn paint_word_diffs(
    scope: &mut DrawScope,
    files: &[FileDiff],
    file: usize,
    hi: usize,
    base_row: usize,
    row_text: &str,
    flat_idx: usize,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
    cache: &mut LineMetricsCache,
) {
    let Some(f) = files.get(file) else { return };
    let Some(h) = f.hunks.get(hi) else { return };
    if h.kind != rext_core::HunkKind::Modified {
        return;
    }
    let rel_idx = base_row.saturating_sub(h.base_rows.start);
    // Counterpart Add row: same hunk-relative index into the work range.
    let counterpart_wr =
        h.buffer_rows.start + rel_idx.min(h.buffer_rows.len().saturating_sub(1).max(0));
    let counterpart = if h.buffer_rows.is_empty() {
        String::new()
    } else {
        f.rows
            .iter()
            .find_map(|r| match r {
                DiffRow::Add { text, work_row, .. } if *work_row == counterpart_wr => {
                    Some(text.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    };
    let (ranges, _) = rext_core::word_ranges(row_text, &counterpart);
    paint_word_rects(
        scope,
        row_text,
        ranges,
        flat_idx,
        text_x,
        baseline_y,
        chrome.diff_word_deleted_bg,
        cache,
    );
}

/// Word highlights for an Add row: per-row diff against the Del row at
/// the same hunk-relative index.
fn paint_word_for_add(
    scope: &mut DrawScope,
    files: &[FileDiff],
    file: usize,
    work_row: usize,
    text: &str,
    flat_idx: usize,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
    cache: &mut LineMetricsCache,
) {
    let Some(f) = files.get(file) else { return };
    let Some(hi) = f
        .hunks
        .iter()
        .position(|h| h.buffer_rows.contains(&work_row))
    else {
        return;
    };
    let h = &f.hunks[hi];
    if h.kind != rext_core::HunkKind::Modified {
        return;
    }
    let rel_idx = work_row.saturating_sub(h.buffer_rows.start);
    let base_row = h.base_rows.start + rel_idx.min(h.base_rows.len().saturating_sub(1).max(0));
    let counterpart = f
        .rows
        .iter()
        .find_map(|r| match r {
            DiffRow::Del {
                text: t,
                hunk,
                base_row: b,
                ..
            } if *hunk == hi && *b == base_row => Some(t.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let (_, row_ranges) = rext_core::word_ranges(&counterpart, text);
    paint_word_rects(
        scope,
        text,
        row_ranges,
        flat_idx,
        text_x,
        baseline_y,
        chrome.diff_word_added_bg,
        cache,
    );
}

/// Word rects at measured advances (Zed display-converter positions).
/// Ranges are byte offsets; convert to char cols for the metrics.
fn paint_word_rects(
    scope: &mut DrawScope,
    text: &str,
    ranges: Vec<std::ops::Range<usize>>,
    flat_idx: usize,
    text_x: f32,
    baseline_y: f32,
    color: Color,
    cache: &mut LineMetricsCache,
) {
    if ranges.is_empty() || text.is_empty() {
        return;
    }
    let byte_to_char = |b: usize| text[..b.min(text.len())].chars().count();
    let m = cache.metrics(3, flat_idx, text, FONT_PX);
    for r in ranges {
        let s = byte_to_char(r.start).min(text.chars().count());
        let e = byte_to_char(r.end).min(text.chars().count());
        if s >= e {
            continue;
        }
        let x0 = text_x + LineMetricsCache::x_for_col(m, s);
        let x1 = text_x + LineMetricsCache::x_for_col(m, e);
        scope.draw_rect(
            Rect {
                x: x0,
                y: baseline_y + (FONT_PX - LINE_H) * 0.5,
                w: (x1 - x0).max(2.0),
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
        Vec2 {
            x: 2.0,
            y: baseline,
        },
        chrome.gutter_fg_active,
        Px(FONT_PX * 0.8),
    );
    scope.draw_text(
        "‹›".to_string(),
        Vec2 {
            x: 14.0,
            y: baseline,
        },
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
            editable: true,
            origin: None,
            rows: vec![
                DiffRow::Same {
                    text: "alpha".into(),
                    work_row: 0,
                    base_row: 0,
                },
                DiffRow::Del {
                    text: "beta".into(),
                    hunk: 0,
                    base_row: 1,
                },
                DiffRow::Add {
                    text: "BETA".into(),
                    work_row: 1,
                },
                DiffRow::Same {
                    text: "gamma".into(),
                    work_row: 2,
                    base_row: 2,
                },
                DiffRow::Gap {
                    hidden: vec![("delta".into(), 3, 3), ("eps".into(), 4, 4)],
                },
                DiffRow::Same {
                    text: "zeta".into(),
                    work_row: 5,
                    base_row: 5,
                },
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

    #[test]
    fn split_offsets_use_paired_rows() {
        // Paired screen rows: the Change(beta/BETA) pair sits at pair row 2
        // (header + alpha before it), not at flat row 3.
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        let pairs = pair_split(&files, &flat);
        assert_eq!(flat_offset(&flat, 2, 0), 12);
        assert_eq!(
            split_offset(&pairs, 2, 0),
            "f.txt".len() + 1 + "alpha".len() + 1
        );
        assert_eq!(
            flat_offset(&flat, 3, 0),
            "f.txt".len() + 1 + "alpha".len() + 1 + "beta".len() + 1
        );
    }

    #[test]
    fn split_pairs_modified_rows() {
        // Zed LHS/RHS excerpt pairing: Del(beta)+Add(BETA) share ONE
        // screen row (5248 ↔ 5305) instead of stacking.
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        let pairs = pair_split(&files, &flat);
        // header + Same + Change(beta/BETA) + Same + Gap + Same = 6 rows
        assert_eq!(pairs.len(), 6);
        assert!(
            matches!(&pairs[2], SplitRow::Change { del: Some(d), add: Some(a) }
            if d.text == "beta" && a.text == "BETA")
        );
        // Same rows pass through on both sides.
        assert!(matches!(&pairs[1], SplitRow::Same { .. }));
        // Right-side text of the pair is the work text.
        assert_eq!(split_right_text(&pairs[2]), "BETA");
        // Offsets live in pair space: pair row 2 follows header+alpha.
        assert_eq!(
            split_offset(&pairs, 2, 0),
            "f.txt".len() + 1 + "alpha".len() + 1
        );
        // Selection inside the pair maps back to buffer row 1.
        let (s, e) = split_range_to_buffer(
            &pairs,
            split_offset(&pairs, 2, 1),
            split_offset(&pairs, 2, 3),
        )
        .unwrap();
        assert_eq!((s.row, s.column), (1, 1));
        assert_eq!((e.row, e.column), (1, 3));
        // Hunk lookup resolves through the pair.
        assert_eq!(hunk_at_pair(&files, &pairs, 2), Some((0, 0)));
        // Pure deletion rides alone with an empty right side + pill.
        let mut dels = sample_files();
        dels[0].rows = vec![DiffRow::Del {
            text: "gone".into(),
            hunk: 0,
            base_row: 0,
        }];
        dels[0].hunks[0].buffer_rows = 0..0;
        dels[0].hunks[0].base_rows = 0..1;
        let dflat = flatten(&dels, &HashSet::new());
        let dpairs = pair_split(&dels, &dflat);
        assert!(matches!(
            &dpairs[1],
            SplitRow::Change {
                del: Some(_),
                add: None
            }
        ));
        assert_eq!(split_right_text(&dpairs[1]), "");
    }

    #[test]
    fn nearest_editable_never_kills_caret() {
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        // flat: 0 header, 1 Same, 2 Del, 3 Add, 4 Same, 5 Gap, 6 Same
        // Del row → nearest editable (Add below wins ties by scan order).
        assert_eq!(nearest_editable(&files, &flat, 2), Some((0, 1, 4)));
        // Header → first editable row.
        assert_eq!(nearest_editable(&files, &flat, 0), Some((0, 0, 0)));
        // Gap → neighbor editable.
        assert!(nearest_editable(&files, &flat, 5).is_some());
        // Same row → itself, col 0.
        assert_eq!(nearest_editable(&files, &flat, 4), Some((0, 2, 0)));
        // Empty view → None.
        assert_eq!(nearest_editable(&[], &[], 0), None);
    }

    #[test]
    fn flat_range_maps_back_to_buffer() {
        // flat: 0 header, 1 Same(alpha w0), 2 Del(beta), 3 Add(BETA w1),
        // 4 Same(gamma w2), 5 Gap, 6 Same(zeta w5)
        let files = sample_files();
        let flat = flatten(&files, &HashSet::new());
        // Inside the Add row: buffer row 1, cols 1..3.
        let (s, e) =
            flat_range_to_buffer(&flat, flat_offset(&flat, 3, 1), flat_offset(&flat, 3, 3))
                .unwrap();
        assert_eq!((s.row, s.column), (1, 1));
        assert_eq!((e.row, e.column), (1, 3));
        // Range starting inside Del clamps forward to the Add row.
        let lo = flat_offset(&flat, 2, 1);
        let hi = flat_offset(&flat, 3, 2);
        let (s, e) = flat_range_to_buffer(&flat, lo, hi).unwrap();
        assert_eq!((s.row, s.column), (1, 0));
        assert_eq!((e.row, e.column), (1, 2));
        // Split pair space: the pair row maps straight to buffer row 1.
        let pairs = pair_split(&files, &flat);
        let (s, e) = split_range_to_buffer(
            &pairs,
            split_offset(&pairs, 2, 0),
            split_offset(&pairs, 2, 4),
        )
        .unwrap();
        assert_eq!((s.row, s.column), (1, 0));
        assert_eq!((e.row, e.column), (1, 4));
    }

    #[test]
    fn fit_scroll_reveals_minimally() {
        // Row above → jump to it; row below → minimal shift; inside → stay.
        assert_eq!(fit_row(10, 5, 7), 7);
        assert_eq!(fit_row(10, 5, 16), 12);
        assert_eq!(fit_row(10, 5, 12), 10);
        assert_eq!(fit_row(10, 5, 10), 10);
        assert_eq!(fit_row(10, 5, 14), 10);
    }

    #[test]
    fn find_cols_measure_char_cols() {
        let q = rext_core::SearchQuery::text("beta", rext_core::SearchOptions::default()).unwrap();
        assert_eq!(
            find_cols_in(&q, "beta BETA beta"),
            vec![(0, 4), (5, 9), (10, 14)]
        );
        assert_eq!(byte_to_col("aéx", 1), 1);
        assert_eq!(byte_to_col("aéx", 3), 2);
    }

    #[test]
    fn tab_keys_cover_all_targets() {
        use super::DiffTarget;
        assert_eq!(tab_key_for(&DiffTarget::Uncommitted, None), "uncommitted");
        assert_eq!(tab_key_for(&DiffTarget::Staged, None), "staged");
        assert_eq!(tab_key_for(&DiffTarget::Unstaged, None), "unstaged");
        assert_eq!(
            tab_key_for(&DiffTarget::Solo, Some(&PathBuf::from("f.txt"))),
            "solo:f.txt"
        );
        assert_eq!(
            tab_key_for(&DiffTarget::Commit("abc123".into()), None),
            "commit:abc123"
        );
        assert_eq!(tab_key_for(&DiffTarget::Stash(0), None), "stash:0");
    }

    #[test]
    fn header_hit_zones_match_paint() {
        assert_eq!(header_hit_at(0.0), HeaderHit::Fold);
        assert_eq!(header_hit_at(21.9), HeaderHit::Fold);
        assert_eq!(header_hit_at(22.0), HeaderHit::Stage);
        assert_eq!(header_hit_at(41.9), HeaderHit::Stage);
        assert_eq!(header_hit_at(42.0), HeaderHit::Open);
        assert_eq!(header_hit_at(400.0), HeaderHit::Open);
    }

    #[test]
    fn folded_files_emit_header_only() {
        let files = sample_files();
        let mut folded = HashSet::new();
        folded.insert(PathBuf::from("f.txt"));
        let rows = flatten_folded(&files, &HashSet::new(), &folded);
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0], FlatRow::FileHeader(_)));
        // Unfolded: header + rows again.
        let rows = flatten_folded(&files, &HashSet::new(), &HashSet::new());
        assert!(rows.len() > 1);
    }
}
