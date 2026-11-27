use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::Machine;
use zirbana_document::{Container, Daemon, DockerStart, Document, Environment, Source};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::{Docker, daemon, guest, observed, reached, sweep};
use zirbana_drivers::registry::read;
use zirbana_drivers::secrets::downloaded;
use zirbana_drivers::supervisor::{self, Observed, On, contents, same, timed};
use zirbana_planner::docker::guest::{Guest, agent};
use zirbana_planner::docker::{Image, Steps, Wanted, endpoint, images, planned, project, wanted};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::plan::{Install, Local, Plan, installed, unheld};
use zirbana_planner::supervisor::{Change, OWN, Status, located, own, path, prefixed, tend, timer};
use zirbana_providers::cloudflare;
use zirbana_resolver::{Keep, Resources, placed, resolved};
use zirbana_types::{AuthConfig, AuthConfigError, DOCKER_AUTH_CONFIG, Kind, Name, Os, Scope, Subject, Vendor, reserved};

use super::emit::emitted;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run(environment: &Name, json: bool, host: &Host, token: Option<&SecretString>) -> Result<(), EngineError> {
    let (written, document) = emitted(&host.home.home)?;
    let bound = processors()?;
    let plan = if let Some(named) = named(&document, environment)? {
        let placement = placed(&document, named).map_err(|refusals| written.refused(refusals))?;
        let wanted = zirbana_resolver::secrets(&document, named, &placement);
        let doppler = iter::chain(&named.forms, &document.forms).any(|form| *form == Vendor::Doppler);
        runtime()?.block_on(async {
            #[cfg_attr(
                dylint_lib = "rasm_lints",
                expect(stringly_typed_value, reason = "A config's secrets are keyed by the variable names their writers chose, and the engine reads the two its vendors' readers name")
            )]
            let (held, within) = if doppler && !wanted.is_empty() {
                let (project, config) = (document.backend.to_string(), &named.id.name);
                (downloaded(&project, config, token).await?, Subject::Config { project, config: config.clone() })
            } else {
                (BTreeMap::new(), Subject::Backend)
            };
            unheld(wanted, &held.keys().cloned().collect(), &within).map_err(|refusals| written.refused(refusals))?;
            if document.forms.contains(&Vendor::Cloudflare)
                && let Some(api) = held.get(cloudflare::TOKEN)
            {
                zirbana_store::checked(&zirbana_store::r2(document.backend.clone(), api).await?).await?;
            }
            let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
            let apps = document.apps.iter().filter(|app| running.contains(&app.id)).filter_map(|app| match &app.source {
                Source::Image(zirbana_document::Image { reference }) => Some(reference),
                Source::Base(_) | Source::Files(_) => None,
            });
            let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps);
            let images = pulls(references, held.get(DOCKER_AUTH_CONFIG), bound).await?.into_values().collect();
            Ok::<_, EngineError>(Plan::Placed { placement, images })
        })?
    } else {
        let Resources { containers, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
        runtime()?.block_on(async {
            let found = supervisor::found(On::Here(SYSTEM), path(SYSTEM), &stated).await?;
            let supervised = located(stated, &found).map_err(|refusals| written.refused(refusals))?;
            let guest = needed(&document, host, !containers.is_empty()).await?;
            let answers = match SYSTEM {
                Os::Macos => matches!(guest, Some(Guest::Made { running: true, edits: _ })),
                Os::Linux => fs_err::tokio::try_exists(endpoint(SYSTEM, &host.home.home)).await?,
            };
            let docker = if answers { Some(docker(host).await?) } else { None };
            let restarted = match (&guest, &docker) {
                (Some(Guest::Made { running: true, edits: Some(_) }), Some(docker)) => guest::running(docker).await?,
                (Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None, _) => Vec::new(),
            };
            let steps = match (&docker, containers.is_empty()) {
                (Some(docker), _) => Some(steps(docker, host, &document.backend, &containers, &[], bound).await?),
                (None, true) => Some(Steps::default()),
                (None, false) => None,
            };
            let (install, daemons) = (install(host).await?, changes(host, &document, environment, &supervised).await?);
            Ok::<_, EngineError>(Plan::Local(Local { guest, restarted, install, containers: steps, daemons }))
        })?
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    crate::printed("the plan", text.as_bytes())
}

pub(crate) fn named<'document>(document: &'document Document, environment: &Name) -> Result<Option<&'document Environment>, EngineError> {
    let local = reserved(Kind::Environment).is_some_and(|word| environment.as_ref() == word);
    match (local, document.environments.iter().find(|held| held.id.name == *environment)) {
        (true, _) => Ok(None),
        (false, Some(held)) => Ok(Some(held)),
        (false, None) => Err(EngineError::Absent { environment: environment.clone(), held: document.environments.iter().map(|held| held.id.name.clone()).collect() }),
    }
}

pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(None);
    }
    let home = fs_err::tokio::canonicalize(&host.home.home).await?;
    let listed = guest::observed(&host.home.home, &host.path).await?;
    Ok(zirbana_planner::docker::guest::guest(&document.local.docker, &home, listed.as_deref(), needs)?)
}

pub(crate) async fn docker(host: &Host) -> Result<Docker, EngineError> {
    let socket = endpoint(SYSTEM, &host.home.home);
    #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument as this process was given it, which no parser writes back")]
    let again = env::args_os().skip(1);
    if matches!(SYSTEM, Os::Linux)
        && let Some(mut again) = accessed(&host.home.home, &socket, again).await?
    {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    Ok(reached(&socket)?)
}

pub(crate) async fn steps(docker: &Docker, host: &Host, backend: &Name, containers: &[Container<Keep>], parts: &[Machine<Wanted>], bound: NonZero<usize>) -> Result<Steps, EngineError> {
    let ((held, networks, listed, volumes), gateway) = (observed(docker, backend, bound).await?, daemon(docker).await?.gateway);
    let ids = held.iter().filter_map(|container| container.id.as_deref());
    let records = stream::iter(ids)
        .map(async |id| Ok::<_, DriverError>(sweep::held(&kept(Scope::User, &host.home.home, Own::Deadline { id })).await?.map(|record| (id.to_owned(), record))))
        .buffered(bound.get())
        .try_filter_map(async |record| Ok(record))
        .try_collect::<BTreeMap<_, _>>()
        .await?;
    let answered = pulls(containers.iter().map(|container| &container.image), host.auth_config.as_ref(), bound).await?;
    let (project, now) = (project(backend), Timestamp::now());
    #[expect(clippy::indexing_slicing, reason = "`pulls` answers an image of every reference it reads, and it read each container's")]
    let wanted = containers.iter().map(|container| wanted(&project, container, gateway, &answered[&container.image], now, &held, &records)).collect::<Result<Vec<_>, _>>()?;
    Ok(planned(&project, &wanted, parts, &held, &networks, &listed, &volumes)?)
}

async fn pulls<'read, I>(references: I, held: Option<&SecretString>, bound: NonZero<usize>) -> Result<HashMap<&'read Reference, Image>, EngineError>
where I: IntoIterator<Item = &'read Reference> {
    let decoded = held.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse::<AuthConfig>());
    let anonymous = AuthConfig::default();
    let config = match &decoded {
        Ok(config) => config,
        Err(AuthConfigError::Unread { path: _, category: _ } | AuthConfigError::Refused(_)) => &anonymous,
    };
    let answers = read(references, config, bound).await?;
    Ok(images(answers.iter().map(|(reference, pull)| (*reference, pull)), decoded.as_ref())?)
}

pub(crate) async fn install(host: &Host) -> Result<Install, EngineError> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let home = &host.home.home;
    let differs = !same(On::Here(SYSTEM), &env::current_exe()?, &kept(Scope::User, home, Own::Engine { version: VERSION })).await?;
    let files = timer(SYSTEM, Scope::User, home, VERSION)?;
    let held = contents(On::Here(SYSTEM), files.keys().map(PathBuf::as_path)).await?;
    let name = tend(Scope::User, home);
    let loaded = timed(On::Here(SYSTEM), Scope::User, &name).await?;
    Ok(installed(VERSION, differs, Scope::User, name, files, &held, loaded))
}

pub(crate) async fn changes(host: &Host, document: &Document, local: &Name, daemons: &[Daemon<Keep, Scope>]) -> Result<Vec<Change>, EngineError> {
    let Observed { held, loaded, nofile } = supervisor::observed(On::Here(SYSTEM), &host.home.home, &document.backend, local, daemons).await?;
    let mut changes = zirbana_planner::supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home.home, nofile, daemons, &held, &loaded)?;
    if matches!(SYSTEM, Os::Macos) {
        let daemon = agent(&host.home.home)?;
        let name = own(daemon.id.name.as_ref());
        let written = contents(On::Here(SYSTEM), [zirbana_planner::supervisor::folder(SYSTEM, Scope::User, &host.home.home).join(format!("{name}.plist")).as_path()]).await?;
        let running = match supervisor::observed_status(On::Here(SYSTEM), Scope::User, &name).await? {
            Status::Unloaded => BTreeMap::new(),
            status @ (Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ }) => BTreeMap::from([((name, Scope::User), status)]),
        };
        let wanted = (document.local.docker.start == Some(DockerStart::Login)).then_some(daemon);
        changes.extend(zirbana_planner::supervisor::planned(SYSTEM, OWN, &host.home.home, None, wanted.as_slice(), &written, &running)?);
    }
    Ok(changes)
}
