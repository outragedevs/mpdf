//! A frame's meshes as marks on the damage tiles.
//!
//! Every triangle adds its hash to the tiles it may touch (see [`Damage`]). These lived in
//! upstream's Windows painter; here they hold no platform code, so their tests run everywhere.
//! Meshes of a scroll region's content are marked in the content's coordinates, quantised as
//! they are drawn there ([`mark_content`]).

use egui::TextureId;
use egui::epaint::Vertex;

use super::damage::{ContentRect, Damage, ScrollRegion, area, mix};
use super::raster::{Piece, PixelRect, Quad, SUBPIXEL, pieces, quantise};

/// What every triangle of a mesh shares wherever it is drawn: its texture. Each triangle folds
/// in the version of the texture region its UVs sample (`texture_version`).
pub(crate) fn texture_seed(texture: TextureId) -> u64 {
    match texture {
        TextureId::Managed(id) => mix(1, id),
        TextureId::User(id) => mix(2, id),
    }
}

/// What every triangle of a mesh drawn where egui put it shares: its texture and the clip.
pub(crate) fn mesh_seed(texture: TextureId, clip: PixelRect) -> u64 {
    [clip.x0 as u64, clip.y0 as u64, clip.x1 as u64, clip.y1 as u64].into_iter().fold(texture_seed(texture), mix)
}

/// What every triangle of a scroll region's content mesh shares: its texture and the content
/// anchor it is drawn relative to.
pub(crate) fn content_seed(texture: TextureId, anchor: [i64; 2]) -> u64 {
    [3, anchor[0] as u64, anchor[1] as u64].into_iter().fold(texture_seed(texture), mix)
}

/// Content pixels between the anchors meshes of scrolled content are drawn from.
const ANCHOR_STEP: i64 = 1024;

/// Where a mesh of `region`'s content is drawn from, in content pixels: its first vertex's
/// position, rounded down to [`ANCHOR_STEP`]. It depends only on where the mesh is in the content,
/// so the same content gives it again however far it scrolled, and the positions the rasteriser
/// is handed stay small however long the content is.
pub(crate) fn content_anchor(mesh: &egui::Mesh, scale: f32, region: ScrollRegion) -> [i64; 2] {
    let Some(first) = mesh.vertices.first() else { return [0, 0] };
    let [dx, dy] = region.to_content();
    let axis = |v: f32, to_content: i64| {
        let fixed = quantise(v * scale).saturating_add(to_content.saturating_mul(SUBPIXEL));
        fixed.div_euclid(SUBPIXEL * ANCHOR_STEP).saturating_mul(ANCHOR_STEP)
    };
    [axis(first.pos.x, dx), axis(first.pos.y, dy)]
}

fn vertex_hash(hash: u64, vertex: &Vertex) -> u64 {
    let position = u64::from(vertex.pos.x.to_bits()) << 32 | u64::from(vertex.pos.y.to_bits());
    let uv = u64::from(vertex.uv.x.to_bits()) << 32 | u64::from(vertex.uv.y.to_bits());
    mix(mix(mix(hash, position), uv), u64::from(u32::from_le_bytes(vertex.color.to_array())))
}

/// Adds every triangle of `mesh`, drawn where egui put it, to the tiles it may touch (over a
/// scroll region, its content tiles too). Returns the pixels the mesh may touch.
///
/// A triangle's mark says whether it is drawn as half of a rectangle or by itself (`pieces`, as
/// `draw_mesh` draws), as the two can differ by a pixel's blend. Indices themselves are left out:
/// they shift whenever anything earlier in the mesh changes, and everything after it would be
/// redrawn.
pub(crate) fn mark(
    damage: &mut Damage,
    mesh: &egui::Mesh,
    clip: PixelRect,
    scale: f32,
    seed: u64,
    texture_version: impl Fn(&Vertex, &Vertex, &Vertex) -> u64,
) -> PixelRect {
    let mut bounds = PixelRect::default();
    if clip.is_empty() {
        return bounds;
    }
    let vertex = |index: &u32| mesh.vertices.get(usize::try_from(*index).ok()?);
    let mut floating = Floating::default();
    for (path, [a, b, c], quad) in triangles(mesh) {
        let [Some(a), Some(b), Some(c)] = [vertex(a), vertex(b), vertex(c)] else { continue };
        let (x0, x1) = (a.pos.x.min(b.pos.x).min(c.pos.x) * scale, a.pos.x.max(b.pos.x).max(c.pos.x) * scale);
        let (y0, y1) = (a.pos.y.min(b.pos.y).min(c.pos.y) * scale, a.pos.y.max(b.pos.y).max(c.pos.y) * scale);
        // A pixel wider than the triangle on every side: rounding must never leave a tile out.
        let area = PixelRect::new(pixel(x0.floor()) - 1, pixel(y0.floor()) - 1, pixel(x1.ceil()) + 1, pixel(y1.ceil()) + 1).intersect(clip);
        if area.is_empty() {
            continue;
        }
        let hash = vertex_hash(vertex_hash(vertex_hash(mix(mix(seed, path), texture_version(a, b, c)), a), b), c);
        // What a rectangle paints alike matters only over the scroll region; elsewhere it isn't
        // worked out at all (most rectangles are glyphs outside it). What floats over the
        // region's content tiles without painting alike is noted for the whole mesh at once: the
        // pixels of all such triangles, or a few more.
        let over = damage.over_region(area);
        match quad.filter(|_| over).and_then(|quad| quad.uniform_cover(scale)).map(|cover| cover.intersect(clip)) {
            Some(cover) => damage.add_covering(area, hash, Some(cover)),
            None => {
                damage.add_window(area, hash);
                if over {
                    floating.add(area);
                }
            }
        }
        bounds = bounds.union(area);
    }
    for rect in floating.rects {
        damage.add_floating(rect);
    }
    bounds
}

/// Pixels to note as floating over the region's content tiles, gathered from a mesh's triangles
/// into a few rectangles that hold them all: neighbours (a line of glyphs) become one, while the
/// thin edges of a large shape stay apart, so few pixels are added.
#[derive(Default)]
struct Floating {
    rects: Vec<PixelRect>,
}

impl Floating {
    /// At most this many rectangles; past it the two whose union adds the fewest pixels merge.
    const MOST: usize = 8;
    /// Pixels a merge may add beyond the two rectangles' own: about a tile.
    const SLACK: u64 = 4096;

    fn add(&mut self, rect: PixelRect) {
        if rect.is_empty() {
            return;
        }
        let added = |a: PixelRect, b: PixelRect| area(a.union(b)).saturating_sub(area(a)).saturating_sub(area(b));
        if let Some(near) = self.rects.iter_mut().find(|near| added(**near, rect) <= Self::SLACK) {
            *near = near.union(rect);
            return;
        }
        self.rects.push(rect);
        if self.rects.len() > Self::MOST {
            let mut best: Option<(u64, usize, usize)> = None;
            for (i, a) in self.rects.iter().enumerate() {
                for (j, b) in self.rects.iter().enumerate().skip(i + 1) {
                    let cost = added(*a, *b);
                    if best.is_none_or(|(least, ..)| cost < least) {
                        best = Some((cost, i, j));
                    }
                }
            }
            if let Some((_, i, j)) = best {
                let b = self.rects.swap_remove(j);
                if let Some(a) = self.rects.get_mut(i) {
                    *a = a.union(b);
                }
            }
        }
    }
}

/// Adds every triangle of `mesh`, content of `region` whose clip `clip` lies inside it, to the
/// region's content tiles. Returns the window pixels the mesh may touch.
///
/// A triangle is hashed from its corners in content coordinates, quantised to 1/[`SUBPIXEL`]
/// pixel as the rasteriser draws them there (`MeshJob::local`), and from `seed` (which carries
/// the texture and the anchor from [`content_seed`]). A mesh that scrolled by whole pixels hashes
/// the same; one that landed a fraction or a pixel off, or whose anchor moved, does not.
pub(crate) fn mark_content(
    damage: &mut Damage,
    mesh: &egui::Mesh,
    clip: PixelRect,
    scale: f32,
    seed: u64,
    region: ScrollRegion,
    texture_version: impl Fn(&Vertex, &Vertex, &Vertex) -> u64,
) -> PixelRect {
    let mut bounds = PixelRect::default();
    if clip.is_empty() {
        return bounds;
    }
    let content_clip = region.content_of(clip);
    // A clip that is the region itself is what of a tile is on screen, which the damage looks
    // at by itself; any other clip is part of what a tile shows.
    let own_clip = (clip != region.rect).then_some(content_clip);
    let [dx, dy] = region.to_content();
    let at = |v: &Vertex| {
        let x = quantise(v.pos.x * scale).saturating_add(dx.saturating_mul(SUBPIXEL));
        let y = quantise(v.pos.y * scale).saturating_add(dy.saturating_mul(SUBPIXEL));
        (x, y)
    };
    let vertex = |index: &u32| mesh.vertices.get(usize::try_from(*index).ok()?);
    for (path, [a, b, c], _) in triangles(mesh) {
        let [Some(a), Some(b), Some(c)] = [vertex(a), vertex(b), vertex(c)] else { continue };
        let (pa, pb, pc) = (at(a), at(b), at(c));
        // A pixel wider than the triangle on every side, as for the window's tiles.
        let floor = |v: i64| v.div_euclid(SUBPIXEL).saturating_sub(1);
        let ceil = |v: i64| v.saturating_add(SUBPIXEL - 1).div_euclid(SUBPIXEL).saturating_add(1);
        let area = ContentRect::new(
            floor(pa.0.min(pb.0).min(pc.0)),
            floor(pa.1.min(pb.1).min(pc.1)),
            ceil(pa.0.max(pb.0).max(pc.0)),
            ceil(pa.1.max(pb.1).max(pc.1)),
        )
        .intersect(content_clip);
        if area.is_empty() {
            continue;
        }
        let corner = |hash: u64, v: &Vertex, p: (i64, i64)| {
            let uv = u64::from(v.uv.x.to_bits()) << 32 | u64::from(v.uv.y.to_bits());
            mix(mix(mix(mix(hash, p.0 as u64), p.1 as u64), uv), u64::from(u32::from_le_bytes(v.color.to_array())))
        };
        let hash = corner(corner(corner(mix(mix(seed, path), texture_version(a, b, c)), a, pa), b, pb), c, pc);
        damage.add_content(area, hash, own_clip);
        bounds = bounds.union(region.screen_of(area).intersect(region.rect));
    }
    bounds
}

/// The triangles of `mesh` in drawing order, each with whether it is drawn as half of a
/// rectangle (1) or by itself (2), and for half of a rectangle the rectangle
/// (`Quad::uniform_cover` says what of it paints all alike).
fn triangles(mesh: &egui::Mesh) -> impl Iterator<Item = (u64, &[u32; 3], Option<Quad>)> {
    pieces(mesh).flat_map(move |piece| {
        let (path, indices, quad) = match piece {
            Piece::Quad(quad, six) => (1, six, Some(quad)),
            Piece::Triangle(three) => (2, three, None),
        };
        indices.as_chunks::<3>().0.iter().map(move |triangle| (path, triangle, quad))
    })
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
        damage.begin(128, 128, 7, None);
        mark(damage, mesh, clip, 1.0, 11, |_, _, _| 1);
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

    #[test]
    fn scrolled_content_hashes_the_same_after_whole_pixels_and_not_a_pixel_off() {
        let scale = 1.25;
        let region = |y: i32| ScrollRegion { rect: PixelRect::new(0, 0, 400, 400), offset: [0, y], layout_key: 0 };
        // A page at fractional points, as egui places them.
        let page = |top: f32| {
            let mut mesh = egui::Mesh::default();
            rectangle(&mut mesh, egui::pos2(10.3, top), egui::pos2(200.7, top + 60.2));
            mesh
        };
        let covers = |rects: &[PixelRect], rect: PixelRect| rects.iter().any(|r| !r.intersect(rect).is_empty());
        let mut damage = Damage::default();
        let mut frame = |pages: [f32; 2], offset: i32| {
            let region = region(offset);
            damage.begin(400, 400, 7, Some(region));
            for top in pages {
                let mesh = page(top);
                let anchor = content_anchor(&mesh, scale, region);
                mark_content(&mut damage, &mesh, region.rect, scale, content_seed(mesh.texture_id, anchor), region, |_, _, _| 1);
            }
            damage.finish()
        };
        frame([100.3, 250.1], 0);
        // 32 points are 40 pixels: both pages moved by exactly that.
        let rects = frame([68.3, 218.1], 40);
        assert!(!covers(&rects, PixelRect::new(0, 0, 400, 340)), "only what scrolled in: {rects:?}");
        // The second page is placed on its own and lands a pixel lower than the scroll puts it.
        let rects = frame([36.3, 186.9], 80);
        assert!(covers(&rects, PixelRect::new(0, 240, 400, 300)), "the page that landed a pixel off: {rects:?}");
        assert!(!covers(&rects, PixelRect::new(0, 0, 400, 170)), "the page that moved with the scroll: {rects:?}");
    }

    #[test]
    fn floating_pixels_hold_every_triangle_in_few_rectangles_without_joining_far_edges() {
        let mut floating = Floating::default();
        // A line of glyphs, then the four thin edges of a large frame.
        let glyphs: Vec<PixelRect> = (0..20).map(|i| PixelRect::new(10 + i * 9, 10, 18 + i * 9, 22)).collect();
        let edges =
            [PixelRect::new(0, 0, 1000, 2), PixelRect::new(0, 0, 2, 800), PixelRect::new(998, 0, 1000, 800), PixelRect::new(0, 798, 1000, 800)];
        for rect in glyphs.iter().chain(&edges) {
            floating.add(*rect);
        }
        for rect in glyphs.iter().chain(&edges) {
            assert!(floating.rects.iter().any(|held| held.intersect(*rect) == *rect), "{rect:?} is held by {:?}", floating.rects);
        }
        assert!(floating.rects.len() <= Floating::MOST);
        let total: u64 = floating.rects.iter().map(|rect| area(*rect)).sum();
        assert!(total < 20_000, "the frame's inside is not added: {:?}", floating.rects);
        // However many far apart, never more than `MOST`, and all of them held.
        let mut floating = Floating::default();
        let apart: Vec<PixelRect> = (0..50).map(|i| PixelRect::new(i * 300, i * 300, i * 300 + 4, i * 300 + 4)).collect();
        for rect in &apart {
            floating.add(*rect);
        }
        assert!(floating.rects.len() <= Floating::MOST);
        assert!(apart.iter().all(|rect| floating.rects.iter().any(|held| held.intersect(*rect) == *rect)));
    }

    #[test]
    fn hostile_meshes_in_a_region_neither_crash_nor_mark_outside_it() {
        let region = ScrollRegion { rect: PixelRect::new(0, 10, 100, 90), offset: [i32::MAX, i32::MIN], layout_key: 0 };
        let mut mesh = egui::Mesh::default();
        rectangle(&mut mesh, egui::pos2(f32::NAN, -1.0e30), egui::pos2(f32::INFINITY, 1.0e30));
        mesh.indices.extend([0, 1, 99]);
        let mut damage = Damage::default();
        damage.begin(100, 100, 7, Some(region));
        let anchor = content_anchor(&mesh, 1.0, region);
        let bounds = mark_content(&mut damage, &mesh, region.rect, 1.0, content_seed(mesh.texture_id, anchor), region, |_, _, _| 1);
        assert!(bounds.is_empty() || bounds.intersect(region.rect) == bounds, "{bounds:?}");
        assert!(damage.finish().iter().all(|r| r.intersect(PixelRect::new(0, 0, 100, 100)) == *r));
    }
}
