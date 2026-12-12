//! Palette workflow UI. Previews never enter committed document/Undo state.
use super::*;
use pixelcraft_automation::palette_draft::{PaletteDraft, PalettePreview};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

enum PaletteProposal {
    Swap(usize, usize, bool),
    Move(usize, [i16; 2]),
    Arrange(usize),
}

struct PaletteWorker {
    request: PaletteDraft,
    result: mpsc::Receiver<Result<(PalettePreview, egui::ColorImage), String>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PaletteWorker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(super) struct PaletteEditor {
    source: Arc<Document>,
    generation: u64,
    pub(super) rgb: [i16; 3],
    hsl: [f32; 3],
    use_hsl: bool,
    recolor: bool,
    selected: Vec<usize>,
    // Structural edits are replayed before the one live adjustment from the controls.
    accepted: PaletteDraft,
    pending: Option<PaletteDraft>,
    preview: Option<PalettePreview>,
    texture: Option<egui::TextureHandle>,
    worker: Option<PaletteWorker>,
    notice: Option<String>,
    dirty: bool,
    error: Option<String>,
    board: bool,
    anchor: usize,
    cell: [i16; 2],
    confirm_arrange: bool,
    drag_origin: Option<(usize, Pos2)>,
}

impl PaletteEditor {
    fn view(&self) -> &Document {
        self.preview
            .as_ref()
            .map_or(self.source.as_ref(), |preview| &preview.document)
    }

    fn adjustment_command(&self) -> Option<Value> {
        if self.selected.is_empty() {
            return None;
        }
        let (space, delta) = if self.use_hsl {
            (
                "hsl",
                json!([self.hsl[0], self.hsl[1] / 100., self.hsl[2] / 100.]),
            )
        } else {
            ("rgb", json!(self.rgb))
        };
        Some(json!({
            "op": "palette-adjust",
            "slots": self.selected,
            "space": space,
            "delta": delta,
            "recolor": self.recolor,
        }))
    }

    fn structural_draft(&self) -> &PaletteDraft {
        self.pending.as_ref().unwrap_or(&self.accepted)
    }

    fn matches_request(&self, request: &PaletteDraft) -> bool {
        request
            .commands()
            .strip_prefix(self.structural_draft().commands())
            .is_some_and(|suffix| suffix == self.adjustment_command().as_slice())
    }

    fn current_preview(&self) -> Option<&PalettePreview> {
        self.preview.as_ref().filter(|preview| {
            !self.dirty
                && self.worker.is_none()
                && self.pending.is_none()
                && self.matches_request(&preview.draft)
        })
    }

    fn propose(&mut self, proposal: PaletteProposal) -> Result<(), String> {
        let preview = self
            .current_preview()
            .ok_or("Wait for the current palette preview")?;
        let command = match proposal {
            PaletteProposal::Swap(first, second, preserve_artwork) => json!({
                "op": "palette-swap",
                "first": first,
                "second": second,
                "preserve_artwork": preserve_artwork,
            }),
            PaletteProposal::Move(slot, cell) => {
                let doc = &preview.document;
                let mut cells = (0..doc.palette.len())
                    .map(|i| doc.palette_cell(i))
                    .collect::<Vec<_>>();
                cells[slot] = cell;
                json!({"op": "palette-layout", "cells": cells})
            }
            PaletteProposal::Arrange(anchor) => json!({"op": "palette-arrange", "anchor": anchor}),
        };
        // A move supplies the complete layout, so it supersedes only the preceding layout.
        let draft = if command["op"] == "palette-layout"
            && let Some((last, prefix)) = self.accepted.commands().split_last()
            && last["op"] == "palette-layout"
        {
            let mut commands = prefix.to_vec();
            commands.push(command);
            PaletteDraft::new(&commands)?
        } else {
            self.accepted.with_command(command)?
        };
        self.pending = Some(draft);
        self.notice = None;
        self.dirty = true;
        Ok(())
    }

    fn controls_changed(&mut self) {
        if let Some(worker) = &self.worker {
            worker.cancelled.store(true, Ordering::Relaxed);
        }
        self.dirty = true;
    }

    fn preview_failed(&mut self, error: String) {
        if self.pending.take().is_some() {
            self.notice = Some(error);
        } else {
            self.error = Some(error);
        }
    }

    fn poll_preview(&mut self, ctx: &egui::Context) {
        let Some(worker) = &self.worker else {
            return;
        };
        let result = match worker.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => Err("Palette preview worker stopped".into()),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(30));
                return;
            }
        };
        let worker = self.worker.take().unwrap();
        if self.dirty || !self.matches_request(&worker.request) {
            self.dirty = true;
            return;
        }
        match result {
            Ok((preview, image)) if preview.draft == worker.request => {
                if let Some(proposal) = self.pending.take() {
                    self.accepted = proposal;
                    self.cell = preview.document.palette_cell(self.anchor);
                }
                self.texture = Some(ctx.load_texture(
                    "palette-batch-preview",
                    image,
                    egui::TextureOptions::NEAREST,
                ));
                self.preview = Some(preview);
                self.error = None;
            }
            Ok(_) => self.dirty = true,
            Err(error) => self.preview_failed(error),
        }
    }

    fn start_preview(&mut self, ctx: &egui::Context, frame: usize, display: Arc<Vec<u8>>) {
        self.dirty = false;
        self.error = None;
        let structural = self.structural_draft();
        let request = if let Some(adjustment) = self.adjustment_command() {
            match structural.with_command(adjustment) {
                Ok(draft) => draft,
                Err(error) => {
                    self.preview_failed(error);
                    return;
                }
            }
        } else {
            structural.clone()
        };
        let (tx, rx) = mpsc::channel();
        let max_side = ctx.input(|i| i.max_texture_side);
        let source = Arc::clone(&self.source);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let worker_request = request.clone();
        std::thread::spawn(move || {
            let stopped = || worker_cancelled.load(Ordering::Relaxed);
            let result = worker_request
                .preview_until(&source, &stopped)
                .and_then(|preview| {
                    bounded_palette_image(&preview.document, frame, max_side, &display, stopped)
                        .map(|image| (preview, image))
                });
            let _ = tx.send(result);
        });
        self.worker = Some(PaletteWorker {
            request,
            result: rx,
            cancelled,
        });
        ctx.request_repaint();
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
            source: Arc::new(self.session.doc.clone()),
            generation: self.power.bridge_generation,
            rgb: [0; 3],
            hsl: [0.; 3],
            use_hsl: false,
            recolor: false,
            selected,
            accepted: PaletteDraft::default(),
            pending: None,
            preview: None,
            texture: None,
            worker: None,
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
        if editor.generation != self.power.bridge_generation
            || editor.source.as_ref() != &self.session.doc
        {
            return Err("Sprite changed; reopen the palette editor".into());
        }
        if editor.current_preview().is_none() {
            self.palette_editor = Some(editor);
            return Err("Wait for the current palette preview".into());
        }
        let PalettePreview {
            document: next,
            slot_map,
            ..
        } = editor.preview.unwrap();
        if next != self.session.doc {
            let frame = self.session.frame;
            let primary_tracked =
                editor.source.palette_for(frame).get(self.palette_index) == Some(&self.fg);
            let secondary_tracked = self
                .secondary_palette_index
                .is_some_and(|slot| editor.source.palette_for(frame).get(slot) == Some(&self.bg));
            self.remember_action("Edit palette");
            self.session.doc = next;
            self.palette_index = slot_map
                .get(self.palette_index)
                .copied()
                .unwrap_or(self.palette_index);
            self.secondary_palette_index = self
                .secondary_palette_index
                .map(|slot| slot_map.get(slot).copied().unwrap_or(slot));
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
                e.generation == self.power.bridge_generation && e.current_preview().is_some()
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
        e.poll_preview(ctx);
        let mut changed = false;
        let mut proposal = None;
        let mut apply = false;
        let mut cancel = false;
        let close = fluent::modal_dialog_sized(ctx, "Palette editor", 560., |ui| {
            ui.horizontal(|ui| {
                if let Some(texture) = &e.texture {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(texture.size_vec2() * (88. / texture.size_vec2().max_elem())).texture_options(egui::TextureOptions::NEAREST));
                } else {
                    ui.allocate_ui(Vec2::splat(88.), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.label(if e.error.is_some() { "Preview unavailable" } else { "Updating preview…" });
                        });
                    });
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
                    ui.add_enabled_ui(e.pending.is_none(), |ui| {
                        ui.label("Select colors to edit together • applies across all frames");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut e.board, false, "Swatches");
                            ui.selectable_value(&mut e.board, true, "Spatial board");
                        });
                        if e.board {
                            changed |= palette_board(ui, &mut e, self.session.frame, &mut proposal);
                        } else {
                            let swatch_count = e.view().palette.len();
                            let display = e.view().palette_for(self.session.frame).to_vec();
                            egui::ScrollArea::vertical()
                                .id_salt("palette-edit-swatches")
                                .max_height(180.)
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for (slot, &p) in
                                            display.iter().take(swatch_count).enumerate()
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
                                                .view()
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
                                                e.cell = e.view().palette_cell(slot);
                                                changed = true;
                                            }
                                        }
                                    });
                                });
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Select all").clicked() {
                                e.selected = (0..e.view().palette.len()).collect();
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
                        let structural_ready = !changed && proposal.is_none() && e.current_preview().is_some();
                        ui.add_enabled_ui(structural_ready && e.selected.len() == 2, |ui| {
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
                                        proposal = Some(PaletteProposal::Swap(a, b, preserve));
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
                            ui.add_enabled_ui(structural_ready && proposal.is_none(), |ui| {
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
                                    proposal = Some(PaletteProposal::Move(e.anchor, e.cell));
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
                                        proposal = Some(PaletteProposal::Arrange(e.anchor));
                                        e.confirm_arrange = false;
                                    }
                                    if ui.button("Keep manual layout").clicked() {
                                        e.confirm_arrange = false;
                                    }
                                });
                            }
                            });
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
                        !changed && proposal.is_none() && e.current_preview().is_some(),
                        egui::Button::new("Apply"),
                    )
                    .clicked();
                cancel = ui.button("Cancel").clicked();
                if ui
                    .add_enabled(e.pending.is_none(), egui::Button::new("Reset adjustments"))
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
            e.controls_changed();
        } else if let Some(proposal) = proposal
            && let Err(error) = e.propose(proposal)
        {
            e.notice = Some(error);
        }
        if e.dirty && e.worker.is_none() {
            e.start_preview(
                ctx,
                self.session.frame,
                Arc::clone(&self.display_profile.bytes),
            );
        }
        self.palette_editor = Some(e);
        if apply && let Err(error) = self.apply_palette_editor() {
            self.status = error;
        }
    }
}

fn palette_board(
    ui: &mut egui::Ui,
    e: &mut PaletteEditor,
    frame: usize,
    proposal: &mut Option<PaletteProposal>,
) -> bool {
    let mut changed = false;
    let view = e.view();
    let cells = (0..view.palette.len())
        .map(|i| view.palette_cell(i))
        .collect::<Vec<_>>();
    let frame_palette = view.palette_for(frame);
    let colors = view
        .palette
        .iter()
        .enumerate()
        .map(|(i, &base)| frame_palette.get(i).copied().unwrap_or(base))
        .collect::<Vec<_>>();
    let can_move = e.current_preview().is_some();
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
                    if can_move {
                        Sense::click_and_drag()
                    } else {
                        Sense::click()
                    },
                );
                let p = colors[i];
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
                if can_move && r.has_focus() {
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
                if can_move && cell != cells[i] {
                    *proposal = Some(PaletteProposal::Move(i, cell));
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
pub(crate) mod selection_tests {
    use super::*;

    pub(crate) fn draw_until(
        ctx: &egui::Context,
        app: &mut PixelCraft,
        ready: impl Fn(&PaletteEditor) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(700., 650.))),
                    ..Default::default()
                },
                |ui| app.palette_editor_dialog(ui.ctx()),
            );
            out.textures_delta.clear();
            if ready(app.palette_editor.as_ref().unwrap()) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preview never settled"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn preview_ready(editor: &PaletteEditor) -> bool {
        editor.texture.is_some() && editor.current_preview().is_some()
    }

    #[test]
    fn palette_apply_rejects_a_successful_preview_for_earlier_controls() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        let mut source = Document::new(1, 1);
        source.import_palette(vec![[100, 20, 30, 255]]).unwrap();
        app.open_document(source, None);
        app.open_palette_editor();
        draw_until(&ctx, &mut app, preview_ready);

        app.palette_editor.as_mut().unwrap().rgb = [10, 0, 0];
        assert!(
            app.apply_palette_editor().is_err(),
            "the old result is stale"
        );
        assert_eq!(app.session.doc.palette[0], [100, 20, 30, 255]);
        assert!(app.undo.is_empty());
        assert!(app.palette_editor.is_some());

        app.palette_editor.as_mut().unwrap().controls_changed();
        draw_until(&ctx, &mut app, preview_ready);
        app.apply_palette_editor().unwrap();
        assert_eq!(app.session.doc.palette[0], [110, 20, 30, 255]);
        assert_eq!(app.undo.len(), 1);
    }

    #[test]
    fn palette_worker_discards_results_for_earlier_controls() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        let mut source = Document::new(1, 1);
        source.import_palette(vec![[100, 20, 30, 255]]).unwrap();
        app.open_document(source, None);
        app.open_palette_editor();

        app.palette_editor.as_mut().unwrap().rgb = [5, 0, 0];
        draw_until(&ctx, &mut app, |editor| editor.worker.is_some());
        app.palette_editor.as_mut().unwrap().rgb = [22, 0, 0];
        draw_until(&ctx, &mut app, preview_ready);
        app.apply_palette_editor().unwrap();

        assert_eq!(app.session.doc.palette[0], [122, 20, 30, 255]);
    }

    #[test]
    fn rejected_palette_recolor_swap_keeps_last_evaluated_artwork() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        let red = [200, 10, 25, 255];
        let blue = [10, 25, 200, 255];
        let mut source = Document::new(1, 1);
        source.import_palette(vec![red, red, blue]).unwrap();
        source.set_pixel(0, 0, 0, red);
        app.open_document(source.clone(), None);
        app.open_palette_editor();
        app.palette_editor.as_mut().unwrap().rgb = [10, 0, 0];
        draw_until(&ctx, &mut app, preview_ready);
        app.palette_editor
            .as_mut()
            .unwrap()
            .propose(PaletteProposal::Move(1, [5, -2]))
            .unwrap();
        draw_until(&ctx, &mut app, preview_ready);
        let texture = app.palette_edit_texture().unwrap().id();

        let e = app.palette_editor.as_mut().unwrap();
        e.propose(PaletteProposal::Swap(0, 2, false)).unwrap();
        draw_until(&ctx, &mut app, |editor| editor.notice.is_some());
        assert_eq!(
            app.palette_edit_texture().map(egui::TextureHandle::id),
            Some(texture)
        );
        assert_eq!(app.session.doc, source);
        assert!(app.undo.is_empty());

        app.apply_palette_editor().unwrap();
        assert_eq!(app.session.doc.palette, [[210, 10, 25, 255], red, blue]);
        assert_eq!(app.session.doc.palette_cell(1), [5, -2]);
        assert_eq!(app.undo.len(), 1);
    }

    #[test]
    fn palette_swap_apply_requires_its_preview_and_matches_batch() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        let red = [200, 10, 25, 255];
        let blue = [10, 25, 200, 255];
        let mut source = Document::new(2, 1);
        source.import_palette(vec![red, blue, [0; 4]]).unwrap();
        source.set_pixel(0, 0, 0, red);
        source.set_pixel(0, 0, 1, blue);
        source = source
            .indexed_conversion(Some(vec![red, blue, [0; 4]]), 2, None)
            .unwrap();
        source.add_frame(0, true);
        source.frame_palettes = vec![vec![red, blue, [0; 4]]];
        let expected = pixelcraft_automation::apply_command_batch(
            &source,
            &serde_json::json!({
                "commands": [{"op": "palette-swap", "first": 0, "second": 1}]
            }),
        )
        .unwrap();
        app.open_document(source.clone(), None);
        app.palette_index = 0;
        app.fg = red;
        app.secondary_palette_index = Some(1);
        app.bg = blue;
        app.open_palette_editor();
        draw_until(&ctx, &mut app, preview_ready);
        let e = app.palette_editor.as_mut().unwrap();
        e.propose(PaletteProposal::Swap(0, 1, true)).unwrap();
        assert!(
            app.apply_palette_editor().is_err(),
            "swap preview is pending"
        );
        draw_until(&ctx, &mut app, preview_ready);

        app.apply_palette_editor().unwrap();
        assert_eq!(app.session.doc, expected);
        assert_eq!(
            (app.palette_index, app.secondary_palette_index),
            (1, Some(0))
        );
        assert_eq!((app.fg, app.bg), (red, blue));
        assert_eq!(app.undo.len(), 1);
        app.undo();
        assert_eq!(app.session.doc, source);
    }

    #[test]
    fn adjacent_layout_moves_fit_the_draft_budget_without_crossing_a_swap() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        let mut source = Document::new(1, 1);
        source
            .import_palette(vec![[100, 20, 30, 255], [50, 60, 70, 255]])
            .unwrap();
        app.open_document(source, None);
        app.open_palette_editor();
        // Leave room for one layout on either side of the swap and the live adjustment.
        let prefix = vec![json!({"op": "palette-swap", "first": 0, "second": 0}); 1020];
        app.palette_editor.as_mut().unwrap().accepted = PaletteDraft::new(&prefix).unwrap();
        draw_until(&ctx, &mut app, preview_ready);
        for proposal in [
            PaletteProposal::Move(0, [-1, -1]),
            PaletteProposal::Move(0, [-2, -2]),
            PaletteProposal::Swap(0, 1, true),
            PaletteProposal::Move(1, [-3, -3]),
            PaletteProposal::Move(1, [-4, -4]),
        ] {
            app.palette_editor
                .as_mut()
                .unwrap()
                .propose(proposal)
                .unwrap();
            draw_until(&ctx, &mut app, preview_ready);
        }
        let e = app.palette_editor.as_ref().unwrap();
        assert_eq!(e.view().palette_cell(1), [-4, -4]);
        assert_eq!(
            &e.accepted.commands()[prefix.len()..],
            [
                json!({"op": "palette-layout", "cells": [[-2, -2], [1, 0]]}),
                json!({"op": "palette-swap", "first": 0, "second": 1, "preserve_artwork": true}),
                json!({"op": "palette-layout", "cells": [[1, 0], [-4, -4]]}),
            ]
        );
        app.apply_palette_editor().unwrap();
        assert_eq!(app.session.doc.palette_cell(0), [1, 0]);
        assert_eq!(app.session.doc.palette_cell(1), [-4, -4]);
    }

    #[test]
    fn evaluated_palette_preview_is_visible_inside_the_dialog() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        app.open_palette_editor();
        draw_until(&ctx, &mut app, preview_ready);
        let id = app.palette_edit_texture().unwrap().id();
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
            "evaluated artwork must be visible in the palette dialog itself"
        );
    }

    #[test]
    fn palette_layout_only_apply_keeps_free_picked_foreground() {
        let ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&ctx, None);
        app.fg = [13, 17, 19, 255];
        app.open_palette_editor();
        draw_until(&ctx, &mut app, preview_ready);
        app.palette_editor
            .as_mut()
            .unwrap()
            .propose(PaletteProposal::Move(0, [-1, -1]))
            .unwrap();
        draw_until(&ctx, &mut app, preview_ready);
        app.apply_palette_editor().unwrap();
        assert_eq!(app.fg, [13, 17, 19, 255]);
        assert_eq!(app.session.doc.palette_cell(0), [-1, -1]);
    }
}
#[cfg(test)]
mod board_interaction_tests {
    use super::selection_tests::{draw_until, preview_ready};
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
                let mut proposal = None;
                if palette_board(ui, e, 0, &mut proposal) {
                    e.controls_changed();
                } else if let Some(proposal) = proposal {
                    e.propose(proposal).unwrap();
                }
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
        // Modal frames and the standalone board must not share egui's hit-testing layers.
        let dialog_ctx = egui::Context::default();
        let mut app = PixelCraft::with_context(&dialog_ctx, None);
        app.open_palette_editor();
        draw_until(&dialog_ctx, &mut app, preview_ready);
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
        app.palette_editor = Some(e);
        draw_until(&dialog_ctx, &mut app, preview_ready);
        let mut e = app.palette_editor.take().unwrap();
        render(
            &ctx,
            &mut e,
            vec![egui::Event::PointerMoved(b), button(b, true)],
        );
        render(&ctx, &mut e, vec![egui::Event::PointerMoved(target)]);
        render(&ctx, &mut e, vec![button(target, false)]);
        assert!(e.pending.is_some(), "drag must propose a layout change");
        app.palette_editor = Some(e);
        draw_until(&dialog_ctx, &mut app, preview_ready);
        app.apply_palette_editor().unwrap();
        assert_eq!(
            app.session.doc.palette_cell(1),
            [8, 0],
            "first drag after selecting another swatch must move B"
        );
    }
}
