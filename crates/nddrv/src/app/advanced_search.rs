use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::{
    AppView, Button, ButtonVariants, Disableable, EMPHASIS_WEIGHT, InlineToken, SettingGroup,
    SettingItem, SettingPage, Settings, Sizable, WindowExt, error_notification, search,
};
use crate::advanced_search::AdvancedSearch;

type Draft = Rc<RefCell<AdvancedSearch>>;

const VGM_VERSIONS: &[u32] = &[
    0x100, 0x101, 0x110, 0x150, 0x151, 0x160, 0x161, 0x170, 0x171, 0x172,
];

fn version_field(draft: Draft) -> SettingItem {
    SettingItem::render(move |options, _, _| {
        let selected = draft.borrow().version;
        let selected_label = selected.map_or_else(|| "Any".to_string(), format_version);
        let menu_draft = draft.clone();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                Label::new("VGM version")
                    .text_sm()
                    .when(selected.is_some(), |label| {
                        label.font_weight(EMPHASIS_WEIGHT)
                    }),
            )
            .child(
                Button::new("field")
                    .label(selected_label.clone())
                    .accessibility_label(format!("VGM version: {selected_label}"))
                    .dropdown_caret(true)
                    .outline()
                    .disabled(options.is_disabled())
                    .with_size(options.size())
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        version_options(selected).into_iter().fold(
                            menu.scrollable(true).max_h(px(320.)),
                            |menu, (value, text)| {
                                let draft = menu_draft.clone();
                                menu.item(
                                    PopupMenuItem::new(text)
                                        .checked(selected == value)
                                        .on_click(move |_, _, cx| {
                                            draft.borrow_mut().version = value;
                                            cx.refresh_windows();
                                        }),
                                )
                            },
                        )
                    }),
            )
    })
}

fn format_version(version: u32) -> String {
    format!("{:x}.{:02x}", version >> 8, version & 0xff)
}

fn version_options(selected: Option<u32>) -> Vec<(Option<u32>, String)> {
    let mut options = vec![(None, "Any".to_string())];
    options.extend(
        VGM_VERSIONS
            .iter()
            .map(|&version| (Some(version), format_version(version))),
    );
    if let Some(version) = selected.filter(|version| !VGM_VERSIONS.contains(version)) {
        options.push((Some(version), format_version(version)));
    }
    options
}

fn option_field(
    label: &'static str,
    draft: Draft,
    field: fn(&mut AdvancedSearch) -> &mut Option<bool>,
    choices: (&'static str, &'static str),
) -> SettingItem {
    SettingItem::render(move |options, _, _| {
        let selected = *field(&mut draft.borrow_mut());
        let selected_label = match selected {
            None => "Any",
            Some(true) => choices.0,
            Some(false) => choices.1,
        };
        let menu_draft = draft.clone();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                Label::new(label)
                    .text_sm()
                    .when(selected.is_some(), |label| {
                        label.font_weight(EMPHASIS_WEIGHT)
                    }),
            )
            .child(
                Button::new("field")
                    .label(selected_label)
                    .accessibility_label(format!("{label}: {selected_label}"))
                    .dropdown_caret(true)
                    .outline()
                    .disabled(options.is_disabled())
                    .with_size(options.size())
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        [
                            (None, "Any"),
                            (Some(true), choices.0),
                            (Some(false), choices.1),
                        ]
                        .into_iter()
                        .fold(menu, |menu, (value, text)| {
                            let draft = menu_draft.clone();
                            menu.item(
                                PopupMenuItem::new(text)
                                    .checked(selected == value)
                                    .on_click(move |_, _, cx| {
                                        *field(&mut draft.borrow_mut()) = value;
                                        cx.refresh_windows();
                                    }),
                            )
                        })
                    }),
            )
    })
}

fn checkbox_field(
    label: &'static str,
    draft: Draft,
    field: fn(&mut AdvancedSearch) -> &mut bool,
) -> SettingItem {
    SettingItem::render(move |options, _, _| {
        let selected = *field(&mut draft.borrow_mut());
        let draft = draft.clone();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                Label::new(label)
                    .text_sm()
                    .when(selected, |label| label.font_weight(EMPHASIS_WEIGHT)),
            )
            .child(
                Checkbox::new("field")
                    .accessibility_label(label)
                    .checked(selected)
                    .disabled(options.is_disabled())
                    .with_size(options.size())
                    .on_click(move |value, _, cx| {
                        *field(&mut draft.borrow_mut()) = *value;
                        cx.refresh_windows();
                    }),
            )
    })
}

impl AppView {
    pub(super) fn open_advanced_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = Rc::new(RefCell::new(self.config.advanced_search.clone()));
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let vgm = vec![
                version_field(draft.clone()),
                checkbox_field("Volume Modifier is nonzero", draft.clone(), |s| {
                    &mut s.volume_modifier_nonzero
                }),
                option_field(
                    "SN76489 flags",
                    draft.clone(),
                    |s| &mut s.sn76489_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field(
                    "AY8910 flags",
                    draft.clone(),
                    |s| &mut s.ay8910_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field(
                    "YM2203 AY flags",
                    draft.clone(),
                    |s| &mut s.ym2203_ay_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field(
                    "YM2608 AY flags",
                    draft.clone(),
                    |s| &mut s.ym2608_ay_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field(
                    "OKIM6258 flags",
                    draft.clone(),
                    |s| &mut s.okim6258_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field(
                    "K054539 flags",
                    draft.clone(),
                    |s| &mut s.k054539_flags,
                    ("Nonzero", "Zero"),
                ),
                option_field("T6W28", draft.clone(), |s| &mut s.t6w28, ("Yes", "No")),
                option_field(
                    "YM2413 variant",
                    draft.clone(),
                    |s| &mut s.vrc7,
                    ("VRC7", "YM2413"),
                ),
                option_field(
                    "YM2612 variant",
                    draft.clone(),
                    |s| &mut s.ym3438,
                    ("YM3438", "YM2612"),
                ),
                option_field(
                    "YM2151 variant",
                    draft.clone(),
                    |s| &mut s.ym2164,
                    ("YM2164", "YM2151"),
                ),
                option_field(
                    "YM2610 variant",
                    draft.clone(),
                    |s| &mut s.ym2610b,
                    ("YM2610B", "YM2610"),
                ),
                option_field(
                    "YM3812 hard-panned stereo",
                    draft.clone(),
                    |s| &mut s.ym3812_stereo,
                    ("Enabled", "Disabled"),
                ),
                option_field("FDS", draft.clone(), |s| &mut s.fds, ("Present", "Absent")),
                option_field(
                    "uPD7759 mode",
                    draft.clone(),
                    |s| &mut s.upd7759_slave,
                    ("Slave", "Standalone"),
                ),
                option_field(
                    "OKIM6295 pin 7",
                    draft.clone(),
                    |s| &mut s.okim6295_pin7_high,
                    ("High", "Low"),
                ),
                option_field(
                    "K051649 variant",
                    draft.clone(),
                    |s| &mut s.k052539,
                    ("K052539", "K051649"),
                ),
                option_field(
                    "ES550x variant",
                    draft.clone(),
                    |s| &mut s.es5506,
                    ("ES5506", "ES5505"),
                ),
                option_field(
                    "C352 rear outputs",
                    draft.clone(),
                    |s| &mut s.c352_disable_rear,
                    ("Disabled", "Enabled"),
                ),
                checkbox_field(
                    "Legacy YM2612 clock reuse (heuristic)",
                    draft.clone(),
                    |s| &mut s.ym2612_clock_reused,
                ),
                checkbox_field(
                    "Legacy YM2151 clock reuse (heuristic)",
                    draft.clone(),
                    |s| &mut s.ym2151_clock_reused,
                ),
                option_field(
                    "Extra clock entries",
                    draft.clone(),
                    |s| &mut s.extra_clocks,
                    ("Present", "Absent"),
                ),
                option_field(
                    "Extra volume entries",
                    draft.clone(),
                    |s| &mut s.extra_volumes,
                    ("Present", "Absent"),
                ),
            ];
            let apply_view = view.clone();
            let apply_draft = draft.clone();
            let clear_draft = draft.clone();
            dialog
                .title("Advanced search")
                .width(px(760.))
                .centered()
                .child(
                    div().h(px(400.)).w_full().child(
                        Settings::new("advanced-search-settings")
                            .header_style(&StyleRefinement {
                                display: Some(Display::None),
                                ..Default::default()
                            })
                            .sidebar_width(px(180.))
                            .page(
                                SettingPage::new("VGM header")
                                    .description("Only VGM and VGZ files match these conditions.")
                                    .group(SettingGroup::new().items(vgm)),
                            ),
                    ),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("advanced-cancel")
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("advanced-clear")
                                .label("Clear conditions")
                                .primary()
                                .disabled(draft.borrow().is_empty())
                                .on_click(move |_, _, cx| {
                                    *clear_draft.borrow_mut() = AdvancedSearch::default();
                                    cx.refresh_windows();
                                }),
                        )
                        .child(
                            Button::new("advanced-apply")
                                .label("Apply")
                                .primary()
                                .on_click(move |_, window, cx| {
                                    let conditions = apply_draft.borrow().clone();
                                    let result = apply_view.update(cx, |view, cx| {
                                        view.apply_advanced_search(conditions, window, cx)
                                    });
                                    if matches!(result, Ok(true)) {
                                        window.close_dialog(cx);
                                    }
                                }),
                        ),
                )
        });
    }

    fn apply_advanced_search(
        &mut self,
        conditions: AdvancedSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if conditions.is_empty() {
            self.query.update(cx, |input, cx| {
                if let Some(range) = search::advanced_token_range(input.tokens()) {
                    input.set_selected_range(range, cx);
                    input.replace("", window, cx);
                    // A restored tag must not refer to conditions that were cleared.
                    input.set_value(input.content(), window, cx);
                }
            });
            self.config.advanced_search = conditions;
            self.save_music_search(cx);
            self.update_filter(cx);
            cx.notify();
            return true;
        }
        let already_active = self
            .query
            .read(cx)
            .tokens()
            .iter()
            .any(|token| token.token().id().as_ref() == search::ADVANCED_TAG);
        if !already_active {
            let result = self.query.update(cx, |input, cx| {
                let end = input.value().len();
                input.replace_range_with_token(
                    end..end,
                    InlineToken::new(search::ADVANCED_TAG, search::ADVANCED_TAG),
                    window,
                    cx,
                )
            });
            if let Err(error) = result {
                self.pending_errors.push(error_notification(
                    "Could not add filter",
                    format!("{error:?}"),
                ));
                cx.notify();
                return false;
            }
        }
        self.config.advanced_search = conditions;
        self.save_music_search(cx);
        self.update_filter(cx);
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::version_options;

    #[test]
    fn version_options_preserve_previously_saved_custom_versions() {
        let options = version_options(Some(0x200));
        assert!(options.contains(&(None, "Any".to_string())));
        assert!(options.contains(&(Some(0x171), "1.71".to_string())));
        assert!(options.contains(&(Some(0x200), "2.00".to_string())));
        assert_eq!(
            version_options(Some(0x171))
                .iter()
                .filter(|(version, _)| *version == Some(0x171))
                .count(),
            1
        );
    }
}
