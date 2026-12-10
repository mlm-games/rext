#![allow(non_snake_case)]
//! Project search as an editor tab (Zed `ProjectSearchView` verbatim):
//! query row with expand-all + field + case/word/regex + filter/replace
//! toggles + prev/next + `n/m` count; replace row (toggle, field +
//! replace-next + replace-all); include/exclude filter row (toggle);
//! results grouped per file with collapsible headers, match highlights
//! (active vs inactive bg), click/Enter navigation to exact match cols.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_ui::textfield::{BasicTextField, TextFieldConfig, TextFieldState};
use repose_ui::*;

use crate::chrome::{layout::*, zed_chrome};
use crate::metrics_cache::{CODE_FAMILY, LineMetricsCache};
use crate::session::SessionRef;
use crate::symbols::{self, CompactIconActionWithKey};

repose_material::material_symbols! {
    chevron_left: '\u{E5CB}',
    chevron_right: '\u{E5CC}',
    replace_next: '\u{E938}',
    replace_all: '\u{E8D9}',
}

pub fn SearchTabPanel(session: SessionRef, query: String) -> View {
    let th = theme();
    let chrome = zed_chrome();
    if !query.is_empty() && session.search_query.get().clone() != query {
        session.search_query.set(query.clone());
    }
    let tab_key = format!("search:{query}");

    // Per-tab state (Zed per-item state): active match, collapsed files,
    // scroll, metrics.
    let active: Rc<Cell<Option<usize>>> =
        remember_with_key(format!("rext:search_active:{tab_key}"), || Cell::new(None));
    let collapsed: Rc<RefCell<HashSet<PathBuf>>> =
        remember_with_key(format!("rext:search_collapsed:{tab_key}"), || {
            RefCell::new(HashSet::new())
        });
    let scroll: Rc<Cell<usize>> =
        remember_with_key(format!("rext:search_scroll:{tab_key}"), || Cell::new(0));
    let metrics: Rc<RefCell<LineMetricsCache>> = remember_with_key("rext:search_metrics", || {
        RefCell::new(LineMetricsCache::default())
    });

    let hits = session.run_search();
    let total: usize = hits.iter().map(|h| h.ranges.len()).sum();
    let rows = flatten(&hits, &collapsed.borrow());
    // Clamp the active match into range (Zed selects the first on new results).
    let active_idx = match active.get() {
        Some(i) if i < total => Some(i),
        _ => {
            let first = if total > 0 { Some(0) } else { None };
            active.set(first);
            first
        }
    };

    // Query field mirrors session.search_query (live search on type).
    let qtf = remember_with_key(format!("rext:search_tab_q:{tab_key}"), || {
        RefCell::new(TextFieldState::new())
    });
    let qtext = session.search_query.get().clone();
    if qtf.borrow().text != qtext {
        qtf.borrow_mut().text = qtext;
    }
    // Invalid regex → red chips (Zed color_override Error on the query).
    let query_error = *session.search_regex.get()
        && !session.search_query.get().is_empty()
        && regex_error(&session);

    // Zed search line: expand-all + query + options + filter/replace
    // toggles + prev/next + count.
    let s_q = session.clone();
    let s_expand = session.clone();
    let c_expand = collapsed.clone();
    let h_expand = hits.clone();
    let any_open = hits.iter().any(|h| !collapsed.borrow().contains(&h.path));
    let s_key_collapse = session.clone();
    let c_key_collapse = collapsed.clone();
    let h_key_collapse = hits.clone();
    let query_row = Row(Modifier::new()
        .fill_max_width()
        .padding(Dp(8.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER)
        // Zed ProjectSearchBar intercepts ctrl-shift-enter before the query
        // editor swallows it (Zed BufferSearchBar::toggle_fold_all relay):
        // focused query field must bubble the toggle-all chord up.
        .on_preview_key_event({
            let s = s_key_collapse.clone();
            let h = h_key_collapse.clone();
            let c = c_key_collapse.clone();
            move |ev: KeyEvent| {
                use repose_core::input::{Key, KeyEventType};
                if ev.event_type != KeyEventType::Down {
                    return false;
                }
                let m = ev.modifiers;
                if (m.ctrl || m.command) && m.shift && matches!(ev.key, Key::Enter) {
                    toggle_all_files(&s, &h, &c);
                    return true;
                }
                false
            }
        }))
    .child(CompactIconActionWithKey(
        format!("rext:search_expand:{tab_key}"),
        if any_open {
            symbols::Symbols::unfold_less
        } else {
            symbols::Symbols::unfold_more
        },
        if any_open {
            "Collapse All Search Results"
        } else {
            "Expand All Search Results"
        },
        move || {
            toggle_all_files(&s_expand, &h_expand, &c_expand);
        },
    ))
    .child(
        Row(Modifier::new()
            .flex_grow(1.0)
            .gap(Dp(4.0))
            .align_items(AlignItems::CENTER))
        .child(
            Box(Modifier::new().flex_grow(1.0).height(Dp(30.0))).child(BasicTextField(
                qtf,
                Modifier::new().fill_max_width().height(Dp(30.0)),
                "Search all files…",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |t: String| {
                        s_q.search_query.set(t);
                        s_q.bump();
                    })),
                    on_submit: Some({
                        let s = session.clone();
                        Rc::new(move |_: String| {
                            s.push_search_history(&s.search_query.get().clone());
                            s.bump();
                        })
                    }),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            )),
        )
        .child(search_chip(
            session.clone(),
            "Aa",
            *session.search_case.get(),
            query_error,
        ))
        .child(search_chip(
            session.clone(),
            "W",
            *session.search_word.get(),
            query_error,
        ))
        .child(search_chip(
            session.clone(),
            ".*",
            *session.search_regex.get(),
            query_error,
        )),
    )
    .child(filter_toggle(session.clone()))
    .child(replace_toggle(session.clone()))
    .child(nav_buttons(
        session.clone(),
        collapsed.clone(),
        scroll.clone(),
        active.clone(),
        active_idx,
        total,
    ));

    // Zed replace line (toggle): field + replace-next + replace-all.
    let replace_row: View = if *session.search_replace_open.get() {
        let rtf = remember_with_key(format!("rext:search_tab_rep:{tab_key}"), || {
            RefCell::new(TextFieldState::new())
        });
        let rep = session.search_replace.get().clone();
        if rtf.borrow().text != rep {
            rtf.borrow_mut().text = rep;
        }
        let s_rep = session.clone();
        let s_next = session.clone();
        let a_next = active.clone();
        let s_all = session.clone();
        Row(Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .gap(Dp(8.0))
            .align_items(AlignItems::CENTER))
        .child(Box(Modifier::new().width(Dp(28.0))))
        .child(
            Box(Modifier::new().flex_grow(1.0).height(Dp(30.0))).child(BasicTextField(
                rtf,
                Modifier::new().fill_max_width().height(Dp(30.0)),
                "Replace in project…",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |t: String| {
                        s_rep.search_replace.set(t);
                    })),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            )),
        )
        .child(CompactIconActionWithKey(
            format!("rext:search_rep_next:{tab_key}"),
            Symbols::replace_next,
            "Replace Next Match",
            move || {
                replace_at(&s_next, a_next.get());
            },
        ))
        .child(CompactIconActionWithKey(
            format!("rext:search_rep_all:{tab_key}"),
            Symbols::replace_all,
            "Replace All Matches",
            move || {
                let (files, count) = s_all.search_replace_all();
                s_all.ws.borrow_mut().status = format!("replaced {count} in {files} files");
                s_all.bump();
            },
        ))
    } else {
        Box(Modifier::new())
    };

    // Zed filter line (toggle): include + exclude.
    let filter_row: View = if *session.search_filters_open.get() {
        let itf = remember_with_key(format!("rext:search_tab_inc:{tab_key}"), || {
            RefCell::new(TextFieldState::new())
        });
        let inc = session.search_include.get().clone();
        if itf.borrow().text != inc {
            itf.borrow_mut().text = inc;
        }
        let etf = remember_with_key(format!("rext:search_tab_exc:{tab_key}"), || {
            RefCell::new(TextFieldState::new())
        });
        let exc = session.search_exclude.get().clone();
        if etf.borrow().text != exc {
            etf.borrow_mut().text = exc;
        }
        let s_inc = session.clone();
        let s_exc = session.clone();
        Row(Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .gap(Dp(8.0))
            .align_items(AlignItems::CENTER))
        .child(Box(Modifier::new().width(Dp(28.0))))
        .child(
            Box(Modifier::new().flex_grow(1.0).height(Dp(30.0))).child(BasicTextField(
                itf,
                Modifier::new().fill_max_width().height(Dp(30.0)),
                "Include: e.g. src/**/*.rs",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |t: String| {
                        s_inc.search_include.set(t);
                        s_inc.bump();
                    })),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            )),
        )
        .child(
            Box(Modifier::new().flex_grow(1.0).height(Dp(30.0))).child(BasicTextField(
                etf,
                Modifier::new().fill_max_width().height(Dp(30.0)),
                "Exclude: e.g. vendor/*, *.lock",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |t: String| {
                        s_exc.search_exclude.set(t);
                        s_exc.bump();
                    })),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            )),
        )
    } else {
        Box(Modifier::new())
    };

    // Results canvas: grouped hits, collapsible, match highlights.
    let s_down = session.clone();
    let c_down = collapsed.clone();
    let a_down = active.clone();
    let h_down = hits.clone();
    let s_down_scroll = scroll.clone();
    let s_key = session.clone();
    let h_key = hits.clone();
    let c_key = collapsed.clone();
    let a_key = active.clone();
    let s_key_scroll = scroll.clone();
    let s_wheel = session.clone();
    let h_wheel = hits.clone();
    let c_wheel = collapsed.clone();
    let s_wheel_scroll = scroll.clone();
    let body = Canvas(
        Modifier::new()
            .fill_max_size()
            .background(chrome.editor_bg)
            .overflow(repose_core::Overflow::Clip)
            .focusable(true)
            .on_scroll(move |delta: Vec2| {
                let n = (delta.y / LINE_H).round() as isize;
                if n != 0 {
                    let len = flatten(&h_wheel, &c_wheel.borrow()).len().saturating_sub(1);
                    let cur = s_wheel_scroll.get() as isize;
                    s_wheel_scroll.set((cur + n).clamp(0, len as isize) as usize);
                    repose_core::request_frame();
                }
                let _ = &s_wheel;
                Vec2::ZERO
            })
            .on_pointer_down(move |ev: PointerEvent| {
                if !matches!(ev.event, PointerEventKind::Down(PointerButton::Primary)) {
                    return;
                }
                let rows = flatten(&h_down, &c_down.borrow());
                let row = (ev.position.y / LINE_H) as usize + s_down_scroll.get();
                match rows.get(row).cloned() {
                    Some(SRow::File { path, .. }) => {
                        // Header click folds/unfolds the file (Zed ToggleFold
                        // on the buffer header); alt+click opens the file.
                        if ev.modifiers.alt {
                            let abs = s_down.ws.borrow().root.join(&path);
                            s_down.open_file(&abs);
                        } else {
                            toggle_one_file(&s_down, &c_down, &path);
                        }
                        ev.consume();
                    }
                    Some(SRow::Hit { global, .. }) => {
                        // Click jumps to the exact match and makes it active
                        // (Zed excerpt click + selection sync).
                        a_down.set(Some(global));
                        open_match(&s_down, &h_down, global);
                        ev.consume();
                    }
                    None => {}
                }
            })
            .on_key_event(move |ev: KeyEvent| {
                use repose_core::input::{Key, KeyEventType};
                if ev.event_type != KeyEventType::Down {
                    return false;
                }
                // Zed ProjectSearchBar ctrl-shift-enter (ToggleAllSearchResults)
                // works with results focused too.
                if (ev.modifiers.ctrl || ev.modifiers.command)
                    && ev.modifiers.shift
                    && matches!(ev.key, Key::Enter)
                {
                    let hits = s_key.run_search();
                    toggle_all_files(&s_key, &hits, &c_key);
                    return true;
                }
                match ev.key {
                    Key::ArrowDown => {
                        step_active(&s_key, &h_key, &c_key, &a_key, &s_key_scroll, 1);
                        true
                    }
                    Key::ArrowUp => {
                        step_active(&s_key, &h_key, &c_key, &a_key, &s_key_scroll, -1);
                        true
                    }
                    Key::Enter => {
                        if let Some(i) = a_key.get() {
                            open_match(&s_key, &h_key, i);
                        }
                        true
                    }
                    _ => false,
                }
            }),
        {
            let s_paint = session.clone();
            let s_paint_scroll = scroll.clone();
            let m_paint = metrics.clone();
            move |scope: &mut DrawScope| {
                paint_results(
                    scope,
                    &s_paint,
                    &rows,
                    &chrome,
                    s_paint_scroll.get(),
                    active.get(),
                    &mut m_paint.borrow_mut(),
                );
            }
        },
    );

    Column(
        Modifier::new()
            .fill_max_size()
            .background(th.surface_container_low),
    )
    .child((query_row, replace_row, filter_row, body))
}

fn regex_error(session: &SessionRef) -> bool {
    use rext_core::{SearchOptions, SearchQuery};
    SearchQuery::regex(
        &session.search_query.get(),
        SearchOptions {
            case_sensitive: *session.search_case.get(),
            whole_word: *session.search_word.get(),
            regex: true,
            ..Default::default()
        },
    )
    .is_err()
}

fn search_chip(session: SessionRef, label: &'static str, on: bool, error: bool) -> View {
    let th = theme();
    let s = session.clone();
    let kind = label.to_string();
    Box(Modifier::new()
        .padding(Dp(6.0))
        .clip_rounded(Dp(4.0))
        .background(if on {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .border(
            Dp(1.0),
            if error { th.error } else { th.outline_variant },
            Dp(4.0),
        )
        .on_click(move || {
            match kind.as_str() {
                "Aa" => s.search_case.update(|v| *v = !*v),
                ".*" => s.search_regex.update(|v| *v = !*v),
                _ => s.search_word.update(|v| *v = !*v),
            }
            s.bump();
        }))
    .child(Text(label.to_string()).size(Sp(11.0)).color(if error {
        th.error
    } else if on {
        th.on_surface
    } else {
        th.on_surface_variant
    }))
}

/// Zed filter toggle (selected state when the row is open).
fn filter_toggle(session: SessionRef) -> View {
    let s = session.clone();
    let open = *session.search_filters_open.get();
    let th = theme();
    Box(Modifier::new()
        .size(Dp(24.0), Dp(24.0))
        .clip_rounded(Dp(6.0))
        .background(if open {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .align_items(AlignItems::CENTER)
        .justify_content(JustifyContent::CENTER)
        .on_click(move || {
            s.search_filters_open.update(|v| *v = !*v);
            s.bump();
        }))
    .child(
        crate::symbols::AppIcon(symbols::Symbols::filter_list, 16.0).color(if open {
            th.on_surface
        } else {
            th.on_surface_variant
        }),
    )
}

/// Zed replace toggle (selected state when the row is open).
fn replace_toggle(session: SessionRef) -> View {
    let s = session.clone();
    let open = *session.search_replace_open.get();
    let th = theme();
    Box(Modifier::new()
        .size(Dp(24.0), Dp(24.0))
        .clip_rounded(Dp(6.0))
        .background(if open {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .align_items(AlignItems::CENTER)
        .justify_content(JustifyContent::CENTER)
        .on_click(move || {
            s.search_replace_open.update(|v| *v = !*v);
            s.bump();
        }))
    .child(
        crate::symbols::AppIcon(symbols::Symbols::difference, 16.0).color(if open {
            th.on_surface
        } else {
            th.on_surface_variant
        }),
    )
}

/// Zed matches column: prev/next + `n/m` count.
fn nav_buttons(
    session: SessionRef,
    collapsed: Rc<RefCell<HashSet<PathBuf>>>,
    scroll: Rc<Cell<usize>>,
    active: Rc<Cell<Option<usize>>>,
    active_idx: Option<usize>,
    total: usize,
) -> View {
    let th = theme();
    let count = match active_idx {
        Some(i) => format!("{}/{}", i + 1, total),
        None => "0/0".to_string(),
    };
    let s_prev = session.clone();
    let c_prev = collapsed.clone();
    let sc_prev = scroll.clone();
    let a_prev = active.clone();
    let s_next = session.clone();
    let c_next = collapsed.clone();
    let sc_next = scroll.clone();
    let a_next = active.clone();
    Row(Modifier::new().gap(Dp(4.0)).align_items(AlignItems::CENTER)).child((
        CompactIconActionWithKey(
            "rext:search_prev",
            Symbols::chevron_left,
            "Select Previous Match",
            move || {
                let hits = s_prev.run_search();
                let c = c_prev.borrow().clone();
                step_from(&s_prev, &hits, &c, &a_prev, &sc_prev, -1);
            },
        ),
        CompactIconActionWithKey(
            "rext:search_next",
            Symbols::chevron_right,
            "Select Next Match",
            move || {
                let hits = s_next.run_search();
                let c = c_next.borrow().clone();
                step_from(&s_next, &hits, &c, &a_next, &sc_next, 1);
            },
        ),
        Text(count).size(Sp(11.0)).color(th.on_surface_variant),
    ))
}

/// Zed ProjectSearchView::update_results_visibility: any open result file
/// → collapse all; all collapsed → expand all. Shared by the expand-all
/// button, the ctrl-shift-enter chord, the palette command, and per-file
/// header toggling.
pub fn toggle_all_files(
    session: &SessionRef,
    hits: &[rext_core::SearchHit],
    collapsed: &Rc<RefCell<HashSet<PathBuf>>>,
) {
    let mut c = collapsed.borrow_mut();
    if hits.iter().any(|h| !c.contains(&h.path)) {
        c.extend(hits.iter().map(|h| h.path.clone()));
    } else {
        c.clear();
    }
    drop(c);
    session.bump();
}

/// Toggle one result file (Zed per-excerpt ToggleFold on the header).
fn toggle_one_file(
    session: &SessionRef,
    collapsed: &Rc<RefCell<HashSet<PathBuf>>>,
    path: &PathBuf,
) {
    {
        let mut c = collapsed.borrow_mut();
        if c.contains(path) {
            c.remove(path);
        } else {
            c.insert(path.clone());
        }
    }
    session.bump();
}

/// Flat paint row: file header or one match range (with its global index
/// so the active highlight survives collapsing/filtering).
#[derive(Clone)]
enum SRow {
    File {
        path: PathBuf,
        matches: usize,
    },
    Hit {
        hit: rext_core::SearchHit,
        range_idx: usize,
        global: usize,
    },
}

/// Headers always emit; collapsed files hide their hits (Zed folds).
fn flatten(hits: &[rext_core::SearchHit], collapsed: &HashSet<PathBuf>) -> Vec<SRow> {
    let mut out = Vec::new();
    let mut global = 0usize;
    for h in hits {
        out.push(SRow::File {
            path: h.path.clone(),
            matches: h.ranges.len(),
        });
        if collapsed.contains(&h.path) {
            global += h.ranges.len();
            continue;
        }
        for i in 0..h.ranges.len() {
            out.push(SRow::Hit {
                hit: h.clone(),
                range_idx: i,
                global,
            });
            global += 1;
        }
    }
    out
}

fn byte_col(line: &str, byte: usize) -> usize {
    line.as_bytes()[..byte.min(line.len())]
        .iter()
        .filter(|&&c| (c & 0xC0) != 0x80)
        .count()
}

fn open_match(session: &SessionRef, hits: &[rext_core::SearchHit], idx: usize) {
    let mut n = 0usize;
    for h in hits {
        for r in &h.ranges {
            if n == idx {
                let col = byte_col(&h.preview, r.start);
                let abs = session.ws.borrow().root.join(&h.path);
                if session.ws.borrow_mut().open_path(&abs).is_ok() {
                    session.jump_to_active(rext_core::Point {
                        row: h.row,
                        column: col,
                    });
                }
                return;
            }
            n += 1;
        }
    }
}

/// Scroll the active hit into view with Fit semantics (Zed autoscroll
/// reveals the match, never fights wheel position).
fn reveal_global(hits: &[rext_core::SearchHit], collapsed: &HashSet<PathBuf>, idx: usize) -> usize {
    let rows = flatten(hits, collapsed);
    rows.iter()
        .position(|r| matches!(r, SRow::Hit { global, .. } if *global == idx))
        .unwrap_or(0)
}

/// Step the active match with wrap-around (Zed select next/prev match):
/// opens the match at its exact column and reveals its row.
fn step_from(
    session: &SessionRef,
    hits: &[rext_core::SearchHit],
    collapsed: &HashSet<PathBuf>,
    active: &Rc<Cell<Option<usize>>>,
    scroll: &Rc<Cell<usize>>,
    dir: i32,
) {
    let total: usize = hits.iter().map(|h| h.ranges.len()).sum();
    if total == 0 {
        return;
    }
    let cur = active.get().unwrap_or(if dir >= 0 { 0 } else { total - 1 });
    let next = ((cur as i32 + dir).rem_euclid(total as i32)) as usize;
    active.set(Some(next));
    open_match(session, hits, next);
    let row = reveal_global(hits, collapsed, next);
    scroll.set(fit_row(scroll.get(), 24, row));
    session.bump();
}

fn step_active(
    session: &SessionRef,
    hits: &[rext_core::SearchHit],
    collapsed: &Rc<RefCell<HashSet<PathBuf>>>,
    active: &Rc<Cell<Option<usize>>>,
    scroll: &Rc<Cell<usize>>,
    dir: i32,
) {
    let c = collapsed.borrow().clone();
    step_from(session, hits, &c, active, scroll, dir);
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

/// Zed ReplaceNext: replace the active match only, then advance to the
/// next match (single undoable transaction on that buffer).
fn replace_at(session: &SessionRef, idx: Option<usize>) {
    use rext_core::{Edit, SearchOptions, SearchQuery};
    let hits = session.run_search();
    let total: usize = hits.iter().map(|h| h.ranges.len()).sum();
    if total == 0 {
        return;
    }
    let want = idx.unwrap_or(0).min(total - 1);
    let mut n = 0usize;
    let mut target: Option<(rext_core::SearchHit, std::ops::Range<usize>)> = None;
    for h in &hits {
        for r in &h.ranges {
            if n == want {
                target = Some((h.clone(), r.clone()));
                break;
            }
            n += 1;
        }
        if target.is_some() {
            break;
        }
    }
    let Some((h, r)) = target else {
        return;
    };
    let replacement = session.search_replace.get().clone();
    let q = session.search_query.get().clone();
    let opts = SearchOptions {
        case_sensitive: *session.search_case.get(),
        whole_word: *session.search_word.get(),
        regex: *session.search_regex.get(),
        include_globs: session.search_include.get().clone(),
        exclude_globs: session.search_exclude.get().clone(),
        ..Default::default()
    };
    let query = if opts.regex {
        SearchQuery::regex(&q, opts)
    } else {
        SearchQuery::text(&q, opts)
    };
    let Ok(query) = query else {
        return;
    };
    let mut ws = session.ws.borrow_mut();
    let Ok(id) = ws.open_path(&h.path) else {
        return;
    };
    let Some(buf) = ws.buffers.get_mut(&id) else {
        return;
    };
    let line = buf.buffer.line(h.row);
    let Some(rep) = query.replacement_for(&line, r.clone(), &replacement) else {
        return;
    };
    let to_col = |b: usize| {
        line.as_bytes()[..b.min(line.len())]
            .iter()
            .filter(|&&c| (c & 0xC0) != 0x80)
            .count()
    };
    let line_start = buf.buffer.offset_of(rext_core::Point {
        row: h.row,
        column: 0,
    });
    let (s, e) = (line_start + to_col(r.start), line_start + to_col(r.end));
    let caret = buf.head();
    buf.history.begin("replace", caret);
    let old = buf.buffer.slice_chars(s, e);
    buf.history
        .apply(&mut buf.buffer, Edit::Delete { at: s, text: old });
    buf.history
        .apply(&mut buf.buffer, Edit::Insert { at: s, text: rep });
    buf.history.commit(caret);
    drop(ws);
    session.refresh_diffs();
    session.bump();
}

#[allow(clippy::too_many_arguments)]
fn paint_results(
    scope: &mut DrawScope,
    session: &SessionRef,
    rows: &[SRow],
    chrome: &crate::chrome::EditorChrome,
    scroll: usize,
    active: Option<usize>,
    cache: &mut LineMetricsCache,
) {
    let th = theme();
    let w = scope.size.width;
    let h = scope.size.height;
    let gutter_w = GUTTER_PAD * 2.0 + 4.0 * FONT_PX * 0.6;
    let text_x = gutter_w + TEXT_PAD;
    let baseline = (LINE_H - FONT_PX) * 0.5;
    let visible = (h / LINE_H).ceil() as usize + 1;
    let root = session.ws.borrow().root.clone();
    // Zed One Dark search highlights (sand scale: match = step_5 base,
    // active = step_3 lighter).
    let match_bg = Color::from_rgb(0x31, 0x31, 0x2E);
    let active_bg = Color::from_rgb(0x22, 0x22, 0x21);

    for (i, row) in rows.iter().skip(scroll).take(visible).enumerate() {
        let flat_idx = scroll + i;
        let y = i as f32 * LINE_H;
        match row {
            SRow::File { path, matches } => {
                let rel = path
                    .strip_prefix(&root)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| path.display().to_string());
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
                scope.draw_text(
                    format!(
                        "{}  ({} match{})",
                        rel,
                        matches,
                        if *matches == 1 { "" } else { "es" }
                    ),
                    Vec2 {
                        x: text_x,
                        y: y + baseline,
                    },
                    th.on_surface,
                    Px(FONT_PX * 0.9),
                );
            }
            SRow::Hit {
                hit,
                range_idx,
                global,
            } => {
                let is_active = active == Some(*global);
                if is_active {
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
                scope.draw_text(
                    format!("{}", hit.row + 1),
                    Vec2 {
                        x: gutter_w - GUTTER_PAD - 20.0,
                        y: y + baseline,
                    },
                    chrome.gutter_fg,
                    Px(FONT_PX * 0.85),
                );
                // Match rects first (Zed background highlights), then text.
                let m = cache.metrics(3, flat_idx, &hit.preview, FONT_PX);
                for (ri, r) in hit.ranges.iter().enumerate() {
                    let s = byte_col(&hit.preview, r.start);
                    let e = byte_col(&hit.preview, r.end);
                    if s >= e {
                        continue;
                    }
                    let x0 = text_x + LineMetricsCache::x_for_col(m, s);
                    let x1 = text_x + LineMetricsCache::x_for_col(m, e);
                    scope.draw_rect(
                        Rect {
                            x: x0,
                            y: y + (LINE_H - FONT_PX) * 0.5,
                            w: (x1 - x0).max(2.0),
                            h: FONT_PX + 2.0,
                        },
                        if is_active && ri == *range_idx {
                            active_bg
                        } else {
                            match_bg
                        },
                        Px(2.0),
                    );
                }
                scope.draw_text_with_family(
                    hit.preview.clone(),
                    Vec2 {
                        x: text_x,
                        y: y + baseline,
                    },
                    chrome.text,
                    Px(FONT_PX),
                    CODE_FAMILY,
                );
            }
        }
    }
    let _ = session;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hits() -> Vec<rext_core::SearchHit> {
        vec![
            rext_core::SearchHit {
                path: PathBuf::from("a.rs"),
                row: 3,
                ranges: vec![4..7, 10..13],
                preview: "foo bar baz".into(),
            },
            rext_core::SearchHit {
                path: PathBuf::from("b.rs"),
                row: 0,
                ranges: vec![0..3],
                preview: "foo qux".into(),
            },
        ]
    }

    #[test]
    fn flatten_assigns_global_match_indexes() {
        let hits = sample_hits();
        let rows = flatten(&hits, &HashSet::new());
        // file + 2 hits + file + 1 hit = 5 rows
        assert_eq!(rows.len(), 5);
        assert!(matches!(&rows[0], SRow::File { matches: 2, .. }));
        assert!(matches!(
            &rows[1],
            SRow::Hit {
                global: 0,
                range_idx: 0,
                ..
            }
        ));
        assert!(matches!(
            &rows[2],
            SRow::Hit {
                global: 1,
                range_idx: 1,
                ..
            }
        ));
        assert!(matches!(
            &rows[4],
            SRow::Hit {
                global: 2,
                range_idx: 0,
                ..
            }
        ));
    }

    #[test]
    fn flatten_hides_collapsed_hits() {
        let hits = sample_hits();
        let mut c = HashSet::new();
        c.insert(PathBuf::from("a.rs"));
        let rows = flatten(&hits, &c);
        // collapsed header stays, its hits hide, globals still advance
        assert_eq!(rows.len(), 3);
        assert!(matches!(&rows[0], SRow::File { .. }));
        assert!(matches!(&rows[2], SRow::Hit { global: 2, .. }));
    }

    #[test]
    fn reveal_finds_paint_row_for_global() {
        let hits = sample_hits();
        let empty = HashSet::new();
        assert_eq!(reveal_global(&hits, &empty, 0), 1);
        assert_eq!(reveal_global(&hits, &empty, 2), 4);
        let mut c = HashSet::new();
        c.insert(PathBuf::from("a.rs"));
        assert_eq!(reveal_global(&hits, &c, 2), 2);
    }

    #[test]
    fn fit_row_reveals_minimally() {
        assert_eq!(fit_row(10, 5, 7), 7);
        assert_eq!(fit_row(10, 5, 16), 12);
        assert_eq!(fit_row(10, 5, 12), 10);
    }

    #[test]
    fn byte_col_skips_utf8_continuations() {
        assert_eq!(byte_col("aéx", 1), 1);
        assert_eq!(byte_col("aéx", 3), 2);
    }
}
