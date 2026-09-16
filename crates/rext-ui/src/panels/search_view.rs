#![allow(non_snake_case)]
//! Project search results as an editor tab (Zed `ProjectSearchView`):
//! grouped hits per file, click a hit to jump to it, replace-all bar.

use std::cell::RefCell;
use std::rc::Rc;

use repose_core::prelude::*;
use repose_ui::scroll::{ScrollArea, remember_scroll_state};
use repose_ui::textfield::{BasicTextField, TextFieldConfig, TextFieldState};
use repose_ui::*;

use crate::session::SessionRef;

pub fn SearchTabPanel(session: SessionRef, query: String) -> View {
    let th = theme();
    if !query.is_empty() && session.search_query.get().clone() != query {
        session.search_query.set(query.clone());
    }
    let hits = session.run_search();
    let total: usize = hits.iter().map(|h| h.ranges.len()).sum();

    let s_all = session.clone();
    let header = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(10.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER))
    .child((
        Text(format!("{} results in {} files", total, hits.len()))
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        Spacer(),
        {
            Box(Modifier::new()
                .padding(Dp(4.0))
                .clip_rounded(Dp(4.0))
                .background(th.secondary_container)
                .on_click(move || {
                    let (files, count) = s_all.search_replace_all();
                    s_all.ws.borrow_mut().status = format!("replaced {count} in {files} files");
                    s_all.bump();
                }))
            .child(
                Text("Replace All".to_string())
                    .size(Sp(10.5))
                    .color(th.on_surface),
            )
        },
    ));

    let mut rows: Vec<View> = Vec::new();
    for (hi, hit) in hits.iter().enumerate() {
        let path = hit.path.clone();
        let row = hit.row;
        let preview = hit.preview.clone();
        let s = session.clone();
        let path_for_click = path.clone();
        rows.push(
            Row(Modifier::new()
                .key(hi as u64)
                .fill_max_width()
                .padding(Dp(8.0))
                .gap(Dp(8.0))
                .align_items(AlignItems::CENTER)
                .on_click(move || {
                    let abs = {
                        let ws = s.ws.borrow();
                        ws.root.join(&path_for_click)
                    };
                    if s.ws.borrow_mut().open_path(&abs).is_ok() {
                        s.jump_to_active(rext_core::Point { row, column: 0 });
                    }
                }))
            .child((
                Text(path.display().to_string())
                    .size(Sp(11.0))
                    .color(th.primary),
                Text(format!(":{}", row + 1))
                    .size(Sp(11.0))
                    .color(th.on_surface_variant),
                Text(preview)
                    .size(Sp(11.5))
                    .color(th.on_surface),
            )),
        );
    }
    if rows.is_empty() {
        rows.push(
            Column(Modifier::new().fill_max_width().padding(Dp(16.0))).child(
                Text(if query.is_empty() { "Type a query in the palette (Ctrl+Shift+F).".to_string() } else { "No results.".to_string() })
                    .size(Sp(12.0))
                    .color(th.on_surface_variant),
            ),
        );
    }

    // Replace field (Zed replace toolbar).
    let rtf = remember_with_key("rext:search_tab_replace", || RefCell::new(TextFieldState::new()));
    let rep = session.search_replace.get().clone();
    if rtf.borrow().text != rep {
        rtf.borrow_mut().text = rep;
    }
    let s_rep = session.clone();
    let replace_row = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(8.0))
        .gap(Dp(6.0))
        .align_items(AlignItems::CENTER))
    .child(BasicTextField(
        rtf,
        Modifier::new().fill_max_width().height(Dp(24.0)),
        "Replace with…",
        TextFieldConfig {
            on_change: Some(Rc::new(move |t: String| {
                s_rep.search_replace.set(t);
            })),
            line_limits: repose_core::TextFieldLineLimits::SingleLine,
            ..Default::default()
        },
    ));

    Column(Modifier::new().fill_max_size().background(th.surface_container_low)).child((
        header,
        replace_row,
        ScrollArea(
            Modifier::new().fill_max_width().flex_grow(1.0),
            remember_scroll_state("rext:search_tab"),
            Column(Modifier::new().fill_max_width()).child(rows),
        ),
    ))
}
