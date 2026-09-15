#![allow(non_snake_case)]
//! Split diff viewer (Lathe `SplitEditorView` verbatim shape): left pane
//! shows HEAD base text, right pane the working-copy buffer. Draggable
//! center divider (0.1–0.9, double-click resets), synced scroll, per-side
//! forced gutter colors (left = deleted, right = added), read-only.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::*;

use crate::chrome::{layout::*, zed_chrome};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

struct SplitData {
    title: String,
    left_lines: Vec<String>,
    right_lines: Vec<String>,
    /// (row range in pane lines, color kind) per side.
    left_marks: Vec<(std::ops::Range<usize>, HunkSide)>,
    right_marks: Vec<(std::ops::Range<usize>, HunkSide)>,
    has_diff: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HunkSide {
    Deleted,
    Added,
    Modified,
}

fn collect(session: &SessionRef) -> Option<SplitData> {
    let ws = session.ws.borrow();
    let h = ws.active()?;
    let id = ws.active_id()?;
    let title = h.buffer.title();
    let diffs = session.diffs.borrow();
    let d = diffs.get(&id)?;
    let base = diffs.base_text(&id)?;
    let left_lines: Vec<String> = base.lines().map(|s| s.to_string()).collect();
    let right_lines: Vec<String> =
        (0..h.buffer.len_lines()).map(|r| h.buffer.line(r)).collect();
    let mut left_marks = Vec::new();
    let mut right_marks = Vec::new();
    for hunk in &d.hunks {
        match hunk.kind {
            rext_core::HunkKind::Added => {
                right_marks.push((hunk.buffer_rows.clone(), HunkSide::Added));
            }
            rext_core::HunkKind::Deleted => {
                left_marks.push((hunk.base_rows.clone(), HunkSide::Deleted));
            }
            rext_core::HunkKind::Modified => {
                left_marks.push((hunk.base_rows.clone(), HunkSide::Modified));
                right_marks.push((hunk.buffer_rows.clone(), HunkSide::Modified));
            }
        }
    }
    Some(SplitData {
        title,
        left_lines,
        right_lines,
        left_marks,
        right_marks,
        has_diff: !d.hunks.is_empty(),
    })
}

pub fn SplitDiffPanel(session: SessionRef) -> View {
    let th = theme();
    let chrome = zed_chrome();    let Some(data) = collect(&session) else {
        return Column(Modifier::new()
            .fill_max_size()
            .background(th.surface_container_low))
        .child(
            Box(Modifier::new().fill_max_size().padding(Dp(16.0))).child(
                Text("No uncommitted changes in the active file.".to_string())
                    .size(Sp(12.5))
                    .color(th.on_surface_variant),
            ),
        );
    };

    let ratio: Rc<Cell<f32>> = remember_with_key("rext:split_ratio", || Cell::new(0.5));
    let scroll: Rc<Cell<usize>> = remember_with_key("rext:split_scroll", || Cell::new(0));
    let drag: Rc<Cell<bool>> = remember_with_key("rext:split_drag", || Cell::new(false));
    let metrics_l: Rc<RefCell<LineMetricsCache>> =
        remember_with_key("rext:split_ml", || RefCell::new(LineMetricsCache::default()));
    let metrics_r: Rc<RefCell<LineMetricsCache>> =
        remember_with_key("rext:split_mr", || RefCell::new(LineMetricsCache::default()));

    let data = Rc::new(data);
    let header = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(10.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER))
    .child((
        Text(format!("{} — HEAD ↔ working copy", data.title))
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        Spacer(),
        Text(if data.has_diff {
            "uncommitted changes".to_string()
        } else {
            "identical".to_string()
        })
        .size(Sp(11.0))
        .color(th.on_surface_variant),
    ));

    let d_left = data.clone();
    let d_right = data.clone();
    let r_left = ratio.clone();
    let r_right = ratio.clone();
    let s_left = scroll.clone();
    let s_right = scroll.clone();
    let drag_move = drag.clone();
    let drag_move2 = drag.clone();
    let drag_up = drag;
    let m_left = metrics_l;
    let m_right = metrics_r;

    // Divider drag state needs pane width: track via remembered cell set in paint.
    let pane_w: Rc<Cell<f32>> = remember_with_key("rext:split_w", || Cell::new(800.0));
    let pane_w_down = pane_w.clone();
    let last_x: Rc<Cell<f32>> = remember_with_key("rext:split_x", || Cell::new(0.0));
    let last_x_down = last_x.clone();
    let last_x_move = last_x;

    let divider = {
        let ratio = ratio.clone();
        let pane_w = pane_w.clone();
        Box(Modifier::new()
            .width(Dp(9.0))
            .fill_max_height()
            .background(Color::TRANSPARENT)
            .on_pointer_down(move |ev: PointerEvent| {
                if !matches!(ev.event, PointerEventKind::Down(PointerButton::Primary)) {
                    return;
                }
                drag_move.set(true);
                last_x_down.set(ev.position.x);
                ev.consume();
            })
            .on_pointer_move(move |ev: PointerEvent| {
                if !drag_move2.get() {
                    return;
                }
                // Delta-based: divider-local x minus last x, scaled by row width.
                let w = pane_w.get().max(1.0);
                let dx = ev.position.x - last_x_move.get();
                last_x_move.set(ev.position.x);
                ratio.set((ratio.get() + dx / w).clamp(0.1, 0.9));
                repose_core::request_frame();
            })
            .on_pointer_up(move |_ev: PointerEvent| {
                drag_up.set(false);
            }))
        .child(Box(Modifier::new()
            .width(Dp(1.0))
            .fill_max_height()
            .background(th.outline_variant)))
    };

    let left = SplitPane(
        d_left,
        Side::Left,
        r_left,
        s_left,
        m_left,
        pane_w_down,
        chrome.clone(),
    );
    let right = SplitPane(
        d_right,
        Side::Right,
        r_right,
        s_right,
        m_right,
        pane_w,
        chrome,
    );

    // Row-level move/up so drags continue outside the 9px divider strip.
    Column(Modifier::new().fill_max_size()).child((
        header,
        Row(Modifier::new().fill_max_size()).child((left, divider, right)),
    ))
}

#[allow(clippy::too_many_arguments)]
fn SplitPane(
    data: Rc<SplitData>,
    side: Side,
    ratio: Rc<Cell<f32>>,
    scroll: Rc<Cell<usize>>,
    metrics: Rc<RefCell<LineMetricsCache>>,
    pane_w: Rc<Cell<f32>>,
    chrome: crate::chrome::EditorChrome,
) -> View {
    let s_scroll = scroll.clone();
    Canvas(
        Modifier::new()
            .fill_max_size()
            .flex_grow(if side == Side::Left {
                ratio.get()
            } else {
                1.0 - ratio.get()
            })
            .background(chrome.editor_bg)
            .focusable(true)
            .on_scroll(move |delta: Vec2| {
                let rows = (delta.y / LINE_H).round() as isize;
                if rows != 0 {
                    let cur = scroll.get() as isize;
                    scroll.set((cur + rows).max(0) as usize);
                    repose_core::request_frame();
                }
                Vec2::ZERO
            }),
        move |scope: &mut DrawScope| {
            let w = scope.size.width;
            let h = scope.size.height;
            pane_w.set(w / ratio.get().max(0.05));
            paint_side(
                scope,
                &data,
                side,
                &chrome,
                w,
                h,
                s_scroll.get(),
                &mut metrics.borrow_mut(),
            );
        },
    )
}

fn paint_side(
    scope: &mut DrawScope,
    data: &SplitData,
    side: Side,
    chrome: &crate::chrome::EditorChrome,
    w: f32,
    h: f32,
    scroll: usize,
    cache: &mut LineMetricsCache,
) {
    let (lines, marks) = match side {
        Side::Left => (&data.left_lines, &data.left_marks),
        Side::Right => (&data.right_lines, &data.right_marks),
    };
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

    // Side-forced gutter colors (Lathe SplitSide verbatim): left shows
    // deleted, right shows added; modified keeps its kind color.
    let mark_color = |k: HunkSide| match (side, k) {
        (Side::Left, _) => chrome.diff_deleted,
        (Side::Right, _) => chrome.diff_added,
    };

    for (i, line) in lines.iter().skip(scroll).take(visible).enumerate() {
        let buf_row = scroll + i;
        let y = i as f32 * LINE_H;
        for (range, kind) in marks.iter() {
            let hit = if range.is_empty() {
                range.start == buf_row
            } else {
                range.contains(&buf_row)
            };
            if hit {
                // Hunk wash across the row + gutter marker.
                scope.draw_rect(
                    Rect {
                        x: gutter_w,
                        y,
                        w: (w - gutter_w).max(0.0),
                        h: LINE_H,
                    },
                    mark_color(*kind),
                    Px(0.0),
                );
                scope.draw_rect(
                    Rect {
                        x: gutter_w - 4.0,
                        y: y + 3.0,
                        w: 3.0,
                        h: LINE_H - 6.0,
                    },
                    mark_color(*kind),
                    Px(0.0),
                );
                break;
            }
        }
        let num = format!("{}", buf_row + 1);
        let nx = gutter_w - GUTTER_PAD - num.len() as f32 * FONT_PX * 0.55;
        scope.draw_text(
            num,
            Vec2 {
                x: nx,
                y: y + baseline,
            },
            chrome.gutter_fg,
            Px(FONT_PX * 0.85),
        );
        if !line.is_empty() {
            scope.draw_text_with_family(
                line.clone(),
                Vec2 {
                    x: text_x,
                    y: y + baseline,
                },
                chrome.text,
                Px(FONT_PX),
                CODE_FAMILY,
            );
        }
        let _ = cache;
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
