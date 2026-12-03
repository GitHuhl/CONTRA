//! Wiring between front ends, formats and the engine (07-APP.md). Each piece
//! here only adapts one crate's output to another's input.

#[cfg(feature = "align")]
pub mod align;
pub mod browser;
pub mod edit;
pub mod instrument;
pub mod kinds;
pub mod mixer;
pub use contra_face::perf_view;
pub mod persist;
pub mod presets;
pub mod rack;
pub mod relink;
pub mod script;
pub mod sound;
pub mod state;
pub use contra_face as ui;
/// The picture a UVI bank shows in the browser.
pub use contra_format_uvi::cover as bank_cover;
pub mod view;

mod error {
    #![allow(clippy::disallowed_types)]

    /// Structured error returned by host instrument loading and rack operations.
    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error(transparent)]
        Format(#[from] contra_format::FormatError),
        #[error(transparent)]
        Kontakt(#[from] contra_format_kontakt::Error),
        #[error(transparent)]
        Uvi(#[from] contra_format_uvi::Error),
        #[error("part {part} is past the rack's {max}")]
        PartOutOfRange { part: usize, max: usize },
        #[error("every part is in use")]
        NoFreePart,
        #[error("multi load failed: {0}")]
        Multi(String),
        #[error("a Kontakt snapshot saves over the snapshot its part loaded")]
        NotSnapshotPart,
    }
}

pub use error::Error;

/// Adapts [`contra_protocol::LoadProgress`] to [`contra_stream::LoadObserver`]
/// so `contra-stream` stays decoupled from `contra-protocol`.
pub struct ProtocolProgress(pub std::sync::Arc<contra_protocol::LoadProgress>);

impl contra_stream::LoadObserver for ProtocolProgress {
    fn begin(&self) {
        self.0.begin();
    }
    fn set_stage(&self, stage: u8) {
        let s = match stage {
            1 => contra_protocol::LoadStage::Samples,
            2 => contra_protocol::LoadStage::Scripts,
            3 => contra_protocol::LoadStage::Interface,
            _ => contra_protocol::LoadStage::Reading,
        };
        self.0.stage(s);
    }
    fn sample_total(&self, bytes: u64) {
        self.0.sample_total(bytes);
    }
    fn samples(&self, bytes: u64) {
        self.0.samples(bytes);
    }
}
