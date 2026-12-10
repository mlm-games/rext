#![allow(non_snake_case)]
//! Data-driven keybindings, ported from Zed's `gpui` keymap + `settings`
//! keymap file (see `Archive/zed/crates/gpui/src/keymap.rs`,
//! `crates/settings/src/keymap_file.rs`).
//!
//! - Default bindings live in [`DEFAULT_BINDINGS`] (same chords as the old
//!   hardcoded `translate`).
//! - Users override them in `~/.config/rext/keymap.json` (Zed `keymap.json`
//!   shape: array of `{context, bindings, unbind}` sections). Later entries
//!   win; user entries win over defaults; deeper contexts win over shallow
//!   ones. `"key": null` disables a chord; `unbind` disables one action.
//! - Multi-stroke chords (`ctrl-k ctrl-r`) use Zed-style pending input with
//!   a 1s timeout.
//! - Unbound printable keys still fall through to `Cmd::Insert` (Zed text
//!   input fallback), so typing never needs a binding.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use repose_core::input::{Key, KeyEvent, KeyEventType};
use rext_core::Cmd;

use crate::session::SessionRef;

pub struct Action {
    pub cmd: Cmd,
    pub extend: bool,
    /// Handled as app chrome, not buffer.
    pub app: Option<AppAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppAction {
    TogglePalette,
    ToggleProjectSearch,
    ClosePalette,
    ToggleFind,
    FindNext,
    FindPrev,
    /// Zed search::ToggleReplace (ctrl-h): show/hide the find-bar
    /// replacement row.
    ToggleReplace,
    /// Zed search::ReplaceNext: replace the active find match, advance.
    ReplaceNext,
    /// Zed search::ReplaceAll: replace every find match.
    ReplaceAll,
    /// Zed search::SelectAllMatches (Alt+Enter in the bar): every find
    /// match becomes a selection.
    SelectAllFindMatches,
    GoToHunk,
    GoToPrevHunk,
    ExpandGap,
    /// Zed project_search::ToggleAllSearchResults (ctrl-shift-enter in the
    /// search bar): collapse all result files when any is open, else
    /// expand all (Zed update_results_visibility).
    ToggleAllSearchResults,
    /// Zed editor::ToggleFold (ctrl-{ / `z normal`): fold/unfold the file
    /// at the caret in a diff tab.
    ToggleFileFold,
    StageHunk,
    UnstageHunk,
    RestoreHunk,
    /// Zed git::RestoreAndNext (GitDiff context `ctrl-k ctrl-r`): restore
    /// the hunk at the caret, then move to the next hunk with wrap-around.
    RestoreHunkAndNext,
    OpenExcerpts,
    ToggleGitPanel,
}

/// Outcome of [`translate`]: an action, a consumed pending prefix of a
/// multi-stroke chord, or no match (caller bubbles / falls through).
pub enum TranslateOutcome {
    Action(Action),
    Pending,
    NoMatch,
}

const SOURCE_USER: u8 = 0;
const SOURCE_DEFAULT: u8 = 1;
/// Zed `PENDING_INPUT_TIMEOUT`.
const PENDING_TIMEOUT: Duration = Duration::from_secs(1);

// MARK: - keystrokes

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
    command: bool,
    meta: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum KeyName {
    Char(char),
    Space,
    Enter,
    Tab,
    Backspace,
    Delete,
    Insert,
    Escape,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Keystroke {
    mods: Mods,
    key: KeyName,
}

impl Keystroke {
    fn from_event(ev: &KeyEvent) -> Option<Self> {
        let m = ev.modifiers;
        // The platform mirrors Ctrl into `command` on non-macOS (repose
        // `update_modifiers`: command = ctrl). Bindings only ever name one
        // of the two, so a binding naming `ctrl` must not fail just because
        // the platform also set `command` (and vice versa on macOS, where
        // a bare Ctrl press sets command=false already).
        let command = m.command && !m.ctrl;
        let mods = Mods {
            ctrl: m.ctrl,
            alt: m.alt,
            shift: m.shift,
            command,
            meta: m.meta,
        };
        let key = match ev.key {
            Key::Character(c) if c == ' ' => KeyName::Space,
            Key::Character(c) => KeyName::Char(c.to_lowercase().next().unwrap_or(c)),
            Key::Space => KeyName::Space,
            Key::Enter => KeyName::Enter,
            Key::Tab => KeyName::Tab,
            Key::Backspace => KeyName::Backspace,
            Key::Delete => KeyName::Delete,
            Key::Insert => KeyName::Insert,
            Key::Escape => KeyName::Escape,
            Key::Home => KeyName::Home,
            Key::End => KeyName::End,
            Key::PageUp => KeyName::PageUp,
            Key::PageDown => KeyName::PageDown,
            Key::ArrowLeft => KeyName::Left,
            Key::ArrowRight => KeyName::Right,
            Key::ArrowUp => KeyName::Up,
            Key::ArrowDown => KeyName::Down,
            Key::F(n) => KeyName::F(n),
            Key::Numpad(c) => KeyName::Char(c),
            Key::NumpadEnter => KeyName::Enter,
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
            | Key::VolumeMute
            | Key::Unknown => return None,
        };
        Some(Keystroke { mods, key })
    }

    /// One chord of a Zed keystroke string: `ctrl-shift-f`, `escape`, `f8`.
    fn parse_token(token: &str) -> Result<Self, String> {
        let mut mods = Mods {
            ctrl: false,
            alt: false,
            shift: false,
            command: false,
            meta: false,
        };
        let parts: Vec<&str> = token.split('-').collect();
        let (mod_parts, key_parts) = match parts.as_slice() {
            [] => return Err("empty keystroke".into()),
            [single] => (&[][..], *single),
            _ => {
                let (m, k) = parts.split_at(parts.len() - 1);
                (m, k[0])
            }
        };
        for part in mod_parts {
            match part.to_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" | "option" => mods.alt = true,
                "shift" => mods.shift = true,
                "cmd" | "command" | "secondary" => mods.command = true,
                "super" | "win" | "windows" | "meta" => mods.meta = true,
                "fn" => {
                    return Err(format!(
                        "modifier 'fn' has no equivalent here (in {token:?})"
                    ));
                }
                other => return Err(format!("unknown modifier {other:?} in {token:?}")),
            }
        }
        let lower = key_parts.to_lowercase();
        let key = match lower.as_str() {
            "space" => KeyName::Space,
            "enter" | "return" => KeyName::Enter,
            "tab" => KeyName::Tab,
            "backspace" => KeyName::Backspace,
            "delete" | "del" => KeyName::Delete,
            "insert" | "ins" => KeyName::Insert,
            "escape" | "esc" => KeyName::Escape,
            "home" => KeyName::Home,
            "end" => KeyName::End,
            "pageup" | "pgup" => KeyName::PageUp,
            "pagedown" | "pgdn" => KeyName::PageDown,
            "left" => KeyName::Left,
            "right" => KeyName::Right,
            "up" => KeyName::Up,
            "down" => KeyName::Down,
            name if name.len() == 1 => KeyName::Char(name.chars().next().unwrap_or('?')),
            name if name.starts_with('f') => match name[1..].parse::<u8>() {
                Ok(n) if (1..=24).contains(&n) => KeyName::F(n),
                _ => return Err(format!("unknown key {key_parts:?} in {token:?}")),
            },
            _ => return Err(format!("unknown key {key_parts:?} in {token:?}")),
        };
        Ok(Keystroke { mods, key })
    }

    /// Full chord sequence: strokes separated by spaces (`ctrl-k ctrl-r`).
    fn parse_sequence(text: &str) -> Result<Vec<Self>, String> {
        let strokes: Vec<&str> = text.split_whitespace().collect();
        if strokes.is_empty() {
            return Err("empty keystroke sequence".into());
        }
        strokes.iter().map(|t| Self::parse_token(t)).collect()
    }

    /// Zed-style display for the palette (`Ctrl+Shift+F`, `Ctrl+K Ctrl+R`).
    fn display(strokes: &[Self]) -> String {
        strokes
            .iter()
            .map(|stroke| {
                let mut parts = Vec::new();
                if stroke.mods.ctrl {
                    parts.push("Ctrl".to_string());
                }
                if stroke.mods.alt {
                    parts.push("Alt".to_string());
                }
                if stroke.mods.shift {
                    parts.push("Shift".to_string());
                }
                if stroke.mods.command {
                    parts.push("Cmd".to_string());
                }
                if stroke.mods.meta {
                    parts.push("Super".to_string());
                }
                parts.push(match stroke.key {
                    KeyName::Char(c) => c.to_uppercase().to_string(),
                    KeyName::Space => "Space".into(),
                    KeyName::Enter => "Enter".into(),
                    KeyName::Tab => "Tab".into(),
                    KeyName::Backspace => "Backspace".into(),
                    KeyName::Delete => "Delete".into(),
                    KeyName::Insert => "Insert".into(),
                    KeyName::Escape => "Esc".into(),
                    KeyName::Home => "Home".into(),
                    KeyName::End => "End".into(),
                    KeyName::PageUp => "PageUp".into(),
                    KeyName::PageDown => "PageDown".into(),
                    KeyName::Left => "Left".into(),
                    KeyName::Right => "Right".into(),
                    KeyName::Up => "Up".into(),
                    KeyName::Down => "Down".into(),
                    KeyName::F(n) => format!("F{n}"),
                });
                parts.join("+")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

// MARK: - context predicates (Zed KeyBindingContextPredicate subset)

#[derive(Clone, Debug, PartialEq, Eq)]
enum Predicate {
    Ident(String),
    Equal(String, String),
    NotEqual(String, String),
    Descendant(Box<Predicate>, Box<Predicate>),
    Not(Box<Predicate>),
    And(Box<Predicate>, Box<Predicate>),
    Or(Box<Predicate>, Box<Predicate>),
}

#[derive(Clone, Debug, Default)]
struct KeyContext {
    idents: Vec<String>,
    pairs: Vec<(String, String)>,
}

impl KeyContext {
    fn contains(&self, key: &str) -> bool {
        self.idents.iter().any(|entry| entry == key)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(entry, _)| entry == key)
            .map(|(_, value)| value.as_str())
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn skip_ws(source: &str) -> &str {
    let len = source
        .find(|c: char| !c.is_whitespace())
        .unwrap_or(source.len());
    &source[len..]
}

impl Predicate {
    fn parse(source: &str) -> Result<Self, String> {
        let source = skip_ws(source);
        let (predicate, rest) = Self::parse_expr(source, 0)?;
        if rest.is_empty() {
            Ok(predicate)
        } else {
            Err(format!("unexpected character {rest:?} in context"))
        }
    }

    fn parse_expr(mut source: &str, min_prec: u32) -> Result<(Self, &str), String> {
        let (mut predicate, mut rest) = Self::parse_primary(source)?;
        source = rest;
        loop {
            let mut advanced = false;
            for (op, prec) in [(">", 1u32), ("||", 2), ("&&", 3), ("==", 4), ("!=", 4)] {
                if source.starts_with(op) && prec >= min_prec {
                    source = skip_ws(&source[op.len()..]);
                    let (right, rest) = Self::parse_expr(source, prec + 1)?;
                    predicate = match op {
                        ">" => Self::Descendant(Box::new(predicate), Box::new(right)),
                        "||" => Self::Or(Box::new(predicate), Box::new(right)),
                        "&&" => Self::And(Box::new(predicate), Box::new(right)),
                        "==" => match (predicate, right) {
                            (Self::Ident(left), Self::Ident(right)) => Self::Equal(left, right),
                            _ => return Err("operands of == must be identifiers".into()),
                        },
                        _ => match (predicate, right) {
                            (Self::Ident(left), Self::Ident(right)) => Self::NotEqual(left, right),
                            _ => return Err("operands of != must be identifiers".into()),
                        },
                    };
                    source = rest;
                    advanced = true;
                    break;
                }
            }
            rest = source;
            if !advanced {
                break;
            }
        }
        Ok((predicate, rest))
    }

    fn parse_primary(source: &str) -> Result<(Self, &str), String> {
        let next = source.chars().next().ok_or("unexpected end of context")?;
        match next {
            '(' => {
                let source = skip_ws(&source[1..]);
                let (predicate, rest) = Self::parse_expr(source, 0)?;
                let rest = rest.strip_prefix(')').ok_or("expected a ')' in context")?;
                Ok((predicate, skip_ws(rest)))
            }
            '!' => {
                let source = skip_ws(&source[1..]);
                let (predicate, rest) = Self::parse_expr(source, 5)?;
                Ok((Self::Not(Box::new(predicate)), rest))
            }
            _ if is_ident_char(next) => {
                let len = source
                    .find(|c: char| !is_ident_char(c))
                    .unwrap_or(source.len());
                let (ident, rest) = source.split_at(len);
                Ok((Self::Ident(ident.to_string()), skip_ws(rest)))
            }
            _ => Err(format!("unexpected character {next:?} in context")),
        }
    }

    fn eval_inner(&self, contexts: &[KeyContext], all: &[KeyContext]) -> bool {
        let Some(context) = contexts.last() else {
            return false;
        };
        match self {
            Self::Ident(name) => context.contains(name),
            Self::Equal(left, right) => context.get(left).is_some_and(|v| v == right),
            Self::NotEqual(left, right) => context.get(left).is_none_or(|v| v != right),
            Self::Not(pred) => {
                for i in 0..all.len() {
                    if pred.eval_inner(&all[..=i], all) {
                        return false;
                    }
                }
                true
            }
            Self::Descendant(parent, child) => {
                for i in 0..contexts.len().saturating_sub(1) {
                    if parent.eval_inner(&contexts[..=i], all)
                        && child.eval_inner(&contexts[i + 1..], &contexts[i + 1..])
                    {
                        return true;
                    }
                }
                false
            }
            Self::And(left, right) => {
                left.eval_inner(contexts, all) && right.eval_inner(contexts, all)
            }
            Self::Or(left, right) => {
                left.eval_inner(contexts, all) || right.eval_inner(contexts, all)
            }
        }
    }

    /// Deepest prefix length of the stack at which this matches (Zed
    /// `depth_of`); `None` when it never matches.
    fn depth_of(&self, contexts: &[KeyContext]) -> Option<usize> {
        for depth in (0..=contexts.len()).rev() {
            if self.eval_inner(&contexts[0..depth], contexts) {
                return Some(depth);
            }
        }
        None
    }
}

// MARK: - actions

/// A named action: buffer `Cmd` plus optional app-chrome action.
/// `page_rows` fills `MovePageUp/Down` at lookup time.
fn parse_action(name: &str, page_rows: usize) -> Option<(Cmd, Option<AppAction>, bool)> {
    let movement = |cmd| Some((cmd, None, true));
    let edit = |cmd| Some((cmd, None, false));
    let app = |action| {
        Some((
            Cmd::Save, // placeholder unused when `app` is Some
            Some(action),
            false,
        ))
    };
    match name {
        "editor::Save" => edit(Cmd::Save),
        "editor::Undo" => edit(Cmd::Undo),
        "editor::Redo" => edit(Cmd::Redo),
        "editor::SelectAll" => edit(Cmd::SelectAll),
        "editor::Copy" => edit(Cmd::Copy),
        "editor::Cut" => edit(Cmd::Cut),
        "editor::Paste" => edit(Cmd::Paste),
        "editor::MoveLeft" => movement(Cmd::MoveLeft),
        "editor::MoveRight" => movement(Cmd::MoveRight),
        "editor::MoveUp" => movement(Cmd::MoveUp),
        "editor::MoveDown" => movement(Cmd::MoveDown),
        "editor::MoveHome" => movement(Cmd::MoveHome),
        "editor::MoveEnd" => movement(Cmd::MoveEnd),
        "editor::MoveDocStart" => movement(Cmd::MoveDocStart),
        "editor::MoveDocEnd" => movement(Cmd::MoveDocEnd),
        "editor::MovePageUp" => movement(Cmd::MovePageUp(page_rows)),
        "editor::MovePageDown" => movement(Cmd::MovePageDown(page_rows)),
        "editor::MoveWordLeft" => movement(Cmd::MoveWordLeft),
        "editor::MoveWordRight" => movement(Cmd::MoveWordRight),
        "editor::DeleteWordLeft" => edit(Cmd::DeleteWordLeft),
        "editor::DeleteWordRight" => edit(Cmd::DeleteWordRight),
        "editor::Backspace" => edit(Cmd::Backspace),
        "editor::Delete" => edit(Cmd::Delete),
        "editor::Newline" => edit(Cmd::Newline),
        "editor::Tab" => edit(Cmd::Tab),
        "workspace::TogglePalette" => app(AppAction::TogglePalette),
        "workspace::ToggleProjectSearch" => app(AppAction::ToggleProjectSearch),
        "workspace::ToggleFind" => app(AppAction::ToggleFind),
        "workspace::FindNext" => app(AppAction::FindNext),
        "workspace::FindPrev" => app(AppAction::FindPrev),
        "search::ToggleReplace" => app(AppAction::ToggleReplace),
        "search::ReplaceNext" => app(AppAction::ReplaceNext),
        "search::ReplaceAll" => app(AppAction::ReplaceAll),
        "workspace::ClosePalette" => app(AppAction::ClosePalette),
        "workspace::ToggleGitPanel" => app(AppAction::ToggleGitPanel),
        "buffer_search::SelectAllMatches" => app(AppAction::SelectAllFindMatches),
        "diff::GoToHunk" => app(AppAction::GoToHunk),
        "diff::GoToPrevHunk" => app(AppAction::GoToPrevHunk),
        "diff::ExpandGap" => app(AppAction::ExpandGap),
        "diff::OpenExcerpts" => app(AppAction::OpenExcerpts),
        "project_search::ToggleAllSearchResults" => app(AppAction::ToggleAllSearchResults),
        "editor::ToggleFold" => app(AppAction::ToggleFileFold),
        "git::StageHunk" => app(AppAction::StageHunk),
        "git::UnstageHunk" => app(AppAction::UnstageHunk),
        "git::Restore" => app(AppAction::RestoreHunk),
        "git::RestoreAndNext" => app(AppAction::RestoreHunkAndNext),
        _ => None,
    }
}

/// (context, keystrokes, action): the old hardcoded `translate`, verbatim.
const DEFAULT_BINDINGS: &[(&str, &str, &str)] = &[
    ("Workspace", "ctrl-p", "workspace::TogglePalette"),
    (
        "Workspace",
        "ctrl-shift-f",
        "workspace::ToggleProjectSearch",
    ),
    ("Workspace", "ctrl-f", "workspace::ToggleFind"),
    ("Workspace", "ctrl-shift-g", "workspace::ToggleGitPanel"),
    ("Workspace", "escape", "workspace::ClosePalette"),
    ("Workspace", "f3", "workspace::FindNext"),
    ("Workspace", "shift-f3", "workspace::FindPrev"),
    ("Editor", "ctrl-h", "search::ToggleReplace"),
    ("Editor", "ctrl-s", "editor::Save"),
    ("Editor", "ctrl-z", "editor::Undo"),
    ("Editor", "ctrl-shift-z", "editor::Redo"),
    ("Editor", "ctrl-y", "editor::Redo"),
    ("Editor", "ctrl-a", "editor::SelectAll"),
    ("Editor", "ctrl-c", "editor::Copy"),
    ("Editor", "ctrl-x", "editor::Cut"),
    ("Editor", "ctrl-v", "editor::Paste"),
    ("Editor", "ctrl-left", "editor::MoveWordLeft"),
    ("Editor", "ctrl-right", "editor::MoveWordRight"),
    ("Editor", "ctrl-backspace", "editor::DeleteWordLeft"),
    ("Editor", "ctrl-delete", "editor::DeleteWordRight"),
    ("Editor", "left", "editor::MoveLeft"),
    ("Editor", "right", "editor::MoveRight"),
    ("Editor", "up", "editor::MoveUp"),
    ("Editor", "down", "editor::MoveDown"),
    ("Editor", "ctrl-home", "editor::MoveDocStart"),
    ("Editor", "ctrl-end", "editor::MoveDocEnd"),
    ("Editor", "home", "editor::MoveHome"),
    ("Editor", "end", "editor::MoveEnd"),
    ("Editor", "pageup", "editor::MovePageUp"),
    ("Editor", "pagedown", "editor::MovePageDown"),
    ("Editor", "backspace", "editor::Backspace"),
    ("Editor", "delete", "editor::Delete"),
    ("Editor", "enter", "editor::Newline"),
    ("Editor", "tab", "editor::Tab"),
    ("Diff", "f8", "diff::GoToHunk"),
    ("Diff", "shift-f8", "diff::GoToPrevHunk"),
    ("Diff", "shift-enter", "diff::ExpandGap"),
    (
        "Diff",
        "ctrl-shift-enter",
        "project_search::ToggleAllSearchResults",
    ),
    ("Diff", "ctrl-{", "editor::ToggleFold"),
    ("Diff", "alt-enter", "buffer_search::SelectAllMatches"),
    ("Diff", "alt-y", "git::StageHunk"),
    ("Diff", "alt-shift-y", "git::UnstageHunk"),
    ("Diff", "ctrl-k ctrl-r", "git::RestoreAndNext"),
];

// MARK: - keymap

enum BoundTarget {
    Named(String),
    NoAction,
    Unbind(String),
}

impl Clone for BoundTarget {
    fn clone(&self) -> Self {
        match self {
            BoundTarget::Named(name) => BoundTarget::Named(name.clone()),
            BoundTarget::NoAction => BoundTarget::NoAction,
            BoundTarget::Unbind(action) => BoundTarget::Unbind(action.clone()),
        }
    }
}

struct Binding {
    strokes: Vec<Keystroke>,
    context: Option<Predicate>,
    target: BoundTarget,
    source: u8,
}

pub struct Keymap {
    bindings: Vec<Binding>,
    default_count: usize,
    pending: Vec<Keystroke>,
    pending_at: Option<Instant>,
}

impl Keymap {
    pub fn with_defaults() -> Self {
        let mut keymap = Keymap {
            bindings: Vec::new(),
            default_count: 0,
            pending: Vec::new(),
            pending_at: None,
        };
        for (context, strokes, action) in DEFAULT_BINDINGS {
            let Ok(strokes) = Keystroke::parse_sequence(strokes) else {
                continue;
            };
            let context = if context.is_empty() {
                None
            } else {
                Predicate::parse(context).ok()
            };
            keymap.bindings.push(Binding {
                strokes,
                context,
                target: BoundTarget::Named(action.to_string()),
                source: SOURCE_DEFAULT,
            });
        }
        keymap.default_count = keymap.bindings.len();
        keymap
    }

    /// Replace the user section (Zed user keymap loads after defaults, so
    /// it wins ties). Returns per-entry error strings, if any.
    pub fn set_user_bindings(&mut self, sections: Vec<UserSection>) -> Vec<String> {
        self.bindings.truncate(self.default_count);
        self.pending.clear();
        self.pending_at = None;
        let mut errors = Vec::new();
        for (si, section) in sections.iter().enumerate() {
            let context = if section.context.trim().is_empty() {
                None
            } else {
                match Predicate::parse(&section.context) {
                    Ok(pred) => Some(pred),
                    Err(err) => {
                        errors.push(format!("section {si}: bad context: {err}"));
                        continue;
                    }
                }
            };
            for (strokes_text, target) in &section.bindings {
                match Keystroke::parse_sequence(strokes_text) {
                    Ok(strokes) => self.bindings.push(Binding {
                        strokes,
                        context: context.clone(),
                        target: target.clone(),
                        source: SOURCE_USER,
                    }),
                    Err(err) => errors.push(format!("section {si}: {err}")),
                }
            }
            for (strokes_text, action) in &section.unbind {
                match Keystroke::parse_sequence(strokes_text) {
                    Ok(strokes) => self.bindings.push(Binding {
                        strokes,
                        context: context.clone(),
                        target: BoundTarget::Unbind(action.clone()),
                        source: SOURCE_USER,
                    }),
                    Err(err) => errors.push(format!("section {si}: unbind: {err}")),
                }
            }
        }
        errors
    }

    fn enabled_depth(&self, binding: &Binding, stack: &[KeyContext]) -> Option<usize> {
        match &binding.context {
            Some(pred) => pred.depth_of(stack),
            None => Some(stack.len()),
        }
    }

    /// Zed `bindings_for_input` precedence: deeper context first, then
    /// later-added; `null` suppresses equal/weaker sources, `unbind`
    /// suppresses one action.
    fn best_match(&self, input: &[Keystroke], stack: &[KeyContext]) -> Option<&Binding> {
        let mut matched: Vec<(usize, usize, &Binding)> = Vec::new();
        let mut unbinds: Vec<(usize, u8, &str)> = Vec::new();
        for (index, binding) in self.bindings.iter().enumerate() {
            if binding.strokes.as_slice() != input {
                continue;
            }
            let Some(depth) = self.enabled_depth(binding, stack) else {
                continue;
            };
            match &binding.target {
                BoundTarget::Unbind(action) => unbinds.push((depth, binding.source, action)),
                _ => matched.push((depth, index, binding)),
            }
        }
        matched.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut no_action_source: Option<u8> = None;
        for (depth, _, binding) in matched {
            match &binding.target {
                BoundTarget::NoAction => {
                    no_action_source =
                        Some(no_action_source.map_or(binding.source, |s| s.min(binding.source)));
                }
                BoundTarget::Named(action) => {
                    if no_action_source.is_some_and(|s| binding.source >= s) {
                        continue;
                    }
                    let unbound = unbinds.iter().any(|(depth_unbind, source_unbind, target)| {
                        *target == action
                            && *source_unbind <= binding.source
                            && *depth_unbind >= depth
                    });
                    if unbound {
                        continue;
                    }
                    return Some(binding);
                }
                BoundTarget::Unbind(_) => {}
            }
        }
        None
    }

    fn has_prefix(&self, input: &[Keystroke], stack: &[KeyContext]) -> bool {
        self.bindings.iter().any(|binding| {
            binding.strokes.len() > input.len()
                && binding.strokes.starts_with(input)
                && self.enabled_depth(binding, stack).is_some()
                && !matches!(binding.target, BoundTarget::Unbind(_))
        })
    }

    fn translate_event(
        &mut self,
        ev: &KeyEvent,
        contexts: &[&str],
        page_rows: usize,
    ) -> TranslateOutcome {
        if ev.event_type != KeyEventType::Down {
            return TranslateOutcome::NoMatch;
        }
        if let Some(at) = self.pending_at {
            if at.elapsed() > PENDING_TIMEOUT {
                self.pending.clear();
                self.pending_at = None;
            }
        }
        if matches!(ev.key, Key::Escape) {
            self.pending.clear();
            self.pending_at = None;
        }
        let mut stack: Vec<KeyContext> = Vec::with_capacity(contexts.len() + 1);
        for name in contexts {
            let mut context = KeyContext::default();
            context.idents.push(name.to_string());
            stack.push(context);
        }
        let Some(stroke) = Keystroke::from_event(ev) else {
            return TranslateOutcome::NoMatch;
        };
        let mut input = self.pending.clone();
        input.push(stroke);
        let matched = self
            .best_match(&input, &stack)
            .map(|binding| binding.target.clone());
        if let Some(target) = matched {
            self.pending.clear();
            self.pending_at = None;
            let BoundTarget::Named(name) = target else {
                return TranslateOutcome::NoMatch;
            };
            let Some((cmd, app, is_movement)) = parse_action(&name, page_rows) else {
                return TranslateOutcome::NoMatch;
            };
            return TranslateOutcome::Action(Action {
                cmd,
                extend: is_movement && ev.modifiers.shift,
                app,
            });
        }
        if self.has_prefix(&input, &stack) {
            self.pending = input;
            self.pending_at = Some(Instant::now());
            return TranslateOutcome::Pending;
        }
        if !self.pending.is_empty() {
            self.pending.clear();
            self.pending_at = None;
            let retry = std::slice::from_ref(&stroke);
            let retried = self
                .best_match(retry, &stack)
                .map(|binding| binding.target.clone());
            if let Some(BoundTarget::Named(name)) = retried {
                let Some((cmd, app, is_movement)) = parse_action(&name, page_rows) else {
                    return TranslateOutcome::NoMatch;
                };
                return TranslateOutcome::Action(Action {
                    cmd,
                    extend: is_movement && ev.modifiers.shift,
                    app,
                });
            }
        }
        // Unbound printable text falls through to insert (Zed input
        // handler); chords and Alt combos stay unconsumed.
        let chord = ev.modifiers.command || ev.modifiers.ctrl;
        match ev.key {
            Key::Character(c) if !chord && !ev.modifiers.alt && !c.is_control() => {
                TranslateOutcome::Action(Action {
                    cmd: Cmd::Insert(c.to_string()),
                    extend: false,
                    app: None,
                })
            }
            Key::Space if !chord => TranslateOutcome::Action(Action {
                cmd: Cmd::Insert(" ".into()),
                extend: false,
                app: None,
            }),
            _ => TranslateOutcome::NoMatch,
        }
    }

    /// Display string for an action's current binding (Zed keymap-editor
    /// display prefers the later binding). Used for palette hints.
    pub fn hint_for(&self, action: &str) -> Option<String> {
        let mut hint: Option<String> = None;
        for binding in &self.bindings {
            if let BoundTarget::Named(name) = &binding.target {
                if name == action {
                    hint = Some(Keystroke::display(&binding.strokes));
                }
            }
        }
        hint
    }
}

// MARK: - user file (~/.config/rext/keymap.json, Zed keymap.json shape)

pub struct UserSection {
    context: String,
    bindings: Vec<(String, BoundTarget)>,
    unbind: Vec<(String, String)>,
}

/// Zed `paths::keymap_file`: `~/.config/rext/keymap.json`
/// (`XDG_CONFIG_HOME` wins when set).
pub fn keymap_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(dir).join("rext").join("keymap.json")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("rext")
            .join("keymap.json")
    } else {
        PathBuf::from("rext-keymap.json")
    }
}

/// Zed `initial.json`: starter template written by "Preferences: Open
/// Keymap" when no user file exists yet.
pub fn initial_keymap_text() -> String {
    r#"// rext keymap — same shape as Zed's keymap.json.
// - Keystrokes: modifiers joined by `-`: ctrl, alt, shift, cmd, super.
//   Examples: "ctrl-s", "ctrl-shift-f", "alt-enter", "f8".
// - Sequences: strokes separated by spaces: "ctrl-k ctrl-r".
// - Contexts: Workspace, Editor, Diff, with &&, ||, !, parens, ==, !=, >.
// - Later sections win; your bindings win over the defaults above.
// - "key": null disables a chord; "unbind" disables one action on a chord.
[
  { "context": "Editor", "bindings": { "ctrl-s": "editor::Save" } },
  { "context": "Diff", "bindings": { "ctrl-k ctrl-r": "git::RestoreAndNext" } },
  { "context": "Workspace", "bindings": { "ctrl-p": null } }
]
"#
    .to_string()
}

fn strip_json_comments(text: &str) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == '/' {
            match chars.peek() {
                Some('/') => {
                    for next in chars.by_ref() {
                        if next == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                }
                Some('*') => {
                    chars.next();
                    let mut closed = false;
                    let mut prev = '\0';
                    for next in chars.by_ref() {
                        if prev == '*' && next == '/' {
                            closed = true;
                            break;
                        }
                        prev = next;
                    }
                    if !closed {
                        return Err("unterminated /* comment */ in keymap.json".into());
                    }
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// Parse user keymap text into sections + per-entry errors (Zed partial
/// load: valid bindings apply, bad ones are reported, not fatal).
pub fn parse_user_keymap(text: &str) -> (Vec<UserSection>, Vec<String>) {
    let mut errors = Vec::new();
    let stripped = match strip_json_comments(text) {
        Ok(stripped) => stripped,
        Err(err) => return (Vec::new(), vec![err]),
    };
    let value: serde_json::Value = match serde_json::from_str(&stripped) {
        Ok(value) => value,
        Err(err) => return (Vec::new(), vec![format!("keymap.json: {err}")]),
    };
    let Some(sections) = value.as_array() else {
        return (
            Vec::new(),
            vec!["keymap.json: top level must be an array".into()],
        );
    };
    let mut out = Vec::new();
    for (si, section) in sections.iter().enumerate() {
        let Some(obj) = section.as_object() else {
            errors.push(format!("section {si}: must be an object"));
            continue;
        };
        let context = obj
            .get("context")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut bindings = Vec::new();
        if let Some(map) = obj.get("bindings").and_then(|v| v.as_object()) {
            for (strokes, target) in map {
                if target.is_null() {
                    bindings.push((strokes.clone(), BoundTarget::NoAction));
                } else if let Some(name) = target.as_str() {
                    bindings.push((strokes.clone(), BoundTarget::Named(name.to_string())));
                } else {
                    errors.push(format!(
                        "section {si}: {strokes:?} must be an action name or null"
                    ));
                }
            }
        }
        let mut unbind = Vec::new();
        if let Some(map) = obj.get("unbind").and_then(|v| v.as_object()) {
            for (strokes, target) in map {
                if let Some(name) = target.as_str() {
                    unbind.push((strokes.clone(), name.to_string()));
                } else {
                    errors.push(format!(
                        "section {si}: unbind {strokes:?} must name an action"
                    ));
                }
            }
        }
        out.push(UserSection {
            context,
            bindings,
            unbind,
        });
    }
    (out, errors)
}

/// Load + validate the user file. Unknown action names are reported and
/// skipped (Zed keymap editor only offers registered actions).
pub fn load_user_file(path: &PathBuf) -> (Vec<UserSection>, Vec<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), Vec::new());
        }
        Err(err) => return (Vec::new(), vec![format!("keymap.json: {err}")]),
    };
    let (sections, mut errors) = parse_user_keymap(&text);
    for section in &sections {
        for (strokes, target) in &section.bindings {
            if let BoundTarget::Named(name) = target {
                if parse_action(name, 24).is_none() {
                    errors.push(format!("{strokes:?} names unknown action {name:?}"));
                }
            }
        }
    }
    (sections, errors)
}

pub fn keymap_mtime(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

// MARK: - entry point

/// Zed dispatch entry: reload-on-change, then keymap lookup with the
/// caller's focus contexts (`["Workspace", "Editor"]`,
/// `["Workspace", "Editor", "Diff"]`), then insert fallthrough.
pub fn translate(
    session: &SessionRef,
    ev: &KeyEvent,
    contexts: &[&str],
    page_rows: usize,
) -> TranslateOutcome {
    session.maybe_reload_keymap();
    session
        .keymap
        .borrow_mut()
        .translate_event(ev, contexts, page_rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use repose_core::input::{KeyEventType, Modifiers};

    fn event(key: Key, ctrl: bool, shift: bool, alt: bool) -> KeyEvent {
        // Mirror the real platform: repose `update_modifiers` sets
        // command = ctrl on non-macOS, so tests exercise the same
        // normalization path as live keypresses.
        KeyEvent {
            key,
            modifiers: Modifiers {
                shift,
                ctrl,
                alt,
                meta: false,
                command: if cfg!(target_os = "macos") {
                    false
                } else {
                    ctrl
                },
            },
            is_repeat: false,
            event_type: KeyEventType::Down,
            utf16_code_point: 0,
            physical: None,
        }
    }

    fn stack(names: &[&str]) -> Vec<KeyContext> {
        names
            .iter()
            .map(|name| {
                let mut context = KeyContext::default();
                context.idents.push(name.to_string());
                context
            })
            .collect()
    }

    fn action_name(outcome: TranslateOutcome) -> String {
        match outcome {
            TranslateOutcome::Action(action) => match action.app {
                Some(app) => format!("{app:?}"),
                None => format!("{:?}", action.cmd),
            },
            TranslateOutcome::Pending => "pending".into(),
            TranslateOutcome::NoMatch => "nomatch".into(),
        }
    }

    #[test]
    fn keystroke_parse_and_display() {
        let strokes = Keystroke::parse_sequence("ctrl-shift-f").unwrap();
        assert_eq!(strokes.len(), 1);
        assert!(strokes[0].mods.ctrl && strokes[0].mods.shift);
        assert_eq!(strokes[0].key, KeyName::Char('f'));
        assert_eq!(Keystroke::display(&strokes), "Ctrl+Shift+F");
        let seq = Keystroke::parse_sequence("ctrl-k ctrl-r").unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(Keystroke::display(&seq), "Ctrl+K Ctrl+R");
        assert!(Keystroke::parse_sequence("fn-x").is_err());
        assert!(Keystroke::parse_sequence("ctrl-foo").is_err());
    }

    #[test]
    fn predicate_parse_eval_depth() {
        let stack = stack(&["Workspace", "Editor", "Diff"]);
        let pred = Predicate::parse("Diff").unwrap();
        assert_eq!(pred.depth_of(&stack), Some(3));
        let pred = Predicate::parse("Editor").unwrap();
        assert_eq!(pred.depth_of(&stack), Some(2));
        let pred = Predicate::parse("Workspace > Diff").unwrap();
        assert_eq!(pred.depth_of(&stack), Some(3));
        let pred = Predicate::parse("Editor && Diff").unwrap();
        assert_eq!(pred.depth_of(&stack), None);
        let pred = Predicate::parse("Editor || Pane").unwrap();
        assert!(pred.depth_of(&stack).is_some());
        let pred = Predicate::parse("!Terminal").unwrap();
        assert!(pred.depth_of(&stack).is_some());
    }

    #[test]
    fn defaults_match_old_hardcoded_behavior() {
        let mut keymap = Keymap::with_defaults();
        let editor = ["Workspace", "Editor"];
        let diff = ["Workspace", "Editor", "Diff"];
        let down = |key: Key| event(key, false, false, false);
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('s'), true, false, false),
                &editor,
                24
            )),
            "Save"
        );
        assert_eq!(
            action_name(keymap.translate_event(&down(Key::F(8)), &editor, 24)),
            "nomatch"
        );
        assert_eq!(
            action_name(keymap.translate_event(&down(Key::F(8)), &diff, 24)),
            "GoToHunk"
        );
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('a'), true, false, false),
                &editor,
                24
            )),
            "SelectAll"
        );
        // Typing still falls through.
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('q'), false, false, false),
                &editor,
                24
            )),
            "Insert(\"q\")"
        );
    }

    #[test]
    fn user_overrides_win_and_null_disables() {
        let mut keymap = Keymap::with_defaults();
        let (sections, errors) = parse_user_keymap(
            r#"[
            { "context": "Editor", "bindings": { "ctrl-s": "editor::Undo", "ctrl-a": null } }
        ]"#,
        );
        assert!(errors.is_empty());
        assert!(keymap.set_user_bindings(sections).is_empty());
        let editor = ["Workspace", "Editor"];
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('s'), true, false, false),
                &editor,
                24
            )),
            "Undo"
        );
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('a'), true, false, false),
                &editor,
                24
            )),
            "nomatch"
        );
    }

    #[test]
    fn multistroke_chord_needs_pending() {
        let mut keymap = Keymap::with_defaults();
        let diff = ["Workspace", "Editor", "Diff"];
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('k'), true, false, false),
                &diff,
                24
            )),
            "pending"
        );
        // Zed GitDiff context: ctrl-k ctrl-r is RestoreAndNext.
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('r'), true, false, false),
                &diff,
                24
            )),
            "RestoreHunkAndNext"
        );
    }

    #[test]
    fn ctrl_chord_matches_despite_platform_command_mirror() {
        // Live regression: repose sets command=true alongside ctrl on
        // Linux, which used to make every Ctrl binding NoMatch.
        let mut keymap = Keymap::with_defaults();
        let editor = ["Workspace", "Editor"];
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('f'), true, false, false),
                &editor,
                24
            )),
            "ToggleFind"
        );
        assert_eq!(
            action_name(keymap.translate_event(
                &event(Key::Character('p'), true, false, false),
                &editor,
                24
            )),
            "TogglePalette"
        );
    }

    #[test]
    fn comment_stripping_keeps_strings() {
        let (sections, errors) = parse_user_keymap(
            "// lead\n[ /* mid */ { \"context\": \"Editor\", \"bindings\": { \"ctrl-s\": \"editor::Save\" } } ]",
        );
        assert!(errors.is_empty());
        assert_eq!(sections.len(), 1);
        let (sections, errors) = parse_user_keymap(r#"[ {"a": "http://x"} ]"#);
        assert!(errors.is_empty());
        assert_eq!(sections.len(), 1);
    }
    #[test]
    fn replace_actions_parse() {
        assert!(matches!(
            parse_action("search::ToggleReplace", 24),
            Some((_, Some(AppAction::ToggleReplace), _))
        ));
        assert!(matches!(
            parse_action("search::ReplaceNext", 24),
            Some((_, Some(AppAction::ReplaceNext), _))
        ));
        assert!(matches!(
            parse_action("search::ReplaceAll", 24),
            Some((_, Some(AppAction::ReplaceAll), _))
        ));
    }

    #[test]
    fn ctrl_h_toggles_replace() {
        let mut keymap = Keymap::with_defaults();
        let editor = ["Workspace", "Editor"];
        let outcome =
            keymap.translate_event(&event(Key::Character('h'), true, false, false), &editor, 24);
        assert!(matches!(
            outcome,
            TranslateOutcome::Action(Action {
                app: Some(AppAction::ToggleReplace),
                ..
            })
        ));
    }
}
