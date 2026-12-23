//! How far the comic being worked on has got.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Unpacking,
    Compressing,
    Saving,
}

impl Stage {
    pub fn title(self) -> &'static str {
        match self {
            Stage::Unpacking => "Unpacking",
            Stage::Compressing => "Compressing pages",
            Stage::Saving => "Saving",
        }
    }
}

/// Told what's being done and how much of the whole comic is done, from 0
/// to 1.
pub type Progress<'a> = &'a (dyn Fn(Stage, f32) + Sync);

/// Reports `stage`, itself from 0 to 1, as the part of the comic's work
/// between `from` and `to`.
pub(super) fn part(progress: Progress, stage: Stage, from: f32, to: f32) -> impl Fn(f32) + Sync {
    progress(stage, from);
    move |done: f32| progress(stage, from + (to - from) * done.clamp(0.0, 1.0))
}

/// A file being saved, which reports how much of it has reached the disk.
///
/// Writes only go as far as memory until they're flushed, so counting them
/// would race to the end and then wait: on a network drive, for longer than
/// everything before it. So it's flushed as it goes.
pub(crate) struct SavingFile<'a> {
    file: &'a mut File,
    /// How much there'll be, more or less.
    total: u64,
    written: u64,
    flushed: u64,
    progress: &'a dyn Fn(f32),
}

impl<'a> SavingFile<'a> {
    /// Flushing more often than this slows down saving to network drives.
    const FLUSH_EVERY: u64 = 32 << 20;

    pub fn new(file: &'a mut File, total: u64, progress: &'a dyn Fn(f32)) -> Self {
        Self { file, total, written: 0, flushed: 0, progress }
    }
}

impl Write for SavingFile<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.file.write(buf)?;
        self.written += count as u64;
        if self.written - self.flushed >= Self::FLUSH_EVERY {
            self.file.sync_data()?;
            self.flushed = self.written;
            (self.progress)(self.written as f32 / self.total.max(1) as f32);
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for SavingFile<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn saving_reports_what_has_been_flushed() {
        let mut file = tempfile::tempfile().unwrap();
        let seen = RefCell::new(Vec::new());
        let progress = |done| seen.borrow_mut().push(done);
        let mut saving = SavingFile::new(&mut file, 128 << 20, &progress);
        let megabyte = vec![1; 1 << 20];
        for _ in 0..72 {
            saving.write_all(&megabyte).unwrap();
        }
        assert_eq!(*seen.borrow(), [0.25, 0.5]);
        assert_eq!(file.metadata().unwrap().len(), 72 << 20);
    }
}
