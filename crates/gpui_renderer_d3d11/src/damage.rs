//! Finds the rows of a window that a frame has to redraw.
//!
//! A swap chain's back buffer still holds an earlier frame, so only what
//! changed since then needs drawing. Software adapters spend most of a frame
//! filling pixels, which makes finding the changes much cheaper than redrawing
//! everything.

use std::{
    collections::VecDeque,
    hash::{Hash as _, Hasher as _},
    mem::Discriminant,
    ops::Range,
    slice,
};

use gpui::{
    Bounds, MonochromeSprite, PaintedPath, PathCurve, PathPaint, PathTile, PolychromeSprite,
    PrimitiveBatch, Quad, ScaledPixels, Scene, Shadow, SubpixelSprite, TransformationMatrix,
    Underline, point,
};
use gpui_util::collections::FxHasher;

/// Changes are tracked in full-width bands of this many rows.
const BAND_HEIGHT: u32 = 16;

/// What a frame's pixels depend on besides its scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameInputs {
    pub(crate) height: u32,
    pub(crate) clear_color: [f32; 4],
    /// Sprites refer to atlas tiles by position, so the same scene can look
    /// different once a tile has been replaced.
    pub(crate) atlas_generation: u64,
}

/// Compares each frame with the ones before it to find the rows to redraw.
pub(crate) struct DamageTracker {
    /// How many frames old the contents of the back buffer are.
    buffer_count: usize,
    /// `None` if the buffers' contents are unknown.
    inputs: Option<FrameInputs>,
    /// A hash of everything the last frame drew in each band.
    bands: Vec<u64>,
    /// Bands that changed in each frame since the back buffer was drawn, oldest first.
    history: VecDeque<Range<usize>>,
    next_bands: Vec<u64>,
    paths: PathScratch,
}

#[derive(Default)]
struct PathScratch {
    paints: Vec<PathPaint>,
    curves: Vec<PathCurve>,
    tiles: Vec<PathTile>,
}

impl DamageTracker {
    /// `buffer_count` is the number of buffers that frames cycle through.
    pub(crate) fn new(buffer_count: usize) -> Self {
        Self {
            buffer_count,
            inputs: None,
            bands: Vec::new(),
            history: VecDeque::new(),
            next_bands: Vec::new(),
            paths: PathScratch::default(),
        }
    }

    /// Forgets the buffers' contents, so that each of them is redrawn completely.
    pub(crate) fn reset(&mut self) {
        self.inputs = None;
    }

    /// Returns the rows to draw for `scene`, or `None` if the last frame looked
    /// the same and there is nothing to draw or present.
    ///
    /// The caller must draw and present the rows, or else call [`Self::reset`].
    pub(crate) fn next_frame(&mut self, scene: &Scene, inputs: FrameInputs) -> Option<Range<u32>> {
        let band_count = inputs.height.div_ceil(BAND_HEIGHT) as usize;
        self.next_bands.clear();
        self.next_bands.resize(band_count, 0);
        // A surface's contents change without the scene changing.
        let comparable =
            hash_scene(scene, &mut self.next_bands, &mut self.paths) && self.inputs == Some(inputs);
        let changed = if comparable {
            changed_bands(&self.bands, &self.next_bands)?
        } else {
            0..band_count
        };

        std::mem::swap(&mut self.bands, &mut self.next_bands);
        self.inputs = Some(inputs);

        let bands = self.history.iter().fold(changed.clone(), |all, earlier| {
            all.start.min(earlier.start)..all.end.max(earlier.end)
        });
        self.history.push_back(changed);
        while self.history.len() >= self.buffer_count {
            self.history.pop_front();
        }

        let row = |band: usize| (band as u32 * BAND_HEIGHT).min(inputs.height);
        Some(row(bands.start)..row(bands.end))
    }
}

/// The smallest range holding every band that differs, or `None` if none do.
fn changed_bands(before: &[u64], after: &[u64]) -> Option<Range<usize>> {
    let differs = |(before, after): (&u64, &u64)| before != after;
    let first = before.iter().zip(after).position(differs)?;
    let last = before.iter().zip(after).rposition(differs)?;
    Some(first..last + 1)
}

/// Folds each primitive into the bands it touches, in draw order. Returns
/// `false` if the scene's appearance depends on more than the scene.
fn hash_scene(scene: &Scene, bands: &mut [u64], paths: &mut PathScratch) -> bool {
    let mut comparable = true;
    for batch in scene.batches() {
        let kind = std::mem::discriminant(&batch);
        match batch {
            PrimitiveBatch::Shadows(range) => hash_instances(kind, &scene.shadows[range], bands),
            PrimitiveBatch::Quads(range) => hash_instances(kind, &scene.quads[range], bands),
            PrimitiveBatch::Paths(range) => {
                for path in &scene.paths[range] {
                    hash_path(kind, path, bands, paths);
                }
            }
            PrimitiveBatch::Underlines(range) => {
                hash_instances(kind, &scene.underlines[range], bands)
            }
            PrimitiveBatch::MonochromeSprites {
                texture_id: _,
                range,
            } => hash_instances(kind, &scene.monochrome_sprites[range], bands),
            PrimitiveBatch::SubpixelSprites {
                texture_id: _,
                range,
            } => hash_instances(kind, &scene.subpixel_sprites[range], bands),
            PrimitiveBatch::PolychromeSprites {
                texture_id: _,
                range,
            } => hash_instances(kind, &scene.polychrome_sprites[range], bands),
            PrimitiveBatch::Surfaces(_) => comparable = false,
            // Native views are only composited on macOS.
            PrimitiveBatch::NativeViews(_) => {}
        }
    }
    comparable
}

fn hash_instances<T: Instance>(
    kind: Discriminant<PrimitiveBatch>,
    instances: &[T],
    bands: &mut [u64],
) {
    for instance in instances {
        let mut hasher = FxHasher::default();
        kind.hash(&mut hasher);
        hasher.write(bytes_of(&[instance.without_order()]));
        add_to_bands(bands, &instance.visible_bounds(), hasher.finish());
    }
}

fn hash_path(
    kind: Discriminant<PrimitiveBatch>,
    path: &PaintedPath,
    bands: &mut [u64],
    PathScratch {
        paints,
        curves,
        tiles,
    }: &mut PathScratch,
) {
    paints.clear();
    curves.clear();
    tiles.clear();
    path.append_to(paints, curves, tiles);

    let mut hasher = FxHasher::default();
    kind.hash(&mut hasher);
    hasher.write(bytes_of(paints));
    hasher.write(bytes_of(curves));
    hasher.write(bytes_of(tiles));

    let (Some(paint), Some(first)) = (paints.first(), tiles.first()) else {
        return;
    };
    let (top_left, bottom_right) = tiles.iter().fold(
        (first.top_left, first.bottom_right),
        |(top_left, bottom_right), tile| {
            (
                top_left.min(&tile.top_left),
                bottom_right.max(&tile.bottom_right),
            )
        },
    );
    let bounds = Bounds::from_corners(top_left.map(ScaledPixels), bottom_right.map(ScaledPixels));
    let visible_bounds = bounds.intersect(&paint.content_mask.bounds);
    add_to_bands(bands, &visible_bounds, hasher.finish());
}

fn add_to_bands(bands: &mut [u64], visible_bounds: &Bounds<ScaledPixels>, hash: u64) {
    let touched = touched_bands(visible_bounds, bands.len());
    for band in &mut bands[touched] {
        // The order matters, because later primitives cover earlier ones.
        *band = (band.rotate_left(5) ^ hash).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

fn touched_bands(visible_bounds: &Bounds<ScaledPixels>, band_count: usize) -> Range<usize> {
    if visible_bounds.is_empty() {
        return 0..0;
    }
    let band = |row: f32| row / BAND_HEIGHT as f32;
    // Casts from floats saturate, so rows outside of the window are clamped.
    let first = band(visible_bounds.top().0).floor() as usize;
    let end = band(visible_bounds.bottom().0).ceil() as usize;
    let end = end.min(band_count);
    first.min(end)..end
}

/// Copies what `scene` draws in `rows` to `visible`, in the same order.
///
/// Paths may be outside of the rows, because working out where they are costs
/// more than drawing nothing for them.
pub(crate) fn cull(scene: &Scene, rows: &Range<u32>, visible: &mut Scene) {
    visible.clear();
    for batch in scene.batches() {
        match batch {
            PrimitiveBatch::Shadows(range) => visible
                .shadows
                .extend(instances_in_rows(&scene.shadows[range], rows)),
            PrimitiveBatch::Quads(range) => visible
                .quads
                .extend(instances_in_rows(&scene.quads[range], rows)),
            PrimitiveBatch::Paths(range) => visible.paths.extend_from_slice(&scene.paths[range]),
            PrimitiveBatch::Underlines(range) => visible
                .underlines
                .extend(instances_in_rows(&scene.underlines[range], rows)),
            PrimitiveBatch::MonochromeSprites {
                texture_id: _,
                range,
            } => visible
                .monochrome_sprites
                .extend(instances_in_rows(&scene.monochrome_sprites[range], rows)),
            PrimitiveBatch::SubpixelSprites {
                texture_id: _,
                range,
            } => visible
                .subpixel_sprites
                .extend(instances_in_rows(&scene.subpixel_sprites[range], rows)),
            PrimitiveBatch::PolychromeSprites {
                texture_id: _,
                range,
            } => visible
                .polychrome_sprites
                .extend(instances_in_rows(&scene.polychrome_sprites[range], rows)),
            PrimitiveBatch::Surfaces(range) => {
                visible.surfaces.extend_from_slice(&scene.surfaces[range])
            }
            PrimitiveBatch::NativeViews(range) => visible
                .native_views
                .extend_from_slice(&scene.native_views[range]),
        }
    }
}

fn instances_in_rows<'a, T: Instance>(
    instances: &'a [T],
    rows: &Range<u32>,
) -> impl Iterator<Item = T> + 'a {
    let (top, bottom) = (rows.start as f32, rows.end as f32);
    instances
        .iter()
        .filter(move |instance| {
            let bounds = instance.visible_bounds();
            bounds.top().0 < bottom && bounds.bottom().0 > top
        })
        .copied()
}

/// A primitive that shaders draw one instance of.
pub(crate) trait Instance: Packed {
    /// A region that holds every pixel the primitive can touch.
    fn visible_bounds(&self) -> Bounds<ScaledPixels>;

    /// The primitive without its draw order, which can change when nothing
    /// about the primitive does. Its order relative to others is what matters.
    fn without_order(self) -> Self;
}

macro_rules! impl_instance {
    ($($primitive:ident => |$value:ident| $bounds:expr;)*) => {
        $(
            impl Instance for $primitive {
                fn visible_bounds(&self) -> Bounds<ScaledPixels> {
                    let $value = self;
                    $bounds.intersect(&$value.content_mask.bounds)
                }

                fn without_order(self) -> Self {
                    Self { order: 0, ..self }
                }
            }
        )*
    };
}

impl_instance! {
    Shadow => |shadow| shadow.bounds;
    Quad => |quad| quad.bounds;
    Underline => |underline| underline.bounds;
    MonochromeSprite => |sprite| transformed_bounds(&sprite.bounds, &sprite.transformation);
    SubpixelSprite => |sprite| transformed_bounds(&sprite.bounds, &sprite.transformation);
    PolychromeSprite => |sprite| sprite.bounds;
}

/// A type whose values have no padding, so all of their bytes are initialized.
///
/// # Safety
///
/// Implementors must be `repr(C)` with explicit fields in place of any padding.
pub(crate) unsafe trait Packed: Copy {}

macro_rules! impl_packed {
    ($($packed:ty),* $(,)?) => {
        $(
            // SAFETY: shaders read these types from tightly packed buffers, so
            // `gpui` declares them `repr(C)` and spells out their padding.
            unsafe impl Packed for $packed {}
        )*
    };
}

impl_packed!(
    Shadow,
    Quad,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    PathPaint,
    PathCurve,
    PathTile,
);

fn bytes_of<T: Packed>(values: &[T]) -> &[u8] {
    // SAFETY: the bytes are borrowed for as long as the slice, and `Packed`
    // types have no uninitialized bytes.
    unsafe { slice::from_raw_parts(values.as_ptr().cast(), size_of_val(values)) }
}

/// The smallest rectangle around `bounds` once transformed.
fn transformed_bounds(
    bounds: &Bounds<ScaledPixels>,
    transformation: &TransformationMatrix,
) -> Bounds<ScaledPixels> {
    let TransformationMatrix {
        rotation_scale: [[xx, xy], [yx, yy]],
        translation: [x, y],
    } = *transformation;
    if [xx, xy, yx, yy, x, y] == [1., 0., 0., 1., 0., 0.] {
        return *bounds;
    }
    let corner = |corner: gpui::Point<ScaledPixels>| {
        let (corner_x, corner_y) = (corner.x.0, corner.y.0);
        point(
            ScaledPixels(xx * corner_x + xy * corner_y + x),
            ScaledPixels(yx * corner_x + yy * corner_y + y),
        )
    };
    let corners = [
        corner(bounds.origin),
        corner(bounds.top_right()),
        corner(bounds.bottom_left()),
        corner(bounds.bottom_right()),
    ];
    let [first, rest @ ..] = corners;
    let (top_left, bottom_right) = rest
        .iter()
        .fold((first, first), |(top_left, bottom_right), corner| {
            (top_left.min(corner), bottom_right.max(corner))
        });
    Bounds::from_corners(top_left, bottom_right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ContentMask, size};

    #[test]
    fn frames_redraw_what_changed_since_their_buffer_was_drawn() {
        let mut tracker = DamageTracker::new(3);
        let mut next_frame = |top: f32| {
            let bounds = Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(top)),
                size(ScaledPixels(10.0), ScaledPixels(10.0)),
            );
            let mut scene = Scene::default();
            scene.insert_primitive(Quad {
                bounds,
                content_mask: ContentMask { bounds },
                background: gpui::white().into(),
                ..Default::default()
            });
            scene.finish();
            let inputs = FrameInputs {
                height: 100,
                clear_color: [0.0; 4],
                atlas_generation: 0,
            };
            tracker.next_frame(&scene, inputs)
        };

        // The first frame in each buffer has nothing to build on.
        assert_eq!(next_frame(0.0), Some(0..100));
        assert_eq!(next_frame(20.0), Some(0..100));
        assert_eq!(next_frame(40.0), Some(0..100));

        // Each frame repeats the changes of the two frames before it.
        assert_eq!(next_frame(68.0), Some(0..80));
        assert_eq!(next_frame(68.0), None);
        assert_eq!(next_frame(84.0), Some(16..96));
        assert_eq!(next_frame(90.0), Some(32..100));
        assert_eq!(next_frame(84.0), Some(64..100));
    }
}
