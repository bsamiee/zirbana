use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;
use std::ffi::OsString;
use std::io::{self, Cursor};
use std::path::PathBuf;

use jiff::Timestamp;
use jiff::civil::Date;
use nonempty_collections::NEVec;
use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{CallToolResponse, CallToolResult, JsonObject, Tool, ToolAnnotations};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::task_manager::{TaskContext, TaskExit};
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use strum::VariantArray;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::app::process::CronExpression;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_deployment::access::{self, Address, LogOptions};
use zirbana_deployment::development::sessions;
use zirbana_deployment::host::{Run, processors};
use zirbana_deployment::plan::Target;
use zirbana_deployment::requests::{AlertArgument, ArchiveId, HeaderArgument, Moment, ProbeArguments, ProbeRequest};
use zirbana_deployment::{Cancel, DeploymentError, Recovery, configuration, continuity, delivery, inspection, metrics, observation, plan, retirement, rollback, rollout};
use zirbana_telemetry::storage::QueryKind;
use zirbana_terminal::capture::{Capture, Captured};
use zirbana_terminal::process::ExitStatus;

use crate::server::Server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Scope {
    #[schemars(description = "Project directory relative to the server root, or an absolute path")]
    directory: Option<PathBuf>,
    #[schemars(description = "Maximum duration of this operation")]
    within: Option<Duration>,
}

macro_rules! inputs {
    ($($name:ident { $($(#[$attribute:meta])* $field:ident: $ty:ty),* $(,)? })*) => {$(
        #[derive(Deserialize, JsonSchema)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct $name {
            #[serde(flatten)]
            project: Scope,
            $($(#[$attribute])* $field: $ty,)*
        }
    )*};
}

inputs! {
    Definition {}
    Plan { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target> }
    Metrics {
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        retain: Option<bool>, otlp: Option<bool>, history: Option<PathBuf>,
    }
    Probe {
        history: Option<PathBuf>, identity: ProbeArguments,
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String", extend("format" = "uri"))] endpoint: url::Url,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] method: Option<http::Method>,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] expect_from: Option<http::StatusCode>,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] expect_to: Option<http::StatusCode>,
        #[serde(default)] #[schemars(with = "Vec<String>")] headers: Vec<HeaderArgument>,
        timeout: Option<Duration>,
    }
    Objective {
        history: Option<PathBuf>, identity: ProbeArguments, target: f64, window: Duration, until: Option<Moment>,
        #[serde(default)] alerts: Vec<AlertArgument>,
    }
    Releases { environment: Name, history: Option<PathBuf>, otlp: Option<bool> }
    State { environment: Name }
    History { environment: Name, limit: Option<NonZero<usize>> }
    Apply { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>, parallel: Option<NonZero<usize>> }
    Removal { environment: Name, workloads: Option<bool>, #[serde(default)] delete: BTreeSet<String> }
    RemovalPlan { #[schemars(with = "JsonObject")] plan: retirement::Retirement }
    Rollback { environment: Name, #[schemars(with = "Option<String>")] to: Option<Uuid> }
    RollbackPlan { #[schemars(with = "JsonObject")] plan: rollback::Rollback }
    Repair { environment: Name, machine: Option<Name> }
    Adopt { environment: Name, machine: Name }
    Unlock { environment: Name }
    Backup { environment: Name, database: Option<Database> }
    Recover { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>, request: String }
    Verify { environment: Name, database: Database, archive: ArchiveId, machine: Option<Name> }
    Query {
        history: Option<PathBuf>, #[schemars(schema_with = "kind_schema")] kind: Option<QueryKind>,
        since: Option<Moment>,
        until: Option<Moment>,
        namespace: Option<String>, environment: Option<String>, service: Option<String>, host: Option<String>,
        deployment: Option<String>, trace: Option<String>, before: Option<i64>, limit: Option<NonZero<u32>>, baseline: Option<String>,
    }
    Costs {
        environment: Name,
        #[schemars(with = "Option<DateBounds>")] billed: Option<BillingDates>,
    }
    Deliver { settings: Option<delivery::Settings> }
    Preview { settings: Option<delivery::Settings>, number: NonZero<u64> }
    Pipeline { settings: Option<delivery::Settings>, runner: Option<String>, schedule: Option<CronExpression>, no_definition: Option<bool> }
    Logs {
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String")] name: Address,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        tail: Option<usize>, timestamps: Option<bool>, since: Option<Moment>, until: Option<Moment>,
    }
    Exec { app: Name, #[schemars(with = "Vec<String>", length(min = 1))] command: NEVec<String>, stdin: Option<String> }
    Connect {
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String")] name: Address,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        #[serde(default)] command: Vec<String>, stdin: Option<String>,
    }
    Fixtures { stdin: Option<String> }
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Database {
    instance: Name,
    name: String,
}

impl From<Database> for continuity::Database {
    fn from(Database { instance, name }: Database) -> Self { Self { instance, name } }
}

#[derive(Deserialize)]
#[serde(try_from = "DateBounds")]
struct BillingDates(Date, Date);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DateBounds {
    #[schemars(with = "String", extend("format" = "date"))]
    from: Date,
    #[schemars(with = "String", extend("format" = "date"))]
    until: Date,
}

impl TryFrom<DateBounds> for BillingDates {
    type Error = &'static str;

    fn try_from(DateBounds { from, until }: DateBounds) -> Result<Self, Self::Error> { (from < until).then_some(Self(from, until)).ok_or("the first billing date must precede the exclusive end date") }
}

fn from_text<'de, D, T>(reader: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: core::str::FromStr<Err: core::fmt::Display>,
{
    String::deserialize(reader)?.parse().map_err(serde::de::Error::custom)
}

fn optional_text<'de, D, T>(reader: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: core::str::FromStr<Err: core::fmt::Display>,
{
    Option::<String>::deserialize(reader)?.map(|value| value.parse().map_err(serde::de::Error::custom)).transpose()
}

struct Arguments<T>(T);

impl<S, T: DeserializeOwned> FromContextPart<ToolCallContext<'_, S>> for Arguments<T> {
    fn from_context_part(context: &mut ToolCallContext<'_, S>) -> Result<Self, ErrorData> { parse(context.arguments.take().unwrap_or_default()).map(Self) }
}

struct Owner(Server);

impl FromContextPart<ToolCallContext<'_, Server>> for Owner {
    fn from_context_part(context: &mut ToolCallContext<'_, Server>) -> Result<Self, ErrorData> { Ok(Self(context.service.clone())) }
}

// --- [OUTPUTS]

#[derive(Serialize, JsonSchema)]
struct DeliveryResults {
    results: Vec<Value>,
}

#[derive(Serialize, JsonSchema)]
struct GeneratedFiles {
    files: Vec<PathBuf>,
}

#[derive(Serialize, JsonSchema)]
struct Streams {
    stdout: Output,
    stderr: Output,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Output {
    value: Value,
    omitted_bytes: usize,
    error: Option<String>,
}

impl Output {
    fn text(capture: Capture, error: Option<String>) -> Self {
        match capture.finish() {
            Captured::Whole(bytes) => Self { value: Value::String(String::from_utf8_lossy(&bytes).into_owned()), omitted_bytes: 0, error },
            Captured::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted, error },
        }
    }

    fn documents(capture: Capture) -> Self {
        match capture.finish() {
            Captured::Whole(bytes) => {
                let lines = bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
                let value = lines.map(read::<Value>).collect::<Result<Vec<_>, _>>().map_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()), Value::Array);
                Self { value, omitted_bytes: 0, error: None }
            }
            Captured::Ends { first, last, omitted } => Self { value: json!({ "first": first, "last": last }), omitted_bytes: omitted, error: None },
        }
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Execution {
    exit_code: Option<u8>,
    signal: Option<i32>,
    stdout: Output,
    stderr: Output,
    input_error: Option<String>,
    wait_error: Option<String>,
    interruption: Option<Interruption>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Interruption {
    Cancelled,
    Deadline,
    Signal,
}

impl From<Cancel> for Interruption {
    fn from(cancel: Cancel) -> Self {
        match cancel {
            Cancel::Requested => Self::Cancelled,
            Cancel::Timeout(_) => Self::Deadline,
            Cancel::Signal(_) => Self::Signal,
        }
    }
}

impl Execution {
    fn captured(output: zirbana_terminal::process::Output<Cancel>, stdout: Capture, stderr: Capture) -> Result<ToolOutcome, DeploymentError> {
        let error = |source: io::Error| source.to_string();
        let (exit_code, signal) = match output.status {
            Some(ExitStatus::Exited(code)) => (Some(code), None),
            Some(ExitStatus::Signalled(signal)) => (None, Some(signal)),
            None => (None, None),
        };
        let execution = Self {
            exit_code,
            signal,
            stdout: Output::text(stdout, output.stdout_error.map(error)),
            stderr: Output::text(stderr, output.stderr_error.map(error)),
            input_error: output.input_error.map(error),
            wait_error: output.wait_error.map(error),
            interruption: output.interruption.map(Into::into),
        };
        let failed = [&execution.input_error, &execution.wait_error, &execution.stdout.error, &execution.stderr.error].into_iter().any(Option::is_some);
        let value = encode(&execution)?;
        let complete = execution.exit_code == Some(0) && execution.interruption.is_none() && !failed;
        let result = if complete { CallToolResult::structured(value) } else { CallToolResult::structured_error(value) };
        Ok(ToolOutcome { result, cancelled: execution.interruption == Some(Interruption::Cancelled), has_evidence: true })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Failure {
    message: String,
    next: Option<String>,
    partial: Option<Value>,
    cancelled: bool,
    positions: Vec<Position>,
}

#[derive(Serialize)]
struct Position {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

pub(crate) struct ToolOutcome {
    pub(crate) result: CallToolResult,
    pub(crate) cancelled: bool,
    has_evidence: bool,
}

impl ToolOutcome {
    pub(crate) fn finish(self, task: &TaskContext) -> Result<CallToolResult, TaskExit> {
        task.set_status_message(match (self.cancelled, self.has_evidence) {
            (true, true) => "Cancelled with results",
            (true, false) => "Cancelled",
            (false, _) => "Finished",
        });
        match (task.is_cancel_requested(), self.cancelled, self.has_evidence) {
            (true, true, false) => Err(TaskExit::Cancelled),
            _ => Ok(self.result),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

pub(crate) fn router() -> ToolRouter<Server> {
    macro_rules! route {
        (@task) => { false };
        (@task tasks) => { true };
        ($name:literal $(=> $tasks:ident)?, $about:literal, $annotations:expr, $args:ident $(=> $output:ty)?, |$server:ident, $token:ident, $input:pat_param| $operation:expr) => {{
            async fn handle(Owner(owner): Owner, context: RequestContext<RoleServer>, Arguments(parsed): Arguments<$args>) -> Result<CallToolResponse, ErrorData> {
                let within = parsed.project.within;
                let $input = parsed;
                owner.clone().operation(context, route!(@task $($tasks)?), within, async move |$token| {
                    let $server = &owner;
                    $operation.await.unwrap_or_else(|error| failed(&error, None))
                }).await
            }
            let tool = tool::<$args>($name, $about, $annotations)$(.with_output_schema::<$output>())?;
            ToolRoute::new(tool, handle)
        }};
    }

    macro_rules! project {
        ($name:literal $(=> $tasks:ident)?, $about:literal, $annotations:expr, $args:ident $(=> $output:ty)?, {$($fields:ident),*},
            |$run:pat_param, $document:pat_param, $host:pat_param| $operation:expr
        ) => {
            route!($name $(=> $tasks)?, $about, $annotations, $args $(=> $output)?,
                |server, token, $args { project: Scope { directory, within }, $($fields),* }| server.project($name, directory.as_deref(), within, token, async |$run, definition, $host| {
                    let $document = definition.document();
                    $operation
                }))
        };
    }
    let inspect = || annotations(true, false, true);
    let change = || annotations(false, false, true);
    let replace = || annotations(false, true, true);
    let command = || annotations(false, true, false);
    let create = || annotations(false, false, false);
    ToolRouter::new()
        .with_route(route!("config", "Evaluate the definition and return its document", inspect(), Definition => Document,
            |server, token, Definition { project: Scope { directory, within } }| server.project("config", directory.as_deref(), within, token, async |_, definition, _| Ok(response(definition.value()?, None)))))
        .with_route(project!("generate", "Write each app's typed interface and list the files", change(), Definition => GeneratedFiles, {}, |run, document, host| {
            let files = run.bounded(async || configuration::write(&document.backend, &document.apps, host).await).await?;
            report(&GeneratedFiles { files }, None)
        }))
        .with_route(project!("plan", "Observe placement, resources and proposed deployment changes", inspect(), Plan, { environment }, |run, document, host| {
            let plan = plan::inspect(run, document, &environment.unwrap_or_default(), host).await?;
            let value = encode(&plan)?;
            Ok(response(value, plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan)))))
        }))
        .with_route(route!("apply" => tasks, "Apply the definition to the selected deployment", replace(), Apply, |server, token, input| apply(server, input, token)))
        .with_route(project!("destroy-plan", "Observe which resources would be removed", inspect(), Removal, { environment, workloads, delete }, |run, document, host| {
            let selection = if workloads.unwrap_or_default() { retirement::Selection::Workloads } else { retirement::Selection::Obsolete { data: delete } };
            let plan = run.bounded(async || retirement::plan(document, &environment, host, selection).await).await?;
            report(&plan, plan.partial().then_some(DeploymentError::Unresolved("removal observations")))
        }))
        .with_route(project!("destroy-apply" => tasks, "Apply a reviewed removal plan against its recorded state basis", replace(), RemovalPlan, { plan }, |run, document, host| {
            let applied = plan.apply(run, document, host).await?;
            report(&applied, applied.partial().then_some(DeploymentError::Unresolved("removals")))
        }))
        .with_route(project!("rollback-plan", "Read the actions for restoring a retained release", inspect(), Rollback, { environment, to }, |run, document, host| {
            report(&rollback::plan(run, document, &environment, host, to).await?, None)
        }))
        .with_route(project!("rollback-apply" => tasks, "Apply a reviewed plan to restore a retained release", replace(), RollbackPlan, { plan }, |run, document, host| {
            report(&plan.restore(run, document, host).await?, None)
        }))
        .with_route(route!("delivery-promote" => tasks, "Promote the exact production branch revision", replace(), Deliver => DeliveryResults,
            |server, token, Deliver { project, settings }| deliver(server, project, settings, delivery::Action::Promote, token)))
        .with_route(route!("delivery-preview" => tasks, "Reconcile a pull request's preview or promotion", replace(), Preview => DeliveryResults,
            |server, token, Preview { project, settings, number }| deliver(server, project, settings, delivery::Action::Preview { number }, token)))
        .with_route(route!("delivery-drift" => tasks, "Read release drift and remove expired previews", replace(), Deliver => DeliveryResults,
            |server, token, Deliver { project, settings }| deliver(server, project, settings, delivery::Action::Drift, token)))
        .with_route(route!("delivery-pipeline", "Generate GitHub Actions workflow configuration", inspect(), Pipeline => DeliveryResults,
            |server, token, Pipeline { project, settings, runner, schedule, no_definition }| {
                deliver(server, project, settings, delivery::Action::Pipeline { runner, schedule, no_definition: no_definition.unwrap_or_default() }, token)
            }))
        .with_route(project!("state-inspect", "Read stored deployment identities, claims and receipts", inspect(), State, { environment }, |run, document, host| {
            report(&inspection::inspect(run, document, host, &environment).await?, None)
        }))
        .with_route(project!("state-history", "Read retained deployment revisions", inspect(), History, { environment, limit }, |run, document, host| {
            report(&inspection::history(run, document, host, &environment, limit).await?, None)
        }))
        .with_route(project!("state-repair" => tasks, "Settle interrupted operations from their native receipts", change(), Repair, { environment, machine }, |run, document, host| {
            let state = Box::pin(inspection::repair(run, document, host, &environment, machine.as_ref())).await?;
            report(&state, state.partial().then_some(DeploymentError::Unresolved("state recovery operations")))
        }))
        .with_route(project!("state-adopt", "Record the identity of a declared existing machine", change(), Adopt, { environment, machine }, |run, document, host| {
            report(&Box::pin(inspection::adopt(run, document, host, &environment, &machine)).await?, None)
        }))
        .with_route(project!("state-unlock", "Release a state claim after its previous holder has stopped", replace(), Unlock, { environment }, |run, document, host| {
            report(&inspection::unlock(run, document, host, environment).await?, None)
        }))
        .with_route(project!("backup-list", "Read archives retained for the named environment", inspect(), Backup, { environment, database }, |run, document, host| {
            report(&continuity::backups(run, document, &environment, host, database.map(Into::into).as_ref()).await?, None)
        }))
        .with_route(project!("backup-create" => tasks, "Archive PostgreSQL databases in the declared recovery store", create(), Backup, { environment, database }, |run, document, host| {
            match Box::pin(continuity::backup(run, document, &environment, host, database.map(Into::into).as_ref())).await {
                Ok(backups) => report(&backups, None),
                Err(DeploymentError::Backup(continuity::BackupError::Independent(backups))) => report(&backups, Some(DeploymentError::Unresolved("database backups"))),
                Err(error) => Err(error),
            }
        }))
        .with_route(project!("backup-test" => tasks, "Restore a stored archive into isolated PostgreSQL and compare it", create(), Verify,
            { environment, database, archive, machine }, |run, document, host| {
            report(&continuity::verify(run, document, &environment, host, &database.into(), archive, machine.as_ref()).await?, None)
        }))
        .with_route(project!("backup-test-live" => tasks, "Archive a live database, restore it in isolation and compare it", create(), Recover, { environment, request }, |run, document, host| {
            report(&continuity::recover(run, document, &environment.unwrap_or_default(), host, &request).await?, None)
        }))
        .with_route(project!("cost", "Read provider tariffs and account billing evidence", inspect(), Costs, { environment, billed }, |run, document, host| {
            let dates = billed.map(|BillingDates(from, until)| from..until);
            let target = Target::Named(environment);
            let costs = run.bounded(async || observation::cost::read(document, &target, host, processors()?, dates).await).await?;
            report(&costs, costs.partial().then_some(DeploymentError::Unresolved("cost observations")))
        }))
        .with_route(route!("telemetry-query", "Read retained signals or derive service and error reports", inspect().open_world(false), Query, |server, token, input| query(server, input, token)))
        .with_route(route!("telemetry-probe", "Probe one HTTP endpoint and retain the measurement", change(), Probe, |server, token, input| probe(server, input, token)))
        .with_route(route!("telemetry-slo", "Evaluate recorded availability and alert windows", inspect().open_world(false), Objective, |server, token, input| objective(server, input, token)))
        .with_route(project!("telemetry-releases" => tasks, "Import retained release operations into observation history", change(), Releases,
            { environment, history, otlp }, |run, document, host| {
            let history = observation::open(&observation::history_path(host, history), observation::retention()).await?;
            let imported = observation::import_releases(run, &history, otlp.unwrap_or_default(), document, &environment, host).await?;
            report(&imported, imported.partial().then(|| observation::Failure::PartialRelease.into()))
        }))
        .with_route(project!("metrics", "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints", change(), Metrics,
            { environment, retain, otlp, history }, |run, document, host| {
            let target = environment.unwrap_or_default();
            let sampled = metrics::collect(run, document, &target, host).await?;
            let retained = retain.unwrap_or_default().then(|| (observation::history_path(host, history), observation::retention()));
            let published = observation::publish(run, &sampled, document, &target, retained, otlp.unwrap_or_default()).await;
            let failures = published.err().into_iter().chain(sampled.has_failures().then_some(DeploymentError::PartialMetrics));
            report(&sampled, DeploymentError::all(failures).err())
        }))
        .with_route(route!("logs", "Read a bounded tail of container output", inspect(), Logs => Streams, |server, token, input| logs(server, input, token)))
        .with_route(project!("exec", "Run one local command with the app's declared connections", command(), Exec => Execution, { app, command, stdin }, |run, document, host| {
            let command = command.into_iter().map(OsString::from).collect::<Vec<_>>();
            let (mut stdout, mut stderr) = (capture(), capture());
            let output = access::command::execute_captured(run, document, &app, &command, host, (stdin.as_deref().map(str::as_bytes), &mut stdout, &mut stderr)).await?;
            Execution::captured(output, stdout, stderr)
        }))
        .with_route(project!("connect", "Run one command through a deployed target's transport", command(), Connect => Execution, { name, environment, command, stdin }, |run, document, host| {
            let command = command.into_iter().map(OsString::from).collect::<Vec<_>>();
            let (mut stdout, mut stderr) = (capture(), capture());
            let target = environment.unwrap_or_default();
            let output = access::connect_captured(run, document, &target, host, &name, &command, (stdin.as_deref().map(str::as_bytes), &mut stdout, &mut stderr)).await?;
            Execution::captured(output, stdout, stderr)
        }))
        .with_route(route!("session-attach", "Exchange fixture requests over a local session held for the input", command(), Fixtures => Output, |server, token, input| fixtures(server, input, token)))
}

const fn capture() -> Capture {
    const ESCAPED: usize = r"\u0000".len() + r"\\u0000".len();
    const LIMIT: NonZero<usize> = NonZero::new(DEFAULT_MAX_LINE_LENGTH / (4 * ESCAPED).next_power_of_two()).unwrap();
    Capture::new(LIMIT)
}

fn kind_schema(_: &mut SchemaGenerator) -> Schema {
    let choices = QueryKind::VARIANTS.iter().map(|kind| Some(kind.to_string())).chain([None]).collect::<Vec<_>>();
    json_schema!({ "enum": choices })
}

fn tool<T: JsonSchema + 'static>(name: &'static str, about: &'static str, annotations: ToolAnnotations) -> Tool {
    Tool::new_with_raw(name, Some(about.into()), JsonObject::new()).with_input_schema::<T>().with_annotations(annotations)
}

fn annotations(read_only: bool, destructive: bool, idempotent: bool) -> ToolAnnotations { ToolAnnotations::new().read_only(read_only).destructive(destructive).idempotent(idempotent).open_world(true) }

// --- [CALLS]

async fn apply(server: &Server, Apply { project: Scope { directory, within }, environment, parallel }: Apply, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    server
        .project("apply", directory.as_deref(), within, token, async |run, definition, host| {
            let applied = rollout::ApplyReport::of(rollout::apply(run, definition.document(), &environment.unwrap_or_default(), parallel, host).await)?;
            let value = encode(&applied)?;
            Ok(response(value, applied.into_failure().map(|error| definition.with_source(error))))
        })
        .await
}

async fn logs(server: &Server, input: Logs, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    let Logs { project: Scope { directory, within }, name, environment, tail, timestamps, since, until } = input;
    let options = LogOptions { follow: false, tail: tail.or(Some(100)), timestamps: timestamps.unwrap_or_default(), since: since.map(|moment| moment.0), until: until.map(|moment| moment.0) };
    server
        .project("logs", directory.as_deref(), within, token, async |run, definition, host| {
            let (mut stdout, mut stderr) = (capture(), capture());
            let read = access::logs(run, definition.document(), &environment.unwrap_or_default(), host, &name, options, (&mut stdout, &mut stderr)).await;
            report(&Streams { stdout: Output::text(stdout, None), stderr: Output::text(stderr, None) }, read.err().map(|error| definition.with_source(error)))
        })
        .await
}

async fn deliver(
    server: &Server,
    Scope { directory, within }: Scope,
    settings: Option<delivery::Settings>,
    action: delivery::Action,
    token: CancellationToken,
) -> Result<ToolOutcome, DeploymentError> {
    let host = server.host(directory.as_deref())?;
    let mut run = Run::new("delivery", host.started).with_cancellation(token);
    let mut results = Vec::new();
    let delivered = Box::pin(delivery::deliver(&mut run, &host, server.within(within), settings.unwrap_or_default(), Some(action), |event| {
        results.push(serde_json::to_value(event)?);
        Ok(())
    }))
    .await;
    let had_results = !results.is_empty();
    let partial = encode(&DeliveryResults { results })?;
    Ok(match delivered {
        Ok(()) => response(partial, None),
        Err(error) => failed(&error, had_results.then_some(partial)),
    })
}

async fn query(server: &Server, input: Query, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    let Query { project: Scope { directory, within }, history, kind, since, until, namespace, environment, service, host, deployment, trace, before, limit, baseline } = input;
    let client = server.host(directory.as_deref())?;
    let mut run = Run::new("telemetry-query", client.started).with_cancellation(token);
    run.bound(server.within(within));
    let filter =
        zirbana_telemetry::storage::Query { since: since.map(|moment| moment.0), until: until.map(|moment| moment.0), namespace, environment, service, host, deployment, trace, before, limit };
    let file = observation::history_path(&client, history);
    run.bounded(async || report(&observation::queries::search(&file, kind.unwrap_or_default(), filter, baseline, Timestamp::now()).await?, None)).await
}

async fn probe(server: &Server, input: Probe, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    let Probe { project: Scope { directory, within }, history, identity, endpoint, method, expect_from, expect_to, headers, timeout } = input;
    let client = server.host(directory.as_deref())?;
    let mut run = Run::new("telemetry-probe", client.started).with_cancellation(token);
    run.bound(server.within(within));
    let request = ProbeRequest { identity, endpoint, method, headers, timeout, expect_from, expect_to };
    run.bounded(async || {
        let file = observation::history_path(&client, history);
        let store = observation::open(&file, observation::retention()).await?;
        let checks = observation::open_checks(&file).await?;
        let check = request.probe().check().await.map_err(observation::Failure::from)?;
        let measured = observation::availability::record(&store, &checks, check, observation::retention().age).await?;
        report(&measured, measured.check.failure.is_some().then(|| observation::Failure::ProbeUnavailable.into()))
    })
    .await
}

async fn objective(server: &Server, input: Objective, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    let Objective { project: Scope { directory, within }, history, identity, target, window, until, alerts } = input;
    let client = server.host(directory.as_deref())?;
    let mut run = Run::new("telemetry-slo", client.started).with_cancellation(token);
    run.bound(server.within(within));
    run.bounded(async || {
        let checks = observation::open_checks_read_only(&observation::history_path(&client, history)).await?;
        let rules = alerts.into_iter().map(|rule| rule.0).collect::<Vec<_>>();
        report(&observation::objective(&checks, &identity, target, window, until.map(|moment| moment.0), &rules).await?, None)
    })
    .await
}

async fn fixtures(server: &Server, Fixtures { project: Scope { directory, within }, stdin }: Fixtures, token: CancellationToken) -> Result<ToolOutcome, DeploymentError> {
    let host = server.host(directory.as_deref())?;
    let mut run = Run::new("session-attach", host.started).with_cancellation(token);
    run.bound(server.within(within));
    let holder = zirbana_leases::Process::current().map_err(io::Error::other)?;
    let mut stdout = capture();
    let exchange = tokio::io::join(Cursor::new(stdin.unwrap_or_default().into_bytes()), &mut stdout);
    let attached = run.bounded(async || sessions::attach(&host.home, &host.engine, holder, exchange).await.map_err(DeploymentError::from)).await;
    report(&Output::documents(stdout), attached.err())
}

// --- [RESPONSES]

fn parse<T: DeserializeOwned>(supplied: JsonObject) -> Result<T, ErrorData> {
    serde_path_to_error::deserialize(Value::Object(supplied)).map_err(|error| {
        let message = error.inner().to_string();
        let path = error.path().iter().next().is_some().then(|| error.path().to_string());
        let leaf = message.strip_prefix("unknown field `").or_else(|| message.strip_prefix("missing field `")).and_then(|rest| rest.split_once('`')).map(|(field, _)| field);
        let field = match (path, leaf) {
            (Some(path), Some(leaf)) => Some(format!("{path}.{leaf}")),
            (Some(path), None) => Some(path),
            (None, leaf) => leaf.map(str::to_owned),
        };
        ErrorData::invalid_params(message, field.map(|field| json!({ "argument": field })))
    })
}

fn encode(value: &impl Serialize) -> Result<Value, DeploymentError> { Ok(serde_json::to_value(value)?) }

fn report(value: &impl Serialize, error: Option<DeploymentError>) -> Result<ToolOutcome, DeploymentError> { Ok(response(encode(value)?, error)) }

fn response(value: Value, error: Option<DeploymentError>) -> ToolOutcome {
    match error {
        None => ToolOutcome { result: CallToolResult::structured(value), cancelled: false, has_evidence: true },
        Some(error) => failed(&error, Some(value)),
    }
}

fn failed(error: &DeploymentError, partial: Option<Value>) -> ToolOutcome {
    let cancelled = error.is_cancelled();
    let has_evidence = partial.is_some();
    let positions = error.positions().into_iter().map(|(position, related)| Position { file: position.0.display().to_string(), line: position.1, related }).collect();
    let failure = Failure { message: Report::new(error).to_string(), next: error.recovery().map(next), partial, cancelled, positions };
    ToolOutcome { result: CallToolResult::structured_error(json!(failure)), cancelled, has_evidence }
}

fn next(recovery: Recovery<'_>) -> String {
    match recovery {
        Recovery::Unlock(environment) => format!("state-unlock {environment}"),
        Recovery::Replan => "plan".to_owned(),
        Recovery::ResumeRetirement => "destroy-plan".to_owned(),
        Recovery::VerifyBackup => "backup-list".to_owned(),
        Recovery::InspectState => "state-inspect".to_owned(),
        Recovery::RepairState => "state-repair".to_owned(),
    }
}
