use std::rc::Rc;

use clipboardx_model::{
    AppConfig, CapsuleExpandTrigger, HotkeyTriggerMode, PasteActionMode, WindowBlurBehavior,
    WindowPopupPosition,
};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, FontWeight, SharedString, Window, div, px};
use rust_i18n::t;

use crate::icons::was_blind_drag_consumed;
use crate::state::HotkeySlot;
use crate::theme::{ThemePalette, mono_font_family};

use super::SettingsView;
use super::shared::{clean_segment_bar, clean_toggle_row, section_header, soft_group};

const PIN_OPACITY_PRESETS: &[u8] = &[100, 90, 80];

impl SettingsView {
    /// Renders General, Hotkeys, Popup Position, Pin Sticker, and Behavior settings.
    pub(super) fn render_general(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_blur = Rc::clone(&self.runtime);
        let rt_cap_trig = Rc::clone(&self.runtime);
        let rt_trig = Rc::clone(&self.runtime);

        div()
            .flex()
            .flex_col()
            .gap(px(11.0))
            .child(self.render_hotkeys_header(palette, cx))
            .child(self.render_hotkeys_group(cfg, palette, cx))
            .child(section_header(
                &t!("settings.general.hotkey_mode"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.mode_hybrid").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::SmartHybrid,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::SmartHybrid
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_toggle").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::Toggle,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_trig);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.hotkey_trigger_mode = HotkeyTriggerMode::Toggle
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.mode_hold").to_string(),
                        cfg.hotkey_trigger_mode == HotkeyTriggerMode::HoldToPeek,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_trig.update_config(|c| {
                                c.hotkey_trigger_mode = HotkeyTriggerMode::HoldToPeek
                            });
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .child(section_header(
                &t!("settings.general.popup_position"),
                Some(
                    div()
                        .text_size(px(9.5))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .child(t!("settings.general.popup_position_hint").to_string())
                        .into_any_element(),
                ),
                palette,
            ))
            .child(self.render_popup_position_cards(cfg, palette, cx))
            .child(section_header(
                &t!("settings.general.blur_behavior"),
                None,
                palette,
            ))
            .child(clean_segment_bar(
                palette.bg_code,
                vec![
                    (
                        t!("settings.general.blur_capsule").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                        Rc::new(cx.listener({
                            let rt = Rc::clone(&rt_blur);
                            move |_, _, _, cx| {
                                rt.update_config(|c| {
                                    c.blur_behavior = WindowBlurBehavior::DockRightCapsule
                                });
                                cx.notify();
                            }
                        })),
                    ),
                    (
                        t!("settings.general.blur_auto_hide").to_string(),
                        cfg.blur_behavior == WindowBlurBehavior::AutoHide,
                        Rc::new(cx.listener(move |_, _, _, cx| {
                            rt_blur
                                .update_config(|c| c.blur_behavior = WindowBlurBehavior::AutoHide);
                            cx.notify();
                        })),
                    ),
                ],
                palette,
            ))
            .when(
                cfg.blur_behavior == WindowBlurBehavior::DockRightCapsule,
                |el| {
                    el.child(section_header(
                        &t!("settings.general.capsule_trigger"),
                        None,
                        palette,
                    ))
                    .child(clean_segment_bar(
                        palette.bg_code,
                        vec![
                            (
                                t!("settings.general.capsule_trigger_hover").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Hover,
                                Rc::new(cx.listener({
                                    let rt = Rc::clone(&rt_cap_trig);
                                    move |_, _, _, cx| {
                                        rt.update_config(|c| {
                                            c.capsule_expand_trigger = CapsuleExpandTrigger::Hover
                                        });
                                        cx.notify();
                                    }
                                })),
                            ),
                            (
                                t!("settings.general.capsule_trigger_click").to_string(),
                                cfg.capsule_expand_trigger == CapsuleExpandTrigger::Click,
                                Rc::new(cx.listener(move |_, _, _, cx| {
                                    rt_cap_trig.update_config(|c| {
                                        c.capsule_expand_trigger = CapsuleExpandTrigger::Click
                                    });
                                    cx.notify();
                                })),
                            ),
                        ],
                        palette,
                    ))
                },
            )
            .child(section_header(
                &t!("settings.general.pin_sticker_title"),
                Some(
                    div()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(palette.bg_elevated)
                        .font_family(mono_font_family())
                        .text_size(px(9.5))
                        .line_height(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_secondary)
                        .child(if cfg!(target_os = "macos") {
                            "Cmd + T"
                        } else {
                            "Ctrl + T"
                        })
                        .into_any_element(),
                ),
                palette,
            ))
            .child(self.render_pin_sticker_group(cfg, palette, cx))
            .child(self.render_behavior_toggles_group(cfg, palette, cx))
            .into_any_element()
    }

    fn render_hotkeys_header(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_reset_hk = Rc::clone(&self.runtime);
        section_header(
            "全局快捷键",
            Some(
                div()
                    .id("settings-reset-hotkeys")
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .line_height(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .hover(|s| s.text_color(palette.accent_blue))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !was_blind_drag_consumed() {
                            this.stop_hotkey_recording();
                            this.hotkey_error = rt_reset_hk.reset_default_hotkeys().err();
                            cx.notify();
                        }
                    }))
                    .child(t!("settings.general.reset_hotkeys").to_string())
                    .into_any_element(),
            ),
            palette,
        )
    }

    fn render_hotkeys_group(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        soft_group(10.0, 14.0, 8.0, palette)
            .child(interactive_hotkey_row(
                "hotkey-row-toggle",
                &t!("settings.general.hotkeys_toggle"),
                &cfg.toggle_hotkey,
                self.recording_hotkey == Some(HotkeySlot::Toggle),
                palette,
                cx.listener(|this, _, window, cx| {
                    this.begin_hotkey_recording(HotkeySlot::Toggle, window, cx);
                }),
            ))
            .child(interactive_hotkey_row(
                "hotkey-row-compact",
                &t!("settings.general.hotkeys_compact"),
                &cfg.compact_hotkey,
                self.recording_hotkey == Some(HotkeySlot::Compact),
                palette,
                cx.listener(|this, _, window, cx| {
                    this.begin_hotkey_recording(HotkeySlot::Compact, window, cx);
                }),
            ))
            .child(interactive_hotkey_row(
                "hotkey-row-pause",
                &t!("settings.general.hotkeys_pause"),
                &cfg.pause_hotkey,
                self.recording_hotkey == Some(HotkeySlot::Pause),
                palette,
                cx.listener(|this, _, window, cx| {
                    this.begin_hotkey_recording(HotkeySlot::Pause, window, cx);
                }),
            ))
            .when_some(self.hotkey_error.clone(), |el, err| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.accent_red)
                        .child(err),
                )
            })
            .when(self.runtime.is_hotkey_hook_active(), |el| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .text_color(palette.text_muted)
                        .child(t!("settings.general.hotkey_system_hook_active").to_string()),
                )
            })
            .into_any_element()
    }

    fn render_popup_position_cards(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .children(WindowPopupPosition::ALL.chunks(2).map(|row| {
                div().w_full().flex().items_stretch().gap(px(7.0)).children(
                    row.iter().copied().map(|pos| {
                        let active = cfg.popup_position == pos;
                        let rt_pos = Rc::clone(&self.runtime);
                        div()
                            .id(SharedString::from(format!("popup-pos-{}", pos.i18n_key())))
                            .cursor_pointer()
                            .flex_1()
                            .min_w_0()
                            .rounded(px(9.0))
                            .bg(if active {
                                palette.bg_selected
                            } else {
                                palette.bg_window
                            })
                            .hover(|s| if active { s } else { s.bg(palette.bg_hover) })
                            .px(px(10.0))
                            .py(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if !was_blind_drag_consumed() {
                                    rt_pos.update_config(|c| c.popup_position = pos);
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .line_height(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if active {
                                                palette.accent_blue
                                            } else {
                                                palette.text_primary
                                            })
                                            .child(t!(pos.i18n_key()).to_string()),
                                    )
                                    .child(
                                        div().size(px(6.5)).flex_shrink_0().rounded(px(99.0)).bg(
                                            if active {
                                                palette.accent_blue
                                            } else {
                                                palette.bg_elevated
                                            },
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .text_color(if active {
                                        palette.text_secondary
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(t!(pos.desc_i18n_key()).to_string()),
                            )
                    }),
                )
            }))
            .into_any_element()
    }

    fn render_pin_sticker_group(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        soft_group(10.0, 14.0, 10.0, palette)
            .child(clean_toggle_row(
                "toggle-pin-dblclick",
                &t!("settings.general.pin_dblclick_close"),
                &t!("settings.general.pin_dblclick_close_sub"),
                cfg.pin_double_click_close,
                palette,
                cx.listener({
                    let rt = Rc::clone(&self.runtime);
                    move |_, _, _, cx| {
                        rt.update_config(|c| {
                            c.pin_double_click_close = !c.pin_double_click_close;
                        });
                        cx.notify();
                    }
                }),
            ))
            .child(clean_toggle_row(
                "toggle-pin-hide-panel",
                &t!("settings.general.pin_hide_panel"),
                &t!("settings.general.pin_hide_panel_sub"),
                cfg.pin_hide_panel_after_pin,
                palette,
                cx.listener({
                    let rt = Rc::clone(&self.runtime);
                    move |_, _, _, cx| {
                        rt.update_config(|c| {
                            c.pin_hide_panel_after_pin = !c.pin_hide_panel_after_pin;
                        });
                        cx.notify();
                    }
                }),
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(t!("settings.general.pin_default_opacity").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .line_height(px(13.0))
                                    .text_color(palette.text_muted)
                                    .child(
                                        t!("settings.general.pin_default_opacity_sub").to_string(),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .children(PIN_OPACITY_PRESETS.iter().copied().map(|pct| {
                                let sel = cfg.pin_default_opacity_percent == pct;
                                let rt = Rc::clone(&self.runtime);
                                div()
                                    .id(SharedString::from(format!("pin-opacity-{pct}")))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(if sel {
                                        palette.accent_blue_soft
                                    } else {
                                        palette.bg_elevated
                                    })
                                    .hover(|s| if sel { s } else { s.bg(palette.bg_hover) })
                                    .font_family(mono_font_family())
                                    .text_size(px(10.0))
                                    .line_height(px(13.0))
                                    .font_weight(if sel {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if sel {
                                        palette.accent_blue
                                    } else {
                                        palette.text_secondary
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if !was_blind_drag_consumed() {
                                            rt.update_config(|c| {
                                                c.pin_default_opacity_percent = pct;
                                            });
                                            cx.notify();
                                        }
                                    }))
                                    .child(format!("{pct}%"))
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_behavior_toggles_group(
        &self,
        cfg: &AppConfig,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let rt_edge_snap = Rc::clone(&self.runtime);
        let rt_paste = Rc::clone(&self.runtime);
        let rt_move_to_top = Rc::clone(&self.runtime);
        let rt_startup = Rc::clone(&self.runtime);
        let rt_remember = Rc::clone(&self.runtime);
        let rt_smooth = Rc::clone(&self.runtime);
        let rt_hide_fav = Rc::clone(&self.runtime);

        soft_group(10.0, 14.0, 10.0, palette)
            .child(clean_toggle_row(
                "toggle-edge-snap",
                &t!("settings.general.auto_edge_snap"),
                &t!("settings.general.auto_edge_snap_sub"),
                cfg.auto_edge_snap,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_edge_snap.update_config(|c| c.auto_edge_snap = !c.auto_edge_snap);
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-paste-auto",
                "单击条目直接粘贴",
                "左键单击立即粘贴至原焦点窗口，关闭后仅写入剪贴板",
                cfg.paste_mode == PasteActionMode::AutoPaste,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_paste.update_config(|c| {
                        c.paste_mode = if c.paste_mode == PasteActionMode::AutoPaste {
                            PasteActionMode::CopyOnly
                        } else {
                            PasteActionMode::AutoPaste
                        };
                    });
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-move-to-top-on-paste",
                &t!("settings.general.move_to_top_on_paste"),
                &t!("settings.general.move_to_top_on_paste_sub"),
                cfg.move_to_top_on_paste,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_move_to_top.update_config(|c| {
                        c.move_to_top_on_paste = !c.move_to_top_on_paste;
                    });
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-launch-startup",
                &t!("settings.general.launch_startup"),
                &t!("settings.general.launch_startup_sub"),
                cfg.launch_at_startup,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_startup.update_config(|c| c.launch_at_startup = !c.launch_at_startup);
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-remember-compact",
                &t!("settings.general.remember_compact"),
                &t!("settings.general.remember_compact_sub"),
                cfg.remember_compact_mode,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_remember.update_config(|c| {
                        c.remember_compact_mode = !c.remember_compact_mode;
                    });
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-smooth-morph",
                &t!("settings.general.smooth_morph"),
                &t!("settings.general.smooth_morph_sub"),
                cfg.smooth_collapse_animation,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_smooth.update_config(|c| {
                        c.smooth_collapse_animation = !c.smooth_collapse_animation;
                    });
                    cx.notify();
                }),
            ))
            .child(clean_toggle_row(
                "toggle-hide-fav-all",
                &t!("settings.general.hide_favorites_in_all"),
                &t!("settings.general.hide_favorites_in_all_sub"),
                cfg.hide_favorites_in_all,
                palette,
                cx.listener(move |_, _, _, cx| {
                    rt_hide_fav.update_config(|c| {
                        c.hide_favorites_in_all = !c.hide_favorites_in_all;
                    });
                    cx.notify();
                }),
            ))
            .into_any_element()
    }
}

fn interactive_hotkey_row(
    id: &'static str,
    label: &str,
    combo: &str,
    recording: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let pill_text = if recording {
        t!("settings.general.hotkey_press_prompt").to_string()
    } else {
        format_hotkey_display(combo)
    };
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .on_click(move |ev, win, cx| {
            if !was_blind_drag_consumed() {
                on_click(ev, win, cx);
            }
        })
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(palette.text_primary)
                .child(label.to_owned()),
        )
        .child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .bg(if recording {
                    palette.accent_blue_soft
                } else {
                    palette.bg_elevated
                })
                .hover(|s| if recording { s } else { s.bg(palette.bg_hover) })
                .font_family(mono_font_family())
                .text_size(px(10.0))
                .line_height(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if recording {
                    palette.accent_blue
                } else {
                    palette.text_primary
                })
                .child(pill_text),
        )
        .into_any_element()
}

fn format_hotkey_display(combo: &str) -> String {
    combo.replace('+', " + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_display_adds_spacing_around_plus() {
        assert_eq!(format_hotkey_display("Alt+V"), "Alt + V");
        assert_eq!(format_hotkey_display("Ctrl+Shift+P"), "Ctrl + Shift + P");
        assert_eq!(format_hotkey_display("F9"), "F9");
    }

    #[test]
    fn pin_opacity_presets_are_ordered_descending_and_valid() {
        assert_eq!(PIN_OPACITY_PRESETS, &[100, 90, 80]);
    }
}
