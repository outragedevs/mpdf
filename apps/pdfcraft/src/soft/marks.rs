//! A frame's meshes as marks on the damage tiles.
//!
//! Every triangle adds its hash to the tiles it may touch (see [`Damage`]). These lived in
//! upstream's Windows painter; here they hold no platform code, so their tests run everywhere.

use egui::TextureId;
use egui::epaint::Vertex;

use super::damage::{Damage, mix};
use super::raster::{Piece, PixelRect, pieces};

/// What every triangle of a mesh shares: its texture, the texture's contents (`version`, which
/// changes whenever its pixels do) and the clip.
pub(crate) fn mesh_seed(texture: TextureId, version: u64, clip: PixelRect) -> u64 {
    let id = match texture {
        TextureId::Managed(id) => mix(1, id),
        TextureId::User(id) => mix(2, id),
    };
    [version, clip.x0 as u64, clip.y0 as u64, clip.x1 as u64, clip.y1 as u64].into_iter().fold(id, mix)
}

fn vertex_hash(hash: u64, vertex: &Vertex) -> u64 {
    let position = u64::from(vertex.pos.x.to_bits()) << 32 | u64::from(vertex.pos.y.to_bits());
    let uv = u64::from(vertex.uv.x.to_bits()) << 32 | u64::from(vertex.uv.y.to_bits());
    mix(mix(mix(hash, position), uv), u64::from(u32::from_le_bytes(vertex.color.to_array())))
}

/// Adds every triangle of `mesh` to the tiles it may touch. Returns the pixels the mesh may touch.
///
/// A triangle's mark says whether it is drawn as half of a rectangle or by itself (`pieces`, as
/// `draw_mesh` draws), as the two can differ by a pixel's blend. Indices themselves are left out:
/// they shift whenever anything earlier in the mesh changes, and everything after it would be
/// redrawn.
pub(crate) fn mark(damage: &mut Damage, mesh: &egui::Mesh, clip: PixelRect, scale: f32, seed: u64) -> PixelRect {
    let mut bounds = PixelRect::default();
    if clip.is_empty() {
        return bounds;
    }
    let vertex = |index: &u32| mesh.vertices.get(usize::try_from(*index).ok()?);
    let triangles = pieces(mesh).flat_map(|piece| {
        let (path, indices) = match piece {
            Piece::Quad(_, six) => (1, six),
            Piece::Triangle(three) => (2, three),
        };
        indices.as_chunks::<3>().0.iter().map(move |triangle| (path, triangle))
    });
    for (path, [a, b, c]) in triangles {
        let [Some(a), Some(b), Some(c)] = [vertex(a), vertex(b), vertex(c)] else { continue };
        let (x0, x1) = (a.pos.x.min(b.pos.x).min(c.pos.x) * scale, a.pos.x.max(b.pos.x).max(c.pos.x) * scale);
        let (y0, y1) = (a.pos.y.min(b.pos.y).min(c.pos.y) * scale, a.pos.y.max(b.pos.y).max(c.pos.y) * scale);
        // A pixel wider than the triangle on every side: rounding must never leave a tile out.
        let area = PixelRect::new(pixel(x0.floor()) - 1, pixel(y0.floor()) - 1, pixel(x1.ceil()) + 1, pixel(y1.ceil()) + 1).intersect(clip);
        if area.is_empty() {
            continue;
        }
        damage.add(area, vertex_hash(vertex_hash(vertex_hash(mix(seed, path), a), b), c));
        bounds = bounds.union(area);
    }
    bounds
}

/// A pixel coordinate from a float that may be anything.
fn pixel(v: f32) -> i32 {
    v.clamp(-1_048_576.0, 1_048_576.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a frame of `mesh` redraws after the frame before it in `damage`.
    fn redrawn(damage: &mut Damage, mesh: &egui::Mesh) -> Vec<PixelRect> {
        let clip = PixelRect::new(0, 0, 128, 128);
        damage.begin(128, 128, 7);
        mark(damage, mesh, clip, 1.0, 11);
        damage.finish()
    }

    /// A rectangle as egui draws one: four corners, two triangles sharing a diagonal.
    fn rectangle(mesh: &mut egui::Mesh, min: egui::Pos2, max: egui::Pos2) {
        mesh.add_colored_rect(egui::Rect::from_min_max(min, max), egui::Color32::RED);
    }

    #[test]
    fn the_same_triangles_drawn_another_way_are_redrawn_and_shifted_indices_are_not() {
        let (min, max) = (egui::pos2(10.0, 10.0), egui::pos2(20.5, 20.5));
        let mut quad = egui::Mesh::default();
        rectangle(&mut quad, min, max);
        // The same two triangles, each with corners of its own: drawn as triangles, not a rectangle.
        let mut apart = egui::Mesh::default();
        for triangle in quad.indices.as_chunks::<3>().0 {
            let first = apart.vertices.len() as u32;
            apart.vertices.extend(triangle.iter().map(|i| quad.vertices[*i as usize]));
            apart.indices.extend([first, first + 1, first + 2]);
        }
        let mut damage = Damage::default();
        redrawn(&mut damage, &quad);
        assert!(redrawn(&mut damage, &quad).is_empty(), "the same frame again redraws nothing");
        assert!(!redrawn(&mut damage, &apart).is_empty(), "the same triangles drawn another way may blend a pixel differently");

        // Something earlier in the mesh shifts every index after it; what is drawn after it is the same.
        let mut one = egui::Mesh::default();
        rectangle(&mut one, egui::pos2(0.0, 0.0), egui::pos2(4.0, 4.0));
        rectangle(&mut one, egui::pos2(80.0, 80.0), egui::pos2(100.0, 100.0));
        let mut two = egui::Mesh::default();
        rectangle(&mut two, egui::pos2(0.0, 0.0), egui::pos2(2.0, 4.0));
        rectangle(&mut two, egui::pos2(2.0, 0.0), egui::pos2(4.0, 4.0));
        rectangle(&mut two, egui::pos2(80.0, 80.0), egui::pos2(100.0, 100.0));
        redrawn(&mut damage, &one);
        let rects = redrawn(&mut damage, &two);
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|rect| rect.intersect(PixelRect::new(64, 64, 128, 128)).is_empty()), "only the tile that changed: {rects:?}");
    }
}
