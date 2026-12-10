//! Git panel (Lathe `GitPanel` Changes-tab shape, verbatim order):
//! repos strip omitted (single repo) / tab bar (Changes + History stub
//! hidden — Changes only) / changes header (View Diff + total stat / filter
//! + view-options + Stage All / Unstage All) / collapsible sections with
//! whole-section stage toggles (`StageIntent::for_section`: Staged→Unstage,
//! Unstaged→Stage, else toggle-with-status) / file rows (chevron, status
//! color, name, per-side diff stat, stage checkbox) / per-hunk rows under
//! expanded files (stage/unstage + discard) / footer (branch/head line,
//! push/pull/fetch, commit editor, Commit/Amend + sign-off/skip-hooks) /
//! stash UI (push All/Tracked/Staged + list with pop/apply/drop).
//!
//! Excluded (no AI part): commit-message generation, co-authors, safety-net
//! undo toast — errors go to the status bar.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use repose_core::prelude::*;
use repose_material::{Icon, Symbol};
use repose_ui::scroll::{ScrollArea, remember_scroll_state};
use repose_ui::textfield::{BasicTextField, TextFieldConfig, TextFieldState};
use repose_ui::*;

use crate::session::{GitGroup, GitSection, GitSort, SessionRef};
use crate::symbols::{
    CompactIconActionWithKey, MutedIcon, Symbols, labeled_toggle, tip_box, tip_box_mod,
};

#[derive(Clone)]
struct Row {
    kind: RowKind,
}

#[derive(Clone)]
enum RowKind {
    Header(GitSection),
    Empty(GitSection),
    File(PathBuf),
    DirHeader(PathBuf, usize),
    Hunk(PathBuf, usize),
}

fn section_title(s: GitSection) -> &'static str {
    match s {
        GitSection::Conflict => "Conflicts",
        GitSection::Staged => "Staged",
        GitSection::Unstaged => "Unstaged",
        GitSection::Tracked => "Tracked",
        GitSection::New => "Untracked",
    }
}

fn all_sections(group: GitGroup) -> Vec<GitSection> {
    match group {
        GitGroup::Staging => vec![
            GitSection::Conflict,
            GitSection::Staged,
            GitSection::Unstaged,
        ],
        _ => vec![GitSection::Conflict, GitSection::Tracked, GitSection::New],
    }
}

fn status_color(entry: &rext_core::git::GitEntry, th: &repose_core::Theme) -> Color {
    if entry.status.is_conflicted() {
        Color::from_rgb(220, 80, 80)
    } else if entry.status.is_created() {
        Color::from_rgb(90, 180, 110)
    } else if entry.status.is_modified() {
        Color::from_rgb(220, 170, 60)
    } else if entry.status.is_deleted() {
        th.on_surface_variant
    } else {
        Color::from_rgb(90, 180, 110)
    }
}

fn status_letter(entry: &rext_core::git::GitEntry) -> &'static str {
    use rext_core::git::{FileStatus, StatusCode};
    match entry.status {
        FileStatus::Untracked => "U",
        FileStatus::Ignored => "!",
        FileStatus::Unmerged(..) => "C",
        FileStatus::Tracked(t) => match (t.index_status, t.worktree_status) {
            (_, StatusCode::Modified) => "M",
            (StatusCode::Modified, _) => "M",
            (_, StatusCode::Added) => "A",
            (StatusCode::Added, _) => "A",
            (_, StatusCode::Deleted) => "D",
            (StatusCode::Deleted, _) => "D",
            (_, StatusCode::Renamed) => "R",
            (_, StatusCode::Copied) => "C",
            _ => "•",
        },
    }
}

fn in_section(e: &rext_core::git::GitEntry, s: GitSection, group: GitGroup) -> bool {
    let conflicted = e.status.is_conflicted();
    if s == GitSection::Conflict {
        return conflicted;
    }
    if conflicted {
        return false;
    }
    match group {
        GitGroup::Staging => match s {
            GitSection::Staged => e.staging.has_staged(),
            GitSection::Unstaged => e.staging.has_unstaged(),
            _ => false,
        },
        GitGroup::Status => match s {
            GitSection::New => e.status.is_created(),
            GitSection::Tracked => !e.status.is_created(),
            _ => false,
        },
        GitGroup::None => !matches!(s, GitSection::Staged | GitSection::Unstaged),
    }
}

fn stage_intent_for(s: GitSection) -> Option<bool> {
    match s {
        GitSection::Staged => Some(false),
        GitSection::Unstaged => Some(true),
        _ => None,
    }
}

fn build_rows(session: &SessionRef) -> Vec<Row> {
    let group = *session.git_group.get();
    let sort = *session.git_sort.get();
    let tree = *session.git_tree_view.get();
    let filter = session.git_filter.get().to_lowercase();
    let entries = session.git_entries.borrow();
    let collapsed = session.git_collapsed.borrow();
    let expanded = session.git_expanded.borrow();
    let mut rows = Vec::new();
    for section in all_sections(group) {
        let mut files: Vec<&rext_core::git::GitEntry> = entries
            .iter()
            .filter(|e| in_section(e, section, group))
            .filter(|e| {
                filter.is_empty()
                    || e.path
                        .display()
                        .to_string()
                        .to_lowercase()
                        .contains(&filter)
            })
            .collect();
        // Partially-staged files appear in both Staged and Unstaged (Lathe).
        match sort {
            GitSort::Path => files.sort_by(|a, b| a.path.cmp(&b.path)),
            GitSort::Name => files.sort_by(|a, b| {
                a.path
                    .file_name()
                    .cmp(&b.path.file_name())
                    .then_with(|| a.path.cmp(&b.path))
            }),
        }
        if files.is_empty() {
            if group == GitGroup::Staging
                && matches!(section, GitSection::Staged | GitSection::Unstaged)
            {
                rows.push(Row {
                    kind: RowKind::Header(section),
                });
                rows.push(Row {
                    kind: RowKind::Empty(section),
                });
            }
            continue;
        }
        rows.push(Row {
            kind: RowKind::Header(section),
        });
        if collapsed.contains(&section) {
            continue;
        }
        if tree && matches!(group, GitGroup::Staging | GitGroup::Status) {
            let mut dirs: Vec<PathBuf> = files
                .iter()
                .filter_map(|e| e.path.parent().map(|p| p.to_path_buf()))
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            dirs.sort();
            dirs.dedup();
            for d in dirs {
                rows.push(Row {
                    kind: RowKind::DirHeader(d.clone(), 0),
                });
                for f in files
                    .iter()
                    .filter(|e| e.path.parent() == Some(d.as_path()))
                {
                    rows.push(Row {
                        kind: RowKind::File(f.path.clone()),
                    });
                    push_hunks(&mut rows, &expanded, &f.path, session);
                }
            }
            for f in files.iter().filter(|e| {
                e.path
                    .parent()
                    .map(|p| p.as_os_str().is_empty())
                    .unwrap_or(true)
            }) {
                rows.push(Row {
                    kind: RowKind::File(f.path.clone()),
                });
                push_hunks(&mut rows, &expanded, &f.path, session);
            }
        } else {
            for f in files {
                rows.push(Row {
                    kind: RowKind::File(f.path.clone()),
                });
                push_hunks(&mut rows, &expanded, &f.path, session);
            }
        }
    }
    rows
}

fn push_hunks(
    rows: &mut Vec<Row>,
    expanded: &std::collections::HashSet<PathBuf>,
    path: &PathBuf,
    session: &SessionRef,
) {
    if !expanded.contains(path) {
        return;
    }
    let root = session.ws.borrow().root.clone();
    let Some(view) = rext_core::git::hunk_view(&root, path) else {
        return;
    };
    for (i, _) in view.hunks.hunks.iter().enumerate() {
        rows.push(Row {
            kind: RowKind::Hunk(path.clone(), i),
        });
    }
}

fn diff_stat_text(add: usize, del: usize) -> String {
    if add == 0 && del == 0 {
        String::new()
    } else {
        format!("+{add} −{del}")
    }
}

fn checkbox_icon(staged: Option<bool>) -> Symbol {
    match staged {
        Some(true) => Symbols::check_box,
        Some(false) => Symbols::check_box_outline_blank,
        None => Symbols::indeterminate_check_box,
    }
}

fn icon_btn(icon: Symbol, tip: &'static str, run: Rc<dyn Fn()>) -> View {
    CompactIconActionWithKey(format!("git_icon_{tip}"), icon, tip, move || run())
}

pub fn GitPanel(session: SessionRef) -> View {
    let th = theme();
    session.refresh_git();
    let head = session.git_head.borrow().clone();
    let entries = session.git_entries.borrow().clone();
    let has_repo = rext_core::git::open_repo(&session.ws.borrow().root).is_some();
    if !has_repo {
        return Column(
            Modifier::new()
                .fill_max_size()
                .background(th.surface_container_low)
                .padding(Dp(12.0))
                .gap(Dp(8.0)),
        )
        .child((
            Text("Not a git repository".to_string())
                .size(Sp(12.5))
                .color(th.on_surface),
            {
                let s = session.clone();
                CompactIconActionWithKey(
                    "git_init_repo",
                    Symbols::add,
                    "Initialize git repository here",
                    move || {
                        let root = s.ws.borrow().root.clone();
                        if std::process::Command::new("git")
                            .current_dir(&root)
                            .arg("init")
                            .output()
                            .is_ok()
                        {
                            s.refresh_git();
                            s.bump();
                        }
                    },
                )
            },
        ));
    }

    let total_add: usize = entries.iter().map(|e| e.staged_add + e.unstaged_add).sum();
    let total_del: usize = entries.iter().map(|e| e.staged_del + e.unstaged_del).sum();
    let rows = build_rows(&session);
    // Lathe View Diff acts on the selected entry: open its file first so
    // the split viewer shows the row the user picked, not the stale tab.
    let view_diff_path = session.git_selected.get().and_then(|i| {
        rows.get(i).and_then(|r| match &r.kind {
            RowKind::File(p) | RowKind::Hunk(p, _) => Some(p.clone()),
            _ => None,
        })
    });

    let s_diff = session.clone();
    let s_stage_all = session.clone();
    let s_unstage_all = session.clone();
    let group = *session.git_group.get();
    let sort = *session.git_sort.get();
    let tree = *session.git_tree_view.get();
    let filter = session.git_filter.get().clone();

    // Commit editor state (multiline).
    let tf = remember_with_key("rext:git_commit", || RefCell::new(TextFieldState::new()));
    let msg = session.git_commit_msg.get().clone();
    if tf.borrow().text != msg {
        tf.borrow_mut().text = msg.clone();
    }
    let s_commit_change = session.clone();
    let s_commit_btn = session.clone();
    let s_amend_btn = session.clone();
    let s_signoff = session.clone();
    let s_noverify = session.clone();

    let has_staged = entries.iter().any(|e| e.staging.has_staged());
    let has_tracked = entries.iter().any(|e| !e.status.is_created());
    let has_conflict = entries.iter().any(|e| e.status.is_conflicted());
    let can_commit = !msg.trim().is_empty()
        && (has_staged || has_tracked || *session.git_amend.get())
        && !has_conflict;
    let commit_title = if *session.git_amend.get() {
        if has_staged { "Amend" } else { "Amend Tracked" }
    } else if has_staged {
        "Commit"
    } else {
        "Commit Tracked"
    };

    let body: Vec<View> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| render_row(session.clone(), i, r))
        .collect();

    Column(
        Modifier::new()
            .fill_max_size()
            .background(th.surface_container_low),
    )
    .child((
        // Zed Changes/History tab bar.
        git_tab_bar(session.clone()),
        // Changes header: three compact rows (Lathe wraps its header too):
        // row 1 = View Diff + total stat left, Stage/Unstage All right;
        // row 2 = filter full width; row 3 = List/Tree, Path/Name,
        // Staging/Status/All toggles (own row so nothing clips).
        Column(
            Modifier::new()
                .fill_max_width()
                .padding(Dp(8.0))
                .gap(Dp(4.0)),
        )
        .child((
            Row(Modifier::new()
                .fill_max_width()
                .height(Dp(24.0))
                .gap(Dp(6.0))
                .align_items(AlignItems::CENTER))
            .child((
                {
                    let s = s_diff.clone();
                    tip_box(
                        "git_view_diff".to_string(),
                        "View diff (HEAD ↔ working copy)",
                        Box(Modifier::new().on_click(move || {
                            // Zed open_diff: solo tab for the selected file,
                            // else the full uncommitted tab.
                            if let Some(ref p) = view_diff_path {
                                s.open_diff_tab(rext_core::EditorTab::Solo(p.clone()));
                            } else {
                                s.open_split_diff();
                            }
                        }))
                        .child(
                            Row(Modifier::new().gap(Dp(4.0)).align_items(AlignItems::CENTER))
                                .child((
                                    MutedIcon(Symbols::difference, 15.0),
                                    Text(diff_stat_text(total_add, total_del))
                                        .size(Sp(11.0))
                                        .color(th.on_surface_variant),
                                )),
                        ),
                    )
                },
                Spacer(),
                {
                    let q = s_stage_all.clone();
                    CompactIconActionWithKey(
                        "git_stage_all",
                        Symbols::done_all,
                        "Stage all",
                        move || q.git_stage_all(),
                    )
                },
                {
                    let q = s_unstage_all.clone();
                    CompactIconActionWithKey(
                        "git_unstage_all",
                        Symbols::remove_done,
                        "Unstage all",
                        move || q.git_unstage_all(),
                    )
                },
            )),
            Row(Modifier::new()
                .fill_max_width()
                .height(Dp(26.0))
                .gap(Dp(6.0))
                .align_items(AlignItems::CENTER))
            .child({
                let s = session.clone();
                let ftf =
                    remember_with_key("rext:git_filter", || RefCell::new(TextFieldState::new()));
                if ftf.borrow().text != filter {
                    ftf.borrow_mut().text = filter.clone();
                }
                BasicTextField(
                    ftf,
                    Modifier::new().fill_max_width().height(Dp(24.0)),
                    "Filter…",
                    TextFieldConfig {
                        on_change: Some(Rc::new(move |t: String| {
                            s.git_filter.set(t);
                        })),
                        line_limits: repose_core::TextFieldLineLimits::SingleLine,
                        ..Default::default()
                    },
                )
            }),
            Row(Modifier::new()
                .fill_max_width()
                .height(Dp(26.0))
                .gap(Dp(6.0))
                .align_items(AlignItems::CENTER))
            .child(view_options_btn(session.clone(), group, sort, tree)),
        )),
        // Entries.
        ScrollArea(
            Modifier::new().fill_max_width().flex_grow(1.0),
            remember_scroll_state("rext:git"),
            if *session.git_history_open.get() {
                history_list(session.clone())
            } else if body.is_empty() {
                Column(Modifier::new().fill_max_width().padding(Dp(16.0))).child(
                    Text("No changes to commit".to_string())
                        .size(Sp(12.0))
                        .color(th.on_surface_variant),
                )
            } else {
                Column(Modifier::new().fill_max_width()).child(body)
            },
        ),
        // Footer (Zed render_footer order): branch line, commit editor,
        // commit row with Commit split-button + chevron menu.
        footer(
            session.clone(),
            head,
            tf,
            s_commit_change,
            s_commit_btn,
            s_amend_btn,
            s_signoff,
            s_noverify,
            can_commit,
            commit_title,
        ),
    ))
}

fn render_row(session: SessionRef, i: usize, row: Row) -> View {
    let th = theme();
    match row.kind {
        RowKind::Header(section) => {
            let collapsed = session.git_collapsed.borrow().contains(&section);
            let s = session.clone();
            let s_toggle = session.clone();
            let group = *session.git_group.get();
            let entries = session.git_entries.borrow().clone();
            let files: Vec<rext_core::git::GitEntry> = entries
                .into_iter()
                .filter(|e| in_section(e, section, group))
                .collect();
            let all_staged = !files.is_empty()
                && files
                    .iter()
                    .all(|e| e.staging == rext_core::git::StageStatus::Staged);
            let any_staged = files.iter().any(|e| e.staging.has_staged());
            let intent = stage_intent_for(section);
            Row(Modifier::new()
                .key(i as u64)
                .fill_max_width()
                .height(Dp(24.0))
                .padding(Dp(8.0))
                .gap(Dp(6.0))
                .align_items(AlignItems::CENTER)
                .on_click(move || {
                    let mut c = s.git_collapsed.borrow_mut();
                    if !c.remove(&section) {
                        c.insert(section);
                    }
                    s.bump();
                }))
            .child((
                Icon(if collapsed {
                    Symbols::chevron_right
                } else {
                    Symbols::expand_more
                })
                .size(Sp(13.0))
                .color(th.on_surface_variant),
                Text(format!("{} ({})", section_title(section), files.len()))
                    .size(Sp(11.0))
                    .color(th.on_surface_variant)
                    .single_line()
                    .overflow_clip()
                    .modifier(Modifier::new().flex_grow(1.0)),
                {
                    let paths: Vec<PathBuf> = files.iter().map(|e| e.path.clone()).collect();
                    let state = if intent == Some(false) {
                        Some(true)
                    } else if intent == Some(true) {
                        Some(false)
                    } else if all_staged {
                        Some(true)
                    } else if any_staged {
                        None
                    } else {
                        Some(false)
                    };
                    let goal = match (intent, all_staged, any_staged) {
                        (Some(g), _, _) => g,
                        (None, true, _) => false,
                        (None, false, _) => true,
                    };
                    Box(Modifier::new().size(Dp(18.0), Dp(18.0)).on_click(move || {
                        if goal {
                            s_toggle.git_op("stage", |r| rext_core::git::stage_paths(r, &paths));
                        } else {
                            s_toggle
                                .git_op("unstage", |r| rext_core::git::unstage_paths(r, &paths));
                        }
                    }))
                    .child(
                        Icon(checkbox_icon(state))
                            .size(Sp(14.0))
                            .color(th.on_surface_variant),
                    )
                },
            ))
        }
        RowKind::Empty(section) => {
            Row(Modifier::new()
                .fill_max_width()
                .padding_values(repose_core::PaddingValues {
                    left: Dp(30.0),
                    right: Dp(8.0),
                    top: Dp(4.0),
                    bottom: Dp(4.0),
                }))
            .child(
                Text(if section == GitSection::Staged {
                    "No staged changes".to_string()
                } else {
                    "No unstaged changes".to_string()
                })
                .size(Sp(11.0))
                .color(th.on_surface_variant),
            )
        }
        RowKind::DirHeader(dir, _) => Row(Modifier::new()
            .fill_max_width()
            .height(Dp(22.0))
            .padding(Dp(8.0))
            .gap(Dp(4.0))
            .align_items(AlignItems::CENTER))
        .child(
            Text(dir.display().to_string())
                .size(Sp(11.0))
                .color(th.on_surface_variant)
                .single_line()
                .overflow_clip(),
        ),
        RowKind::File(path) => file_row(session.clone(), i, path),
        RowKind::Hunk(path, idx) => hunk_row(session.clone(), i, path, idx),
    }
}

fn file_row(session: SessionRef, i: usize, path: PathBuf) -> View {
    let th = theme();
    let entry = session
        .git_entries
        .borrow()
        .iter()
        .find(|e| e.path == path)
        .cloned();
    let Some(e) = entry else {
        return Box(Modifier::new());
    };
    let group = *session.git_group.get();
    let section_stage: Option<bool> = None;
    let expanded = session.git_expanded.borrow().contains(&path);
    let selected = *session.git_selected.get() == Some(i);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let s_chev = session.clone();
    let s_toggle = session.clone();
    let s_discard = session.clone();
    let s_sel = session.clone();
    let p_chev = path.clone();
    let p_toggle = path.clone();
    let p_discard = path.clone();
    let (stat_add, stat_del) = if group == GitGroup::Staging {
        // Row shows the side it is rendered under; default to unstaged.
        (e.unstaged_add, e.unstaged_del)
    } else {
        (e.staged_add + e.unstaged_add, e.staged_del + e.unstaged_del)
    };
    let staged_state = match e.staging {
        rext_core::git::StageStatus::Staged => Some(true),
        rext_core::git::StageStatus::Unstaged => Some(false),
        rext_core::git::StageStatus::PartiallyStaged => None,
    };
    let _ = section_stage;
    Row(Modifier::new()
        .key(i as u64)
        .fill_max_width()
        .height(Dp(26.0))
        .padding(Dp(8.0))
        .gap(Dp(6.0))
        .align_items(AlignItems::CENTER)
        .background(if selected {
            th.secondary_container
        } else {
            Color::TRANSPARENT
        })
        .on_click(move || {
            s_sel.git_selected.set(Some(i));
            // Zed open_diff: reveal the file's diff tab (scrolls to its
            // first hunk) instead of opening the raw file.
            s_sel.open_diff_tab(rext_core::EditorTab::Solo(path.clone()));
        }))
    .child((
        {
            Box(Modifier::new().size(Dp(16.0), Dp(16.0)).on_click(move || {
                let mut ex = s_chev.git_expanded.borrow_mut();
                if !ex.remove(&p_chev) {
                    ex.insert(p_chev.clone());
                }
                s_chev.bump();
            }))
            .child(
                Icon(if expanded {
                    Symbols::expand_more
                } else {
                    Symbols::chevron_right
                })
                .size(Sp(13.0))
                .color(th.on_surface_variant),
            )
        },
        Text(status_letter(&e).to_string())
            .size(Sp(11.0))
            .color(status_color(&e, &th)),
        Column(
            Modifier::new()
                .flex_grow(1.0)
                .overflow(repose_core::Overflow::Clip),
        )
        .child((Text(format!("{name}  {parent}"))
            .size(Sp(12.0))
            .color(if e.status.is_deleted() {
                th.on_surface_variant
            } else {
                th.on_surface
            })
            .single_line()
            .overflow_clip(),)),
        Text(diff_stat_text(stat_add, stat_del))
            .size(Sp(10.5))
            .color(th.on_surface_variant)
            .single_line(),
        Box(Modifier::new().size(Dp(18.0), Dp(18.0)).on_click(move || {
            let stage = match e.staging {
                rext_core::git::StageStatus::Staged => false,
                rext_core::git::StageStatus::Unstaged => true,
                rext_core::git::StageStatus::PartiallyStaged => true,
            };
            s_toggle.git_toggle_file(&p_toggle, stage);
        }))
        .child(
            Icon(checkbox_icon(staged_state))
                .size(Sp(14.0))
                .color(th.on_surface_variant),
        ),
        icon_btn(
            Symbols::delete,
            "Discard file changes",
            Rc::new(move || s_discard.git_discard_file(&p_discard)),
        ),
    ))
}

fn hunk_row(session: SessionRef, i: usize, path: PathBuf, idx: usize) -> View {
    let th = theme();
    let root = session.ws.borrow().root.clone();
    let Some(view) = rext_core::git::hunk_view(&root, &path) else {
        return Box(Modifier::new());
    };
    let Some(h) = view.hunks.hunks.get(idx).cloned() else {
        return Box(Modifier::new());
    };
    let staged = view.staged.get(idx).copied().unwrap_or(false);
    let start = h.buffer_rows.start + 1;
    let end = h.buffer_rows.end.max(h.buffer_rows.start + 1);
    let label = if h.buffer_rows.is_empty() {
        format!("Line {start} (deleted)")
    } else if start == end {
        format!("Line {start}")
    } else {
        format!("Lines {start}–{end}")
    };
    let s_toggle = session.clone();
    let s_discard = session.clone();
    let p_t = path.clone();
    let p_d = path.clone();
    Row(Modifier::new()
        .key(i as u64)
        .fill_max_width()
        .height(Dp(24.0))
        .padding(Dp(8.0))
        .gap(Dp(8.0))
        .align_items(AlignItems::CENTER))
    .child((
        Box(Modifier::new().width(Dp(28.0))),
        Icon(Symbols::hash).size(Sp(12.0)).color(if staged {
            th.primary
        } else {
            th.on_surface_variant
        }),
        Text(label)
            .size(Sp(11.0))
            .color(th.on_surface_variant)
            .single_line()
            .overflow_clip()
            .modifier(Modifier::new().flex_grow(1.0)),
        {
            let s = s_toggle.clone();
            CompactIconActionWithKey(
                format!("git_hunk_toggle_{i}"),
                if staged {
                    Symbols::remove_done
                } else {
                    Symbols::done_all
                },
                if staged { "Unstage hunk" } else { "Stage hunk" },
                move || s.git_toggle_hunk(&p_t, idx, !staged),
            )
        },
        {
            let s = s_discard.clone();
            CompactIconActionWithKey(
                format!("git_hunk_discard_{i}"),
                Symbols::restore,
                "Discard hunk",
                move || s.git_discard_hunk(&p_d, idx),
            )
        },
    ))
}

fn view_options_btn(session: SessionRef, group: GitGroup, sort: GitSort, tree: bool) -> View {
    let s = session.clone();
    Row(Modifier::new().gap(Dp(2.0)).align_items(AlignItems::CENTER)).child((
        {
            let s = s.clone();
            CompactIconActionWithKey(
                "git_view_tree",
                Symbols::account_tree,
                if tree {
                    "Tree view (on)"
                } else {
                    "Tree view (off)"
                },
                move || {
                    s.git_tree_view.update(|v| *v = !*v);
                    s.bump();
                },
            )
        },
        {
            let s = s.clone();
            let (icon, tip) = match sort {
                GitSort::Path => (Symbols::filter_list, "Sort: path"),
                GitSort::Name => (Symbols::sort_by_alpha, "Sort: name"),
            };
            CompactIconActionWithKey("git_view_sort", icon, tip, move || {
                s.git_sort.set(if *s.git_sort.get() == GitSort::Path {
                    GitSort::Name
                } else {
                    GitSort::Path
                });
                s.bump();
            })
        },
        {
            let s = s.clone();
            let (icon, tip) = match group {
                GitGroup::Staging => (Symbols::swap_vert, "Group: staged / unstaged"),
                GitGroup::Status => (Symbols::list, "Group: status"),
                GitGroup::None => (Symbols::menu, "Group: all"),
            };
            CompactIconActionWithKey("git_view_group", icon, tip, move || {
                s.git_group.set(match *s.git_group.get() {
                    GitGroup::Staging => GitGroup::Status,
                    GitGroup::Status => GitGroup::None,
                    GitGroup::None => GitGroup::Staging,
                });
                s.bump();
            })
        },
    ))
}

/// Zed remote split-button: state label left (Fetch / Push ↑N / Pull ↓N /
/// Publish), chevron opens the Fetch / Pull / Push / Publish / Force-push
/// dropup (Zed `render_git_action_menu`, anchored top-right of the button).
/// The branch name has flex_grow so the button pins right (Zed
/// `justify_between` + `flex_shrink_0`).
fn remote_split_button(
    session: SessionRef,
    kind: String,
    label: String,
    tip: String,
    busy: bool,
) -> View {
    let th = theme();
    let open = *session.git_remote_menu_open.get();
    let s_main = session.clone();
    let s_chev = session.clone();
    let s_menu = session.clone();
    let kind_main = kind.clone();
    Column(Modifier::new().flex_shrink(0.0)).child((
        // Zed TopRight anchor: menu opens above the button.
        if open {
            remote_dropup(s_menu)
        } else {
            Box(Modifier::new())
        },
        Row(Modifier::new().gap(Dp(0.0)).align_items(AlignItems::CENTER)).child((
            tip_box(
                "git_remote_main".to_string(),
                tip,
                Box(Modifier::new()
                    .padding(Dp(6.0))
                    .clip_rounded(Dp(6.0))
                    .background(if busy {
                        th.surface_container_high
                    } else {
                        th.primary
                    })
                    .on_click(move || {
                        if !busy {
                            let op = match kind_main.as_str() {
                                "push" => "push",
                                "pull" => "pull",
                                "publish" => "publish",
                                _ => "fetch",
                            };
                            s_main.git_remote(op);
                        }
                    }))
                .child(
                    Text(if busy {
                        "Syncing…".to_string()
                    } else {
                        label
                    })
                    .size(Sp(11.5))
                    .color(if busy {
                        th.on_surface_variant
                    } else {
                        th.on_primary
                    }),
                ),
            ),
            tip_box(
                "git_remote_menu".to_string(),
                "Remote actions (Fetch / Pull / Push / Force push)",
                Box(Modifier::new()
                    .padding(Dp(6.0))
                    .clip_rounded(Dp(6.0))
                    .on_click(move || {
                        s_chev.git_remote_menu_open.update(|v| *v = !*v);
                        s_chev.bump();
                    }))
                .child(
                    Icon(if open {
                        Symbols::expand_less
                    } else {
                        Symbols::expand_more
                    })
                    .size(Sp(14.0))
                    .color(th.on_surface_variant),
                ),
            ),
        )),
    ))
}

/// Zed `render_git_action_menu` items, dropup above the button.
fn remote_dropup(session: SessionRef) -> View {
    let th = theme();
    let items: Vec<(&str, &str, &str)> = vec![
        ("Fetch", "Fetch updates from remote (git fetch)", "fetch"),
        ("Pull", "Pull (git pull)", "pull"),
        ("Push", "Push committed changes (git push)", "push"),
        (
            "Publish",
            "Publish branch (git push --set-upstream)",
            "publish",
        ),
        (
            "Force push",
            "Force push (--force-with-lease)",
            "force-push",
        ),
    ];
    Column(
        Modifier::new()
            .clip_rounded(Dp(6.0))
            .background(th.surface_container_high)
            .padding(Dp(4.0))
            .gap(Dp(2.0)),
    )
    .child(
        items
            .into_iter()
            .map(|(label, tip, op)| {
                let s = session.clone();
                let op = op.to_string();
                tip_box(
                    format!("git_remote_{op}"),
                    tip.to_string(),
                    Box(Modifier::new()
                        .fill_max_width()
                        .padding(Dp(6.0))
                        .clip_rounded(Dp(4.0))
                        .on_click(move || {
                            s.git_remote_menu_open.set(false);
                            s.git_remote(&op);
                        }))
                    .child(Text(label.to_string()).size(Sp(11.5)).color(th.on_surface)),
                )
            })
            .collect::<Vec<View>>(),
    )
}

#[allow(clippy::too_many_arguments)]
fn footer(
    session: SessionRef,
    head: rext_core::git::HeadInfo,
    tf: Rc<RefCell<TextFieldState>>,
    s_change: SessionRef,
    s_commit: SessionRef,
    s_amend: SessionRef,
    s_signoff: SessionRef,
    s_noverify: SessionRef,
    can_commit: bool,
    commit_title: &str,
) -> View {
    let th = theme();
    let branch = head
        .branch
        .clone()
        .unwrap_or_else(|| "(no branch)".to_string());
    let busy = *session.git_remote_busy.get();
    let amend = *session.git_amend.get();
    let s_amend_toggle = s_amend.clone();
    let head_msg = head.message.clone().unwrap_or_default();

    // Zed PanelRepoFooter: branch icon + name left, single remote
    // split-button pinned right (Fetch when synced, Push ↑N when ahead,
    // Pull ↓N when behind, Publish with no upstream; chevron opens the
    // Fetch/Pull/Push/Force-push dropup).
    let remote_kind = if head.upstream.is_none() {
        "publish"
    } else if head.behind > 0 {
        "pull"
    } else if head.ahead > 0 {
        "push"
    } else {
        "fetch"
    };
    let remote_label = match remote_kind {
        "push" => format!("Push ↑{}", head.ahead),
        "pull" => format!("Pull ↓{}", head.behind),
        "publish" => "Publish".to_string(),
        _ => "Fetch".to_string(),
    };
    let remote_tip = match remote_kind {
        "push" => "Push committed changes to remote (git push)",
        "pull" => "Pull (git pull)",
        "publish" => "Publish branch to remote (git push --set-upstream)",
        _ => "Fetch updates from remote (git fetch)",
    };
    Column(
        Modifier::new()
            .fill_max_width()
            .padding(Dp(8.0))
            .gap(Dp(6.0))
            .background(th.surface_container),
    )
    .child((
        Row(Modifier::new()
            .fill_max_width()
            .gap(Dp(6.0))
            .align_items(AlignItems::CENTER))
        .child((
            MutedIcon(Symbols::branch, 13.0),
            tip_box_mod(
                format!("git_head_{branch}"),
                format!(
                    "{branch} {sha} ↑{ahead} ↓{behind}\n{msg}",
                    sha = head.short_sha.clone().unwrap_or_default(),
                    ahead = head.ahead,
                    behind = head.behind,
                    msg = head.message.clone().unwrap_or_default()
                ),
                Modifier::new().flex_grow(1.0).align_self(AlignSelf::CENTER),
                Text(branch.clone())
                    .size(Sp(11.0))
                    .color(th.on_surface_variant)
                    .single_line()
                    .overflow_clip(),
            ),
            remote_split_button(
                session.clone(),
                remote_kind.to_string(),
                remote_label,
                remote_tip.to_string(),
                busy,
            ),
        )),
        BasicTextField(
            tf,
            Modifier::new().fill_max_width().height(Dp(64.0)),
            "Commit message…",
            TextFieldConfig {
                on_change: Some(Rc::new(move |t: String| {
                    s_change.git_commit_msg.set(t);
                })),
                line_limits: repose_core::TextFieldLineLimits::MultiLine {
                    min_height_in_lines: 2,
                    max_height_in_lines: 6,
                },
                ..Default::default()
            },
        ),
        // Zed commit-footer: Commit split-button left, chevron opens the
        // Amend / Sign-off / Skip-hooks menu (inline expandable row).
        Row(Modifier::new()
            .fill_max_width()
            .gap(Dp(6.0))
            .align_items(AlignItems::CENTER))
        .child((Spacer(), {
            let label = commit_title.to_string();
            Row(Modifier::new().gap(Dp(0.0)).align_items(AlignItems::CENTER)).child((
                Box(Modifier::new()
                    .padding(Dp(6.0))
                    .clip_rounded(Dp(6.0))
                    .background(if can_commit {
                        th.primary
                    } else {
                        th.surface_container_high
                    })
                    .on_click(move || {
                        s_commit.git_commit();
                    }))
                .child(Text(label).size(Sp(11.5)).color(if can_commit {
                    th.on_primary
                } else {
                    th.on_surface_variant
                })),
                {
                    let s = session.clone();
                    tip_box(
                        "git_commit_options".to_string(),
                        "Commit options (Amend / Sign-off / Skip hooks)",
                        Box(Modifier::new()
                            .padding(Dp(6.0))
                            .clip_rounded(Dp(6.0))
                            .on_click(move || {
                                s.git_commit_menu_open.update(|v| *v = !*v);
                                s.bump();
                            }))
                        .child(
                            Icon(if *session.git_commit_menu_open.get() {
                                Symbols::expand_less
                            } else {
                                Symbols::expand_more
                            })
                            .size(Sp(14.0))
                            .color(th.on_surface_variant),
                        ),
                    )
                },
            ))
        })),
        // Commit options menu (Zed render_git_commit_menu): Amend (loads
        // HEAD message on first enable), Sign-off, Skip hooks.
        if *session.git_commit_menu_open.get() {
            commit_options_menu(
                session.clone(),
                s_amend_toggle.clone(),
                s_signoff.clone(),
                s_noverify.clone(),
                amend,
                head_msg.clone(),
            )
        } else {
            Box(Modifier::new())
        },
        // Amend pending banner (Zed render_pending_amend).
        if amend {
            Text("Amending HEAD — second Commit performs the amend".to_string())
                .size(Sp(10.5))
                .color(th.on_surface_variant)
        } else {
            Box(Modifier::new())
        },
    ))
}

/// Zed `render_git_commit_menu`: checkable Amend / Sign-off / Skip-hooks rows.
fn commit_options_menu(
    session: SessionRef,
    s_amend_toggle: SessionRef,
    s_signoff: SessionRef,
    s_noverify: SessionRef,
    amend: bool,
    head_msg: String,
) -> View {
    let th = theme();
    let signoff = *session.git_signoff.get();
    let noverify = *session.git_skip_hooks.get();
    Column(
        Modifier::new()
            .fill_max_width()
            .clip_rounded(Dp(6.0))
            .background(th.surface_container_high)
            .padding(Dp(4.0))
            .gap(Dp(2.0)),
    )
    .child((
        labeled_toggle(
            Some(amend),
            "Amend",
            "Amend HEAD with staged changes (loads HEAD message on first enable)",
            {
                let s = s_amend_toggle.clone();
                Rc::new(move || {
                    let on = *s.git_amend.get();
                    s.git_amend.set(!on);
                    if !on {
                        s.git_commit_msg.set(head_msg.clone());
                    }
                    s.bump();
                })
            },
        ),
        labeled_toggle(Some(signoff), "Sign-off", "Add Signed-off-by trailer", {
            let s = s_signoff.clone();
            Rc::new(move || {
                s.git_signoff.update(|v| *v = !*v);
                s.bump();
            })
        }),
        labeled_toggle(
            Some(noverify),
            "Skip hooks",
            "Skip pre-commit hooks (--no-verify)",
            {
                let s = s_noverify.clone();
                Rc::new(move || {
                    s.git_skip_hooks.update(|v| *v = !*v);
                    s.bump();
                })
            },
        ),
    ))
}

/// Zed GitPanel Changes/History tabs: full-width halves, inactive dimmed
/// with a bottom border, separated by a vertical divider.
fn git_tab_bar(session: SessionRef) -> View {
    let th = theme();
    let history = *session.git_history_open.get();
    let half = |label: &'static str, active: bool, on_click: Rc<dyn Fn()>| {
        Column(
            Modifier::new()
                .flex_grow(1.0)
                .fill_max_height()
                .background(if active {
                    th.surface_container_low
                } else {
                    th.surface_container_low.with_alpha_f32(0.6)
                })
                .on_click(move || on_click()),
        )
        .child((
            Box(Modifier::new()
                .fill_max_width()
                .flex_grow(1.0)
                .align_items(AlignItems::CENTER)
                .justify_content(JustifyContent::CENTER))
            .child(Text(label.to_string()).size(Sp(12.0)).color(if active {
                th.on_surface
            } else {
                th.on_surface_variant
            })),
            Box(Modifier::new()
                .fill_max_width()
                .height(Dp(1.0))
                .background(if active {
                    Color::TRANSPARENT
                } else {
                    th.outline_variant
                })),
        ))
    };
    let s_changes = session.clone();
    let s_history = session.clone();
    Row(Modifier::new()
        .fill_max_width()
        .height(Dp(32.0))
        .background(th.surface_container))
    .child((
        half(
            "Changes",
            !history,
            Rc::new(move || {
                s_changes.git_history_open.set(false);
                s_changes.bump();
            }),
        ),
        Box(Modifier::new()
            .width(Dp(1.0))
            .fill_max_height()
            .background(th.outline_variant)),
        half(
            "History",
            history,
            Rc::new(move || {
                s_history.git_history_open.set(true);
                s_history.git_history_refresh();
                s_history.bump();
            }),
        ),
    ))
}

/// Zed History tab: commit rows, click opens the commit changeview tab.
fn history_list(session: SessionRef) -> View {
    let th = theme();
    let commits = session.git_history.borrow().clone();
    if commits.is_empty() {
        return Column(Modifier::new().fill_max_width().padding(Dp(16.0))).child(
            Text("No commits yet.".to_string())
                .size(Sp(12.0))
                .color(th.on_surface_variant),
        );
    }
    let rows: Vec<View> = commits
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            let s = session.clone();
            let sha = c.sha.clone();
            Row(Modifier::new()
                .key(i as u64)
                .fill_max_width()
                .padding(Dp(8.0))
                .gap(Dp(8.0))
                .align_items(AlignItems::CENTER)
                .on_click(move || {
                    s.open_diff_tab(rext_core::EditorTab::Commit {
                        sha: sha.clone(),
                        file: None,
                    });
                }))
            .child((
                Text(c.short_sha.clone()).size(Sp(11.0)).color(th.primary),
                Column(Modifier::new().flex_grow(1.0)).child((
                    Text(c.subject.clone()).size(Sp(11.5)).color(th.on_surface),
                    Text(format!(
                        "{} · {}",
                        c.author,
                        c.message.lines().nth(1).unwrap_or("").trim()
                    ))
                    .size(Sp(10.5))
                    .color(th.on_surface_variant),
                )),
            ))
        })
        .collect();
    Column(Modifier::new().fill_max_width()).child(rows)
}
