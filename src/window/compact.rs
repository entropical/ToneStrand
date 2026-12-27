//! The compact layout, for a phone (`theme::compact`): one row of top bar, the pedal's presets as a page of their own
//! (the Presets button) instead of a side panel, and the editor as one page that scrolls: the preset's bar, the chain,
//! then the block or controllers panel. Everything else is the same code as the desktop layout.

use super::*;

impl App {
    /// Go to a page, as the page tabs do.
    pub(super) fn set_view(&mut self, v: View) {
        self.view = v;
        self.presets_open = false;
        if v == View::Library {
            self.scan_library();
        }
        if v == View::Irs && self.irs.is_none() && self.link.is_some() && self.connected.is_some() {
            self.send(Cmd::ListIrs);
        }
    }

    /// The top bar on a phone: the page, the pedal's presets, the connection, and the rest in a menu.
    pub(super) fn compact_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top-compact")
            .frame(egui::Frame::new().fill(panel()).inner_margin(egui::Margin::symmetric(8, 6)).stroke(Stroke::new(1.0_f32, line())))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(30.0);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if let Some(t) = theme::logo(ui.ctx(), theme::Logo::MarkSquare) {
                        ui.add(egui::Image::new(&t).fit_to_exact_size(Vec2::new(30.0, 17.0)));
                    }
                    // The page, as a menu (the four tabs don't fit a phone).
                    let pages = [(View::Editor, "Editor"), (View::Library, "Library"), (View::Irs, "IRs"), (View::Settings, "Settings")];
                    let now = pages.iter().find(|p| p.0 == self.view).map_or("Tests", |p| p.1);
                    let mut go = None;
                    let r = ui.menu_button(RichText::new(format!("{now}     ")).strong(), |ui| {
                        for (v, name) in pages {
                            if ui.selectable_label(v == self.view && !self.presets_open, name).clicked() {
                                go = Some(v);
                                ui.close_menu();
                            }
                        }
                    });
                    // A small down-pointing triangle, painted (the font has none).
                    let c = egui::pos2(r.response.rect.right() - 13.0, r.response.rect.center().y);
                    ui.painter().add(egui::Shape::convex_polygon(
                        vec![c + Vec2::new(-4.0, -2.5), c + Vec2::new(4.0, -2.5), c + Vec2::new(0.0, 3.0)],
                        muted(),
                        Stroke::NONE,
                    ));
                    if let Some(v) = go {
                        self.set_view(v);
                    }
                    // The pedal's presets, on a page of their own.
                    if self.view == View::Editor || self.connected.is_some() {
                        let open = self.presets_open;
                        if ui.selectable_label(open, "Presets").on_hover_text("The presets on the pedal").clicked() {
                            self.presets_open = !open;
                            if !open {
                                self.view = View::Editor;
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.compact_more_menu(ui);
                        // The connection: a status light (painted) and the menu with USB, boxes and pairing.
                        let (dot, text) = match (&self.connected, self.connecting) {
                            // Just the pedal ("HX Stomp", not "... via ToneStrand Box e8541f"): the whole name
                            // covers the page menu and Presets on a phone. The menu shows the rest.
                            (Some(n), _) => (good(), short_pedal_name(n)),
                            (None, true) => (orange(), "...".to_owned()),
                            _ => (muted(), "Pedal".to_owned()),
                        };
                        let label = RichText::new(text).color(if self.connected.is_some() { ink() } else { muted() });
                        let r = ui.menu_button(label, |ui| {
                            ui.set_max_width(ui.ctx().screen_rect().width() - 24.0);
                            self.devices_card(ui, ctx);
                        });
                        r.response.on_hover_text("Connect to the pedal (USB or ToneStrand Box)");
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.5, dot);
                    });
                });
            });
    }

    /// The top bar's right-hand controls on a phone: the unit, New preset and Open.
    fn compact_more_menu(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        let mut new = false;
        let locked = self.connected.is_some() && !self.ask_helix;
        ui.menu_button("More", |ui| {
            if ui.button("New preset").clicked() {
                new = true;
                ui.close_menu();
            }
            self.open_controls(ui);
            ui.separator();
            ui.label(RichText::new("Unit").small().color(muted()));
            if locked {
                ui.label(RichText::new(crate::units::unit_name(self.unit)).strong()).on_hover_text("Detected from the connected pedal");
            } else {
                for (d, n) in crate::snapshots::UNITS {
                    if self.ask_helix && !n.starts_with("Helix") {
                        continue;
                    }
                    if ui.selectable_label(d == self.unit, n).clicked() {
                        if d != self.unit {
                            pick = Some(d);
                        }
                        ui.close_menu();
                    }
                }
            }
        });
        if new {
            self.new_preset();
        }
        if let Some(d) = pick {
            if self.ask_helix {
                self.settings.helix_model = Some(d);
                self.settings.save();
            }
            self.set_unit(d);
        }
    }

    /// The pedal's presets as a page (the Presets button), in place of the editor.
    pub(super) fn compact_presets_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(panel()).inner_margin(egui::Margin::symmetric(10, 8))).show(
            ctx,
            |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.pedal_card(ui));
                self.left_rect = ui.max_rect();
            },
        );
    }

    /// The editor on a phone: one page that scrolls, with the preset's tabs and bar, the chain, then the block or
    /// controllers panel, each as tall as it needs.
    pub(super) fn compact_studio(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().frame(egui::Frame::new().fill(bg()).inner_margin(egui::Margin::ZERO)).show(ctx, |ui| {
            egui::ScrollArea::vertical().id_salt("compact-editor").auto_shrink([false, false]).show(ui, |ui| {
                egui::Frame::new().inner_margin(egui::Margin { left: 10, right: 10, top: 6, bottom: 4 }).show(ui, |ui| self.tabs(ui));
                if self.docs.is_empty() {
                    return;
                }
                let i = self.active.min(self.docs.len() - 1);
                egui::Frame::new().fill(card_bg()).inner_margin(egui::Margin::symmetric(10, 7)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.studio_preset_bar(ui, i);
                });
                egui::Frame::new().inner_margin(egui::Margin { left: 10, right: 10, top: 6, bottom: 10 }).show(ui, |ui| {
                    if let Some(n) = editors::current_note(ui.ctx()) {
                        ui.label(RichText::new(n).color(orange()));
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
                    }
                    self.editor(ui, i, 1);
                });
                egui::Frame::new().fill(panel()).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new(BLOCK_PANEL_RECT), ui.max_rect()));
                    let tab_id = egui::Id::new("studio-dock-tab");
                    // TONESTRAND_DOCK_TAB=1 starts on Controllers (for pictures), as in the desktop layout.
                    let mut tab: usize = ui
                        .data(|d| d.get_temp(tab_id))
                        .unwrap_or_else(|| std::env::var("TONESTRAND_DOCK_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
                    if let Some(t) = theme::segmented(ui, &["Block", "Controllers"], tab) {
                        tab = t;
                    }
                    ui.data_mut(|d| d.insert_temp(tab_id, tab));
                    ui.add_space(4.0);
                    self.editor(ui, i, if tab == 0 { 2 } else { 3 });
                });
            });
        });
    }
}

/// A connection's name without how it is reached: "HX Stomp via ToneStrand Box e8541f" is "HX Stomp".
fn short_pedal_name(name: &str) -> String {
    name.split(" via ").next().unwrap_or(name).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A few frames of `draw` on a phone's screen (384 points wide): the rectangle of the window titled `title`.
    fn window_rect(app: &mut App, title: &str, draw: impl Fn(&mut App, &egui::Context)) -> egui::Rect {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(384.0, 750.0));
        for _ in 0..3 {
            let raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let _ = ctx.run(raw, |ctx| draw(app, ctx));
        }
        ctx.memory(|m| m.area_rect(egui::Id::new(title))).expect("the window was drawn")
    }

    fn app() -> App {
        let (tx, rx) = channel();
        let library = std::env::temp_dir().join("tonestrand-compact-tests-never-created");
        App::bare(Settings::default(), egui::Context::default(), tx, rx, library)
    }

    #[test]
    fn the_first_connection_notice_fits_a_phone() {
        let mut a = app();
        a.unit_notice = Some(2162694);
        let r = window_rect(&mut a, "Connected to HX Stomp", |a, ctx| a.unit_notice_window(ctx));
        assert!(r.width() <= 384.0 && r.left() >= 0.0 && r.right() <= 384.0, "{r:?}");
    }

    #[test]
    fn a_conversion_report_fits_a_phone() {
        let mut a = app();
        let lines = vec!["A rather long line about what had to change to fit the unit, which must wrap on a phone".to_owned(); 3];
        a.unit_report = Some(("This preset doesn't fit the HX Stomp".into(), lines, true));
        let r = window_rect(&mut a, "unit-report", |a, ctx| a.dialogs(ctx));
        assert!(r.right() <= 384.0 && r.left() >= 0.0, "{r:?}");
    }

    #[test]
    fn the_top_bar_names_just_the_pedal() {
        assert_eq!(short_pedal_name("HX Stomp via ToneStrand Box e8541f"), "HX Stomp");
        assert_eq!(short_pedal_name("HX Stomp XL"), "HX Stomp XL");
    }
}
