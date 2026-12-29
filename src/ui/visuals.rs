//! Bounded decorative artwork for FTX. These helpers never fetch files or attach
//! input handlers. Product identity and player-chosen pack artwork remain separate.
use egui::{Color32, Mesh, Pos2, Rect, Shape, Ui, pos2, vec2};

// Original reference shared by the owner. Only its three block faces are mapped
// into the thumbnail: no screenshot background, footer or dimensions badge.
const GRASS_REFERENCE: &[u8] = include_bytes!("../../assets/grass-block-reference.png");
const CORNERS: [(f32, f32); 7] = [
    (0., -1.),
    (1., -0.5),
    (0., 0.),
    (-1., -0.5),
    (-1., 0.5),
    (0., 1.),
    (1., 0.5),
];
const FACES: [[usize; 4]; 3] = [[0, 1, 2, 3], [3, 2, 5, 4], [2, 1, 6, 5]];
const SOURCE: [(f32, f32); 7] = [
    (354., 9.),
    (710., 128.),
    (353., 299.),
    (2., 126.),
    (2., 628.),
    (353., 782.),
    (710., 630.),
];

fn block_corners(rect: Rect, occupancy: f32) -> Option<[Pos2; 7]> {
    let side = rect.width().min(rect.height());
    if !rect.is_finite() || side <= 2.0 {
        return None;
    }
    let r = side * occupancy * 0.5;
    Some(CORNERS.map(|(x, y)| rect.center() + vec2(x * r, y * r)))
}

pub(super) fn grass_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory(GRASS_REFERENCE).ok()?;
    let rgba = img
        .resize(256, 256, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(ctx.load_texture(
        "vanilla-grass",
        egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        ),
        egui::TextureOptions::LINEAR,
    ))
}

pub(super) fn paint_grass_icon(ui: &Ui, rect: Rect, texture: egui::TextureId) {
    let Some(points) = block_corners(rect, 0.96) else {
        return;
    };
    let mut mesh = Mesh::with_texture(texture);
    for (i, (x, y)) in SOURCE.into_iter().enumerate() {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: points[i],
            uv: pos2(x / 716., y / 786.),
            color: Color32::WHITE,
        });
    }
    for [a, b, c, d] in FACES {
        mesh.add_triangle(a as u32, b as u32, c as u32);
        mesh.add_triangle(a as u32, c as u32, d as u32);
    }
    ui.painter_at(rect).add(Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_outline_is_centered_and_inside_compact_cards() {
        for size in [
            vec2(57., 40.),
            vec2(170., 135.),
            vec2(230., 320.),
            vec2(860., 560.),
        ] {
            let rect = Rect::from_min_size(pos2(23., 19.), size);
            let points = block_corners(rect, 0.75).unwrap();
            assert_eq!(points[2], rect.center());
            assert!(points.into_iter().all(|p| rect.contains(p)));
        }
        assert!(block_corners(Rect::NOTHING, 0.75).is_none());
    }
    #[test]
    fn vanilla_art_uses_the_supplied_grass_and_dirt_without_screenshot_chrome() {
        let source = image::load_from_memory(GRASS_REFERENCE).unwrap().to_rgb8();
        assert_eq!(source.dimensions(), (716, 786));
        for [a, b, c, d] in FACES {
            let sum = [a, b, c, d]
                .into_iter()
                .map(|i| SOURCE[i])
                .fold((0., 0.), |(x, y), (u, v)| (x + u, y + v));
            let rgb = source.get_pixel((sum.0 / 4.) as u32, (sum.1 / 4.) as u32).0;
            if a == 0 {
                assert!(rgb[1] > rgb[0] && rgb[1] > rgb[2]);
            } else {
                assert!(rgb[0] > rgb[2] && rgb[1] > rgb[2]);
            }
        }
    }
}
