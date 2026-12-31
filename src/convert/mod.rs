//! Rewriting comics as new CBZ files: CBR → CBZ conversion, AVIF
//! compression, editing pages and removing junk.
//!
//! All of them write a new CBZ beside the original, then move the original
//! to the system trash. Conversion and compression extract the archive to a
//! temporary directory first; page edits copy entries across unchanged.

mod avif;
mod progress;
mod rewrite;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub use avif::{CompressOptions, EncodingPreset, check_avifenc};
pub(crate) use progress::SavingFile;
pub use progress::{Progress, Stage};
pub use rewrite::Rewrite;

use crate::archive;
use crate::library::{FileStamp, file_stamp};
use progress::part;

pub fn version(path: &Path) -> Result<FileStamp> {
    Ok(file_stamp(&fs::metadata(path)?))
}

pub fn check_version(path: &Path, expected: FileStamp) -> Result<()> {
    anyhow::ensure!(version(path)? == expected, "comic changed on disk, reopen it before saving");
    Ok(())
}

/// Disposes of an original once its replacement is ready.
type Dispose = fn(&Path) -> Result<()>;

fn move_to_trash(path: &Path) -> Result<()> {
    trash::delete(path).context("failed to move the original to the trash")
}

/// Repacks `path` (any supported archive) as `<name>.cbz`. Returns the new path.
pub fn convert_to_cbz(path: &Path, progress: Progress) -> Result<PathBuf> {
    convert_to_cbz_with(path, move_to_trash, progress)
}

/// Re-encodes the pages of `path` as AVIF and saves it as `<name>.cbz`.
/// Returns the new path, which is unchanged if there was nothing to compress.
pub fn compress_avif(path: &Path, options: CompressOptions, progress: Progress) -> Result<PathBuf> {
    compress_avif_with(path, options, move_to_trash, progress)
}

/// Rewrites a CBZ with its pages reordered or removed, or without junk
/// files. Returns the new path.
pub fn rewrite_cbz(path: &Path, rewrite: &Rewrite, progress: Progress) -> Result<PathBuf> {
    rewrite_cbz_with(path, rewrite, move_to_trash, progress)
}

fn rewrite_cbz_with(path: &Path, rewrite: &Rewrite, dispose: Dispose, progress: Progress) -> Result<PathBuf> {
    let stamp = version(path)?;
    let pages = match &rewrite.pages {
        Some(names) => names.len(),
        None => archive::page_names(path)?.len(),
    };
    let size = fs::metadata(path)?.len();
    let saving = part(progress, Stage::Saving, 0.0, 1.0);
    replace_with(path, stamp, pages, dispose, |out| rewrite::write(path, rewrite, SavingFile::new(out, size, &saving)))
}

/// Somewhere to unpack a comic. `/tmp` is often held in memory, which a few
/// hundred megabytes of pages would fill, so on Linux it's `/var/tmp`, the
/// place for large temporary files, unless `TMPDIR` says otherwise.
fn work_dir() -> std::io::Result<tempfile::TempDir> {
    if cfg!(target_os = "linux")
        && std::env::var_os("TMPDIR").is_none()
        && let Ok(dir) = tempfile::Builder::new().prefix("pullbox-").tempdir_in("/var/tmp")
    {
        return Ok(dir);
    }
    tempfile::tempdir()
}

/// The size of everything unpacked in `dir`.
fn unpacked_size(dir: &Path) -> Result<u64> {
    walkdir::WalkDir::new(dir).into_iter().try_fold(0, |total, entry| {
        let metadata = entry?.metadata()?;
        Ok(total + if metadata.is_file() { metadata.len() } else { 0 })
    })
}

// Each stage's share of the work below is roughly how long it takes with
// the library on a network drive, where reading and saving are slowest.

fn convert_to_cbz_with(path: &Path, dispose: Dispose, progress: Progress) -> Result<PathBuf> {
    let stamp = version(path)?;
    let pages = archive::read_summary(path)?.page_count as usize;
    let work = work_dir()?;
    archive::extract_all(path, work.path(), &part(progress, Stage::Unpacking, 0.0, 0.4))?;
    let size = unpacked_size(work.path())?;
    let saving = part(progress, Stage::Saving, 0.4, 1.0);
    replace_with(path, stamp, pages, dispose, |out| archive::pack_directory(work.path(), SavingFile::new(out, size, &saving)))
}

fn compress_avif_with(path: &Path, options: CompressOptions, dispose: Dispose, progress: Progress) -> Result<PathBuf> {
    let stamp = version(path)?;
    let pages = archive::read_summary(path)?.page_count as usize;
    let work = work_dir()?;
    archive::extract_all(path, work.path(), &part(progress, Stage::Unpacking, 0.0, 0.05))?;

    if avif::encode_directory(work.path(), options, &part(progress, Stage::Compressing, 0.05, 0.95))? == 0 {
        return Ok(path.to_path_buf());
    }
    let size = unpacked_size(work.path())?;
    let saving = part(progress, Stage::Saving, 0.95, 1.0);
    replace_with(path, stamp, pages, dispose, |out| archive::pack_directory(work.path(), SavingFile::new(out, size, &saving)))
}

/// Check the replacement and source before making any visible changes.
fn replace_with(
    original: &Path,
    stamp: FileStamp,
    pages: usize,
    dispose: Dispose,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<PathBuf> {
    let target = original.with_extension("cbz");
    let parent = original.parent().context("file has no parent directory")?;
    let mut temp = tempfile::Builder::new()
        .prefix(".pullbox-")
        .suffix(".cbz")
        .tempfile_in(parent)?;
    write(temp.as_file_mut())?;
    temp.as_file().set_permissions(fs::metadata(original)?.permissions())?;

    temp.as_file().sync_all()?;
    let actual = archive::page_names(temp.path())?.len();
    anyhow::ensure!(pages > 0 && pages == actual, "expected {pages} pages, found {actual}");
    check_version(original, stamp)?;
    if target == original {
        // Keep the original at its public path until the atomic rename succeeds.
        let backup_dir = tempfile::Builder::new().prefix(".pullbox-backup-").tempdir_in(parent)?;
        let backup = backup_dir.path().join(original.file_name().context("missing filename")?);
        if fs::hard_link(original, &backup).is_err() {
            fs::copy(original, &backup)?;
            fs::File::open(&backup)?.sync_all()?;
        }
        check_version(original, stamp)?;
        temp.persist(&target)?;
        if let Err(error) = dispose(&backup) {
            if let Err(rollback) = fs::rename(&backup, original) {
                let saved = backup_dir.keep();
                anyhow::bail!("trash failed: {error:#}. Restore failed: {rollback}. Check {}", saved.display());
            }
            return Err(error.context("restored original comic"));
        }
        return Ok(target);
    }

    // Save the new file first, without replacing anything already there, so
    // the original is only disposed of once its replacement is in place.
    temp.persist_noclobber(&target).map_err(|e| match e.error.kind() {
        std::io::ErrorKind::AlreadyExists => anyhow::anyhow!("{} already exists", target.display()),
        _ => anyhow::Error::new(e.error).context(format!("failed to save {}", target.display())),
    })?;
    if let Err(e) = dispose(original) {
        // Keep one copy of the comic, not two.
        let _ = fs::remove_file(&target);
        return Err(e);
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{Format, read_summary};

    fn delete(path: &Path) -> Result<()> {
        Ok(fs::remove_file(path)?)
    }

    /// Writes a zip with real JPEG pages and a ComicInfo.xml.
    fn make_comic(path: &Path) {
        let pages = tempfile::tempdir().unwrap();
        for i in 1..=3 {
            crate::util::write_test_page(&pages.path().join(format!("{i:03}.jpg")), 600, 900);
        }
        fs::write(pages.path().join("ComicInfo.xml"), "<ComicInfo><Series>Test</Series></ComicInfo>").unwrap();
        archive::pack_directory(pages.path(), &mut fs::File::create(path).unwrap()).unwrap();
    }

    #[test]
    fn converts_mislabelled_cbr_to_cbz() {
        let dir = tempfile::tempdir().unwrap();
        let cbr = dir.path().join("Issue 1.cbr");
        make_comic(&cbr);

        let cbz = convert_to_cbz_with(&cbr, delete, &|_, _| {}).unwrap();
        assert_eq!(cbz, dir.path().join("Issue 1.cbz"));
        assert!(!cbr.exists());

        let summary = read_summary(&cbz).unwrap();
        assert_eq!(summary.format, Format::Cbz);
        assert_eq!(summary.page_count, 3);
        assert_eq!(summary.comic_info.unwrap().get("Series"), Some("Test"));
    }

    #[test]
    fn says_how_far_a_conversion_has_got() {
        let dir = tempfile::tempdir().unwrap();
        let cbr = dir.path().join("a.cbr");
        make_comic(&cbr);
        let seen = std::sync::Mutex::new(Vec::new());
        convert_to_cbz_with(&cbr, delete, &|stage, done| seen.lock().unwrap().push((stage, done))).unwrap();
        // The start, each of the four files unpacked, then saving, which is
        // over before there's any more to say about something this small.
        let expected = [(Stage::Unpacking, 0.0), (Stage::Unpacking, 0.1), (Stage::Unpacking, 0.2), (Stage::Unpacking, 0.3), (Stage::Unpacking, 0.4), (Stage::Saving, 0.4)];
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), expected.len(), "{seen:?}");
        for (seen, expected) in seen.iter().zip(&expected) {
            assert!(seen.0 == expected.0 && (seen.1 - expected.1).abs() < 0.001, "{seen:?} should be {expected:?}");
        }
    }

    #[test]
    fn refuses_to_overwrite_existing_cbz() {
        let dir = tempfile::tempdir().unwrap();
        let cbr = dir.path().join("a.cbr");
        make_comic(&cbr);
        fs::write(dir.path().join("a.cbz"), "existing").unwrap();
        assert!(convert_to_cbz_with(&cbr, delete, &|_, _| {}).is_err());
        assert!(cbr.exists(), "original must survive a failed conversion");
        assert_eq!(fs::read(dir.path().join("a.cbz")).unwrap(), b"existing");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2, "no temp files left behind");
    }

    #[test]
    fn keeps_the_original_if_it_cannot_be_disposed_of() {
        let dir = tempfile::tempdir().unwrap();
        let cbr = dir.path().join("a.cbr");
        make_comic(&cbr);
        let fail = |_: &Path| -> Result<()> { anyhow::bail!("no trash") };
        assert!(convert_to_cbz_with(&cbr, fail, &|_, _| {}).is_err());
        assert!(cbr.exists());
        assert!(!dir.path().join("a.cbz").exists(), "the new copy must be removed");
    }

    #[test]
    fn failed_trash_restores_in_place_original() {
        let dir = tempfile::tempdir().unwrap();
        let cbz = dir.path().join("a.cbz");
        make_comic(&cbz);
        let original = fs::read(&cbz).unwrap();
        let rewrite = Rewrite { pages: Some(vec!["001.jpg".into()]), remove_junk: false };
        assert!(rewrite_cbz_with(&cbz, &rewrite, |_| anyhow::bail!("no trash"), &|_, _| {}).is_err());
        assert_eq!(fs::read(&cbz).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn refuses_stale_edits_and_incomplete_archives() {
        let dir = tempfile::tempdir().unwrap();
        let cbz = dir.path().join("a.cbz");
        make_comic(&cbz);
        let stamp = version(&cbz).unwrap();
        assert!(replace_with(&cbz, stamp, 4, delete, |mut out| {
            std::io::copy(&mut fs::File::open(&cbz)?, &mut out)?;
            Ok(())
        }).is_err());
        fs::write(&cbz, "changed").unwrap();
        assert!(check_version(&cbz, stamp).is_err());
    }

    #[test]
    fn rewrites_a_cbz_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let cbz = dir.path().join("a.cbz");
        make_comic(&cbz);
        let rewrite = Rewrite { pages: Some(vec!["003.jpg".to_owned(), "001.jpg".to_owned()]), remove_junk: false };
        assert_eq!(rewrite_cbz_with(&cbz, &rewrite, delete, &|_, _| {}).unwrap(), cbz);
        assert_eq!(read_summary(&cbz).unwrap().page_count, 2);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temp files left behind");
    }

    #[test]
    #[ignore = "needs avifenc; run with --ignored"]
    fn compresses_pages_to_avif() {
        let dir = tempfile::tempdir().unwrap();
        let cbz = dir.path().join("a.cbz");
        make_comic(&cbz);
        let before = fs::metadata(&cbz).unwrap().len();

        let seen = std::sync::Mutex::new(Vec::new());
        let progress = |stage, done| seen.lock().unwrap().push((stage, done));
        let out = compress_avif_with(&cbz, CompressOptions::default(), delete, &progress).unwrap();
        let seen = seen.into_inner().unwrap();
        assert!(seen.is_sorted_by(|a, b| a.1 <= b.1), "{seen:?}");
        // The start of the stage, then each of the three pages.
        assert_eq!(seen.iter().filter(|(stage, _)| *stage == Stage::Compressing).count(), 4, "{seen:?}");
        assert_eq!(out, cbz);
        let after = fs::metadata(&cbz).unwrap().len();
        assert!(after < before, "{after} should be smaller than {before}");

        let mut zip = zip::ZipArchive::new(fs::File::open(&cbz).unwrap()).unwrap();
        let names = archive::entry_names(&zip).unwrap();
        assert!(names.iter().all(|n| !n.ends_with(".jpg")), "{names:?}");
        assert!(zip.by_name("ComicInfo.xml").is_ok());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temp files left behind");
    }
}
