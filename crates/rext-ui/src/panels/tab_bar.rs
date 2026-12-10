#![allow(non_snake_case)]
use crate::chrome::layout;
use crate::session::SessionRef;
use repose_core::prelude::*;
use repose_material::{Icon, material_symbols};
use repose_ui::*;

material_symbols! {
    close: '\u{E5CD}',
    add: '\u{E145}',
}

/// Zed `ProjectDiff::is_dirty`: true when any buffer shown in the tab
/// has unsaved edits. Commit/stash changeviews are read-only (never
/// dirty); search tabs never dirty.
fn diff_tab_dirty(ws: &rext_core::Workspace, tab: &rext_core::EditorTab) -> bool {
    use rext_core::EditorTab;
    match tab {
        EditorTab::File(_) | EditorTab::Search(_) => false,
        EditorTab::Commit { .. } | EditorTab::Stash { .. } => false,
        EditorTab::Uncommitted | EditorTab::Staged | EditorTab::Unstaged => {
            // Any dirty buffer under the root counts (the tab shows all
            // changed files; a dirty buffer is necessarily one of them
            // or becomes one on save).
            ws.buffers
                .values()
                .any(|h| h.buffer.dirty() && h.buffer.path().is_some())
        }
        EditorTab::Solo(path) => {
            let abs = ws.root.join(path);
            ws.buffers
                .values()
                .any(|h| h.buffer.path() == Some(abs.as_path()) && h.buffer.dirty())
        }
    }
}

pub fn TabBar(session: SessionRef) -> View {
    let th = theme();
    let tabs: Vec<(String, bool, bool, bool)> = {
        let ws = session.ws.borrow();
        ws.tab_order
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let (title, dirty) = match tab {
                    rext_core::EditorTab::File(id) => (
                        ws.buffers
                            .get(id)
                            .map(|h| h.buffer.title())
                            .unwrap_or_else(|| "untitled".into()),
                        ws.buffers
                            .get(id)
                            .map(|h| h.buffer.dirty())
                            .unwrap_or(false),
                    ),
                    // Zed ProjectDiff::is_dirty: the tab is dirty when any
                    // constituent buffer is dirty.
                    other => (other.title(&ws), diff_tab_dirty(&ws, other)),
                };
                (
                    title,
                    dirty,
                    i == ws.active,
                    matches!(tab, rext_core::EditorTab::File(_)),
                )
            })
            .collect()
    };

    let items: Vec<View> = tabs
        .into_iter()
        .enumerate()
        .map(|(i, (title, dirty, active, _is_file))| {
            let s_sel = session.clone();
            let s_close = session.clone();
            Row(Modifier::new()
                .key(i as u64)
                .height(Dp(layout::TAB_H))
                .padding(Dp(12.0))
                .gap(Dp(8.0))
                .align_items(AlignItems::CENTER)
                .background(if active {
                    th.surface_container_lowest
                } else {
                    th.surface_container
                })
                .on_click(move || {
                    s_sel.ws.borrow_mut().select_tab(i);
                    s_sel.bump();
                }))
            .child((
                Text(title).size(Sp(12.5)).color(if active {
                    th.on_surface
                } else {
                    th.on_surface_variant
                }),
                if dirty {
                    Box(Modifier::new()
                        .size(Dp(7.0), Dp(7.0))
                        .background(th.on_surface_variant)
                        .clip_rounded(Dp(4.0)))
                } else {
                    Box(Modifier::new()
                        .size(Dp(18.0), Dp(18.0))
                        .align_items(AlignItems::CENTER)
                        .justify_content(JustifyContent::CENTER)
                        .clip_rounded(Dp(4.0))
                        .on_click(move || {
                            s_close.ws.borrow_mut().close_tab(i);
                            s_close.bump();
                        }))
                    .child(
                        Icon(Symbols::close)
                            .size(Sp(13.0))
                            .color(th.on_surface_variant),
                    )
                },
            ))
        })
        .collect();

    Column(Modifier::new().fill_max_width()).child((
        Row(Modifier::new()
            .fill_max_width()
            .height(Dp(layout::TAB_H))
            .background(th.surface_container))
        .child((items, {
            let s = session.clone();
            Box(Modifier::new()
                .size(Dp(layout::TAB_H), Dp(layout::TAB_H))
                .align_items(AlignItems::CENTER)
                .justify_content(JustifyContent::CENTER)
                .on_click(move || {
                    use rext_core::Buffer;
                    s.ws.borrow_mut().open_buffer(Buffer::empty());
                    s.bump();
                }))
            .child(
                Icon(Symbols::add)
                    .size(Sp(16.0))
                    .color(th.on_surface_variant),
            )
        })),
        Box(Modifier::new()
            .fill_max_width()
            .height(Dp(1.0))
            .background(th.outline_variant)),
    ))
}
