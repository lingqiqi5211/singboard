//! Window wallpaper: built-in gradients or a user image, optionally blurred,
//! rendered once into a bitmap that covers the whole window.

use std::{path::Path, sync::Arc};

use gpui::RenderImage;
use image::{Frame, ImageBuffer, Rgba, RgbaImage, imageops};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Builtin {
    Aurora,
    #[default]
    Dusk,
    Peak,
    Mist,
    Sakura,
}

impl Builtin {
    pub const ALL: [Builtin; 5] = [
        Builtin::Aurora,
        Builtin::Dusk,
        Builtin::Peak,
        Builtin::Mist,
        Builtin::Sakura,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Builtin::Aurora => "极光",
            Builtin::Dusk => "黄昏",
            Builtin::Peak => "山峦",
            Builtin::Mist => "海雾",
            Builtin::Sakura => "樱粉",
        }
    }

    /// CSS-like angle in degrees and three stops (color, position 0..1).
    pub fn gradient(self) -> (f32, [(u32, f32); 3]) {
        match self {
            Builtin::Aurora => (135., [(0x0f2a3d, 0.), (0x1d5a5a, 0.45), (0x3b2a6b, 1.)]),
            Builtin::Dusk => (135., [(0x2B3A55, 0.), (0x5B4A6B, 0.55), (0xC08B6A, 1.)]),
            Builtin::Peak => (180., [(0x1b2636, 0.), (0x33475e, 0.55), (0x8a9ab0, 1.)]),
            Builtin::Mist => (160., [(0x8fa9bb, 0.), (0xd6e2e8, 0.5), (0xa2b3c4, 1.)]),
            Builtin::Sakura => (135., [(0xeab3c0, 0.), (0xf7e3d9, 0.5), (0xbea8e0, 1.)]),
        }
    }
}

fn split(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xff) as f32,
        ((hex >> 8) & 0xff) as f32,
        (hex & 0xff) as f32,
    ]
}

/// Paint a CSS `linear-gradient(angle, ...)` into an RGBA buffer.
pub fn gradient_image(b: Builtin, w: u32, h: u32) -> RgbaImage {
    let (deg, stops) = b.gradient();
    let rad = deg.to_radians();
    let (dx, dy) = (rad.sin(), -rad.cos());
    let len = (w as f32 * dx.abs()) + (h as f32 * dy.abs());
    let (cx, cy) = (w as f32 / 2., h as f32 / 2.);
    let cols: Vec<([f32; 3], f32)> = stops.iter().map(|(c, p)| (split(*c), *p)).collect();
    ImageBuffer::from_fn(w, h, |x, y| {
        let px = x as f32 + 0.5 - cx;
        let py = y as f32 + 0.5 - cy;
        let t = ((px * dx + py * dy) / len + 0.5).clamp(0., 1.);
        let mut i = 0;
        while i + 1 < cols.len() - 1 && t > cols[i + 1].1 {
            i += 1;
        }
        let (a, pa) = cols[i];
        let (bcol, pb) = cols[i + 1];
        let f = if pb > pa { ((t - pa) / (pb - pa)).clamp(0., 1.) } else { 0. };
        let mix = |k: usize| (a[k] + (bcol[k] - a[k]) * f).round() as u8;
        Rgba([mix(0), mix(1), mix(2), 255])
    })
}

/// Load a user picture, downscaled so blur stays cheap.
pub fn load_custom(path: &Path) -> Result<RgbaImage, String> {
    let img = image::open(path).map_err(|e| format!("无法读取图片：{e}"))?;
    let img = if img.width() > 1920 || img.height() > 1200 {
        img.resize(1920, 1200, imageops::FilterType::Triangle)
    } else {
        img
    };
    Ok(img.to_rgba8())
}

/// Apply the blur (0..=40 px in CSS terms) and convert into a gpui bitmap.
pub fn finish(mut img: RgbaImage, blur: u32) -> Arc<RenderImage> {
    if blur > 0 {
        // Blur at reduced resolution: visually identical for large radii and much faster.
        let scale = if blur >= 8 { 4 } else { 2 };
        let (w, h) = (img.width().max(scale) / scale, img.height().max(scale) / scale);
        let small = imageops::resize(&img, w, h, imageops::FilterType::Triangle);
        let blurred = imageops::blur(&small, blur as f32 / scale as f32);
        img = imageops::resize(&blurred, w * scale, h * scale, imageops::FilterType::Triangle);
    }
    // gpui expects BGRA.
    for p in img.pixels_mut() {
        p.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(img)]))
}

pub fn render_builtin(b: Builtin, blur: u32) -> Arc<RenderImage> {
    finish(gradient_image(b, 640, 400), blur)
}
