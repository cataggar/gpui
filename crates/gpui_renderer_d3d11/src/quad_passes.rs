//! Decides how each quad of a scene gets drawn.
//!
//! Opaque rectangles hide what is behind them, so they are drawn ahead of
//! everything else, or as fills if nothing is behind them. Shaped quads need
//! blending and wait for their turn in the scene's order.

use std::ops::Range;

use gpui::{Bounds, Corners, Edges, Hsla, PrimitiveBatch, Quad, Rgba, ScaledPixels, Scene};
use windows::Win32::Foundation::RECT;

use crate::damage::Instance;

/// Rectangles with fewer pixels than this aren't worth a call to the driver.
const MIN_FILL_PIXELS: i64 = 256 * 256;

/// Large backgrounds come first in a scene, so there is no use in looking far.
const MAX_FILLS: usize = 8;

/// Whether `quad` replaces every pixel that it covers.
fn is_opaque_rectangle(quad: &Quad) -> bool {
    let Quad {
        order: _,
        border_style: _,
        bounds: _,
        content_mask: _,
        background,
        border_color: _,
        corner_radii,
        border_widths,
    } = quad;
    background.as_solid().is_some_and(|color| color.a >= 1.0)
        && *corner_radii == Corners::default()
        && *border_widths == Edges::default()
}

/// A scene's quads in the order that they are drawn. The `order` of each is its
/// index in [`Scene::quads`], which its depth is based on.
#[derive(Default)]
pub(crate) struct QuadPasses {
    /// Shaped quads in the order of the scene, then opaque rectangles front to back.
    quads: Vec<Quad>,
    shaped_count: usize,
}

impl QuadPasses {
    /// Replaces the quads with those of a scene, except for the ones at the
    /// indices in `filled`.
    pub(crate) fn sort(&mut self, quads: &[Quad], filled: &[usize]) {
        let indexed = || {
            quads.iter().enumerate().map(|(index, quad)| Quad {
                order: index as u32,
                ..*quad
            })
        };
        self.quads.clear();
        self.quads
            .extend(indexed().filter(|quad| !is_opaque_rectangle(quad)));
        self.shaped_count = self.quads.len();
        self.quads.extend(
            indexed().rev().filter(|quad| {
                is_opaque_rectangle(quad) && !filled.contains(&(quad.order as usize))
            }),
        );
    }

    pub(crate) fn quads(&self) -> &[Quad] {
        &self.quads
    }

    /// The range of [`Self::quads`] to draw in the opaque pass.
    pub(crate) fn opaque(&self) -> Range<usize> {
        self.shaped_count..self.quads.len()
    }

    /// The range of [`Self::quads`] to draw for a range of [`Scene::quads`]
    /// after the opaque pass.
    pub(crate) fn shaped(&self, scene_range: Range<usize>) -> Range<usize> {
        let shaped = &self.quads[..self.shaped_count];
        let position = |index: usize| shaped.partition_point(|quad| (quad.order as usize) < index);
        position(scene_range.start)..position(scene_range.end)
    }
}

/// An area to set to a single color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fill {
    pub(crate) area: RECT,
    pub(crate) color: [f32; 4],
}

/// Large rectangles that nothing in the scene is behind. They can be written
/// straight to the render target, without rasterizing or shading.
#[derive(Default)]
pub(crate) struct Fills {
    fills: Vec<Fill>,
    quads: Vec<usize>,
}

struct Candidate {
    quad: usize,
    bounds: Bounds<ScaledPixels>,
    fill: Fill,
}

impl Fills {
    pub(crate) fn clear(&mut self) {
        self.fills.clear();
        self.quads.clear();
    }

    /// Replaces the fills with ones that start a frame that draws `scene` in
    /// `area`, including clearing the area to `clear_color`.
    pub(crate) fn choose(&mut self, scene: &Scene, area: RECT, clear_color: [f32; 4]) {
        self.clear();
        self.fills.push(Fill {
            area,
            color: clear_color,
        });

        // The first candidate is always the next to be reached.
        let mut candidates: Vec<Candidate> = scene
            .quads
            .iter()
            .enumerate()
            .filter_map(|(index, quad)| Candidate::new(index, quad, &area))
            .take(MAX_FILLS)
            .collect();
        for batch in scene.batches() {
            if candidates.is_empty() {
                break;
            }
            match batch {
                PrimitiveBatch::Quads(range) => {
                    for index in range {
                        if candidates.first().is_some_and(|next| next.quad == index) {
                            let Candidate {
                                quad,
                                bounds: _,
                                fill,
                            } = candidates.remove(0);
                            self.quads.push(quad);
                            self.fills.push(fill);
                        } else {
                            keep_unobstructed(&mut candidates, &scene.quads[index..=index]);
                        }
                    }
                }
                PrimitiveBatch::Shadows(range) => {
                    keep_unobstructed(&mut candidates, &scene.shadows[range]);
                }
                PrimitiveBatch::Underlines(range) => {
                    keep_unobstructed(&mut candidates, &scene.underlines[range]);
                }
                PrimitiveBatch::MonochromeSprites {
                    texture_id: _,
                    range,
                } => keep_unobstructed(&mut candidates, &scene.monochrome_sprites[range]),
                PrimitiveBatch::SubpixelSprites {
                    texture_id: _,
                    range,
                } => keep_unobstructed(&mut candidates, &scene.subpixel_sprites[range]),
                PrimitiveBatch::PolychromeSprites {
                    texture_id: _,
                    range,
                } => keep_unobstructed(&mut candidates, &scene.polychrome_sprites[range]),
                // Working out where paths are costs more than it's worth.
                PrimitiveBatch::Paths(_) | PrimitiveBatch::Surfaces(_) => candidates.clear(),
                // Native views are only composited on macOS.
                PrimitiveBatch::NativeViews(_) => {}
            }
        }

        // A background often covers the whole area that would be cleared for it.
        let fills = std::mem::take(&mut self.fills);
        self.fills
            .extend(fills.iter().enumerate().filter_map(|(index, fill)| {
                let is_covered = fills[index + 1..]
                    .iter()
                    .any(|later| contains(&later.area, &fill.area));
                (!is_covered).then_some(*fill)
            }));
    }

    /// The fills to perform, in order.
    pub(crate) fn fills(&self) -> &[Fill] {
        &self.fills
    }

    /// Indices in [`Scene::quads`] of the quads that the fills draw.
    pub(crate) fn quads(&self) -> &[usize] {
        &self.quads
    }
}

impl Candidate {
    fn new(index: usize, quad: &Quad, area: &RECT) -> Option<Self> {
        if !is_opaque_rectangle(quad) {
            return None;
        }
        let bounds = quad.visible_bounds();
        // A pixel is covered if its center is. Casts from floats saturate.
        let edge = |edge: ScaledPixels| (edge.0 - 0.5).ceil() as i32;
        let area = RECT {
            left: edge(bounds.left()).max(area.left),
            top: edge(bounds.top()).max(area.top),
            right: edge(bounds.right()).min(area.right),
            bottom: edge(bounds.bottom()).min(area.bottom),
        };
        let width = i64::from(area.right) - i64::from(area.left);
        let height = i64::from(area.bottom) - i64::from(area.top);
        if width <= 0 || height <= 0 || width * height < MIN_FILL_PIXELS {
            return None;
        }
        let color = quad.background.as_solid()?;
        Some(Self {
            quad: index,
            bounds,
            fill: Fill {
                area,
                color: components(color),
            },
        })
    }
}

fn components(color: Hsla) -> [f32; 4] {
    let Rgba { r, g, b, a } = color.into();
    [r, g, b, a]
}

/// Drops the candidates that would end up in front of any of `behind`.
fn keep_unobstructed<T: Instance>(candidates: &mut Vec<Candidate>, behind: &[T]) {
    for instance in behind {
        let bounds = instance.visible_bounds();
        candidates.retain(|candidate| !candidate.bounds.intersects(&bounds));
    }
}

fn contains(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ContentMask, PaintedPath, PathBuilder, point, px, size};

    fn quad(height: f32, color: impl Into<Hsla>) -> Quad {
        let bounds = Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            size(ScaledPixels(500.0), ScaledPixels(height)),
        );
        Quad {
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into().into(),
            ..Default::default()
        }
    }

    #[test]
    fn large_backgrounds_are_fills() {
        let mut scene = Scene::default();
        for quad in [
            quad(400.0, gpui::red()),
            quad(300.0, gpui::blue()),
            quad(20.0, gpui::white()),
            quad(350.0, gpui::green()),
        ] {
            scene.insert_primitive(quad);
        }
        scene.finish();
        let area = |bottom| RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom,
        };
        let mut fills = Fills::default();
        fills.choose(&scene, area(400), [0.0; 4]);

        // The first background hides the clear color. The third rectangle is
        // too small to fill, so the last has to be drawn in front of it.
        let expected = [
            Fill {
                area: area(400),
                color: components(gpui::red()),
            },
            Fill {
                area: area(300),
                color: components(gpui::blue()),
            },
        ];
        assert_eq!(fills.fills(), expected);

        let mut passes = QuadPasses::default();
        passes.sort(&scene.quads, fills.quads());
        let orders: Vec<u32> = passes.quads().iter().map(|quad| quad.order).collect();
        assert_eq!(orders, [3, 2]);
        assert_eq!(passes.opaque(), 0..2);
    }

    #[test]
    fn a_background_in_front_of_a_path_is_not_a_fill() {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(0.0), px(0.0)));
        path.line_to(point(px(50.0), px(0.0)));
        path.line_to(point(px(0.0), px(50.0)));
        let content_mask = ContentMask {
            bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(500.0), px(400.0))),
        };
        let path = PaintedPath::new(path.build().unwrap(), 1.0, content_mask, gpui::red().into());

        let mut scene = Scene::default();
        scene.insert_primitive(path);
        scene.insert_primitive(quad(400.0, gpui::blue()));
        scene.finish();
        let area = RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom: 400,
        };
        let mut fills = Fills::default();
        fills.choose(&scene, area, [0.0; 4]);
        assert!(fills.quads().is_empty());
    }

    #[test]
    fn quads_that_show_what_is_behind_are_shaped() {
        let opaque = quad(400.0, gpui::red());
        let shaped = [
            quad(400.0, gpui::red().opacity(0.99)),
            Quad {
                background: gpui::checkerboard(gpui::red(), 4.0),
                ..opaque
            },
            Quad {
                corner_radii: Corners::all(ScaledPixels(4.0)),
                ..opaque
            },
            Quad {
                border_widths: Edges::all(ScaledPixels(1.0)),
                ..opaque
            },
        ];
        assert!(is_opaque_rectangle(&opaque));
        for quad in shaped {
            assert!(!is_opaque_rectangle(&quad), "{quad:?}");
        }
    }
}
