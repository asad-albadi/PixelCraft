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
