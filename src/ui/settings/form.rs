//! Shared compact form layout, input controls, focus, scrolling and footer.
use super::*;

// Match the original FTX's flat, rectangular controls. The common theme
// supplies the Segoe UI family and interaction colors.
pub(super) fn form_button(text: impl Into<String>, accent: bool) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.into()).size(15.0).color(TEXT))
        .corner_radius(7)
        .fill(if accent { ACCENT } else { SURFACE })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if accent { ACCENT } else { CONTROL_BORDER },
        ))
        .truncate()
}

// The reference's full-width sign-in uses a centered text baseline.
// Native Button's atom layout derives alignment from its parent Ui,
// so center on both axes explicitly instead of painting a second label.
pub(super) fn sign_in_button(ui: &mut egui::Ui, label: String, enabled: bool) -> egui::Response {
    let size = Vec2::new(ui.available_width(), FOOTER_HEIGHT);
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| ui.add_enabled(enabled, form_button(label, true).min_size(size)),
    )
    .inner
}

pub(super) fn section_label(ui: &mut egui::Ui, label: impl Into<String>) -> egui::Response {
    ui.strong(label.into())
}

pub(super) fn hint(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(text.into()).size(13.0).color(MUTED)).wrap());
}

pub(super) fn segments(
    ui: &mut egui::Ui,
    left: String,
    right: String,
    selected_right: bool,
) -> Option<bool> {
    ui.horizontal(|ui| {
        let width = ((ui.available_width() - ui.spacing().item_spacing.x) / 2.0).max(1.0);
        let left = ui.add_sized([width, 36.0], form_button(left, !selected_right));
        let right = ui.add_sized([width, 36.0], form_button(right, selected_right));
        if left.clicked() {
            Some(false)
        } else if right.clicked() {
            Some(true)
        } else {
            None
        }
    })
    .inner
}

pub(super) fn field(ui: &mut egui::Ui, label: String, edit: egui::TextEdit<'_>) -> egui::Response {
    let label = ui.label(label);
    reveal_on_focus(
        ui.add_sized(
            [ui.available_width(), 34.0],
            edit.desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(9, 7)),
        )
        .labelled_by(label.id),
    )
}

// Scrollbars are never drawn on settings/account forms. At smaller logical
// screen sizes, the body remains navigable by wheel, PageUp/PageDown and
// focus traversal while the action footer stays outside the scroll area.
pub(super) fn body_scroll<R>(
    ui: &mut egui::Ui,
    id: &str,
    height: f32,
    render: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::scroll_area::ScrollAreaOutput<R> {
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(id)
        .min_scrolled_height(0.0)
        .max_height(height)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, true]);
    if !ui.is_sizing_pass() && ui.is_enabled() {
        let delta = ui.input_mut(|input| {
            let down = input.consume_key(egui::Modifiers::NONE, egui::Key::PageDown);
            let up = input.consume_key(egui::Modifiers::NONE, egui::Key::PageUp);
            match (down, up) {
                (true, false) => height * 0.85,
                (false, true) => -height * 0.85,
                _ => 0.0,
            }
        });
        if delta != 0.0 {
            let scroll_id = ui.make_persistent_id(egui::Id::new(id));
            let offset = egui::scroll_area::State::load(ui.ctx(), scroll_id)
                .map(|state| state.offset.y)
                .unwrap_or(0.0);
            scroll = scroll.vertical_scroll_offset((offset + delta).max(0.0));
        }
    }
    scroll.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = FORM_BODY_SPACING;
        render(ui)
    })
}

pub(super) fn reveal_on_focus(response: egui::Response) -> egui::Response {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    response
}

pub(super) fn form_control(ui: &mut egui::Ui, label: String, enabled: bool) -> egui::Response {
    reveal_on_focus(ui.add_enabled(enabled, form_button(label, false)))
}

pub(super) fn path_line(ui: &mut egui::Ui, path: &str) {
    // Long paths cannot widen a modal. The full value is available on hover.
    ui.add(egui::Label::new(RichText::new(path).size(13.0).color(MUTED)).truncate())
        .on_hover_text(path);
}

/// Leave room for the frame, header, optional tabs, and fixed footer just as
/// in the reference. Login needs one extra full-width action above its back row.
/// Only the central form scrolls; errors and form actions remain accessible.
pub(super) fn body_budget(
    height: f32,
    tabs: bool,
    login: bool,
    has_error: bool,
    pending: bool,
) -> f32 {
    let reserved = if tabs {
        196.0
    } else if login {
        212.0
    } else {
        162.0
    } + if has_error {
        ERROR_TEXT_HEIGHT + 14.0
    } else {
        0.0
    } + if pending { 38.0 } else { 0.0 };
    (height - reserved).max(12.0)
}

pub(super) fn inline_error(ui: &mut egui::Ui, error: &str) {
    if error.is_empty() {
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("settings_error_text")
        .min_scrolled_height(0.0)
        .max_height(ERROR_TEXT_HEIGHT)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.colored_label(SETTINGS_ERROR, error);
        });
}

/// Reference FTX uses an actual centered Modal, not a native-style titled
/// Window. It measures its own content and blocks clicks outside the form.
pub(super) fn settings_modal(
    ctx: &egui::Context,
    id: &str,
    remeasure: bool,
    render: impl FnOnce(&mut egui::Ui),
) -> egui::ModalResponse<()> {
    let width = 430.0_f32.min((ctx.content_rect().width() - 58.0).max(1.0));
    let frame = egui::Frame::new()
        .fill(BG)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
        .inner_margin(20)
        .corner_radius(14);
    let id = egui::Id::new(id);
    // The initial Area sizing pass is invisible. Start it with a
    // screen-bounded estimate; measure and paint within the same presented frame.
    let area = egui::Modal::default_area(id)
        .default_size(Vec2::new(
            width + 42.0,
            (ctx.content_rect().height() - 32.0).max(1.0),
        ))
        .fade_in(false)
        .sizing_pass(remeasure && ctx.current_pass_index() == 0);
    let mut measurement = true;
    let result = egui::Modal::new(id)
        .area(area)
        .frame(frame)
        .show(ctx, |ui| {
            measurement = ui.is_sizing_pass();
            ui.set_width(width);
            // A visible Area uses its last measured size as the child's
            // max rect. Give the form the same vertical layout budget
            // during measurement and painting so it cannot oscillate
            // between different scroll viewport heights.
            ui.set_max_height((ctx.content_rect().height() - 74.0).max(1.0));
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 9.0);
            render(ui);
        });
    // Egui updates an Area's size after painting. If a scrollbar or text
    // wrap changes that measurement, the previous anchor is stale. Ask
    // egui to discard that pass and recalculate with the new measured
    // dimensions in the same frame. Do not expose the misplaced pass.
    if measurement {
        // This pass paints neither the panel nor its backdrop. Never present it
        // on its own, including when the Java result changes the form's size.
        ctx.request_discard("Measure settings before presenting the frame");
    } else if result
        .response
        .rect
        .center()
        .distance(ctx.content_rect().center())
        >= 1.5
    {
        ctx.request_discard("Recenter settings after content size changed");
    }
    result
}

pub(super) fn form_header(
    ui: &mut egui::Ui,
    title: String,
    close_enabled: bool,
    close_label: String,
) -> bool {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 30.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.heading(title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled(close_enabled, form_button("×", false))
                    .on_hover_text(close_label)
                    .clicked()
            })
            .inner
        },
    )
    .inner
}

/// Left-side Cancel or Back, save action on the right, in a bounded row.
pub(super) fn form_footer(
    ui: &mut egui::Ui,
    cancel: String,
    save: Option<String>,
    enabled: bool,
) -> (bool, bool) {
    ui.separator();
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), FOOTER_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let cancel = ui
                .add_enabled(enabled, form_button(cancel, false))
                .clicked();
            let save = if let Some(save) = save {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled(
                        enabled,
                        form_button(save, true).min_size(Vec2::new(178.0, FOOTER_HEIGHT)),
                    )
                    .clicked()
                })
                .inner
            } else {
                false
            };
            (cancel, save)
        },
    )
    .inner
}
