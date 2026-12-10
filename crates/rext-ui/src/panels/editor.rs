#![allow(non_snake_case)]
use super::{editor_surface::EditorSurface, find_bar::FindBar, tab_bar::TabBar};
use crate::session::SessionRef;
use repose_core::prelude::*;
use repose_ui::*;

pub fn EditorPanel(session: SessionRef) -> View {
    let th = theme();
    // Zed pane items: virtual tabs (diffs, search) render their own
    // content; file tabs render the text surface. Bind first: the match
    // scrutinee would otherwise hold the ws borrow across the arms.
    let active = session.ws.borrow().active_tab().cloned();
    let body = match active {
        Some(rext_core::EditorTab::Uncommitted) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Uncommitted,
            None,
        ),
        Some(rext_core::EditorTab::Staged) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Staged,
            None,
        ),
        Some(rext_core::EditorTab::Unstaged) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Unstaged,
            None,
        ),
        Some(rext_core::EditorTab::Solo(path)) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Solo,
            Some(path),
        ),
        Some(rext_core::EditorTab::Commit { sha, file }) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Commit(sha),
            file,
        ),
        Some(rext_core::EditorTab::Stash { index, file }) => super::split_diff::DiffTabPanel(
            session.clone(),
            super::split_diff::DiffTarget::Stash(index),
            file,
        ),
        Some(rext_core::EditorTab::Search(query)) => {
            super::search_view::SearchTabPanel(session.clone(), query)
        }
        _ => Box(Modifier::new().fill_max_width().flex_grow(1.0))
            .child(EditorSurface(session.clone())),
    };
    Column(
        Modifier::new()
            .fill_max_size()
            .background(th.surface_container_lowest),
    )
    .child((TabBar(session.clone()), body, FindBar(session)))
}
