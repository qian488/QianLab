use qian_raster::{
    quantize_vga16, render_cube, render_qian_frame, render_triangles, Framebuffer, Rgba,
    CONSOLE_HEIGHT, CONSOLE_PALETTE, CONSOLE_WIDTH,
};

const EMPTY: Rgba = [0, 0, 0, 255];
const BLUE: Rgba = [50, 130, 255, 255];
const GOLD: Rgba = [255, 208, 50, 255];

fn sample(frame: &Framebuffer, x: usize, y: usize) -> Rgba {
    frame.pixels()[y * usize::from(frame.dimensions().0) + x]
}

#[test]
fn shared_diagonal_covers_the_rectangle_exactly_once() {
    let a = [2.0, 1.0, 0.6];
    let b = [6.0, 1.0, 0.6];
    let c = [6.0, 5.0, 0.6];
    let d = [2.0, 5.0, 0.6];
    let mut first = Framebuffer::new(8, 8, EMPTY);
    let mut second = Framebuffer::new(8, 8, EMPTY);
    first.draw_screen_triangle([a, b, c], BLUE);
    second.draw_screen_triangle([a, c, d], GOLD);

    for y in 0..8 {
        for x in 0..8 {
            let expected = usize::from((2..6).contains(&x) && (1..5).contains(&y));
            let writes = usize::from(sample(&first, x, y) == BLUE)
                + usize::from(sample(&second, x, y) == GOLD);
            assert_eq!(writes, expected, "sample ({x}, {y})");
        }
    }
    assert_eq!(sample(&first, 2, 1), BLUE, "top-left diagonal ownership");
    assert_eq!(sample(&second, 2, 1), EMPTY);
}

#[test]
fn reverse_winding_and_degenerate_inputs() {
    let [a, b, c] = [[1.0, 1.0, 0.5], [7.0, 2.0, 0.5], [2.0, 7.0, 0.5]];
    let mut first = Framebuffer::new(8, 8, EMPTY);
    let mut second = Framebuffer::new(8, 8, EMPTY);
    first.draw_screen_triangle([a, b, c], BLUE);
    second.draw_screen_triangle([a, c, b], BLUE);
    assert_eq!(first.pixels(), second.pixels());
    assert_eq!(sample(&first, 3, 3), BLUE);

    first.clear(EMPTY);
    first.draw_screen_triangle([a, a, b], GOLD);
    first.draw_screen_triangle([a, [3.0, 3.0, 0.5], [6.0, 6.0, 0.5]], GOLD);
    first.draw_screen_triangle([a, [f64::NAN, 1.0, 0.5], c], GOLD);
    assert_eq!(first.pixels(), &[EMPTY; 64]);
}

#[test]
fn depth_order_and_interpolation_are_visible_in_exact_pixels() {
    let slanted = [[1.0, 1.0, 0.1], [7.0, 1.0, 0.9], [1.0, 7.0, 0.1]];
    let level = slanted.map(|[x, y, _]| [x, y, 0.5]);
    let mut first = Framebuffer::new(8, 8, EMPTY);
    let mut second = Framebuffer::new(8, 8, EMPTY);
    first.draw_screen_triangle(slanted, BLUE);
    first.draw_screen_triangle(level, GOLD);
    second.draw_screen_triangle(level, GOLD);
    second.draw_screen_triangle(slanted, BLUE);
    assert_eq!(first.pixels(), second.pixels());
    assert_eq!(sample(&first, 2, 2), BLUE);
    assert_eq!(sample(&first, 5, 1), GOLD);
    assert_eq!(sample(&first, 7, 7), EMPTY);

    first.clear(EMPTY);
    first.draw_screen_triangle(level, GOLD);
    assert_eq!(sample(&first, 2, 2), GOLD, "clear resets the depth buffer");
}

#[test]
fn clipping_a_shared_edge_preserves_coverage() {
    let [a, b, c, d] = [
        [-2.0, 1.0, 0.4],
        [2.0, 1.0, 0.4],
        [2.0, 5.0, 0.4],
        [-2.0, 5.0, 0.4],
    ];
    let mut first = Framebuffer::new(8, 8, EMPTY);
    let mut second = Framebuffer::new(8, 8, EMPTY);
    first.draw_screen_triangle([a, b, c], BLUE);
    second.draw_screen_triangle([a, c, d], GOLD);
    for y in 0..8 {
        for x in 0..8 {
            let writes = usize::from(sample(&first, x, y) == BLUE)
                + usize::from(sample(&second, x, y) == GOLD);
            assert_eq!(writes, usize::from(x < 2 && (1..5).contains(&y)));
        }
    }
}

#[test]
fn clips_near_and_far_planes_before_perspective_division() {
    let mut frame = Framebuffer::new(8, 8, EMPTY);
    frame.draw_clip_triangle(
        [
            [-0.5, -0.5, 0.0, 1.0],
            [0.5, -0.5, 0.0, 1.0],
            [0.0, 0.5, -2.0, 1.0],
        ],
        BLUE,
    );
    for y in 0..8 {
        for x in 0..8 {
            let covered = (y == 4 && (3..5).contains(&x)) || (y == 5 && (2..6).contains(&x));
            assert_eq!(sample(&frame, x, y), if covered { BLUE } else { EMPTY });
        }
    }
    frame.clear(EMPTY);
    let outside = [
        [-0.5, -0.5, 2.0, 1.0],
        [0.5, -0.5, 2.0, 1.0],
        [0.0, 0.5, 2.0, 1.0],
    ];
    frame.draw_clip_triangle(outside, GOLD);
    frame.draw_clip_triangle(outside.map(|[x, y, _, _]| [x, y, 0.0, -1.0]), GOLD);
    assert_eq!(frame.pixels(), &[EMPTY; 64]);
}

#[test]
fn perspective_division_normalizes_each_vertex() {
    let projected = [
        [-0.5, -0.5, 0.0, 1.0],
        [0.5, -0.5, 0.0, 1.0],
        [0.0, 0.5, 0.0, 1.0],
    ];
    let mut first = Framebuffer::new(8, 8, EMPTY);
    let mut second = Framebuffer::new(8, 8, EMPTY);
    first.draw_clip_triangle(projected, BLUE);
    second.draw_clip_triangle(
        [
            projected[0],
            projected[1].map(|n| n * 2.0),
            projected[2].map(|n| n * 4.0),
        ],
        BLUE,
    );
    assert_eq!(first.pixels(), second.pixels());
    assert_eq!(sample(&first, 3, 4), BLUE);
}

#[test]
fn ppm_contains_rgb_rows_in_top_to_bottom_order() {
    let mut frame = Framebuffer::new(2, 2, [4, 5, 6, 0]);
    frame.draw_screen_triangle(
        [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
        [1, 2, 3, 17],
    );
    let mut bytes = Vec::new();
    frame.write_ppm(&mut bytes).unwrap();
    assert_eq!(&bytes[..11], b"P6\n2 2\n255\n");
    assert_eq!(&bytes[11..], &[1, 2, 3, 4, 5, 6, 4, 5, 6, 4, 5, 6]);
    assert_eq!(sample(&frame, 0, 0), [1, 2, 3, 17]);
}

#[test]
fn builds_frames_from_the_actual_webgl_example_script() {
    let source = include_str!("../../../web/playground/pixel-orbit.qian");
    let start = render_qian_frame(source, 1).unwrap();
    let end = render_qian_frame(source, 16).unwrap();
    assert_eq!(start.dimensions(), (64, 64));
    assert_eq!(sample(&start, 32, 32), [0, 255, 255, 255]);
    assert_eq!(sample(&start, 15, 16), [255, 255, 0, 255]);
    assert_eq!(sample(&start, 48, 48), [255, 0, 255, 255]);
    assert_ne!(start.pixels(), end.pixels());
    assert!(render_qian_frame(source, 17)
        .err()
        .unwrap()
        .contains("presented 16"));
    assert!(render_qian_frame("cube(0, 0); present();", 1)
        .err()
        .unwrap()
        .contains("invalid arguments for render.cube"));
}

#[test]
fn demonstration_images_have_expected_interior_colors() {
    let triangles = render_triangles();
    assert_eq!(sample(&triangles, 0, 0), [12, 18, 32, 255]);
    assert_eq!(sample(&triangles, 20, 9), [50, 190, 165, 255]);
    assert_eq!(sample(&triangles, 9, 20), [37, 128, 138, 255]);
    assert_eq!(sample(&triangles, 36, 31), [242, 159, 70, 255]);
    let mut ppm = Vec::new();
    triangles.write_ppm(&mut ppm).unwrap();
    let hash = ppm.into_iter().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    assert_eq!(hash, 0x3753_4cca, "64×64 reference PPM");
    let cube = render_cube();
    assert_eq!(sample(&cube, 0, 0), [6, 9, 18, 255]);
    assert!(
        cube.pixels()
            .iter()
            .filter(|&&pixel| pixel != [6, 9, 18, 255])
            .count()
            > 500
    );
}

#[test]
fn vga16_palette_quantization_and_console_bridge() {
    for (index, [r, g, b]) in CONSOLE_PALETTE.iter().copied().enumerate() {
        assert_eq!(quantize_vga16([r, g, b, 255]), index as u8);
    }
    assert_eq!(quantize_vga16([12, 18, 32, 255]), 0);
    assert_eq!(quantize_vga16([180, 90, 10, 255]), 6);
    assert_eq!(quantize_vga16([242, 159, 70, 255]), 12);
    assert_eq!(quantize_vga16([0, 255, 255, 255]), 11);
    assert_eq!(quantize_vga16([255, 255, 255, 255]), 15);

    let triangles = render_triangles();
    let quantized = triangles.quantized_vga16_framebuffer();
    assert_eq!(quantized.dimensions(), triangles.dimensions());
    for pixel in quantized.pixels() {
        assert!(CONSOLE_PALETTE.contains(&[pixel[0], pixel[1], pixel[2]]));
    }

    let cube = render_cube();
    let console = cube.to_console_pixels();
    assert_eq!(
        console.len(),
        usize::from(CONSOLE_WIDTH) * usize::from(CONSOLE_HEIGHT)
    );
    assert!(console.iter().all(|&color| color < 16));
    assert!(console.iter().filter(|&&color| color != 0).count() > 50);
    assert_eq!(cube.console_frame_hash(), cube.console_frame_hash());
    assert_ne!(cube.console_frame_hash(), triangles.console_frame_hash());
}
