#![allow(non_snake_case)]

use std::cell::RefCell;
use std::rc::Rc;

use repose_canvas::{Canvas, DrawScope};
use repose_core::prelude::*;
use repose_material::{Icon, material_symbols};
use repose_ui::*;

use crate::chrome::{layout::*, zed_chrome};
use crate::metrics_cache::CODE_FAMILY;
use crate::session::SessionRef;
use crate::term_grid::{DEFAULT_BG, DEFAULT_FG, PALETTE, SharedGrid, ansi256, new_shared_grid};
use crate::term_pty::PtySession;
use rext_core::ResolvedTask;

/// Measured advance of one monospace cell in px. Single source of truth for
/// grid sizing (cols/rows), paint stepping, and cursor placement — replaces
/// the old `FONT_PX * 0.6` guess, which mismatched the real JetBrains Mono
/// advance and produced the uneven letter gaps.
fn cell_advance() -> f32 {
    use std::sync::OnceLock;
    static ADV: OnceLock<f32> = OnceLock::new();
    *ADV.get_or_init(|| {
        let m = repose_text::metrics_for_textfield(
            "MMMMMMMMMM",
            FONT_PX,
            CODE_FAMILY,
            400,
            0,
            0.0,
            None,
        );
        let total = m.positions.last().copied().unwrap_or(FONT_PX * 6.0);
        (total / 10.0).max(1.0)
    })
}

material_symbols! {
    terminal: '\u{EB8E}',
    add: '\u{E145}',
    close: '\u{E5CD}',
}

fn hex_color(hex: u32) -> Color {
    Color::from_rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

/// SGR faint (SGR 2): dim toward the terminal background.
fn dim_color(c: Color) -> Color {
    let bg = hex_color(DEFAULT_BG);
    c.composite_over(bg).composite_over(bg)
}

struct TermTab {
    session: Option<PtySession>,
    grid: SharedGrid,
    scroll: f32,
    title: String,
    dead: bool,
}

fn spawn_tab(cwd: std::path::PathBuf, cols: u16, rows: u16) -> TermTab {
    let grid = new_shared_grid(cols as usize, rows as usize);
    match PtySession::spawn(grid.clone(), cwd, cols, rows, None) {
        Ok(s) => {
            let title = s.title.lock().map(|t| t.clone()).unwrap_or_default();
            TermTab {
                session: Some(s),
                grid,
                scroll: 0.0,
                title,
                dead: false,
            }
        }
        Err(e) => {
            log::error!("pty spawn: {e:?}");
            TermTab {
                session: None,
                grid,
                scroll: 0.0,
                title: format!("spawn failed: {e}"),
                dead: true,
            }
        }
    }
}

fn spawn_task_tab(task: &ResolvedTask, cols: u16, rows: u16) -> TermTab {
    let grid = new_shared_grid(cols as usize, rows as usize);
    match PtySession::spawn_task(grid.clone(), task, cols, rows) {
        Ok(s) => TermTab {
            session: Some(s),
            grid,
            scroll: 0.0,
            title: task.resolved_label.clone(),
            dead: false,
        },
        Err(e) => {
            log::error!("task spawn: {e:?}");
            TermTab {
                session: None,
                grid,
                scroll: 0.0,
                title: format!("task failed: {e}"),
                dead: true,
            }
        }
    }
}

pub fn TerminalPanel(session: SessionRef) -> View {
    let chrome = zed_chrome();
    let th = theme();
    let cwd = session.ws.borrow().root.clone();

    let tabs: Rc<RefCell<Vec<TermTab>>> =
        remember_with_key("rext:term_tabs", || RefCell::new(Vec::new()));
    let active: Rc<RefCell<usize>> = remember_with_key("rext:term_active", || RefCell::new(0usize));

    if tabs.borrow().is_empty() {
        tabs.borrow_mut().push(spawn_tab(cwd.clone(), 80, 24));
    }

    let queued: Vec<ResolvedTask> = session.pending_spawns.borrow_mut().drain(..).collect();
    if !queued.is_empty() {
        let mut ts = tabs.borrow_mut();
        let mut a = active.borrow_mut();
        for task in queued {
            ts.push(spawn_task_tab(&task, 80, 24));
            *a = ts.len() - 1;
        }
    }

    {
        let mut ts = tabs.borrow_mut();
        let mut a = active.borrow_mut();
        if *a >= ts.len() {
            *a = ts.len().saturating_sub(1);
        }
        for t in ts.iter_mut() {
            if t.session.as_ref().is_some_and(|s| !s.is_alive()) && !t.dead {
                t.dead = true;
                t.title = format!("{} (exited)", t.title);
            }
        }
    }

    let tab_count = tabs.borrow().len();
    let ai = *active.borrow();

    let mut header_items: Vec<View> = Vec::with_capacity(tab_count + 2);
    for (i, t) in tabs.borrow().iter().enumerate() {
        let is_active = i == ai;
        let a2 = active.clone();
        let tabs_close = tabs.clone();
        let title = if t.title.len() > 18 {
            t.title.chars().take(18).collect::<String>()
        } else {
            t.title.clone()
        };
        header_items.push(
            Row(Modifier::new()
                .key(i as u64)
                .height(Dp(24.0))
                .padding(Dp(8.0))
                .gap(Dp(6.0))
                .align_items(AlignItems::CENTER)
                .background(if is_active {
                    th.surface_container_high
                } else {
                    Color::TRANSPARENT
                })
                .clip_rounded(Dp(4.0))
                .on_click(move || {
                    *a2.borrow_mut() = i;
                    repose_core::request_frame();
                }))
            .child((
                Text(title).size(Sp(11.0)).color(if is_active {
                    th.on_surface
                } else {
                    th.on_surface_variant
                }),
                Box(Modifier::new().size(Dp(14.0), Dp(14.0)).on_click(move || {
                    let mut ts = tabs_close.borrow_mut();
                    if let Some(t) = ts.get(i) {
                        if let Some(s) = &t.session {
                            s.kill();
                        }
                    }
                    if ts.len() > 1 {
                        ts.remove(i);
                    }
                    repose_core::request_frame();
                }))
                .child(
                    Icon(Symbols::close)
                        .size(Sp(11.0))
                        .color(th.on_surface_variant),
                ),
            )),
        );
    }
    {
        let tabs_new = tabs.clone();
        let cwd_new = cwd.clone();
        header_items.push(
            Box(Modifier::new().size(Dp(24.0), Dp(24.0)).on_click(move || {
                tabs_new
                    .borrow_mut()
                    .push(spawn_tab(cwd_new.clone(), 80, 24));
                repose_core::request_frame();
            }))
            .child(
                Icon(Symbols::add)
                    .size(Sp(14.0))
                    .color(th.on_surface_variant),
            ),
        );
    }

    let header = Row(Modifier::new()
        .fill_max_width()
        .height(Dp(28.0))
        .padding(Dp(6.0))
        .gap(Dp(4.0))
        .align_items(AlignItems::CENTER)
        .background(th.surface_container))
    .child((
        Icon(Symbols::terminal)
            .size(Sp(13.0))
            .color(th.on_surface_variant),
        header_items,
        Spacer(),
        Text(cwd.display().to_string())
            .size(Sp(10.0))
            .color(th.on_surface_variant),
    ));

    let body = {
        let t = tabs.borrow();
        let Some(tab) = t.get(ai) else {
            return Column(Modifier::new().fill_max_size()).child((header,));
        };
        if tab.session.is_none() {
            let msg = tab.title.clone();
            Column(
                Modifier::new()
                    .fill_max_size()
                    .background(hex_color(DEFAULT_BG))
                    .padding(Dp(12.0)),
            )
            .child(
                Text(format!("Terminal unavailable on this platform ({msg})"))
                    .size(Sp(12.0))
                    .color(hex_color(DEFAULT_FG)),
            )
        } else {
            drop(t);
            term_canvas(tabs.clone(), ai, chrome.text)
        }
    };

    Column(Modifier::new().fill_max_size()).child((header, body))
}

fn term_canvas(tabs: Rc<RefCell<Vec<TermTab>>>, ai: usize, _text: Color) -> View {
    let grid: SharedGrid = tabs.borrow().get(ai).map(|t| t.grid.clone()).unwrap();
    let tabs_key = tabs.clone();
    let tabs_scroll = tabs.clone();
    let tabs_input = tabs.clone();
    let tabs_resize = tabs.clone();
    let tabs_down = tabs.clone();
    let tabs_move = tabs.clone();
    let tabs_up = tabs.clone();
    // Drag-select anchor state lives in compose memory (like editor drag).
    let selecting: Rc<std::cell::Cell<bool>> =
        remember_with_key("rext:term_selecting", || std::cell::Cell::new(false));
    // App-drag in progress (press forwarded to pty): moves keep forwarding.
    let app_drag: Rc<std::cell::Cell<bool>> =
        remember_with_key("rext:term_appdrag", || std::cell::Cell::new(false));
    // Last pointer position (canvas px) for wheel events, which carry no
    // position of their own.
    let last_pos: Rc<std::cell::Cell<(f32, f32)>> =
        remember_with_key("rext:term_lastpos", || std::cell::Cell::new((0.0, 0.0)));

    // Viewport cell hit-test shared by down/move (plain paint row/col;
    // paint maps row_idx directly, so no scroll offset here).
    let hit_cell = Rc::new(move |x: f32, y: f32| -> (usize, usize) {
        let adv = cell_advance();
        let col = ((x - TEXT_PAD) / adv).floor().max(0.0) as usize;
        let row = (y / LINE_H).floor().max(0.0) as usize;
        (row, col)
    });

    Canvas(
        Modifier::new()
            .fill_max_size()
            .background(hex_color(DEFAULT_BG))
            .focusable(true)
            .cursor(repose_core::CursorIcon::Text)
            .on_pointer_down({
                let hit = hit_cell.clone();
                let sel = selecting.clone();
                let drag = app_drag.clone();
                move |ev: PointerEvent| {
                    let btn = match ev.event {
                        PointerEventKind::Down(PointerButton::Primary) => 0u8,
                        PointerEventKind::Down(PointerButton::Secondary) => 2u8,
                        PointerEventKind::Down(PointerButton::Tertiary) => 1u8,
                        _ => return,
                    };
                    let (row, col) = hit(ev.position.x, ev.position.y);
                    // App mouse reporting (opencode et al.): forward unless
                    // Shift forces a local selection (xterm convention,
                    // left button only).
                    if btn == 0 && ev.modifiers.shift {
                        // Shift+left: extend local selection, never forward.
                    } else if mouse_forward(&tabs_down, ai, row, col, btn, false, false) {
                        if btn == 0 {
                            drag.set(true);
                        }
                        ev.consume();
                        return;
                    }
                    if btn != 0 {
                        return;
                    }
                    if ev.modifiers.shift {
                        // Shift+left with reporting on but forward declined
                        // (or reporting off): extend local selection.
                        if let Some(t) = tabs_down.borrow().get(ai) {
                            if let Ok(mut g) = t.grid.lock() {
                                g.select_to(row, col);
                            }
                        }
                        sel.set(true);
                        ev.consume();
                        return;
                    }
                    drag.set(false);
                    sel.set(true);
                    if let Some(t) = tabs_down.borrow().get(ai) {
                        if let Ok(mut g) = t.grid.lock() {
                            if !ev.modifiers.shift {
                                g.clear_selection();
                            }
                            g.select_to(row, col);
                        }
                    }
                    ev.consume();
                }
            })
            .on_pointer_move({
                let hit = hit_cell.clone();
                let sel = selecting.clone();
                let drag = app_drag.clone();
                let pos = last_pos.clone();
                move |ev: PointerEvent| {
                    pos.set((ev.position.x, ev.position.y));
                    let (row, col) = hit(ev.position.x, ev.position.y);
                    // App drag in progress (press was forwarded): moves keep
                    // forwarding (button-held only — hover never reports).
                    if drag.get()
                        && mouse_forward(&tabs_move, ai, row, col, 32, false, ev.modifiers.shift)
                    {
                        return;
                    }
                    if !sel.get() {
                        return;
                    }
                    if let Some(t) = tabs_move.borrow().get(ai) {
                        if let Ok(mut g) = t.grid.lock() {
                            g.select_to(row, col);
                        }
                    }
                    repose_core::request_frame();
                }
            })
            .on_pointer_up({
                let sel = selecting.clone();
                let drag = app_drag.clone();
                move |ev: PointerEvent| {
                    sel.set(false);
                    drag.set(false);
                    // Forward release so app drags terminate (the "end"
                    // that previously never fired inside TUIs).
                    let col = ((ev.position.x - TEXT_PAD) / cell_advance())
                        .floor()
                        .max(0.0) as usize;
                    let row = (ev.position.y / LINE_H).floor().max(0.0) as usize;
                    mouse_forward(&tabs_up, ai, row, col, 3, true, false);
                }
            })
            .on_scroll({
                let pos = last_pos.clone();
                move |delta: Vec2| {
                    // Mouse-reporting apps: wheel goes to the pty as button
                    // 64/65 (no release follows). Otherwise local scrollback.
                    if delta.y != 0.0 {
                        let (px, py) = pos.get();
                        let adv = cell_advance();
                        let col = ((px - TEXT_PAD) / adv).floor().max(0.0) as usize;
                        let row = (py / LINE_H).floor().max(0.0) as usize;
                        let btn = if delta.y < 0.0 { 64u8 } else { 65u8 };
                        if mouse_forward(&tabs_scroll, ai, row, col, btn, false, false) {
                            return Vec2::ZERO;
                        }
                    }
                    if let Some(t) = tabs_scroll.borrow_mut().get_mut(ai) {
                        t.scroll = (t.scroll + delta.y).max(0.0);
                        // Selection coords are painted-row based; scrolling
                        // re-maps the window, so drop it (matches keypress).
                        if let Ok(mut g) = t.grid.lock() {
                            g.clear_selection();
                        }
                    }
                    Vec2::ZERO
                }
            })
            .on_key_event(move |ev: KeyEvent| {
                use repose_core::input::{Key, KeyEventType};
                if ev.event_type != KeyEventType::Down {
                    return false;
                }
                let session_alive = tabs_input
                    .borrow()
                    .get(ai)
                    .and_then(|tab| tab.session.as_ref().map(|_| ()))
                    .is_some();
                if !session_alive {
                    return false;
                }
                let m = ev.modifiers;
                // xterm modifyOtherKeys-style modifier code: shift=2,
                // alt=3, shift+alt=4, ctrl=5, shift+ctrl=6, alt+ctrl=7,
                // shift+alt+ctrl=8.
                let mod_code = |m: &repose_core::input::Modifiers| {
                    1 + (if m.shift { 1 } else { 0 })
                        + (if m.alt { 2 } else { 0 })
                        + (if m.ctrl || m.command { 4 } else { 0 })
                };
                let mc = mod_code(&m);
                let bytes: Vec<u8> = match ev.key {
                    Key::Enter => {
                        if m.alt {
                            b"\x1b\r".to_vec()
                        } else {
                            b"\r".to_vec()
                        }
                    }
                    Key::Backspace => {
                        if m.ctrl || m.command {
                            b"\x17".to_vec()
                        } else if m.alt {
                            b"\x1b\x7f".to_vec()
                        } else {
                            b"\x7f".to_vec()
                        }
                    }
                    Key::Tab => {
                        if m.shift {
                            b"\x1b[Z".to_vec()
                        } else {
                            b"\t".to_vec()
                        }
                    }
                    Key::Escape => {
                        if m.alt {
                            b"\x1b\x1b".to_vec()
                        } else {
                            b"\x1b".to_vec()
                        }
                    }
                    Key::ArrowUp => {
                        if mc == 1 {
                            b"\x1b[A".to_vec()
                        } else {
                            format!("\x1b[1;{mc}A").into_bytes()
                        }
                    }
                    Key::ArrowDown => {
                        if mc == 1 {
                            b"\x1b[B".to_vec()
                        } else {
                            format!("\x1b[1;{mc}B").into_bytes()
                        }
                    }
                    Key::ArrowRight => {
                        if mc == 1 {
                            b"\x1b[C".to_vec()
                        } else {
                            format!("\x1b[1;{mc}C").into_bytes()
                        }
                    }
                    Key::ArrowLeft => {
                        if mc == 1 {
                            b"\x1b[D".to_vec()
                        } else {
                            format!("\x1b[1;{mc}D").into_bytes()
                        }
                    }
                    Key::Home => {
                        if mc == 1 {
                            b"\x1b[H".to_vec()
                        } else {
                            format!("\x1b[1;{mc}H").into_bytes()
                        }
                    }
                    Key::End => {
                        if mc == 1 {
                            b"\x1b[F".to_vec()
                        } else {
                            format!("\x1b[1;{mc}F").into_bytes()
                        }
                    }
                    Key::PageUp => {
                        if mc == 1 {
                            b"\x1b[5~".to_vec()
                        } else {
                            format!("\x1b[5;{mc}~").into_bytes()
                        }
                    }
                    Key::PageDown => {
                        if mc == 1 {
                            b"\x1b[6~".to_vec()
                        } else {
                            format!("\x1b[6;{mc}~").into_bytes()
                        }
                    }
                    Key::Delete => {
                        if mc == 1 {
                            b"\x1b[3~".to_vec()
                        } else {
                            format!("\x1b[3;{mc}~").into_bytes()
                        }
                    }
                    Key::Insert => {
                        if mc == 1 {
                            b"\x1b[2~".to_vec()
                        } else {
                            format!("\x1b[2;{mc}~").into_bytes()
                        }
                    }
                    Key::Character(c) => {
                        if m.ctrl || m.command {
                            // Ctrl+C with an active selection copies (Lathe
                            // Copy); otherwise SIGINT goes to the pty.
                            // Ctrl+Shift+C always copies.
                            let cu = c.to_ascii_uppercase();
                            if cu == 'C' && (m.shift || has_selection(&tabs_input, ai)) {
                                copy_selection(&tabs_input, ai);
                                return true;
                            }
                            if cu == 'V' && m.shift {
                                if let Some(text) = repose_core::clipboard::paste_text() {
                                    // Bracketed paste straight to the pty.
                                    let tabs = tabs_input.clone();
                                    let t = tabs.borrow();
                                    if let Some(tab) = t.get(ai) {
                                        if let Some(s) = &tab.session {
                                            s.write_input(text.as_bytes());
                                            return true;
                                        }
                                    }
                                }
                                return false;
                            }
                            // Ctrl+letter → control code; Ctrl+symbol maps
                            // to its xterm equivalent.
                            match cu {
                                'A'..='Z' => vec![(cu as u8) - b'A' + 1],
                                '[' | '{' => vec![0x1b],
                                '\\' | '|' => vec![0x1c],
                                ']' | '}' => vec![0x1d],
                                '^' | '~' => vec![0x1e],
                                '_' | '/' => vec![0x1f],
                                '?' => vec![0x7f],
                                '@' | ' ' | '`' => vec![0],
                                _ => return false,
                            }
                        } else if m.alt {
                            let mut v = vec![0x1b];
                            let mut buf = [0u8; 4];
                            v.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            v
                        } else {
                            c.to_string().into_bytes()
                        }
                    }
                    Key::Space => {
                        if m.ctrl || m.command {
                            vec![0]
                        } else if m.alt {
                            b"\x1b ".to_vec()
                        } else {
                            b" ".to_vec()
                        }
                    }
                    Key::F(n) => match n {
                        1 => {
                            if mc == 1 {
                                b"\x1bOP".to_vec()
                            } else {
                                format!("\x1b[1;{mc}P").into_bytes()
                            }
                        }
                        2 => {
                            if mc == 1 {
                                b"\x1bOQ".to_vec()
                            } else {
                                format!("\x1b[1;{mc}Q").into_bytes()
                            }
                        }
                        3 => {
                            if mc == 1 {
                                b"\x1bOR".to_vec()
                            } else {
                                format!("\x1b[1;{mc}R").into_bytes()
                            }
                        }
                        4 => {
                            if mc == 1 {
                                b"\x1bOS".to_vec()
                            } else {
                                format!("\x1b[1;{mc}S").into_bytes()
                            }
                        }
                        5 => format!("\x1b[15;{mc}~").into_bytes(),
                        6 => format!("\x1b[17;{mc}~").into_bytes(),
                        7 => format!("\x1b[18;{mc}~").into_bytes(),
                        8 => format!("\x1b[19;{mc}~").into_bytes(),
                        9 => format!("\x1b[20;{mc}~").into_bytes(),
                        10 => format!("\x1b[21;{mc}~").into_bytes(),
                        11 => format!("\x1b[23;{mc}~").into_bytes(),
                        12 => format!("\x1b[24;{mc}~").into_bytes(),
                        _ => return false,
                    },
                    Key::Numpad(c) => {
                        if m.alt {
                            let mut v = vec![0x1b];
                            v.extend_from_slice(c.to_string().as_bytes());
                            v
                        } else {
                            c.to_string().into_bytes()
                        }
                    }
                    Key::NumpadEnter => {
                        if m.alt {
                            b"\x1b\r".to_vec()
                        } else {
                            b"\r".to_vec()
                        }
                    }
                    Key::ShiftLeft
                    | Key::ShiftRight
                    | Key::ControlLeft
                    | Key::ControlRight
                    | Key::AltLeft
                    | Key::AltRight
                    | Key::MetaLeft
                    | Key::MetaRight
                    | Key::CapsLock
                    | Key::NumLock
                    | Key::ScrollLock
                    | Key::Pause
                    | Key::PrintScreen
                    | Key::ContextMenu
                    | Key::MediaPlay
                    | Key::MediaPause
                    | Key::MediaPlayPause
                    | Key::MediaStop
                    | Key::MediaNext
                    | Key::MediaPrevious
                    | Key::VolumeUp
                    | Key::VolumeDown
                    | Key::VolumeMute => Vec::new(),
                    Key::Unknown => return false,
                };
                let tabs = tabs_input.clone();
                let t = tabs.borrow();
                let Some(tab) = t.get(ai) else {
                    return false;
                };
                let Some(s) = &tab.session else {
                    return false;
                };
                s.write_input(&bytes);
                drop(t);
                if let Some(t) = tabs.borrow_mut().get_mut(ai) {
                    t.scroll = 0.0;
                    if let Ok(mut g) = t.grid.lock() {
                        g.clear_selection();
                    }
                }
                true
            }),
        move |scope: &mut DrawScope| {
            let w = scope.size.width;
            let h = scope.size.height;
            let adv = cell_advance();
            let cols = ((w / adv) as usize).max(20).min(400);
            let rows = ((h / LINE_H) as usize).max(5).min(200);
            if let Some(t) = tabs_key.borrow().get(ai) {
                if let Some(s) = &t.session {
                    let (cc, rr) = (cols as u16, rows as u16);
                    if let Ok(g) = t.grid.lock() {
                        if g.cols != cols || g.rows != rows {
                            drop(g);
                            s.resize(cc, rr);
                        }
                    }
                }
            }
            paint_term(scope, &grid, tabs_resize.clone(), ai, w, h, cols, rows);
        },
    )
}

fn has_selection(tabs: &Rc<RefCell<Vec<TermTab>>>, ai: usize) -> bool {
    tabs.borrow()
        .get(ai)
        .and_then(|t| t.grid.lock().ok().map(|g| g.selected_text().is_some()))
        .unwrap_or(false)
}

/// Forward a mouse event to the pty when the app requested mouse reporting
/// (xterm: drags belong to the app unless Shift is held). Returns true if
/// forwarded (caller skips local selection). SGR 1006 encoding when the app
/// negotiated it, legacy X10 otherwise. `btn`: 0/1/2 left/middle/right,
/// 64/65 wheel up/down (press-like, no release follows).
fn mouse_forward(
    tabs: &Rc<RefCell<Vec<TermTab>>>,
    ai: usize,
    row: usize,
    col: usize,
    btn: u8,
    release: bool,
    shift_held: bool,
) -> bool {
    let t = tabs.borrow();
    let Some(tab) = t.get(ai) else {
        return false;
    };
    let Ok(g) = tab.grid.lock() else {
        return false;
    };
    if !g.mouse_reporting || shift_held {
        return false;
    }
    let sgr = g.mouse_sgr;
    drop(g);
    let Some(s) = &tab.session else {
        return false;
    };
    let (x, y) = (col + 1, row + 1);
    if sgr {
        // SGR 1006: `<Cb;Cx;CyM` (press/drag), `<3;Cx;Cym` (release).
        let (cb, end) = if release { (3, 'm') } else { (btn, 'M') };
        s.write_input(format!("\x1b[<{cb};{x};{y}{end}").as_bytes());
    } else {
        let cb = if release { 3 } else { btn } + 32;
        let x = x.min(255 - 32) as u8 + 32;
        let y = y.min(255 - 32) as u8 + 32;
        s.write_input(&[0x1b, b'[', b'M', cb, x, y]);
    }
    true
}

fn copy_selection(tabs: &Rc<RefCell<Vec<TermTab>>>, ai: usize) {
    let text = tabs
        .borrow()
        .get(ai)
        .and_then(|t| t.grid.lock().ok().and_then(|g| g.selected_text()));
    if let Some(text) = text {
        repose_core::clipboard::copy_to_clipboard(&text);
        repose_core::clipboard::set_primary_selection(&text);
    }
}

fn paint_term(
    scope: &mut DrawScope,
    grid: &SharedGrid,
    tabs: Rc<RefCell<Vec<TermTab>>>,
    ai: usize,
    w: f32,
    h: f32,
    cols: usize,
    rows: usize,
) {
    let Ok(g) = grid.lock() else {
        return;
    };
    let scroll_lines = tabs
        .borrow()
        .get(ai)
        .map(|t| (t.scroll / LINE_H) as usize)
        .unwrap_or(0);
    let visible = g.visible();
    let total_extra = g.total_lines().saturating_sub(rows);
    let skip = scroll_lines.min(total_extra);
    let start = visible.len().saturating_sub(rows + skip);
    let baseline = (LINE_H - FONT_PX) * 0.5;
    let cell_w = cell_advance();

    // Indexed paint: batch same-fg runs into one draw_text call per run so
    // shaping advances match the grid instead of accumulating per-cell error.
    let mut row_idx = 0;
    for line in visible.iter().skip(start).take(rows) {
        let y = row_idx as f32 * LINE_H;
        let mut ci = 0;
        let end = cols.min(line.len());
        while ci < end {
            let cell = &line[ci];
            // Wide-trail cells are spacing reserved by the lead; skip.
            if cell.wide == 2 {
                ci += 1;
                continue;
            }
            let cells = if cell.wide == 1 { 2 } else { 1 };
            let x = TEXT_PAD + ci as f32 * cell_w;
            let _cw = cell_w * cells as f32;
            let (mut fg_kind, mut bg_kind, mut fg_raw, mut bg_raw) = (
                cell.attr.fg_kind,
                cell.attr.bg_kind,
                cell.attr.fg,
                cell.attr.bg,
            );
            if cell.attr.reverse {
                std::mem::swap(&mut fg_kind, &mut bg_kind);
                std::mem::swap(&mut fg_raw, &mut bg_raw);
            }
            // Extend the run while fg/bg/attrs match and cells are narrow.
            // The bg rect spans the WHOLE run (not just the first cell).
            let mut run = String::new();
            let mut run_cells = 0usize;
            let fg0 = fg_kind;
            let bg0 = bg_kind;
            let fg_raw0 = fg_raw;
            let bg_raw0 = bg_raw;
            let bold0 = cell.attr.bold;
            let faint0 = cell.attr.faint;
            let rev0 = cell.attr.reverse;
            let ul0 = cell.attr.underline;
            let mut cj = ci;
            while cj < end {
                let c2 = &line[cj];
                if c2.wide == 2
                    || c2.wide == 1
                    || c2.attr.fg_kind != cell.attr.fg_kind
                    || c2.attr.bg_kind != cell.attr.bg_kind
                    || c2.attr.fg != cell.attr.fg
                    || c2.attr.bg != cell.attr.bg
                    || c2.attr.bold != bold0
                    || c2.attr.faint != faint0
                    || c2.attr.reverse != rev0
                    || c2.attr.underline != ul0
                    || g.is_selected(row_idx, cj) != g.is_selected(row_idx, ci)
                {
                    break;
                }
                run.push(c2.ch);
                run_cells += 1;
                cj += 1;
            }
            // Selected cells paint reversed (standard terminal selection).
            let sel_now = g.is_selected(row_idx, ci);
            let (fg0, bg0, fg_raw0, bg_raw0) = if sel_now {
                let (mut a, mut b, mut ra, mut rb) = (fg0, bg0, fg_raw0, bg_raw0);
                std::mem::swap(&mut a, &mut b);
                std::mem::swap(&mut ra, &mut rb);
                // kind 0 after the swap means "was default": resolve the
                // other side's default explicitly.
                if a == 0 {
                    ra = DEFAULT_BG;
                    a = 2;
                }
                if b == 0 {
                    rb = DEFAULT_FG;
                    b = 2;
                }
                (a, b, ra, rb)
            } else {
                (fg0, bg0, fg_raw0, bg_raw0)
            };
            let bg = match bg0 {
                0 => None,
                1 if bg_raw0 < 16 => Some(PALETTE[(bg_raw0 & 15) as usize]),
                1 => Some(ansi256(bg_raw0)),
                _ => Some(bg_raw0),
            };
            if let Some(bg) = bg {
                scope.draw_rect(
                    Rect {
                        x,
                        y,
                        w: cell_w * run_cells as f32,
                        h: LINE_H,
                    },
                    hex_color(bg),
                    Px(0.0),
                );
            }
            let text: String = run;
            if !text.trim().is_empty() {
                let fg = match fg0 {
                    0 => DEFAULT_FG,
                    1 if fg_raw0 < 16 => PALETTE[(fg_raw0 & 15) as usize],
                    1 => ansi256(fg_raw0),
                    _ => fg_raw0,
                };
                let mut color = hex_color(fg);
                if faint0 {
                    color = dim_color(color);
                }
                scope.draw_text_with_family(
                    text,
                    Vec2 { x, y: y + baseline },
                    color,
                    Px(FONT_PX),
                    CODE_FAMILY,
                );
            }
            if ul0 {
                scope.draw_rect(
                    Rect {
                        x,
                        y: y + LINE_H - 2.0,
                        w: cell_w * run_cells as f32,
                        h: 1.0,
                    },
                    hex_color(match fg0 {
                        0 => DEFAULT_FG,
                        1 if fg_raw0 < 16 => PALETTE[(fg_raw0 & 15) as usize],
                        1 => ansi256(fg_raw0),
                        _ => fg_raw0,
                    }),
                    Px(0.0),
                );
            }
            ci = cj.max(ci + cells);
        }
        row_idx += 1;
    }

    if scroll_lines == 0 && g.cursor_visible {
        let (cr, cc) = g.cursor;
        if cr < rows {
            let y = cr as f32 * LINE_H;
            let x = TEXT_PAD + cc as f32 * cell_w;
            scope.draw_rect(
                Rect {
                    x,
                    y: y + 2.0,
                    w: (cell_w * 0.9).max(4.0),
                    h: LINE_H - 4.0,
                },
                hex_color(DEFAULT_FG),
                Px(0.0),
            );
        }
    }

    let _ = (w, h);
}

#[cfg(test)]
mod align_tests {
    use super::*;
    use crate::term_grid::new_shared_grid;
    use crate::term_vte::GridPerform;

    #[test]
    fn selection_highlight_matches_hit_row() {
        // Fill grid with identifiable rows, select row 7 via the same math
        // as hit_cell, paint via paint_term, assert the reverse-video rect
        // lands on painted row 7 (y = 7 * LINE_H).
        let grid = new_shared_grid(40, 17);
        {
            let mut p = GridPerform::new(grid.clone());
            let mut bytes = Vec::new();
            for i in 0..17 {
                bytes.extend_from_slice(format!("row{i:02}\n").as_bytes());
            }
            p.feed(&bytes);
        }
        // Simulate pointer at canvas y for painted row 7 middle.
        let y = 7.0 * LINE_H + 3.0;
        let row = (y / LINE_H).floor().max(0.0) as usize;
        assert_eq!(row, 7);
        {
            let mut g = grid.lock().unwrap();
            g.select_to(row, 2);
            g.select_to(row, 8);
        }
        let tabs: Rc<RefCell<Vec<TermTab>>> = Rc::new(RefCell::new(vec![TermTab {
            session: None,
            grid: grid.clone(),
            scroll: 0.0,
            title: String::new(),
            dead: true,
        }]));
        let adv = cell_advance();
        let mut scope = DrawScope {
            commands: Vec::new(),
            size: repose_core::Size {
                width: 40.0 * adv,
                height: 17.0 * LINE_H,
            },
        };
        paint_term(
            &mut scope,
            &grid,
            tabs,
            0,
            40.0 * adv,
            17.0 * LINE_H,
            40,
            17,
        );
        let mut sel_rows = std::collections::HashSet::new();
        for cmd in &scope.commands {
            if let repose_canvas::DrawCommand::Rect { rect, .. } = cmd {
                if rect.h == LINE_H && rect.w > adv {
                    sel_rows.insert((rect.y / LINE_H).round() as usize);
                }
            }
        }
        assert!(
            sel_rows.contains(&7),
            "highlight must land on hit row 7, got {sel_rows:?}"
        );
    }
}
