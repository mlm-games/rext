#![allow(non_snake_case)]
//! The text surface. Same shape as renamite-ui/src/panels/viewport.rs -
//! a `repose_canvas::Canvas` with pointer/key/scroll modifiers, painting only
//! the visible line window. Coordinates are px (see repose-canvas docs).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::*;
use rext_core::{Cmd, DisplayPoint, Point};

use crate::chrome::{layout::*, zed_chrome};
use crate::keymap::{self, AppAction};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;

pub fn EditorSurface(session: SessionRef) -> View {
    let chrome = zed_chrome();
    // Cell is Copy-friendly; store it inside a Mutable-friendly Rc via remember.
    let size_px: Rc<Cell<(f32, f32)>> =
        remember_with_key("rext:ed_size", || Cell::new((800.0f32, 600.0f32)));
    // Drive wrap width from last frame's measured size (paint must never
    // take ws.borrow_mut(): the paint walk runs under a ws.borrow() held
    // elsewhere → RefCell panic). One frame of lag, self-correcting.
    {
        use repose_text::metrics_for_textfield;
        let wrap_on = *session.soft_wrap.get();
        let (w, _) = size_px.get();
        if wrap_on {
            let probe = metrics_for_textfield(
                "MMMMMMMMMM",
                FONT_PX,
                crate::metrics_cache::CODE_FAMILY,
                400,
                0,
                0.0,
                None,
            );
            let total: f32 = probe.positions.last().copied().unwrap_or(FONT_PX * 10.0);
            let adv = (total / 10.0).max(1.0);
            let cols = ((w - 120.0) / adv).floor() as usize;
            let mut ws = session.ws.borrow_mut();
            if let Some(h) = ws.active_mut() {
                if cols > 8 {
                    h.display.soft_wrap = rext_core::SoftWrap::EditorWidth(w);
                    h.display.set_wrap_cols(Some(cols));
                } else {
                    h.display.soft_wrap = rext_core::SoftWrap::Off;
                    h.display.set_wrap_cols(None);
                }
            }
        } else {
            let mut ws = session.ws.borrow_mut();
            if let Some(h) = ws.active_mut() {
                h.display.soft_wrap = rext_core::SoftWrap::Off;
                h.display.set_wrap_cols(None);
            }
        }
    }
    let dragging: Rc<Cell<bool>> = remember_with_key("rext:ed_drag", || Cell::new(false));
    let metrics: Rc<RefCell<LineMetricsCache>> = remember_with_key("rext:ed_metrics", || {
        RefCell::new(LineMetricsCache::default())
    });

    let gutter_w = {
        let ws = session.ws.borrow();
        let n = ws
            .active()
            .map(|h| h.buffer.len_lines())
            .unwrap_or(1)
            .max(1);
        let digits = ((n as f32).log10().floor() as usize) + 1;
        GUTTER_PAD * 2.0 + digits.max(2) as f32 * (FONT_PX * 0.6)
    };

    let page_rows = {
        let h = size_px.get().1;
        ((h / LINE_H).floor() as usize).max(1)
    };

    let s_key = session.clone();
    let s_down = session.clone();
    let s_move = session.clone();
    let s_scroll = session.clone();
    let s_paint = session.clone();
    let size_paint = size_px.clone();
    let drag_flag = dragging;
    let drag_move = drag_flag.clone();
    let drag_up = drag_flag.clone();
    let metrics_paint = metrics.clone();
    let metrics_hit = metrics;

    let hit = Rc::new(move |x: f32, y: f32| -> Point {
        let ws = session.ws.borrow();
        let Some(h) = ws.active() else {
            return Point::default();
        };
        let drow = h.scroll_row + (y / LINE_H).floor().max(0.0) as usize;
        let (row, wrap_idx) = h.display.buffer_row_of(&h.buffer, drow);
        let segs = h.display.wrap_segments(&h.buffer, row);
        let base_col = segs.get(wrap_idx).map(|(s, _)| *s).unwrap_or(0);
        let segment = h.display.display_segment(&h.buffer, row, wrap_idx);
        let mut cache = metrics_hit.borrow_mut();
        let m = cache.metrics_seg(h.buffer.version(), row, wrap_idx, &segment, FONT_PX);
        let local_x = (x - gutter_w - TEXT_PAD).max(0.0);
        let dcol = base_col + LineMetricsCache::col_for_x(m, local_x);
        h.display.display_to_point(
            &h.buffer,
            DisplayPoint {
                row: drow,
                column: dcol,
            },
        )
    });
    let hit_down = hit.clone();
    let hit_move = hit;

    Canvas(
        Modifier::new()
            .fill_max_size()
            .background(chrome.editor_bg)
            .overflow(repose_core::Overflow::Clip)
            .focusable(true)
            .on_pointer_down(move |ev: PointerEvent| {
                if !matches!(ev.event, PointerEventKind::Down(PointerButton::Primary)) {
                    return;
                }
                drag_flag.set(true);
                let p = hit_down(ev.position.x, ev.position.y);
                if ev.modifiers.alt {
                    s_down.add_cursor(p);
                } else {
                    s_down.dispatch(
                        Cmd::SetCaret {
                            point: p,
                            extend: ev.modifiers.shift,
                        },
                        false,
                    );
                }
                ev.consume();
            })
            .on_pointer_move(move |ev: PointerEvent| {
                if !drag_move.get() {
                    return;
                }
                let p = hit_move(ev.position.x, ev.position.y);
                s_move.dispatch(
                    Cmd::SetCaret {
                        point: p,
                        extend: true,
                    },
                    false,
                );
            })
            .on_pointer_up(move |_ev: PointerEvent| {
                drag_up.set(false);
            })
            .on_scroll(move |delta: Vec2| {
                // delta.y > 0 typically means scroll content up / view down
                let rows = (delta.y / LINE_H).round() as isize;
                if rows != 0 {
                    s_scroll.dispatch(Cmd::ScrollBy { rows }, false);
                }
                Vec2::ZERO // consumed
            })
            .on_key_event(move |ev: KeyEvent| {
                let outcome = keymap::translate(&s_key, &ev, &["Workspace", "Editor"], page_rows);
                let Some(act) = (match outcome {
                    keymap::TranslateOutcome::Action(act) => Some(act),
                    keymap::TranslateOutcome::Pending => return true,
                    keymap::TranslateOutcome::NoMatch => None,
                }) else {
                    return false;
                };
                match act.app {
                    Some(AppAction::TogglePalette) => {
                        s_key.palette_search_mode.set(false);
                        s_key.palette_open.update(|v| *v = !*v);
                        true
                    }
                    Some(AppAction::ToggleProjectSearch) => {
                        // Ctrl+Shift+F: palette in project-search mode,
                        // pre-filled from the primary selection.
                        let pre = {
                            let ws = s_key.ws.borrow();
                            ws.active()
                                .map(|h| {
                                    let (a, b) = h.selections.primary().range_offsets(&h.buffer);
                                    if a != b {
                                        let t = h.buffer.slice_chars(a, b);
                                        if !t.contains('\n') && t.chars().count() <= 80 {
                                            t
                                        } else {
                                            String::new()
                                        }
                                    } else {
                                        String::new()
                                    }
                                })
                                .unwrap_or_default()
                        };
                        s_key.palette_search_mode.set(true);
                        s_key.palette_query.set(pre);
                        s_key.palette_sel.set(0);
                        s_key.palette_open.set(true);
                        true
                    }
                    Some(AppAction::ClosePalette) => {
                        if *s_key.palette_open.get() {
                            s_key.palette_open.set(false);
                            true
                        } else if *s_key.find_open.get() {
                            s_key.find_open.set(false);
                            true
                        } else {
                            false
                        }
                    }
                    Some(AppAction::ToggleFind) => {
                        let was_open = *s_key.find_open.get();
                        if !was_open {
                            // Pre-fill from primary selection.
                            let ws = s_key.ws.borrow();
                            if let Some(h) = ws.active() {
                                let (a, b) = h.selections.primary().range_offsets(&h.buffer);
                                if a != b {
                                    let text = h.buffer.slice_chars(a, b);
                                    if !text.contains('\n') && text.chars().count() <= 80 {
                                        s_key.find_query.set(text);
                                    }
                                }
                            }
                            s_key.find_match_idx.set(0);
                        }
                        s_key.find_open.set(!was_open);
                        true
                    }
                    Some(AppAction::ToggleGitPanel) => {
                        // Lathe Ctrl+Shift+G: toggle left dock Git tab.
                        // The shell can't report the active tab, so track
                        // the last requested side on the session.
                        let to_git = !*s_key.git_panel_shown.get();
                        s_key.git_panel_shown.set(to_git);
                        s_key.focus_git_panel(to_git);
                        true
                    }
                    Some(AppAction::FindNext) => {
                        s_key.find_match_idx.update(|v| {
                            let (n, _) = crate::panels::find_bar::find_matches(&s_key);
                            *v = if n == 0 { 0 } else { (*v + 1) % n };
                        });
                        jump_to_find(&s_key);
                        true
                    }
                    Some(AppAction::FindPrev) => {
                        s_key.find_match_idx.update(|v| {
                            let (n, _) = crate::panels::find_bar::find_matches(&s_key);
                            *v = if n == 0 { 0 } else { (*v + n - 1) % n };
                        });
                        jump_to_find(&s_key);
                        true
                    }
                    Some(AppAction::ToggleReplace) => {
                        // Zed search::ToggleReplace (ctrl-h): show/hide the
                        // find-bar replacement row.
                        s_key.find_replace_open.update(|v| *v = !*v);
                        true
                    }
                    Some(AppAction::ReplaceNext) => {
                        crate::panels::find_bar::find_replace_next(&s_key);
                        true
                    }
                    Some(AppAction::ReplaceAll) => {
                        crate::panels::find_bar::find_replace_all(&s_key);
                        true
                    }
                    None => {
                        s_key.dispatch(act.cmd, act.extend);
                        true
                    }
                    _ => false,
                }
            }),
        move |scope: &mut DrawScope| {
            paint(
                scope,
                &s_paint,
                &chrome,
                gutter_w,
                &size_paint,
                &mut metrics_paint.borrow_mut(),
            );
        },
    )
}

fn jump_to_find(session: &SessionRef) {
    let (_, matches) = crate::panels::find_bar::find_matches(session);
    if matches.is_empty() {
        return;
    }
    let idx = (*session.find_match_idx.get()).min(matches.len() - 1);
    let (row, sc, _) = matches[idx];
    session.jump_to_active(rext_core::Point { row, column: sc });
}

fn paint(
    scope: &mut DrawScope,
    session: &SessionRef,
    chrome: &crate::chrome::EditorChrome,
    gutter_w: f32,
    size_px: &Cell<(f32, f32)>,
    cache: &mut LineMetricsCache,
) {
    let w = scope.size.width;
    let h = scope.size.height;
    size_px.set((w, h));

    let ws = session.ws.borrow();
    let Some(ed) = ws.active() else {
        // No buffer (shouldn't normally happen — Workspace keeps a scratch
        // buffer — but paint the empty state instead of a dead canvas).
        scope.draw_rect(
            Rect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            },
            chrome.editor_bg,
            Px(0.0),
        );
        scope.draw_text(
            "No open buffer — Ctrl+P → File: New Untitled",
            Vec2 {
                x: gutter_w + TEXT_PAD,
                y: h * 0.4,
            },
            chrome.gutter_fg_active,
            Px(FONT_PX),
        );
        return;
    };
    let ws = session.ws.borrow();
    let Some(ed) = ws.active() else {
        // No buffer (shouldn't normally happen — Workspace keeps a scratch
        // buffer — but paint the empty state instead of a dead canvas).
        scope.draw_rect(
            Rect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            },
            chrome.editor_bg,
            Px(0.0),
        );
        scope.draw_text(
            "No open buffer — Ctrl+P → File: New Untitled",
            Vec2 {
                x: gutter_w + TEXT_PAD,
                y: h * 0.4,
            },
            chrome.gutter_fg_active,
            Px(FONT_PX),
        );
        return;
    };
    let buf = &ed.buffer;
    let first = ed.scroll_row;
    let visible = (h / LINE_H).ceil() as usize + 2;
    let last_d = (first + visible).min(ed.display.display_row_count(buf));
    let text_x = gutter_w + TEXT_PAD;
    let baseline = (LINE_H - FONT_PX) * 0.5;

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

    let sel_ranges = ed.selections.ranges(buf);
    let primary = ed.selections.primary();
    let caret = primary.head();
    let caret_dp = ed.display.point_to_display(buf, caret);
    let caret_rows: Vec<usize> = ed.selections.all().iter().map(|s| s.head().row).collect();

    let (find_matches, find_active) = if *session.find_open.get() {
        let (_, m) = crate::panels::find_bar::find_matches(session);
        let a = (*session.find_match_idx.get()).min(m.len().saturating_sub(1));
        (m, a)
    } else {
        (Vec::new(), 0)
    };

    // Diff hunks for the visible window, resolved to (row_range, color).
    // Deleted hunks are zero-width at the deletion row: paint the marker on
    // that row itself. `session.diffs` is a separate RefCell from `ws`, so
    // borrowing both is safe. Hunk rows are buffer rows; the last visible
    // buffer row derives from the last display row.
    let last_buf_row = ed.display.buffer_row_of(buf, last_d).0;
    let first_buf_row = ed.display.buffer_row_of(buf, first).0;
    let diff_marks: Vec<(std::ops::Range<usize>, Color)> = {
        let active_id = ws.active_id();
        let diffs = session.diffs.borrow();
        match active_id.and_then(|id| diffs.get(&id)) {
            None => Vec::new(),
            Some(d) => d
                .hunks_intersecting_rows(first_buf_row..last_buf_row + 1)
                .map(|h| {
                    let color = match h.kind {
                        rext_core::HunkKind::Added => chrome.diff_added,
                        rext_core::HunkKind::Modified => chrome.diff_modified,
                        rext_core::HunkKind::Deleted => chrome.diff_deleted,
                    };
                    (h.buffer_rows.clone(), color)
                })
                .collect(),
        }
    };

    for drow in first..last_d {
        let (row, wrap_idx) = ed.display.buffer_row_of(buf, drow);
        let y = (drow - first) as f32 * LINE_H;
        let segs = ed.display.wrap_segments(buf, row);
        let seg_start = segs.get(wrap_idx).map(|(s, _)| *s).unwrap_or(0);
        let display = ed.display.display_segment(buf, row, wrap_idx);

        // indent guides (first wrap row only; indent lives at line start)
        if wrap_idx == 0 {
            let raw = buf.line(row);
            let indent_chars = raw.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            if indent_chars >= 2 {
                let m = cache.metrics_seg(buf.version(), row, 0, &display, FONT_PX);
                let tab_w = 4;
                let mut col = 0usize;
                for ch in raw.chars().take(indent_chars) {
                    if ch == '\t' {
                        col += tab_w - (col % tab_w);
                    } else {
                        col += 1;
                    }
                    if col % tab_w == 0 {
                        let dcol = ed
                            .display
                            .point_to_display(
                                buf,
                                Point {
                                    row,
                                    column: col.min(buf.line_len(row)),
                                },
                            )
                            .column;
                        let dx = text_x + LineMetricsCache::x_for_col(m, dcol);
                        let active = caret.row == row
                            || ed.selections.all().iter().any(|sl| {
                                let h = sl.head();
                                h.row == row || sl.tail().row == row
                            });
                        scope.draw_rect(
                            Rect {
                                x: dx,
                                y,
                                w: 1.0,
                                h: LINE_H,
                            },
                            if active {
                                chrome.indent_guide_active
                            } else {
                                chrome.indent_guide
                            },
                            Px(0.0),
                        );
                    }
                }
            }
        }

        if row == caret.row {
            scope.draw_rect(
                Rect {
                    x: 0.0,
                    y,
                    w,
                    h: LINE_H,
                },
                chrome.current_line,
                Px(0.0),
            );
        }

        // find matches (all subtle, active one stronger)
        if !find_matches.is_empty() {
            let m = cache.metrics_seg(buf.version(), row, wrap_idx, &display, FONT_PX);
            for (i, (mr, mc0, mc1)) in find_matches.iter().enumerate() {
                if *mr != row {
                    continue;
                }
                let dp0 = ed
                    .display
                    .point_to_display(buf, Point { row, column: *mc0 });
                let dp1 = ed
                    .display
                    .point_to_display(buf, Point { row, column: *mc1 });
                if drow < dp0.row || drow > dp1.row {
                    continue;
                }
                // Clip the match span to this segment.
                let c0 = if dp0.row == drow {
                    dp0.column
                } else {
                    seg_start
                }
                .max(seg_start);
                let c1 = if dp1.row == drow {
                    dp1.column
                } else {
                    seg_start + display.chars().count().max(1)
                };
                if c1 <= seg_start || c0 < seg_start {
                    continue;
                }
                let x0 = text_x + LineMetricsCache::x_for_col(m, c0 - seg_start);
                let x1 = text_x + LineMetricsCache::x_for_col(m, c1.max(c0 + 1) - seg_start);
                let is_active = i == find_active;
                scope.draw_rect(
                    Rect {
                        x: x0,
                        y: y + LINE_H - 3.0,
                        w: (x1 - x0).max(2.0),
                        h: if is_active { 3.0 } else { 1.5 },
                    },
                    if is_active {
                        chrome.caret
                    } else {
                        chrome.gutter_fg
                    },
                    Px(0.0),
                );
            }
        }

        // selections (all cursors), clipped to this segment
        for (sel_a, sel_b) in &sel_ranges {
            if sel_a == sel_b {
                continue;
            }
            let pa = buf.point_of(*sel_a);
            let pb = buf.point_of(*sel_b);
            let dpa = ed.display.point_to_display(buf, pa);
            let dpb = ed.display.point_to_display(buf, pb);
            let (lo, hi) = if (dpa.row, dpa.column) <= (dpb.row, dpb.column) {
                (dpa, dpb)
            } else {
                (dpb, dpa)
            };
            if drow < lo.row || drow > hi.row {
                continue;
            }
            let seg_end = seg_start + display.chars().count();
            let c0 = (if lo.row == drow { lo.column } else { seg_start }).clamp(seg_start, seg_end);
            let c1 = (if hi.row == drow { hi.column } else { seg_end }).clamp(seg_start, seg_end);
            if c0 < c1 {
                let m = cache.metrics_seg(buf.version(), row, wrap_idx, &display, FONT_PX);
                let x0 = text_x + LineMetricsCache::x_for_col(m, c0 - seg_start);
                let x1 = text_x + LineMetricsCache::x_for_col(m, c1 - seg_start);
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

        // line number (first wrap row only; UI font — gutter is chrome)
        if wrap_idx == 0 {
            let num = format!("{}", row + 1);
            let nx = gutter_w - GUTTER_PAD - num.len() as f32 * FONT_PX * 0.55;
            scope.draw_text(
                num,
                Vec2 {
                    x: nx,
                    y: y + baseline,
                },
                if caret_rows.contains(&row) {
                    chrome.gutter_fg_active
                } else {
                    chrome.gutter_fg
                },
                Px(FONT_PX * 0.85),
            );
        }

        for (range, color) in &diff_marks {
            // Non-empty ranges use contains; deleted (empty) hunks paint on
            // their anchor row. First wrap row only to avoid repeat markers.
            if wrap_idx != 0 {
                break;
            }
            let hit = if range.is_empty() {
                range.start == row
            } else {
                range.contains(&row)
            };
            if hit {
                scope.draw_rect(
                    Rect {
                        x: gutter_w - 4.0,
                        y: y + 3.0,
                        w: 3.0,
                        h: LINE_H - 6.0,
                    },
                    *color,
                    Px(0.0),
                );
                break;
            }
        }

        if !display.is_empty() {
            paint_spans_seg(
                scope,
                session,
                buf,
                row,
                wrap_idx,
                &display,
                seg_start,
                text_x,
                y + baseline,
                chrome,
                cache,
            );
        }
    }
    // carets (all cursors; primary last so it paints on top)
    let mut carets: Vec<_> = ed
        .selections
        .all()
        .iter()
        .map(|s| ed.display.point_to_display(buf, s.head()))
        .collect();
    carets.sort_by_key(|dp| {
        if dp.row == caret_dp.row && dp.column == caret_dp.column {
            1
        } else {
            0
        }
    });
    for cdp in carets {
        if cdp.row < first || cdp.row >= last_d {
            continue;
        }
        let y = (cdp.row - first) as f32 * LINE_H;
        let (brow, widx) = ed.display.buffer_row_of(buf, cdp.row);
        let segs = ed.display.wrap_segments(buf, brow);
        let seg_start = segs.get(widx).map(|(s, _)| *s).unwrap_or(0);
        let segment = ed.display.display_segment(buf, brow, widx);
        let m = cache.metrics_seg(buf.version(), brow, widx, &segment, FONT_PX);
        let cx = text_x + LineMetricsCache::x_for_col(m, cdp.column.saturating_sub(seg_start));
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

    paint_matching_brackets(
        scope, session, buf, ed, text_x, first, last_d, cache, chrome,
    );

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

fn scope_color(chrome: &crate::chrome::EditorChrome, scope: rext_core::Scope) -> Color {
    match scope {
        rext_core::Scope::Keyword => chrome.syn_keyword,
        rext_core::Scope::String => chrome.syn_string,
        rext_core::Scope::Comment => chrome.syn_comment,
        rext_core::Scope::Number => chrome.syn_number,
        rext_core::Scope::Type => chrome.syn_type,
        rext_core::Scope::Function => chrome.syn_function,
        rext_core::Scope::Variable => chrome.syn_variable,
        rext_core::Scope::Operator => chrome.syn_operator,
        rext_core::Scope::Property => chrome.syn_property,
        rext_core::Scope::Punctuation => chrome.text,
    }
}

fn paint_spans_seg(
    scope: &mut DrawScope,
    session: &SessionRef,
    buf: &rext_core::Buffer,
    row: usize,
    wrap_idx: usize,
    segment: &str,
    seg_start: usize,
    text_x: f32,
    baseline_y: f32,
    chrome: &crate::chrome::EditorChrome,
    cache: &mut LineMetricsCache,
) {
    let Some(id) = session.ws.borrow().active_id() else {
        return;
    };
    let lang = session
        .ws
        .borrow()
        .active()
        .and_then(|h| h.buffer.path())
        .and_then(|p| session.syntax.language_for_path(p));
    let full_text: String = (0..buf.len_lines())
        .map(|r| buf.line(r))
        .collect::<Vec<_>>()
        .join("\n");
    let spans = session.highlight_spans(id, buf.version(), lang, &full_text);
    let byte_to_char: Vec<usize> = {
        let mut map = vec![0usize; full_text.len() + 1];
        for (ci, (bi, _)) in full_text.char_indices().enumerate() {
            map[bi] = ci;
        }
        map[full_text.len()] = full_text.chars().count();
        let mut last = 0;
        for v in map.iter_mut() {
            if *v == 0 {
                *v = last;
            } else {
                last = *v;
            }
        }
        map
    };
    let seg_end = seg_start + segment.chars().count();
    let m = cache.metrics_seg(buf.version(), row, wrap_idx, segment, FONT_PX);

    // Collect (char_range, color) pieces intersecting this segment, in
    // segment-relative display cols.
    let mut pieces: Vec<(std::ops::Range<usize>, Color)> = Vec::new();
    for (byte_range, hl_scope) in &spans {
        let n = byte_to_char.len() - 1;
        let s_byte = byte_to_char[byte_range.start.min(n)];
        let e_byte = byte_to_char[byte_range.end.min(n)];
        let ls = buf.offset_of(rext_core::Point { row, column: 0 });
        let le = ls + buf.line_len(row);
        let s = s_byte.max(ls);
        let e = e_byte.min(le);
        if s >= e {
            continue;
        }
        let cs = buf.point_of(s).column;
        let ce = buf.point_of(e).column;
        let d0 = ed_display_col(buf, row, cs).clamp(seg_start, seg_end);
        let d1 = ed_display_col(buf, row, ce).clamp(seg_start, seg_end);
        if d0 < d1 {
            pieces.push((
                d0 - seg_start..d1 - seg_start,
                scope_color(chrome, *hl_scope),
            ));
        }
    }
    pieces.sort_by_key(|(r, _)| r.start);

    // Rainbow brackets: per-pair depth colors override syntax pieces on the
    // bracket characters themselves.
    let pairs = session.bracket_pairs(id, buf.version(), lang, &full_text);
    let mut rainbow: Vec<(std::ops::Range<usize>, Color)> = Vec::new();
    for (open, close, depth) in &pairs {
        let color = match depth % 3 {
            0 => chrome.bracket_1,
            1 => chrome.bracket_2,
            _ => chrome.bracket_3,
        };
        for br in [open, close] {
            let n = byte_to_char.len() - 1;
            let s_byte = byte_to_char[br.start.min(n)];
            let e_byte = byte_to_char[br.end.min(n)];
            let ls = buf.offset_of(rext_core::Point { row, column: 0 });
            let le = ls + buf.line_len(row);
            let s = s_byte.max(ls);
            let e = e_byte.min(le);
            if s >= e {
                continue;
            }
            let cs = buf.point_of(s).column;
            let ce = buf.point_of(e).column;
            let d0 = ed_display_col(buf, row, cs).clamp(seg_start, seg_end);
            let d1 = ed_display_col(buf, row, ce).clamp(seg_start, seg_end);
            if d0 < d1 {
                rainbow.push((d0 - seg_start..d1 - seg_start, color));
            }
        }
    }

    if pieces.is_empty() && rainbow.is_empty() {
        scope.draw_text_with_family(
            segment,
            Vec2 {
                x: text_x,
                y: baseline_y,
            },
            chrome.text,
            Px(FONT_PX),
            CODE_FAMILY,
        );
        return;
    }

    let n_chars = segment.chars().count();
    let draw_piece = |scope: &mut DrawScope, cs: usize, ce: usize, color: Color| {
        if cs >= ce || cs >= n_chars {
            return;
        }
        let ce = ce.min(n_chars);
        let text: String = segment.chars().skip(cs).take(ce - cs).collect();
        if text.is_empty() {
            return;
        }
        let x0 = text_x + LineMetricsCache::x_for_col(m, cs);
        scope.draw_text_with_family(
            text,
            Vec2 {
                x: x0,
                y: baseline_y,
            },
            color,
            Px(FONT_PX),
            CODE_FAMILY,
        );
    };
    let mut cursor = 0usize;
    // Merge: syntax pieces provide the base, rainbow brackets override on
    // their (single-char) ranges.
    let mut merged: Vec<(std::ops::Range<usize>, Color)> = Vec::new();
    for (r, color) in pieces {
        if r.start > cursor {
            merged.push((cursor..r.start, chrome.text));
        }
        merged.push((r.clone(), color));
        cursor = cursor.max(r.end);
    }
    if cursor < n_chars {
        merged.push((cursor..n_chars, chrome.text));
    }
    for (rr, rcolor) in &rainbow {
        let mut next: Vec<(std::ops::Range<usize>, Color)> = Vec::new();
        for (r, color) in merged {
            if r.end <= rr.start || r.start >= rr.end {
                next.push((r, color));
                continue;
            }
            if r.start < rr.start {
                next.push((r.start..rr.start, color));
            }
            next.push((r.start.max(rr.start)..r.end.min(rr.end), *rcolor));
            if r.end > rr.end {
                next.push((rr.end..r.end, color));
            }
        }
        merged = next;
    }
    for (r, color) in merged {
        draw_piece(scope, r.start, r.end, color);
    }
}

fn ed_display_col(buf: &rext_core::Buffer, row: usize, col: usize) -> usize {
    // Buffer col → display col (tab expansion). Mirrors DisplayMap.
    let line = buf.line(row);
    let mut dcol = 0usize;
    for (i, ch) in line.chars().enumerate() {
        if i >= col {
            break;
        }
        if ch == '\t' {
            dcol += 4 - (dcol % 4);
        } else {
            dcol += 1;
        }
    }
    dcol
}

fn paint_matching_brackets(
    scope: &mut DrawScope,
    session: &SessionRef,
    buf: &rext_core::Buffer,
    ed: &rext_core::BufferHandle,
    text_x: f32,
    first_d: usize,
    last_d: usize,
    cache: &mut LineMetricsCache,
    chrome: &crate::chrome::EditorChrome,
) {
    let primary = ed.selections.primary();
    if !primary.is_empty() {
        return;
    }
    let head = primary.head();
    let lang = session
        .ws
        .borrow()
        .active()
        .and_then(|h| h.buffer.path())
        .and_then(|p| session.syntax.language_for_path(p));
    let Some(lang) = lang else {
        return;
    };
    let full_text: String = (0..buf.len_lines())
        .map(|r| buf.line(r))
        .collect::<Vec<_>>()
        .join("\n");
    let offset = buf.offset_of(head);
    let Some((open, close)) = session.syntax.enclosing_brackets(lang, &full_text, offset) else {
        return;
    };
    // Adjacency gate: only highlight when the caret touches or sits
    // immediately beside one of the pair's brackets. Without this, any caret
    // deep inside a block would wash its far-away braces.
    let adjacent = open.contains(&offset)
        || close.contains(&offset)
        || open.end == offset
        || close.end == offset
        || (offset > 0 && (open.contains(&(offset - 1)) || close.contains(&(offset - 1))));
    if !adjacent {
        return;
    }
    let byte_to_char = |b: usize| full_text[..b.min(full_text.len())].chars().count();
    for byte_range in [open, close] {
        let s = byte_to_char(byte_range.start);
        let e = byte_to_char(byte_range.end);
        if s >= e {
            continue;
        }
        let sp = buf.point_of(s);
        let ep = buf.point_of(e);
        let dsp = ed.display.point_to_display(buf, sp);
        let dep = ed.display.point_to_display(buf, ep);
        if dsp.row < first_d || dsp.row >= last_d {
            continue;
        }
        let (brow, widx) = ed.display.buffer_row_of(buf, dsp.row);
        let segs = ed.display.wrap_segments(buf, brow);
        let seg_start = segs.get(widx).map(|(x, _)| *x).unwrap_or(0);
        let segment = ed.display.display_segment(buf, brow, widx);
        let m = cache.metrics_seg(buf.version(), brow, widx, &segment, FONT_PX);
        let d0 = dsp.column;
        let x0 = text_x + LineMetricsCache::x_for_col(m, d0.saturating_sub(seg_start));
        let y = (dsp.row - first_d) as f32 * LINE_H;
        // Width spans to the pair end when both ends share this segment;
        // otherwise extend to the segment end.
        let w = if dep.row == dsp.row {
            (LineMetricsCache::x_for_col(m, dep.column.saturating_sub(seg_start)) - x0).max(6.0)
        } else {
            (LineMetricsCache::x_for_col(m, segment.chars().count()) - x0).max(6.0)
        };
        scope.draw_rect(
            Rect {
                x: x0 - 1.0,
                y: y + 1.0,
                w: w + 2.0,
                h: LINE_H - 2.0,
            },
            chrome.bracket_match,
            Px(2.0),
        );
    }
}
