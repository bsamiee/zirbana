use core::cell::OnceCell;
use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{io, process, slice};

use futures::future::{self, OptionFuture};
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use serde::Deserialize;
use serde_with::serde_as;
use zirbana_catalog::{Property, Use, form, instance, interface, ports};
use zirbana_document::Request;
use zirbana_drivers::docker::{Docker, changed, daemon, inspected};
use zirbana_drivers::share::postgres::{Fixture, Template, fixed, numbered, read, templated};
use zirbana_drivers::share::{Procedure, carried, planned};
use zirbana_drivers::{DriverError, locked};
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, Formed, Observed, Project, containers, network, parts};
use zirbana_planner::folder::{Home, Own, kept};
use zirbana_planner::session::{Label, fixture_owner};
use zirbana_planner::share::{FIXTURE_REPLICAS, Wanted, template};
use zirbana_planner::variables::{Connection, outputs};
use zirbana_store::{Holds, Part, Record, StoreError, drawn, ported, shared};
use zirbana_types::{Category, ExternallyTagged, Generated, Name};

use crate::commands::up::redrawn;
use crate::error::EngineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Instance {
    #[default]
    Shared,
    Own,
}

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asked {
    #[serde_as(as = "ExternallyTagged<Request>")]
    request: Request,
    #[serde(default)]
    instance: Instance,
}

#[derive(Debug)]
pub(super) struct Held {
    copy: String,
    instance: Name,
    server: zirbana_store::Instance,
    own: Option<(Project, NEVec<String>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn cleared(docker: &Docker, project: &Project, names: &NEVec<String>) -> Result<(), NEVec<DriverError>> {
    let removals = future::join_all(names.iter().map(|container| Box::pin(changed(docker, Change::Remove { name: container.clone() })))).await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
    Box::pin(changed(docker, Change::RemoveNetwork { name: network(project).name })).await
}

pub(super) async fn started(
    docker: &Docker,
    home: &Path,
    label: &Label,
    handle: u64,
    root: &OnceCell<PathBuf>,
    asked: &Asked,
    bound: NonZero<usize>,
) -> Result<(Held, Vec<(Property, SecretString)>), EngineError> {
    let unfixed = |category| Err(EngineError::Unfixed { category });
    let postgres = match &asked.request {
        Request::Postgres(postgres) => postgres,
        Request::Bucket(_) => return unfixed(Category::ObjectStorage),
        Request::Cache => return unfixed(Category::Cache),
        Request::Kv => return unfixed(Category::KeyValue),
        Request::Stream(_) => return unfixed(Category::Stream),
        Request::Identity(_) => return unfixed(Category::Identity),
        Request::Queue(_) | Request::Receive(_) => return unfixed(Category::Queue),
    };
    let (category, member) = interface(Category::RelationalDatabase).instance;
    let (instance, machined) = (instance(category), form(category, member).ok_or(EngineError::Formless { category, member })?);
    let unrecorded = || EngineError::from(PlanError::Unrecorded { instance: instance.clone() });
    let folder = match (&postgres.structure, root.get()) {
        (None, _) => None,
        (Some(structure), Some(held)) => Some(held.join(&*structure.folder)),
        (Some(structure), None) => {
            let engine_home = home.to_owned();
            let walked = tokio::task::spawn_blocking(move || -> io::Result<PathBuf> {
                let working = fs_err::canonicalize(".")?;
                let entries = working.ancestors().map(|ancestor| (ancestor, kept(Home::User(&engine_home), Own::Root { root: ancestor })));
                let mut recorded = entries.map(|(ancestor, entry)| fs_err::exists(entry).map(|held| held.then_some(ancestor)));
                Ok(match recorded.find_map(Result::transpose).transpose()? {
                    Some(deepest) => deepest.to_owned(),
                    None => working,
                })
            })
            .await
            .map_err(io::Error::from)??;
            Some(root.get_or_init(|| walked).join(&*structure.folder))
        }
    };
    let files = OptionFuture::from(folder.as_deref().map(read)).await.transpose()?;
    let named = template(&serde_jcs::to_vec(&asked.request)?, files.as_ref());
    let (project, lock) = match asked.instance {
        Instance::Shared => (Project::Fixture { label: label.clone(), own: None }, Some(locked(kept(Home::User(home), Own::FixtureLock { instance: instance.as_ref() }), fs_err::File::lock).await?)),
        Instance::Own => (Project::Fixture { label: label.clone(), own: Some((process::id(), handle)) }, None),
    };
    let wanted = [Part { instance: instance.clone(), volume: None, secrets: machined.secrets() }];
    let fresh = drawn(&Record::default(), &wanted, &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
    let undrawn = |secrets| EngineError::Undrawn { instance: instance.clone(), secrets };
    let sample = machined.machine(&instance, Use::Fixture, &fresh.instances.get(&instance).ok_or_else(unrecorded)?.secrets).map_err(undrawn)?;
    let called = containers(&project, &instance, &sample)?;
    let found = async || -> Result<Option<zirbana_store::Instance>, EngineError> {
        let (inspections, failures): (Vec<_>, Vec<_>) = future::join_all(called.iter().map(|container| inspected(docker, container))).await.into_iter().partition_result();
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
        let running = inspections.into_iter().map(|held| held.filter(|container| container.state.as_ref().is_some_and(|state| state.running == Some(true))));
        let Some(running) = running.collect::<Option<Vec<_>>>() else { return Ok(None) };
        let unexposed = || EngineError::Unexposed { instance: instance.clone(), secret: Generated::Password };
        let (variable, _) = sample.units.first().env.get(&Generated::Password).ok_or_else(unexposed)?;
        let mut env = running.iter().flat_map(|container| container.config.iter().flat_map(|config| config.env.iter().flatten()));
        let password = env.find_map(|pair| pair.strip_prefix(variable)?.strip_prefix('=')).ok_or_else(unexposed)?;
        let bindings = iter::zip(&called, &running).flat_map(|(name, container)| container.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()).map(move |binding| (name, binding)));
        let published = bindings.filter_map(|(name, (exposed, mapped))| Some((name, exposed.strip_suffix("/tcp")?, mapped.iter().flatten().find_map(|binding| binding.host_port.as_deref())?)));
        let ports = published.map(|(name, exposed, host)| {
            let unported = |source: ParseIntError| DriverError::Ported { container: name.clone(), source };
            Ok::<_, DriverError>((exposed.parse().map_err(unported)?, host.parse().map_err(unported)?))
        });
        let ports = ports.collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(Some(zirbana_store::Instance { secrets: BTreeMap::from([(Generated::Password, SecretString::from(password))]), ports, shares: BTreeMap::new() }))
    };
    let made = async || -> Result<zirbana_store::Instance, EngineError> {
        let daemon = daemon(docker).await?;
        let mut record = redrawn(docker, slice::from_ref(&instance), bound, async |refusing: &BTreeSet<NonZero<u16>>| {
            Box::pin(cleared(docker, &project, &called)).await?;
            let (record, _) = ported(&fresh, ports(member).iter().map(|port| (&instance, *port)), &BTreeSet::new(), refusing)?;
            let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
            let formed = machined.machine(&instance, Use::Fixture, &stored.secrets).map_err(undrawn)?;
            let staged = parts(&project, vec![Formed { instance: instance.clone(), category, member, machine: formed, ports: &stored.ports }], &[], &daemon)?;
            let steps = zirbana_planner::docker::planned(&project, &[], &staged, &Observed::default())?;
            Ok((record, steps))
        })
        .await?;
        record.instances.remove(&instance).ok_or_else(unrecorded)
    };
    let server = match Box::pin(found()).await? {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    let unmade = match templated(&instance, &server, &named).await? {
        Template::Marked => false,
        Template::Unmarked => {
            fixed(&instance, &server, Fixture::Unmade { database: &named }).await?;
            true
        }
        Template::Absent => true,
    };
    if unmade {
        let owner = fixture_owner();
        let holds = if files.is_some() { Holds::Migrated } else { Holds::Login };
        let record = shared(&Record { instances: BTreeMap::from([(instance.clone(), server.clone())]) }, &instance, [(named.as_str(), holds)], UnwrapErr(SysRng));
        let stored = record.instances.get(&instance).ok_or_else(unrecorded)?;
        let share = Wanted { owner: &owner, spelling: &named, extensions: &postgres.extensions, folder: files.as_ref(), replicas: FIXTURE_REPLICAS, work: &[], lock: false };
        carried(docker, &project, &instance, stored, &planned(&Procedure::Postgres, docker, &project, &instance, stored, &[share], bound).await?).await?;
        fixed(&instance, &server, Fixture::Template { database: &named }).await?;
    }
    drop(lock);
    let (copy, password) = (format!("{named}_{}", numbered(&instance, &server).await?), SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32)));
    fixed(&instance, &server, Fixture::Copy { database: &copy, template: &named, password: &password }).await?;
    let values = outputs(Connection::Database { spelling: &copy, password: &password }, &instance, member, &server.ports)?;
    let own = match asked.instance {
        Instance::Shared => None,
        Instance::Own => Some((project, called)),
    };
    Ok((Held { copy, instance, server, own }, values))
}

pub(super) async fn released(docker: &Docker, Held { copy, instance, server, own }: Held) -> Result<(), EngineError> {
    match own {
        None => Ok(fixed(&instance, &server, Fixture::Drop { database: &copy }).await?),
        Some((project, names)) => Ok(Box::pin(cleared(docker, &project, &names)).await?),
    }
}
