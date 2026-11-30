use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_document::{Container, Daemon, DockerStart, Document, Name, Os, Refusal, SYSTEM, Scope, Subject};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::{Docker, daemon, guest, sweep};
use zirbana_drivers::registry::read;
use zirbana_drivers::supervisor::{self, On, contents, digested, timed};
use zirbana_plan::Keep;
use zirbana_plan::folder::{EngineHome, OWN, Own, kept};
use zirbana_planner::PlannerError;
use zirbana_planner::docker::guest::Guest;
use zirbana_planner::docker::{Gateway, Image, Observed, Project, Steps, Wanted, endpoint, images, planned, wanted};
use zirbana_planner::plan::{Install, installed};
use zirbana_planner::supervisor::{Change, Status, filed, own, prefixed, tend, timer};
use zirbana_types::{AuthConfig, AuthConfigError};

use crate::error::{EngineError, Operation};
use crate::host::Host;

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
    let accessing = match SYSTEM {
        Os::Linux => Some(accessed(&host.home.home, &endpoint(SYSTEM, EngineHome::User(&host.home.home))).await),
        Os::Macos => None,
    };
    if let Some(Err(DriverError::Stopped { socket: _ })) = accessing {
        return Ok(None);
    }
    if let Some(mut again) = accessing.transpose()?.flatten() {
        return Err(EngineError::Io { operation: Operation::Regroup, source: again.exec() });
    }
    let Some(docker) = zirbana_drivers::docker::local(SYSTEM, EngineHome::User(&host.home.home)).await? else { return Ok(None) };
    let daemon = daemon(&docker).await?;
    Ok(Some((docker, daemon)))
}

pub(crate) async fn steps(
    host: &Host,
    project: &Project,
    containers: &[Container<Keep>],
    parts: &[NEVec<Wanted>],
    observed: &Observed,
    gateway: Gateway,
    bound: NonZero<usize>,
) -> Result<Steps, EngineError> {
    let Observed { containers: held, networks: _, listed: _, volumes: _ } = observed;
    let ids = held.iter().filter_map(|container| container.id.as_deref());
    let (records, unread): (Vec<_>, Vec<_>) = stream::iter(ids)
        .map(async |id| sweep::held(&kept(EngineHome::User(&host.home.home), Own::Deadline { id })).await.map(|stored| stored.map(|record| (id.to_owned(), record))))
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    let records = NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let answered = pulls(containers.iter().map(|container| &container.image), host.auth_config.as_ref(), bound).await?;
    let now = Timestamp::now();
    #[expect(clippy::indexing_slicing, reason = "`pulls` answers an image of every reference it reads, and it read each container's")]
    let wanted = containers.iter().map(|container| wanted(project, container, gateway, &answered[&container.image], now, held, &records)).collect::<Result<Vec<_>, _>>()?;
    Ok(planned(project, &wanted, parts, observed)?)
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
            let home = EngineHome::new(scope, home);
            let copy = kept(home, Own::Engine { version: VERSION });
            let differs = digested(On::Here(SYSTEM), &running).await? != digested(On::Here(SYSTEM), &copy).await?;
            let files = timer(SYSTEM, home)?;
            let held = contents(On::Here(SYSTEM), files.keys().map(PathBuf::as_path)).await?;
            let state = timed(On::Here(SYSTEM), scope, &tend(home)).await?;
            Ok::<_, EngineError>(installed(home, differs, files, &held, state))
        })
        .try_collect()
        .await
}

pub(crate) async fn changes(
    refused: impl FnOnce(NEVec<Refusal>) -> EngineError,
    host: &Host,
    document: &Document,
    local: &Name,
    daemons: &[Daemon<Keep, Scope>],
    bound: NonZero<usize>,
) -> Result<Vec<Vec<Change>>, EngineError> {
    let observed = supervisor::observed(On::Here(SYSTEM), &host.home.home, &document.backend, local, daemons, bound).await?;
    zirbana_planner::supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home.home, daemons, &observed, &Subject::Local).map_err(|errors| {
        if let PlannerError::Plan(zirbana_plan::PlanError::Refused(refusals)) = errors.first() {
            return refused(refusals.clone());
        }
        EngineError::from(errors)
    })
}

pub(crate) async fn agent(host: &Host, start: Option<DockerStart>) -> Result<Vec<Vec<Change>>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(Vec::new());
    }
    let home = &host.home.home;
    let daemon = zirbana_planner::docker::guest::agent(home)?;
    let name = own(daemon.id.name().as_ref());
    let held = contents(On::Here(SYSTEM), [filed(SYSTEM, EngineHome::User(home), &name, daemon.keep.start).as_path()]).await?;
    let shown = supervisor::shown(On::Here(SYSTEM), Scope::User, &name).await?;
    let loaded = match shown.status {
        Status::Unloaded => BTreeMap::new(),
        Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => BTreeMap::from([((name, Scope::User), shown)]),
    };
    let wanted = matches!(start, Some(DockerStart::Login)).then_some(daemon);
    let observed = zirbana_planner::supervisor::Observed { held, loaded, ..Default::default() };
    Ok(zirbana_planner::supervisor::planned(SYSTEM, OWN, home, wanted.as_slice(), &observed, &Subject::Local)?)
}
