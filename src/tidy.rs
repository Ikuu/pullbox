//! Tidy Up: takes comics through the steps that tidy them, one after
//! another: convert CBRs to CBZ, look them up, fill in what Metron has,
//! remove bad pages, then compress them. Which steps are taken is set in
//! Settings. Steps that need the user (look-ups and bad pages) show what
//! they found before anything is written.
//!
//! Comics that turn up in the library are put on the To Tidy list until
//! they've been through every step. Ones a step fails for stay on it.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::jobs::JobReport;
use crate::settings::TidySteps;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    ConvertToCbz,
    ComicVine,
    AniList,
    Metron,
    BadPages,
    Compress,
}

impl Step {
    pub fn title(self) -> &'static str {
        match self {
            Step::ConvertToCbz => "Convert CBRs to CBZ",
            Step::ComicVine => "Look up comics on ComicVine",
            Step::AniList => "Look up manga on AniList",
            Step::Metron => "Fill empty fields from Metron",
            Step::BadPages => "Remove bad pages",
            Step::Compress => "Compress to AVIF",
        }
    }

    /// What the user is asked, if anything.
    pub fn detail(self) -> &'static str {
        match self {
            Step::ConvertToCbz => "Pages can only be removed and compressed in a CBZ.",
            Step::ComicVine | Step::AniList => "Shows the matches found, to check and fix before they're written.",
            Step::Metron => "Shows what would change, to accept or not.",
            Step::BadPages => "Shows the pages that look like ones on the bad page list, to untick any that aren't.",
            Step::Compress => "",
        }
    }
}

/// The steps to take, in order, for comics of these kinds.
pub fn plan(settings: &TidySteps, has_comics: bool, has_manga: bool) -> Vec<Step> {
    [
        (Step::ConvertToCbz, settings.convert_to_cbz),
        (Step::ComicVine, settings.look_up && has_comics),
        (Step::AniList, settings.look_up && has_manga),
        // Metron has comics, not manga.
        (Step::Metron, settings.metron && has_comics),
        (Step::BadPages, settings.bad_pages),
        (Step::Compress, settings.compress),
    ]
    .into_iter()
    .filter_map(|(step, on)| on.then_some(step))
    .collect()
}

/// Comics being tidied up, and how far they've got.
pub struct TidyRun {
    /// At their current paths, in the order they were picked.
    comics: Vec<PathBuf>,
    steps: Vec<Step>,
    /// Index into `steps` of the step being taken; `steps.len()` before the
    /// first and once finished.
    current: usize,
    /// Comics a step failed for, and why. They're left out of later steps.
    errors: Vec<(PathBuf, String)>,
}

impl TidyRun {
    pub fn new(comics: Vec<PathBuf>, steps: Vec<Step>) -> Self {
        let current = steps.len();
        Self { comics, steps, current, errors: Vec::new() }
    }

    /// Moves on to the next step and returns it; `None` once every step is done.
    pub fn next_step(&mut self) -> Option<Step> {
        self.current = if self.current >= self.steps.len() { 0 } else { self.current + 1 };
        self.current_step()
    }

    pub fn current_step(&self) -> Option<Step> {
        self.steps.get(self.current).copied()
    }

    /// (number of the current step, counting from 1; how many there are).
    pub fn progress(&self) -> (usize, usize) {
        ((self.current + 1).min(self.steps.len()), self.steps.len())
    }

    /// The comics still being tidied.
    pub fn comics(&self) -> &[PathBuf] {
        &self.comics
    }

    /// Follows comics a step's job wrote to a new path, and drops ones it
    /// failed for.
    pub fn job_finished(&mut self, report: &JobReport) {
        for (from, to) in &report.moved {
            if let Some(comic) = self.comics.iter_mut().find(|c| *c == from) {
                *comic = to.clone();
            }
        }
        let failed: HashSet<&PathBuf> = report.errors.iter().map(|(path, _)| path).collect();
        self.comics.retain(|c| !failed.contains(c));
        self.errors.extend(report.errors.iter().cloned());
    }

    /// The comics tidied up, and the ones that couldn't be.
    pub fn finish(self) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
        (self.comics, self.errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_the_steps_that_suit_the_comics() {
        let all = TidySteps::default();
        assert_eq!(
            plan(&all, true, false),
            [Step::ConvertToCbz, Step::ComicVine, Step::Metron, Step::BadPages, Step::Compress]
        );
        assert_eq!(plan(&all, false, true), [Step::ConvertToCbz, Step::AniList, Step::BadPages, Step::Compress]);
        let some = TidySteps { look_up: false, compress: false, ..TidySteps::default() };
        assert_eq!(plan(&some, true, true), [Step::ConvertToCbz, Step::Metron, Step::BadPages]);
    }

    #[test]
    fn takes_each_step_in_turn() {
        let mut run = TidyRun::new(vec![PathBuf::from("/a.cbz")], vec![Step::ConvertToCbz, Step::Compress]);
        assert_eq!(run.current_step(), None);
        assert_eq!(run.next_step(), Some(Step::ConvertToCbz));
        assert_eq!(run.progress(), (1, 2));
        assert_eq!(run.next_step(), Some(Step::Compress));
        assert_eq!(run.next_step(), None);
        assert_eq!(run.progress(), (2, 2));
    }

    #[test]
    fn follows_converted_comics_and_drops_failed_ones() {
        let (a, b, c) = (PathBuf::from("/a.cbr"), PathBuf::from("/b.cbz"), PathBuf::from("/c.cbr"));
        let mut run = TidyRun::new(vec![a.clone(), b.clone(), c.clone()], vec![Step::ConvertToCbz]);
        run.next_step();
        let report = JobReport {
            succeeded: 1,
            errors: vec![(c.clone(), "damaged".into())],
            moved: vec![(a, PathBuf::from("/a.cbz"))],
            ..JobReport::default()
        };
        run.job_finished(&report);
        assert_eq!(run.comics(), [PathBuf::from("/a.cbz"), b]);
        let (tidied, errors) = run.finish();
        assert_eq!(tidied.len(), 2);
        assert_eq!(errors, [(c, "damaged".to_owned())]);
    }
}
