use core::str::FromStr;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;

use futures::FutureExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde_with::DeserializeFromStr;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::values::{Form, Source, View};
use zirbana_placement::selection::Target;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::ServiceIdentity;
use zirbana_terminal::process::{self, ExitStatus, Streams};

use crate::accounts::Secrets;
use crate::accounts::credentials::is_app_variable;
use crate::accounts::requirements::{application_names, unheld};
use crate::application::container::listening;
use crate::application::generated_files::discovery_secrets;
use crate::definition::Definition;
use crate::definition::values::{Inputs, Reader, Values};
use crate::development::checkouts::Stack;
use crate::development::configuration::{interfaces, write_using};
use crate::development::environment::{Attempt, LocalEnvironment, Scope};
use crate::development::settings::Settings;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::observation::{EXPORT_PREFIX, destinations, instrumentation, origin, session_exporter};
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

    pub(crate) async fn exec(&self, run: &Run, definition: &Definition, host: &Host, command: &[OsString], streams: Streams<'_>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let (prepared, session, _trusted) = Box::pin(self.prepare(run, definition, host, command)).await?;
        let stop = match &streams {
            Streams::Inherited => run.cancelled().left_future(),
            Streams::Copied { .. } => run.interrupted().right_future(),
        };
        let interrupted = interruption(run, session.lost(&host.home), stop);
        let ended = {
            let _terminal = run.foreground();
            Box::pin(process::run(prepared, streams, <Stop>::GRACE, interrupted)).await.map_err(DeploymentError::from)
        };
        DeploymentError::interrupted(session.finish(ended.flatten()).await)
    }

    fn declaration<'document>(&'document self, document: &'document Document) -> Result<(&'document App, Option<(&'document Name, &'document Process)>), DeploymentError> {
        let undeclared = |kind, name: &Name, held| DeploymentError::Undeclared { kind, name: name.clone(), held };
        let name = self.app().name();
        let app = document.app(name).ok_or_else(|| undeclared(Kind::App, name, document.apps.iter().map(|held| held.id.name().clone()).collect()))?;
        let process = self.process().map(|reference| {
            let declared = app.process(&reference.process).map(|process| (&reference.process, process));
            declared.ok_or_else(|| undeclared(Kind::Process, &reference.process, app.processes().map(|(name, _)| name.clone()).collect()))
        });
        Ok((app, process.transpose()?))
    }

    async fn prepare(&self, run: &Run, definition: &Definition, host: &Host, command: &[OsString]) -> Result<(Command, Attempt, TempDir), DeploymentError> {
        let document = definition.document();
        let (app, process) = self.declaration(document)?;
        let (program, arguments) = command.split_first().ok_or_else(|| DeploymentError::Destination { name: app.id.name().to_string(), reason: "state the command to run in it".to_owned() })?;
        let stack = Stack::checkout(document, host);

        // --- [SETTINGS]

        let headers = document.telemetry.as_ref().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let view = View { document, environment: None };
        let reader = view.program(&Address::from(self));
        let read = || reader.iter().flat_map(|program| &program.inputs).filter(|input| !matches!(input.destination, Destination::File(..)));
        let needs = headers || read().any(|input| input.content.secrets().next().is_some()) || discovery_secrets(app);
        let reading = async || {
            let shell = Secrets::application_if(document, None, host, needs).await?;
            let settings = Settings::read(EngineHome::User(&host.home), &stack.project.name).await?;
            Ok::<_, DeploymentError>(settings.resolve(document, &shell, Timestamp::MAX).1)
        };
        let held = run.bounded(reading).await?;
        let values = Values { document, environment: None, secrets: &held.names };
        let raw = read().filter_map(|input| match (input.destination, &input.content.form) {
            (Destination::Setting(..), Form::Source(Source::Secret(name))) if held.is_ambient() => Some((input.name(), env::var_os(name.to_string()).filter(|value| value.to_str().is_none())?)),
            _ => None,
        });
        let raw = raw.collect::<BTreeMap<_, _>>();
        let inputs = values.command(app, process).without(&raw);
        let missing = unheld(inputs.requirements(), |name| held.names.contains_key(name), false);
        let refused = inputs.unavailable().into_iter().chain(missing.err().into_iter().flatten());
        DeploymentError::all(refused.map(DeploymentError::from))?;
        let declared = destinations(document, None, None, |name| values.secrets.get(name.as_ref()))?.variables().collect::<Vec<_>>();

        // --- [DEPENDENCIES]

        let writing = async || {
            let described = interfaces(document, host, run.parallel, |process| app.calls(process)).await;
            write_using(document, [app], described, host, run.parallel, &held).await
        };
        run.bounded(writing).await?;
        let scope = Scope::Session(Some([Target::Command(Address::from(self))].into()));
        let environment = run.bounded(async || LocalEnvironment::open(definition, host, stack, scope, Some(held), run.parallel).await).await?;
        let lease = OptionFuture::from(process.map(|_| environment.lease(run))).await.transpose()?;
        let mut session = Box::pin(environment.start(run, lease)).await?;
        let outcome = core::mem::take(&mut session.outcome);
        let connecting = async {
            DeploymentError::all(outcome.into_errors())?;
            let trusted = TempDir::new()?;
            let suppliers = environment.suppliers(Reader::Program, &session.state).trusting(format!("{}/", trusted.path().display()));
            let connections = suppliers.app(app)?;
            let Inputs { variables, files, .. } = environment.values().command(app, process).without(&raw).resolve(&suppliers)?;
            files.into_iter().try_for_each(|file| fs_err::write(file.path, file.content.expose_secret()))?;
            let port = match self.process().zip(session.lease.as_ref()) {
                Some((replaced, lease)) => run.bounded(async || lease.addresses.substitute(replaced).await).await?,
                None => app.processes().filter_map(|(_, declaration)| app.serving_port(declaration)).exactly_one().ok(),
            };
            Ok::<_, DeploymentError>((connections, variables, port, trusted))
        };
        let (connections, variables, port, trusted) = match connecting.await {
            Ok(connected) => connected,
            Err(error) => return session.finish(Err(error)).await,
        };

        // --- [COMMAND]

        let files = app.files.keys().chain(process.iter().flat_map(|(_, replaced)| replaced.files.keys()));
        files.for_each(|path| tracing::warn!(app = %app.id, %path, "a command on this computer does not get the file, which is in the containers of the app alone"));
        let own = session.lease.as_ref().map(|lease| &lease.session);
        let identity = ServiceIdentity {
            session: own.map(|own| own.id.to_string()),
            name: Some(app.id.name().to_string()),
            process: process.map(|(name, _)| name.to_string()),
            instance: Some(format!("{}.{}", app.id.name(), std::process::id())),
            ..origin(&environment.stack.project, None)
        };
        let exporter = match own {
            Some(own) => session_exporter(declared, own.receiver.url(), variables.keys().map(AsRef::as_ref)),
            None => declared,
        };
        let folder = app.source.folder().map_or_else(|| host.root.clone(), |folder| host.root.join(&*folder).components().collect());
        let declared_inputs = application_names(document);
        let inherited = env::vars_os()
            .filter(|(name, _)| !is_app_variable(name) && !name.as_encoded_bytes().starts_with(EXPORT_PREFIX.as_bytes()) && name.to_str().is_none_or(|key| !declared_inputs.contains(key)));
        let mut command = Command::new(program);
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
            Some(cancel) => session.finish(Err(run.ended(cancel))).await,
            None => Ok((command, session, trusted)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn interruption(run: &Run, lost: impl Future<Output = DeploymentError>, stop: impl Future<Output = Cancel>) -> DeploymentError {
    tokio::select! {
        failure = lost => failure,
        cancel = stop => run.ended(cancel),
    }
}
