// Crop coordinates are normalized in the rotated and mirrored image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Crop {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Handle(pub i8, pub i8);

impl Crop {
    pub const FULL: Self = Self {
        x: 0.,
        y: 0.,
        width: 1.,
        height: 1.,
    };

    pub fn centered((width, height): (u32, u32), window_aspect: f64) -> Self {
        let aspect = window_aspect * f64::from(height) / f64::from(width);
        let width = aspect.min(1.);
        let height = (1. / aspect).min(1.);
        Self {
            x: (1. - width) / 2.,
            y: (1. - height) / 2.,
            width,
            height,
        }
    }

    pub fn moved(self, dx: f64, dy: f64) -> Self {
        Self {
            x: (self.x + dx).clamp(0., (1. - self.width).max(0.)),
            y: (self.y + dy).clamp(0., (1. - self.height).max(0.)),
            ..self
        }
    }

    pub fn resized(
        self,
        Handle(horizontal, vertical): Handle,
        dx: f64,
        dy: f64,
        (image_width, image_height): (u32, u32),
        window_aspect: Option<f64>,
    ) -> Self {
        let image_width = f64::from(image_width);
        let image_height = f64::from(image_height);
        let min_width = (64. / image_width).min(1.);
        let min_height = (64. / image_height).min(1.);
        let anchor_x = if horizontal < 0 {
            self.x + self.width
        } else {
            self.x
        };
        let anchor_y = if vertical < 0 {
            self.y + self.height
        } else {
            self.y
        };
        let max_width = (if horizontal < 0 {
            anchor_x
        } else {
            1. - anchor_x
        })
        .max(0.);
        let max_height = (if vertical < 0 {
            anchor_y
        } else {
            1. - anchor_y
        })
        .max(0.);
        let dx = dx * f64::from(horizontal);
        let dy = dy * f64::from(vertical);
        let (width, height) = match window_aspect {
            Some(ratio) if horizontal != 0 && vertical != 0 => {
                let aspect = ratio * image_height / image_width;
                let max = max_width.min(max_height * aspect);
                let min = min_width.max(min_height * aspect).min(max);
                // Project the drag onto the resize diagonal in image pixels.
                let delta = (dx * ratio * ratio + dy * aspect) / (1. + ratio * ratio);
                let width = (self.width + delta).clamp(min, max);
                (width, width / aspect)
            }
            _ => (
                if horizontal == 0 {
                    self.width
                } else {
                    (self.width + dx).clamp(min_width.min(max_width), max_width)
                },
                if vertical == 0 {
                    self.height
                } else {
                    (self.height + dy).clamp(min_height.min(max_height), max_height)
                },
            ),
        };
        Self {
            x: if horizontal < 0 {
                anchor_x - width
            } else {
                anchor_x
            },
            y: if vertical < 0 {
                anchor_y - height
            } else {
                anchor_y
            },
            width,
            height,
        }
        .moved(0., 0.)
    }

    fn rotated(self, clockwise: bool) -> Self {
        Self {
            x: if clockwise {
                1. - self.y - self.height
            } else {
                self.y
            },
            y: if clockwise {
                self.x
            } else {
                1. - self.x - self.width
            },
            width: self.height,
            height: self.width,
        }
        .moved(0., 0.)
    }

    fn flipped(self, horizontal: bool) -> Self {
        if horizontal {
            Self {
                x: 1. - self.x - self.width,
                ..self
            }
        } else {
            Self {
                y: 1. - self.y - self.height,
                ..self
            }
        }
        .moved(0., 0.)
    }

    pub fn pixels(self, (width, height): (u32, u32)) -> PixelCrop {
        let left = (self.x * f64::from(width)).round() as u32;
        let top = (self.y * f64::from(height)).round() as u32;
        let right = ((self.x + self.width) * f64::from(width)).round() as u32;
        let bottom = ((self.y + self.height) * f64::from(height)).round() as u32;
        let x = left.min(width - 1);
        let y = top.min(height - 1);
        PixelCrop {
            x,
            y,
            width: right.clamp(x + 1, width) - x,
            height: bottom.clamp(y + 1, height) - y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Transform {
    pub turns: u8,
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Transform {
    pub fn size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.turns % 2 == 0 {
            (width, height)
        } else {
            (height, width)
        }
    }

    pub fn source_crop(self, crop: PixelCrop, size: (u32, u32)) -> PixelCrop {
        let (width, height) = self.size(size);
        let PixelCrop {
            mut x,
            mut y,
            width: w,
            height: h,
        } = crop;
        if self.flip_x {
            x = width - x - w;
        }
        if self.flip_y {
            y = height - y - h;
        }
        let (x, y, width, height) = match self.turns {
            0 => (x, y, w, h),
            1 => (y, width - x - w, h, w),
            2 => (width - x - w, height - y - h, w, h),
            _ => (height - y - h, x, h, w),
        };
        PixelCrop {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Edit {
    pub transform: Transform,
    pub crop: Crop,
}

impl Default for Edit {
    fn default() -> Self {
        Self {
            transform: Transform::default(),
            crop: Crop::FULL,
        }
    }
}

impl Edit {
    pub fn rotate(&mut self, clockwise: bool) {
        self.transform.turns = (self.transform.turns + if clockwise { 1 } else { 3 }) % 4;
        std::mem::swap(&mut self.transform.flip_x, &mut self.transform.flip_y);
        self.crop = self.crop.rotated(clockwise);
    }

    pub fn flip(&mut self, horizontal: bool) {
        if horizontal {
            self.transform.flip_x = !self.transform.flip_x;
        } else {
            self.transform.flip_y = !self.transform.flip_y;
        }
        self.crop = self.crop.flipped(horizontal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
    }

    #[test]
    fn window_crop_resizes_along_the_diagonal_and_stays_in_bounds() {
        let size = (800, 1200);
        let ratio = 16. / 9.;
        let start = Crop::centered(size, ratio);
        let inner = start.resized(Handle(1, 1), -0.2, 0., size, Some(ratio));
        assert!(inner.width < start.width);
        close(inner.x, start.x);
        close(inner.y, start.y);
        close(inner.width * 800. / (inner.height * 1200.), ratio);
        let smallest = start.resized(Handle(-1, -1), 10., 10., size, Some(ratio));
        close(smallest.height * 1200., 64.);
        let moved = inner.moved(10., -10.);
        close(moved.x + moved.width, 1.);
        close(moved.y, 0.);
    }

    #[test]
    fn free_crop_supports_edges_and_tiny_images() {
        let inner = Crop::FULL.resized(Handle(-1, 0), 1., 1., (300, 200), None);
        close(inner.width * 300., 64.);
        close(inner.x + inner.width, 1.);
        close(inner.height, 1.);
        assert_eq!(
            Crop::FULL.resized(Handle(1, 1), -1., -1., (1, 2), None),
            Crop::FULL
        );
        let tiny = Crop {
            x: 0.99,
            y: 0.99,
            width: 0.01,
            height: 0.01,
        };
        assert_eq!(
            tiny.pixels((1, 2)),
            PixelCrop {
                x: 0,
                y: 1,
                width: 1,
                height: 1
            }
        );
    }

    #[test]
    fn transformations_keep_the_same_source_selection() {
        let original = PixelCrop {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        };
        let size = (11, 7);
        let start = Crop {
            x: 1. / 11.,
            y: 2. / 7.,
            width: 3. / 11.,
            height: 4. / 7.,
        };
        for clockwise in [true, false] {
            for first_flip in [true, false] {
                let mut edit = Edit {
                    crop: start,
                    ..Edit::default()
                };
                for _ in 0..4 {
                    for flips in [None, Some(first_flip), Some(!first_flip), Some(first_flip)] {
                        if let Some(horizontal) = flips {
                            edit.flip(horizontal);
                        }
                        let bounds = edit.crop.pixels(edit.transform.size(size));
                        assert_eq!(edit.transform.source_crop(bounds, size), original);
                    }
                    edit.rotate(clockwise);
                    let bounds = edit.crop.pixels(edit.transform.size(size));
                    assert_eq!(edit.transform.source_crop(bounds, size), original);
                }
            }
        }
    }
}
