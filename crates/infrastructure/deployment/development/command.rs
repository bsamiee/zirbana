use core::mem;
use core::str::FromStr;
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
use zirbana::errors::InvalidValue;
use zirbana::program::Destination;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::values::{Form, Source};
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
use crate::application::generated_files::discovery_secrets;
use crate::application::listening;
use crate::definition::branched;
use crate::definition::values::{Inputs, Reader};
use crate::observation::{instrumentation, session_exporter};
use crate::operator::Context;
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(with = "Address", description = "An app, or the process of an app that the command replaces while it runs")]
pub enum Program {
    App(Id<{ Kind::App }>),
    Process(ProcessReference),
}

impl FromStr for Program {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let address = text.parse::<Address>()?;
        ProcessReference::try_from(&address).map(Self::Process).or_else(|_| Id::try_from(&address).map(Self::App))
    }
}

impl From<&Program> for Address {
    fn from(value: &Program) -> Self {
        match value {
            Program::App(app) => app.into(),
            Program::Process(process) => process.into(),
        }
    }
}

impl Program {
    const fn app(&self) -> &Id<{ Kind::App }> {
        match self {
            Self::App(app) | Self::Process(ProcessReference { app, .. }) => app,
        }
    }

    const fn process(&self) -> Option<&ProcessReference> {
        match self {
            Self::App(_) => None,
            Self::Process(process) => Some(process),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn exec(&self, program: &Program, command: &[OsString], console: Option<Console<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let bound = branched(self.document, &self.state().await?)?.map(Document::compile).transpose()?;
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
        let process = program.process().map(|ProcessReference { process: name, .. }| {
            let undeclared = || Undeclared { kind: Kind::Process, name: name.clone(), declared: app.processes().map(|(name, _)| name.clone()).collect() };
            app.process(name).map(|process| (name, process)).ok_or_else(undeclared)
        });
        let process = process.transpose()?;
        let (executable, arguments) = command.split_first().ok_or_else(|| DeploymentError::Destination { name: app.id.name().to_string(), reason: "state the command to run in it".to_owned() })?;

        // --- [SETTINGS]

        let has_headers = self.telemetry().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let is_read = has_headers || discovery_secrets(app) || self.values().command(app, process).requirements().next().is_some();
        let context = self.clone().with_secrets(run.bounded(async || self.application_secrets(is_read).await).await?);
        let (values, held) = (context.values(), &context.secrets);
        let inputs = values.command(app, process);
        let raw = inputs.inputs().iter().filter_map(|input| match (input.destination, &input.content.form) {
            (Destination::Setting(..), Form::Source(Source::Secret(name))) if held.is_ambient() => Some((input.name(), env::var_os(name.to_string()).filter(|value| value.to_str().is_none())?)),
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
        let environment = LocalEnvironment::open(&context, scope, Some(held.clone())).await?;
        let mut attempt = Box::pin(environment.start()).await;
        let outcome = mem::take(&mut attempt.outcome);
        let preparing = async {
            DeploymentError::all(outcome.into_errors())?;
            let trusted = TempDir::new()?;
            let suppliers = environment.suppliers(Reader::Program, &attempt.state).trusting(format!("{}/", trusted.path().display()));
            let connections = suppliers.app(app)?;
            let Inputs { variables, files, .. } = inputs.resolve(&suppliers)?;
            files.into_iter().try_for_each(|file| fs_err::write(file.path, file.content.expose_secret()))?;
            let port = match program.process().zip(attempt.lease.as_ref()) {
                Some((replaced, lease)) => run.bounded(async || lease.addresses.substitute(replaced, document).await).await?,
                None => app.processes().filter_map(|(_, declaration)| app.serving_port(declaration)).exactly_one().ok(),
            };
            let files = app.files.keys().chain(process.iter().flat_map(|(_, replaced)| replaced.files.keys()));
            files.for_each(|path| tracing::warn!(app = %app.id, %path, "a command on this computer does not get the file, which is in the containers of the app alone"));
            let own = attempt.lease.as_ref().map(|lease| &lease.session);
            let identity = ServiceIdentity {
                session: own.map(|own| own.id.to_string()),
                name: Some(app.id.name().to_string()),
                process: process.map(|(name, _)| name.to_string()),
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
