use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;

use super::{
    AppView, Button, ContextMenuExt, Disableable, PopupMenuItem, ScrollableElement, WindowExt,
};
use crate::properties::{self, Properties};

enum LoadState {
    Loading,
    Ready(Properties),
    Error(String),
}

impl AppView {
    pub(super) fn open_properties(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = Rc::new(RefCell::new(LoadState::Loading));
        let weak_state = Rc::downgrade(&state);
        window.open_dialog(cx, move |dialog, _, _| {
            let copy_enabled = matches!(&*state.borrow(), LoadState::Ready(_));
            let copy_state = state.clone();
            let content = match &*state.borrow() {
                LoadState::Loading => div().child("Loading file properties..."),
                LoadState::Error(error) => div().text_color(rgb(0xf2a968)).child(error.clone()),
                LoadState::Ready(properties) => div().flex().flex_col().gap_4().children(
                    properties
                        .sections
                        .iter()
                        .enumerate()
                        .map(|(section_index, section)| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(section.title.clone()),
                                )
                                .children(section.rows.iter().enumerate().map(
                                    |(row_index, (name, value))| {
                                        let copy_value = value.clone();
                                        div()
                                            .id(SharedString::from(format!(
                                                "property-{section_index}-{row_index}"
                                            )))
                                            .flex()
                                            .gap_3()
                                            .text_sm()
                                            .child(
                                                div()
                                                    .w(px(215.))
                                                    .flex_shrink_0()
                                                    .text_color(rgb(0xa6b6c3))
                                                    .child(name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .whitespace_normal()
                                                    .child(value.clone()),
                                            )
                                            .context_menu(move |menu, _, _| {
                                                let value = copy_value.clone();
                                                menu.item(
                                                    PopupMenuItem::new("Copy value").on_click(
                                                        move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    value.clone(),
                                                                ),
                                                            );
                                                        },
                                                    ),
                                                )
                                            })
                                    },
                                ))
                        }),
                ),
            };
            dialog
                .title("Properties")
                .width(px(760.))
                .centered()
                .child(
                    div()
                        .id("properties-content")
                        .h(px(420.))
                        .overflow_y_scrollbar()
                        .child(content.p_3()),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("properties-copy")
                                .label("Copy")
                                .disabled(!copy_enabled)
                                .on_click(move |_, _, cx| {
                                    if let LoadState::Ready(properties) = &*copy_state.borrow() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            properties.clipboard_text(),
                                        ));
                                    }
                                }),
                        )
                        .child(
                            Button::new("properties-close")
                                .label("Close")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move { properties::read(&path) })
                .await;
            if let Some(state) = weak_state.upgrade() {
                *state.borrow_mut() = match result {
                    Ok(properties) => LoadState::Ready(properties),
                    Err(error) => LoadState::Error(format!("Could not read properties: {error:#}")),
                };
                let _ = view.update_in(cx, |_, _, cx| cx.refresh_windows());
            }
        })
        .detach();
    }
}
