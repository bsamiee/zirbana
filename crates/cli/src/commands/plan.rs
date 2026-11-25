//! `zirbana plan [environment]`: what an apply of an environment would change, printed as text or as JSON, with nothing changed (decisions 424,
//! 425, and 490).
//!
//! Of `local`, the engine runs the definition, resolves `local`, sees what it installs of itself and what its guest needs on a Mac, and plans
//! its containers on Docker and its daemons under the supervisor against what each holds. Of a named environment, it places that environment,
//! refuses each secret it wants that its backend's store lacks, and prints what runs on which machine, since no driver reaches a machine before
//! the machine step. The steps `apply` shares sit here, since an apply is this plan carried out.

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
use zirbana_types::{Form, Name, Os, Subject};

use super::emit::emitted;
use crate::{EngineError, Host, Operation, SYSTEM, processors, runtime};

/// Plans an environment and prints the plan.
///
/// A named environment is refused each secret it wants that its backend's store lacks, by name, read where it wants one from the config named for
/// the environment of the Doppler project named for the backend, where its `forms` or the backend's name `doppler.project`, with `token`
/// (decisions 191, 192, and 622, `SHAPE.md` section 03.6), and a store on R2, the bucket `<backend>-state`, that holds no lock of a unit is refused by
/// name (decisions 548 and 620).
pub(crate) fn run(environment: &Name, json: bool, host: &Host, token: Option<&SecretString>) -> Result<(), EngineError> {
    let (written, document) = emitted()?;
    let bound = processors()?;
    let plan = if let Some(named) = named(&document, environment)? {
        let placement = placed(&document, named).map_err(|refusals| written.refused(refusals))?;
        let wanted = zirbana_resolver::secrets(&document, named, &placement);
        let doppler = iter::chain(&named.forms, &document.forms).any(|form| *form == Form::Doppler);
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (document.backend.to_string(), &named.id.name);
            (runtime()?.block_on(downloaded(&project, config, token))?, Subject::Config { project, config: config.clone() })
        } else {
            (BTreeMap::new(), Subject::Backend)
        };
        secrets::unheld(wanted, &held, &within).map_err(|refusals| written.refused(refusals))?;
        // The backend's store on R2 holds a lock of a unit, or is refused by name (decision 548).
        if document.forms.contains(&Form::Cloudflare)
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
            // Docker answers where the guest runs, or on Linux where its socket is, since a plan installs and starts nothing, and a backend of no
            // container plans nothing on a Docker that does not answer, which `apply` then leaves as it is (decision 208).
            let answers = match SYSTEM {
                Os::Macos => matches!(guest, Some(Guest::Made { running: true, edits: _ })),
                Os::Linux => fs_err::tokio::try_exists(endpoint(SYSTEM, &folder(host))).await?,
            };
            let docker = if answers { Some(docker(host).await?) } else { None };
            // Each container a planned restart of a running guest stops, named before `apply` stops it (decision 515).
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

/// The named environment of the document a command names, none for `local`, and a refusal naming every environment it holds where it holds none
/// of that name.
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

/// The engine's folder of user scope (decision 205).
pub(crate) fn folder(host: &Host) -> PathBuf { kept(Scope::User, &host.home.home, Own::Folder) }

/// What the engine's guest needs on a Mac for the size `docker` of `local` states and the release the engine pins, for a command that `needs`
/// Docker or not and the user's home read through its links, and none on Linux or where the command leaves the guest as it is (decisions 205,
/// 208, 210, and 429).
pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, EngineError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(None);
    }
    let home = fs_err::tokio::canonicalize(&host.home.home).await?;
    let listed = guest::observed(&folder(host), &host.path).await?;
    Ok(zirbana_planner::guest::guest(&document.local.as_ref().map_or_default(|local| local.docker), &home, listed.as_deref(), needs)?)
}

/// Docker of this computer: the guest's on a Mac, and the system's daemon on Linux, installed where absent, which runs this command again in its
/// place under group `docker`, with every argument it was given after the engine and its home and `PATH` after them, which replace any it was
/// given, where its socket refuses this process (decisions 203, 204, and 396).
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

/// The steps that bring a backend's containers on Docker to those resolved and to its development `parts`, each image's digest read and each
/// expiring container's deadline carried at this instant, at most `bound` digests read at once (decisions 217, 226, 432, and 460).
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

/// What `apply` of `local` installs of this engine under the user's home, against the copy and the timer's files this computer holds and whether
/// its supervisor loaded the timer (decision 488).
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

/// The changes that bring a backend's daemons of `local` under this computer's supervisor to those resolved, each program from `/` as [`located`]
/// gives it, from the files and jobs it holds (decision 235), and on a Mac the change of the guest's agent, wanted where `docker` of `local`
/// states `start: 'login'` (decision 209).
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
