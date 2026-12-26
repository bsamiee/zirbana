use core::fmt::Display;
use core::str::FromStr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_with::DeserializeFromStr;
use tokio::io::AsyncWrite;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_terminal::process::ExitStatus;

use self::access::{Connect, Exec, Logs};
use self::backups::{BackupCreate, BackupList, BackupRemove, BackupRestore, BackupTest};
use self::daemons::{Daemon, DaemonAction};
use self::databases::Reindex;
use self::development::{Config, Generate, Prune, Rebind, Up};
use self::releases::{Apply, Delivery, Destroy, Plan, Repeat, Rollback};
use self::state::{Adopt, Inspect, Move, Repair, Revisions, Settle, Share, Unlock};
use self::telemetry::{Cost, Evaluation, Metrics, Probe, Query, ReleaseImport, Retention, Thresholds};
use crate::delivery;
use crate::disclosure::Printable;
use crate::host::{Host, Run};
use crate::{Cancel, Definition, DeploymentError, Language};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod alerts;
pub mod backups;
pub mod controller;
pub mod daemons;
pub mod databases;
pub mod development;
pub mod drift;
pub mod installation;
pub mod previews;
mod progress;
pub mod queues;
pub mod releases;
mod results;
pub mod rotation;
pub mod runs;
pub mod state;
pub mod telemetry;
pub mod upkeep;
pub mod workloads;

pub use progress::{Phase, Progress};
pub use results::{CapturedStream, CapturedText, Diagnostic, Execution, Failure, Interruption, OperationResult, Position, SuggestedArguments, SuggestedCall, invoke};

// --- [VALUES] --------------------------------------------------------------------------

pub const PROGRESS_PREFIX: &str = "\u{1e}";

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Operation: clap::Args + DeserializeOwned + JsonSchema + 'static {
    type Output: Serialize + JsonSchema;

    const NAME: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
    const PROJECT: Project = Project::Required;

    fn project(&self) -> Project { Self::PROJECT }
}

#[async_trait(?Send)]
pub trait Request: Operation {
    type Item<'answer>: Serialize + JsonSchema + Display + Printable;

    const ANSWERS: Answers = Answers::Once;

    fn json(value: &Self::Item<'_>) -> serde_json::Result<String> { serde_json::to_string(value) }

    async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply<Self>) -> Result<(), DeploymentError>;
}

#[async_trait(?Send)]
pub trait Command: Operation<Output = Execution> {
    async fn execute(self, run: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError>;
}

#[derive(Debug, Clone, Copy)]
pub enum Answers {
    Once,
    Each,
    Held,
}

#[derive(Debug, Clone, Copy)]
pub enum Project {
    Required,
    Optional,
    Directory,
}

impl Project {
    pub async fn resolve(self, directory: &Path) -> Result<PathBuf, DeploymentError> {
        match self {
            Self::Required => Language::project_root(directory).await,
            Self::Optional => Language::project_at(directory).await.map(|(root, _)| root),
            Self::Directory => fs_err::tokio::canonicalize(directory).await.map_err(DeploymentError::from),
        }
    }
}

#[derive(derive_more::Debug)]
#[debug("Streams")]
pub struct Streams<'run> {
    pub stdout: &'run mut (dyn AsyncWrite + Unpin),
    pub stderr: &'run mut (dyn AsyncWrite + Unpin),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Create,
    Change,
    Replace,
    Run,
}

pub trait Visitor {
    fn request<R: Request>(&mut self);

    fn command<C: Command>(&mut self);
}

pub trait Reply<R: Request> {
    fn send(&mut self, value: &R::Item<'_>) -> Result<(), DeploymentError>;
}

impl<R: Request> dyn Reply<R> + '_ {
    pub(crate) fn send_partial<'item, F: IntoIterator<Item = DeploymentError>>(&mut self, value: R::Item<'item>, failures: impl FnOnce(R::Item<'item>) -> F) -> Result<(), DeploymentError> {
        let sent = self.send(&value).err();
        DeploymentError::all(sent.into_iter().chain(failures(value)))
    }
}

#[derive(Debug, Clone, Copy, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds")]
pub struct Moment(pub Timestamp);

impl FromStr for Moment {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse::<i64>().map_or_else(|_| text.parse(), Timestamp::from_second).map(Self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn defined<T>(run: &Run, host: &Host, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> { defined_in(run, host, None, work).await }

pub(crate) async fn defined_in<T>(run: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let definition = Definition::load(run, host).await?;
    let worked = run.within(definition.document().timeout).connected(async |lifetime| work(lifetime, &definition).await).await;
    worked.map_err(|error| definition.with_source_in(error, environment).within(environment.cloned()))
}

async fn declared<T>(lifetime: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Document) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    defined_in(lifetime, host, environment, async |run, definition| work(run, definition.document()).await).await
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! report_variants {
    ($name:ident { $($(#[$attr:meta])* $variant:ident($output:ty)),+ $(,)? } $($recorded:ident)?) => {
        #[derive(Debug, serde::Serialize, schemars::JsonSchema, derive_more::Display, derive_more::From)]
        #[serde(tag = "kind", content = "value", rename_all = "camelCase")]
        pub enum $name<'answer> {
            $($(#[$attr])* $variant(&'answer $output),)+
            $(
                #[serde(untagged)]
                #[schemars(skip)]
                $recorded(&'answer crate::runs::Rendered),
            )?
        }

        impl $name<'_> {
            pub(crate) fn json(&self) -> serde_json::Result<String> {
                match self {
                    $(Self::$variant(value) => serde_json::to_string(value),)+
                    $(Self::$recorded(value) => serde_json::to_string(&value.output.get("value")),)?
                }
            }
        }
    };
}

pub(crate) use report_variants;

macro_rules! operations {
    (
        $item:lifetime
        commands { $($command:literal $runs:ident $words:ty, $does:literal;)+ }
        requests { $($name:literal $effect:ident $arguments:ty => $answer:path, $output:ty, $about:literal $([$answers:ident])? $({$project:ident $(=> $layout:path)?})? $(<$style:ident>)?;)+ }
    ) => {
        operations!(@stated $($command $runs $words, Execution, $does;)+ $($name $effect $arguments, operations!(@output $arguments $(, $answers)?), $about $(, $project $(=> $layout)?)?;)+);

        $(#[async_trait(?Send)]
        impl Request for $arguments {
            type Item<$item> = $output;

            $(const ANSWERS: Answers = Answers::$answers;)?

            $(operations!(@format $style);)?

            async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply<Self>) -> Result<(), DeploymentError> {
                operations!(@answer $answer, self, run, host, reply $(, $style)?)
            }
        })+

        pub fn each(visitor: &mut impl Visitor) {
            $(visitor.request::<$arguments>();)+
            $(visitor.command::<$words>();)+
        }
    };
    (@stated $($name:literal $effect:ident $arguments:ty, $output:ty, $about:literal $(, $project:ident $(=> $layout:path)?)?;)+) => {
        $(impl Operation for $arguments {
            type Output = $output;

            const NAME: &'static str = $name;
            const ABOUT: &'static str = $about;
            const EFFECT: Effect = Effect::$effect;
            $(const PROJECT: Project = Project::$project;

              $(fn project(&self) -> Project { $layout(self) })?)?
        })+
    };
    (@output $arguments:ty, Each) => { Vec<<$arguments as Request>::Item<'static>> };
    (@output $arguments:ty $(, $answers:ident)?) => { <$arguments as Request>::Item<'static> };
    (@format Report) => {
        fn json(value: &Self::Item<'_>) -> serde_json::Result<String> { value.json() }
    };
    (@format $style:ident) => {};
    (@answer $handler:path, $request:ident, $run:ident, $host:ident, $reply:ident, Typed) => {{
        $reply.send(&$handler($request, $run, $host).await?)
    }};
    (@answer $handler:path, $request:ident, $run:ident, $host:ident, $reply:ident, Partial) => {{
        let (value, failures) = $handler($request, $run, $host).await?;
        $reply.send_partial(value, |_| failures)
    }};
    (@answer $handler:path, $request:ident, $run:ident, $host:ident, $reply:ident $(, $style:ident)?) => { $handler($request, $run, $host, $reply).await };
}

operations! {
    'item
    commands {
        "connect" Run Connect, "Open a machine shell, a service client, or a command inside a deployed container";
        "exec" Run Exec, "Run a local command with the app's settings and service connections";
        "logs" Read Logs, "Read the standard output and errors of every container of an app, process or service";
    }
    requests {
        "init" Create installation::Init => installation::init, installation::Installation, "Discover apps and write a backend definition" {Directory} <Typed>;
        "up" Change Up => development::up, crate::development::Followed<'item>, "Run the apps and their services locally, and follow edits" [Held];
        "config" Read Config => development::config, development::Evaluated<'item>, "Print the evaluated definition as JSON" {Required => development::config_project};
        "generate" Change Generate => development::generate, zirbana_configuration::Written, "Write each app's typed interface and list the files" <Typed>;
        "prune" Replace Prune => development::prune, crate::development::cleanup::Removed, "Remove what ended sessions, expired containers, deleted checkouts and unused engines left" {Directory};
        "rebind" Replace Rebind => development::rebind, crate::development::checkouts::Rebound,
            "Give up a Docker engine that is gone, with its data, and bind the checkout to the one in use" {Optional => development::rebind_project} <Typed>;
        "plan" Change Plan => releases::plan, crate::report::Plan, "Show placement, observed resources and proposed changes without applying them";
        "apply" Replace Apply => releases::apply, releases::ApplyReport<'item>, "Apply the definition or a saved plan locally or on the environment's machines" <Report>;
        "rollback" Change Rollback => releases::rollback, releases::RollbackReport<'item>, "Plan the return to an earlier release of the apps, or restore it" <Report>;
        "repeat" Change Repeat => releases::repeat, releases::RepeatReport<'item>, "Show the last run of a task that failed or was lost, or run it again with the release of its app" <Report>;
        "destroy" Change Destroy => releases::destroy, releases::DestroyReport<'item>, "Plan the removal of what an environment holds, or remove it" <Report>;
        "daemon status" Read Daemon<{ DaemonAction::Status }> => daemons::operate, daemons::Report, "Read the supervisor's state of an installed daemon" <Partial>;
        "daemon restart" Run Daemon<{ DaemonAction::Restart }> => daemons::operate, daemons::Report, "Ask the supervisor to restart an installed daemon" <Partial>;
        "run follow" Read runs::Operation<{ runs::Action::Follow }> => runs::operate, crate::runs::RunReport, "Follow a retained operation from its saved position" <Typed>;
        "run resume" Run runs::Operation<{ runs::Action::Resume }> => runs::operate, crate::runs::RunReport, "Continue an interrupted operation" <Typed>;
        "run cancel" Change runs::Operation<{ runs::Action::Cancel }> => runs::operate, crate::runs::RunReport, "Ask a worker to stop and report its current state" <Typed>;
        "state inspect" Read Inspect => state::inspect, crate::inspection::Inspection, "Read stored release identities, claims, assignments and operation receipts" <Typed>;
        "state history" Read Revisions => state::history, crate::inspection::History, "List retained deployment revisions with the newest first" <Typed>;
        "state repair" Change Repair => state::repair, crate::inspection::RepairReport, "Settle interrupted operations from their recorded and native evidence" <Partial>;
        "state settle" Change Settle => state::settle, crate::inspection::Decision, "Decide a request with a lost reply after looking at its supplier" <Partial>;
        "state adopt" Change Adopt => state::adopt, crate::inspection::Adoption, "Record the native identity of a declared existing machine" <Typed>;
        "state unlock" Replace Unlock => state::unlock, crate::inspection::ClaimRemoval, "Release the claim on an environment's state after the previous holder has stopped" <Typed>;
        "state move" Replace Move => state::transfer, crate::inspection::Rewritten, "Move the state of every environment from the declared store to another one and close the old store" <Partial>;
        "state share" Replace Share => state::share, crate::inspection::Rewritten, "Seal the state of every environment, and the plans saved after it, to the readers in a file" <Partial>;
        "controller install" Change controller::Install => controller::install, crate::controller::Status, "Install a controller on a declared Linux machine" <Typed>;
        "controller status" Read controller::Operation<{ controller::Action::Status }> => controller::operate, crate::controller::Status,
            "Show controller enrollment, leadership and engine versions" <Typed>;
        "controller update" Change controller::Operation<{ controller::Action::Update }> => controller::operate, crate::controller::Status,
            "Request that installed controllers activate this released engine" <Typed>;
        "controller remove" Change controller::Remove => controller::remove, crate::controller::Status, "Withdraw a machine’s controller and remove its service" <Partial>;
        "rotate" Change rotation::Rotate => rotation::rotate, rotation::Rotated, "Replace credentials and move their consumers before retiring the former values";
        "maintain" Change upkeep::Maintenance => upkeep::maintain, crate::upkeep::MaintenanceReport, "Apply pending host updates during the declared maintenance window" <Partial>;
        "workload run" Run workloads::StartWorkload => workloads::start, workloads::WorkloadReceipt, "Request an on-demand process or container" <Typed>;
        "workload runs" Read workloads::WorkloadRuns => workloads::history, workloads::WorkloadHistory, "Read scheduled and requested workload runs" <Typed>;
        "preview list" Read previews::List => previews::list, previews::Listed, "List the environment's preview releases" <Typed>;
        "preview remove" Replace previews::Remove => previews::remove, previews::Removed, "Remove a named preview and its resources";
        "release resume" Change previews::Resume => previews::resume, crate::rollback::Resumed, "Allow delivery to release again after a rollback" <Typed>;
        "drift" Read drift::Drift => drift::observe, crate::drift::Report, "Compare declared, recorded and observed resources and report differences";
        "inventory" Read drift::Inventory => drift::inventory, crate::drift::Inventory, "List objects visible in the environment's configured accounts";
        "reindex" Change Reindex => databases::reindex, databases::Rebuilt, "Rebuild the PostgreSQL indexes built before an update of their extension, beside reads and writes";
        "backup create" Create BackupCreate => backups::create, crate::continuity::Backups, "Archive databases, key-value stores, volumes or buckets";
        "backup list" Read BackupList => backups::list, crate::continuity::Backups, "List archives for the environment, including databases removed from the definition" <Typed>;
        "backup test" Create BackupTest => backups::test, backups::Verification, "Rehearse a database, key-value, volume or bucket restore in temporary storage" <Typed>;
        "backup remove" Change BackupRemove => backups::remove, backups::RemoveReport<'item>, "Plan the removal of one archive by its ID or remove it" <Report>;
        "backup restore" Change BackupRestore => backups::restore, backups::RestoreReport<'item>,
            "Review or restore database, key-value, volume, or bucket archives, or return a hosted PostgreSQL server to a provider backup or time" <Report>;
        "backup forget" Change backups::BackupForget => backups::forget, backups::ForgetReport<'item>, "Review or remove the former data of a completed restore after its retention ends" <Report>;
        "backup prune" Change backups::BackupPrune => backups::prune, crate::continuity::Pruned, "Expire scheduled archives and discard unfinished uploads";
        "queue status" Read queues::QueueStatus => queues::status, queues::QueueReport<queues::QueueState>, "Read job status, queue counts, outboxes and draining workers" <Partial>;
        "queue dead" Read queues::QueueDead => queues::dead, queues::QueueReport<Vec<zirbana_jobs::DeadLetter>>, "Find dead letters by job key or consumer group" <Partial>;
        "queue replay" Change queues::QueueReplay => queues::replay, queues::QueueReport<zirbana_jobs::Replay>, "Replay a dead letter with its recorded steps" <Partial>;
        "queue release" Change queues::QueueRelease => queues::release, queues::QueueReport<bool>, "Release the specified dead letter occurrence for retention expiry" <Partial>;
        "queue discard" Replace queues::QueueDiscard => queues::discard, queues::QueueReport<bool>, "Delete a dead letter and its recorded steps" <Partial>;
        "queue cancel" Change queues::QueueCancel => queues::cancel, queues::QueueReport<bool>, "Cancel an unfinished job or stream delivery" <Partial>;
        "queue pause" Change queues::QueuePause => queues::pause, queues::QueueReport<bool>, "Pause or resume new leases" <Partial>;
        "queue seek" Change queues::QueueSeek => queues::seek, queues::QueueReport<zirbana_jobs::GroupChange>, "Move a stream consumer group's position" <Partial>;
        "queue conflicts" Read queues::QueueConflicts => queues::conflicts, queues::QueueReport<Vec<zirbana_jobs::postgres::ConflictingMessage>>,
            "List messages set aside in sending databases" <Partial>;
        "queue resolve" Change queues::QueueResolve => queues::resolve, queues::QueueReport<bool>, "Requeue or discard a message set aside by the outbox relay" <Partial>;
        "queue version" Change queues::QueueVersion => queues::version, queues::QueueReport<i64>, "Assign started jobs to a worker version" <Partial>;
        "delivery" Replace Delivery => releases::deliver, delivery::Report<'item>, "Deliver an exact GitHub revision and reconcile preview lifetimes" [Each] {Optional} <Report>;
        "metrics" Create Metrics => telemetry::sample, crate::metrics::Collection, "Sample hosts, containers, daemons, databases, queues, routes, certificates and declared Prometheus endpoints";
        "cost" Read Cost => telemetry::cost, crate::observation::cost::Report<'item>, "Report provider catalog tariffs and optional account billing evidence";
        "telemetry query" Read Query => telemetry::query, telemetry::QueryReport<'item>,
            "Read retained OpenTelemetry evidence or project a service or error report" {Directory => telemetry::query_project} <Report>;
        "telemetry probe" Create Probe => telemetry::probe, zirbana_monitoring::probes::Check<'item>, "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result" {Directory};
        "telemetry slo" Change Evaluation => telemetry::evaluate, zirbana_monitoring::objectives::ObjectiveReport<'item>,
            "Evaluate a service level objective against stored independent probes" {Directory};
        "telemetry alert" Change Thresholds => telemetry::alert, telemetry::ThresholdReport,
            "Judge the declared limits of an environment on its stored metrics, and end the alerts of a subject that is gone";
        "alert list" Read alerts::AlertList => alerts::list, alerts::AlertListReport, "List firing and recovered alerts and active silences" <Partial>;
        "alert silence" Change alerts::AlertSilence => alerts::silence, alerts::AlertSilenceReport, "Silence notifications for matching alerts until a stated time" <Partial>;
        "alert acknowledge" Change alerts::AlertAcknowledge => alerts::acknowledge, alerts::AlertAcknowledgeReport, "Acknowledge a firing alert occurrence" <Typed>;
        "telemetry releases" Change ReleaseImport => telemetry::import, crate::observation::release::Import<'item>,
            "Import recorded release operations from a named environment into observation history";
        "telemetry retention" Replace Retention => telemetry::retain, telemetry::RetentionReport, "Show or change how long the observation history keeps each signal and probe checks" {Directory};
    }
}
