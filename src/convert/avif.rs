//! AVIF re-encoding of extracted comic pages via the external `avifenc` tool.
//! Ported from cbz-compress-avif-rs.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};
use image::{DynamicImage, GrayImage, ImageFormat, ImageReader};
use rayon::prelude::*;
use tempfile::NamedTempFile;
use walkdir::WalkDir;

use crate::archive;
use crate::util::tool;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CompressOptions {
    /// Lossy quality 0–100; ignored when `lossless`.
    pub quality: u8,
    pub lossless: bool,
}

impl Default for CompressOptions {
    fn default() -> Self {
        Self { quality: 80, lossless: false }
    }
}

/// Fails with installation instructions if `avifenc` isn't available.
pub fn check_avifenc() -> Result<()> {
    tool("avifenc")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("avifenc not found — install libavif (Arch: pacman -S libavif, Debian/Ubuntu: apt install libavif-bin)")?;
    Ok(())
}

/// Re-encodes every image under `dir` to AVIF in place, in parallel.
///
/// Each `avifenc` runs single-threaded since images are encoded concurrently.
/// An image is only replaced when the AVIF version is smaller; failed or
/// larger encodes keep the original. Returns the number of images replaced.
pub fn encode_directory(dir: &Path, options: CompressOptions) -> Result<usize> {
    let images: Vec<PathBuf> = WalkDir::new(dir)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|e| e.file_type().is_file() && archive::is_recompressible(e.path()))
        .map(walkdir::DirEntry::into_path)
        .collect();

    // Reserve destinations before spawning workers. Keep both originals
    // when different extensions would map to the same page.
    let mut counts = std::collections::HashMap::new();
    for src in &images {
        *counts.entry(src.with_extension("avif")).or_insert(0usize) += 1;
    }
    // Each process holds a decoded page and encoder buffers.
    static POOL: std::sync::OnceLock<Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>> = std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let workers = rayon::current_num_threads().clamp(1, 4);
        rayon::ThreadPoolBuilder::new().num_threads(workers).build()
    }).as_ref().map_err(|e| anyhow::anyhow!("starting AVIF workers: {e}"))?;
    let replaced: Vec<bool> = pool.install(|| images
        .par_iter()
        .filter(|src| counts[&src.with_extension("avif")] == 1)
        .map(|src| encode_replacing(src, options))
        .collect::<Result<_>>())?;

    Ok(replaced.iter().filter(|&&r| r).count())
}

/// Encodes `src` to a sibling `.avif`. Returns whether `src` was replaced.
fn encode_replacing(src: &Path, options: CompressOptions) -> Result<bool> {
    let dst = src.with_extension("avif");
    // e.g. both `001.jpg` and `001.png` exist; don't overwrite the other page.
    if dst.exists() {
        return Ok(false);
    }

    // Grey pages, such as most manga, as a single grey plane rather than
    // three identical colour ones: about half the size when lossless. Lossy
    // encodes gain almost nothing from it, so they skip the extra decode.
    let grey = if options.lossless { grey_copy(src) } else { None };
    let input = grey.as_ref().map_or(src, NamedTempFile::path);

    let encoded = tempfile::Builder::new().suffix(".avif").tempfile_in(src.parent().context("missing directory")?)?;
    if !run_avifenc(input, encoded.path(), options, grey.is_some()) {
        return Ok(false);
    }
    let dst_size = encoded.as_file().metadata()?.len();
    if dst_size == 0 || dst_size >= fs::metadata(src)?.len() {
        return Ok(false);
    }
    encoded.persist_noclobber(&dst)?;
    fs::remove_file(src)?;
    Ok(true)
}

/// A one-channel PNG copy of `src` if every pixel in it is an opaque grey,
/// to encode as YUV400. Pages already stored as grey need no copy.
fn grey_copy(src: &Path) -> Option<NamedTempFile> {
    let image = ImageReader::open(src).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let (width, height) = (image.width(), image.height());
    let luma: Vec<u8> = match &image {
        DynamicImage::ImageRgb8(rgb) => {
            rgb.pixels().all(|p| p[0] == p[1] && p[1] == p[2]).then(|| rgb.pixels().map(|p| p[0]).collect())?
        }
        DynamicImage::ImageRgba8(rgba) => rgba
            .pixels()
            .all(|p| p[0] == p[1] && p[1] == p[2] && p[3] == u8::MAX)
            .then(|| rgba.pixels().map(|p| p[0]).collect())?,
        // Already grey, or 16-bit, where checking 8 bits would lose detail.
        _ => return None,
    };
    let grey = GrayImage::from_raw(width, height, luma)?;
    let file = tempfile::Builder::new().prefix("pullbox-grey-").suffix(".png").tempfile().ok()?;
    grey.write_to(&mut BufWriter::new(file.as_file()), ImageFormat::Png).ok()?;
    Some(file)
}

/// `grey` asks for a single grey plane (YUV400). Newer avifenc picks that
/// for grey PNGs by itself, but older ones, as in the AppImage, may not.
fn run_avifenc(src: &Path, dst: &Path, options: CompressOptions, grey: bool) -> bool {
    let mut cmd = tool("avifenc");
    cmd.args(["-j", "1"]);
    if grey {
        cmd.args(["-y", "400"]);
    }
    if options.lossless {
        cmd.arg("--lossless");
    } else {
        cmd.args(["-q", &options.quality.to_string()]);
    }
    cmd.arg(src).arg(dst).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, Rgba, RgbaImage};

    /// A page with detail in it, coloured by `colour` from its grey level.
    fn page(colour: impl Fn(u8) -> Rgb<u8>) -> RgbImage {
        RgbImage::from_fn(300, 400, |x, y| colour(((x * 7 + y * 13) % 251 + (x * y) % 5) as u8))
    }

    fn save(image: &RgbImage, dir: &Path) -> PathBuf {
        let path = dir.join("001.png");
        image.save(&path).unwrap();
        path
    }

    #[test]
    fn skips_colliding_output_names() {
        let dir = tempfile::tempdir().unwrap();
        crate::util::write_test_page(&dir.path().join("001.jpg"), 600, 900);
        image::open(dir.path().join("001.jpg")).unwrap().save(dir.path().join("001.png")).unwrap();
        assert_eq!(encode_directory(dir.path(), CompressOptions::default()).unwrap(), 0);
        for name in ["001.jpg", "001.png"] {
            assert!(dir.path().join(name).is_file());
        }
    }

    #[test]
    fn grey_pages_get_a_grey_copy() {
        let dir = tempfile::tempdir().unwrap();
        let src = save(&page(|v| Rgb([v, v, v])), dir.path());
        let copy = grey_copy(&src).expect("a grey page");
        let grey = image::open(copy.path()).unwrap();
        assert!(matches!(grey, DynamicImage::ImageLuma8(_)));
        assert_eq!(grey.to_rgb8(), image::open(&src).unwrap().to_rgb8());
    }

    #[test]
    fn colour_and_transparent_pages_do_not() {
        let dir = tempfile::tempdir().unwrap();
        // One channel off by one is still colour.
        let src = save(&page(|v| Rgb([v, v, v.saturating_add(1)])), dir.path());
        assert!(grey_copy(&src).is_none());

        let mut rgba = RgbaImage::from_pixel(10, 10, Rgba([90, 90, 90, 255]));
        rgba.put_pixel(3, 3, Rgba([90, 90, 90, 0]));
        let path = dir.path().join("002.png");
        rgba.save(&path).unwrap();
        assert!(grey_copy(&path).is_none());
    }

    #[test]
    #[ignore = "needs avifenc; run with --ignored"]
    fn lossless_grey_pages_are_exact_and_smaller() {
        let dir = tempfile::tempdir().unwrap();
        let original = page(|v| Rgb([v, v, v]));
        let src = save(&original, dir.path());
        let lossless = CompressOptions { lossless: true, ..CompressOptions::default() };

        let rgb = dir.path().join("rgb.avif");
        assert!(run_avifenc(&src, &rgb, lossless, false));
        assert!(encode_replacing(&src, lossless).unwrap(), "should replace the PNG");
        let grey = dir.path().join("001.avif");

        assert_eq!(image::open(&grey).unwrap().to_rgb8(), original, "lossless means lossless");
        let (grey_size, rgb_size) = (fs::metadata(&grey).unwrap().len(), fs::metadata(&rgb).unwrap().len());
        assert!(grey_size < rgb_size * 3 / 4, "{grey_size} should be well under {rgb_size}");
    }
}
