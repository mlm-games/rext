#![allow(non_snake_case)]
use repose_core::prelude::*;
use repose_ui::*;
use crate::session::SessionRef;

pub fn StatusBar(session: SessionRef, height: f32) -> View {
    let th = theme();
    let branch = session
        .git_head
        .borrow()
        .branch
        .clone()
        .or_else(|| {
            session
                .git_head
                .borrow()
                .short_sha
                .clone()
                .map(|s| format!(" detached@{s}"))
        })
        .unwrap_or_default();
    let git_dirty = session
        .git_entries
        .borrow()
        .iter()
        .map(|e| e.staged_add + e.unstaged_add + e.staged_del + e.unstaged_del)
        .sum::<usize>();
    let (title, dirty, msg, pos, lines, sel_len, can_undo, can_redo) = {        let ws = session.ws.borrow();
        let h = ws.active();
        (
            h.map(|x| x.buffer.title()).unwrap_or_default(),
            h.map(|x| x.buffer.dirty()).unwrap_or(false),
            ws.status.clone(),
            h.map(|x| x.head()).unwrap_or_default(),
            h.map(|x| x.buffer.len_lines()).unwrap_or(0),
            h.map(|x| {
                x.selections
                    .ranges(&x.buffer)
                    .into_iter()
                    .map(|(a, b)| b - a)
                    .sum()
            })
            .unwrap_or(0),
            h.map(|x| x.history.can_undo()).unwrap_or(false),
            h.map(|x| x.history.can_redo()).unwrap_or(false),
        )
    };

    Row(Modifier::new()
        .fill_max_width()
        .height(Dp(height))
        .background(th.surface_container)
        .padding(Dp(10.0))
        .align_items(AlignItems::CENTER)
        .gap(Dp(14.0)))
    .child([
        Text(format!("{}{}", title, if dirty { " ●" } else { "" }))
            .size(Sp(11.0))
            .color(th.on_surface),
        Text(msg).size(Sp(11.0)).color(th.on_surface_variant),
        // Keymap load errors (Zed keymap notification on partial load).
        {
            let notice = session.keymap_notice.get().clone();
            if notice.is_empty() {
                Box(Modifier::new())
            } else {
                let s = session.clone();
                Box(Modifier::new()
                    .padding(Dp(4.0))
                    .clip_rounded(Dp(4.0))
                    .on_click(move || s.open_keymap_file()))
                .child(
                    Text(format!("⚠ {notice}"))
                        .size(Sp(11.0))
                        .color(th.primary),
                )
            }
        },
        Spacer(),
        if sel_len > 0 {
            Text(format!("{sel_len} selected"))
                .size(Sp(11.0))
                .color(th.primary)
        } else {
            Text(format!("{lines} lines"))
                .size(Sp(11.0))
                .color(th.on_surface_variant)
        },
        Text(format!("Ln {}, Col {}", pos.row + 1, pos.column + 1))
            .size(Sp(11.0))
            .color(th.on_surface),
        Text(if can_undo { "↩" } else { " " }.to_string())
            .size(Sp(11.0))
            .color(if can_undo {
                th.on_surface_variant
            } else {
                th.surface_container
            }),
        Text(if can_redo { "↪" } else { " " }.to_string())
            .size(Sp(11.0))
            .color(if can_redo {
                th.on_surface_variant
            } else {
                th.surface_container
            }),
        Text(if *session.lsp_enabled.get() {
            "UTF-8 · LSP"
        } else {
            "UTF-8"
        }
        .to_string())
        .size(Sp(11.0))
        .color(if *session.lsp_enabled.get() {
            th.primary
        } else {
            th.on_surface_variant
        }),
        // Lathe branch indicator (click → Git panel).
        {
            let s = session.clone();
            let label = if branch.is_empty() {
                String::new()
            } else if git_dirty > 0 {
                format!("{branch} ●")
            } else {
                branch
            };
            if label.is_empty() {
                Box(Modifier::new())
            } else {
                Box(Modifier::new()
                    .padding(Dp(4.0))
                    .clip_rounded(Dp(4.0))
                    .on_click(move || {
                        s.git_panel_shown.set(true);
                        s.focus_git_panel(true);
                    }))
                .child(
                    Text(label)
                        .size(Sp(11.0))
                        .color(if git_dirty > 0 {
                            th.primary
                        } else {
                            th.on_surface_variant
                        }),
                )
            }
        },
    ])
}
