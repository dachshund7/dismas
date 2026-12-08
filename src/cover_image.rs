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

use gtk::{gdk, gdk::prelude::TextureExt, glib};
use image::{
    ImageBuffer, ImageFormat, Pixel, Rgb, Rgba, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use log::warn;

use crate::cover_theme::CoverTheme;

// Larger images are refused rather than decoded; covers are usually no
// more than a few thousand pixels wide
const MAX_DIMENSIONS: (u32, u32) = (8192, 8192);
const TIMEOUT: Duration = Duration::from_secs(10);

// The quality of the covers saved as JPEG, high enough that the grid's
// covers show no artifacts
const JPEG_QUALITY: u8 = 90;

// The colors of a cover are found from at most this many of its pixels on
// each side, so that the work stays the same whatever the cover
const SAMPLE_GRID: u32 = 48;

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
                area_downscale_straight(src, width, height, stride, new_width, new_height)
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

    // The pixels of a texture made from a cover, with its transparency,
    // straight, as a cover decoded keeps it: dropped, GDK would make the
    // transparent pixels black, which the backdrop would blur in
    pub(crate) fn from_texture(texture: &gdk::Texture) -> Option<Self> {
        let width = u32::try_from(texture.width()).ok()?;
        let height = u32::try_from(texture.height()).ok()?;
        let has_alpha = texture_has_alpha(texture);
        let (format, channels) = if has_alpha {
            (gdk::MemoryFormat::R8g8b8a8, 4)
        } else {
            (gdk::MemoryFormat::R8g8b8, 3)
        };
        let mut downloader = gdk::TextureDownloader::new(texture);
        downloader.set_format(format);
        let (bytes, stride) = downloader.download_bytes();

        let row_len = width as usize * channels;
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
            has_alpha,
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
            let pixels = premultiplied(&small.pixels);
            unpremultiplied(&blur::<Rgba<u16>>(small.width, small.height, pixels)?)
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
    // a whole cover to make a small one, but for those with transparency,
    // see `premultiplied()`
    fn resized(&self, width: u32, height: u32) -> Option<Self> {
        let pixels = if self.has_alpha {
            let pixels = premultiplied(&self.pixels);
            unpremultiplied(&resize::<Rgba<u16>>(
                self.width,
                self.height,
                &pixels,
                width,
                height,
            )?)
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

    // The colors that "Match Cover Art" takes from the cover
    pub(crate) fn theme(&self) -> CoverTheme {
        CoverTheme::from_samples(&self.samples())
    }

    // The colors of the pixels on an even grid over the cover, at most
    // `SAMPLE_GRID` on each side, each read as it is: a filter, as in
    // `thumbnail`, would make up colors at the edges between others, and in
    // halftones. The transparent pixels are left out; the white ones are
    // counted apart by `cover_theme::clusters_of`, and the black ones make
    // gray groups that take no role
    pub(crate) fn samples(&self) -> Vec<[u8; 3]> {
        let bytes_per_pixel = if self.has_alpha { 4 } else { 3 };
        let (columns, rows) = (self.width.min(SAMPLE_GRID), self.height.min(SAMPLE_GRID));
        // The middle of each cell of the grid
        let middle = |i: u32, n: u32, size: u32| {
            ((2 * u64::from(i) + 1) * u64::from(size) / (2 * u64::from(n))) as usize
        };
        let mut samples = Vec::with_capacity(columns as usize * rows as usize);
        for row in 0..rows {
            let y = middle(row, rows, self.height);
            for column in 0..columns {
                let x = middle(column, columns, self.width);
                let start = (y * self.width as usize + x) * bytes_per_pixel;
                let Some(pixel) = self.pixels.get(start..start + bytes_per_pixel) else {
                    continue;
                };
                if pixel.get(3).is_some_and(|&a| a < 125) {
                    continue;
                }
                samples.push([pixel[0], pixel[1], pixel[2]]);
            }
        }
        samples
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

// Whether the pixels of a texture have transparency, by their format
fn texture_has_alpha(texture: &gdk::Texture) -> bool {
    !matches!(
        texture.format(),
        gdk::MemoryFormat::R8g8b8
            | gdk::MemoryFormat::B8g8r8
            | gdk::MemoryFormat::R16g16b16
            | gdk::MemoryFormat::R16g16b16Float
            | gdk::MemoryFormat::R32g32b32Float
            | gdk::MemoryFormat::G8
            | gdk::MemoryFormat::G16
    )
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
    let has_alpha = texture_has_alpha(&texture);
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
// they fit in a u32. Pixels with transparency are premultiplied
fn area_downscale<const C: usize>(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    new_width: u32,
    new_height: u32,
) -> Option<Vec<u8>> {
    downscale::<C>(src, (width, height, stride), new_width, new_height, false)
}

// The same for RGBA pixels with straight alpha, as glycin decodes them:
// each color is weighted by its alpha too, and then divided by the alpha
// averaged, as averaged as they are, the color of a transparent pixel,
// black for most, would darken the edges of the others
fn area_downscale_straight(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    new_width: u32,
    new_height: u32,
) -> Option<Vec<u8>> {
    downscale::<4>(src, (width, height, stride), new_width, new_height, true)
}

// See `area_downscale()`. With `straight` alpha, the colors of the first
// pass are their values times their alphas averaged, at most 255 × 255,
// which the second pass's sums keep below 2^32 as well
fn downscale<const C: usize>(
    src: &[u8],
    (width, height, stride): (u32, u32, usize),
    new_width: u32,
    new_height: u32,
    straight: bool,
) -> Option<Vec<u8>> {
    let straight = straight && C == 4;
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
                let alpha = if straight { u32::from(pixel[C - 1]) } else { 1 };
                for (i, (sum, &value)) in sums.iter_mut().zip(pixel).enumerate() {
                    let value = u32::from(value);
                    *sum += weight * if i < C - 1 { value * alpha } else { value };
                }
            }
            for (i, (out, sum)) in out.iter_mut().zip(sums).enumerate() {
                *out = if straight && i < C - 1 {
                    ((sum + (1 << 15)) >> 16) as u16
                } else {
                    ((sum + 128) >> 8) as u16
                };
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
        if straight {
            for (out, sums) in out
                .as_chunks_mut::<C>()
                .0
                .iter_mut()
                .zip(sums.as_chunks::<C>().0)
            {
                let alpha = u64::from(sums[C - 1]);
                for (out, &sum) in out.iter_mut().zip(sums) {
                    // The color times the alpha, over the alpha
                    *out = match alpha {
                        0 => 0,
                        _ => ((u64::from(sum) * 256 + alpha / 2) / alpha).min(255) as u8,
                    };
                }
                out[C - 1] = ((alpha + (1 << 23)) >> 24) as u8;
            }
        } else {
            for (out, &sum) in out.iter_mut().zip(&sums) {
                *out = ((sum + (1 << 23)) >> 24) as u8;
            }
        }
    }
    Some(pixels)
}

// RGBA pixels with straight alpha, as covers are decoded, premultiplied,
// for the filters that scale or blur them, which average the pixels as
// they are: averaged straight, the color of a transparent pixel, black for
// most, would darken the edges of the others. In 16 bits, the color times
// the alpha, and the alpha times 257, so that faint pixels keep their colors
fn premultiplied(pixels: &[u8]) -> Vec<u16> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let a = u16::from(a);
            [
                u16::from(r) * a,
                u16::from(g) * a,
                u16::from(b) * a,
                a * 257,
            ]
        })
        .collect()
}

// The pixels made with `premultiplied()`, with straight alpha again
fn unpremultiplied(pixels: &[u16]) -> Vec<u8> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| {
            let a = u32::from(a);
            let color = |c: u16| match a {
                0 => 0,
                _ => ((u32::from(c) * 257 + a / 2) / a).min(255) as u8,
            };
            [color(r), color(g), color(b), ((a + 128) / 257) as u8]
        })
        .collect()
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
    pixels: &[P::Subpixel],
    new_width: u32,
    new_height: u32,
) -> Option<Vec<P::Subpixel>>
where
    P: Pixel + 'static,
{
    let image = ImageBuffer::<P, &[P::Subpixel]>::from_raw(width, height, pixels)?;
    Some(image::imageops::resize(&image, new_width, new_height, FilterType::CatmullRom).into_raw())
}

// The edges of the blurred image take the colors of the edges of the image,
// rather than darkening
fn blur<P>(width: u32, height: u32, pixels: Vec<P::Subpixel>) -> Option<Vec<P::Subpixel>>
where
    P: Pixel + 'static,
{
    let image = ImageBuffer::<P, Vec<P::Subpixel>>::from_raw(width, height, pixels)?;
    Some(image::imageops::fast_blur(&image, BACKDROP_BLUR).into_raw())
}

#[cfg(test)]
mod tests {
    use gtk::{gdk, glib, prelude::*};

    use super::{
        CoverImage, area_downscale, area_downscale_straight, area_weights, read_thumbnail,
    };

    // The pixels are read on a grid, without the white and the
    // transparent ones
    #[test]
    fn colors_are_read_on_a_grid() {
        let (width, height) = (200, 100);
        let pixels = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                match (x < 100, y < 50) {
                    (true, true) => [255, 255, 255, 255],
                    (true, false) => [200, 0, 0, 100],
                    _ => [x as u8, y as u8, 7, 255],
                }
            })
            .collect();
        let image = CoverImage {
            width,
            height,
            has_alpha: true,
            pixels,
        };

        // The white pixels are read, the transparent ones aren't
        let samples = image.samples();
        assert_eq!(samples.len(), 48 * 48 * 3 / 4);
        assert!(
            samples
                .iter()
                .all(|&[r, _, b]| b == 255 || (r >= 100 && b == 7))
        );
        // The middle of the first cell, and of the first one on the right,
        // and of the last
        assert_eq!(samples.first(), Some(&[255, 255, 255]));
        assert_eq!(samples.get(24), Some(&[102, 1, 7]));
        assert_eq!(samples.last(), Some(&[197, 98, 7]));

        // A small cover has all its pixels read
        let small = CoverImage {
            width: 3,
            height: 2,
            has_alpha: false,
            pixels: (0..18).collect(),
        };
        assert_eq!(
            small.samples(),
            [
                [0, 1, 2],
                [3, 4, 5],
                [6, 7, 8],
                [9, 10, 11],
                [12, 13, 14],
                [15, 16, 17]
            ]
        );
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
        assert!(cover.theme().primary.is_some());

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

    // Red and transparent columns, one after the other, with straight
    // alpha, as covers are decoded
    fn red_and_transparent(size: u32) -> CoverImage {
        let image = image::RgbaImage::from_fn(size, size, |x, _| {
            if x % 2 == 0 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        CoverImage {
            width: size,
            height: size,
            has_alpha: true,
            pixels: image.into_raw(),
        }
    }

    // Whether the pixels that can be seen are red, rather than darkened by
    // the transparent ones, and some are half transparent
    fn stays_red(pixels: &[u8]) -> bool {
        let pixels = pixels.as_chunks::<4>().0;
        pixels
            .iter()
            .filter(|&&[.., a]| a > 8)
            .all(|&[r, g, b, _]| r >= 250 && g <= 5 && b <= 5)
            && pixels.iter().any(|&[.., a]| (64..192).contains(&a))
    }

    // Decoded, scaled down as a cover is read, and then as it's made into
    // a smaller one, for the rows and for the backdrop
    #[test]
    fn transparent_covers_keep_their_color() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-XXXXXX")).unwrap();
        let path = dir.join("cover.png");
        red_and_transparent(240).save_png(&path).unwrap();
        let data = glib::Bytes::from_owned(std::fs::read(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        let cover = CoverImage::decode(data, 120).unwrap();
        assert_eq!((cover.width, cover.height), (120, 120));
        assert!(
            cover
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 0, 0, 128])
        );

        let cover = red_and_transparent(240);
        let thumbnail = cover.thumbnail(100).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (100, 100));
        assert!(stays_red(&thumbnail.pixels));
        let backdrop = cover.backdrop().unwrap();
        assert!(backdrop.has_alpha);
        assert!(stays_red(&backdrop.pixels));

        // The backdrop is made from the texture the player shows, which
        // keeps the transparency
        let read = CoverImage::from_texture(&red_and_transparent(240).into_texture()).unwrap();
        assert!(read.has_alpha);
        assert_eq!(read.pixels, red_and_transparent(240).pixels);
        let backdrop = read.backdrop().unwrap();
        assert!(backdrop.has_alpha);
        assert!(stays_red(&backdrop.pixels));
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

        // With straight alpha, the colors by how much each pixel shows
        let src = [255, 0, 0, 255, 0, 0, 0, 0];
        let pixels = area_downscale_straight(&src, 2, 1, 8, 1, 1).unwrap();
        assert_eq!(pixels, [255, 0, 0, 128]);
        let src = [255, 0, 0, 255, 0, 0, 255, 64, 0, 0, 0, 0];
        let pixels = area_downscale_straight(&src, 3, 1, 12, 1, 1).unwrap();
        assert_eq!(pixels, [204, 0, 51, 106]);
        for (value, alpha) in [(37, 128), (255, 255), (200, 1), (0, 0)] {
            let src: Vec<u8> = [value, value, value, alpha].repeat(7 * 5);
            let pixels = area_downscale_straight(&src, 7, 5, 7 * 4, 3, 2).unwrap();
            let expected = if alpha == 0 {
                [0; 4]
            } else {
                [value, value, value, alpha]
            };
            assert_eq!(pixels, expected.repeat(3 * 2));
        }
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

        // The middle row goes from black to white through grays, without
        // darkening at the edges
        let row = &backdrop.pixels[16 * 64 * 3..17 * 64 * 3];
        let grays = row.chunks(3).filter(|p| p[0] > 32 && p[0] < 224).count();
        assert!(grays >= 4, "{grays} grays");
        assert!(row[0] < 16);
        assert!(row[row.len() - 1] > 240);
    }

    #[test]
    fn invalid_covers_are_not_decoded() {
        let data = glib::Bytes::from_static(b"not an image");
        assert!(CoverImage::decode(data, 384).is_none());
    }
}
