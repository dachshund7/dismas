// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The cover art of the tracks
//!
//! Covers come from the tags of the tracks, or from image files next to
//! them, so anyone could have crafted them; they are decoded with glycin,
//! which does it in a sandboxed process. Only the decoded pixels are handled
//! here, to scale the covers down, pick their colors and save them as PNG.
//!
//! Decoding waits for the sandboxed loader, so none of this should be used
//! on the main thread.
//!
//! The album grid's thumbnails are the exception (`read_thumbnail`): Dismas
//! makes them itself, from pixels decoded in the sandbox, so they're read
//! in the process, as GTK would read them.

use std::{io::Cursor, path::Path, time::Duration};

use color_thief::{ColorFormat, get_palette};
use gtk::{gdk, gdk::prelude::TextureExt, glib};
use image::{
    ImageBuffer, ImageFormat, Pixel, Rgb, Rgba, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use log::warn;

// Larger images are refused rather than decoded; covers are usually no
// more than a few thousand pixels wide
const MAX_DIMENSIONS: (u32, u32) = (8192, 8192);
const TIMEOUT: Duration = Duration::from_secs(10);

// The quality of the covers saved as JPEG, high enough that the grid's
// covers show no artifacts
const JPEG_QUALITY: u8 = 90;

// The blurred copy of the cover behind the player in fullscreen is made
// small, and scaled up to fill the screen, which smooths it further; how
// blurred it is, in pixels of the small copy
const BACKDROP_SIZE: u32 = 64;
const BACKDROP_BLUR: f32 = 4.0;

// The pixels of a decoded cover, with no padding between the rows
#[derive(Clone)]
pub(crate) struct CoverImage {
    width: u32,
    height: u32,
    has_alpha: bool,
    pixels: Vec<u8>,
}

impl CoverImage {
    // Decodes the cover, scaled down to fit in `max_size`, keeping its
    // aspect ratio; smaller covers are not scaled up
    pub(crate) fn decode(data: glib::Bytes, max_size: u32) -> Option<Self> {
        let frame = match decode_frame(data) {
            Ok(frame) => frame,
            Err(e) => {
                warn!("Unable to load cover art: {e}");
                return None;
            }
        };

        let width = frame.width();
        let height = frame.height();
        let has_alpha = frame.memory_format().has_alpha();
        let row_len = width as usize * if has_alpha { 4 } else { 3 };
        let stride = frame.stride() as usize;
        if row_len == 0 || height == 0 || stride < row_len {
            warn!("Invalid cover art: {width} x {height}, stride {stride}");
            return None;
        }

        // A cover larger than `max_size` is scaled straight from the
        // frame, row by row with its stride, as a copy of it first would
        // take as much memory again: 256 MiB for one of 8192 pixels square
        if let Some((new_width, new_height)) = size_within(width, height, max_size) {
            let src = frame.buf_slice();
            let pixels = if has_alpha {
                area_downscale::<4>(src, width, height, stride, new_width, new_height)
            } else {
                area_downscale::<3>(src, width, height, stride, new_width, new_height)
            };
            let Some(pixels) = pixels else {
                warn!("Incomplete cover art");
                return None;
            };
            return Some(CoverImage {
                width: new_width,
                height: new_height,
                has_alpha,
                pixels,
            });
        }

        let mut pixels = Vec::with_capacity(row_len * height as usize);
        for row in frame.buf_slice().chunks(stride).take(height as usize) {
            pixels.extend_from_slice(row.get(..row_len)?);
        }
        if pixels.len() != row_len * height as usize {
            warn!("Incomplete cover art");
            return None;
        }
        Some(CoverImage {
            width,
            height,
            has_alpha,
            pixels,
        })
    }

    // The pixels of a texture made from a cover, without its transparency
    pub(crate) fn from_texture(texture: &gdk::Texture) -> Option<Self> {
        let width = u32::try_from(texture.width()).ok()?;
        let height = u32::try_from(texture.height()).ok()?;
        let mut downloader = gdk::TextureDownloader::new(texture);
        downloader.set_format(gdk::MemoryFormat::R8g8b8);
        let (bytes, stride) = downloader.download_bytes();

        let row_len = width as usize * 3;
        if row_len == 0 || height == 0 || stride < row_len {
            return None;
        }
        let mut pixels = Vec::with_capacity(row_len * height as usize);
        for row in bytes.chunks(stride).take(height as usize) {
            pixels.extend_from_slice(row.get(..row_len)?);
        }
        if pixels.len() != row_len * height as usize {
            return None;
        }

        Some(CoverImage {
            width,
            height,
            has_alpha: false,
            pixels,
        })
    }

    // One of the album grid's thumbnails, to make a smaller one from it.
    // Dismas made it, from pixels decoded in the sandbox, so it's decoded
    // in the process, like `read_thumbnail`
    pub(crate) fn open_thumbnail(path: &Path) -> Option<Self> {
        let image = image::ImageReader::open(path).ok()?.decode().ok()?;
        Some(Self::from_image(image))
    }

    // A copy of the cover, scaled down to fit in `max_size`
    pub(crate) fn thumbnail(&self, max_size: u32) -> Option<Self> {
        match self.size_within(max_size) {
            Some((width, height)) => self.resized(width, height),
            None => Some(self.clone()),
        }
    }

    // A small blurred copy of the cover, to fill the screen behind the
    // player in fullscreen
    pub(crate) fn backdrop(&self) -> Option<Self> {
        let small = self.thumbnail(BACKDROP_SIZE)?;
        let pixels = if small.has_alpha {
            blur::<Rgba<u8>>(small.width, small.height, small.pixels)?
        } else {
            blur::<Rgb<u8>>(small.width, small.height, small.pixels)?
        };
        Some(CoverImage { pixels, ..small })
    }

    // The size of the cover scaled down to fit in `max_size`, if it doesn't
    fn size_within(&self, max_size: u32) -> Option<(u32, u32)> {
        size_within(self.width, self.height, max_size)
    }

    // The pixels are read where they are, as copying them first would copy
    // a whole cover to make a small one
    fn resized(&self, width: u32, height: u32) -> Option<Self> {
        let pixels = if self.has_alpha {
            resize::<Rgba<u8>>(self.width, self.height, &self.pixels, width, height)?
        } else {
            resize::<Rgb<u8>>(self.width, self.height, &self.pixels, width, height)?
        };

        Some(CoverImage {
            width,
            height,
            has_alpha: self.has_alpha,
            pixels,
        })
    }

    // The main colors of the cover, for styling the UI
    pub(crate) fn palette(&self) -> Option<Vec<gdk::RGBA>> {
        let format = if self.has_alpha {
            ColorFormat::Rgba
        } else {
            ColorFormat::Rgb
        };
        let palette = get_palette(&self.pixels, format, 5, 4).ok()?;

        Some(
            palette
                .iter()
                .map(|c| {
                    gdk::RGBA::new(
                        f32::from(c.r) / 255.0,
                        f32::from(c.g) / 255.0,
                        f32::from(c.b) / 255.0,
                        1.0,
                    )
                })
                .collect(),
        )
    }

    // How much of the cover each color of the palette covers: the share of
    // the pixels the palette was made from (the opaque ones that aren't
    // white) that are nearest to it, in RGB, where the palette was found
    pub(crate) fn shares(&self, palette: &[gdk::RGBA]) -> Vec<f32> {
        let colors: Vec<[f32; 3]> = palette
            .iter()
            .map(|c| [c.red() * 255.0, c.green() * 255.0, c.blue() * 255.0])
            .collect();
        let mut counts = vec![0_u32; colors.len()];

        let bytes_per_pixel = if self.has_alpha { 4 } else { 3 };
        for pixel in self.pixels.chunks_exact(bytes_per_pixel) {
            let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
            if pixel.get(3).is_some_and(|&a| a < 125) || (r > 250 && g > 250 && b > 250) {
                continue;
            }
            let distance = |color: &[f32; 3]| {
                (f32::from(r) - color[0]).powi(2)
                    + (f32::from(g) - color[1]).powi(2)
                    + (f32::from(b) - color[2]).powi(2)
            };
            let nearest = colors
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)));
            if let Some((i, _)) = nearest {
                counts[i] += 1;
            }
        }

        let total = counts.iter().sum::<u32>().max(1) as f32;
        counts.iter().map(|&count| count as f32 / total).collect()
    }

    // The cover encoded as PNG
    pub(crate) fn png_bytes(&self) -> Result<Vec<u8>, String> {
        let color_type = if self.has_alpha {
            image::ExtendedColorType::Rgba8
        } else {
            image::ExtendedColorType::Rgb8
        };

        let mut data = Cursor::new(Vec::new());
        image::write_buffer_with_format(
            &mut data,
            &self.pixels,
            self.width,
            self.height,
            color_type,
            ImageFormat::Png,
        )
        .map_err(|e| e.to_string())?;

        Ok(data.into_inner())
    }

    // Saves the cover as PNG; the file is written under a temporary name,
    // and renamed once it's complete, so that an interrupted write doesn't
    // leave a partial cover behind
    #[cfg(test)]
    pub(crate) fn save_png(&self, path: &Path) -> Result<(), String> {
        let data = self.png_bytes()?;
        glib::file_set_contents(path, &data).map_err(|e| e.to_string())
    }

    pub(crate) fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    // Saves the cover as JPEG, like `save_png`
    #[cfg(test)]
    pub(crate) fn save_jpeg(&self, path: &Path) -> Result<(), String> {
        let data = self.jpeg_bytes()?;
        glib::file_set_contents(path, &data).map_err(|e| e.to_string())
    }

    // The cover encoded as JPEG. A photo takes a fraction of the room it
    // takes as PNG, and of the time to read; JPEG has no transparency, so a
    // cover with some can't be encoded this way
    pub(crate) fn jpeg_bytes(&self) -> Result<Vec<u8>, String> {
        if self.has_alpha {
            return Err("JPEG can't keep the transparency of the cover".to_string());
        }

        let mut data = Vec::new();
        JpegEncoder::new_with_quality(&mut data, JPEG_QUALITY)
            .encode(
                &self.pixels,
                self.width,
                self.height,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| e.to_string())?;
        Ok(data)
    }

    fn from_image(image: image::DynamicImage) -> Self {
        let (width, height) = (image.width(), image.height());
        let has_alpha = image.color().has_alpha();
        let pixels = if has_alpha {
            image.into_rgba8().into_raw()
        } else {
            image.into_rgb8().into_raw()
        };
        CoverImage {
            width,
            height,
            has_alpha,
            pixels,
        }
    }

    pub(crate) fn into_texture(self) -> gdk::Texture {
        let (format, bytes_per_pixel) = if self.has_alpha {
            (gdk::MemoryFormat::R8g8b8a8, 4)
        } else {
            (gdk::MemoryFormat::R8g8b8, 3)
        };
        let stride = self.width as usize * bytes_per_pixel;

        gdk::MemoryTexture::new(
            self.width as i32,
            self.height as i32,
            format,
            &glib::Bytes::from_owned(self.pixels),
            stride,
        )
        .into()
    }
}

// One of the album grid's thumbnails, scaled down to `size` when it's
// larger, as when the grid shows its covers smaller than it can, or on a
// monitor with a smaller scale than another one connected: a texture of
// the whole thumbnail would take more memory than the grid has for it (at
// the smallest zoom, 730 MB rather than 435 MB in a test of 825 albums).
// Those up to a tenth larger are read as they are, which is quicker. The
// others were made from a larger cover already, so each pixel is the
// average of those it covers (`area_downscale`), which takes a fraction of
// the time of `image`'s filters: from 480 to 240 pixels, the whole read
// took 2.2 ms rather than 4.3 ms with `image`'s decoder and triangle filter
pub(crate) fn read_thumbnail(path: &Path, size: u32) -> Option<gdk::Texture> {
    let texture = gdk::Texture::from_filename(path).ok()?;
    let width = u32::try_from(texture.width()).ok()?;
    let height = u32::try_from(texture.height()).ok()?;
    if u64::from(width.max(height)) * 10 <= u64::from(size) * 11 {
        return Some(texture);
    }
    let (new_width, new_height) = size_within(width, height, size)?;

    // The PNG thumbnails have transparency, which is averaged premultiplied,
    // so that the transparent pixels don't darken the edges of the others
    let has_alpha = !matches!(
        texture.format(),
        gdk::MemoryFormat::R8g8b8
            | gdk::MemoryFormat::B8g8r8
            | gdk::MemoryFormat::R16g16b16
            | gdk::MemoryFormat::R16g16b16Float
            | gdk::MemoryFormat::R32g32b32Float
            | gdk::MemoryFormat::G8
            | gdk::MemoryFormat::G16
    );
    let (format, channels) = if has_alpha {
        (gdk::MemoryFormat::R8g8b8a8Premultiplied, 4)
    } else {
        (gdk::MemoryFormat::R8g8b8, 3)
    };
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(format);
    let (bytes, stride) = downloader.download_bytes();
    let pixels = if has_alpha {
        area_downscale::<4>(&bytes, width, height, stride, new_width, new_height)?
    } else {
        area_downscale::<3>(&bytes, width, height, stride, new_width, new_height)?
    };

    Some(
        gdk::MemoryTexture::new(
            new_width as i32,
            new_height as i32,
            format,
            &glib::Bytes::from_owned(pixels),
            new_width as usize * channels,
        )
        .into(),
    )
}

// For each pixel of a row (or column) of `dst` pixels, scaled down from
// `src`, the first of the pixels it covers, and how much of it each covers,
// in 1/65536ths that add up to exactly 65536
fn area_weights(src: u32, dst: u32) -> Vec<(usize, Vec<u32>)> {
    let (src, dst) = (u64::from(src), u64::from(dst));
    (0..dst)
        .map(|i| {
            // In units of 1/dst of a source pixel
            let (start, end) = (i * src, (i + 1) * src);
            let first = start / dst;
            let last = (end - 1) / dst;
            let mut weights: Vec<u32> = (first..=last)
                .map(|j| {
                    let overlap = end.min((j + 1) * dst) - start.max(j * dst);
                    (overlap * 65536 / src) as u32
                })
                .collect();
            // What the rounding down left out
            let sum: u32 = weights.iter().sum();
            if let Some(last) = weights.last_mut() {
                *last += 65536 - sum;
            }
            (first as usize, weights)
        })
        .collect()
}

// Scales `C`-channel pixels down, each one the average of those it covers,
// weighted by how much of each it covers, in two passes, across the rows
// and then down the columns. Each value of the first pass keeps 8 more bits
// for the second, whose sums stay below 255 × 2^24 plus the rounding, so
// they fit in a u32
fn area_downscale<const C: usize>(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    new_width: u32,
    new_height: u32,
) -> Option<Vec<u8>> {
    let row_len = width as usize * C;
    if new_width == 0
        || new_height == 0
        || new_width > width
        || new_height > height
        || stride < row_len
        || src.len() < stride * (height as usize - 1) + row_len
    {
        return None;
    }

    let n = new_width as usize * C;
    let mut across = vec![0u16; n * height as usize];
    let columns = area_weights(width, new_width);
    for (row, out) in src.chunks(stride).zip(across.chunks_exact_mut(n)) {
        for ((first, weights), out) in columns.iter().zip(out.as_chunks_mut::<C>().0) {
            let mut sums = [0u32; C];
            for (k, &weight) in weights.iter().enumerate() {
                let pixel = &row[(first + k) * C..][..C];
                for (sum, &value) in sums.iter_mut().zip(pixel) {
                    *sum += weight * u32::from(value);
                }
            }
            for (out, sum) in out.iter_mut().zip(sums) {
                *out = ((sum + 128) >> 8) as u16;
            }
        }
    }

    let mut pixels = vec![0u8; n * new_height as usize];
    let mut sums = vec![0u32; n];
    for ((first, weights), out) in area_weights(height, new_height)
        .iter()
        .zip(pixels.chunks_exact_mut(n))
    {
        sums.fill(0);
        for (k, &weight) in weights.iter().enumerate() {
            let row = &across[(first + k) * n..][..n];
            for (sum, &value) in sums.iter_mut().zip(row) {
                *sum += weight * u32::from(value);
            }
        }
        for (out, &sum) in out.iter_mut().zip(&sums) {
            *out = ((sum + (1 << 23)) >> 24) as u8;
        }
    }
    Some(pixels)
}

// The size of an image scaled down to fit in `max_size`, keeping its
// shape, if it doesn't fit already
fn size_within(width: u32, height: u32, max_size: u32) -> Option<(u32, u32)> {
    if width <= max_size && height <= max_size {
        return None;
    }
    Some(if width > height {
        (max_size, (max_size * height / width).max(1))
    } else {
        ((max_size * width / height).max(1), max_size)
    })
}

// Colors less chromatic than this, in OKLCH, look grey; a cover with only
// such colors keeps the system's accent color
const MIN_ACCENT_CHROMA: f32 = 0.04;

// How much the share of the cover counts against the chroma, in choosing
// the accent color: a color that covers a sixteenth as much of the cover as
// another has to be twice as chromatic to win over it. Tuned on the covers
// of a library with `print_palettes` (`audio/cover_cache.rs`): above 0.25,
// a main color that's nearly grey won over a vivid title
const ACCENT_SHARE_WEIGHT: f32 = 0.25;

// The color of the palette that the accent color is made from, if any isn't
// grey: the most chromatic one, with the chroma of each color counting
// less the less of the cover it covers (`shares`, from `CoverImage::shares`),
// so that a small detail, like a red streak on a purple painting, only wins
// when it's much more chromatic. The stylesheet only keeps its hue and some
// of its chroma, at a lightness that white text can be read on
pub(crate) fn accent_color(palette: &[gdk::RGBA], shares: &[f32]) -> Option<gdk::RGBA> {
    palette
        .iter()
        .zip(shares)
        .map(|(color, share)| (oklch_chroma(color), share, color))
        .filter(|(chroma, _, _)| *chroma >= MIN_ACCENT_CHROMA)
        .map(|(chroma, share, color)| (chroma * share.powf(ACCENT_SHARE_WEIGHT), color))
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, color)| *color)
}

// The chroma of an sRGB color in OKLCH: its distance from grey in OKLab
pub(crate) fn oklch_chroma(color: &gdk::RGBA) -> f32 {
    fn linear(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    let (r, g, b) = (
        linear(color.red()),
        linear(color.green()),
        linear(color.blue()),
    );

    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();

    let a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    a.hypot(b)
}

// Decodes the first frame of the image in the sandbox, as 8-bit RGB, or
// RGBA if it has transparency
fn decode_frame(data: glib::Bytes) -> Result<glycin::Frame, glycin::Error> {
    let mut loader = glycin::Loader::new_bytes(data);
    loader
        .accepted_memory_formats(
            glycin::MemoryFormatSelection::R8g8b8 | glycin::MemoryFormatSelection::R8g8b8a8,
        )
        .limits(
            glycin::Limits::default()
                .max_dimensions(MAX_DIMENSIONS)
                .timeout(TIMEOUT),
        )
        // glycin's own main loop, rather than the one of the application,
        // which could be waiting for this thread
        .main_context_selector(glycin::MainContextSelector::Managed);

    futures::executor::block_on(async move {
        let mut image = loader.load().await?;
        image.next_frame().await
    })
}

fn resize<P>(
    width: u32,
    height: u32,
    pixels: &[u8],
    new_width: u32,
    new_height: u32,
) -> Option<Vec<u8>>
where
    P: Pixel<Subpixel = u8> + 'static,
{
    let image = ImageBuffer::<P, &[u8]>::from_raw(width, height, pixels)?;
    Some(image::imageops::resize(&image, new_width, new_height, FilterType::CatmullRom).into_raw())
}

// The edges of the blurred image take the colors of the edges of the image,
// rather than darkening
fn blur<P>(width: u32, height: u32, pixels: Vec<u8>) -> Option<Vec<u8>>
where
    P: Pixel<Subpixel = u8> + 'static,
{
    let image = ImageBuffer::<P, Vec<u8>>::from_raw(width, height, pixels)?;
    Some(image::imageops::fast_blur(&image, BACKDROP_BLUR).into_raw())
}

#[cfg(test)]
mod tests {
    use gtk::{gdk, glib, prelude::*};

    use super::{
        CoverImage, accent_color, area_downscale, area_weights, oklch_chroma, read_thumbnail,
    };

    fn rgb(hex: u32) -> gdk::RGBA {
        let [_, r, g, b] = hex.to_be_bytes();
        gdk::RGBA::new(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            1.0,
        )
    }

    // The color the accent color is made from, for a palette and the share
    // of the cover of each of its colors
    fn accent(colors: &[(u32, f32)]) -> Option<u32> {
        let palette: Vec<gdk::RGBA> = colors.iter().map(|&(hex, _)| rgb(hex)).collect();
        let shares: Vec<f32> = colors.iter().map(|&(_, share)| share).collect();
        let accent = accent_color(&palette, &shares)?;
        colors
            .iter()
            .find(|&&(hex, _)| rgb(hex) == accent)
            .map(|&(hex, _)| hex)
    }

    #[test]
    fn chroma_is_measured_in_oklch() {
        assert!(oklch_chroma(&rgb(0xffffff)) < 0.001);
        assert!(oklch_chroma(&rgb(0x000000)) < 0.001);
        assert!(oklch_chroma(&rgb(0x777777)) < 0.001);
        // oklch(0.628 0.2577 29.23)
        assert!((oklch_chroma(&rgb(0xff0000)) - 0.2577).abs() < 0.001);
        // oklch(0.452 0.3132 264.05)
        assert!((oklch_chroma(&rgb(0x0000ff)) - 0.3132).abs() < 0.001);
    }

    #[test]
    fn grey_covers_have_no_accent_color() {
        assert_eq!(
            accent(&[(0x202020, 0.6), (0xd8d8d8, 0.3), (0x777779, 0.1)]),
            None
        );
        assert_eq!(accent(&[]), None);
    }

    // The palettes below are those of real covers, with their shares, as
    // `print_palettes` (`audio/cover_cache.rs`) prints them

    #[test]
    fn vivid_colors_win_over_muted_ones() {
        // Bortnyansky's Sacred Concertos, Vol. 1 (Polyansky): the main
        // color is red
        let palette = [
            (0xc83d2c, 0.589),
            (0x0f578f, 0.249),
            (0xdac8a2, 0.122),
            (0x958da4, 0.040),
        ];
        assert_eq!(accent(&palette), Some(0xc83d2c));

        // Borodin's Requiem (Geoffrey Simon): red lettering on pale green
        let palette = [
            (0xd2e0b0, 0.935),
            (0xa51736, 0.027),
            (0x6d8680, 0.035),
            (0x647464, 0.003),
        ];
        assert_eq!(accent(&palette), Some(0xa51736));
    }

    // Colors that cover little of the cover only win when they're much more
    // chromatic than the main ones
    #[test]
    fn small_details_dont_make_the_accent_color() {
        // Brahms's Requiem (Bernius): a purple painting with red streaks
        let palette = [
            (0x6e3163, 0.913),
            (0xd5cfd0, 0.045),
            (0xcf5c64, 0.006),
            (0xac84ac, 0.036),
        ];
        assert_eq!(accent(&palette), Some(0x6e3163));

        // The Krasiński Codex: teal, with a narrow strip of deep red on the
        // side, more chromatic than the teal
        let palette = [
            (0x2fa686, 0.802),
            (0xae302f, 0.101),
            (0xd3ab60, 0.058),
            (0x94d491, 0.039),
        ];
        assert_eq!(accent(&palette), Some(0x2fa686));

        // Bach's Goldberg Variations (Pietro De Maria): a grey photo with a
        // gold title, and a speck of red, which comes before the gold in
        // the palette
        let palette = [
            (0xadadad, 0.737),
            (0x1e2429, 0.095),
            (0x923e41, 0.005),
            (0x897443, 0.163),
        ];
        assert_eq!(accent(&palette), Some(0x897443));
    }

    // color-thief orders its palette by the pixels of each color times the
    // range of colors it stands for, so a small patch of many colors can
    // come before a flat background that covers most of the cover
    #[test]
    fn shares_follow_the_pixels_rather_than_the_palette() {
        let (width, height) = (100, 100);
        let pixels = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                if y < 85 {
                    // A teal background, with a little noise
                    let noise = ((x * 7 + y * 13) % 3) as u8;
                    [40 + noise, 150 + noise, 125 + noise]
                } else {
                    // A strip of many oranges and browns
                    [
                        150 + (x % 80) as u8,
                        80 + ((x * 3 + y * 5) % 70) as u8,
                        50 + ((x * 5) % 60) as u8,
                    ]
                }
            })
            .collect();
        let image = CoverImage {
            width,
            height,
            has_alpha: false,
            pixels,
        };

        // The strip comes first in the palette, and is about as chromatic
        // as the teal
        let palette = image.palette().unwrap();
        assert!(palette[0].red() > palette[0].green());

        // The teal covers most of the cover, and makes the accent color
        let shares = image.shares(&palette);
        let accent = accent_color(&palette, &shares).unwrap();
        assert!(accent.green() > accent.red());
        let teal = palette.iter().position(|color| *color == accent).unwrap();
        assert!(shares[teal] > 0.8);
        assert!((shares.iter().sum::<f32>() - 1.0).abs() < 0.001);
    }

    // A PNG with transparency, saved by us, and decoded again by the
    // glycin loaders, which have to be installed
    #[test]
    fn covers_are_decoded_and_scaled_down() {
        let (width, height) = (600, 300);
        let pixels = (0..width * height)
            .flat_map(|i| [(i % 256) as u8, 0, 255, 128])
            .collect();
        let image = CoverImage {
            width,
            height,
            has_alpha: true,
            pixels,
        };

        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-XXXXXX")).unwrap();
        let path = dir.join("cover.png");
        image.save_png(&path).unwrap();
        let data = glib::Bytes::from_owned(std::fs::read(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();

        let cover = CoverImage::decode(data, 384).unwrap();
        assert_eq!((cover.width, cover.height), (384, 192));
        assert!(cover.has_alpha);
        assert_eq!(cover.pixels.len(), 384 * 192 * 4);
        // Scaled from the decoded rows, whatever their stride
        let (pixels, rest) = cover.pixels.as_chunks::<4>();
        assert!(rest.is_empty());
        assert!(
            pixels
                .iter()
                .all(|&[_, g, b, a]| (g, b, a) == (0, 255, 128))
        );
        assert!(cover.palette().is_some());

        let texture = cover.into_texture();
        assert_eq!((texture.width(), texture.height()), (384, 192));
    }

    // The grid's covers are JPEG files, read by GTK; a cover with
    // transparency can't be one
    #[test]
    fn covers_are_saved_as_jpeg() {
        let (width, height) = (240, 160);
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|i| [(i % 256) as u8, 128, 64])
            .collect();
        let image = CoverImage {
            width,
            height,
            has_alpha: false,
            pixels: pixels.clone(),
        };

        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-XXXXXX")).unwrap();
        let path = dir.join("cover.jpg");
        image.save_jpeg(&path).unwrap();
        let texture = gdk::Texture::from_filename(&path);
        let data = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(&data[..3], &[0xff, 0xd8, 0xff]);
        let texture = texture.unwrap();
        assert_eq!((texture.width(), texture.height()), (240, 160));

        let transparent = CoverImage {
            width,
            height,
            has_alpha: true,
            pixels: pixels
                .chunks(3)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
        };
        assert!(transparent.save_jpeg(&path).is_err());
        assert!(!path.exists());
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn thumbnails_are_read_at_the_size_shown() {
        let (width, height) = (240, 160);
        let image = CoverImage {
            width,
            height,
            has_alpha: false,
            pixels: (0..width * height)
                .flat_map(|i| [(i % 256) as u8, 128, 64])
                .collect(),
        };
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-thumbnail-XXXXXX")).unwrap();
        let path = dir.join("album-240.jpg");
        image.save_jpeg(&path).unwrap();

        let size = |max| {
            let texture = read_thumbnail(&path, max).unwrap();
            (texture.width(), texture.height())
        };
        // Scaled down, keeping its shape
        assert_eq!(size(120), (120, 80));
        // A little larger than shown, or smaller, it's read as it is
        assert_eq!(size(220), (240, 160));
        assert_eq!(size(480), (240, 160));

        assert!(read_thumbnail(&dir.join("missing.jpg"), 120).is_none());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    // A thumbnail with transparency, scaled down: its color stays as it
    // was where it's half transparent, rather than darkening
    #[test]
    fn transparent_thumbnails_keep_their_color() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-thumbnail-XXXXXX")).unwrap();
        let path = dir.join("album-240-alpha.png");
        // Red and transparent columns, one after the other
        let image = image::RgbaImage::from_fn(240, 240, |x, _| {
            if x % 2 == 0 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        image.save(&path).unwrap();

        let texture = read_thumbnail(&path, 120).unwrap();
        assert_eq!((texture.width(), texture.height()), (120, 120));
        let mut downloader = gdk::TextureDownloader::new(&texture);
        downloader.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, _) = downloader.download_bytes();
        assert_eq!(&bytes[..4], &[255, 0, 0, 128]);

        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn area_weights_add_up() {
        for (src, dst) in [(640, 480), (480, 320), (480, 240), (241, 120), (7, 1)] {
            let weights = area_weights(src, dst);
            assert_eq!(weights.len(), dst as usize);
            for (first, weights) in &weights {
                assert_eq!(weights.iter().sum::<u32>(), 65536);
                assert!(first + weights.len() <= src as usize);
            }
        }
    }

    #[test]
    fn area_downscale_averages_the_pixels_covered() {
        // A uniform image stays uniform, at either end of the values
        for value in [0, 37, 255] {
            let src = vec![value; 7 * 5 * 3];
            let pixels = area_downscale::<3>(&src, 7, 5, 7 * 3, 3, 2).unwrap();
            assert_eq!(pixels, vec![value; 3 * 2 * 3]);
        }

        // Two pixels into one
        let src = [0, 0, 0, 100, 100, 100, 200, 200, 200, 50, 50, 50];
        let pixels = area_downscale::<3>(&src, 4, 1, 12, 2, 1).unwrap();
        assert_eq!(pixels, [50, 50, 50, 125, 125, 125]);

        // Nine pixels into one
        let src: Vec<u8> = (0..9).flat_map(|i| [i * 10, 0, 255]).collect();
        let pixels = area_downscale::<3>(&src, 3, 3, 9, 1, 1).unwrap();
        assert_eq!(pixels, [40, 0, 255]);

        // The padding at the end of each row isn't read
        let src = [0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 0, 0, 255, 255];
        let pixels = area_downscale::<3>(&src, 2, 2, 8, 1, 1).unwrap();
        assert_eq!(pixels, [0, 0, 0]);

        // 640 by 480 pixels into 480 by 360
        let src = vec![128; 640 * 480 * 4];
        let pixels = area_downscale::<4>(&src, 640, 480, 640 * 4, 480, 360).unwrap();
        assert_eq!(pixels.len(), 480 * 360 * 4);
        assert!(pixels.iter().all(|&value| value == 128));

        // Not scaled up, nor read past the end
        assert!(area_downscale::<3>(&src, 2, 2, 6, 3, 1).is_none());
        assert!(area_downscale::<3>(&src[..10], 2, 2, 6, 1, 1).is_none());
    }

    // A cover half black and half white, read back from its texture
    #[test]
    fn backdrops_are_small_and_blurred() {
        let (width, height) = (200, 100);
        let pixels = (0..width * height)
            .flat_map(|i| {
                if i % width < width / 2 {
                    [0; 3]
                } else {
                    [255; 3]
                }
            })
            .collect();
        let texture = CoverImage {
            width,
            height,
            has_alpha: false,
            pixels,
        }
        .into_texture();

        let cover = CoverImage::from_texture(&texture).unwrap();
        assert_eq!((cover.width, cover.height), (200, 100));
        assert_eq!(&cover.pixels[..3], &[0, 0, 0]);
        assert_eq!(&cover.pixels[cover.pixels.len() - 3..], &[255; 3]);

        let backdrop = cover.backdrop().unwrap();
        assert_eq!((backdrop.width, backdrop.height), (64, 32));
        assert_eq!(backdrop.pixels.len(), 64 * 32 * 3);

        // The middle row goes from black to white through greys, without
        // darkening at the edges
        let row = &backdrop.pixels[16 * 64 * 3..17 * 64 * 3];
        let greys = row.chunks(3).filter(|p| p[0] > 32 && p[0] < 224).count();
        assert!(greys >= 4, "{greys} greys");
        assert!(row[0] < 16);
        assert!(row[row.len() - 1] > 240);
    }

    #[test]
    fn invalid_covers_are_not_decoded() {
        let data = glib::Bytes::from_static(b"not an image");
        assert!(CoverImage::decode(data, 384).is_none());
    }
}
