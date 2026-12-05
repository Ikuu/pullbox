//! Recognising pages marked as bad (scanner credits, adverts) when they turn
//! up in other comics. Pages are compared by how they look rather than by
//! their bytes, as the same credits page is often re-encoded (JPEG in one
//! comic, AVIF in another) or resized.

use std::borrow::Cow;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;

use crate::archive::{self, CbzReader};

/// Pages are shrunk to fit this square before they're fingerprinted. The
/// page editor's thumbnails are decoded at this size, so a thumbnail and
/// the full page give the same fingerprint.
pub const BASE_SIZE: u32 = 336;

/// The grey thumbnail compared, in cells a side.
const GRID: usize = 17;

/// Pages whose fingerprints differ in at most this many of their 512 bits
/// look the same. Measured on a real library: the same credits page saved
/// as JPEG and as AVIF differs by 0–1 bits, and shrunk to 60% and saved as
/// a poor JPEG by up to 17. Different pages differ by 100 or more, except
/// two recap pages laid out the same with different text, at 50.
pub const MAX_DISTANCE: u32 = 32;

/// How much two pages' widths over heights may differ, as a fraction.
const MAX_ASPECT_DIFFERENCE: f32 = 0.08;

/// How much two pages' average brightness may differ, out of 255.
const MAX_BRIGHTNESS_DIFFERENCE: u8 = 40;

/// The size of a bad page's picture in the list, fitted to this box.
const THUMBNAIL_WIDTH: u32 = 160;
const THUMBNAIL_HEIGHT: u32 = 240;

/// What a page looks like, small enough to compare quickly with many others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fingerprint {
    /// For a 17×17 grey thumbnail, whether each cell is darker than the one
    /// to its right (the first 256 bits) and the one below it (the rest).
    bits: [u64; 8],
    /// Width over height.
    aspect: f32,
    /// Average brightness, 0–255.
    brightness: u8,
}

impl Fingerprint {
    pub const BYTES: usize = 8 * 8 + 4 + 1;

    /// The fingerprint of a whole page. `image` may already have been shrunk
    /// to fit `BASE_SIZE`, as the page editor's thumbnails are.
    pub fn of(image: &DynamicImage) -> Self {
        let aspect = image.width().max(1) as f32 / image.height().max(1) as f32;
        let grey = shrink(image).to_luma8();
        let cells = image::imageops::resize(&grey, GRID as u32, GRID as u32, FilterType::Triangle);
        let at = |x: usize, y: usize| cells.get_pixel(x as u32, y as u32)[0];

        let mut bits = [0u64; 8];
        let mut set = |i: usize| bits[i / 64] |= 1 << (i % 64);
        for y in 0..GRID - 1 {
            for x in 0..GRID - 1 {
                let i = y * (GRID - 1) + x;
                if at(x, y) < at(x + 1, y) {
                    set(i);
                }
                if at(x, y) < at(x, y + 1) {
                    set(256 + i);
                }
            }
        }
        let total: u64 = grey.pixels().map(|p| u64::from(p[0])).sum();
        let pixels = u64::from(grey.width()) * u64::from(grey.height());
        let brightness = u8::try_from(total / pixels.max(1)).unwrap_or(u8::MAX);
        Self { bits, aspect, brightness }
    }

    /// How many bits differ.
    pub fn distance(&self, other: &Self) -> u32 {
        self.bits.iter().zip(&other.bits).map(|(a, b)| (a ^ b).count_ones()).sum()
    }

    /// Whether the two look like the same page.
    pub fn matches(&self, other: &Self) -> bool {
        (self.aspect - other.aspect).abs() <= MAX_ASPECT_DIFFERENCE * other.aspect
            && self.brightness.abs_diff(other.brightness) <= MAX_BRIGHTNESS_DIFFERENCE
            && self.distance(other) <= MAX_DISTANCE
    }

    pub fn to_bytes(self) -> [u8; Self::BYTES] {
        let mut bytes = [0u8; Self::BYTES];
        for (chunk, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(self.bits) {
            *chunk = word.to_le_bytes();
        }
        bytes[64..68].copy_from_slice(&self.aspect.to_le_bytes());
        bytes[68] = self.brightness;
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::BYTES {
            return None;
        }
        let mut bits = [0u64; 8];
        for (word, chunk) in bits.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*chunk);
        }
        let aspect = f32::from_le_bytes(bytes[64..68].try_into().ok()?);
        Some(Self { bits, aspect, brightness: bytes[68] })
    }
}

/// `image` shrunk to fit `BASE_SIZE`, if it's bigger.
pub fn shrink(image: &DynamicImage) -> Cow<'_, DynamicImage> {
    if image.width() > BASE_SIZE || image.height() > BASE_SIZE {
        Cow::Owned(image.thumbnail(BASE_SIZE, BASE_SIZE))
    } else {
        Cow::Borrowed(image)
    }
}

/// A page on the bad page list.
#[derive(Clone, Debug)]
pub struct BadPage {
    pub id: i64,
    pub fingerprint: Fingerprint,
    /// Where it was marked, e.g. "Saga 001.cbz, page 24".
    pub label: String,
    /// A small JPEG of the page.
    pub thumbnail: Vec<u8>,
}

/// A page about to be added to the bad page list.
pub struct NewBadPage {
    pub fingerprint: Fingerprint,
    pub label: String,
    pub thumbnail: Vec<u8>,
}

impl NewBadPage {
    /// Fingerprints a page of `comic` from its bytes.
    pub fn from_page(bytes: &[u8], comic: &Path, number: usize) -> Result<Self> {
        let image = image::load_from_memory(bytes).context("the page can't be read as an image")?;
        let mut thumbnail = Vec::new();
        let small = image.thumbnail(THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT).to_rgb8();
        JpegEncoder::new_with_quality(Cursor::new(&mut thumbnail), 85).encode_image(&small)?;
        let comic = comic.file_name().unwrap_or_default().to_string_lossy();
        Ok(Self { fingerprint: Fingerprint::of(&image), label: format!("{comic}, page {number}"), thumbnail })
    }
}

/// The bad page that `fingerprint` looks most like, if it looks like one.
pub fn best_match<'a>(known: &'a [BadPage], fingerprint: &Fingerprint) -> Option<&'a BadPage> {
    known.iter().filter(|bad| fingerprint.matches(&bad.fingerprint)).min_by_key(|bad| fingerprint.distance(&bad.fingerprint))
}

/// One page of a comic, as fingerprinted by a scan.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFingerprint {
    pub name: String,
    /// `None` if the page couldn't be read as an image.
    pub fingerprint: Option<Fingerprint>,
}

/// Fingerprints every page of a CBZ, in reading order. Returns `None` if
/// `stop` was set part way through.
pub fn fingerprint_comic(path: &Path, stop: &AtomicBool) -> Result<Option<Vec<PageFingerprint>>> {
    let names = archive::page_names(path)?;
    let mut reader = CbzReader::open(path)?;
    let mut pages = Vec::with_capacity(names.len());
    for name in names {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let image = reader.read(&name).ok().and_then(|bytes| image::load_from_memory(&bytes).ok());
        pages.push(PageFingerprint { fingerprint: image.as_ref().map(Fingerprint::of), name });
    }
    Ok(Some(pages))
}

/// Bumped when fingerprints change, so pages fingerprinted before are done again.
const CACHE_VERSION: u8 = 1;

/// A comic's page fingerprints, as stored in the library database.
pub fn encode_pages(pages: &[PageFingerprint]) -> Vec<u8> {
    let mut bytes = vec![CACHE_VERSION];
    for page in pages {
        let name = page.name.as_bytes();
        let len = u16::try_from(name.len()).unwrap_or(u16::MAX);
        bytes.extend_from_slice(&len.to_le_bytes());
        bytes.extend_from_slice(&name[..usize::from(len)]);
        match &page.fingerprint {
            Some(fingerprint) => {
                bytes.push(1);
                bytes.extend_from_slice(&fingerprint.to_bytes());
            }
            None => bytes.push(0),
        }
    }
    bytes
}

/// Reads what `encode_pages` wrote; `None` if it's from another version.
pub fn decode_pages(bytes: &[u8]) -> Option<Vec<PageFingerprint>> {
    let (&version, mut rest) = bytes.split_first()?;
    if version != CACHE_VERSION {
        return None;
    }
    let mut take = |n: usize| {
        let (taken, left) = rest.split_at_checked(n)?;
        rest = left;
        Some(taken)
    };
    let mut pages = Vec::new();
    while let Some(len) = take(2) {
        let len = usize::from(u16::from_le_bytes(len.try_into().ok()?));
        let name = String::from_utf8(take(len)?.to_vec()).ok()?;
        let fingerprint = match take(1)?[0] {
            0 => None,
            _ => Some(Fingerprint::from_bytes(take(Fingerprint::BYTES)?)?),
        };
        pages.push(PageFingerprint { name, fingerprint });
    }
    Some(pages)
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::*;

    /// A page with shapes on it that differ with `seed`.
    fn page(seed: u32, width: u32, height: u32) -> DynamicImage {
        let image = RgbImage::from_fn(width, height, |x, y| {
            let (u, v) = (x * 64 / width, y * 64 / height);
            let shade = ((u * 7 + v * 13 + seed * 31) % 17 * 15 + (u ^ v ^ seed) % 4 * 8) as u8;
            if (u / 8 + v / 8 + seed).is_multiple_of(3) { Rgb([shade, 30, 30]) } else { Rgb([250 - shade, 240, 200]) }
        });
        DynamicImage::ImageRgb8(image)
    }

    fn jpeg(image: &DynamicImage, quality: u8) -> DynamicImage {
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(&image.to_rgb8()).unwrap();
        image::load_from_memory(&bytes).unwrap()
    }

    #[test]
    fn the_same_page_matches_when_re_encoded_or_resized() {
        let original = page(1, 1200, 1800);
        let fingerprint = Fingerprint::of(&original);
        assert_eq!(fingerprint.distance(&fingerprint), 0);
        let smaller = jpeg(&original.resize(700, 1050, FilterType::Lanczos3), 60);
        assert!(Fingerprint::of(&smaller).matches(&fingerprint), "{}", Fingerprint::of(&smaller).distance(&fingerprint));
        assert!(Fingerprint::of(&original.brighten(15)).matches(&fingerprint));
    }

    #[test]
    fn a_thumbnail_has_the_same_fingerprint_as_the_page() {
        let original = page(2, 1600, 2400);
        let thumbnail = original.thumbnail(BASE_SIZE, BASE_SIZE);
        assert_eq!(Fingerprint::of(&thumbnail).bits, Fingerprint::of(&original).bits);
    }

    #[test]
    fn different_pages_dont_match() {
        let a = Fingerprint::of(&page(3, 1200, 1800));
        let b = Fingerprint::of(&page(4, 1200, 1800));
        assert!(!a.matches(&b), "{}", a.distance(&b));
        // The same picture as a double-page spread is a different page.
        let wide = Fingerprint::of(&page(3, 2400, 1800));
        assert!(!a.matches(&wide));
        // Plain pages differ in brightness, not shape.
        let black = Fingerprint::of(&DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 150, Rgb([0, 0, 0]))));
        let white = Fingerprint::of(&DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 150, Rgb([255, 255, 255]))));
        assert!(!black.matches(&white));
    }

    #[test]
    fn finds_the_closest_bad_page() {
        let bad = |id, seed| BadPage { id, fingerprint: Fingerprint::of(&page(seed, 600, 900)), label: String::new(), thumbnail: Vec::new() };
        let known = [bad(1, 5), bad(2, 6)];
        let looks_like_2 = Fingerprint::of(&jpeg(&page(6, 900, 1350), 70));
        assert_eq!(best_match(&known, &looks_like_2).map(|b| b.id), Some(2));
        assert!(best_match(&known, &Fingerprint::of(&page(7, 600, 900))).is_none());
    }

    #[test]
    fn page_fingerprints_round_trip() {
        let pages = vec![
            PageFingerprint { name: "01.jpg".into(), fingerprint: Some(Fingerprint::of(&page(8, 300, 450))) },
            PageFingerprint { name: "sub/ß.avif".into(), fingerprint: None },
        ];
        assert_eq!(decode_pages(&encode_pages(&pages)), Some(pages));
        assert_eq!(decode_pages(&encode_pages(&[])), Some(vec![]));
        assert_eq!(decode_pages(&[CACHE_VERSION + 1]), None, "from another version");
        assert_eq!(decode_pages(&[CACHE_VERSION, 9, 0, b'x']), None, "cut short");
    }
}
