//! CBR (rar) archives, read and extracted through the `unrar` command line tool.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::{Pages, cover_entry, is_comicinfo_entry};
use crate::util::tool;

/// Returns the image counts and the raw ComicInfo.xml, if any.
pub(super) fn read_summary(path: &Path) -> Result<(Pages, Option<Vec<u8>>)> {
    read_summary_of(path, &list_entries(path)?)
}

/// Like `read_summary`, for entries already listed.
pub(super) fn read_summary_of(path: &Path, entries: &[String]) -> Result<(Pages, Option<Vec<u8>>)> {
    let pages = Pages::count(entries.iter().map(String::as_str));
    let xml = match entries.iter().find(|e| is_comicinfo_entry(e)) {
        Some(name) => Some(extract_to_memory(path, name)?),
        None => None,
    };

    Ok((pages, xml))
}

pub fn read_cover(path: &Path) -> Result<Option<Vec<u8>>> {
    let entries = list_entries(path)?;
    match cover_entry(entries.iter().map(String::as_str)) {
        Some(name) => Ok(Some(extract_to_memory(path, name)?)),
        None => Ok(None),
    }
}

/// Extracts the whole archive into `dest`.
pub fn extract_all(path: &Path, dest: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    // unrar treats a trailing separator as "extract into this directory".
    let mut dest = dest.as_os_str().to_owned();
    dest.push(std::path::MAIN_SEPARATOR_STR);
    // Without -inul, which would also silence how far it's got.
    let mut child = unrar(&["x", "-o+"], path, &[&dest])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(NOT_INSTALLED)?;
    let mut stdout = child.stdout.take().context("unrar has no output")?;
    let mut stderr = child.stderr.take().context("unrar has no error output")?;
    let errors = std::thread::scope(|scope| {
        // Read alongside, as unrar would wait for ever if either filled up.
        let errors = scope.spawn(move || {
            let mut errors = Vec::new();
            let _ = stderr.read_to_end(&mut errors);
            errors
        });
        let mut percent = Percent::default();
        let mut chunk = [0; 4096];
        while let Ok(count @ 1..) = stdout.read(&mut chunk) {
            if let Some(percent) = percent.read(&chunk[..count]) {
                progress(f32::from(percent) / 100.0);
            }
        }
        errors.join().unwrap_or_default()
    });
    if !child.wait()?.success() {
        bail!("unrar failed: {}", String::from_utf8_lossy(&errors).trim());
    }
    Ok(())
}

/// Picks out the percentages in unrar's output. It writes each over the
/// last, as backspaces then e.g. ` 42%`, which a file name can't look like.
#[derive(Default)]
struct Percent {
    /// The digits since a backspace, if that's all there's been.
    digits: Option<u8>,
}

impl Percent {
    /// The last percentage in the next piece of output, if there is one.
    fn read(&mut self, output: &[u8]) -> Option<u8> {
        let mut last = None;
        for &byte in output {
            self.digits = match (byte, self.digits) {
                (b'\x08', _) => Some(0),
                (b' ', Some(0)) => Some(0),
                (b'0'..=b'9', Some(digits)) => digits.checked_mul(10).and_then(|d| d.checked_add(byte - b'0')),
                (b'%', Some(digits)) => {
                    last = Some(digits.min(100));
                    None
                }
                _ => None,
            };
        }
        last
    }
}

/// Checks every entry's checksum.
pub(super) fn test(path: &Path) -> Result<()> {
    run_unrar(&["t", "-inul"], path, &[])?;
    Ok(())
}

pub(super) fn list_entries(path: &Path) -> Result<Vec<String>> {
    let stdout = run_unrar(&["lb"], path, &[])?;
    Ok(String::from_utf8_lossy(&stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

fn extract_to_memory(path: &Path, entry: &str) -> Result<Vec<u8>> {
    run_unrar(&["p", "-inul"], path, &[OsStr::new(entry)])
}

const NOT_INSTALLED: &str = "failed to run `unrar` (is it installed?)";

/// `unrar <args> -p- -- <archive> <trailing...>`
fn unrar(args: &[&str], archive: &Path, trailing: &[&OsStr]) -> Command {
    let mut cmd = tool("unrar");
    // -p- : never prompt for a password.
    cmd.args(args).arg("-p-").arg("--").arg(archive).args(trailing);
    cmd
}

/// Runs unrar and returns its stdout.
fn run_unrar(args: &[&str], archive: &Path, trailing: &[&OsStr]) -> Result<Vec<u8>> {
    let output = unrar(args, archive, trailing).output().context(NOT_INSTALLED)?;
    if !output.status.success() {
        bail!(
            "unrar failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_percentages_from_unrar() {
        let output = b"Extracting  /tmp/50% off 001.jpg     \x08\x08\x08\x08  7%\x08\x08\x08\x08\x08  OK \n\
            Extracting  /tmp/002.jpg     \x08\x08\x08\x08 42%\x08\x08\x08\x08100%\x08\x08\x08\x08\x08  OK \nAll OK\n";
        // However it's split up, even in the middle of a number.
        for size in [1, 3, 7, 40] {
            let mut percent = Percent::default();
            let seen: Vec<u8> = output.chunks(size).filter_map(|chunk| percent.read(chunk)).collect();
            assert!([&[7, 42, 100][..], &[7, 100]].contains(&&seen[..]), "{size}: {seen:?}");
        }
    }
}
