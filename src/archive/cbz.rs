//! CBZ (zip) archives, read and written in-process.

use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::{Pages, cover_entry, is_comicinfo_entry, sorted_pages};
use crate::comicinfo;
use crate::convert::SavingFile;

/// The names of an archive's entries, folders included.
pub(crate) fn entry_names<R: Read + Seek>(archive: &ZipArchive<R>) -> zip::result::ZipResult<Vec<String>> {
    archive.file_names().map(|name| name.map(Cow::into_owned)).collect()
}

/// Returns the image counts and the raw ComicInfo.xml, if any.
pub(super) fn read_summary(path: &Path) -> Result<(Pages, Option<Vec<u8>>)> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(BufReader::new(file)).context("not a valid zip archive")?;

    let names = entry_names(&archive)?;
    let pages = Pages::count(names.iter().map(String::as_str));
    let info_entry = names.iter().find(|n| is_comicinfo_entry(n));

    let xml = match info_entry {
        Some(name) => {
            let mut xml = Vec::new();
            archive.by_name(name)?.read_to_end(&mut xml)?;
            Some(xml)
        }
        None => None,
    };

    Ok((pages, xml))
}

pub fn read_cover(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut archive = ZipArchive::new(BufReader::new(File::open(path)?)).context("not a valid zip archive")?;
    let names = entry_names(&archive)?;
    let Some(name) = cover_entry(names.iter().map(String::as_str)) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    archive.by_name(name)?.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub fn page_names(path: &Path) -> Result<Vec<String>> {
    let archive = ZipArchive::new(BufReader::new(File::open(path)?)).context("not a valid zip archive")?;
    Ok(sorted_pages(entry_names(&archive)?.iter().map(String::as_str)))
}

/// Opens a CBZ and reads entries from it one at a time.
pub struct Reader(ZipArchive<BufReader<File>>);

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        Ok(Self(ZipArchive::new(BufReader::new(file)).context("not a valid zip archive")?))
    }

    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let mut entry = self.0.by_name(name)?;
        let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
        entry.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// Extracts the whole archive into `dest`. One with links, or paths that lead
/// elsewhere (absolute, or escaping via `..`), is refused: comics have no use
/// for them, and they could have files outside `dest` read or overwritten.
pub fn extract_all(path: &Path, dest: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let mut archive = ZipArchive::new(BufReader::new(File::open(path)?)).context("not a valid zip archive")?;
    let count = archive.len();
    for i in 0..count {
        let mut entry = archive.by_index(i)?;
        let target = match entry.enclosed_name() {
            Some(name) if !entry.is_symlink() => dest.join(name),
            _ => bail!("unsafe entry in archive: {}", entry.name()?),
        };
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut File::create(&target)?)?;
        progress((i + 1) as f32 / count as f32);
    }
    Ok(())
}

/// Writes every file under `dir` into `out` as a new CBZ, sorted by path.
/// Entries are stored uncompressed: images are already compressed.
pub fn pack_directory(dir: &Path, out: impl Write + Seek) -> Result<()> {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|e| e.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .collect();
    files.sort();

    let mut writer = ZipWriter::new(BufWriter::new(out));
    let stored = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored);
    for file in &files {
        // Zip entry names always use forward slashes.
        let name = file.strip_prefix(dir)?.to_string_lossy().replace('\\', "/");
        let options = if is_comicinfo_entry(&name) {
            stored.compression_method(CompressionMethod::Deflated)
        } else {
            stored
        };
        writer.start_file(name, options)?;
        std::io::copy(&mut File::open(file)?, &mut writer)?;
    }
    writer.finish()?.flush()?;
    Ok(())
}

/// Rewrites the archive with a new ComicInfo.xml. Other entries are copied
/// without recompression, and the original is replaced atomically.
pub fn write_comic_info(path: &Path, xml: &str, progress: &dyn Fn(f32)) -> Result<()> {
    roxmltree::Document::parse(xml).context("invalid generated ComicInfo.xml")?;
    let original = File::open(path)?;
    let metadata = original.metadata()?;
    let stamp = crate::library::file_stamp(&metadata);
    let permissions = metadata.permissions();
    let mut archive = ZipArchive::new(BufReader::new(original)).context("not a valid zip archive")?;

    let dir = path.parent().context("archive has no parent directory")?;
    let mut temp = tempfile::Builder::new().prefix(".pullbox-").tempfile_in(dir)?;
    {
        let mut writer = ZipWriter::new(BufWriter::new(SavingFile::new(temp.as_file_mut(), metadata.len(), progress)));
        for i in 0..archive.len() {
            let entry = archive.by_index_raw(i)?;
            if !is_comicinfo_entry(&entry.name()?) {
                writer.raw_copy_file(entry)?;
            }
        }
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file(comicinfo::FILE_NAME, options)?;
        writer.write_all(xml.as_bytes())?;
        writer.finish()?.flush()?;
    }

    temp.as_file().set_permissions(permissions)?;
    temp.as_file().sync_all()?;
    crate::convert::check_version(path, stamp)?;
    temp.persist(path)?;
    Ok(())
}

// Unix-only: the test checks file permission bits.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn make_cbz(path: &Path, info: Option<&str>) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for name in ["001.jpg", "002.jpg"] {
            zip.start_file(name, stored).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        if let Some(info) = info {
            zip.start_file("comicinfo.xml", stored).unwrap();
            zip.write_all(info.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn write_replaces_comicinfo_and_keeps_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.cbz");
        make_cbz(&path, Some("<ComicInfo><Series>Old</Series></ComicInfo>"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_comic_info(&path, "<ComicInfo><Series>New</Series></ComicInfo>", &|_| {}).unwrap();

        let (pages, xml) = read_summary(&path).unwrap();
        assert_eq!(pages, Pages { total: 2, recompressible: 2 });
        assert!(comicinfo::decode(&xml.unwrap()).unwrap().contains("New"));

        let mut archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut page = String::new();
        archive.by_name("002.jpg").unwrap().read_to_string(&mut page).unwrap();
        assert_eq!(page, "002.jpg");
        assert_eq!(archive.len(), 3, "old ComicInfo.xml must be replaced, not duplicated");

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp files left behind");
    }

    #[test]
    fn write_adds_comicinfo_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.cbz");
        make_cbz(&path, None);
        write_comic_info(&path, "<ComicInfo><Series>Added</Series></ComicInfo>", &|_| {}).unwrap();
        assert!(comicinfo::decode(&read_summary(&path).unwrap().1.unwrap()).unwrap().contains("Added"));
    }

    #[test]
    fn unpacking_never_leaves_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (outside, dest) = (dir.path().join("outside"), dir.path().join("dest"));
        for folder in [&outside, &dest] {
            std::fs::create_dir(folder).unwrap();
        }
        let path = dir.path().join("a.cbz");
        let mut writer = ZipWriter::new(File::create(&path).unwrap());
        let options = SimpleFileOptions::default();
        writer.start_file("001.jpg", options).unwrap();
        writer.add_symlink("pages", outside.to_str().unwrap(), options).unwrap();
        writer.start_file("pages/002.jpg", options).unwrap();
        writer.finish().unwrap();

        let error = extract_all(&path, &dest, &|_| {}).unwrap_err().to_string();
        assert_eq!(error, "unsafe entry in archive: pages");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "written through a link");
        assert!(!dest.join("pages").is_symlink());
    }
}
