use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;

use bollard_stubs::models::ContainerCreateBody;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::Timestamp;
use secrecy::SecretString;
use zirbana_catalog::Machine;
use zirbana_document::{Container, Daemon, DockerStart, Document, Environment, Scope};
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::{Docker, DriverError, digest, guest, observed, reached};
use zirbana_drivers::secrets::downloaded;
use zirbana_drivers::supervisor::{self, On, contents, same, timed};
use zirbana_planner::access::endpoint;
use zirbana_planner::docker::{Steps, Wanted, carried, planned, project, wanted};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::guest::{Guest, agent};
use zirbana_planner::plan::{Install, Plan, installed};
use zirbana_planner::secrets;
use zirbana_planner::supervisor::{Change, OWN, Status, located, own, path, prefixed, tend, timer};
use zirbana_providers::cloudflare;
use zirbana_resolver::{Keep, Resources, placed, resolved};
use zirbana_types::{Name, Os, Subject, Vendor};

use super::emit::emitted;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

pub(crate) fn run(environment: &Name, json: bool, host: &Host, token: Option<&SecretString>) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    let bound = processors()?;
    let plan = if let Some(named) = named(&document, environment)? {
        let placement = placed(&document, named).map_err(|refusals| written.refused(refusals))?;
        let wanted = zirbana_resolver::secrets(&document, named, &placement);
        let doppler = iter::chain(&named.forms, &document.forms).any(|form| *form == Vendor::Doppler);
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (document.backend.to_string(), &named.id.name);
            (runtime()?.block_on(downloaded(&project, config, token))?, Subject::Config { project, config: config.clone() })
        } else {
            (BTreeMap::new(), Subject::Backend)
        };
        secrets::unheld(wanted, &held, &within).map_err(|refusals| written.refused(refusals))?;
        if document.forms.contains(&Vendor::Cloudflare)
            && let Some(api) = held.get(cloudflare::TOKEN)
        {
            let store = format!("{}-state", document.backend);
            runtime()?.block_on(async { zirbana_store::checked(&zirbana_store::r2(&store, api).await?, &document.backend).await })?;
        }
        Plan::Placed(placement)
    } else {
        let Resources { containers, daemons: stated, instances: _ } = resolved(&document, SYSTEM).map_err(|refusals| written.refused(refusals))?;
        runtime()?.block_on(async {
            let found = supervisor::found(On::Here, path(SYSTEM), &stated).await?;
            let supervised = located(stated, &found).map_err(|refusals| written.refused(refusals))?;
            let guest = needed(&document, host, !containers.is_empty()).await?;
            let answers = match SYSTEM {
                Os::Macos => matches!(guest, Some(Guest::Made { running: true, edits: _ })),
                Os::Linux => fs_err::tokio::try_exists(endpoint(SYSTEM, &folder(host))).await?,
            };
            let docker = if answers { Some(docker(host).await?) } else { None };
            let restarted = match (&guest, &docker) {
                (Some(Guest::Made { running: true, edits: Some(_) }), Some(docker)) => guest::running(docker).await?,
                (Some(Guest::Make | Guest::Made { running: _, edits: _ }) | None, _) => Vec::new(),
            };
            let steps = match (&docker, containers.is_empty()) {
                (Some(docker), _) => Some(steps(docker, &document.backend, &containers, &[], bound).await?),
                (None, true) => Some(Steps::default()),
                (None, false) => None,
            };
            let (install, daemons) = (install(host).await?, changes(host, &document, environment, &supervised).await?);
            Ok::<_, EngineError>(Plan::Local { guest, restarted, install, containers: steps, daemons })
        })?
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    crate::printed("the plan", text.as_bytes())
}

pub(crate) fn named<'document>(document: &'document Document, environment: &Name) -> Result<Option<&'document Environment>, EngineError> {
    match environment.as_ref() {
        "local" => Ok(None),
        _ => document
            .environments
            .iter()
            .find(|held| held.id.name == *environment)
            .map(Some)
            .ok_or_else(|| EngineError::Absent { environment: environment.clone(), held: document.environments.iter().map(|held| held.id.name.clone()).collect() }),
    }
}

pub(crate) fn folder(host: &Host) -> PathBuf { kept(Scope::User, &host.home.home, Own::Folder) }

pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(None);
    }
    let home = fs_err::tokio::canonicalize(&host.home.home).await?;
    let listed = guest::observed(&folder(host), &host.path).await?;
    Ok(zirbana_planner::guest::guest(&document.local.as_ref().map_or_default(|local| local.docker), &home, listed.as_deref(), needs)?)
}

pub(crate) async fn docker(host: &Host) -> Result<Docker, EngineError> {
    let socket = endpoint(SYSTEM, &folder(host));
    #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument as this process was given it, which no parser writes back")]
    let again = env::args_os().skip(1).chain([OsString::from("--home"), host.home.home.clone().into_os_string(), OsString::from("--path"), host.path.clone()]);
    if matches!(SYSTEM, Os::Linux)
        && let Some(mut again) = accessed(&socket, again).await?
    {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    Ok(reached(&socket).map_err(DriverError::from)?)
}

pub(crate) async fn steps(docker: &Docker, backend: &Name, containers: &[Container<Keep>], parts: &[Machine<Wanted>], bound: NonZero<usize>) -> Result<Steps, EngineError> {
    let (held, networks, listed, volumes) = observed(docker, backend).await?;
    let now = Timestamp::now();
    let wanted = stream::iter(containers)
        .map(async |container| {
            let deadline = carried(backend, container, &held, now)?;
            Ok::<_, EngineError>(wanted(&project(backend), container, ContainerCreateBody::default(), SYSTEM, &digest(docker, &container.image).await?, deadline)?)
        })
        .buffered(bound.get())
        .try_collect::<Vec<_>>()
        .await?;
    planned(&project(backend), &wanted, parts, &held, &networks, &listed, &volumes).map_err(EngineError::Held)
}

pub(crate) async fn install(host: &Host) -> Result<Install, EngineError> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let home = &host.home.home;
    let differs = !same(On::Here, &env::current_exe()?, &kept(Scope::User, home, Own::Engine { version: VERSION })).await?;
    let files = timer(SYSTEM, Scope::User, home, VERSION).map_err(|source| EngineError::Io { operation: Operation::Render, source })?;
    let held = contents(On::Here, files.keys().map(PathBuf::as_path)).await?;
    let name = tend(Scope::User, home);
    let loaded = timed(On::Here, SYSTEM, Scope::User, &name).await?;
    Ok(installed(VERSION, differs, Scope::User, name, files, &held, loaded))
}

pub(crate) async fn changes(host: &Host, document: &Document, local: &Name, daemons: &[Daemon<Keep, Scope>]) -> Result<Vec<Change>, EngineError> {
    let render = |source| EngineError::Io { operation: Operation::Render, source };
    let (held, loaded) = supervisor::observed(On::Here, SYSTEM, &host.home.home, &document.backend, local, daemons).await?;
    let mut changes = zirbana_planner::supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home.home, daemons, &held, &loaded).map_err(render)?;
    if matches!(SYSTEM, Os::Macos) {
        let daemon = agent(&host.home.home).map_err(render)?;
        let name = own(daemon.id.name.as_ref());
        let written = contents(On::Here, [zirbana_planner::supervisor::folder(SYSTEM, Scope::User, &host.home.home).join(format!("{name}.plist")).as_path()]).await?;
        let running = match supervisor::observed_status(On::Here, SYSTEM, Scope::User, &name).await? {
            Status::Unloaded => BTreeMap::new(),
            status @ (Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ }) => BTreeMap::from([((name, Scope::User), status)]),
        };
        let wanted = document.local.as_ref().is_some_and(|stated| stated.docker.start == Some(DockerStart::Login)).then_some(daemon);
        changes.extend(zirbana_planner::supervisor::planned(SYSTEM, OWN, &host.home.home, wanted.as_slice(), &written, &running).map_err(render)?);
    }
    Ok(changes)
}
