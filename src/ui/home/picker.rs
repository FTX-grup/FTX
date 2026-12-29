//! Keyboard- and pointer-driven version search; display only the requested rows.
use super::*;

impl App {
    pub(super) fn picker_indices(&self) -> Vec<usize> {
        matching_ids(&self.rows, &self.search)
            .into_iter()
            .filter(|i| match self.library_filter {
                LibraryFilter::All => true,
                LibraryFilter::Versions => self.rows[*i].pack.is_none(),
                LibraryFilter::Packs => self.rows[*i].pack.is_some(),
            })
            .collect()
    }

    /// Preserve the keyboard cursor and the top visible row by identity when
    /// background results insert/remove rows, without resetting search/focus.
    pub(in crate::ui) fn picker_position(&self) -> Option<PickerPosition> {
        if !self.picker.open || self.picker.reset {
            return None;
        }
        let indices = self.picker_indices();
        let cursor = indices
            .get(self.picker.cursor)
            .map(|&i| self.rows[i].id.clone());
        let anchor = self.picker.anchor.as_ref().and_then(|(id, inset)| {
            indices
                .iter()
                .position(|&i| self.rows[i].id == *id)
                .map(|index| (id.clone(), index, *inset))
        });
        Some(PickerPosition { cursor, anchor })
    }

    pub(in crate::ui) fn restore_picker_position(&mut self, position: Option<PickerPosition>) {
        let Some(position) = position else { return };
        let indices = self.picker_indices();
        if let Some(id) = position.cursor {
            if let Some(index) = indices.iter().position(|&i| self.rows[i].id == id) {
                self.picker.cursor = index;
            }
        }
        self.picker.cursor = self.picker.cursor.min(indices.len().saturating_sub(1));
        if let Some((id, old_index, inset)) = position.anchor {
            if let Some(index) = indices.iter().position(|&i| self.rows[i].id == id) {
                if index != old_index {
                    self.picker.restore_scroll =
                        Some(index as f32 * (ROW_HEIGHT + ROW_GAP) + inset);
                }
            }
        }
    }

    pub(super) fn show_picker(&mut self, ctx: &egui::Context) -> Rect {
        let screen = ctx.content_rect();
        let width = picker_width(screen);
        let frame = egui::Frame::new()
            .fill(BG)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .inner_margin(10)
            .corner_radius(14);
        let id = Id::new("version_picker");
        // The initial footprint is centered. Filtering changes only the lower edge.
        let height = PICKER_FRAME_MARGIN * 2.0
            + SEARCH_HEIGHT
            + PICKER_SEARCH_GAP
            + picker_height(screen, self.picker.open_rows).max(18.0);
        let top = ((screen.height() - height) * 0.5).max(8.0);
        let area = egui::Modal::default_area(id)
            .anchor(Align2::CENTER_TOP, vec2(0.0, top))
            .default_size(vec2(width + PICKER_FRAME_MARGIN * 2.0, height))
            .sizing_pass(std::mem::take(&mut self.picker.remeasure));
        let result = egui::Modal::new(id)
            .area(area)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(width);
                // Keep the same budget regardless of the previous Area height.
                ui.set_max_height((screen.height() - PICKER_FRAME_MARGIN * 2.0 - 16.0).max(1.0));
                ui.spacing_mut().item_spacing.y = PICKER_SEARCH_GAP;
                self.dropdown(ui);
            });
        if result.should_close() || ctx.input(|i| i.key_pressed(egui::Key::Tab)) {
            self.picker.open = false;
        }
        result.response.rect
    }
    pub(super) fn dropdown(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let hint = self.tr("search_version");
        let search = ui.add_sized(
            [ui.available_width(), SEARCH_HEIGHT],
            egui::TextEdit::singleline(&mut self.search)
                .hint_text(hint)
                .margin(vec2(10.0, 6.0)),
        );
        if self.picker.focus && !ui.is_sizing_pass() {
            search.request_focus();
            self.picker.focus = false;
        }
        let indices = self.picker_indices();
        #[cfg(test)]
        {
            self.picker.rendered = PickerRender {
                sizing_pass: ui.is_sizing_pass(),
                count: indices.len(),
                search: Some(search.rect),
                ..Default::default()
            };
        }
        if indices.is_empty() {
            self.picker.reset = true;
            self.picker.anchor = None;
            self.picker.restore_scroll = None;
            let message = if !self.search.trim().is_empty() {
                self.tr("no_results")
            } else if self.loading_local || self.loading_remote {
                self.tr("versions_loading")
            } else if self.cfg.show_installed_only {
                self.tr("versions_not_installed")
            } else if self.library_filter == LibraryFilter::Packs {
                self.tr("design_create_hint")
            } else {
                self.caption()
            };
            notice(ui, message);
            if self.library_filter != LibraryFilter::All
                && ui.add(secondary(self.tr("design_all"))).clicked()
            {
                self.library_filter = LibraryFilter::All;
                self.picker.reset = true;
            }
            if self.cfg.show_installed_only && ui.add(secondary(self.tr("show_all"))).clicked() {
                let mut cfg = self.cfg.clone();
                cfg.show_installed_only = false;
                self.save(cfg);
                self.picker.focus = true;
                self.picker.reset = true;
            }
            if (self.local_error || self.remote_error)
                && ui.add(secondary(self.tr("retry"))).clicked()
            {
                self.refresh_catalog(&ctx, true);
            }
            return;
        }
        let reset = search.changed() || self.picker.reset;
        if reset {
            self.picker.cursor = if self.search.trim().is_empty() {
                indices
                    .iter()
                    .position(|i| self.rows[*i].id == self.selected)
                    .unwrap_or(0)
            } else {
                0
            };
            self.picker.reset = false;
        }
        let old = self.picker.cursor;
        let key = |k| !egui::Popup::is_any_open(&ctx) && ctx.input(|i| i.key_pressed(k));
        if key(egui::Key::ArrowDown) {
            self.picker.cursor = self.picker.cursor.saturating_add(1);
        }
        if key(egui::Key::ArrowUp) {
            self.picker.cursor = self.picker.cursor.saturating_sub(1);
        }
        if key(egui::Key::PageDown) {
            self.picker.cursor = self.picker.cursor.saturating_add(5);
        }
        if key(egui::Key::PageUp) {
            self.picker.cursor = self.picker.cursor.saturating_sub(5);
        }
        self.picker.cursor = self.picker.cursor.min(indices.len() - 1);

        let mut picked =
            (!self.loading_local && key(egui::Key::Enter)).then_some(self.picker.cursor);
        let mut menu_action = None;
        ui.spacing_mut().item_spacing.y = ROW_GAP;
        let visible = picker_visible_rows(ctx.content_rect(), indices.len());
        let height = picker_height(ctx.content_rect(), indices.len());
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("version_picker_rows")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .min_scrolled_height(height)
            .max_height(height)
            .auto_shrink([false, false]);
        if reset || old != self.picker.cursor || visible == indices.len() {
            self.picker.restore_scroll = None;
            let row = self
                .picker
                .cursor
                .saturating_sub(2)
                .min(indices.len().saturating_sub(visible));
            scroll = scroll.vertical_scroll_offset(row as f32 * (ROW_HEIGHT + ROW_GAP));
        } else if let Some(offset) = self.picker.restore_scroll {
            scroll = scroll.vertical_scroll_offset(offset);
        }
        let rendered = scroll.show_rows(ui, ROW_HEIGHT, indices.len(), |ui, range| {
            for i in range {
                let row = self.rows[indices[i]].clone();
                let selected = row.id == self.selected;
                let current = i == self.picker.cursor;
                let icon = self.version_icon(&ctx, &row, true);
                let (status, status_color) = self.row_status(&row);
                let title = row.label.clone();
                let response = ui
                    .push_id(&row.id, |ui| {
                        // Hidden scrollbar: the complete row uses the list width.
                        let width = ui.available_width().max(40.0);
                        let button = secondary("")
                            .fill(if selected || current { HOVER } else { SURFACE })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if selected { CONTROL_BORDER } else { BORDER },
                            ));
                        let response = ui.add_enabled(
                            !self.loading_local,
                            button.min_size(vec2(width, ROW_HEIGHT)),
                        );
                        response.widget_info(|| {
                            WidgetInfo::selected(
                                WidgetType::Button,
                                ui.is_enabled() && !self.loading_local,
                                selected,
                                format!("{} · {}", title, status),
                            )
                        });
                        let r = response.rect;
                        #[cfg(test)]
                        self.picker.rendered.row_rects.push((r, ui.clip_rect()));
                        let x = if let Some(ref icon) = icon {
                            paint_icon(
                                ui,
                                Rect::from_center_size(
                                    r.left_center() + vec2(20.0, 0.0),
                                    Vec2::splat(23.0),
                                ),
                                icon,
                            );
                            40.0
                        } else {
                            11.0
                        };
                        let font = FontId::proportional(14.0);
                        let show_check = row.action(false) == Action::Play;
                        let tail =
                            if show_check || row.action(false) == Action::Download && !row.broken {
                                String::new()
                            } else {
                                status.clone()
                            };
                        let tail_font = FontId::proportional(12.0);
                        let tail_width = if show_check {
                            24.0
                        } else if tail.is_empty() {
                            0.0
                        } else {
                            ui.fonts_mut(|f| {
                                f.layout_no_wrap(tail.clone(), tail_font.clone(), status_color)
                                    .size()
                                    .x
                            })
                            .min(r.width() * 0.40)
                                + 10.0
                        };
                        let text = short_label(
                            ui,
                            &title,
                            font.clone(),
                            r.width() - x - tail_width - 12.0,
                        );
                        let painter = ui.painter_at(r.shrink(2.0));
                        painter.text(
                            r.left_center() + vec2(x, 0.0),
                            Align2::LEFT_CENTER,
                            text,
                            font,
                            TEXT,
                        );
                        if show_check {
                            let p = r.right_center() - vec2(16.0, 0.0);
                            painter.line_segment(
                                [p + vec2(-5.0, 0.0), p + vec2(-1.0, 4.0)],
                                Stroke::new(1.7_f32, SUCCESS),
                            );
                            painter.line_segment(
                                [p + vec2(-1.0, 4.0), p + vec2(6.0, -5.0)],
                                Stroke::new(1.7_f32, SUCCESS),
                            );
                        } else if !tail.is_empty() {
                            let text = short_label(ui, &tail, tail_font.clone(), tail_width - 10.0);
                            painter.text(
                                r.right_center() - vec2(10.0, 0.0),
                                Align2::RIGHT_CENTER,
                                text,
                                tail_font,
                                status_color,
                            );
                        }
                        response
                    })
                    .inner
                    .on_hover_text(self.selection_hint(Some(&row)));
                if response.clicked() {
                    picked = Some(i);
                }
                if !self.loading_local {
                    if let Some(action) = self.context_controls(&response, Some(&row)) {
                        menu_action = Some(action);
                    }
                }
            }
        });
        #[cfg(test)]
        {
            self.picker.rendered.list = Some(rendered.inner_rect);
            self.picker.rendered.offset = rendered.state.offset.y;
        }
        if !ui.is_sizing_pass() {
            let stride = ROW_HEIGHT + ROW_GAP;
            let offset = rendered.state.offset.y.max(0.0);
            let index = ((offset / stride).floor() as usize).min(indices.len() - 1);
            self.picker.anchor = Some((
                self.rows[indices[index]].id.clone(),
                offset - index as f32 * stride,
            ));
            self.picker.restore_scroll = None;
        }
        if let Some(action) = menu_action {
            self.menu_action(&ctx, action);
        } else if let Some(i) = picked {
            let id = self.rows[indices[i]].id.clone();
            self.select(id);
            self.picker.open = false;
        }
    }
}
