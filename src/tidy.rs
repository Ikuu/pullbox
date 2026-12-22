//! Tidy Up: takes comics through the steps that tidy them, one after
//! another: convert CBRs to CBZ, look them up, fill in what Metron has,
//! check their details by hand, remove bad pages, then compress them. Which steps are taken is set in
//! Settings, and steps the comics don't need (converting comics that are
//! already CBZ) are left out. Steps that need the user (look-ups and bad
//! pages) show what they found before anything is written.
//!
//! Comics that turn up in the library are put on the To Tidy list until
//! they've been through every step. Ones a step fails for stay on it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::jobs::JobReport;
use crate::settings::TidySteps;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    ConvertToCbz,
    ComicVine,
    AniList,
    Metron,
    Details,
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
            Step::Details => "Check details",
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
            Step::Details => "Shows each comic's details as they now are, to check and edit by hand.",
            Step::BadPages => {
                "Shows every comic's pages, with those that look like ones on the bad page list marked to be removed, \
                 to check and add to."
            }
            Step::Compress => "",
        }
    }
}

/// What the comics being tidied need, which decides the steps taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Needs {
    /// Comics that aren't CBZs yet.
    pub to_convert: usize,
    /// Comics in comic folders, and in manga folders.
    pub comics: usize,
    pub manga: usize,
    /// Comics not compressed to AVIF yet.
    pub uncompressed: usize,
}

/// The steps to take, in order, for comics with these needs.
pub fn plan(settings: &TidySteps, needs: &Needs) -> Vec<Step> {
    [
        (Step::ConvertToCbz, settings.convert_to_cbz && needs.to_convert > 0),
        (Step::ComicVine, settings.look_up && needs.comics > 0),
        (Step::AniList, settings.look_up && needs.manga > 0),
        // Metron has comics, not manga.
        (Step::Metron, settings.metron && needs.comics > 0),
        (Step::Details, settings.details && needs.comics + needs.manga > 0),
        (Step::BadPages, settings.bad_pages),
        (Step::Compress, settings.compress && needs.uncompressed > 0),
    ]
    .into_iter()
    .filter_map(|(step, on)| on.then_some(step))
    .collect()
}

/// How far a step has got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepState {
    ToDo,
    Current,
    /// Done, and what it did.
    Done(String),
    /// Left out, and why.
    Skipped(String),
    /// Tidying stopped before it was done.
    NotDone,
}

/// Comics being tidied up, and how far they've got.
pub struct TidyRun {
    /// At their current paths, in the order they were picked.
    comics: Vec<PathBuf>,
    steps: Vec<Step>,
    /// What each step did, once it's done or skipped.
    results: Vec<Option<StepState>>,
    /// Index into `steps` of the step being taken; `steps.len()` before the
    /// first and once finished.
    current: usize,
    started: bool,
    stopped: bool,
    /// Comics a step failed for, and why. They're left out of later steps.
    errors: Vec<(PathBuf, String)>,
}

impl TidyRun {
    pub fn new(comics: Vec<PathBuf>, steps: Vec<Step>) -> Self {
        let current = steps.len();
        let results = vec![None; steps.len()];
        Self { comics, steps, results, current, started: false, stopped: false, errors: Vec::new() }
    }

    /// Moves on to the next step and returns it; `None` once every step is done.
    pub fn next_step(&mut self) -> Option<Step> {
        self.current = if self.started { (self.current + 1).min(self.steps.len()) } else { 0 };
        self.started = true;
        self.current_step()
    }

    pub fn current_step(&self) -> Option<Step> {
        if self.stopped { None } else { self.steps.get(self.current).copied() }
    }

    /// (number of the current step, counting from 1; how many there are).
    pub fn progress(&self) -> (usize, usize) {
        ((self.current + 1).min(self.steps.len()), self.steps.len())
    }

    /// The comics still being tidied.
    pub fn comics(&self) -> &[PathBuf] {
        &self.comics
    }

    /// Notes what the current step did.
    pub fn done(&mut self, summary: impl Into<String>) {
        self.record(StepState::Done(summary.into()));
    }

    /// Notes that the current step was left out, and why.
    pub fn skipped(&mut self, reason: impl Into<String>) {
        self.record(StepState::Skipped(reason.into()));
    }

    fn record(&mut self, state: StepState) {
        if let Some(result) = self.results.get_mut(self.current) {
            *result = Some(state);
        }
    }

    /// Follows comics the current step's job wrote to a new path, drops ones
    /// it failed for, and notes what it did.
    pub fn job_finished(&mut self, report: &JobReport) {
        let moved: HashMap<&PathBuf, &PathBuf> = report.moved.iter().map(|(from, to)| (from, to)).collect();
        for comic in &mut self.comics {
            if let Some(to) = moved.get(comic) {
                *comic = (*to).clone();
            }
        }
        let failed: HashSet<&PathBuf> = report.errors.iter().map(|(path, _)| path).collect();
        self.comics.retain(|c| !failed.contains(c));
        self.errors.extend(report.errors.iter().cloned());
        if let Some(step) = self.current_step() {
            self.done(job_summary(step, report));
        }
    }

    /// Stops part way: the steps not taken yet aren't done.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Every step, and how far it's got.
    pub fn states(&self) -> Vec<(Step, StepState)> {
        let current = self.current_step().map(|_| self.current);
        self.steps
            .iter()
            .zip(&self.results)
            .enumerate()
            .map(|(i, (step, result))| {
                let state = match result {
                    Some(state) => state.clone(),
                    None if current == Some(i) => StepState::Current,
                    None if self.stopped || (self.started && i < self.current) => StepState::NotDone,
                    None => StepState::ToDo,
                };
                (*step, state)
            })
            .collect()
    }

    /// The comics tidied up (got through every step, unless stopped), and
    /// the ones that couldn't be.
    pub fn outcome(&self) -> (&[PathBuf], &[(PathBuf, String)]) {
        (&self.comics, &self.errors)
    }
}

/// What a step's job did, e.g. "Converted 3 comics, 1 failed".
pub fn job_summary(step: Step, report: &JobReport) -> String {
    let n = count(report.succeeded);
    let mut text = match step {
        Step::ConvertToCbz => format!("Converted {n}"),
        Step::ComicVine | Step::AniList => format!("Wrote matches to {n}"),
        Step::Metron => format!("Filled in fields in {n}"),
        Step::Details => format!("Saved changes to {n}"),
        Step::BadPages => format!("Removed pages from {n}"),
        Step::Compress => {
            let mut text = format!("Compressed {n}");
            if report.bytes_before > 0 {
                let saved = report.bytes_before.saturating_sub(report.bytes_after);
                text += &format!(", saving {:.0}%", saved as f64 / report.bytes_before as f64 * 100.0);
            }
            text
        }
    };
    if !report.errors.is_empty() {
        text += &format!(", {} failed", report.errors.len());
    }
    if report.cancelled {
        text += ", then stopped";
    }
    text
}

/// "1 comic", "3 comics".
pub fn count(n: usize) -> String {
    if n == 1 { "1 comic".to_owned() } else { format!("{n} comics") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_the_steps_that_suit_the_comics() {
        let all = TidySteps::default();
        let comics = Needs { to_convert: 1, comics: 2, manga: 0, uncompressed: 2 };
        assert_eq!(
            plan(&all, &comics),
            [Step::ConvertToCbz, Step::ComicVine, Step::Metron, Step::Details, Step::BadPages, Step::Compress]
        );
        let manga = Needs { manga: 2, ..comics };
        assert_eq!(
            plan(&all, &Needs { comics: 0, ..manga }),
            [Step::ConvertToCbz, Step::AniList, Step::Details, Step::BadPages, Step::Compress]
        );
        let some = TidySteps { look_up: false, details: false, compress: false, ..TidySteps::default() };
        assert_eq!(plan(&some, &manga), [Step::ConvertToCbz, Step::Metron, Step::BadPages]);
    }

    #[test]
    fn leaves_out_steps_the_comics_dont_need() {
        let all = TidySteps::default();
        let tidy_already = Needs { to_convert: 0, comics: 2, manga: 0, uncompressed: 0 };
        assert_eq!(plan(&all, &tidy_already), [Step::ComicVine, Step::Metron, Step::Details, Step::BadPages]);
    }

    #[test]
    fn takes_each_step_in_turn() {
        let mut run = TidyRun::new(vec![PathBuf::from("/a.cbz")], vec![Step::ConvertToCbz, Step::Compress]);
        assert_eq!(run.current_step(), None);
        assert_eq!(run.states()[0].1, StepState::ToDo);
        assert_eq!(run.next_step(), Some(Step::ConvertToCbz));
        assert_eq!(run.progress(), (1, 2));
        assert_eq!(run.states()[0].1, StepState::Current);
        run.skipped("Nothing to convert");
        assert_eq!(run.next_step(), Some(Step::Compress));
        run.done("Compressed 1 comic");
        assert_eq!(run.next_step(), None);
        assert_eq!(run.next_step(), None, "stays finished");
        assert_eq!(run.progress(), (2, 2));
        assert_eq!(
            run.states(),
            [
                (Step::ConvertToCbz, StepState::Skipped("Nothing to convert".into())),
                (Step::Compress, StepState::Done("Compressed 1 comic".into()))
            ]
        );
    }

    #[test]
    fn stopping_leaves_the_rest_not_done() {
        let mut run = TidyRun::new(vec![PathBuf::from("/a.cbz")], vec![Step::ComicVine, Step::BadPages, Step::Compress]);
        run.next_step();
        run.done("Wrote matches to 1 comic");
        run.next_step();
        run.stop();
        assert_eq!(run.current_step(), None);
        let states: Vec<StepState> = run.states().into_iter().map(|(_, s)| s).collect();
        assert_eq!(states, [StepState::Done("Wrote matches to 1 comic".into()), StepState::NotDone, StepState::NotDone]);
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
        assert_eq!(run.states()[0].1, StepState::Done("Converted 1 comic, 1 failed".into()));
        let (tidied, errors) = run.outcome();
        assert_eq!(tidied.len(), 2);
        assert_eq!(errors, [(c, "damaged".to_owned())]);
    }
}
