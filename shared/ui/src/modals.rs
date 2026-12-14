//! Command palette, Settings, Problem Report, Confirmation Dialog, and More menu overlays.

use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::areas::dialogs_view;
use crate::components::{BtnKind, DivWhenExt, clickable_btn, setting_row, text_field_box, toggle_switch};
use crate::model::{AppModel, DialogVm, PaletteVm, SettingsVm, UiAction};
use crate::text_input::{FieldFocus, TextFieldId};
use crate::theme::{AccentColor, BackdropMode, Palette, ThemeFlavor, parse_hex_rgb, with_alpha};
use gpui::{
    CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

/// Renders the Ctrl+K command palette overlay.
pub fn render_palette_modal(
    pal: &PaletteVm,
    focus: &FieldFocus,
    p: &Palette,
    on_focus_field: impl Fn(TextFieldId, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_close = emit_clone();
    let mut rows =
        // One height whatever is listed, so the palette doesn't jump as it fills and as it filters.
        div().id("pal-rows").w_full().h(px(320.0)).overflow_y_scroll().flex().flex_col().gap(px(4.0));

    for (idx, entry) in pal.entries.iter().take(12).enumerate() {
        let selected = idx == pal.selected;
        let key = entry.key.clone();
        let e_run = emit_clone();
        let mut item = div()
            .id(SharedString::from(format!("pal-item-{idx}")))
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .flex()
            .items_center()
            .justify_between()
            .when(selected, |d| d.bg(p.accent_bg).border_color(p.accent))
            .when(!selected, |d| d.bg(gpui::rgba(0x00000000)).border_color(gpui::rgba(0x00000000)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if entry.enabled { p.text } else { p.muted })
                            .child(format!("{} · {}", entry.group, entry.title)),
                    )
                    .when(!entry.subtitle.is_empty(), |col| {
                        col.child(
                            div().text_size(px(11.0)).text_color(p.subtext).child(entry.subtitle.clone()),
                        )
                    }),
            );

        if !entry.shortcut.is_empty() {
            item = item.child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(p.surface0)
                    .text_size(px(10.5))
                    .text_color(p.muted)
                    .child(entry.shortcut.clone()),
            );
        }
        if entry.enabled {
            item = item
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.bg(p.hover_bg))
                .on_click(move |_, w, cx| e_run(UiAction::PaletteRunKey(key.clone()), w, cx));
        }
        rows = rows.child(item);
    }

    // The host's list comes a frame after the palette opens: "no match" is only for a search.
    if pal.entries.is_empty() && !pal.query.is_empty() {
        rows = rows.child(
            div()
                .py(px(18.0))
                .text_center()
                .text_size(px(12.5))
                .text_color(p.muted)
                .child("No matching actions."),
        );
    }

    let box_el = div()
        .id("modal-palette")
        .w(px(540.0))
        .rounded(px(14.0))
        .bg(p.modal_bg)
        .shadow_xl()
        .border_1()
        .border_color(p.border_strong)
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().child(text_field_box(
                    "pal-query",
                    TextFieldId::PaletteSearch,
                    &pal.query,
                    "Type a command or machine name...",
                    focus,
                    p,
                    on_focus_field,
                )))
                .child(clickable_btn("pal-esc", "Esc", BtnKind::Secondary, true, p, move |_, w, cx| {
                    e_close(UiAction::CloseModal, w, cx)
                })),
        )
        .child(rows);

    div().child(box_el)
}

/// Renders the Settings modal sheet.
pub fn render_settings_modal(
    model: &AppModel,
    st: &SettingsVm,
    focus: &FieldFocus,
    p: &Palette,
    on_focus_field: impl Fn(TextFieldId, &mut gpui::Window, &mut gpui::App) + Clone + 'static,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_close = emit_clone();
    let e_auto = emit_clone();
    let e_auto_upd = emit_clone();
    let e_look = emit_clone();
    let e_cancel_upd = emit_clone();
    let e_later_upd = emit_clone();
    let e_notes = emit_clone();
    let e_mcp = emit_clone();
    let e_licences = emit_clone();
    let e_report = emit_clone();
    let mcp_cfg = st.mcp_config_json.clone();

    let mut theme_row = div().flex().items_center().justify_end().gap(px(4.0));
    for fl in [ThemeFlavor::System, ThemeFlavor::Dark, ThemeFlavor::Light, ThemeFlavor::Custom] {
        let active = model.theme == fl;
        let e = emit_clone();
        theme_row = theme_row.child(clickable_btn(
            SharedString::from(format!("st-th-{}", fl.label())),
            fl.label(),
            if active { BtnKind::Primary } else { BtnKind::Secondary },
            true,
            p,
            move |_, w, cx| e(UiAction::SetTheme(fl), w, cx),
        ));
    }

    let mut accent_row = div().flex().items_center().gap(px(4.0));
    for ac in [AccentColor::Blue, AccentColor::Mauve, AccentColor::Lavender] {
        let active = model.accent == ac;
        let e = emit_clone();
        accent_row = accent_row.child(clickable_btn(
            SharedString::from(format!("st-ac-{}", ac.label())),
            ac.label(),
            if active { BtnKind::Primary } else { BtnKind::Secondary },
            true,
            p,
            move |_, w, cx| e(UiAction::SetAccent(ac), w, cx),
        ));
    }

    let mut backdrop_row = div().flex().items_center().gap(px(4.0));
    for bd in [BackdropMode::FrostedGlass, BackdropMode::Subtle, BackdropMode::Solid] {
        let active = model.backdrop == bd;
        let e = emit_clone();
        backdrop_row = backdrop_row.child(clickable_btn(
            SharedString::from(format!("st-bd-{}", bd.label())),
            bd.label(),
            if active { BtnKind::Primary } else { BtnKind::Secondary },
            true,
            p,
            move |_, w, cx| e(UiAction::SetBackdrop(bd), w, cx),
        ));
    }

    let mut when_row = div().flex().items_center().gap(px(4.0));
    for (id, label) in &st.when_out_options {
        let active = *id == st.when_out;
        let id_val = id.clone();
        let e = emit_clone();
        when_row = when_row.child(clickable_btn(
            SharedString::from(format!("st-wo-{id}")),
            label,
            if active { BtnKind::Primary } else { BtnKind::Secondary },
            true,
            p,
            move |_, w, cx| e(UiAction::SetWhenOut(id_val.clone()), w, cx),
        ));
    }

    let update_btn = match st.update_action.as_deref() {
        Some("download") => clickable_btn(
            "st-upd-dl",
            "Download Update",
            BtnKind::Primary,
            !st.update_busy,
            p,
            move |_, w, cx| e_look(UiAction::DownloadUpdate, w, cx),
        ),
        Some("apply") => clickable_btn(
            "st-upd-apply",
            "Install & Restart",
            BtnKind::Primary,
            !st.update_busy,
            p,
            move |_, w, cx| e_look(UiAction::ApplyUpdate, w, cx),
        ),
        _ => clickable_btn(
            "st-upd-check",
            "Check Now",
            BtnKind::Secondary,
            !st.update_busy,
            p,
            move |_, w, cx| e_look(UiAction::LookForUpdate, w, cx),
        ),
    };

    let update_ctrl = {
        let mut row = div().flex().items_center().gap(px(6.0));
        row = row.child(update_btn);
        if st.can_cancel_update {
            row = row.child(clickable_btn(
                "st-upd-cancel",
                "Cancel",
                BtnKind::Ghost,
                true,
                p,
                move |_, w, cx| e_cancel_upd(UiAction::CancelUpdate, w, cx),
            ));
        }
        if st.can_later_update {
            row = row.child(clickable_btn(
                "st-upd-later",
                "Later",
                BtnKind::Ghost,
                true,
                p,
                move |_, w, cx| e_later_upd(UiAction::LaterUpdate, w, cx),
            ));
        }
        if st.release_notes_version.is_some() {
            row = row.child(clickable_btn(
                "st-upd-notes",
                "Release Notes",
                BtnKind::Secondary,
                true,
                p,
                move |_, w, cx| e_notes(UiAction::OpenReleaseNotes, w, cx),
            ));
        }
        row
    };

    let mut scroll = div()
        .id("settings-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .overflow_x_hidden()
        .pr(px(4.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(setting_row("Theme", "Appearance across sidebar and cards", theme_row.into_any_element(), p));

    if model.theme == ThemeFlavor::Custom {
        let ct = &model.custom_theme;
        let e_pd = emit_clone();
        let e_pl = emit_clone();
        let color_ctrl = |id: &'static str, field: TextFieldId, val: &str, hint: &'static str| {
            let parsed = parse_hex_rgb(val);
            let swatch = div()
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(6.0))
                .flex_shrink_0()
                .border_1()
                .border_color(if parsed.is_some() { p.border_strong } else { p.red })
                .bg(parsed.map(|c| with_alpha(c, 1.0)).unwrap_or(p.surface0));
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(swatch)
                .child(div().w(px(120.0)).child(text_field_box(
                    id,
                    field,
                    val,
                    hint,
                    focus,
                    p,
                    on_focus_field.clone(),
                )))
                .into_any_element()
        };
        scroll = scroll
            .child(setting_row(
                "Custom starter preset",
                "Enter #RRGGBB hex colors below or reset to a starter palette",
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(clickable_btn(
                        "st-ct-dark",
                        "Start from Dark",
                        BtnKind::Secondary,
                        true,
                        p,
                        move |_, w, cx| e_pd(UiAction::ApplyCustomThemePreset("dark".into()), w, cx),
                    ))
                    .child(clickable_btn(
                        "st-ct-light",
                        "Start from Light",
                        BtnKind::Secondary,
                        true,
                        p,
                        move |_, w, cx| e_pl(UiAction::ApplyCustomThemePreset("light".into()), w, cx),
                    ))
                    .into_any_element(),
                p,
            ))
            .child(setting_row(
                "Background color",
                "Main window & sidebar base (#RRGGBB)",
                color_ctrl("st-c-bg", TextFieldId::CustomBgColor, &ct.bg, "#050507"),
                p,
            ))
            .child(setting_row(
                "Surface / card color",
                "Cards and popups (#RRGGBB)",
                color_ctrl("st-c-surf", TextFieldId::CustomSurfaceColor, &ct.surface, "#111116"),
                p,
            ))
            .child(setting_row(
                "Text color",
                "Primary readable text (#RRGGBB)",
                color_ctrl("st-c-text", TextFieldId::CustomTextColor, &ct.text, "#f2f4f8"),
                p,
            ))
            .child(setting_row(
                "Accent color",
                "Active buttons and highlights (#RRGGBB)",
                color_ctrl("st-c-acc", TextFieldId::CustomAccentColor, &ct.accent, "#89b4fa"),
                p,
            ));
    } else {
        scroll =
            scroll.child(setting_row("Accent", "Active highlight color", accent_row.into_any_element(), p));
    }

    scroll = scroll
        .child(setting_row(
            "Backdrop",
            "Desktop frosted glass translucency",
            backdrop_row.into_any_element(),
            p,
        ))
        .children(
            model
                .host
                .backdrop_note
                .clone()
                .map(|note| div().pb(px(8.0)).text_size(px(11.5)).text_color(p.muted).child(note)),
        )
        .child(setting_row(
            &model.host.autostart_title,
            &model.host.autostart_note,
            toggle_switch("st-autostart", st.autostart, true, p, move |_, w, cx| {
                e_auto(UiAction::ToggleAppAutostart, w, cx)
            })
            .into_any_element(),
            p,
        ))
        .children(dialogs_view::settings_rows(&model.areas.dialogs, p, emit_clone))
        .children(model.areas.dialogs.mac_settings.as_ref().map_or_else(Vec::new, |mac| {
            let focus_clone = focus.clone();
            dialogs_view::mac_settings_rows(mac, model, &focus_clone, p, on_focus_field.clone(), emit_clone)
        }))
        .child(setting_row("Updates", &st.update_status, update_ctrl.into_any_element(), p));

    if st.installed {
        scroll = scroll
            .child(setting_row(
                "Look for updates automatically",
                if st.look_env_disabled {
                    "Turned off by GUESTHOUSE_UPDATE_CHECK=0."
                } else {
                    "Check on startup and once a day while open."
                },
                toggle_switch("st-auto-upd", st.look_by_itself, !st.look_env_disabled, p, move |_, w, cx| {
                    e_auto_upd(UiAction::ToggleAutoUpdate, w, cx)
                })
                .into_any_element(),
                p,
            ))
            .child(setting_row(
                "When an update is out",
                "Never installs or stops running machines without asking.",
                when_row.into_any_element(),
                p,
            ));
    }

    scroll = scroll
        .child(setting_row(
            &model.host.mcp_settings_title,
            &model.host.mcp_settings_note,
            clickable_btn(
                "st-copy-mcp",
                "Copy MCP Config",
                BtnKind::Secondary,
                !mcp_cfg.is_empty(),
                p,
                move |_, w, cx| e_mcp(UiAction::CopyText(mcp_cfg.clone()), w, cx),
            )
            .into_any_element(),
            p,
        ))
        .child(setting_row(
            "About & Help",
            &st.app_version,
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(clickable_btn(
                    "st-licences",
                    "Licences",
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_licences(UiAction::OpenLicences, w, cx),
                ))
                .child(clickable_btn(
                    "st-report",
                    "Send Report...",
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_report(UiAction::OpenReport, w, cx),
                ))
                .into_any_element(),
            p,
        ));

    let sheet = div()
        .id("modal-settings")
        .w(px(740.0))
        .max_h(px(620.0))
        .rounded(px(14.0))
        .bg(p.modal_bg)
        .shadow_xl()
        .border_1()
        .border_color(p.border_strong)
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text)
                        .child("Settings"),
                )
                .child(clickable_btn("st-close", "×", BtnKind::Ghost, true, p, move |_, w, cx| {
                    e_close(UiAction::CloseModal, w, cx)
                })),
        )
        .child(scroll);

    div().child(sheet)
}

/// Renders a confirmation prompt modal dialog.
pub fn render_confirm_dialog(
    dlg: &DialogVm,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let e_cancel = emit_clone();
    let e_confirm = emit_clone();

    let box_el = div()
        .id("modal-confirm")
        .w(px(440.0))
        .rounded(px(14.0))
        .bg(p.modal_bg)
        .shadow_xl()
        .border_1()
        .border_color(p.border_strong)
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .child(dlg.title.clone()),
        )
        .child(div().text_size(px(13.0)).text_color(p.subtext).child(dlg.body.clone()))
        .child(
            div()
                .w_full()
                .pt(px(6.0))
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(clickable_btn(
                    "dlg-cancel",
                    &dlg.cancel_label,
                    BtnKind::Secondary,
                    true,
                    p,
                    move |_, w, cx| e_cancel(UiAction::CancelDialog, w, cx),
                ))
                .child(clickable_btn(
                    "dlg-confirm",
                    &dlg.confirm_label,
                    if dlg.destructive { BtnKind::Danger } else { BtnKind::Primary },
                    dlg.confirm_enabled,
                    p,
                    move |_, w, cx| e_confirm(UiAction::ConfirmDialog, w, cx),
                )),
        );

    div().child(box_el)
}

/// Renders the anchored More (`···`) menu popover near the top-right titlebar.
pub fn render_more_menu(
    model: &AppModel,
    p: &Palette,
    emit_clone: impl Fn() -> Box<dyn Fn(UiAction, &mut gpui::Window, &mut gpui::App)> + Copy,
) -> Div {
    let Some(m) = model.current_machine() else {
        if !model.areas.dialogs.menu {
            return div();
        }
        // The host's main menu with no machine chosen: the app's entries only.
        return div().child(popover(p).children(dialogs_view::menu_entries(
            false,
            model.areas.dialogs.hide_run_setup,
            p,
            emit_clone,
        )));
    };
    let name_del = m.key().to_owned();
    let e_del = emit_clone();
    let e_rep = emit_clone();
    let e_set = emit_clone();

    let mut menu = popover(p);

    // Shut Down, Restart and the forced two, where the host offers them; Delete below a line.
    for (n, entry) in m.power_menu.iter().enumerate() {
        let emit = emit_clone();
        let action = UiAction::Dialogs(DialogsAction::Mac(MacUiAction::Power(m.key().to_owned(), entry.ask)));
        menu = menu.child(clickable_btn(
            SharedString::from(format!("more-power-{n}")),
            &entry.label,
            BtnKind::Ghost,
            entry.enabled,
            p,
            move |_, w, cx| emit(action.clone(), w, cx),
        ));
    }
    if !m.power_menu.is_empty() && m.can_delete {
        menu = menu.child(div().h(px(1.0)).mx(px(4.0)).my(px(2.0)).bg(p.border));
    }
    if m.can_delete {
        menu = menu.child(clickable_btn(
            "more-delete",
            "Delete Machine...",
            BtnKind::Danger,
            true,
            p,
            move |_, w, cx| e_del(UiAction::AskDeleteMachine(name_del.clone()), w, cx),
        ));
    }
    if model.areas.dialogs.menu {
        // The host's main menu (the Linux or Mac app's), in place of the two entries below.
        return div().child(menu.children(dialogs_view::menu_entries(
            m.can_delete || !m.power_menu.is_empty(),
            model.areas.dialogs.hide_run_setup,
            p,
            emit_clone,
        )));
    }
    menu = menu
        .child(clickable_btn("more-settings", "Settings...", BtnKind::Ghost, true, p, move |_, w, cx| {
            e_set(UiAction::OpenSettings, w, cx)
        }))
        .child(clickable_btn("more-report", "Send Report...", BtnKind::Ghost, true, p, move |_, w, cx| {
            e_rep(UiAction::OpenReport, w, cx)
        }));

    div().child(menu)
}

fn popover(p: &Palette) -> gpui::Stateful<Div> {
    div()
        .id("more-popover")
        .w(px(200.0))
        .rounded(px(10.0))
        .bg(p.modal_bg)
        .shadow_lg()
        .border_1()
        .border_color(p.border_strong)
        .p(px(6.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
}
