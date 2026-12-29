//! Visual tokens and common controls adapted from the owner's E:\FTX-main
//! Rust reference. No account, filesystem or launch behavior lives here.
use super::*;

pub(super) fn apply_theme(ctx: &egui::Context) {
    // Opening a modal can need measure, layout, then recenter. Extra passes
    // are run only when requested; ordinary frames still use one.
    ctx.options_mut(|o| o.max_passes = std::num::NonZeroUsize::new(3).unwrap());
    // Use the reference UI's Windows type family with a symbol fallback.
    // For paths and numbers, egui's Monospace family uses these same faces.
    let mut fonts = egui::FontDefinitions::default();
    let prop = egui::FontFamily::Proportional;
    let heading = egui::FontFamily::Name("ftx-heading".into());
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("WINDIR") {
        let folder = PathBuf::from(dir).join("Fonts");
        for (key, file, first) in [
            ("Segoe UI", "segoeui.ttf", true),
            ("Symbols", "seguisym.ttf", false),
        ] {
            if let Ok(data) = std::fs::read(folder.join(file)) {
                fonts
                    .font_data
                    .insert(key.into(), egui::FontData::from_owned(data).into());
                let family = fonts.families.entry(prop.clone()).or_default();
                if first {
                    family.insert(0, key.into());
                } else {
                    family.push(key.into());
                }
            }
        }
    }
    let body = fonts.families.get(&prop).cloned().unwrap_or_default();
    fonts
        .families
        .insert(egui::FontFamily::Monospace, body.clone());
    fonts.families.insert(heading.clone(), body);
    ctx.set_fonts(fonts);
    let mut s = (*ctx.style()).clone();
    s.visuals = egui::Visuals::dark();
    let v = &mut s.visuals;
    v.override_text_color = Some(TEXT);
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = SURFACE;
    v.faint_bg_color = SURFACE;
    v.window_stroke = egui::Stroke::new(1.0_f32, BORDER);
    v.window_corner_radius = egui::CornerRadius::same(14);
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = egui::Stroke::new(1.0_f32, FOCUS);
    v.hyperlink_color = FOCUS;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.expansion = 0.0;
        w.bg_fill = SURFACE;
        w.weak_bg_fill = SURFACE;
        w.bg_stroke = egui::Stroke::new(1.0_f32, BORDER);
        w.fg_stroke.color = TEXT;
        w.corner_radius = egui::CornerRadius::same(7);
    }
    // Reference hover is a fine lilac line, no pill or expanding halo.
    v.widgets.hovered.weak_bg_fill = HOVER;
    v.widgets.hovered.bg_fill = HOVER;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, FOCUS);
    v.widgets.active.weak_bg_fill = HOVER;
    v.widgets.active.bg_fill = HOVER;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, FOCUS);
    v.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, FOCUS);
    // Static text must not turn into selectable text. Edit fields retain editing.
    s.interaction.selectable_labels = false;
    s.interaction.multi_widget_text_select = false;
    s.spacing.item_spacing = egui::vec2(8.0, 8.0);
    s.spacing.interact_size.y = 30.0;
    s.spacing.button_padding = egui::vec2(12.0, 6.0);
    s.text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    s.text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
    ctx.set_style(s);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
}

/// Draw a visible boundary for toggles without brightening surrounding panels.
pub(super) fn checkbox(ui: &mut egui::Ui, checked: &mut bool, label: String) -> egui::Response {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_stroke.color = CONTROL_BORDER;
        ui.checkbox(checked, label)
    })
    .inner
}

pub(super) fn primary(text: impl Into<String>, width: f32, height: f32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).size(15.0).color(TEXT))
        .corner_radius(7)
        .fill(ACCENT)
        .stroke(egui::Stroke::new(1.0_f32, ACCENT))
        .truncate()
        .min_size(egui::vec2(width, height))
}

pub(super) fn modal(
    ctx: &egui::Context,
    title: String,
    id: &str,
    width: f32,
    open: &mut bool,
    render: impl FnOnce(&mut egui::Ui),
) {
    let w = width
        .min(430.0)
        .min((ctx.content_rect().width() - 58.0).max(200.0));
    let id = egui::Id::new(id);
    let mut measuring = true;
    let area = egui::Modal::default_area(id).default_size(egui::vec2(
        w + 42.0,
        (ctx.content_rect().height() - 32.0).max(1.0),
    ));
    let result = egui::Modal::new(id)
        .area(area)
        .frame(
            egui::Frame::new()
                .fill(BG)
                .stroke(egui::Stroke::new(1.0_f32, BORDER))
                .inner_margin(20)
                .corner_radius(14),
        )
        .show(ctx, |ui| {
            measuring = ui.is_sizing_pass();
            ui.set_width(w);
            ui.set_max_height((ctx.content_rect().height() - 74.0).max(1.0));
            ui.spacing_mut().item_spacing.y = 9.0;
            ui.horizontal(|ui| {
                ui.heading(title);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new("×")
                                .fill(SURFACE)
                                .stroke(egui::Stroke::new(1.0_f32, BORDER))
                                .corner_radius(7),
                        )
                        .clicked()
                    {
                        *open = false;
                    }
                });
            });
            render(ui);
        });
    if !measuring
        && result
            .response
            .rect
            .center()
            .distance(ctx.content_rect().center())
            >= 1.5
    {
        ctx.request_discard("Recenter common dialog after measurement");
    }
    if result.should_close() {
        *open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_theme_and_text_edit_policy_are_preserved() {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let style = ctx.style();
        assert_eq!(
            style.visuals.panel_fill,
            egui::Color32::from_rgb(14, 14, 17)
        );
        assert_eq!(
            style.visuals.widgets.inactive.bg_fill,
            egui::Color32::from_rgb(24, 24, 29)
        );
        assert_eq!(
            style.visuals.widgets.inactive.bg_stroke.color,
            egui::Color32::from_rgb(39, 39, 47)
        );
        assert_eq!(
            style.visuals.widgets.hovered.bg_stroke.color,
            egui::Color32::from_rgb(196, 181, 253)
        );
        assert_eq!(
            style.visuals.selection.bg_fill,
            egui::Color32::from_rgb(124, 58, 237)
        );
        assert_eq!(style.text_styles[&egui::TextStyle::Body].size, 15.0);
        assert_eq!(style.visuals.widgets.inactive.expansion, 0.0);
        assert_eq!(
            style.visuals.widgets.inactive.corner_radius,
            egui::CornerRadius::same(7)
        );
        assert!(!style.interaction.selectable_labels);
    }

    #[test]
    fn inactive_choice_outline_is_distinct_on_both_dark_surfaces() {
        fn luminance(c: Color32) -> f32 {
            let [r, g, b, _] = c.to_array().map(|v| {
                let s = v as f32 / 255.0;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        for background in [BG, SURFACE] {
            assert!((luminance(CONTROL_BORDER) + 0.05) / (luminance(background) + 0.05) >= 3.0);
        }
    }

    #[test]
    fn common_long_message_dialog_stays_centered_with_visible_footer() {
        for (width, height) in [(900.0, 560.0), (820.0, 405.0)] {
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
            let mut open = true;
            let mut last = None;
            for _ in 0..4 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        modal(
                            ctx,
                            "Test".into(),
                            "common_geometry",
                            400.0,
                            &mut open,
                            |ui| {
                                egui::ScrollArea::vertical()
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                    )
                                    .min_scrolled_height(0.0)
                                    .auto_shrink([false, true])
                                    .max_height(
                                        (ctx.content_rect().height() - 170.0).clamp(80.0, 390.0),
                                    )
                                    .show(ui, |ui| {
                                        ui.label("A long test diagnostic. ".repeat(100));
                                    });
                                let r = ui.add(primary("OK", 100.0, 36.0));
                                last = Some((r.rect, ui.clip_rect()));
                            },
                        );
                    },
                );
            }
            assert!(open);
            let area = ctx
                .memory(|m| m.area_rect(egui::Id::new("common_geometry")))
                .unwrap();
            let (footer, clip) = last.unwrap();
            assert!(screen.contains_rect(area), "{area:?}");
            assert!(area.center().distance(screen.center()) < 2.0, "{area:?}");
            assert!(
                area.contains_rect(footer) && clip.contains_rect(footer),
                "footer={footer:?}, clip={clip:?}"
            );
        }
    }
}
