use core::num::NonZero;
use std::error::Report;
use std::ffi::OsString;
use std::path::PathBuf;

use futures::StreamExt;
use jiff::Timestamp;
use jiff::civil::Date;
use nonempty_collections::NEVec;
use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::{ToolCallContext, ToolRoute, ToolRouter};
use rmcp::model::{CallToolResponse, CallToolResult, JsonObject, Tool, ToolAnnotations};
use rmcp::service::{RequestContext, RoleServer};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use strum::VariantArray;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_deployment::access::{self, Address, LogOptions};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::plan::Target;
use zirbana_deployment::{bindings, continuity, inspection, metrics, observation, plan, retirement, rollback, rollout};
use zirbana_document::definition::Document;
use zirbana_document::delivery::Cron5;
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_metrics::report::{Filter, View};

use super::process::{Capture, Execution, Output};
use super::{Outcome, Server};
use crate::access::LogTime;
use crate::backup::{ArchiveId, archives, verify};
use crate::delivery;
use crate::deployment::{RollbackApplied, Unlocked, report_apply, retirement_selection};
use crate::error::{CliError, Operation};
use crate::observe::{AlertRule, Header, ProbeIdentity, cost_failure, history_file, objective, publish, releases, search};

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
    Emit { check: Option<bool> }
    Plan { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target> }
    Metrics {
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        retain: Option<bool>, otlp: Option<bool>, history: Option<PathBuf>,
    }
    Probe {
        history: Option<PathBuf>, identity: ProbeIdentity,
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String", extend("format" = "uri"))] endpoint: url::Url,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] method: Option<http::Method>,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] expect_from: Option<http::StatusCode>,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] expect_to: Option<http::StatusCode>,
        #[serde(default, deserialize_with = "text_array")] #[schemars(with = "Vec<String>")] headers: Vec<Header>,
        timeout: Option<Duration>,
    }
    Objective {
        history: Option<PathBuf>, identity: ProbeIdentity, target: f64, window: Duration, until: Option<LogTime>,
        #[serde(default)] alerts: Vec<AlertRule>,
    }
    Releases { environment: Name, history: Option<PathBuf>, otlp: Option<bool> }
    Named { environment: Name }
    History { environment: Name, limit: Option<NonZero<usize>> }
    Apply { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>, parallel: Option<NonZero<usize>> }
    Retirement { environment: Name, workloads: Option<bool> }
    Retire { #[schemars(with = "JsonObject")] plan: retirement::Retirement }
    Rollback { environment: Name, #[schemars(with = "Option<String>")] to: Option<Uuid> }
    RollbackPlan { #[schemars(with = "JsonObject")] plan: rollback::Rollback }
    Repair { environment: Name, machine: Option<Name> }
    Adopt { environment: Name, machine: Name }
    Unlock { #[schemars(with = "String")] unit: zirbana_state::unit::Scope }
    Backup { environment: Name, database: Option<Database> }
    Recover { #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>, request: String }
    Verify { environment: Name, database: Database, archive: ArchiveId, machine: Option<Name> }
    Query {
        history: Option<PathBuf>, #[schemars(schema_with = "view_schema")] view: Option<View>,
        since: Option<LogTime>,
        until: Option<LogTime>,
        namespace: Option<String>, environment: Option<String>, service: Option<String>, host: Option<String>,
        deployment: Option<String>, trace: Option<String>, before: Option<i64>, limit: Option<NonZero<u32>>, baseline: Option<String>,
    }
    Costs {
        environment: Name,
        #[schemars(with = "Option<DateBounds>")] billed: Option<BillingDates>,
    }
    Deliver { settings: Option<delivery::Settings> }
    Pull { settings: Option<delivery::Settings>, number: NonZero<u64> }
    Workflow { settings: Option<delivery::Settings>, runner: Option<String>, schedule: Option<Cron5>, no_declaration: Option<bool> }
    Logs {
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String")] name: Address,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        tail: Option<usize>, timestamps: Option<bool>, since: Option<LogTime>, until: Option<LogTime>,
    }
    Exec { app: Name, #[schemars(with = "Vec<String>", length(min = 1))] command: NEVec<String>, stdin: Option<String> }
    Connect {
        #[serde(deserialize_with = "from_text")] #[schemars(with = "String")] name: Address,
        #[serde(default, deserialize_with = "optional_text")] #[schemars(with = "Option<String>")] environment: Option<Target>,
        #[serde(default)] command: Vec<String>, stdin: Option<String>,
    }
    Session { stdin: Option<String> }
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Database {
    instance: Name,
    name: String,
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

fn text_array<'de, D, T>(reader: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: core::str::FromStr<Err: core::fmt::Display>,
{
    Vec::<String>::deserialize(reader)?.into_iter().map(|value| value.parse().map_err(serde::de::Error::custom)).collect()
}

struct Checked<T>(T);

impl<S, T: DeserializeOwned> FromContextPart<ToolCallContext<'_, S>> for Checked<T> {
    fn from_context_part(context: &mut ToolCallContext<'_, S>) -> Result<Self, ErrorData> { parse(context.arguments.take().unwrap_or_default()).map(Self) }
}

struct Owner(Server);

impl FromContextPart<ToolCallContext<'_, Server>> for Owner {
    fn from_context_part(context: &mut ToolCallContext<'_, Server>) -> Result<Self, ErrorData> { Ok(Self(context.service.clone())) }
}

#[derive(Serialize, JsonSchema)]
struct DeliveryResults {
    results: Vec<Value>,
}

#[derive(Serialize, JsonSchema)]
struct Streams {
    stdout: Output,
    stderr: Output,
}

pub(super) fn router() -> ToolRouter<Server> {
    macro_rules! route {
        (@task) => { false };
        (@task tasks) => { true };
        ($name:literal $(=> $tasks:ident)?, $about:literal, $annotations:expr, $args:ident $(=> $output:ty)?, |$server:ident, $token:ident, $input:pat_param| $operation:expr) => {{
            async fn handle(Owner(owner): Owner, context: RequestContext<RoleServer>, Checked(parsed): Checked<$args>) -> Result<CallToolResponse, ErrorData> {
                let within = parsed.project.within;
                let $input = parsed;
                owner.clone().operation(context, route!(@task $($tasks)?), within, async move |$token| {
                    let $server = &owner;
                    $operation.await.unwrap_or_else(|error| failed(error, None))
                }).await
            }
            let tool = tool::<$args>($name, $about, $annotations)$(.with_output_schema::<$output>())?;
            ToolRoute::new(tool, handle)
        }};
    }

    macro_rules! project {
        ($name:literal $(=> $tasks:ident)?, $about:literal, $annotations:expr, $args:ident $(=> $output:ty)?, {$($fields:ident),*},
            |$run:pat_param, $written:pat_param, $declaration:pat_param, $host:pat_param| $operation:expr
        ) => {
            route!($name $(=> $tasks)?, $about, $annotations, $args $(=> $output)?,
                |server, token, $args { project: Scope { directory, within }, $($fields),* }| server.project(
                    $name, directory.as_deref(), within, token, async |$run, $written, $declaration, $host| $operation,
                ))
        };
    }
    let inspect = || annotations(true, false, true);
    let change = || annotations(false, false, true);
    let replace = || annotations(false, true, true);
    let command = || annotations(false, true, false);
    ToolRouter::new()
        .with_route(project!("emit", "Generate app interfaces and return the evaluated declaration", change(), Emit => Document, { check }, |run, written, declaration, host| {
            futures::future::OptionFuture::from((!check.unwrap_or_default()).then(async || {
                run.bounded(async || bindings::generate(&declaration.apps, host).await).await
            })).await.transpose()?;
            Ok(response(written.value()?, None))
        }))
        .with_route(project!("plan", "Observe placement, resources and proposed deployment changes", inspect(), Plan, { environment }, |run, _, declaration, host| {
            let plan = plan::inspect(run, declaration, &environment.unwrap_or_default(), host).await?;
            let value = encode(&plan)?;
            let partial = plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan)).into());
            Ok(response(value, partial))
        }))
        .with_route(project!("apply" => tasks, "Apply the declaration to the selected deployment", replace(), Apply, {environment, parallel}, |run, written, declaration, host| {
            let (value, failure) = report_apply(rollout::apply(run, declaration, &environment.unwrap_or_default(), parallel, host).await, |report| encode(&report))?;
            Ok(response(value, failure.map(|error| written.attach(error))))
        }))
        .with_route(project!("retire-plan", "Observe which resources would be retired", inspect(), Retirement, {environment, workloads}, |run, _, declaration, host| {
            let plan = run.bounded(async || retirement::plan(declaration, &environment, host, retirement_selection(workloads.unwrap_or_default())).await).await?;
            report(&plan, plan.partial().then_some(CliError::Partial("retirement observations")))
        }))
        .with_route(project!("retire-apply" => tasks, "Apply a reviewed retirement plan against its recorded state basis", replace(), Retire, {plan}, |run, _, declaration, host| {
            let applied = plan.apply(run, declaration, host).await?;
            report(&applied, applied.partial().then_some(CliError::Partial("retirement operations")))
        }))
        .with_route(project!("rollback-plan", "Read the actions for restoring a retained release", inspect(), Rollback, {environment, to}, |run, _, declaration, host| {
            report(&rollback::plan(run, declaration, &environment, host, to).await?, None)
        }))
        .with_route(project!("rollback-apply" => tasks, "Apply a reviewed plan to restore a retained release", replace(), RollbackPlan, {plan}, |run, _, declaration, host| {
            let revision = Box::pin(plan.apply(run, declaration, host)).await?;
            report(&RollbackApplied { plan, revision }, None)
        }))
        .with_route(route!("deliver-promote" => tasks, "Promote the exact production branch revision", replace(), Deliver => DeliveryResults,
            |server, token, Deliver { project, settings }| delivery_result(server, project, settings, delivery::Action::Promote, token)))
        .with_route(route!("deliver-pull" => tasks, "Reconcile a pull request's preview or promotion", replace(), Pull => DeliveryResults,
            |server, token, Pull { project, settings, number }| delivery_result(server, project, settings, delivery::Action::Pull { number }, token)))
        .with_route(route!("deliver-drift" => tasks, "Read release drift and retire expired previews", replace(), Deliver => DeliveryResults,
            |server, token, Deliver { project, settings }| delivery_result(server, project, settings, delivery::Action::Drift, token)))
        .with_route(route!(
            "deliver-workflow",
            "Generate GitHub Actions workflow configuration",
            inspect(),
            Workflow => DeliveryResults,
            |server, token, Workflow { project, settings, runner, schedule, no_declaration }| {
                let action = delivery::Action::Workflow { runner, schedule, no_declaration: no_declaration.unwrap_or_default() };
                delivery_result(server, project, settings, action, token)
            }
        ))
        .with_route(project!("state-inspect", "Read stored deployment identities, claims and receipts", inspect(), Named, { environment }, |run, _, declaration, host| {
            report(&inspection::inspect(run, declaration, host, &environment).await?, None)
        }))
        .with_route(project!("state-history", "Read retained deployment revisions", inspect(), History, { environment, limit }, |run, _, declaration, host| {
            report(&crate::state::history(run, declaration, host, &environment, limit).await?, None)
        }))
        .with_route(project!("state-repair" => tasks, "Settle interrupted operations from their native receipts", change(), Repair, {environment, machine}, |run, _, declaration, host| {
            let state = Box::pin(inspection::repair(run, declaration, host, &environment, machine.as_ref())).await?;
            report(&state, state.partial().then_some(CliError::Partial("state recovery operations")))
        }))
        .with_route(project!("state-adopt", "Record the identity of a declared existing machine", change(), Adopt, {environment, machine}, |run, _, declaration, host| {
            report(&Box::pin(inspection::adopt(run, declaration, host, &environment, &machine)).await?, None)
        }))
        .with_route(project!("state-import", "Import a former bucket layout including committed history", change(), Named, { environment }, |run, _, declaration, host| {
            report(&inspection::import(run, declaration, host, &environment).await?, None)
        }))
        .with_route(project!("unlock", "Release a state claim after its previous holder has stopped", replace(), Unlock, { unit }, |run, _, declaration, host| {
            let removed = inspection::unlock(run, declaration, host, &unit).await?;
            report(&Unlocked { unit, removed }, None)
        }))
        .with_route(project!("backup-list", "Read archives retained for the named environment", inspect(), Backup, { environment, database }, |run, _, declaration, host| {
            let database = database.map(|Database { instance, name }| continuity::Database { instance, name });
            report(&archives(run, declaration, &environment, host, database.as_ref()).await?, None)
        }))
        .with_route(project!("backup-create" => tasks, "Archive PostgreSQL databases in the declared recovery store", annotations(false, false, false),
            Backup, {environment, database}, |run, _, declaration, host| {
            let database = database.map(|Database { instance, name }| continuity::Database { instance, name });
            match Box::pin(continuity::backup(run, declaration, &environment, host, database.as_ref())).await {
                Ok(backups) => report(&backups, None),
                Err(DeploymentError::Backup(continuity::BackupError::Independent(backups))) => report(&backups, Some(CliError::Partial("database backups"))),
                Err(error) => Err(error.into()),
            }
        }))
        .with_route(project!("backup-snapshot" => tasks, "Restore a database request in isolation and compare its contents", annotations(false, false, false),
            Recover, {environment, request}, |run, _, declaration, host| {
            report(&continuity::recover(run, declaration, &environment.unwrap_or_default(), host, &request).await?, None)
        }))
        .with_route(project!("backup-verify" => tasks, "Verify a stored archive by restoring it into isolated PostgreSQL", annotations(false, false, false),
            Verify, {environment, database, archive, machine}, |run, _, declaration, host| {
            let Database { instance, name } = database;
            let database = continuity::Database { instance, name };
            report(&verify(run, declaration, &environment, host, &database, archive, machine.as_ref()).await?, None)
        }))
        .with_route(project!("observe-costs", "Read provider tariffs and account billing evidence", inspect(), Costs, {environment, billed}, |run, _, declaration, host| {
            let dates = billed.map(|BillingDates(from, until)| from..until);
            let target = Target::Named(environment);
            let costs = run.bounded(async || observation::cost::read(declaration, &target, host, zirbana_deployment::host::processors()?, dates).await).await?;
            report(&costs, cost_failure(&costs))
        }))
        .with_route(route!(
            "observe-query",
            "Read retained signals or derive service and incident views",
            inspect().open_world(false),
            Query,
            |server, token, Query { project, history, view, since, until, namespace, environment, service, host, deployment, trace, before, limit, baseline }| async move {
                let controller = server.host(project.directory.as_deref())?;
                let file = history_file(&controller, history);
                let mut run = zirbana_deployment::host::Run::new("observe-query", controller.started).with_cancellation(token);
                run.bound(project.within.into_iter().chain(server.0.project.within()).min());
                let filter = Filter { since: since.map(LogTime::get), until: until.map(LogTime::get), namespace, environment, service, host, deployment, trace, before, limit };
                run.bounded(async || report(&search(&file, view.unwrap_or_default(), filter, baseline, Timestamp::now()).await?, None)).await
            }
        ))
        .with_route(route!(
            "observe-probe",
            "Probe one HTTP endpoint and retain the measurement",
            change(),
            Probe,
            |server, token, Probe { project, history, identity, endpoint, method, expect_from, expect_to, headers, timeout }| async move {
                let controller = server.host(project.directory.as_deref())?;
                let mut run = zirbana_deployment::host::Run::new("observe-probe", controller.started).with_cancellation(token);
                run.bound(project.within.into_iter().chain(server.0.project.within()).min());
                run.bounded(async || {
                    let samples = observation::availability::samples(
                        identity.probe(),
                        endpoint,
                        method.unwrap_or(http::Method::GET),
                        headers.into_iter().map(|Header(name, value)| (name, value)).collect(),
                        identity.every.into(),
                        timeout.map_or(core::time::Duration::from_secs(10), Into::into),
                        expect_from.unwrap_or(http::StatusCode::OK)..=expect_to.unwrap_or(http::StatusCode::from_u16(299).unwrap_or(http::StatusCode::IM_USED)),
                    )?;
                    let history = observation::open(&history_file(&controller, history), observation::retention()).await?;
                    let reading = core::pin::pin!(samples).next().await.ok_or(observation::Failure::ProbeUnavailable)?;
                    let measured = observation::availability::sample(&history, reading).await?;
                    report(&measured, measured.sample.failure.is_some().then(|| observation::Failure::ProbeUnavailable.into()))
                })
                .await
            }
        ))
        .with_route(route!(
            "observe-objective",
            "Evaluate recorded availability and alert windows",
            inspect().open_world(false),
            Objective,
            |server, token, Objective { project, history, identity, target, window, until, alerts }| async move {
                let controller = server.host(project.directory.as_deref())?;
                let mut run = zirbana_deployment::host::Run::new("observe-objective", controller.started).with_cancellation(token);
                run.bound(project.within.into_iter().chain(server.0.project.within()).min());
                run.bounded(async || {
                    let history = observation::open_read_only(&history_file(&controller, history)).await?;
                    let rules = alerts.into_iter().map(|rule| rule.0).collect::<Vec<_>>();
                    report(&objective(&history, &identity, target, window, until.map(LogTime::get), &rules).await?, None)
                })
                .await
            }
        ))
        .with_route(
            project!("observe-releases" => tasks, "Import retained release operations into observation history", change(), Releases, {environment, history, otlp}, |run, _, declaration, host| {
                let history = observation::open(&history_file(host, history), observation::retention()).await?;
                let imported = releases(run, &history, otlp.unwrap_or_default(), declaration, &environment, host).await?;
                report(&imported, imported.partial().then(|| observation::Failure::PartialRelease.into()))
            }),
        )
        .with_route(project!("metrics", "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints", change(), Metrics,
            { environment, retain, otlp, history }, |run, _, declaration, host| {
            let target = environment.unwrap_or_default();
            let sampled = metrics::collect(run, declaration, &target, host).await?;
            let retention = retain.unwrap_or_default().then(|| (history_file(host, history), observation::retention()));
            let published = publish(run, &sampled, declaration, &target, Ok(retention), otlp.unwrap_or_default()).await;
            let error = CliError::multiple(published.err().into_iter().chain(sampled.has_failures().then(|| DeploymentError::PartialMetrics.into()))).err();
            report(&sampled, error)
        }))
        .with_route(project!("logs", "Read a bounded tail of container output", inspect(), Logs => Streams,
            {name, environment, tail, timestamps, since, until}, |run, written, declaration, host| {
            let options = LogOptions {
                follow: false, tail: tail.or(Some(100)), timestamps: timestamps.unwrap_or_default(),
                since: since.map(LogTime::get), until: until.map(LogTime::get),
            };
            let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
            let outcome = access::logs(run, declaration, &environment.unwrap_or_default(), host, &name, options, (&mut stdout, &mut stderr)).await;
            let streams = Streams { stdout: stdout.finish(false, None), stderr: stderr.finish(false, None) };
            report(&streams, outcome.err().map(|error| written.attach(error.into())))
        }))
        .with_route(project!("exec", "Run one local command with the app's declared connections", command(), Exec => Execution,
            { app, command, stdin }, |run, _, declaration, host| {
            let command = command.into_iter().map(OsString::from).collect::<Vec<_>>();
            let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
            let outcome = access::command::execute_captured(run, declaration, &app, &command, host, (stdin.as_deref().map(str::as_bytes), &mut stdout, &mut stderr)).await?;
            execution(&Execution::captured(outcome, stdout, stderr, false))
        }))
        .with_route(project!("connect", "Run one command through a deployed target's transport", command(), Connect => Execution,
            { name, environment, command, stdin }, |run, _, declaration, host| {
            let command = command.into_iter().map(OsString::from).collect::<Vec<_>>();
            let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
            let target = environment.unwrap_or_default();
            let outcome = access::connect_captured(run, declaration, &target, host, &name, &command, (stdin.as_deref().map(str::as_bytes), &mut stdout, &mut stderr)).await?;
            execution(&Execution::captured(outcome, stdout, stderr, false))
        }))
        .with_route(route!("session-attach", "Exchange fixture requests over a local session held for the input stream", command(), Session => Execution,
            |server, token, Session { project, stdin }| attach(server, project, stdin, token)))
}

fn view_schema(_: &mut SchemaGenerator) -> Schema {
    let choices = View::VARIANTS.iter().map(|view| Some(view.to_string())).chain([None]).collect::<Vec<_>>();
    json_schema!({ "enum": choices })
}

fn tool<T: JsonSchema + 'static>(name: &'static str, about: &'static str, annotations: ToolAnnotations) -> Tool {
    Tool::new_with_raw(name, Some(about.into()), JsonObject::new()).with_input_schema::<T>().with_annotations(annotations)
}

fn annotations(read_only: bool, destructive: bool, idempotent: bool) -> ToolAnnotations { ToolAnnotations::new().read_only(read_only).destructive(destructive).idempotent(idempotent).open_world(true) }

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

fn encode(value: &impl Serialize) -> Result<Value, CliError> { serde_json::to_value(value).map_err(DeploymentError::from).map_err(CliError::from) }

fn report(value: &impl Serialize, error: Option<CliError>) -> Result<Outcome, CliError> { Ok(response(encode(value)?, error)) }

fn response(value: Value, error: Option<CliError>) -> Outcome {
    match error {
        None => Outcome { result: CallToolResult::structured(value), cancelled: false, has_evidence: true },
        Some(error) => failed(error, Some(value)),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Failure {
    message: String,
    exit_code: u8,
    next: Option<String>,
    partial: Option<Value>,
    cancelled: bool,
    sites: Vec<SourceSite>,
}

#[derive(Serialize)]
struct SourceSite {
    file: String,
    line: NonZero<u32>,
    related: bool,
}

fn failed(error: CliError, partial: Option<Value>) -> Outcome {
    let next = error.recovery().map(|operation| operation.to_string());
    let message = Report::new(&error).to_string();
    let cancelled = error.cancelled();
    let sites = error.sites().into_iter().map(|(site, related)| SourceSite { file: site.0.display().to_string(), line: site.1, related }).collect();
    let exit_code = u8::from(sysexits::ExitCode::from(error));
    let has_evidence = partial.is_some();
    let value = json!(Failure { message, exit_code, next, partial, cancelled, sites });
    Outcome { result: CallToolResult::structured_error(value), cancelled, has_evidence }
}

async fn delivery_result(server: &Server, scope: Scope, settings: Option<delivery::Settings>, action: delivery::Action, token: CancellationToken) -> Result<Outcome, CliError> {
    let host = server.host(scope.directory.as_deref())?;
    let mut run = zirbana_deployment::host::Run::new("deliver", host.started).with_cancellation(token);
    let mut reports = Vec::new();
    let within = scope.within.into_iter().chain(server.0.project.within()).min();
    let result = Box::pin(delivery::reconcile(&mut run, &host, within, settings.unwrap_or_default(), Some(action), |event| {
        reports.push(encode(&event)?);
        Ok(())
    }))
    .await;
    let had_reports = !reports.is_empty();
    let partial = encode(&DeliveryResults { results: reports })?;
    Ok(match result {
        Ok(()) => response(partial, None),
        Err(error) => failed(error, had_reports.then_some(partial)),
    })
}

async fn attach(server: &Server, project: Scope, stdin: Option<String>, token: CancellationToken) -> Result<Outcome, CliError> {
    let host = server.host(project.directory.as_deref())?;
    let within = project.within.into_iter().chain(server.0.project.within()).min().map(Into::into);
    let answer = super::process::attach(&host, stdin, within, token).await.map_err(|source| Operation::Capture.failure(source))?;
    execution(&answer)
}

fn execution(answer: &Execution) -> Result<Outcome, CliError> {
    let value = encode(answer)?;
    let result = if answer.partial() { CallToolResult::structured_error(value) } else { CallToolResult::structured(value) };
    Ok(Outcome { result, cancelled: answer.cancelled(), has_evidence: true })
}
