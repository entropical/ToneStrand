//! Shared widgets: flat and card panels, section titles, help icon, segmented control, pill, search box.

use super::*;

/// Content on the page itself, as wide as the page, with no card around it (the effects list on the right is
/// like this too).
pub fn flat<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(4, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A rounded card around some content.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(card_bg())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A small section title.
pub fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).small().strong().color(muted()));
}

/// A small round "?" that explains something when hovered, instead of a line of text on screen.
pub fn help(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
    let hot = resp.hovered();
    let p = ui.painter();
    let c = rect.center();
    if hot {
        p.circle_filled(c, 7.5, accent().linear_multiply(0.25));
    }
    p.circle_stroke(c, 7.0, Stroke::new(1.2_f32, if hot { accent() } else { muted().linear_multiply(0.8) }));
    p.text(
        c + egui::vec2(0.0, 0.5),
        egui::Align2::CENTER_CENTER,
        "?",
        egui::FontId::proportional(10.5),
        if hot { accent() } else { muted() },
    );
    resp.on_hover_ui(|ui| {
        ui.set_max_width(300.0);
        ui.label(text);
    })
}

/// Beside a name that goes to the pedal: how much of its limit is used ("12/16"), and, when
/// the pedal will show it differently (accents lost, odd symbols dropped, cut short), how.
pub fn name_hint(ui: &mut egui::Ui, text: &str, max: usize) {
    let n = text.chars().count();
    ui.label(egui::RichText::new(format!("{n}/{max}")).small().monospace().color(if n >= max { orange() } else { muted() }));
    let shown = crate::session::pedal_name(text, max);
    if shown != crate::session::clean(text) {
        ui.label(egui::RichText::new(format!("reads \"{shown}\" on the pedal")).small().color(muted()));
    }
}

/// A section title with a "?" beside it.
pub fn section_help(ui: &mut egui::Ui, title: &str, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        section(ui, title);
        help(ui, text);
    });
}

/// A row of page tabs drawn as one rounded segmented control. Returns the clicked index.
pub fn segmented(ui: &mut egui::Ui, labels: &[&str], current: usize) -> Option<usize> {
    // In a wrapping row a frame can't be measured before it is placed, so it would run past the edge instead of starting a
    // new row (and widen the whole page): measure it here.
    let pad = ui.spacing().button_padding.x * 2.0;
    let font = egui::FontId::proportional(14.5);
    let need: f32 = labels
        .iter()
        .map(|l| (ui.fonts(|f| f.layout_no_wrap((*l).to_owned(), font.clone(), Color32::WHITE).size().x) + pad).max(78.0))
        .sum::<f32>()
        + 2.0 * labels.len().saturating_sub(1) as f32
        + 8.0;
    wrap_unless_fits(ui, need);
    let mut clicked = None;
    egui::Frame::new()
        .fill(panel())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (i, l) in labels.iter().enumerate() {
                    let on = i == current;
                    let text = egui::RichText::new(*l).size(14.5).strong().color(if on { on_accent() } else { muted() });
                    let b = egui::Button::new(text)
                        .fill(if on { accent_fill() } else { Color32::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(7))
                        .min_size(egui::vec2(78.0, 26.0));
                    if ui.add(b).clicked() && !on {
                        clicked = Some(i);
                    }
                }
            });
        });
    clicked
}

/// A dialog's width: `want`, or the screen's width less a margin when the screen is narrower (a phone).
pub fn dialog_width(ctx: &egui::Context, want: f32) -> f32 {
    want.min(ctx.screen_rect().width() - 24.0)
}

/// In a wrapping row (`horizontal_wrapped`), start a new row when `need` points don't fit in what is left of this one.
/// Widgets with a frame need this: the row can't know their size before they are placed.
pub fn wrap_unless_fits(ui: &mut egui::Ui, need: f32) {
    let wrapping = ui.layout().main_wrap && ui.layout().is_horizontal() && !ui.layout().prefer_right_to_left();
    if wrapping && need > room_left(ui) && ui.cursor().min.x > ui.max_rect().min.x + 1.0 {
        ui.end_row();
    }
}

/// The width left for the next widget. In a wrapping row `available_width` is the whole row's width, so there it is what
/// is left of this row, up to the right edge.
pub fn room_left(ui: &egui::Ui) -> f32 {
    if ui.layout().main_wrap && ui.layout().is_horizontal() && !ui.layout().prefer_right_to_left() {
        ui.max_rect().right() - ui.cursor().min.x
    } else {
        ui.available_width()
    }
}

/// A rounded coloured tag.
pub fn pill(ui: &mut egui::Ui, text: &str, colour: Color32) {
    egui::Frame::new()
        .fill(colour.linear_multiply(0.18))
        .stroke(Stroke::new(1.0_f32, colour.linear_multiply(0.7)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            let shown = if is_light() {
                Color32::from_rgb(colour.r() / 2, colour.g() / 2, colour.b() / 2)
            } else {
                Color32::from_rgb(colour.r() / 2 + 128, colour.g() / 2 + 128, colour.b() / 2 + 128)
            };
            ui.label(egui::RichText::new(text).small().strong().color(shown));
        });
}

pub fn primary_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).strong().color(on_accent())).fill(accent_fill()).corner_radius(CornerRadius::same(6)),
    )
}

/// A one-line search box with a visible frame (egui's own frame vanishes on this background).
pub fn search_box(ui: &mut egui::Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    // Squeezed at the end of a wrapping row: start the next row rather than shrink to nothing.
    wrap_unless_fits(ui, width.min(160.0) + 18.0);
    // The frame adds 16 points of margin and 2 of border around the text: never more than the room left (a phone), as
    // anything wider makes the whole page wider than the screen.
    let width = width.min(room_left(ui) - 18.0).max(40.0);
    egui::Frame::new()
        .fill(bg())
        .stroke(Stroke::new(1.0_f32, line()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| ui.add(egui::TextEdit::singleline(text).frame(false).hint_text(hint).desired_width(width)))
        .inner
}

/// A small painted folder (the font's folder symbol draws as an unclear speck).
pub fn folder_icon(ui: &mut egui::Ui, colour: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 11.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(6.0, 4.0)), CornerRadius::same(1), colour);
    p.rect_filled(egui::Rect::from_min_max(rect.min + egui::vec2(0.0, 2.0), rect.max), CornerRadius::same(2), colour);
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    /// Lay out one frame of a window `width` points wide; what `add` returns.
    fn frame<R>(width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.0))),
            ..Default::default()
        };
        let mut add = Some(add);
        let mut out = None;
        let _ = ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(f) = add.take() {
                    out = Some(f(ui));
                }
            });
        });
        out.expect("the frame ran")
    }

    #[test]
    fn a_segmented_control_that_does_not_fit_starts_a_new_row_instead_of_running_past_the_edge() {
        // The button and the two tabs together are wider than the window: the tabs go under the button.
        let (first, right) = frame(320.0, |ui| {
            ui.horizontal_wrapped(|ui| {
                let first = ui.button("A fairly wide button here").rect;
                segmented(ui, &["Grid", "List"], 0);
                (first, ui.min_rect().right())
            })
            .inner
        });
        assert!(right <= 320.0, "nothing runs past the window's edge ({right})");
        assert!(first.right() < 320.0);
    }

    #[test]
    fn a_search_box_never_asks_for_more_than_the_room_left() {
        let right = frame(300.0, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut text = String::new();
                search_box(ui, &mut text, "Search", 1000.0);
                ui.min_rect().right()
            })
            .inner
        });
        assert!(right <= 300.0, "the box fits the window ({right})");
    }
}
