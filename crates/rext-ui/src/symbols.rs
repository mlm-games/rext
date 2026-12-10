#![allow(non_snake_case)]

use repose_core::{
    AlignItems, AlignSelf, Dp, JustifyContent, Modifier, UnitExt, View, remember_with_key, theme,
};
use repose_material::material3::{
    IconButton, IconButtonConfig, TooltipBox, TooltipConfig, TooltipState,
};
use repose_material::{Icon, Symbol};
use repose_ui::{Text, TextStyle, ViewExt};
use std::rc::Rc;

repose_material::material_symbols! {
    menu:                '\u{e5d2}',
    undo:                '\u{e166}',
    redo:                '\u{e15a}',
    play_arrow:          '\u{e037}',
    pause:               '\u{e034}',
    save:                '\u{e161}',
    folder:              '\u{e2c7}',
    folder_open:         '\u{e2c8}',
    more_vert:           '\u{e5d4}',
    more_horiz:          '\u{e5d3}',
    add:                 '\u{e145}',
    remove:              '\u{e15b}',
    close:               '\u{e5cd}',
    check:               '\u{e5ca}',
    check_box:           '\u{e834}',
    check_box_outline_blank: '\u{e835}',
    indeterminate_check_box: '\u{e909}',
    edit:                '\u{e3c9}',
    terminal:            '\u{eb83}',
    warning:             '\u{e002}',
    error:               '\u{e000}',
    difference:          '\u{e43f}',
    vertical_split:       '\u{e949}',
    splitscreen:          '\u{e94a}',
    expand_more:         '\u{e5cf}',
    expand_less:         '\u{e5ce}',
    chevron_right:       '\u{e5cc}',
    unfold_more:         '\u{e7b2}',
    unfold_less:         '\u{e7b3}',
    sync:                '\u{e627}',
    cloud_upload:        '\u{e2c3}',
    cloud_download:      '\u{e2c0}',
    swap_vert:           '\u{e8d5}',
    history:             '\u{e863}',
    delete:              '\u{e872}',
    restore:             '\u{e8b3}',
    content_copy:        '\u{e14d}',
    search:              '\u{e8b6}',
    tune:                '\u{e429}',
    hash:                '\u{e164}',
    tag:                 '\u{e5d9}',
    branch:              '\u{e065}',
    commit:              '\u{e893}',
    push:                '\u{e2c6}',
    stash:               '\u{e8b3}',
    list:                '\u{e896}',
    account_tree:        '\u{e97a}',
    sort_by_alpha:       '\u{e053}',
    filter_list:         '\u{e152}',
    done_all:            '\u{e877}',
    remove_done:         '\u{e9d3}',
    file_open:           '\u{eaf3}',
    open_in_new:         '\u{e89e}',
    amend:               '\u{e3c9}',
}

pub fn AppIcon(symbol: Symbol, size: f32) -> View {
    Icon(symbol).size(size.sp()).single_line()
}

pub fn MutedIcon(symbol: Symbol, size: f32) -> View {
    AppIcon(symbol, size).color(theme().on_surface_variant)
}

pub fn CompactIconAction(
    symbol: Symbol,
    tooltip: &'static str,
    on_click: impl Fn() + 'static,
) -> View {
    CompactIconActionWithKey(tooltip, symbol, tooltip, on_click)
}

pub fn CompactIconActionWithKey(
    key: impl Into<String>,
    symbol: Symbol,
    tooltip: &'static str,
    on_click: impl Fn() + 'static,
) -> View {
    let tooltip_state = remember_with_key(key, TooltipState::new);

    TooltipBox(
        tooltip,
        tooltip_state.clone(),
        Modifier::new().align_self(AlignSelf::CENTER),
        repose_ui::Box(
            Modifier::new()
                .size(Dp(24.0), Dp(24.0))
                .clip_rounded(Dp(6.0))
                .align_items(AlignItems::CENTER)
                .justify_content(JustifyContent::CENTER)
                .on_click(move || on_click()),
        )
        .child(AppIcon(symbol, 16.0).color(theme().on_surface_variant)),
        TooltipConfig::default(),
    )
}

pub fn ToolAction(
    symbol: Symbol,
    label: &'static str,
    selected: bool,
    on_click: impl Fn() + 'static,
) -> View {
    let tooltip_state = remember_with_key(format!("tool_tip_{label}"), TooltipState::new);

    let config = IconButtonConfig {
        container_size: Some(40.0.dp()),
        shape_radius: Some(12.0.dp()),
        ..Default::default()
    };

    let button = if selected {
        repose_material::material3::FilledTonalIconButton(AppIcon(symbol, 22.0), on_click, config)
    } else {
        IconButton(AppIcon(symbol, 22.0), on_click, config)
    };

    TooltipBox(
        label,
        tooltip_state.clone(),
        Modifier::new(),
        button,
        TooltipConfig::default(),
    )
}

pub fn StatusChip(
    label: impl Into<String>,
    bg: repose_core::Color,
    fg: repose_core::Color,
) -> View {
    Text(label.into())
        .size(theme().typography.label_small)
        .color(fg)
        .modifier(
            Modifier::new()
                .padding_values(repose_core::PaddingValues {
                    left: Dp(8.0),
                    right: Dp(8.0),
                    top: Dp(4.0),
                    bottom: Dp(4.0),
                })
                .background(bg)
                .clip_rounded(Dp(12.0)),
        )
}

pub fn tip_box(key: String, text: impl Into<String>, content: View) -> View {
    tip_box_mod(key, text, Modifier::new(), content)
}

pub fn tip_box_mod(
    key: String,
    text: impl Into<String>,
    modifier: Modifier,
    content: View,
) -> View {
    let state = remember_with_key(key, TooltipState::new);
    TooltipBox(
        text,
        state.clone(),
        modifier,
        content,
        TooltipConfig::default(),
    )
}

pub fn labeled_toggle(
    checked: Option<bool>,
    label: &'static str,
    tip: &'static str,
    on_click: Rc<dyn Fn()>,
) -> View {
    let icon = match checked {
        Some(true) => Symbols::check_box,
        Some(false) => Symbols::check_box_outline_blank,
        None => Symbols::indeterminate_check_box,
    };
    let key = format!("git_toggle_{label}");
    let state = remember_with_key(key.clone(), TooltipState::new);
    let th = theme();
    TooltipBox(
        tip,
        state.clone(),
        Modifier::new(),
        repose_ui::Box(
            Modifier::new()
                .height(Dp(28.0))
                .clip_rounded(Dp(6.0))
                .gap(Dp(4.0))
                .align_items(repose_core::AlignItems::CENTER)
                .padding_values(repose_core::PaddingValues {
                    left: Dp(6.0),
                    right: Dp(8.0),
                    top: Dp(0.0),
                    bottom: Dp(0.0),
                })
                .on_click(move || on_click()),
        )
        .child((
            Icon(icon).size(14.0.sp()).color(if checked == Some(false) {
                th.on_surface_variant
            } else {
                th.primary
            }),
            Text(label.to_string())
                .size(12.0.sp())
                .color(th.on_surface_variant),
        )),
        TooltipConfig::default(),
    )
}
