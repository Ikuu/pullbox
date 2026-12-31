//! Confirmation dialog for AVIF compression, with encoder settings.

use std::path::PathBuf;

use egui::RichText;

use crate::convert::{CompressOptions, EncodingPreset};

pub(super) fn encoding_options(ui: &mut egui::Ui, options: &mut CompressOptions) {
    ui.horizontal(|ui| {
        ui.add_enabled(!options.lossless, egui::Slider::new(&mut options.quality, 0..=100).text("Quality"));
        ui.checkbox(&mut options.lossless, "Lossless");
    });
    ui.horizontal(|ui| {
        ui.label("Encoding");
        for (preset, hint) in [
            (EncodingPreset::Compact, "Spend more time encoding for smaller files."),
            (EncodingPreset::Balanced, "Encode faster while keeping file sizes close to Compact."),
            (EncodingPreset::Fast, "Use the fastest setting for lossy JPEGs. Files can be larger and lose more detail. Other pages use Balanced."),
        ] {
            ui.radio_value(&mut options.preset, preset, preset.label()).on_hover_text(hint);
        }
    });
}

/// Why a comic is left out of compression.
pub const ALREADY_COMPRESSED: &str =
    "Its pages are all AVIF, WebP or GIF, which aren't re-encoded: doing so would only lose quality.";

pub enum CompressOutcome {
    Start { targets: Vec<PathBuf>, options: CompressOptions },
    Cancel,
}

pub struct CompressDialog {
    targets: Vec<PathBuf>,
    /// Selected comics left out because they're already compressed.
    already_compressed: usize,
    options: CompressOptions,
}

impl CompressDialog {
    pub fn new(targets: Vec<PathBuf>, already_compressed: usize, options: CompressOptions) -> Self {
        Self { targets, already_compressed, options }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<CompressOutcome> {
        let modal = egui::Modal::new(egui::Id::new("compress_dialog")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Compress to AVIF");
            ui.label(RichText::new(format!("{} comic(s) to compress", self.targets.len())).weak());
            if self.already_compressed > 0 {
                ui.label(
                    RichText::new(format!("{} already compressed — skipped", self.already_compressed))
                        .color(ui.visuals().warn_fg_color),
                )
                .on_hover_text(ALREADY_COMPRESSED);
            }
            ui.separator();

            encoding_options(ui, &mut self.options);
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "JPEG, PNG, BMP and TIFF pages are re-encoded with avifenc; GIF and WebP \
                     are kept. Pages that wouldn't get smaller are left as they are. \
                     Lossless keeps black-and-white pages as greyscale, which helps most \
                     with PNG pages; JPEG pages are usually smaller as they are. Originals \
                     are moved to the Trash.",
                )
                .small()
                .weak(),
            );
            ui.separator();

            let mut outcome = None;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Compress").clicked() {
                    outcome = Some(CompressOutcome::Start {
                        targets: self.targets.clone(),
                        options: self.options,
                    });
                }
                if ui.button("Cancel").clicked() {
                    outcome = Some(CompressOutcome::Cancel);
                }
            });
            outcome
        });

        if modal.should_close() {
            return Some(CompressOutcome::Cancel);
        }
        modal.inner
    }
}
