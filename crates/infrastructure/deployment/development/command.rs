use core::mem;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;

use futures::FutureExt;
use itertools::Itertools;
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde_with::DeserializeFromStr;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana::app::App;
use zirbana::declaration::Undeclared;
use zirbana::program::Destination;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::values::Source;
use zirbana_placement::selection::Target;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::export::VARIABLE_PREFIX;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{self, ExitStatus};

use super::configuration::interfaces;
use super::environment::{Attempt, LocalEnvironment, Scope};
use crate::accounts::credentials::is_app_variable;
use crate::accounts::requirements::{application_names, unheld};
use crate::application::listening;
use crate::application::sources::discovery_secrets;
use crate::definition::branched;
use crate::definition::values::{Inputs, Reader, Suppliers};
use crate::observation::{instrumentation, session_exporter};
use crate::operator::Context;
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, strum::EnumTryAs, DeserializeFromStr, JsonSchema)]
#[schemars(with = "Address", description = "An app, or the process of an app that the command replaces while it runs")]
pub enum Program {
    App(Id<{ Kind::App }>),
    Process(ProcessReference),
}

zirbana::references! {
    Program as "an app or a process of one, such as `app:shop/process:web`" {
        [App(app)] = { Program::App(app) }
        [App(app) / Process(process)] = { Program::Process(ProcessReference { app, process }) }
    }
}

impl Program {
    const fn app(&self) -> &Id<{ Kind::App }> {
        match self {
            Self::App(app) | Self::Process(ProcessReference { app, .. }) => app,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn exec(&self, program: &Program, command: &[OsString], console: Option<Console<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let bound = branched(self.document, &self.state().await?).map(Document::compile).transpose()?;
        let context = bound.as_ref().map_or_else(|| self.clone(), |bound| Context::new(self.run, self.host, bound.document()).with_positions(self.positions));
        let (prepared, attempt, _trusted) = Box::pin(context.prepare(program, command)).await?;
        let stop = match &console {
            None => self.run.cancelled().left_future(),
            Some(_) => self.run.interrupted().right_future(),
        };
        let interrupted = async {
            tokio::select! {
                failure = attempt.lost(&self.host.home) => failure,
                cancel = stop => self.run.ended(cancel),
            }
        };
        let ended = {
            let _terminal = self.run.foreground();
            Box::pin(process::run(prepared, console, <Stop>::GRACE, interrupted)).await.map_err(DeploymentError::from)
        };
        DeploymentError::interrupted(attempt.finish(ended.flatten()).await)
    }

    async fn prepare(&self, program: &Program, command: &[OsString]) -> Result<(Command, Attempt, TempDir), DeploymentError> {
        let (Context { run, host, .. }, document) = (self, self.document);
        let app = self.require::<App>(program.app())?;
        let process = program.try_as_process_ref().map(|ProcessReference { process: name, .. }| Ok::<_, Undeclared>((name, app.declared(name)?)));
        let process = process.transpose()?;
        let name = process.map(|(name, _)| name);
        let (executable, arguments) = command.split_first().ok_or_else(|| DeploymentError::refused(app.id.name(), "state the command to run in it"))?;

        // --- [SETTINGS]

        let has_headers = self.telemetry().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let is_read = has_headers || discovery_secrets(app) || self.values().command(app, name).requirements().next().is_some();
        let context = run.bounded(async || self.with_settings(is_read).await).await?;
        let (values, held) = (context.values(), &context.secrets);
        let inputs = values.command(app, name);
        let raw = inputs.inputs().iter().filter_map(|input| match (input.destination, input.content.source()) {
            (Destination::Setting(..), Some(Source::Secret(name))) if held.is_ambient() => Some((input.name(), env::var_os(name.to_string()).filter(|value| value.to_str().is_none())?)),
            _ => None,
        });
        let raw = raw.collect::<BTreeMap<_, _>>();
        let inputs = inputs.without(&raw);
        let missing = unheld(inputs.requirements(), |name| held.names.contains_key(name), false);
        let refused = inputs.unavailable().into_iter().chain(missing.err().into_iter().flatten());
        DeploymentError::all(refused.map(DeploymentError::from))?;
        let declared = values.destinations(None)?.variables().collect::<Vec<_>>();

        // --- [COMMAND]

        let writing = async || {
            let described = interfaces(document, host, run.parallel, |process| app.calls(process)).await;
            context.write_readers(&[app], described, |_, _| ()).await
        };
        run.bounded(writing).await?;
        let scope = Scope::Session(Some([Target::Command(Address::from(program))].into()));
        let environment = run.bounded(async || LocalEnvironment::select(&context, scope).await).await?;
        let mut attempt = Box::pin(environment.start()).await;
        let outcome = mem::take(&mut attempt.outcome);
        let preparing = async {
            DeploymentError::all(outcome.into_errors())?;
            let trusted = TempDir::new()?;
            let suppliers = environment.suppliers(Reader::Program, &attempt.state).trusting(format!("{}/", trusted.path().display()));
            let connections = suppliers.connections(app)?;
            let Inputs { variables, files, .. } = inputs.resolve(&suppliers)?;
            files.into_iter().try_for_each(|file| fs_err::write(file.path, file.content.expose_secret()))?;
            let port = match program.try_as_process_ref().zip(attempt.lease.as_ref()) {
                Some((replaced, lease)) => run.bounded(async || lease.substitute(replaced, document).await).await?,
                None => app.processes().filter_map(|(_, declaration)| app.serving_port(declaration)).exactly_one().ok(),
            };
            let files = app.files.keys().chain(process.iter().flat_map(|(_, replaced)| replaced.files.keys()));
            files.for_each(|path| tracing::warn!(app = %app.id, %path, "a command on this computer does not get the file, which is in the containers of the app alone"));
            let own = attempt.lease.as_ref().map(|lease| &lease.session);
            let identity = ServiceIdentity {
                session: own.map(|own| own.id.to_string()),
                name: Some(app.id.name().to_string()),
                process: name.map(ToString::to_string),
                instance: Some(format!("{}.{}", app.id.name(), std::process::id())),
                ..self.origin()
            };
            let exporter = match own {
                Some(own) => session_exporter(declared, own.receiver.url(), variables.keys().map(AsRef::as_ref)),
                None => declared,
            };
            let folder = app.source.folder().map_or_else(|| host.root.clone(), |folder| host.root.join(&*folder).components().collect());
            let declared_inputs = application_names(document);
            let inherited = env::vars_os()
                .filter(|(name, _)| !is_app_variable(name) && !name.as_encoded_bytes().starts_with(VARIABLE_PREFIX.as_bytes()) && name.to_str().is_none_or(|key| !declared_inputs.contains(key)));
            let mut command = Command::new(executable);
            command
                .args(arguments)
                .current_dir(&folder)
                .env_clear()
                .envs(inherited)
                .env("PWD", &folder)
                .env("PATH", &host.path)
                .envs(instrumentation(&identity, &exporter, &app.source))
                .envs(port.map(listening))
                .envs(connections.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())))
                .envs(&raw)
                .envs(variables.iter().map(|(name, value)| (name, value.expose_secret())))
                .envs(port.filter(|_| process.is_some()).map(listening));
            match run.interrupted().now_or_never() {
                Some(cancel) => Err(run.ended(cancel)),
                None => Ok((command, trusted)),
            }
        };
        match preparing.await {
            Ok((command, trusted)) => Ok((command, attempt, trusted)),
            Err(error) => attempt.finish(Err(error)).await,
        }
    }
}
