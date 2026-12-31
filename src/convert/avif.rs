//! AVIF re-encoding of extracted comic pages via the external `avifenc` tool.
//! Ported from cbz-compress-avif-rs.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Condvar, Mutex, OnceLock};

use anyhow::{Context, Result};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, GrayImage, ImageReader};
use rayon::prelude::*;
use tempfile::NamedTempFile;
use walkdir::WalkDir;

use crate::archive;
use crate::util::{lower_ext, tool};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EncodingPreset {
    Compact,
    Balanced,
    Fast,
}

impl EncodingPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Balanced => "Balanced",
            Self::Fast => "Fast",
        }
    }

    fn speed(self, lossy_jpeg: bool) -> Option<&'static str> {
        match self {
            Self::Compact => None, // avifenc's default
            Self::Fast if lossy_jpeg => Some("10"),
            // Speed 9 can give the same large files as 10. Stay at 8
            // for line art and lossless pages even on the Fast preset.
            Self::Balanced | Self::Fast => Some("8"),
        }
    }
}

// Accept Tidy Up settings saved with the former Fast checkbox.
fn read_preset<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<EncodingPreset, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Preset(EncodingPreset),
        Fast(bool),
    }
    Ok(match serde::Deserialize::deserialize(deserializer)? {
        Saved::Preset(preset) => preset,
        Saved::Fast(true) => EncodingPreset::Fast,
        Saved::Fast(false) => EncodingPreset::Compact,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CompressOptions {
    /// Lossy quality 0–100; ignored when `lossless`.
    pub quality: u8,
    pub lossless: bool,
    #[serde(alias = "fast", deserialize_with = "read_preset")]
    pub preset: EncodingPreset,
}

impl Default for CompressOptions {
    fn default() -> Self {
        Self { quality: 80, lossless: false, preset: EncodingPreset::Balanced }
    }
}

impl CompressOptions {
    fn lossy_jpeg(self, src: &Path) -> bool {
        !self.lossless && matches!(lower_ext(src).as_str(), "jpg" | "jpeg")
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

/// Keep at least half the logical CPUs free on multicore machines.
fn worker_limit(cpus: usize) -> usize {
    (cpus / 2).clamp(1, 8)
}

/// Reserve an estimated working set per page before decoding or spawning.
/// A large spread can run alone without slowing down the rest of the book.
struct MemoryBudget {
    limit: u64,
    free: Mutex<u64>,
    ready: Condvar,
}

impl MemoryBudget {
    fn new(available_mib: u64) -> Self {
        let limit = (available_mib / 4).clamp(1, 1024);
        Self { limit, free: Mutex::new(limit), ready: Condvar::new() }
    }

    fn reserve(&self, dimensions: Option<(u32, u32)>, lossy_jpeg: bool) -> Reservation<'_> {
        // JPEGs passed directly to avifenc use less memory than pages
        // which can need a separate decode or intermediate PNG. Allow
        // 32 MiB of overhead. Unknown or oversized pages run alone.
        let mib = dimensions.map_or(self.limit, |(w, h)| {
            let pixels = u64::from(w) * u64::from(h);
            let bytes_per_pixel = if lossy_jpeg { 20 } else { 32 };
            self.limit.min(32 + pixels.saturating_mul(bytes_per_pixel).div_ceil(1 << 20))
        });
        let mut free = self.ready.wait_while(self.free.lock().unwrap(), |free| *free < mib).unwrap();
        *free -= mib;
        Reservation { budget: self, mib }
    }
}

struct Reservation<'a> {
    budget: &'a MemoryBudget,
    mib: u64,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        *self.budget.free.lock().unwrap() += self.mib;
        self.budget.ready.notify_all();
    }
}

fn available_memory_mib() -> Option<u64> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let available = info.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    Some(available.split_whitespace().next()?.parse::<u64>().ok()? / 1024)
}

/// Re-encodes every image under `dir` to AVIF in place, in parallel.
///
/// Each `avifenc` runs single-threaded since images are encoded concurrently.
/// An image is only replaced when the AVIF version is smaller; failed or
/// larger encodes keep the original. Returns the number of images replaced,
/// or an error if there were failures and nothing was. `progress` is told
/// how much is done, from 0 to 1, after each image.
pub fn encode_directory(dir: &Path, options: CompressOptions, progress: &(dyn Fn(f32) + Sync)) -> Result<usize> {
    let mut images: Vec<PathBuf> = WalkDir::new(dir)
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
    images.retain(|src| counts[&src.with_extension("avif")] == 1);
    if images.is_empty() {
        return Ok(0);
    }

    static POOL: OnceLock<Result<rayon::ThreadPool, rayon::ThreadPoolBuildError>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let workers = worker_limit(cpus).min(rayon::current_num_threads());
        rayon::ThreadPoolBuilder::new().num_threads(workers).build()
    }).as_ref().map_err(|e| anyhow::anyhow!("starting AVIF workers: {e}"))?;
    // Jobs process one comic at a time. Recheck memory between comics.
    let memory = MemoryBudget::new(available_memory_mib().unwrap_or(2048));
    // Locked while reporting, so that it only ever goes up.
    let encoded = Mutex::new(0usize);
    let results: Vec<Encoded> = pool.install(|| images
        .par_iter()
        .map(|src| {
            let result = {
                let _reservation = memory.reserve(image::image_dimensions(src).ok(), options.lossy_jpeg(src));
                encode_replacing(src, options)
            };
            let mut encoded = encoded.lock().unwrap();
            *encoded += 1;
            progress(*encoded as f32 / images.len() as f32);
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

    let (copy, grey) = match prepare_input(src, options.lossless) {
        Ok(input) => input,
        Err(e) => return Ok(Encoded::Failed(format!("{name}: {e:#}"))),
    };
    let input = copy.as_ref().map_or(src, NamedTempFile::path);

    let encoded = tempfile::Builder::new().suffix(".avif").tempfile_in(src.parent().context("missing directory")?)?;
    if let Err(e) = run_avifenc(input, encoded.path(), options, grey) {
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

/// avifenc reads JPEG and PNG directly. Decode BMP/TIFF only once, even
/// when checking for greyscale in lossless mode.
fn prepare_input(src: &Path, lossless: bool) -> Result<(Option<NamedTempFile>, bool)> {
    let native = matches!(lower_ext(src).as_str(), "jpg" | "jpeg" | "png");
    if native && !lossless {
        return Ok((None, false));
    }
    let image = match ImageReader::open(src)?.with_guessed_format()?.decode() {
        Ok(image) => image,
        // avifenc may still be able to read the original.
        Err(_) if native => return Ok((None, false)),
        Err(e) => return Err(e.into()),
    };
    let grey = lossless.then(|| grey_plane(&image)).flatten();
    if native && grey.is_none() {
        return Ok((None, false));
    }

    // This intermediate is read just once. Avoid spending CPU on deflate
    // and adaptive filtering. Keep it beside the page, where there's room.
    let file = tempfile::Builder::new().prefix(".pullbox-").suffix(".png")
        .tempfile_in(src.parent().context("missing directory")?)?;
    let mut writer = BufWriter::new(file.as_file());
    let encoder = PngEncoder::new_with_quality(&mut writer, CompressionType::Uncompressed, FilterType::NoFilter);
    if let Some(plane) = &grey {
        plane.write_with_encoder(encoder)?;
    } else {
        image.write_with_encoder(encoder)?;
    }
    writer.flush()?;
    drop(writer);
    Ok((Some(file), grey.is_some()))
}

/// A single plane for opaque, exactly grey RGB pages. Native greyscale
/// images can go straight to avifenc.
fn grey_plane(image: &DynamicImage) -> Option<GrayImage> {
    let (width, height) = (image.width(), image.height());
    let luma: Vec<u8> = match image {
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
    GrayImage::from_raw(width, height, luma)
}

/// `grey` asks for a single grey plane (YUV400). Newer avifenc picks that
/// for grey PNGs by itself, but older ones, as in the AppImage, may not.
fn run_avifenc(src: &Path, dst: &Path, options: CompressOptions, grey: bool) -> Result<()> {
    let mut cmd = tool("avifenc");
    cmd.args(["-j", "1"]);
    if let Some(speed) = options.preset.speed(options.lossy_jpeg(src)) {
        cmd.args(["-s", speed]);
    }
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
    fn leaves_cpu_headroom_and_caps_large_machines() {
        assert_eq!(worker_limit(1), 1);
        assert_eq!(worker_limit(2), 1);
        assert_eq!(worker_limit(7), 3);
        assert_eq!(worker_limit(16), 8);
        assert_eq!(worker_limit(128), 8);
    }

    #[test]
    fn page_memory_is_bounded_and_returned_after_use() {
        let budget = MemoryBudget::new(1024);
        assert_eq!(budget.limit, 256);
        {
            let _page = budget.reserve(Some((1024, 2048)), false);
            assert_eq!(*budget.free.lock().unwrap(), 160);
            let _second = budget.reserve(Some((1024, 1024)), false);
            assert_eq!(*budget.free.lock().unwrap(), 96);
        }
        assert_eq!(*budget.free.lock().unwrap(), 256);
        assert_eq!(budget.reserve(Some((1024, 2048)), true).mib, 72);
        assert_eq!(budget.reserve(None, false).mib, 256);
        assert_eq!(budget.reserve(Some((u32::MAX, u32::MAX)), false).mib, 256);
        assert_eq!(MemoryBudget::new(0).reserve(None, false).mib, 1);
        assert_eq!(MemoryBudget::new(32768).limit, 1024);
    }

    #[test]
    fn old_compression_settings_keep_quality_and_lossless() {
        let options: CompressOptions = serde_json::from_str(r#"{"quality":91,"lossless":true}"#).unwrap();
        assert_eq!(options, CompressOptions { quality: 91, lossless: true, preset: EncodingPreset::Balanced });
        for (fast, preset) in [(true, EncodingPreset::Fast), (false, EncodingPreset::Compact)] {
            let saved = serde_json::json!({"quality": 65, "fast": fast});
            let options: CompressOptions = serde_json::from_value(saved).unwrap();
            assert_eq!(options, CompressOptions { quality: 65, lossless: false, preset });
        }
    }

    #[test]
    fn encoding_presets_round_trip_without_changing_quality() {
        assert_eq!(CompressOptions::default().preset, EncodingPreset::Balanced);
        for (preset, jpeg, other) in [
            (EncodingPreset::Compact, None, None),
            (EncodingPreset::Balanced, Some("8"), Some("8")),
            (EncodingPreset::Fast, Some("10"), Some("8")),
        ] {
            let options = CompressOptions { quality: 87, lossless: false, preset };
            let saved = serde_json::to_string(&options).unwrap();
            assert_eq!(serde_json::from_str::<CompressOptions>(&saved).unwrap(), options);
            for name in ["page.jpg", "page.JPEG"] {
                let path = Path::new(name);
                assert_eq!(preset.speed(options.lossy_jpeg(path)), jpeg);
                let lossless = CompressOptions { lossless: true, ..options };
                assert_eq!(preset.speed(lossless.lossy_jpeg(path)), other);
            }
            assert_eq!(preset.speed(options.lossy_jpeg(Path::new("page.png"))), other);
        }
    }

    #[test]
    #[ignore = "needs avifenc; run with --ignored"]
    fn keeps_smaller_original_with_every_preset() {
        let dir = tempfile::tempdir().unwrap();
        let src = save(&RgbImage::new(1, 1), dir.path());
        let original = fs::read(&src).unwrap();
        for preset in [EncodingPreset::Compact, EncodingPreset::Balanced, EncodingPreset::Fast] {
            let options = CompressOptions { preset, ..Default::default() };
            assert_eq!(encode_replacing(&src, options).unwrap(), Encoded::Kept);
            assert_eq!(fs::read(&src).unwrap(), original);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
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
        let (copy, single_plane) = prepare_input(&src, true).unwrap();
        assert!(single_plane);
        let copy = copy.expect("a grey page");
        let grey = image::open(copy.path()).unwrap();
        assert!(matches!(grey, DynamicImage::ImageLuma8(_)));
        assert_eq!(grey.to_rgb8(), image::open(&src).unwrap().to_rgb8());
    }

    #[test]
    fn colour_and_transparent_pages_do_not() {
        let dir = tempfile::tempdir().unwrap();
        // One channel off by one is still colour.
        let src = save(&page(|v| Rgb([v, v, v.saturating_add(1)])), dir.path());
        assert!(prepare_input(&src, true).unwrap().0.is_none());

        let mut rgba = RgbaImage::from_pixel(10, 10, Rgba([90, 90, 90, 255]));
        rgba.put_pixel(3, 3, Rgba([90, 90, 90, 0]));
        let path = dir.path().join("002.png");
        rgba.save(&path).unwrap();
        assert!(prepare_input(&path, true).unwrap().0.is_none());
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
