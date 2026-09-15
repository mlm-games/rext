#![allow(non_snake_case)]

use std::cell::RefCell;
use std::rc::Rc;

use repose_core::prelude::*;
use repose_material::{Icon, material_symbols};
use repose_ui::scroll::{ScrollArea, remember_scroll_state};
use repose_ui::textfield::{BasicTextField, TextFieldConfig, TextFieldState};
use repose_ui::*;
use rext_core::{Point, SearchHit, SearchOptions, SearchQuery};

use crate::session::{Session, SessionRef};

material_symbols! {
    search: '\u{E8B6}',
    description: '\u{E873}',
}

pub fn SearchPanel(session: SessionRef) -> View {
    let th = theme();
    let q = session.search_query.get().clone();

    let tf = remember_with_key("rext:search_tf", || {
        RefCell::new(TextFieldState::new())
    });
    if tf.borrow().text != q {
        tf.borrow_mut().text = q.clone();
    }

    let hits = run_search(&session);
    let hit_count = hits.len();
    let limit_hit = hit_count >= 1000;

    let s_tf = session.clone();
    let s_case = session.clone();
    let s_word = session.clone();
    let s_regex = session.clone();
    let s_hist_up = session.clone();
    let s_hist_dn = session.clone();
    let case_on = *session.search_case.get();
    let word_on = *session.search_word.get();
    let regex_on = *session.search_regex.get();

    // Group by file, Lathe excerpts style: header row + match rows.
    let mut groups: Vec<(std::path::PathBuf, Vec<SearchHit>)> = Vec::new();
    for h in hits.into_iter().take(1000) {
        match groups.last_mut() {
            Some((p, v)) if *p == h.path => v.push(h),
            _ => groups.push((h.path.clone(), vec![h])),
        }
    }
    let mut rows: Vec<View> = Vec::new();
    let mut i = 0usize;
    for (path, ghits) in &groups {
        rows.push(file_header(session.clone(), path, ghits.len()));
        for h in ghits.iter().take(50) {
            rows.push(hit_row(session.clone(), h.clone(), i));
            i += 1;
        }
    }

    Column(
        Modifier::new()
            .fill_max_size()
            .background(th.surface_container_low),
    )
    .child((
        Row(Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .gap(Dp(6.0))
            .align_items(AlignItems::CENTER))
        .child((
            Icon(Symbols::search)
                .size(Sp(15.0))
                .color(th.on_surface_variant),
            Box(Modifier::new()
                .flex_grow(1.0)
                .on_key_event(move |ev: KeyEvent| {
                    use repose_core::input::{Key, KeyEventType};
                    if ev.event_type != KeyEventType::Down {
                        return false;
                    }
                    match ev.key {
                        Key::ArrowUp => {
                            s_hist_up.search_history_step(false);
                            true
                        }
                        Key::ArrowDown => {
                            s_hist_dn.search_history_step(true);
                            true
                        }
                        _ => false,
                    }
                }))
            .child(BasicTextField(
                tf.clone(),
                Modifier::new().fill_max_width().height(Dp(30.0)),
                "Search project…",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |s: String| {
                        s_tf.search_query.set(s);
                    })),
                    on_submit: Some({
                        let s = session.clone();
                        Rc::new(move |t: String| {
                            s.push_search_history(&t);
                        })
                    }),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            )),
            toggle_chip(s_case, "Aa", case_on, "case sensitive"),
            toggle_chip(s_word, r#""…""#, word_on, "whole word"),
            toggle_chip(s_regex, ".*", regex_on, "regex"),
            select_all_button(session.clone()),
            Text(if q.is_empty() {
                String::new()
            } else if limit_hit {
                format!("{}+ hits (limit)", hit_count)
            } else {
                format!("{} hits", hit_count)
            })
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        )),
        replace_row(session.clone()),
        filter_rows(session.clone()),
        ScrollArea(
            Modifier::new().fill_max_size(),
            remember_scroll_state("rext:search_scroll"),
            Column(Modifier::new().fill_max_width().padding(Dp(6.0)).gap(Dp(2.0)))
                .child(rows),
        ),
    ))
}

fn toggle_chip(session: SessionRef, label: &str, on: bool, hint: &str) -> View {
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
        .border(Dp(1.0), th.outline_variant, Dp(4.0))
        .on_click(move || {
            match kind.as_str() {
                "Aa" => s.search_case.update(|v| *v = !*v),
                ".*" => s.search_regex.update(|v| *v = !*v),
                _ => s.search_word.update(|v| *v = !*v),
            }
        }))
    .child(
        Text(format!("{label} {hint}"))
            .size(Sp(10.0))
            .color(if on { th.on_surface } else { th.on_surface_variant }),
    )
}

fn replace_row(session: SessionRef) -> View {
    let th = theme();
    if !*session.search_replace_open.get() {
        let s = session.clone();
        return Row(Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .gap(Dp(6.0))
            .align_items(AlignItems::CENTER))
        .child((
            Box(Modifier::new()
                .padding(Dp(6.0))
                .clip_rounded(Dp(4.0))
                .border(Dp(1.0), th.outline_variant, Dp(4.0))
                .on_click(move || {
                    s.search_replace_open.set(true);
                    s.bump();
                }))
            .child(
                Text("Replace…".to_string())
                    .size(Sp(11.0))
                    .color(th.on_surface_variant),
            ),
            filter_toggle(session),
        ));
    }
    let rep = session.search_replace.get().clone();
    let tf = remember_with_key("rext:search_rep_tf", || {
        RefCell::new(TextFieldState::new())
    });
    if tf.borrow().text != rep {
        tf.borrow_mut().text = rep.clone();
    }
    let s_tf = session.clone();
    let s_go = session.clone();
    let s_close = session.clone();
    Row(Modifier::new()
        .fill_max_width()
        .padding(Dp(8.0))
        .gap(Dp(6.0))
        .align_items(AlignItems::CENTER))
    .child((
        BasicTextField(
            tf.clone(),
            Modifier::new().flex_grow(1.0).height(Dp(30.0)),
            "Replace with… ($1 for groups)",
            TextFieldConfig {
                on_change: Some(Rc::new(move |s: String| {
                    s_tf.search_replace.set(s);
                })),
                on_submit: Some(Rc::new(move |_: String| {
                    let (files, n) = s_go.search_replace_all();
                    s_go.ws.borrow_mut().status =
                        format!("replaced {n} matches in {files} files");
                    s_go.bump();
                })),
                line_limits: repose_core::TextFieldLineLimits::SingleLine,
                ..Default::default()
            },
        ),
        {
            let s = session.clone();
            Box(Modifier::new()
                .padding(Dp(6.0))
                .clip_rounded(Dp(4.0))
                .background(th.secondary_container)
                .on_click(move || {
                    let (files, n) = s.search_replace_all();
                    s.ws.borrow_mut().status =
                        format!("replaced {n} matches in {files} files");
                    s.bump();
                }))
            .child(
                Text("Replace All".to_string())
                    .size(Sp(11.0))
                    .color(th.on_surface),
            )
        },
        Box(Modifier::new()
            .padding(Dp(6.0))
            .clip_rounded(Dp(4.0))
            .on_click(move || {
                s_close.search_replace_open.set(false);
                s_close.bump();
            }))
        .child(
            Text("✕".to_string())
                .size(Sp(11.0))
                .color(th.on_surface_variant),
        ),
    ))
}

fn filter_toggle(session: SessionRef) -> View {
    let th = theme();
    let open = *session.search_filters_open.get();
    let s = session.clone();
    Box(Modifier::new()
        .padding(Dp(6.0))
        .clip_rounded(Dp(4.0))
        .background(if open {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .border(Dp(1.0), th.outline_variant, Dp(4.0))
        .on_click(move || {
            s.search_filters_open.update(|v| *v = !*v);
            s.bump();
        }))
    .child(
        Text("Filters".to_string())
            .size(Sp(11.0))
            .color(th.on_surface_variant),
    )
}

fn filter_rows(session: SessionRef) -> View {
    if !*session.search_filters_open.get() {
        return Box(Modifier::new());
    }
    let inc = session.search_include.get().clone();
    let exc = session.search_exclude.get().clone();
    let tf_inc = remember_with_key("rext:search_inc_tf", || {
        RefCell::new(TextFieldState::new())
    });
    if tf_inc.borrow().text != inc {
        tf_inc.borrow_mut().text = inc.clone();
    }
    let tf_exc = remember_with_key("rext:search_exc_tf", || {
        RefCell::new(TextFieldState::new())
    });
    if tf_exc.borrow().text != exc {
        tf_exc.borrow_mut().text = exc.clone();
    }
    let s_inc = session.clone();
    let s_exc = session.clone();
    Column(Modifier::new().fill_max_width().gap(Dp(4.0)).padding(Dp(8.0))).child((
        BasicTextField(
            tf_inc.clone(),
            Modifier::new().fill_max_width().height(Dp(30.0)),
            "Include: e.g. src/**/*.rs",
            TextFieldConfig {
                on_change: Some(Rc::new(move |s: String| {
                    s_inc.search_include.set(s);
                })),
                on_submit: Some(Rc::new(move |_: String| {})),
                line_limits: repose_core::TextFieldLineLimits::SingleLine,
                ..Default::default()
            },
        ),
        BasicTextField(
            tf_exc.clone(),
            Modifier::new().fill_max_width().height(Dp(30.0)),
            "Exclude: e.g. vendor/*, *.lock",
            TextFieldConfig {
                on_change: Some(Rc::new(move |s: String| {
                    s_exc.search_exclude.set(s);
                })),
                on_submit: Some(Rc::new(move |_: String| {})),
                line_limits: repose_core::TextFieldLineLimits::SingleLine,
                ..Default::default()
            },
        ),
    ))
}

fn select_all_button(session: SessionRef) -> View {
    let th = theme();
    let s = session.clone();
    Box(Modifier::new()
        .padding(Dp(6.0))
        .clip_rounded(Dp(4.0))
        .border(Dp(1.0), th.outline_variant, Dp(4.0))
        .on_click(move || {
            s.search_select_all();
        }))
    .child(
        Text("All".to_string())
            .size(Sp(10.0))
            .color(th.on_surface_variant),
    )
}

fn file_header(session: SessionRef, path: &std::path::Path, n: usize) -> View {
    let th = theme();
    let root = session.ws.borrow().root.clone();
    let rel = path
        .strip_prefix(&root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    let p = path.to_path_buf();
    let s = session.clone();
    Row(Modifier::new()
        .fill_max_width()
        .padding(Dp(6.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER)
        .background(th.surface_container)
        .clip_rounded(Dp(4.0))
        .on_click(move || {
            s.open_file(&p);
        }))
    .child((
        Icon(Symbols::description)
            .size(Sp(13.0))
            .color(th.primary),
        Text(rel).size(Sp(12.0)).color(th.on_surface),
        Spacer(),
        Text(format!("{n}")).size(Sp(11.0)).color(th.on_surface_variant),
    ))
}

fn hit_row(session: SessionRef, hit: SearchHit, i: usize) -> View {    let th = theme();
    let path = hit.path.clone();
    let row = hit.row;
    let rel = path
        .strip_prefix(&session.ws.borrow().root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string());
    let preview = hit.preview.clone();
    let s = session.clone();
    Row(Modifier::new()
        .key(i as u64)
        .fill_max_width()
        .padding(Dp(6.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER)
        .clip_rounded(Dp(4.0))
        .on_click(move || {
            let _ = s.ws.borrow_mut().open_path(&path);
            s.bump();
            s.jump_to_active(Point { row, column: 0 });
        }))
    .child((
        Icon(Symbols::description)
            .size(Sp(13.0))
            .color(th.on_surface_variant),
        Column(Modifier::new().flex_grow(1.0)).child((
            Text(rel).size(Sp(11.5)).color(th.on_surface),
            Text(format!("{}: {}", row + 1, preview))
                .size(Sp(11.0))
                .color(th.on_surface_variant),
        )),
    ))
}

pub fn run_search(session: &Session) -> Vec<SearchHit> {
    let q = session.search_query.get().clone();
    if q.is_empty() {
        return Vec::new();
    }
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
        return Vec::new();
    };
    let ws = session.ws.borrow();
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
