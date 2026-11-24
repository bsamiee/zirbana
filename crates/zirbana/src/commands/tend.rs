//! `zirbana tend`, one sweep of this computer, which the timer of its host runs every 15 minutes (`DESIGN.md` section 08.5, decisions 250 to
//! 252).
//!
//! It reads no definition: it renews each expiring container that traffic renews, then removes each expiring container past its deadline, what a
//! dead session left, probe helpers older than one sweep, and own copies no job names, all under the engine's folder of user scope.

use std::error::Report;
use std::{io, thread};

use futures::{StreamExt as _, stream};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use sysexits::ExitCode;
use tokio::runtime::Builder;
use zirbana_document::Scope;
use zirbana_drivers::docker::deadline::renewed;
use zirbana_drivers::docker::reached;
use zirbana_drivers::tend::{SweepError, cleared, observed};
use zirbana_planner::access::endpoint;
use zirbana_planner::supervisor::{Own, kept};
use zirbana_planner::tend::{renewing, swept};
use zirbana_resolver::Os;

use super::session::Home;

/// What a sweep was doing when the system refused it.
#[derive(Debug, derive_more::Display)]
pub(crate) enum Step {
    #[display("read how many processors this computer holds")]
    Processors,
    #[display("start a runtime")]
    Runtime,
}

/// Each way a sweep fails, and through `sysexits::ExitCode` the status it exits with.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TendError {
    #[error("could not {step}")]
    Io { step: Step, source: io::Error },
    /// Every failure of the step of the sweep that failed.
    #[error("the sweep failed: {}", _0.iter().map(|failure| Report::new(failure).to_string()).collect::<Vec<_>>().join("; "))]
    Sweep(NEVec<SweepError>),
}

impl From<TendError> for ExitCode {
    fn from(value: TendError) -> Self {
        match value {
            TendError::Io { step: _, source } => source.into(),
            TendError::Sweep(failures) => match failures.into_nonempty_iter().next().0 {
                SweepError::Docker(_) => Self::Unavailable,
                SweepError::File(source) => source.into(),
            },
        }
    }
}

/// Sweeps this computer once at the instant it starts, with as many Docker calls and files at once as the computer has processors.
///
/// Every renewal runs first, and each record it wrote stands as the deadline in force for the sweep (decisions 226 and 228), which no failed
/// renewal lets run.
pub(crate) fn tend(Home { home }: Home) -> Result<(), TendError> {
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let (now, bound) = (Timestamp::now(), thread::available_parallelism().map_err(|source| TendError::Io { step: Step::Processors, source })?);
    let docker = reached(&endpoint(system, &kept(Scope::User, &home, Own::Folder))).map_err(|source| TendError::Sweep(SweepError::from(source).into()))?;
    let sweep = async || {
        let mut observed = observed(&docker, system, &home, bound).await?;
        let outcomes = stream::iter(renewing(&observed.containers))
            .map(async |(container, name, deadline)| {
                Ok::<_, SweepError>(renewed(&docker, &kept(Scope::User, &home, Own::Deadline { name }), container, deadline, now).await?.map(|record| (name.to_owned(), record)))
            })
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (renewals, failed) = outcomes.into_iter().fold((Vec::new(), Vec::new()), |(mut renewals, mut failed), outcome| {
            match outcome {
                Ok(renewal) => renewals.extend(renewal),
                Err(failure) => failed.push(failure),
            }
            (renewals, failed)
        });
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
        observed.deadlines.extend(renewals);
        cleared(&docker, &home, swept(&observed, now), bound).await
    };
    Builder::new_current_thread().enable_all().build().map_err(|source| TendError::Io { step: Step::Runtime, source })?.block_on(sweep()).map_err(TendError::Sweep)
}
