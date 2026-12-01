use pixelcraft::model::*;

#[test]
fn palette_rgb_adjustment_clamps_and_preserves_alpha() {
    let mut d = Document::new(2, 1);
    d.import_palette(vec![CLEAR, [250, 10, 20, 127]]).unwrap();
    d.adjust_palette_entries(
        &[1],
        PaletteAdjustment::Rgb {
            delta: [20, -20, 0],
        },
        false,
    )
    .unwrap();
    assert_eq!(d.palette, [CLEAR, [255, 0, 20, 127]]);
    let before = d.clone();
    assert!(
        d.adjust_palette_entries(
            &[1, 256],
            PaletteAdjustment::Rgb { delta: [1, 0, 0] },
            false
        )
        .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_hsl_wraps_and_keeps_alpha() {
    let mut d = Document::new(1, 1);
    d.import_palette(vec![[255, 0, 0, 128]]).unwrap();
    d.adjust_palette_entries(
        &[0],
        PaletteAdjustment::Hsl {
            hue_degrees: 480.,
            saturation: 0.,
            lightness: 0.,
        },
        false,
    )
    .unwrap();
    assert_eq!(d.palette[0], [0, 255, 0, 128]);
    let before = d.clone();
    assert!(
        d.adjust_palette_entries(
            &[0],
            PaletteAdjustment::Hsl {
                hue_degrees: f32::NAN,
                saturation: 0.,
                lightness: 0.
            },
            false
        )
        .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_batch_keeps_duplicate_indices_and_frame_colors() {
    let mut d = Document::new(2, 1);
    d.set_color_mode(ColorMode::Indexed);
    d.import_palette(vec![CLEAR, [100, 0, 0, 255], [100, 0, 0, 255]])
        .unwrap();
    for (i, slot) in [1, 2].into_iter().enumerate() {
        d.drawing_index = Some(slot);
        d.set_pixel(0, 0, i, d.palette[slot]);
    }
    d.add_frame(0, true);
    d.frame_palettes = vec![
        d.palette.clone(),
        vec![CLEAR, [50, 0, 0, 255], [100, 0, 0, 255]],
    ];
    d.layers[0].cels[1].set(0, [50, 0, 0, 255]);
    d.adjust_palette_entries(&[1], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(
        d.layers[0].cels[0].to_vec().as_slice(),
        &[[110, 0, 0, 255], [100, 0, 0, 255]]
    );
    assert_eq!(d.layers[0].cels[1][0], [60, 0, 0, 255]);
    assert_eq!(d.frame_palettes[1][1], [60, 0, 0, 255]);
    assert_eq!(
        d.layers[0].cel_meta[0].indices.as_ref().unwrap().as_slice(),
        [1, 2]
    );
}

#[test]
fn palette_swaps_are_simultaneous_and_preserving_swap_keeps_artwork() {
    let mut d = Document::new(2, 1);
    d.import_palette(vec![[255, 0, 0, 255], [0, 0, 255, 255]])
        .unwrap();
    d.set_pixel(0, 0, 0, d.palette[0]);
    d.set_pixel(0, 0, 1, d.palette[1]);
    d.swap_palette_entries(0, 1, false).unwrap();
    assert_eq!(
        d.layers[0].cels[0].to_vec().as_slice(),
        &[[0, 0, 255, 255], [255, 0, 0, 255]]
    );
    let pixels = d.layers[0].cels[0].clone();
    d.swap_palette_entries(0, 1, true).unwrap();
    assert_eq!(d.layers[0].cels[0], pixels);
    d.set_color_mode(ColorMode::Indexed);
    let before = d.clone();
    assert!(
        d.swap_palette_entries(
            d.transparent_index,
            (d.transparent_index + 1) % d.palette.len(),
            false
        )
        .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_rgba_adjustment_requires_explicit_recolor() {
    let mut d = Document::new(1, 1);
    d.import_palette(vec![[100, 20, 30, 255]]).unwrap();
    d.set_pixel(0, 0, 0, d.palette[0]);
    d.adjust_palette_entries(&[0], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(d.layers[0].cels[0][0], [100, 20, 30, 255]);
    d.import_palette(vec![[100, 20, 30, 255]]).unwrap();
    d.adjust_palette_entries(&[0], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, true)
        .unwrap();
    assert_eq!(d.layers[0].cels[0][0], [110, 20, 30, 255]);
}

#[test]
fn palette_batch_retains_linked_storage_and_clear_pixels() {
    let mut d = Document::new(1000, 1000);
    d.set_color_mode(ColorMode::Indexed);
    d.import_palette(vec![CLEAR, [100, 0, 0, 255]]).unwrap();
    d.set_pixel(0, 0, 2, d.palette[1]);
    d.layers[0].link_duplicates = true;
    d.add_frame(0, true);
    d.adjust_palette_entries(&[0, 1], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(d.layers[0].cels[0][0][3], 0);
    assert_eq!(d.layers[0].cels[1][2], [110, 0, 0, 255]);
    assert!(d.layers[0].cels[0].shares_storage(&d.layers[0].cels[1]));
}

#[test]
fn palette_rgba_conflicting_duplicate_mapping_is_atomic() {
    let mut d = Document::new(1, 1);
    d.import_palette(vec![[100, 0, 0, 255], [100, 0, 0, 255]])
        .unwrap();
    let before = d.clone();
    assert!(
        d.adjust_palette_entries(&[0], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, true)
            .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_batch_preserves_shared_tiles_and_authored_outside_slots() {
    use std::sync::Arc;
    let color = [100, 0, 0, 255];
    let mut d = Document::new(1, 1);
    d.import_palette(vec![CLEAR, color, color]).unwrap();
    d.set_color_mode(ColorMode::Indexed);
    let mut tile: TileRaster = vec![color, color].into();
    tile.indices = Some(Arc::new(vec![1, 2]));
    d.tilesets.push(Tileset {
        editor_id: Default::default(),
        name: "Tiles".into(),
        width: 2,
        height: 1,
        tiles: vec![tile.clone(), tile],
    });
    d.layers[0].cel_meta[0].outside.push(OutsidePixel {
        x: -1,
        y: 0,
        color,
        palette_slot: Some(2),
    });
    d.adjust_palette_entries(&[2], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(d.tilesets[0].tiles[0][0], color);
    assert_eq!(d.tilesets[0].tiles[0][1], [110, 0, 0, 255]);
    assert!(
        d.tilesets[0].tiles[0]
            .pixels
            .shares_storage(&d.tilesets[0].tiles[1].pixels)
    );
    assert_eq!(d.layers[0].cel_meta[0].outside[0].color, [110, 0, 0, 255]);
}

#[test]
fn palette_rgba_clear_replacement_is_consistent_for_sparse_and_dense() {
    let mut d = Document::new(2, 1);
    d.import_palette(vec![CLEAR, [255, 0, 0, 255]]).unwrap();
    d.swap_palette_entries(0, 1, false).unwrap();
    assert_eq!(d.layers[0].cels[0].to_vec(), vec![[255, 0, 0, 255]; 2]);
}

#[test]
fn palette_batch_uses_authored_frame_indices_even_when_cached_rgba_is_from_base() {
    use std::sync::Arc;
    let red = [200, 0, 0, 255];
    let blue = [0, 0, 200, 255];
    let mut d = Document::new(1, 1);
    d.import_palette(vec![CLEAR, red, blue]).unwrap();
    d.set_color_mode(ColorMode::Indexed);
    d.set_pixel(0, 0, 0, red);
    d.add_frame(0, true);
    d.frame_palettes = vec![d.palette.clone(), vec![CLEAR, blue, red]];
    d.layers[0].cel_meta[1].indices = Some(Arc::new(vec![1]));
    d.adjust_palette_entries(&[1], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(d.layers[0].cels[1][0], [10, 0, 200, 255]);
    assert_eq!(d.layers[0].cel_meta[1].indices.as_ref().unwrap()[0], 1);
}

#[test]
fn palette_adjustment_cancellation_is_atomic() {
    let mut d = Document::new(100, 100);
    let before = d.clone();
    assert!(
        d.adjust_palette_entries_until(
            &[1],
            PaletteAdjustment::Rgb { delta: [10, 0, 0] },
            true,
            || true
        )
        .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_swap_can_cancel_without_changing_artwork() {
    let mut d = Document::new(2, 1);
    let before = d.clone();
    assert!(d.swap_palette_entries_until(0, 1, true, || true).is_err());
    assert_eq!(d, before);
}

#[test]
fn palette_neutral_adjustment_does_not_rewrite_cached_frame_pixels() {
    let red = [200, 0, 0, 255];
    let blue = [0, 0, 200, 255];
    let mut d = Document::new(1, 1);
    d.import_palette(vec![CLEAR, red, blue]).unwrap();
    d.set_color_mode(ColorMode::Indexed);
    d.set_pixel(0, 0, 0, red);
    d.add_frame(0, true);
    d.frame_palettes = vec![d.palette.clone(), vec![CLEAR, blue, red]];
    let before = d.clone();
    d.adjust_palette_entries(&[1], PaletteAdjustment::Rgb { delta: [0; 3] }, false)
        .unwrap();
    assert_eq!(d, before);
}
#[test]
fn palette_clear_expansion_is_preflighted_before_raster_allocation() {
    use std::cell::Cell;
    let mut d = Document::new(8000, 8000);
    d.import_palette(vec![CLEAR, [255, 0, 0, 255]]).unwrap();
    d.add_frame(0, false);
    d.add_frame(1, false);
    d.frame_palettes = vec![
        vec![CLEAR, [255, 0, 0, 255]],
        vec![CLEAR, [0, 255, 0, 255]],
        vec![CLEAR, [0, 0, 255, 255]],
    ];
    let before = d.clone();
    let count = Cell::new(0);
    let error = d
        .swap_palette_entries_until(0, 1, false, || {
            count.set(count.get() + 1);
            count.get() > 20
        })
        .unwrap_err();
    assert!(error.contains("allocation budget"), "{error}");
    assert_eq!(d, before);
}
#[test]
fn palette_raw_tiles_reject_conflicting_base_color_mappings() {
    let red = [200, 0, 0, 255];
    let mut d = Document::new(1, 1);
    d.import_palette(vec![red, red]).unwrap();
    d.frame_palettes = vec![vec![[0, 200, 0, 255], [0, 0, 200, 255]]];
    d.tilesets.push(Tileset {
        editor_id: Default::default(),
        name: "Legacy".into(),
        width: 1,
        height: 1,
        tiles: vec![vec![red].into()],
    });
    let before = d.clone();
    assert!(
        d.adjust_palette_entries(&[1], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, true)
            .is_err()
    );
    assert_eq!(d, before);
}

#[test]
fn palette_batch_does_not_rewrite_unselected_stale_frame_cache() {
    use std::sync::Arc;
    let red = [200, 0, 0, 255];
    let blue = [0, 0, 200, 255];
    let mut d = Document::new(2, 1);
    d.import_palette(vec![CLEAR, red, blue]).unwrap();
    d.set_color_mode(ColorMode::Indexed);
    d.set_pixel(0, 0, 0, red);
    d.set_pixel(0, 0, 1, blue);
    d.add_frame(0, true);
    d.frame_palettes = vec![d.palette.clone(), vec![CLEAR, blue, red]];
    d.layers[0].cel_meta[1].indices = Some(Arc::new(vec![1, 2]));
    d.layers[0].cel_meta[1].outside.push(OutsidePixel {
        x: -1,
        y: 0,
        color: blue,
        palette_slot: Some(2),
    });
    d.adjust_palette_entries(&[1], PaletteAdjustment::Rgb { delta: [10, 0, 0] }, false)
        .unwrap();
    assert_eq!(d.layers[0].cels[1][0], [10, 0, 200, 255]);
    assert_eq!(d.layers[0].cels[1][1], blue);
    assert_eq!(d.layers[0].cel_meta[1].outside[0].color, blue);
}

#[test]
fn palette_duplicate_clear_background_expansion_is_preflighted() {
    use std::cell::Cell;
    let mut d = Document::new(8000, 8000);
    d.import_palette(vec![CLEAR, CLEAR, [255, 0, 0, 255]])
        .unwrap();
    d.color_mode = ColorMode::Indexed;
    d.add_frame(0, false);
    d.add_frame(1, false);
    d.layers[0].background = true;
    d.frame_palettes = vec![
        vec![CLEAR, CLEAR, [255, 0, 0, 255]],
        vec![CLEAR, CLEAR, [0, 255, 0, 255]],
        vec![CLEAR, CLEAR, [0, 0, 255, 255]],
    ];
    let before = d.clone();
    let count = Cell::new(0);
    let error = d
        .adjust_palette_entries_until(
            &[0],
            PaletteAdjustment::Rgb { delta: [10, 0, 0] },
            false,
            || {
                count.set(count.get() + 1);
                count.get() > 20
            },
        )
        .unwrap_err();
    assert!(error.contains("allocation budget"), "{error}");
    assert_eq!(d, before);
}
