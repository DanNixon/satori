use clap::Parser;
use jiff::SignedDuration;
use miette::IntoDiagnostic;
use satori_common::OffsetTimestamp;
use satori_storage::{Provider, workflows};

/// Removes events matching specific rules.
#[derive(Debug, Clone, Parser)]
pub(crate) struct PruneEventsCommand {
    /// Number of days worth of events to keep
    #[arg(long)]
    days: i64,
}

impl PruneEventsCommand {
    pub(super) async fn execute(&self, storage: Provider) -> miette::Result<()> {
        let days = self
            .days
            .checked_mul(24)
            .expect("days range should be within limits");
        let time = OffsetTimestamp::now() - SignedDuration::from_hours(days);
        workflows::prune_events_older_than(storage, time)
            .await
            .into_diagnostic()
    }
}
