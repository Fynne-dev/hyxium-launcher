use egui::{ColorImage, IconData};

/// Generates the original Hyxium dark crystal icon as RGBA bytes (`size x size`).
pub fn render_crystal_rgba(size: u32, accent: [u8; 3]) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;

    let bg_top = [20.0f32, 19.0, 29.0];
    let bg_bot = [11.0f32, 10.0, 18.0];
    let border = [52.0f32, 42.0, 92.0];

    let ac = [accent[0] as f32, accent[1] as f32, accent[2] as f32];
    let shade = |mul: f32, lift: f32| -> [u8; 3] {
        [
            (ac[0] * mul + lift).clamp(0.0, 255.0) as u8,
            (ac[1] * mul + lift).clamp(0.0, 255.0) as u8,
            (ac[2] * mul + lift).clamp(0.0, 255.0) as u8,
        ]
    };

    // Facet vertices in normalized [0, 1] space (matching assets/icon.svg).
    let top = (0.50, 0.11);
    let upper_left = (0.24, 0.34);
    let upper_right = (0.76, 0.34);
    let inner_top = (0.50, 0.33);
    let inner_left = (0.405, 0.455);
    let inner_right = (0.595, 0.455);
    let inner_bot = (0.50, 0.69);
    let lower_left = (0.31, 0.72);
    let lower_right = (0.69, 0.72);
    let bottom = (0.50, 0.89);

    type Facet = ([(f32, f32); 3], [u8; 3]);

    let facets: [Facet; 10] = [
        // Top-left facet (two triangles)
        ([top, upper_left, inner_left], shade(0.75, 10.0)),
        ([top, inner_left, inner_top], shade(0.85, 16.0)),
        // Top-right facet (brightest highlight)
        ([top, inner_top, inner_right], shade(1.05, 28.0)),
        ([top, inner_right, upper_right], shade(0.95, 20.0)),
        // Center diamond core
        ([inner_top, inner_left, inner_bot], shade(0.62, 6.0)),
        ([inner_top, inner_bot, inner_right], shade(0.72, 10.0)),
        // Side facets
        ([upper_left, lower_left, inner_left], shade(0.36, 4.0)),
        ([upper_right, inner_right, lower_right], shade(0.50, 6.0)),
        // Bottom facets
        ([lower_left, bottom, inner_bot], shade(0.24, 2.0)),
        ([lower_right, inner_bot, bottom], shade(0.34, 4.0)),
    ];

    let bottom_fill: [Facet; 2] = [
        ([lower_left, inner_bot, inner_left], shade(0.30, 3.0)),
        ([lower_right, inner_right, inner_bot], shade(0.42, 5.0)),
    ];

    for y in 0..size {
        let ny = (y as f32 + 0.5) / s;
        for x in 0..size {
            let nx = (x as f32 + 0.5) / s;
            let idx = ((y * size + x) * 4) as usize;

            // Rounded square dark obsidian badge background.
            let dist = rounded_box_sdf(nx - 0.5, ny - 0.5, 0.44, 0.44, 0.16);
            if dist > 0.012 {
                continue;
            }

            let alpha = ((0.012 - dist) / 0.024).clamp(0.0, 1.0);
            let t = (nx + ny) * 0.5;
            let mut rgb = if dist > -0.018 {
                [border[0] as u8, border[1] as u8, border[2] as u8]
            } else {
                [
                    (bg_top[0] * (1.0 - t) + bg_bot[0] * t) as u8,
                    (bg_top[1] * (1.0 - t) + bg_bot[1] * t) as u8,
                    (bg_top[2] * (1.0 - t) + bg_bot[2] * t) as u8,
                ]
            };

            // Paint crystal facets.
            let p = (nx, ny);
            for (tri, color) in facets.iter().chain(bottom_fill.iter()) {
                if point_in_triangle(p, tri[0], tri[1], tri[2]) {
                    rgb = *color;
                    break;
                }
            }

            pixels[idx] = rgb[0];
            pixels[idx + 1] = rgb[1];
            pixels[idx + 2] = rgb[2];
            pixels[idx + 3] = (alpha * 255.0) as u8;
        }
    }

    pixels
}

/// Builds the eframe viewport window icon.
pub fn window_icon() -> IconData {
    let size = 64u32;
    IconData {
        rgba: render_crystal_rgba(size, [138, 108, 255]),
        width: size,
        height: size,
    }
}

/// Builds an egui `ColorImage` of the original dark crystal tinted with `accent`.
pub fn crystal_color_image(size: u32, accent: [u8; 3]) -> ColorImage {
    let rgba = render_crystal_rgba(size, accent);
    ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &rgba)
}

fn rounded_box_sdf(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

fn point_in_triangle(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = (d1 < 0.0) || (d2 < 0.0) || (d3 < 0.0);
    let has_pos = (d1 > 0.0) || (d2 > 0.0) || (d3 > 0.0);
    !(has_neg && has_pos)
}

fn cross(p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) -> f32 {
    (p1.0 - p3.0) * (p2.1 - p3.1) - (p2.0 - p3.0) * (p1.1 - p3.1)
}
