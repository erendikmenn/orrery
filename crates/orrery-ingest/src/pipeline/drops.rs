//! Logging what a request dropped (`docs/contracts/langsmith-compat.md`
//! section 2.5: dropped operations are logged and counted).
//!
//! A request may drop as many operations as it holds, and the client
//! chooses how many: one warning per dropped operation would let a single
//! request write hundreds of megabytes of log lines and bury every other
//! warning. A request therefore logs **one** warning with the number of
//! drops per reason and the first [`LOGGED_EXAMPLES`] of them (run id,
//! reason, invalid field; never a value). Every drop is still logged at
//! `debug` level, and counted per reason in
//! `orrery_ingest_rejected_operations_total`.

use std::fmt::{self, Write as _};

use orrery_core::metrics::{ReasonLabels, metrics};

use super::decode::Dropped;
use crate::counters::IngestCounters;
use crate::error::RejectReason;

/// The drops a request's warning names one by one.
pub(super) const LOGGED_EXAMPLES: usize = 10;

/// The drops of one request: counted, never kept one by one, so a
/// request's drops take no memory per drop.
#[derive(Debug, Default)]
pub(super) struct DropSummary {
    total: usize,
    by_reason: [usize; RejectReason::ALL.len()],
    examples: String,
}

impl DropSummary {
    /// Records a drop (and logs it at `debug` level).
    pub(super) fn add(&mut self, dropped: &Dropped) {
        tracing::debug!(
            run_id = dropped.run_id.map(|r| r.to_string()),
            reason = dropped.reason.as_str(),
            detail = dropped.detail.map(|d| d.to_string()),
            "dropped an operation"
        );
        self.add_many(dropped, 1);
    }

    /// Records `count` drops alike, without logging them one by one (the
    /// caller reports them otherwise, like OTLP/JSON spans its decoder
    /// could not express).
    pub(super) fn add_many(&mut self, dropped: &Dropped, count: usize) {
        if count == 0 {
            return;
        }
        let shown = self.total.min(LOGGED_EXAMPLES);
        self.total += count;
        if let Some(slot) = self.by_reason.get_mut(dropped.reason.index()) {
            *slot = slot.saturating_add(count);
        }
        for _ in shown..self.total.min(LOGGED_EXAMPLES) {
            if !self.examples.is_empty() {
                self.examples.push_str("; ");
            }
            // Writing to a String cannot fail.
            let _ = write!(self.examples, "{}", Example(dropped));
        }
    }

    /// Operations dropped.
    pub(super) const fn total(&self) -> usize {
        self.total
    }

    /// Adds the drops to `counters`, per reason.
    pub(super) fn count_into(&self, counters: &IngestCounters) {
        for (reason, count) in RejectReason::ALL.iter().zip(self.by_reason) {
            counters.rejected_n(*reason, count);
            if count > 0 {
                metrics()
                    .ingest_rejected_operations
                    .get_or_create(&ReasonLabels {
                        reason: reason.as_str(),
                    })
                    .inc_by(u64::try_from(count).unwrap_or(u64::MAX));
            }
        }
    }

    /// Logs the request's warning, if it dropped anything.
    pub(super) fn log(&self) {
        if self.total == 0 {
            return;
        }
        let mut reasons = String::new();
        for (reason, count) in RejectReason::ALL.iter().zip(self.by_reason) {
            if count == 0 {
                continue;
            }
            if !reasons.is_empty() {
                reasons.push_str(", ");
            }
            let _ = write!(reasons, "{}={count}", reason.as_str());
        }
        tracing::warn!(
            dropped = self.total,
            reasons = %reasons,
            examples = %self.examples,
            "dropped operations"
        );
    }
}

/// One drop as the warning shows it: `run_id reason (field: problem)`.
struct Example<'a>(&'a Dropped);

impl fmt::Display for Example<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.run_id {
            Some(run_id) => write!(f, "{run_id} ")?,
            None => f.write_str("- ")?,
        }
        f.write_str(self.0.reason.as_str())?;
        if let Some(detail) = self.0.detail {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use orrery_core::ids::RunId;

    use super::*;
    use crate::langsmith::op::OpError;

    /// A log writer that keeps what it is given.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn logged(level: tracing::Level, work: impl FnOnce()) -> String {
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, work);
        let bytes = captured.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_request_logs_one_warning_however_many_operations_it_drops() {
        let invalid = Dropped {
            reason: RejectReason::InvalidField,
            run_id: Some(RunId::new_v7()),
            detail: Some(OpError::new("start_time", "must be a timestamp")),
        };
        let output = logged(tracing::Level::INFO, || {
            let mut summary = DropSummary::default();
            for _ in 0..100_000 {
                summary.add(&invalid);
            }
            summary.add_many(&Dropped::new(RejectReason::InvalidJson, None), 5);
            assert_eq!(summary.total(), 100_005);
            summary.log();
        });
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 1, "{output}");
        let line = lines[0];
        assert!(line.contains("WARN"), "{line}");
        assert!(line.contains("dropped=100005"), "{line}");
        assert!(
            line.contains("invalid_json=5, invalid_field=100000"),
            "{line}"
        );
        assert_eq!(
            line.matches("(`start_time` must be a timestamp)").count(),
            10
        );
    }

    #[test]
    fn examples_cover_the_first_drops_and_nothing_is_logged_without_drops() {
        let output = logged(tracing::Level::DEBUG, || {
            let mut summary = DropSummary::default();
            summary.log();
            summary.add_many(&Dropped::new(RejectReason::InvalidJson, None), 3);
            summary.add(&Dropped::new(
                RejectReason::UnknownRun,
                Some(RunId::new_v7()),
            ));
            summary.log();
        });
        let counters = IngestCounters::default();
        let mut summary = DropSummary::default();
        summary.add_many(&Dropped::new(RejectReason::OutOfWindow, None), 7);
        summary.count_into(&counters);
        assert_eq!(counters.snapshot().rejected(RejectReason::OutOfWindow), 7);
        let warnings: Vec<&str> = output.lines().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warnings.len(), 1, "{output}");
        assert!(warnings[0].contains("- invalid_json; - invalid_json; - invalid_json; "));
        assert!(warnings[0].contains("unknown_run"));
        // Each drop is also logged at debug level.
        assert_eq!(output.matches("dropped an operation").count(), 1);
    }
}
