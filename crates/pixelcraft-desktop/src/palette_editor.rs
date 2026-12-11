//! Palette workflow UI. Previews never enter committed document/Undo state.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

type PaletteSwap = (usize, usize, bool);
struct PaletteRollback {
    working: Document,
    swaps: Vec<PaletteSwap>,
    slot_map: Vec<usize>,
}
pub(super) struct PaletteEditor {
    source: Document,
    generation: u64,
    pub(super) rgb: [i16; 3],
    hsl: [f32; 3],
    use_hsl: bool,
    recolor: bool,
    selected: Vec<usize>,
    working: Document,
    prepared: Option<Document>,
    texture: Option<egui::TextureHandle>,
    worker: Option<mpsc::Receiver<Result<(Document, egui::ColorImage), String>>>,
    cancelled: Arc<AtomicBool>,
    slot_map: Vec<usize>,
    swaps: Vec<PaletteSwap>,
    rollback: Option<PaletteRollback>,
    notice: Option<String>,
    dirty: bool,
    error: Option<String>,
    board: bool,
    anchor: usize,
    cell: [i16; 2],
    confirm_arrange: bool,
    drag_origin: Option<(usize, Pos2)>,
}
impl Drop for PaletteEditor {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
impl PaletteEditor {
    fn swap_entries(&mut self, a: usize, b: usize, preserve: bool) -> Result<(), String> {
        if self.swaps.len() >= 32 {
            return Err("Apply these swaps before adding more".into());
        }
        if a >= self.working.palette.len() || b >= self.working.palette.len() {
            return Err("Invalid palette position".into());
        }
        if a == b {
            return Ok(());
        }
        if self
            .working
            .frame_palettes
            .iter()
            .any(|p| a >= p.len() || b >= p.len())
        {
            return Err("A frame palette is missing the selected swatches".into());
        }
        if !preserve
            && self.working.color_mode == ColorMode::Indexed
            && [a, b].contains(&self.working.transparent_index)
        {
            return Err(
                "The transparent entry can only be swapped while preserving artwork".into(),
            );
        }
        if !preserve && self.working.color_mode == ColorMode::Grayscale {
            return Err("Convert to RGB or indexed color before recoloring artwork".into());
        }
        self.rollback = Some(PaletteRollback {
            working: self.working.clone(),
            swaps: self.swaps.clone(),
            slot_map: self.slot_map.clone(),
        });
        // Only mirror small palette metadata here. Raster work belongs to the cancellable worker.
        if preserve {
            self.working.palette_layout = (0..self.working.palette.len())
                .map(|i| Some(self.working.palette_cell(i)))
                .collect();
            self.working.palette_layout.swap(a, b);
            self.working
                .palette_names
                .resize(self.working.palette.len(), String::new());
            self.working.palette_names.swap(a, b);
            if self.working.transparent_index == a {
                self.working.transparent_index = b;
            } else if self.working.transparent_index == b {
                self.working.transparent_index = a;
            }
            for slot in &mut self.slot_map {
                if *slot == a {
                    *slot = b;
                } else if *slot == b {
                    *slot = a;
                }
            }
        }
        self.working.palette.swap(a, b);
        for p in &mut self.working.frame_palettes {
            p.swap(a, b);
        }
        self.swaps.push((a, b, preserve));
        Ok(())
    }
    fn edited(&self) -> Result<Document, String> {
        let mut next = self.source.clone();
        for &(a, b, preserve) in &self.swaps {
            next.swap_palette_entries_until(a, b, preserve, || {
                self.cancelled.load(Ordering::Relaxed)
            })?;
        }
        next.palette_layout = self.working.palette_layout.clone();
        if !self.selected.is_empty() {
            let adjustment = if self.use_hsl {
                PaletteAdjustment::Hsl {
                    hue_degrees: self.hsl[0],
                    saturation: self.hsl[1] / 100.,
                    lightness: self.hsl[2] / 100.,
                }
            } else {
                PaletteAdjustment::Rgb { delta: self.rgb }
            };
            next.adjust_palette_entries_until(&self.selected, adjustment, self.recolor, || {
                self.cancelled.load(Ordering::Relaxed)
            })?;
        }
        Ok(next)
    }
}
impl PixelCraft {
    pub(super) fn open_palette_editor(&mut self) {
        self.playing = false;
        let anchor = self.palette_index.min(self.session.doc.palette.len() - 1);
        let selected = if self.picked_swatches().is_empty() {
            vec![anchor]
        } else {
            self.picked_swatches().to_vec()
        };
        self.palette_editor = Some(PaletteEditor {
            source: self.session.doc.clone(),
            working: self.session.doc.clone(),
            generation: self.power.bridge_generation,
            rgb: [0; 3],
            hsl: [0.; 3],
            use_hsl: false,
            recolor: false,
            selected,
            prepared: None,
            texture: None,
            worker: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            slot_map: (0..self.session.doc.palette.len()).collect(),
            swaps: Vec::new(),
            rollback: None,
            notice: None,
            dirty: true,
            error: None,
            board: false,
            anchor,
            cell: self.session.doc.palette_cell(anchor),
            confirm_arrange: false,
            drag_origin: None,
        });
    }
    pub(super) fn apply_palette_editor(&mut self) -> Result<(), String> {
        let editor = self
            .palette_editor
            .take()
            .ok_or("Palette editor is closed")?;
        if editor.generation != self.power.bridge_generation || editor.source != self.session.doc {
            return Err("Sprite changed; reopen the palette editor".into());
        }
        let next = editor
            .prepared
            .clone()
            .map(Ok)
            .unwrap_or_else(|| editor.edited())?;
        if next != self.session.doc {
            let frame = self.session.frame;
            let primary_tracked =
                editor.source.palette_for(frame).get(self.palette_index) == Some(&self.fg);
            let secondary_tracked = self
                .secondary_palette_index
                .is_some_and(|slot| editor.source.palette_for(frame).get(slot) == Some(&self.bg));
            self.remember_action("Edit palette");
            self.session.doc = next;
            self.palette_index = editor
                .slot_map
                .get(self.palette_index)
                .copied()
                .unwrap_or(self.palette_index);
            self.secondary_palette_index = self
                .secondary_palette_index
                .map(|slot| editor.slot_map.get(slot).copied().unwrap_or(slot));
            if primary_tracked {
                self.fg = self
                    .session
                    .doc
                    .palette_for(frame)
                    .get(self.palette_index)
                    .copied()
                    .unwrap_or(self.fg);
            }
            if secondary_tracked && let Some(slot) = self.secondary_palette_index {
                self.bg = self
                    .session
                    .doc
                    .palette_for(frame)
                    .get(slot)
                    .copied()
                    .unwrap_or(self.bg);
            }
        }
        self.status = "Palette updated".into();
        Ok(())
    }
    pub(super) fn palette_edit_texture(&self) -> Option<&egui::TextureHandle> {
        self.palette_editor
            .as_ref()
            .filter(|e| {
                e.generation == self.power.bridge_generation && !e.dirty && e.worker.is_none()
            })
            .and_then(|e| e.texture.as_ref())
    }
    pub(super) fn palette_editor_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut e) = self.palette_editor.take() else {
            return;
        };
        if e.generation != self.power.bridge_generation
            || e.source.editor_id.runtime_key() != self.session.doc.editor_id.runtime_key()
        {
            self.status = "Palette preview cancelled because the sprite changed".into();
            return;
        }
        if let Some(worker) = &e.worker {
            match worker.try_recv() {
                Ok(result) => {
                    e.worker = None;
                    if !e.dirty {
                        match result {
                            Ok((doc, image)) => {
                                e.rollback = None;
                                e.texture = Some(ctx.load_texture(
                                    "palette-batch-preview",
                                    image,
                                    egui::TextureOptions::NEAREST,
                                ));
                                e.prepared = Some(doc);
                                e.error = None;
                            }
                            Err(error) => {
                                if let Some(PaletteRollback {
                                    working,
                                    swaps,
                                    slot_map,
                                }) = e.rollback.take()
                                {
                                    e.working = working;
                                    e.swaps = swaps;
                                    e.slot_map = slot_map;
                                    e.notice = Some(error);
                                    e.dirty = true;
                                    e.error = None;
                                } else {
                                    e.error = Some(error);
                                }
                                e.prepared = None;
                                e.texture = None;
                            }
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    e.worker = None;
                    e.error = Some("Palette preview worker stopped".into());
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                }
            }
        }
        let mut changed = false;
        let mut apply = false;
        let mut cancel = false;
        let close = fluent::modal_dialog_sized(ctx, "Palette editor", 560., |ui| {
            ui.horizontal(|ui| {
                if let Some(texture) = &e.texture {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(texture.size_vec2() * (88. / texture.size_vec2().max_elem())).texture_options(egui::TextureOptions::NEAREST));
                } else {
                    ui.allocate_ui(Vec2::splat(88.), |ui| { ui.centered_and_justified(|ui| { ui.label("Updating preview…"); }); });
                }
                ui.vertical(|ui| {
                    ui.strong("Artwork preview • current frame");
                    ui.label(match e.source.color_mode {
                        ColorMode::Indexed => "Indexed: selected entries update artwork across all frames.",
                        ColorMode::Rgba if e.recolor => "RGBA: selected entries and exact matching pixels update across all frames.",
                        ColorMode::Rgba => "RGBA: selected palette entries only; enable recoloring to update artwork.",
                        ColorMode::Grayscale => "Grayscale: selected palette entries only.",
                    });
                    ui.small("Apply saves changes. Cancel keeps the original artwork and layout.");
                });
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 330.).max(100.))
                .min_scrolled_height((ctx.content_rect().height() - 330.).clamp(100., 470.))
                .show(ui, |ui| {
                    ui.add_enabled_ui(e.rollback.is_none(), |ui| {
                        ui.label("Select colors to edit together • applies across all frames");
                        ui.horizontal(|ui| {
                            changed |= ui
                                .selectable_value(&mut e.board, false, "Swatches")
                                .changed();
                            changed |= ui
                                .selectable_value(&mut e.board, true, "Spatial board")
                                .changed();
                        });
                        if e.board {
                            changed |= palette_board(ui, &mut e, self.session.frame);
                        } else {
                            let display = e
                                .prepared
                                .as_ref()
                                .unwrap_or(&e.working)
                                .palette_for(self.session.frame)
                                .to_vec();
                            egui::ScrollArea::vertical()
                                .id_salt("palette-edit-swatches")
                                .max_height(180.)
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for (slot, &p) in
                                            display.iter().take(e.working.palette.len()).enumerate()
                                        {
                                            let selected = e.selected.contains(&slot);
                                            let r = ui.add(
                                                egui::Button::new(" ")
                                                    .fill(Color32::from_rgba_unmultiplied(
                                                        p[0], p[1], p[2], p[3],
                                                    ))
                                                    .min_size(Vec2::splat(32.))
                                                    .selected(selected),
                                            );
                                            if selected {
                                                let contrast = if p[3] < 128 {
                                                    ui.visuals().text_color()
                                                } else if u32::from(p[0]) * 299
                                                    + u32::from(p[1]) * 587
                                                    + u32::from(p[2]) * 114
                                                    > 128000
                                                {
                                                    Color32::BLACK
                                                } else {
                                                    Color32::WHITE
                                                };
                                                let center = r.rect.center();
                                                ui.painter().line_segment(
                                                    [
                                                        center + Vec2::new(-6., 0.),
                                                        center + Vec2::new(-2., 4.),
                                                    ],
                                                    Stroke::new(2., contrast),
                                                );
                                                ui.painter().line_segment(
                                                    [
                                                        center + Vec2::new(-2., 4.),
                                                        center + Vec2::new(6., -5.),
                                                    ],
                                                    Stroke::new(2., contrast),
                                                );
                                            }
                                            let name = e
                                                .working
                                                .palette_names
                                                .get(slot)
                                                .filter(|s| !s.is_empty())
                                                .cloned()
                                                .unwrap_or_else(|| format!("Color {slot}"));
                                            r.widget_info(|| {
                                                egui::WidgetInfo::selected(
                                                    egui::WidgetType::Checkbox,
                                                    true,
                                                    selected,
                                                    name.clone(),
                                                )
                                            });
                                            if r.on_hover_text(format!(
                                                "{name} • #{:02X}{:02X}{:02X}",
                                                p[0], p[1], p[2]
                                            ))
                                            .clicked()
                                            {
                                                if selected {
                                                    e.selected.retain(|&i| i != slot);
                                                } else {
                                                    e.selected.push(slot);
                                                }
                                                e.anchor = slot;
                                                e.cell = e.working.palette_cell(slot);
                                                changed = true;
                                            }
                                        }
                                    });
                                });
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Select all").clicked() {
                                e.selected = (0..e.working.palette.len()).collect();
                                changed = true;
                            }
                            if ui.button("Clear selection").clicked() {
                                e.selected.clear();
                                changed = true;
                            }
                            ui.label(format!("{} selected", e.selected.len()));
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            changed |= ui.selectable_value(&mut e.use_hsl, false, "RGB").changed();
                            changed |= ui.selectable_value(&mut e.use_hsl, true, "HSL").changed();
                        });
                        ui.scope(|ui| {
                            ui.spacing_mut().slider_width =
                                (ui.available_width() - 150.).clamp(100., 360.);
                            ui.visuals_mut().selection.bg_fill = self.colors().accent;
                            ui.visuals_mut().widgets.inactive.bg_fill = self.colors().accent;
                            if e.use_hsl {
                                for (i, label) in ["Hue °", "Saturation %", "Lightness %"]
                                    .into_iter()
                                    .enumerate()
                                {
                                    let range = if i == 0 { -360. ..=360. } else { -100. ..=100. };
                                    changed |= ui
                                        .add(egui::Slider::new(&mut e.hsl[i], range).text(label))
                                        .changed();
                                }
                            } else {
                                for (i, label) in ["Red", "Green", "Blue"].into_iter().enumerate() {
                                    changed |= ui
                                        .add(
                                            egui::Slider::new(&mut e.rgb[i], -255..=255)
                                                .text(label),
                                        )
                                        .changed();
                                }
                            }
                        });
                        if e.source.color_mode == ColorMode::Rgba {
                            changed |= ui
                                .checkbox(
                                    &mut e.recolor,
                                    "Also recolor matching pixels in artwork (exact RGBA)",
                                )
                                .changed();
                        }
                        ui.add_enabled_ui(e.selected.len() == 2, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for (preserve, label) in [
                                    (true, "Swap positions • keep artwork"),
                                    (false, "Swap colors • recolor artwork"),
                                ] {
                                    if !preserve && e.source.color_mode == ColorMode::Grayscale {
                                        continue;
                                    }
                                    if ui.button(label).clicked() {
                                        let [a, b] = [e.selected[0], e.selected[1]];
                                        match e.swap_entries(a, b, preserve) {
                                            Ok(()) => changed = true,
                                            Err(error) => e.error = Some(error),
                                        }
                                    }
                                }
                            });
                        });
                        if e.selected.len() != 2 {
                            ui.small("Select exactly two swatches to swap positions or colors.");
                        }
                        if e.board {
                            ui.separator();
                            ui.strong(format!("Active anchor: swatch {}", e.anchor + 1));
                            ui.small("Moving and arranging use this anchor; color adjustments use all selected swatches.");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::DragValue::new(&mut e.cell[0])
                                        .range(-256..=256)
                                        .prefix("Q "),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut e.cell[1])
                                        .range(-256..=256)
                                        .prefix("R "),
                                );
                                if ui.button("Move anchor").clicked() {
                                    match e.working.move_palette_cell(e.anchor, e.cell) {
                                        Ok(()) => changed = true,
                                        Err(error) => e.error = Some(error),
                                    }
                                }
                            });
                            if ui.button("Arrange around anchor…").clicked() {
                                e.confirm_arrange = true;
                            }
                            if e.confirm_arrange {
                                ui.label(
                                "Replace manual positions with an OKLab similarity arrangement?",
                            );
                                ui.horizontal(|ui| {
                                    if ui.button("Replace arrangement").clicked() {
                                        match e.working.arrange_palette_around(e.anchor) {
                                            Ok(()) => changed = true,
                                            Err(error) => e.error = Some(error),
                                        }
                                        e.confirm_arrange = false;
                                    }
                                    if ui.button("Keep manual layout").clicked() {
                                        e.confirm_arrange = false;
                                    }
                                });
                            }
                        }
                        if let Some(notice) = &e.notice {
                            ui.colored_label(ui.visuals().error_fg_color, notice);
                        }
                        if let Some(error) = &e.error {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                        if e.worker.is_some() {
                            ui.spinner();
                            ui.label("Updating preview…");
                        }
                    });
                });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                apply = ui
                    .add_enabled(
                        !changed && !e.dirty && e.worker.is_none() && e.prepared.is_some(),
                        egui::Button::new("Apply"),
                    )
                    .clicked();
                cancel = ui.button("Cancel").clicked();
                if ui
                    .add_enabled(e.rollback.is_none(), egui::Button::new("Reset adjustments"))
                    .clicked()
                {
                    e.rgb = [0; 3];
                    e.hsl = [0.; 3];
                    changed = true;
                }
            });
            cancel
        });
        if close {
            return;
        }
        if changed {
            e.cancelled.store(true, Ordering::Relaxed);
            e.dirty = true;
            e.prepared = None;
            e.texture = None;
        }
        if e.dirty && e.worker.is_none() {
            e.cancelled = Arc::new(AtomicBool::new(false));
            let draft = PaletteEditor {
                source: e.source.clone(),
                working: e.working.clone(),
                generation: e.generation,
                rgb: e.rgb,
                hsl: e.hsl,
                use_hsl: e.use_hsl,
                recolor: e.recolor,
                selected: e.selected.clone(),
                prepared: None,
                texture: None,
                worker: None,
                cancelled: Arc::clone(&e.cancelled),
                slot_map: e.slot_map.clone(),
                swaps: e.swaps.clone(),
                rollback: None,
                notice: None,
                dirty: false,
                error: None,
                board: false,
                anchor: 0,
                cell: [0; 2],
                confirm_arrange: false,
                drag_origin: None,
            };
            let (tx, rx) = mpsc::channel();
            let frame = self.session.frame;
            let max_side = ctx.input(|i| i.max_texture_side).clamp(1, 1024);
            let display = Arc::clone(&self.display_profile.bytes);
            std::thread::spawn(move || {
                let result = draft.edited().and_then(|doc| {
                    bounded_palette_image(&doc, frame, max_side, &display, || {
                        draft.cancelled.load(Ordering::Relaxed)
                    })
                    .map(|image| (doc, image))
                });
                let _ = tx.send(result);
            });
            e.worker = Some(rx);
            e.dirty = false;
            ctx.request_repaint();
        }
        self.palette_editor = Some(e);
        if apply && let Err(error) = self.apply_palette_editor() {
            self.status = error;
        }
    }
}

fn palette_board(ui: &mut egui::Ui, e: &mut PaletteEditor, frame: usize) -> bool {
    let mut changed = false;
    let cells = (0..e.working.palette.len())
        .map(|i| e.working.palette_cell(i))
        .collect::<Vec<_>>();
    let centers = cells
        .iter()
        .map(|c| {
            Vec2::new(
                1.73205 * (f32::from(c[0]) + f32::from(c[1]) / 2.),
                1.5 * f32::from(c[1]),
            )
        })
        .collect::<Vec<_>>();
    let min = centers
        .iter()
        .fold(Vec2::splat(f32::INFINITY), |a, &b| a.min(b));
    let max = centers
        .iter()
        .fold(Vec2::splat(f32::NEG_INFINITY), |a, &b| a.max(b));
    let size = 18.;
    let area = Vec2::new(
        ((max.x - min.x + 2.) * size).max(200.),
        ((max.y - min.y + 2.) * size).max(100.),
    );
    egui::ScrollArea::both()
        .max_height(220.)
        .id_salt("palette-board")
        .show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(area, Sense::hover());
            for (i, offset) in centers.iter().enumerate() {
                let center = rect.min + (*offset - min + Vec2::splat(1.)) * size;
                let r = ui.interact(
                    Rect::from_center_size(center, Vec2::splat(30.)),
                    ui.id().with(("cell", i)),
                    Sense::click_and_drag(),
                );
                let p = e
                    .prepared
                    .as_ref()
                    .unwrap_or(&e.working)
                    .palette_for(frame)
                    .get(i)
                    .copied()
                    .unwrap_or(e.working.palette[i]);
                let selected = e.selected.contains(&i);
                let stroke = if selected || r.has_focus() {
                    Stroke::new(2., ui.visuals().selection.stroke.color)
                } else {
                    Stroke::new(
                        if r.hovered() { 2. } else { 1. },
                        ui.visuals().widgets.noninteractive.bg_stroke.color,
                    )
                };
                let points = (0..6)
                    .map(|j| {
                        let a = (60. * j as f32 - 30.).to_radians();
                        center + Vec2::angled(a) * 16.
                    })
                    .collect();
                ui.painter().add(egui::Shape::convex_polygon(
                    points,
                    Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]),
                    stroke,
                ));
                r.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        true,
                        selected,
                        format!("Palette color {i}"),
                    )
                });
                if r.clicked() {
                    if selected {
                        e.selected.retain(|&s| s != i);
                    } else {
                        e.selected.push(i);
                    }
                    e.anchor = i;
                    e.cell = cells[i];
                    changed = true;
                }
                if r.drag_started() {
                    e.drag_origin = ui
                        .input(|input| input.pointer.press_origin())
                        .map(|p| (i, p));
                }
                let mut cell = cells[i];
                if r.drag_stopped() {
                    let delta = e
                        .drag_origin
                        .take()
                        .filter(|(slot, _)| *slot == i)
                        .and_then(|(_, start)| r.interact_pointer_pos().map(|end| end - start))
                        .unwrap_or_default();
                    let dr = (delta.y / (1.5 * size)).round() as i16;
                    let dq = (delta.x / (1.73205 * size) - f32::from(dr) / 2.).round() as i16;
                    cell = [cell[0].saturating_add(dq), cell[1].saturating_add(dr)];
                }
                if r.has_focus() {
                    ui.input(|input| {
                        for (key, d) in [
                            (egui::Key::ArrowLeft, [-1, 0]),
                            (egui::Key::ArrowRight, [1, 0]),
                            (egui::Key::ArrowUp, [0, -1]),
                            (egui::Key::ArrowDown, [0, 1]),
                        ] {
                            if input.key_pressed(key) {
                                cell = [cell[0] + d[0], cell[1] + d[1]];
                            }
                        }
                    });
                }
                if cell != cells[i] {
                    match e.working.move_palette_cell(i, cell) {
                        Ok(()) => {
                            if e.anchor == i {
                                e.cell = cell;
                            }
                            changed = true;
                        }
                        Err(error) => e.error = Some(error),
                    }
                }
            }
        });
    if ui.input(|input| input.pointer.any_released()) {
        e.drag_origin = None;
    }
    changed
}

fn bounded_palette_image(
    doc: &Document,
    frame: usize,
    max_side: usize,
    display: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<egui::ColorImage, String> {
    let limit = max_side.clamp(1, 1024);
    let ratio = (doc.width.max(doc.height) as f64 / limit as f64).max(1.);
    let width = ((doc.width as f64 / ratio).ceil() as usize)
        .max(1)
        .min(limit);
    let height = ((doc.height as f64 / ratio).ceil() as usize)
        .max(1)
        .min(limit);
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        if cancelled() {
            return Err("Palette preview cancelled".into());
        }
        let source_y = (y * doc.height / height).min(doc.height - 1);
        let row = doc
            .composite_view_region(frame, [0, source_y], [doc.width, 1])
            .ok_or("Invalid preview frame")?;
        pixels.extend((0..width).map(|x| row[(x * doc.width / width).min(doc.width - 1)]));
    }
    let (image, _) = PixelCraft::display_frame_pixels(doc, pixels, [width, height], display);
    if cancelled() {
        return Err("Palette preview cancelled".into());
    }
    Ok(image)
}

#[cfg(test)]
mod preview_tests {
    use super::*;
    #[test]
    fn palette_preview_is_bounded_by_gpu_limit_and_cancellable() {
        let doc = Document::new(16384, 1);
        let image = bounded_palette_image(&doc, 0, 64, &[], || false).unwrap();
        assert_eq!(image.size, [64, 1]);
        assert!(bounded_palette_image(&doc, 0, 64, &[], || true).is_err());
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    #[test]
    fn prepared_palette_preview_is_visible_inside_the_dialog() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        app.open_palette_editor();
        let texture = ctx.load_texture(
            "visible-preview-test",
            egui::ColorImage::filled([8, 8], Color32::RED),
            egui::TextureOptions::NEAREST,
        );
        let id = texture.id();
        let e = app.palette_editor.as_mut().unwrap();
        e.texture = Some(texture);
        e.prepared = Some(e.source.clone());
        e.dirty = false;
        let mut last = None;
        for _ in 0..3 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(700., 650.))),
                    ..Default::default()
                },
                |ui| app.palette_editor_dialog(ui.ctx()),
            );
            out.textures_delta.clear();
            last = Some(out);
        }
        let out = last.unwrap();
        let shapes = ctx.tessellate(out.shapes, out.pixels_per_point);
        assert!(
            shapes.iter().any(|shape| match &shape.primitive {
                egui::epaint::Primitive::Mesh(mesh) =>
                    mesh.texture_id == id
                        && mesh
                            .vertices
                            .iter()
                            .all(|v| shape.clip_rect.contains(v.pos)),
                _ => false,
            }),
            "prepared artwork must be visible in the palette dialog itself"
        );
    }

    #[test]
    fn palette_layout_only_apply_keeps_free_picked_foreground() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        app.fg = [13, 17, 19, 255];
        app.open_palette_editor();
        app.palette_editor
            .as_mut()
            .unwrap()
            .working
            .move_palette_cell(0, [-1, -1])
            .unwrap();
        app.apply_palette_editor().unwrap();
        assert_eq!(app.fg, [13, 17, 19, 255]);
    }
}
#[cfg(test)]
mod board_interaction_tests {
    use super::*;
    fn render(
        ctx: &egui::Context,
        e: &mut PaletteEditor,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900., 500.))),
            events,
            ..Default::default()
        };
        {
            let mut out = ctx.run_ui(input, |ui| {
                palette_board(ui, e, 0);
            });
            out.textures_delta.clear();
            out
        }
    }
    fn button(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }
    #[test]
    fn click_a_then_drag_b_to_empty_cell() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        app.open_palette_editor();
        let mut e = app.palette_editor.take().unwrap();
        render(&ctx, &mut e, vec![]);
        let out = render(&ctx, &mut e, vec![]);
        let centers = out
            .shapes
            .iter()
            .filter_map(|p| {
                if let egui::Shape::Path(p) = &p.shape {
                    if p.points.len() == 6 {
                        Some(p.points.iter().fold(Vec2::ZERO, |a, p| a + p.to_vec2()) / 6.)
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert!(centers.len() >= 2);
        let a = centers[0].to_pos2();
        let b = centers[1].to_pos2();
        let target = b + Vec2::new(7. * 1.73205 * 18., 0.);
        render(
            &ctx,
            &mut e,
            vec![egui::Event::PointerMoved(a), button(a, true)],
        );
        render(&ctx, &mut e, vec![button(a, false)]);
        assert!(
            e.drag_origin.is_none(),
            "selection must not retain a drag origin"
        );
        render(
            &ctx,
            &mut e,
            vec![egui::Event::PointerMoved(b), button(b, true)],
        );
        render(&ctx, &mut e, vec![egui::Event::PointerMoved(target)]);
        render(&ctx, &mut e, vec![button(target, false)]);
        assert_eq!(
            e.working.palette_cell(1),
            [8, 0],
            "first drag after selecting another swatch must move B"
        );
    }
}
