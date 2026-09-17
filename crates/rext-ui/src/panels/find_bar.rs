#![allow(non_snake_case)]

use std::cell::RefCell;
use std::rc::Rc;

use repose_core::prelude::*;
use repose_material::{Icon, material_symbols};
use repose_ui::textfield::{BasicTextField, TextFieldConfig, TextFieldState};
use repose_ui::*;
use rext_core::{Point, SearchQuery};

use crate::session::SessionRef;

material_symbols! {
    search: '\u{E8B6}',
    close: '\u{E5CD}',
    keyboard_arrow_up: '\u{E316}',
    keyboard_arrow_down: '\u{E313}',
    replace: '\u{E8D9}',
    replace_next: '\u{E938}',
    replace_all: '\u{E8D9}',
}

pub fn FindBar(session: SessionRef) -> View {
    if !*session.find_open.get() {
        return Box(Modifier::new());
    }
    let th = theme();
    let q = session.find_query.get().clone();

    let tf = remember_with_key("rext:find_tf", || {
        RefCell::new(TextFieldState::new())
    });
    if tf.borrow().text != q {
        tf.borrow_mut().text = q.clone();
    }

    let (match_total, _) = find_matches(&session);
    let match_idx = (*session.find_match_idx.get()).min(match_total.saturating_sub(1));
    let count_text = if q.is_empty() {
        String::new()
    } else if match_total == 0 {
        "0/0".to_string()
    } else {
        format!("{}/{}", match_idx + 1, match_total)
    };

    let s_close = session.clone();
    let s_prev = session.clone();
    let s_next = session.clone();
    let s_tf = session.clone();
    let s_sub = session.clone();
    let s_case = session.clone();
    let s_word = session.clone();
    let s_regex = session.clone();
    let case_on = *session.find_case.get();
    let word_on = *session.find_word.get();
    let regex_on = *session.find_regex.get();
    let replace_on = *session.find_replace_open.get();
    let s_replace_toggle = session.clone();
    let s_rep = session.clone();
    let s_rep_next = session.clone();
    let s_rep_next_btn = session.clone();
    let s_rep_all = session.clone();

    let rtf = remember_with_key("rext:find_replace_tf", || {
        RefCell::new(TextFieldState::new())
    });
    let rep = session.find_replace.get().clone();
    if rtf.borrow().text != rep {
        rtf.borrow_mut().text = rep;
    }

    let query_row = Row(Modifier::new()
        .fill_max_width()
        .gap(Dp(6.0))
        .align_items(AlignItems::CENTER))
    .child((
        Icon(Symbols::search)
            .size(Sp(15.0))
            .color(th.on_surface_variant),
        BasicTextField(
            tf.clone(),
            Modifier::new().flex_grow(1.0).height(Dp(30.0)),
            "Find in buffer…",
            TextFieldConfig {
                on_change: Some(Rc::new(move |s: String| {
                    s_tf.find_query.set(s);
                    s_tf.find_match_idx.set(0);
                })),
                on_submit: Some(Rc::new(move |_: String| {
                    // Zed BufferSearchBar Enter: confirm the query
                    // (history) and step to the next match, staying in
                    // the field for repeated Enters. (In_replace Enter
                    // is intercepted by the preview handler below.)
                    s_sub.push_search_history(&s_sub.find_query.get().clone());
                    s_sub.find_match_idx.update(|v| {
                        let (n, _) = find_matches(&s_sub);
                        *v = if n == 0 { 0 } else { (*v + 1) % n };
                    });
                    jump_to_match(&s_sub);
                })),
                line_limits: repose_core::TextFieldLineLimits::SingleLine,
                ..Default::default()
            },
        ),
        Text(count_text)
            .size(Sp(11.0))
            .color(th.on_surface_variant),
        Row(Modifier::new().gap(Dp(4.0)).align_items(AlignItems::CENTER)).child((
            find_chip(s_case, "Aa", case_on),
            find_chip(s_word, "W", word_on),
            find_chip(s_regex, ".*", regex_on),
            replace_toggle(s_replace_toggle, replace_on),
        )),
        Box(Modifier::new()
            .size(Dp(22.0), Dp(22.0))
            .on_click(move || {
                s_prev.find_match_idx.update(|v| {
                    let (n, _) = find_matches(&s_prev);
                    *v = if n == 0 { 0 } else { (*v + n - 1) % n };
                });
                jump_to_match(&s_prev);
            }))
        .child(
            Icon(Symbols::keyboard_arrow_up)
                .size(Sp(15.0))
                .color(th.on_surface_variant),
        ),
        Box(Modifier::new()
            .size(Dp(22.0), Dp(22.0))
            .on_click(move || {
                s_next.find_match_idx.update(|v| {
                    let (n, _) = find_matches(&s_next);
                    *v = if n == 0 { 0 } else { (*v + 1) % n };
                });
                jump_to_match(&s_next);
            }))
        .child(
            Icon(Symbols::keyboard_arrow_down)
                .size(Sp(15.0))
                .color(th.on_surface_variant),
        ),
        Box(Modifier::new()
            .size(Dp(22.0), Dp(22.0))
            .on_click(move || s_close.find_open.set(false)))
        .child(
            Icon(Symbols::close)
                .size(Sp(14.0))
                .color(th.on_surface_variant),
        ),
    ));

    // Zed replace line (toggle): field + ReplaceNext + ReplaceAll.
    let replace_row: View = if replace_on {
        Row(Modifier::new()
            .fill_max_width()
            .gap(Dp(6.0))
            .align_items(AlignItems::CENTER))
        .child((
            Box(Modifier::new().width(Dp(21.0))),
            BasicTextField(
                rtf,
                Modifier::new().flex_grow(1.0).height(Dp(30.0)),
                "Replace with…",
                TextFieldConfig {
                    on_change: Some(Rc::new(move |s: String| {
                        s_rep.find_replace.set(s);
                    })),
                    on_submit: Some(Rc::new(move |_: String| {
                        find_replace_next(&s_rep_next);
                    })),
                    line_limits: repose_core::TextFieldLineLimits::SingleLine,
                    ..Default::default()
                },
            ),
            Box(Modifier::new()
                .size(Dp(22.0), Dp(22.0))
                .on_click(move || {
                    find_replace_next(&s_rep_next_btn);
                }))
            .child(
                Icon(Symbols::replace_next)
                    .size(Sp(15.0))
                    .color(th.on_surface_variant),
            ),
            Box(Modifier::new()
                .size(Dp(22.0), Dp(22.0))
                .on_click(move || {
                    find_replace_all(&s_rep_all);
                }))
            .child(
                Icon(Symbols::replace_all)
                    .size(Sp(15.0))
                    .color(th.on_surface_variant),
            ),
        ))
    } else {
        Box(Modifier::new())
    };

    Box(Modifier::new()
        .fill_max_width()
        .background(th.surface_container_high)
        .border(Dp(1.0), th.outline_variant, Dp(8.0))
        .clip_rounded(Dp(8.0))
        .padding(Dp(8.0))
        // Zed BufferSearchBar keys while the bar is composed (preview runs
        // before the field): Shift+Enter steps to the previous match,
        // Alt+Enter selects all matches. Tab is left to the framework's
        // native focus navigation (returns to the searched view).
        .on_preview_key_event({
            let s = session.clone();
            move |ev: KeyEvent| {
                use repose_core::input::{Key, KeyEventType};
                if ev.event_type != KeyEventType::Down {
                    return false;
                }
                if ev.key == Key::Enter && ev.modifiers.shift && !ev.modifiers.alt {
                    s.find_match_idx.update(|v| {
                        let (n, _) = find_matches(&s);
                        *v = if n == 0 { 0 } else { (*v + n - 1) % n };
                    });
                    jump_to_match(&s);
                    return true;
                }
                if ev.key == Key::Enter && ev.modifiers.alt && !ev.modifiers.shift {
                    select_all_find_matches(&s);
                    return true;
                }
                // Zed BufferSearchBar in_replace keys: Enter replaces the
                // next match, Ctrl+Enter replaces all. Outside replace
                // mode Enter falls through to the field's on_submit
                // (confirm + step next).
                if ev.key == Key::Enter
                    && !ev.modifiers.shift
                    && !ev.modifiers.alt
                    && *s.find_replace_open.get()
                {
                    if ev.modifiers.ctrl || ev.modifiers.command {
                        find_replace_all(&s);
                    } else {
                        find_replace_next(&s);
                    }
                    return true;
                }
                false
            }
        }))
    .child(
        Column(Modifier::new().fill_max_width().gap(Dp(6.0))).child((query_row, replace_row)),
    )
}

pub fn find_matches(session: &SessionRef) -> (usize, Vec<(usize, usize, usize)>) {
    // In a diff tab the bar searches the painted diff rows (Zed
    // SearchableItem on the diff editor); the count drives the bar and
    // F3/Shift+F3 stepping.
    if let Some(n) = diff_match_count(session) {
        return (n, Vec::new());
    }
    let q = session.find_query.get().clone();
    if q.is_empty() {
        return (0, Vec::new());
    }
    let ws = session.ws.borrow();
    let Some(h) = ws.active() else {
        return (0, Vec::new());
    };
    let opts = rext_core::SearchOptions {
        case_sensitive: *session.find_case.get(),
        whole_word: *session.find_word.get(),
        ..Default::default()
    };
    let query = if *session.find_regex.get() {
        SearchQuery::regex(&q, opts)
    } else {
        SearchQuery::text(&q, opts)
    };
    let Ok(query) = query else {
        return (0, Vec::new());
    };
    let mut out = Vec::new();
    for row in 0..h.buffer.len_lines() {
        let line = h.buffer.line(row);
        for r in query.find_in_line(&line) {
            // Convert byte range to char cols.
            let to_col = |b: usize| line.as_bytes()[..b.min(line.len())].iter().filter(|&&c| (c & 0xC0) != 0x80).count();
            out.push((row, to_col(r.start), to_col(r.end)));
        }
    }
    (out.len(), out)
}

fn find_chip(session: SessionRef, label: &str, on: bool) -> View {
    let th = theme();
    let s = session.clone();
    let kind = label.to_string();
    Box(Modifier::new()
        .padding(Dp(4.0))
        .clip_rounded(Dp(4.0))
        .background(if on {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .border(Dp(1.0), th.outline_variant, Dp(4.0))
        .on_click(move || {
            match kind.as_str() {
                "Aa" => s.find_case.update(|v| *v = !*v),
                ".*" => s.find_regex.update(|v| *v = !*v),
                _ => s.find_word.update(|v| *v = !*v),
            }
        }))
    .child(
        Text(label.to_string())
            .size(Sp(10.0))
            .color(if on { th.on_surface } else { th.on_surface_variant }),
    )
}

/// Zed ToggleReplace button (ctrl-h): selected state while the replace
/// row is open.
fn replace_toggle(session: SessionRef, on: bool) -> View {
    let th = theme();
    let s = session.clone();
    Box(Modifier::new()
        .padding(Dp(4.0))
        .clip_rounded(Dp(4.0))
        .background(if on {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .border(Dp(1.0), th.outline_variant, Dp(4.0))
        .on_click(move || {
            s.find_replace_open.update(|v| *v = !*v);
            s.bump();
        }))
    .child(
        Icon(Symbols::replace)
            .size(Sp(14.0))
            .color(if on { th.on_surface } else { th.on_surface_variant }),
    )
}

fn jump_to_match(session: &SessionRef) {
    // Diff tabs jump inside the diff (caret + reveal); file tabs jump the
    // active buffer.
    if diff_jump_current(session) {
        return;
    }
    let (_, matches) = find_matches(session);
    if matches.is_empty() {
        return;
    }
    let idx = (*session.find_match_idx.get()).min(matches.len() - 1);
    let (row, sc, _) = matches[idx];
    session.jump_to_active(Point { row, column: sc });
}

/// Zed search::SelectAllMatches from the bar: every find match becomes
/// a selection. Diff tabs map back through the diff; file tabs select in
/// the active buffer.
fn select_all_find_matches(session: &SessionRef) {
    if let Some((target, only)) = diff_target_of(session) {
        let files = super::split_diff::collect(session, &target, only.as_ref());
        if !files.is_empty() {
            let expanded = std::collections::HashSet::new();
            let flat = super::split_diff::flatten(&files, &expanded);
            let split = *session.diff_split.get();
            super::split_diff::select_all_diff_find(session, &files, &flat, split);
            return;
        }
    }
    // File tab: multi-cursor on every match in the active buffer.
    let (_, matches) = find_matches(session);
    if matches.is_empty() {
        return;
    }
    let mut ws = session.ws.borrow_mut();
    let Some(h) = ws.active_mut() else {
        return;
    };
    let mut sels = Vec::new();
    for (row, sc, ec) in &matches {
        let s = Point { row: *row, column: *sc };
        let e = Point { row: *row, column: *ec };
        let mut sel = rext_core::Selection::caret(s);
        sel.set_head(e, rext_core::SelectionGoal::None);
        sels.push(sel);
    }
    h.history.seal();
    h.selections.replace_all_no_merge(sels);
    drop(ws);
    session.bump();
}

/// Zed search::ReplaceNext / ReplaceAll from the find bar: replace the
/// active find match (then advance), or every match. File tabs edit the
/// active buffer; diff tabs edit the underlying buffers of work-side
/// matches (base-only hits are read-only, skipped). Each touched buffer
/// gets one undoable "replace" transaction.
pub fn find_replace_next(session: &SessionRef) {
    if diff_replace_next(session) {
        return;
    }
    use rext_core::Edit;
    let Some(query) = find_search_query(session) else {
        return;
    };
    let (_, matches) = find_matches(session);
    if matches.is_empty() {
        return;
    }
    let idx = (*session.find_match_idx.get()).min(matches.len() - 1);
    let (row, sc, ec) = matches[idx];
    let replacement = session.find_replace.get().clone();
    let mut ws = session.ws.borrow_mut();
    let Some(h) = ws.active_mut() else {
        return;
    };
    let line = h.buffer.line(row);
    let hit = char_col_to_byte(&line, sc)..char_col_to_byte(&line, ec);
    let Some(rep) = query.replacement_for(&line, hit, &replacement) else {
        return;
    };
    let line_start = h.buffer.offset_of(Point { row, column: 0 });
    let (s, e) = (line_start + sc, line_start + ec);
    let caret = h.head();
    h.history.begin("replace", caret);
    let old = h.buffer.slice_chars(s, e);
    h.history.apply(&mut h.buffer, Edit::Delete { at: s, text: old });
    h.history.apply(&mut h.buffer, Edit::Insert { at: s, text: rep });
    h.history.commit(caret);
    drop(ws);
    session.refresh_diffs();
    // The next match slides into this index (replaced text rarely
    // re-matches); clamp only.
    session.bump();
}

/// Replace every find match in the active buffer (file tab). One undoable
/// transaction; status reports the count.
pub fn find_replace_all(session: &SessionRef) {
    if diff_replace_all(session) {
        return;
    }
    use rext_core::Edit;
    let Some(query) = find_search_query(session) else {
        return;
    };
    let (_, matches) = find_matches(session);
    if matches.is_empty() {
        return;
    }
    let replacement = session.find_replace.get().clone();
    let mut ws = session.ws.borrow_mut();
    let Some(h) = ws.active_mut() else {
        return;
    };
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (row, sc, ec) in &matches {
        let line = h.buffer.line(*row);
        let hit = char_col_to_byte(&line, *sc)..char_col_to_byte(&line, *ec);
        let Some(rep) = query.replacement_for(&line, hit, &replacement) else {
            continue;
        };
        let line_start = h.buffer.offset_of(Point { row: *row, column: 0 });
        edits.push((line_start + sc, line_start + ec, rep));
    }
    if edits.is_empty() {
        return;
    }
    edits.sort_by(|a, b| b.0.cmp(&a.0));
    let caret = h.head();
    h.history.begin("replace", caret);
    for (s, e, rep) in &edits {
        let old = h.buffer.slice_chars(*s, *e);
        h.history.apply(&mut h.buffer, Edit::Delete { at: *s, text: old });
        h.history.apply(&mut h.buffer, Edit::Insert { at: *s, text: rep.clone() });
    }
    h.history.commit(caret);
    let count = edits.len();
    ws.status = format!("replaced {count}");
    drop(ws);
    session.refresh_diffs();
    session.bump();
}

/// Compiled find query from the bar (None when closed/empty/invalid).
fn find_search_query(session: &SessionRef) -> Option<SearchQuery> {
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
        SearchQuery::regex(&q, opts)
    } else {
        SearchQuery::text(&q, opts)
    };
    query.ok()
}

fn char_col_to_byte(line: &str, col: usize) -> usize {
    line.chars().take(col).map(|c| c.len_utf8()).sum()
}

/// Zed search::ReplaceNext from the bar in a diff tab: replace the
/// active work-side match. Returns true when a diff tab handled it.
fn diff_replace_next(session: &SessionRef) -> bool {
    let Some((target, only)) = diff_target_of(session) else {
        return false;
    };
    let files = super::split_diff::collect(session, &target, only.as_ref());
    if files.is_empty() {
        return false;
    }
    let expanded = std::collections::HashSet::new();
    let flat = super::split_diff::flatten(&files, &expanded);
    let split = *session.diff_split.get();
    let key = super::split_diff::tab_key_for(&target, only.as_ref());
    let scroll: std::rc::Rc<std::cell::Cell<usize>> =
        repose_core::prelude::remember_with_key(format!("rext:udiff_scroll:{key}"), || {
            std::cell::Cell::new(0)
        });
    super::split_diff::replace_diff_find(session, &files, &flat, &scroll, split);
    true
}

/// Zed search::ReplaceAll from the bar in a diff tab: replace every
/// work-side match. Returns true when a diff tab handled it.
fn diff_replace_all(session: &SessionRef) -> bool {
    let Some((target, only)) = diff_target_of(session) else {
        return false;
    };
    let files = super::split_diff::collect(session, &target, only.as_ref());
    if files.is_empty() {
        return false;
    }
    let expanded = std::collections::HashSet::new();
    let flat = super::split_diff::flatten(&files, &expanded);
    let split = *session.diff_split.get();
    super::split_diff::replace_all_diff_find(session, &files, &flat, split);
    true
}

/// Match count for the active diff tab, if any (Zed SearchableItem).
fn diff_match_count(session: &SessionRef) -> Option<usize> {
    let (target, only) = diff_target_of(session)?;
    let files = super::split_diff::collect(session, &target, only.as_ref());
    let expanded = std::collections::HashSet::new();
    let flat = super::split_diff::flatten(&files, &expanded);
    let split = *session.diff_split.get();
    Some(super::split_diff::diff_find_matches(session, &files, &flat, split).len())
}

/// Jump to the current find index inside the active diff tab.
/// Returns true when a diff tab handled it.
fn diff_jump_current(session: &SessionRef) -> bool {
    let Some((target, only)) = diff_target_of(session) else {
        return false;
    };
    let files = super::split_diff::collect(session, &target, only.as_ref());
    if files.is_empty() {
        return false;
    };
    let expanded = std::collections::HashSet::new();
    let flat = super::split_diff::flatten(&files, &expanded);
    let split = *session.diff_split.get();
    let n = super::split_diff::diff_find_matches(session, &files, &flat, split).len();
    if n == 0 {
        return true;
    }
    let idx = (*session.find_match_idx.get()).min(n - 1);
    // The tab's own scroll cell (same key as the panel) so Fit reveal
    // lands in the painted space, not a throwaway offset.
    let key = super::split_diff::tab_key_for(&target, only.as_ref());
    let scroll: std::rc::Rc<std::cell::Cell<usize>> =
        repose_core::prelude::remember_with_key(format!("rext:udiff_scroll:{key}"), || {
            std::cell::Cell::new(0)
        });
    super::split_diff::jump_diff_to_match(session, &files, &flat, &scroll, split, idx);
    true
}

/// (DiffTarget, only) for the active tab when it is a diff tab.
fn diff_target_of(session: &SessionRef) -> Option<(super::split_diff::DiffTarget, Option<std::path::PathBuf>)> {
    use super::split_diff::DiffTarget;
    let tab = session.ws.borrow().active_tab().cloned()?;
    match tab {
        rext_core::EditorTab::Uncommitted => Some((DiffTarget::Uncommitted, None)),
        rext_core::EditorTab::Staged => Some((DiffTarget::Staged, None)),
        rext_core::EditorTab::Unstaged => Some((DiffTarget::Unstaged, None)),
        rext_core::EditorTab::Solo(p) => Some((DiffTarget::Solo, Some(p))),
        rext_core::EditorTab::Commit { sha, file } => Some((DiffTarget::Commit(sha), file)),
        rext_core::EditorTab::Stash { index, file } => Some((DiffTarget::Stash(index), file)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_col_roundtrips_multibyte() {
        assert_eq!(char_col_to_byte("aéx", 0), 0);
        assert_eq!(char_col_to_byte("aéx", 1), 1);
        assert_eq!(char_col_to_byte("aéx", 2), 3);
        assert_eq!(char_col_to_byte("aéx", 3), 4);
    }
}
