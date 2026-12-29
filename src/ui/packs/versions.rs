//! Version search below its anchor, catalogue state and stable loader selection.
use super::*;

impl State {
    pub(super) fn game_menu(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut picked = None;
        let games = games(app);
        let empty_hint = if !games.is_empty() {
            "game_prompt"
        } else if app.loading_local || app.loading_remote {
            "versions_loading"
        } else if app.remote_error {
            "pack_catalog_offline"
        } else {
            "versions_empty"
        };
        let selected = if self.game.is_empty() {
            app.tr(empty_hint)
        } else {
            self.game.clone()
        };
        let button = Self::create_field(
            ui,
            app,
            "game_version",
            small_action(format!("{selected}  ▾")),
        );
        if button.clicked() {
            self.search_game.clear();
            self.game_cursor = 0;
            self.game_scroll = 0.0;
        }
        let anchor = button.rect;
        #[cfg(test)]
        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::new("pack_game_button"),
                (anchor, egui::Popup::default_response_id(&button)),
            )
        });
        let available_rows = game_popup_rows(ctx.content_rect(), anchor);
        let width = (anchor.width() - 2.0 * (GAME_POPUP_MARGIN + 1.0)).max(80.0);
        let _popup = egui::Popup::from_toggle_button_response(&button)
            .align(egui::RectAlign::BOTTOM_START)
            .align_alternatives(&[])
            .gap(GAME_POPUP_GAP)
            .width(anchor.width())
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER))
                    .inner_margin(GAME_POPUP_MARGIN as i8)
                    .corner_radius(7),
            )
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = GAME_ROW_GAP;
                ui.spacing_mut().interact_size.y = GAME_ROW_HEIGHT;
                ui.spacing_mut().button_padding.y = 3.0;
                // Capture picker keys before TextEdit can handle Enter or
                // arrows; ordinary typing/navigation in the search remains.
                let key = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
                let down = key(egui::Key::ArrowDown);
                let up = key(egui::Key::ArrowUp);
                let page_down = key(egui::Key::PageDown);
                let page_up = key(egui::Key::PageUp);
                let enter = key(egui::Key::Enter);
                let search = ui.add_sized(
                    [ui.available_width(), GAME_SEARCH_HEIGHT],
                    egui::TextEdit::singleline(&mut self.search_game)
                        .hint_text(app.tr("search_version")),
                );
                if button.clicked() {
                    search.request_focus();
                }
                let ids = matching_ids(&games, &self.search_game);
                if ids.is_empty() {
                    self.game_cursor = 0;
                    self.game_scroll = 0.0;
                    if games.is_empty() {
                        notice(ui, app.tr(empty_hint));
                        if empty_hint == "pack_catalog_offline"
                            && ui.small_button(app.tr("retry")).clicked()
                        {
                            app.refresh_catalog(ctx, true);
                            ui.close();
                        }
                    } else {
                        notice(ui, app.tr("no_results"));
                    }
                    return;
                }
                let count = ids.len().min(available_rows);
                let step = GAME_ROW_HEIGHT + GAME_ROW_GAP;
                let rows_height = count as f32 * step - GAME_ROW_GAP;
                let old = self.game_cursor;
                let reset = button.clicked() || search.changed();
                if reset {
                    self.game_cursor = 0;
                    self.game_scroll = 0.0;
                }
                if down {
                    self.game_cursor = self.game_cursor.saturating_add(1);
                }
                if up {
                    self.game_cursor = self.game_cursor.saturating_sub(1);
                }
                if page_down {
                    self.game_cursor = self.game_cursor.saturating_add(count);
                }
                if page_up {
                    self.game_cursor = self.game_cursor.saturating_sub(count);
                }
                self.game_cursor = self.game_cursor.min(ids.len() - 1);

                let keyboard_moved = old != self.game_cursor;
                let mut scroll = hidden_scroll()
                    .id_salt("pack_game_results")
                    .max_height(rows_height)
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true]);
                if reset || keyboard_moved {
                    let top = self.game_cursor as f32 * step;
                    let bottom = top + GAME_ROW_HEIGHT;
                    if top < self.game_scroll {
                        self.game_scroll = top;
                    } else if bottom > self.game_scroll + rows_height {
                        self.game_scroll = bottom - rows_height;
                    }
                    scroll = scroll.vertical_scroll_offset(self.game_scroll.max(0.0));
                }
                let mut pick = enter.then_some(self.game_cursor);
                let cursor = self.game_cursor;
                let output = scroll.show_rows(ui, GAME_ROW_HEIGHT, ids.len(), |ui, visible| {
                    for i in visible {
                        let r = &games[ids[i]];
                        if ui
                            .add_sized(
                                [ui.available_width(), GAME_ROW_HEIGHT],
                                choice(r.label.clone(), i == cursor),
                            )
                            .clicked()
                        {
                            pick = Some(i);
                        }
                    }
                });
                self.game_scroll = output.state.offset.y;
                #[cfg(test)]
                ctx.data_mut(|d| {
                    d.insert_temp(
                        egui::Id::new("pack_game_viewport"),
                        (output.inner_rect, rows_height, count, width),
                    )
                });
                if let Some(i) = pick {
                    picked = Some(games[ids[i]].id.clone());
                    ui.close();
                }
            });
        if let Some(game) = picked {
            if self.game != game {
                self.game = game;
                self.search_game.clear();
                self.fetch(app, ctx);
            }
        }
    }

    pub(super) fn loader_version(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.loader == "vanilla" {
            return;
        }
        if self.game.is_empty() {
            return;
        }
        if self.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                notice(ui, app.tr("versions_loading"));
            });
            return;
        }
        if self.loader_error {
            if ui.add(small_action(app.tr("loader_retry"))).clicked() {
                self.fetch(app, ctx);
            }
            return;
        }
        if self.version.is_empty() {
            notice(ui, app.tr("loader_no_stable"));
        } else {
            // One measured text row, not two wrapped horizontal widgets.
            // The latter may reserve a second interaction-height row even
            // when enough space exists for the version on the same line.
            let mut line = egui::text::LayoutJob::default();
            line.append(
                &format!("{}: ", app.tr("loader_version")),
                0.0,
                egui::TextFormat::simple(egui::FontId::proportional(13.0), MUTED),
            );
            line.append(
                &self.version,
                0.0,
                egui::TextFormat::simple(egui::FontId::proportional(15.0), TEXT),
            );
            ui.add(egui::Label::new(line).wrap());
        }
    }

    pub(super) fn loader_picker(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.label(app.tr("loader"));
        let previous = self.loader.clone();
        ui.horizontal_wrapped(|ui| {
            for (id, label) in LOADERS {
                if ui.add(choice(label, self.loader == id)).clicked() {
                    self.loader = id.into();
                }
            }
        });
        if previous != self.loader {
            self.fetch(app, ctx);
        }
    }

    pub(super) fn game_setup(&mut self, app: &mut App, ctx: &egui::Context, ui: &mut egui::Ui) {
        // No second manual loader-version picker.
        self.loader_picker(app, ctx, ui);
        self.loader_version(app, ctx, ui);
    }
}
