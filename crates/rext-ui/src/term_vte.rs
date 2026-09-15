//! `vte::Perform` implementation: feeds ANSI byte streams into a `TermGrid`.
//! Covers the sequences interactive shells actually emit: SGR colors/attrs,
//! cursor motion, erase, scroll regions (margined scroll = status bars), alt
//! screen, bracketed paste markers (ignored), OSC title (stored), charset
//! selection (ignored — UTF-8 assumed).

use crate::term_grid::{CellAttr, SharedGrid};
use std::sync::{Arc, Mutex};

pub struct GridPerform {
    pub grid: SharedGrid,
    pub title: Arc<Mutex<String>>,
    /// Pending scroll region (top, bottom) 0-based inclusive. None = full.
    region: Option<(usize, usize)>,
    /// Application cursor mode (solitary effect: none on grid, tracked).
    pub app_cursor: bool,
    /// Bracketed paste (we just don't wrap pastes).
    pub bracketed_paste: bool,
    /// xterm mouse reporting (1000/1002/1003). When active, drags belong
    /// to the app (forwarded as SGR 1006 events); Shift forces local select.
    pub mouse_mode: bool,
    /// SGR (1006) extended mouse coordinates vs legacy X10 encoding.
    pub mouse_sgr: bool,
}

impl GridPerform {
    pub fn new(grid: SharedGrid) -> Self {
        Self {
            grid,
            title: Arc::new(Mutex::new(String::new())),
            region: None,
            app_cursor: false,
            bracketed_paste: false,
            mouse_mode: false,
            mouse_sgr: false,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        let mut parser = vte::Parser::new();
        parser.advance(self, bytes);
    }
}

fn sgr_color(attr: &mut CellAttr, code: u16, bright: bool, is_fg: bool) {
    let idx = if bright { code + 8 } else { code } as u8;
    if is_fg {
        attr.fg_kind = 1;
        attr.fg = idx as u32;
    } else {
        attr.bg_kind = 1;
        attr.bg = idx as u32;
    }
}

impl vte::Perform for GridPerform {
    fn print(&mut self, c: char) {
        if let Ok(mut g) = self.grid.lock() {
            g.put(c);
        }
    }

    fn execute(&mut self, byte: u8) {
        let Ok(mut g) = self.grid.lock() else {
            return;
        };
        match byte {
            b'\n' | 0x0B | 0x0C => g.put('\n'),
            b'\r' => g.put('\r'),
            0x08 => g.backspace(),
            b'\t' => g.put('\t'),
            0x07 => {} // BEL: ignore (no audio yet)
            _ => {}
        }
    }

    fn hook(
        &mut self,
        _params: &vte::Params,
        _intermediates: &[u8],
        _ignore: bool,
        _action: char,
    ) {
    }
    fn put(&mut self, _byte: u8) {}
    fn unhook(&mut self) {}
    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        // OSC 0/2: window title.
        if params.len() >= 2 {
            let code = std::str::from_utf8(params[0]).unwrap_or("");
            if code == "0" || code == "2" {
                if let Ok(t) = std::str::from_utf8(params[1]) {
                    if let Ok(mut title) = self.title.lock() {
                        *title = t.to_string();
                    }
                }
            }
        }
    }
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        _intermediates: &[u8],
        _ignore: bool,
        action: char,
    ) {
        let p: Vec<u16> = params.iter().map(|s| s.first().copied().unwrap_or(0)).collect();
        let get = |i: usize, dflt: u16| p.get(i).copied().unwrap_or(dflt);
        let Ok(mut g) = self.grid.lock() else {
            return;
        };
        match action {
            'A' => g.move_by(-(get(0, 1) as isize), 0),
            'B' => g.move_by(get(0, 1) as isize, 0),
            'C' => g.move_by(0, get(0, 1) as isize),
            'D' => g.move_by(0, -(get(0, 1) as isize)),
            'E' => {
                let n = get(0, 1) as isize;
                g.move_by(n, 0);
                let r = g.cursor.0;
                g.move_to(r, 0);
            }
            'F' => {
                let n = get(0, 1) as isize;
                g.move_by(-n, 0);
                let r = g.cursor.0;
                g.move_to(r, 0);
            }
            'G' | '`' => {
                let c = get(0, 1).saturating_sub(1) as usize;
                let r = g.cursor.0;
                g.move_to(r, c);
            }
            'H' | 'f' => {
                let r = get(0, 1).saturating_sub(1) as usize;
                let c = get(1, 1).saturating_sub(1) as usize;
                g.move_to(r, c);
            }
            'J' => match get(0, 0) {
                0 => {
                    // cursor → end
                    let (r, c) = g.cursor;
                    g.clear_line(0);
                    // crude: clear rows below
                    let rows = g.rows;
                    for rr in (r + 1)..rows {
                        g.move_to(rr, 0);
                        g.clear_line(2);
                    }
                    g.move_to(r, c);
                }
                1 => {
                    let (r, c) = g.cursor;
                    g.clear_line(1);
                    for rr in 0..r {
                        g.move_to(rr, 0);
                        g.clear_line(2);
                    }
                    g.move_to(r, c);
                }
                _ => g.clear_screen(),
            },
            'K' => g.clear_line(get(0, 0) as u8),
            'L' => {
                g.insert_lines(get(0, 1) as usize);
            }
            'M' => {
                g.delete_lines(get(0, 1) as usize);
            }
            'P' => {
                g.delete_chars(get(0, 1) as usize);
            }
            'X' => {
                g.erase_chars(get(0, 1) as usize);
            }
            'S' => {
                for _ in 0..get(0, 1) {
                    g.put('\n');
                }
            }
            'T' => {
                g.move_by(-(get(0, 1) as isize), 0);
            }
            'd' => {
                let r = get(0, 1).saturating_sub(1) as usize;
                let c = g.cursor.1;
                g.move_to(r, c);
            }
            'm' => {
                let mut attr = g.cur_attr();
                // Groups keep `:` sub-params together ([38,2,r,g,b]); `;`
                // params arrive as separate one-element groups.
                let groups: Vec<&[u16]> = params.iter().collect();
                if groups.is_empty() {
                    attr = CellAttr::plain();
                }
                // Flattened view for `;`-separated extended colors, with
                // group structure for `:` sub-params: expand each group to
                // (code, sub[]) and walk with an index that extended-color
                // codes advance past their payload.
                let mut flat: Vec<u16> = Vec::new();
                for grp in &groups {
                    flat.extend_from_slice(grp);
                }
                let mut i = 0;
                while i < flat.len() {
                    let code = flat[i];
                    match code {
                        0 => attr = CellAttr::plain(),
                        1 => attr.bold = true,
                        2 => attr.faint = true,
                        3 => attr.italic = true,
                        4 => attr.underline = true,
                        7 => attr.reverse = true,
                        22 => {
                            attr.bold = false;
                            attr.faint = false;
                        }
                        23 => attr.italic = false,
                        24 => attr.underline = false,
                        27 => attr.reverse = false,
                        30..=37 => sgr_color(&mut attr, code - 30, false, true),
                        38 | 48 | 58 => {
                            // 38;5;n / 38;2;r;g;b (fg), 48;*;* (bg),
                            // 58;*;* (underline color — tracked, not painted).
                            let is_fg = code == 38;
                            let is_bg = code == 48;
                            match flat.get(i + 1).copied() {
                                Some(5) => {
                                    let n = flat.get(i + 2).copied().unwrap_or(0);
                                    if is_fg {
                                        attr.fg_kind = 1;
                                        attr.fg = n as u32;
                                    } else if is_bg {
                                        attr.bg_kind = 1;
                                        attr.bg = n as u32;
                                    }
                                    i += 2;
                                }
                                Some(2) => {
                                    let r = flat.get(i + 2).copied().unwrap_or(0);
                                    let gg = flat.get(i + 3).copied().unwrap_or(0);
                                    let b = flat.get(i + 4).copied().unwrap_or(0);
                                    let rgb = ((r as u32) << 16) | ((gg as u32) << 8) | b as u32;
                                    if is_fg {
                                        attr.fg_kind = 2;
                                        attr.fg = rgb;
                                    } else if is_bg {
                                        attr.bg_kind = 2;
                                        attr.bg = rgb;
                                    }
                                    i += 4;
                                }
                                _ => {}
                            }
                        }
                        39 => {
                            attr.fg_kind = 0;
                            attr.fg = 0;
                        }
                        40..=47 => sgr_color(&mut attr, code - 40, false, false),
                        49 => {
                            attr.bg_kind = 0;
                            attr.bg = 0;
                        }
                        59 => {} // underline color reset
                        90..=97 => sgr_color(&mut attr, code - 90, true, true),
                        100..=107 => sgr_color(&mut attr, code - 100, true, false),
                        _ => {}
                    }
                    i += 1;
                }
                g.set_attr(attr);
            }
            'r' => {
                // scroll region
                let top = get(0, 1).saturating_sub(1) as usize;
                let bot = get(1, 1000).saturating_sub(1) as usize;
                self.region = Some((top, bot));
                g.move_to(0, 0);
            }
            's' => {
                // save cursor (DEC) — grid has no API; ignore (alt-screen path covers apps)
            }
            'u' => {}
            'h' | 'l' => {
                // private modes: ?1049 alt screen, ?2004 bracketed paste, ?1 app cursor
                let on = action == 'h';
                for mode in p.iter() {
                    match mode {
                        1049 | 1047 | 1048 => {
                            if on {
                                g.enter_alt();
                            } else {
                                g.exit_alt();
                            }
                        }
                        2004 => self.bracketed_paste = on,
                        1 => self.app_cursor = on,
                        1000 | 1002 | 1003 => {
                            self.mouse_mode = on;
                            g.mouse_reporting = on;
                        }
                        1006 => {
                            self.mouse_sgr = on;
                            g.mouse_sgr = on;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, _byte: u8) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term_grid::{TermCell, new_shared_grid};

    fn row_text(row: &[TermCell]) -> String {
        row.iter().map(|c| c.ch).collect()
    }

    fn perform_with(bytes: &[u8]) -> SharedGrid {
        let grid = new_shared_grid(40, 10);
        let mut p = GridPerform::new(grid.clone());
        p.feed(bytes);
        grid
    }

    #[test]
    fn sgr_faint_reverse_italic() {
        let grid = perform_with(b"\x1b[2;3;7mx");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert!(v[0][0].attr.faint);
        assert!(v[0][0].attr.italic);
        assert!(v[0][0].attr.reverse);
        assert_eq!(v[0][0].ch, 'x');
    }

    #[test]
    fn sgr_truecolor_fg_bg() {
        let grid = perform_with(b"\x1b[38;2;255;0;0;48;2;0;0;255mx");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert_eq!(v[0][0].attr.fg_kind, 2);
        assert_eq!(v[0][0].attr.fg, 0xFF0000);
        assert_eq!(v[0][0].attr.bg_kind, 2);
        assert_eq!(v[0][0].attr.bg, 0x0000FF);
    }

    #[test]
    fn sgr_256color() {
        let grid = perform_with(b"\x1b[38;5;196mx");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert_eq!(v[0][0].attr.fg_kind, 1);
        assert_eq!(v[0][0].attr.fg, 196);
    }

    #[test]
    fn sgr_underline_color_does_not_leak_attrs() {
        // 58;2;r;g;b payload bytes must not be read as SGR codes: a `4`
        // or `7` in the payload used to stick underline/reverse on.
        let grid = perform_with(b"\x1b[58;2;100;150;4m\x1b[58;5;7mx");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert!(!v[0][0].attr.underline);
        assert!(!v[0][0].attr.reverse);
        assert!(!v[0][0].attr.faint);
        assert!(!v[0][0].attr.bold);
        assert_eq!(v[0][0].ch, 'x');
    }

    #[test]
    fn sgr_colon_subparams_extended_color() {
        let grid = perform_with(b"\x1b[38:2:255:0:0mx");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert_eq!(v[0][0].attr.fg_kind, 2);
        assert_eq!(v[0][0].attr.fg, 0xFF0000);
        assert!(!v[0][0].attr.underline);
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;
    use crate::term_grid::{TermCell, new_shared_grid};

    fn row_text(row: &[TermCell]) -> String {
        row.iter().map(|c| c.ch).collect()
    }

    #[test]
    fn il_dl_roundtrip() {
        let grid = new_shared_grid(10, 5);
        let mut p = GridPerform::new(grid.clone());
        p.feed(b"aaaaa\nbbbbb\nccccc");
        p.feed(b"\x1b[1;1H\x1b[2L");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert_eq!(row_text(&v[0]), "          ");
        assert_eq!(row_text(&v[1]), "          ");
        assert_eq!(row_text(&v[2]), "aaaaa     ");
        drop(g);
        let mut p2 = GridPerform::new(grid.clone());
        p2.feed(b"\x1b[1;1H\x1b[2M");
        let g = grid.lock().unwrap();
        let v = g.visible();
        assert_eq!(row_text(&v[0]), "aaaaa     ");
    }

    #[test]
    fn dch_ech() {
        let grid = new_shared_grid(10, 3);
        let mut p = GridPerform::new(grid.clone());
        p.feed(b"abcdef");
        p.feed(b"\x1b[1;3H\x1b[2P");
        let g = grid.lock().unwrap();
        assert_eq!(row_text(&g.visible()[0]), "abef      ");
        drop(g);
        let mut p2 = GridPerform::new(grid.clone());
        p2.feed(b"\x1b[1;1H\x1b[2X");
        let g = grid.lock().unwrap();
        assert_eq!(row_text(&g.visible()[0]), "  ef      ");
    }
}

#[cfg(test)]
mod mouse_tests {
    use super::*;
    use crate::term_grid::new_shared_grid;

    #[test]
    fn mouse_modes_tracked_on_grid() {
        let grid = new_shared_grid(40, 10);
        let mut p = GridPerform::new(grid.clone());
        assert!(!grid.lock().unwrap().mouse_reporting);
        p.feed(b"\x1b[?1000h\x1b[?1006h");
        let g = grid.lock().unwrap();
        assert!(g.mouse_reporting);
        assert!(g.mouse_sgr);
        drop(g);
        let mut p2 = GridPerform::new(grid.clone());
        p2.feed(b"\x1b[?1000l");
        assert!(!grid.lock().unwrap().mouse_reporting);
        // SGR 1006 stays until explicitly disabled.
        assert!(grid.lock().unwrap().mouse_sgr);
    }
}
