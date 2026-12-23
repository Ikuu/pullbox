//! AVIF re-encoding of extracted comic pages via the external `avifenc` tool.
//! Ported from cbz-compress-avif-rs.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use anyhow::{Context, Result};
use image::{DynamicImage, GrayImage, ImageFormat, ImageReader};
use rayon::prelude::*;
use tempfile::NamedTempFile;
use walkdir::WalkDir;

use crate::archive;
use crate::util::{lower_ext, tool};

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
    let status = tool("avifenc")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("avifenc not found — install libavif (Arch: pacman -S libavif, Debian/Ubuntu: apt install libavif-bin)")?;
    anyhow::ensure!(status.success(), "avifenc is installed but doesn't run ({status}); try reinstalling libavif");
    Ok(())
}

/// What became of one image.
#[derive(Debug, PartialEq)]
enum Encoded {
    Replaced,
    /// The original is as small, or its AVIF would clash with another page.
    Kept,
    /// It couldn't be encoded, and why. The original is kept.
    Failed(String),
}

/// Re-encodes every image under `dir` to AVIF in place, in parallel.
///
/// Each `avifenc` runs single-threaded since images are encoded concurrently.
/// An image is only replaced when the AVIF version is smaller; failed or
/// larger encodes keep the original. Returns the number of images replaced,
/// or an error if there were failures and nothing was. `progress` is told
/// how much is done, from 0 to 1, after each image.
pub fn encode_directory(dir: &Path, options: CompressOptions, progress: &(dyn Fn(f32) + Sync)) -> Result<usize> {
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
    let to_encode = images.iter().filter(|src| counts[&src.with_extension("avif")] == 1).count();
    // Locked while reporting, so that it only ever goes up.
    let encoded = Mutex::new(0usize);
    let results: Vec<Encoded> = pool.install(|| images
        .par_iter()
        .filter(|src| counts[&src.with_extension("avif")] == 1)
        .map(|src| {
            let result = encode_replacing(src, options);
            let mut encoded = encoded.lock().unwrap();
            *encoded += 1;
            progress(*encoded as f32 / to_encode as f32);
            result
        })
        .collect::<Result<_>>())?;

    let replaced = results.iter().filter(|r| **r == Encoded::Replaced).count();
    let failures: Vec<&String> = results.iter().filter_map(|r| if let Encoded::Failed(e) = r { Some(e) } else { None }).collect();
    if let Some(first) = failures.first() {
        // One bad page shouldn't keep the rest from being compressed. The
        // comic still counts as uncompressed, as that page is.
        anyhow::ensure!(replaced > 0, "{} of {} pages couldn't be compressed: {first}", failures.len(), results.len());
        eprintln!("{} of {} pages couldn't be compressed: {}", failures.len(), results.len(), first);
    }
    Ok(replaced)
}

/// Encodes `src` to a sibling `.avif`, replacing it if that's smaller.
fn encode_replacing(src: &Path, options: CompressOptions) -> Result<Encoded> {
    let dst = src.with_extension("avif");
    // e.g. both `001.jpg` and `001.png` exist; don't overwrite the other page.
    if dst.exists() {
        return Ok(Encoded::Kept);
    }
    let name = src.file_name().unwrap_or_default().to_string_lossy();

    // Grey pages, such as most manga, as a single grey plane rather than
    // three identical colour ones: about half the size when lossless. Lossy
    // encodes gain almost nothing from it, so they skip the extra decode.
    let grey = if options.lossless { grey_copy(src) } else { None };
    // avifenc only reads JPEG and PNG.
    let png = if grey.is_none() && !["jpg", "jpeg", "png"].contains(&lower_ext(src).as_str()) {
        match png_copy(src) {
            Ok(copy) => Some(copy),
            Err(e) => return Ok(Encoded::Failed(format!("{name}: {e:#}"))),
        }
    } else {
        None
    };
    let input = grey.as_ref().or(png.as_ref()).map_or(src, NamedTempFile::path);

    let encoded = tempfile::Builder::new().suffix(".avif").tempfile_in(src.parent().context("missing directory")?)?;
    if let Err(e) = run_avifenc(input, encoded.path(), options, grey.is_some()) {
        return Ok(Encoded::Failed(format!("{name}: {e:#}")));
    }
    let dst_size = encoded.as_file().metadata()?.len();
    if dst_size == 0 {
        return Ok(Encoded::Failed(format!("{name}: avifenc wrote an empty file")));
    }
    if dst_size >= fs::metadata(src)?.len() {
        return Ok(Encoded::Kept);
    }
    encoded.persist_noclobber(&dst)?;
    fs::remove_file(src)?;
    Ok(Encoded::Replaced)
}

/// A PNG copy of a page in a format avifenc can't read, beside it.
fn png_copy(src: &Path) -> Result<NamedTempFile> {
    let image = ImageReader::open(src)?.with_guessed_format()?.decode()?;
    let file = temp_png(src)?;
    image.write_to(&mut BufWriter::new(file.as_file()), ImageFormat::Png)?;
    Ok(file)
}

/// A temporary file for a PNG, beside `src`: the comic being compressed is
/// unpacked where there's room for it, which may not be so of `/tmp`.
fn temp_png(src: &Path) -> std::io::Result<NamedTempFile> {
    tempfile::Builder::new().prefix(".pullbox-").suffix(".png").tempfile_in(src.parent().unwrap_or(Path::new(".")))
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
    let file = temp_png(src).ok()?;
    grey.write_to(&mut BufWriter::new(file.as_file()), ImageFormat::Png).ok()?;
    Some(file)
}

/// `grey` asks for a single grey plane (YUV400). Newer avifenc picks that
/// for grey PNGs by itself, but older ones, as in the AppImage, may not.
fn run_avifenc(src: &Path, dst: &Path, options: CompressOptions, grey: bool) -> Result<()> {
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
    let output = cmd.arg(src).arg(dst).stdin(Stdio::null()).output().context("couldn't run avifenc")?;
    if output.status.success() {
        return Ok(());
    }
    // It says what's wrong first, then that it couldn't go on.
    let messages = String::from_utf8_lossy(&output.stderr);
    match messages.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(message) => anyhow::bail!("{message}"),
        None => anyhow::bail!("avifenc failed ({})", output.status),
    }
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
        assert_eq!(encode_directory(dir.path(), CompressOptions::default(), &|_| {}).unwrap(), 0);
        for name in ["001.jpg", "001.png"] {
            assert!(dir.path().join(name).is_file());
        }
    }

    #[test]
    #[ignore = "needs avifenc; run with --ignored"]
    fn compresses_bmp_and_tiff_pages() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["001.bmp", "002.tif", "003.tiff"] {
            page(|v| Rgb([v, v / 2, 255 - v])).save(dir.path().join(name)).unwrap();
        }
        assert_eq!(encode_directory(dir.path(), CompressOptions::default(), &|_| {}).unwrap(), 3);
        let mut left: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["001.avif", "002.avif", "003.avif"]);
    }

    #[test]
    #[ignore = "needs avifenc; run with --ignored"]
    fn reports_pages_that_cannot_be_encoded() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("001.jpg"), "not a jpeg").unwrap();
        let error = encode_directory(dir.path(), CompressOptions::default(), &|_| {}).unwrap_err().to_string();
        assert!(error.contains("1 of 1 pages") && error.contains("001.jpg"), "{error}");
        // With a good page beside it, that one is still compressed.
        crate::util::write_test_page(&dir.path().join("002.jpg"), 600, 900);
        assert_eq!(encode_directory(dir.path(), CompressOptions::default(), &|_| {}).unwrap(), 1);
        assert!(dir.path().join("001.jpg").is_file());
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
        run_avifenc(&src, &rgb, lossless, false).unwrap();
        assert_eq!(encode_replacing(&src, lossless).unwrap(), Encoded::Replaced);
        let grey = dir.path().join("001.avif");

        assert_eq!(image::open(&grey).unwrap().to_rgb8(), original, "lossless means lossless");
        let (grey_size, rgb_size) = (fs::metadata(&grey).unwrap().len(), fs::metadata(&rgb).unwrap().len());
        assert!(grey_size < rgb_size * 3 / 4, "{grey_size} should be well under {rgb_size}");
    }
}
