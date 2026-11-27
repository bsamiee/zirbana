use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::io::ErrorKind;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;

use bollard_stubs::models::{ContainerInspectResponse, ContainerSummary, Network, Volume};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::Machine;
use zirbana_document::{Container, Daemon, DockerStart, Document};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::{Docker, daemon, guest, reached, sweep};
use zirbana_drivers::registry::read;
use zirbana_drivers::supervisor::{self, Observed, On, contents, same, timed};
use zirbana_planner::PlanError;
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Gateway, Image, Steps, Wanted, endpoint, images, planned, project, wanted};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::plan::{Install, installed};
use zirbana_planner::supervisor::{Change, OWN, Status, own, prefixed, tend, timer};
use zirbana_resolver::Keep;
use zirbana_types::{AuthConfig, AuthConfigError, Name, Os, Refusal, Scope};

use crate::error::{EngineError, Operation};
use crate::host::{Host, SYSTEM};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(None);
    }
    let home = fs_err::tokio::canonicalize(&host.home.home).await?;
    let listed = guest::observed(&host.home.home, &host.path).await?;
    Ok(zirbana_planner::docker::guest::guest(&document.local.docker, &home, listed.as_deref(), needs)?)
}

pub(crate) async fn docker(host: &Host) -> Result<Option<(Docker, zirbana_planner::docker::Daemon)>, EngineError> {
    let socket = endpoint(SYSTEM, &host.home.home);
    let accessing = match SYSTEM {
        Os::Linux => {
            #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument as this process was given it, which no parser writes back")]
            let again = env::args_os().skip(1);
            Some(accessed(&host.home.home, &socket, again).await)
        }
        Os::Macos => None,
    };
    if let Some(Err(DriverError::Stopped { socket: _ })) = accessing {
        return Ok(None);
    }
    if let Some(mut again) = accessing.transpose()?.flatten() {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    let docker = reached(&socket)?;
    let answered = daemon(&docker).await;
    if let Err(DriverError::Unreached { socket: _, source }) = &answered
        && matches!(source.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound)
    {
        return Ok(None);
    }
    Ok(Some((docker, answered?)))
}

pub(crate) async fn steps(
    host: &Host,
    backend: &Name,
    containers: &[Container<Keep>],
    parts: &[Machine<Wanted>],
    observed: &(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>, Vec<Volume>),
    gateway: Gateway,
    bound: NonZero<usize>,
) -> Result<Steps, EngineError> {
    let (held, networks, listed, volumes) = observed;
    let ids = held.iter().filter_map(|container| container.id.as_deref());
    let (records, unread): (Vec<_>, Vec<_>) = stream::iter(ids)
        .map(async |id| sweep::held(&kept(Scope::User, &host.home.home, Own::Deadline { id })).await.map(|stored| stored.map(|record| (id.to_owned(), record))))
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    let records = NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let answered = pulls(containers.iter().map(|container| &container.image), host.auth_config.as_ref(), bound).await?;
    let (project, now) = (project(backend), Timestamp::now());
    #[expect(clippy::indexing_slicing, reason = "`pulls` answers an image of every reference it reads, and it read each container's")]
    let wanted = containers.iter().map(|container| wanted(&project, container, gateway, &answered[&container.image], now, held, &records)).collect::<Result<Vec<_>, _>>()?;
    Ok(planned(&project, &wanted, parts, held, networks, listed, volumes)?)
}

pub(crate) async fn pulls<'read, I>(references: I, held: Option<&SecretString>, bound: NonZero<usize>) -> Result<HashMap<&'read Reference, Image>, EngineError>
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

pub(crate) async fn install(host: &Host, daemons: &[Daemon<Keep, Scope>]) -> Result<Vec<Install>, EngineError> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let (home, running) = (&host.home.home, env::current_exe()?);
    let system = daemons.iter().any(|daemon| matches!(daemon.scope, Scope::System)).then_some(Scope::System);
    stream::iter(iter::chain([Scope::User], system))
        .then(async |scope| {
            let differs = !same(On::Here(SYSTEM), &running, &kept(scope, home, Own::Engine { version: VERSION })).await?;
            let files = timer(SYSTEM, scope, home, VERSION)?;
            let held = contents(On::Here(SYSTEM), files.keys().map(PathBuf::as_path)).await?;
            let name = tend(scope, home);
            let loaded = timed(On::Here(SYSTEM), scope, &name).await?;
            Ok::<_, EngineError>(installed(VERSION, differs, scope, name, files, &held, loaded))
        })
        .try_collect()
        .await
}

pub(crate) async fn changes(refused: impl FnOnce(NEVec<Refusal>) -> EngineError, host: &Host, document: &Document, local: &Name, daemons: &[Daemon<Keep, Scope>]) -> Result<Vec<Change>, EngineError> {
    let Observed { held, loaded, nofile } = supervisor::observed(On::Here(SYSTEM), &host.home.home, &document.backend, local, daemons).await?;
    zirbana_planner::supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home.home, nofile, daemons, &held, &loaded).map_err(|error| {
        if let PlanError::Refused(refusals) = error {
            return refused(refusals);
        }
        EngineError::from(error)
    })
}

pub(crate) async fn agent(host: &Host, document: &Document) -> Result<Vec<Change>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(Vec::new());
    }
    let home = &host.home.home;
    let daemon = zirbana_planner::docker::guest::agent(home)?;
    let name = own(daemon.id.name.as_ref());
    let written = contents(On::Here(SYSTEM), [zirbana_planner::supervisor::folder(SYSTEM, Scope::User, home).join(format!("{name}.plist")).as_path()]).await?;
    let running = match supervisor::observed_status(On::Here(SYSTEM), Scope::User, &name).await? {
        Status::Unloaded => BTreeMap::new(),
        status @ (Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ }) => BTreeMap::from([((name, Scope::User), status)]),
    };
    let wanted = (document.local.docker.start == Some(DockerStart::Login)).then_some(daemon);
    Ok(zirbana_planner::supervisor::planned(SYSTEM, OWN, home, None, wanted.as_slice(), &written, &running)?)
}
