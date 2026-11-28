use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::RenderImage;
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits,
    metadata::Orientation,
};

use crate::{state::appcfg, wallpaper};

use super::{
    geometry::{Crop, Edit, PixelCrop, Transform},
    wallpaper_dir,
};

const PREVIEW_EDGE: u32 = 1024;

pub(super) struct Picture {
    pub source: Arc<DynamicImage>,
    preview: DynamicImage,
}

impl Picture {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(read_error)?;
        let metadata = file.metadata().map_err(read_error)?;
        if !metadata.is_file() {
            return Err("请选择普通图片文件".into());
        }
        if metadata.len() > 50 * 1024 * 1024 {
            return Err("图片不能超过 50 MB".into());
        }
        let mut decoder = ImageReader::new(BufReader::new(file))
            .with_guessed_format()
            .map_err(read_error)?
            .into_decoder()
            .map_err(read_error)?;
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 {
            return Err("图片尺寸无效".into());
        }
        if Limits::default()
            .max_alloc
            .is_some_and(|limit| decoder.total_bytes() > limit)
        {
            return Err("图片解码后的尺寸过大".into());
        }
        let orientation = decoder.orientation().map_err(read_error)?;
        let mut source = DynamicImage::from_decoder(decoder).map_err(read_error)?;
        source.apply_orientation(orientation);
        let preview = if source.width().max(source.height()) > PREVIEW_EDGE {
            source.thumbnail(PREVIEW_EDGE, PREVIEW_EDGE)
        } else {
            source.clone()
        };
        Ok(Self {
            source: Arc::new(source),
            preview: DynamicImage::ImageRgba8(preview.into_rgba8()),
        })
    }

    pub fn preview(&self, transform: Transform) -> Arc<RenderImage> {
        let mut image = self.preview.clone();
        image.apply_orientation(orientation(transform));
        wallpaper::finish(image.into_rgba8(), 0)
    }
}

fn read_error(error: impl std::fmt::Display) -> String {
    format!("无法读取图片：{error}")
}

fn orientation(transform: Transform) -> Orientation {
    // A vertical flip equals a half-turn followed by a horizontal flip.
    let turns = (transform.turns + if transform.flip_y { 2 } else { 0 }) % 4;
    match (turns, transform.flip_x ^ transform.flip_y) {
        (0, false) => Orientation::NoTransforms,
        (1, false) => Orientation::Rotate90,
        (2, false) => Orientation::Rotate180,
        (_, false) => Orientation::Rotate270,
        (0, true) => Orientation::FlipHorizontal,
        (1, true) => Orientation::Rotate90FlipH,
        (2, true) => Orientation::FlipVertical,
        (_, true) => Orientation::Rotate270FlipH,
    }
}

fn export_image(source: &DynamicImage, edit: Edit) -> std::borrow::Cow<'_, DynamicImage> {
    let orientation = orientation(edit.transform);
    if edit.crop == Crop::FULL && orientation == Orientation::NoTransforms {
        return std::borrow::Cow::Borrowed(source);
    }
    let dimensions = source.dimensions();
    let output = edit.crop.pixels(edit.transform.size(dimensions));
    let PixelCrop {
        x,
        y,
        width,
        height,
    } = edit.transform.source_crop(output, dimensions);
    let mut image = source.crop_imm(x, y, width, height);
    image.apply_orientation(orientation);
    std::borrow::Cow::Owned(image)
}

// Remove an export if it fails or the settings view goes away before adopting it.
pub(super) struct SavedPicture(Option<PathBuf>);

impl SavedPicture {
    pub fn save(source: &DynamicImage, edit: Edit) -> Result<Self, String> {
        let image = export_image(source, edit);
        let directory = wallpaper_dir();
        fs::create_dir_all(&directory).map_err(save_error)?;
        let path = directory.join(format!("{}.png", appcfg::new_id("wallpaper")));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(save_error)?;
        let saved = Self(Some(path));
        let mut writer = BufWriter::new(file);
        image
            .write_to(&mut writer, ImageFormat::Png)
            .map_err(save_error)?;
        writer.flush().map_err(save_error)?;
        Ok(saved)
    }

    pub fn commit(mut self) -> PathBuf {
        self.0.take().expect("a saved picture has a path")
    }
}

impl Drop for SavedPicture {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn save_error(error: impl std::fmt::Display) -> String {
    format!("无法保存壁纸：{error}")
}

#[cfg(test)]
mod tests {
    use image::{ImageBuffer, Rgba};

    use super::*;

    #[test]
    fn export_matches_crop_of_transformed_source_and_keeps_16_bit_samples() {
        let source = DynamicImage::ImageRgba16(ImageBuffer::from_fn(11, 7, |x, y| {
            Rgba([(x * 991) as u16, (y * 997) as u16, 61_000, 60_000])
        }));
        for turns in 0..4 {
            for flip_x in [false, true] {
                for flip_y in [false, true] {
                    let transform = Transform {
                        turns,
                        flip_x,
                        flip_y,
                    };
                    let crop = Crop {
                        x: 0.26,
                        y: 0.14,
                        width: 0.57,
                        height: 0.78,
                    };
                    let mut reference = source.clone();
                    reference = match turns {
                        0 => reference,
                        1 => reference.rotate90(),
                        2 => reference.rotate180(),
                        _ => reference.rotate270(),
                    };
                    if flip_x {
                        reference = reference.fliph();
                    }
                    if flip_y {
                        reference = reference.flipv();
                    }
                    let PixelCrop {
                        x,
                        y,
                        width,
                        height,
                    } = crop.pixels(reference.dimensions());
                    assert_eq!(
                        export_image(&source, Edit { crop, transform })
                            .as_rgba16()
                            .unwrap(),
                        reference.crop_imm(x, y, width, height).as_rgba16().unwrap(),
                    );
                }
            }
        }
    }
}
