use std::cell::RefCell;
use std::rc::Rc;

use repose_core::prelude::*;
use repose_docking::*;
use repose_ui::*;

use crate::palette::CommandPalette;
use crate::panels;
use crate::session::SessionRef;
use crate::chrome::layout;

pub const PANEL_FILES: PanelId = 1;
pub const PANEL_EDITOR: PanelId = 2;
pub const PANEL_PROBLEMS: PanelId = 3;
pub const PANEL_TERMINAL: PanelId = 4;
pub const PANEL_SPLIT_DIFF: PanelId = 6;
pub const PANEL_GIT: PanelId = 7;

fn default_dock() -> DockState {
    let root = DockNode {
        id: 1,
        kind: DockKind::Split {
            dir: SplitDir::Horizontal,
            ratio: 0.20,
            a: Box::new(DockNode {
                id: 2,
                kind: DockKind::Tabs {
                    tabs: vec![PANEL_FILES, PANEL_GIT],
                    active: Some(PANEL_FILES),
                },
            }),
            b: Box::new(DockNode {
                id: 3,
                kind: DockKind::Split {
                    dir: SplitDir::Vertical,
                    ratio: 0.78,
                    a: Box::new(DockNode {
                        id: 4,
                        kind: DockKind::Tabs {
                            tabs: vec![PANEL_EDITOR, PANEL_SPLIT_DIFF],
                            active: Some(PANEL_EDITOR),
                        },
                    }),
                    b: Box::new(DockNode {
                        id: 5,
                        kind: DockKind::Tabs {
                            tabs: vec![PANEL_PROBLEMS, PANEL_TERMINAL],
                            active: Some(PANEL_TERMINAL),
                        },
                    }),
                },
            }),
        },
    };
    DockState::from_root(root, 99)
}

pub fn EditorShell(session: SessionRef) -> View {
    let th = theme();
    // showcase pattern: remember_with_key -> Rc<RefCell<DockState>>
    let dock = remember_with_key("rext:dock", || RefCell::new(default_dock()));
    // Palette "Diff: Split View" focuses the Diff tab (editor node id 4).
    if *session.diff_focus_requested.get() {
        session.diff_focus_requested.set(false);
        dock.borrow_mut().set_active(4, PANEL_SPLIT_DIFF);
    }
    // Lathe Ctrl+Shift+G / palette "Git: ...": left node id 2 switches
    // between the Git and Project tabs.
    let git_target = session.git_focus_requested.with(|v| v.clone());
    if let Some(git) = git_target {
        session.git_focus_requested.set(None);
        dock.borrow_mut().set_active(
            2,
            if git { PANEL_GIT } else { PANEL_FILES },
        );
    }

    let s_files = session.clone();
    let s_ed = session.clone();
    let sess_prob = session.clone();
    let sess_term = session.clone();
    let sess_diff = session.clone();
    let sess_git = session.clone();
    let panels = vec![
        DockPanel {
            id: PANEL_FILES,
            title: "Project".into(),
            icon: Some('\u{E2C7}'),
            content: Rc::new(move || panels::file_tree::FileTreePanel(s_files.clone())),
        },
        DockPanel {
            id: PANEL_GIT,
            title: "Git".into(),
            icon: Some('\u{E065}'),
            content: Rc::new(move || panels::git_panel::GitPanel(sess_git.clone())),
        },
        DockPanel {
            id: PANEL_EDITOR,
            title: "Editor".into(),
            icon: Some('\u{E3C9}'),
            content: Rc::new(move || panels::editor::EditorPanel(s_ed.clone())),
        },
        DockPanel {
            id: PANEL_PROBLEMS,
            title: "Problems".into(),
            icon: Some('\u{E002}'),
            content: Rc::new(move || panels::problems::ProblemsPanel(sess_prob.clone())),
        },
        DockPanel {
            id: PANEL_TERMINAL,
            title: "Terminal".into(),
            icon: Some('\u{E2C8}'),
            content: Rc::new(move || panels::terminal::TerminalPanel(sess_term.clone())),
        },
        DockPanel {
            id: PANEL_SPLIT_DIFF,
            title: "Diff".into(),
            icon: Some('\u{E043}'),
            content: Rc::new(move || panels::split_diff::SplitDiffPanel(sess_diff.clone())),
        },
    ];

    ZStack(Modifier::new().fill_max_size()).child((
        Column(Modifier::new().fill_max_size()).child((
            DockArea(
                "rext_dock",
                Modifier::new()
                    .fill_max_width()
                    .flex_grow(1.0)
                    .background(th.background),
                dock,
                panels,
                DockCallbacks::default(),
            ),
            Box(Modifier::new()
                .fill_max_width()
                .height(Dp(1.0))
                .background(th.outline_variant)),
            panels::status_bar::StatusBar(session.clone(), layout::STATUS_H),
        )),
        CommandPalette(session),
    ))
}
