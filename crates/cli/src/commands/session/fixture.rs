use core::cell::OnceCell;
use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{io, process};

use futures::future::{self, OptionFuture};
use itertools::Itertools as _;
use nonempty_collections::{NEVec, nev};
use rand::distr::{Alphanumeric, SampleString as _};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use serde_json::value::RawValue;
use zirbana_catalog::{Property, interface, machine, ports, secrets};
use zirbana_document::Request;
use zirbana_drivers::docker::{Docker, changed, daemon, inspected};
use zirbana_drivers::share::postgres::{Fixture, fixed, numbered, read, templated};
use zirbana_drivers::share::{carried, planned};
use zirbana_drivers::{DriverError, locked};
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, Project, containers, network, part};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::share::{Wanted, structure_hash};
use zirbana_planner::variables::{Connection, outputs};
use zirbana_store::{Holds, Part, Record, StoreError, drawn, ported, shared};
use zirbana_types::{Category, Generated, Name, Owner, Scope};

use crate::commands::up::redrawn;
use crate::error::EngineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Instance {
    Shared,
    Own,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asked {
    pub(super) request: Box<RawValue>,
    instance: Instance,
}

#[derive(Debug)]
pub(super) struct Held {
    copy: String,
    instance: Name,
    server: zirbana_store::Instance,
    own: Option<(String, NEVec<String>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn cleared(docker: &Docker, project: &str, names: &NEVec<String>) -> Result<(), NEVec<DriverError>> {
    let removals = future::join_all(names.iter().map(|container| Box::pin(changed(docker, Change::Remove { name: container.clone() })))).await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
    Box::pin(changed(docker, Change::RemoveNetwork { name: network(project).name })).await
}

pub(super) async fn started(
    docker: &Docker,
    home: &Path,
    label: &str,
    handle: u64,
    root: &OnceCell<PathBuf>,
    asked: &Asked,
    request: &Request,
) -> Result<(Held, Vec<(Property, SecretString)>), EngineError> {
    let unfixed = |category| Err(EngineError::Unfixed { category });
    let postgres = match request {
        Request::Postgres(postgres) => postgres,
        Request::Bucket(_) => return unfixed(Category::ObjectStorage),
        Request::Cache => return unfixed(Category::Cache),
        Request::Kv => return unfixed(Category::KeyValue),
        Request::Stream(_) => return unfixed(Category::Stream),
        Request::Identity(_) => return unfixed(Category::Identity),
        Request::Queue(_) | Request::Receive(_) => return unfixed(Category::Queue),
    };
    let (category, member) = interface(Category::RelationalDatabase).instance;
    let refused = |refusal| EngineError::from(PlanError::Refused(nev![refusal]));
    let instance = Name::try_new(zirbana_catalog::instance(category, member)).map_err(refused)?;
    let unkept = || EngineError::Unkept { instance: instance.clone() };
    let folder = match (&postgres.structure, root.get()) {
        (None, _) => None,
        (Some(structure), Some(held)) => Some(held.join(&*structure.folder)),
        (Some(structure), None) => {
            let engine_home = home.to_owned();
            let walked = tokio::task::spawn_blocking(move || -> io::Result<PathBuf> {
                let working = fs_err::canonicalize(".")?;
                let entries = working.ancestors().map(|ancestor| (ancestor, kept(Scope::User, &engine_home, Own::Root { root: ancestor })));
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
    let form = serde_jcs::to_vec(&asked.request)?;
    let pieces = files.iter().flatten().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
    let template = format!("t_{:.16}", structure_hash(iter::chain([form.as_slice()], pieces)));
    let (project, lock) = match asked.instance {
        Instance::Shared => (format!("fixture.{label}"), Some(locked(kept(Scope::User, home, Own::FixtureLock { instance: instance.as_ref() })).await?)),
        Instance::Own => (format!("fixture.{label}.{}.{handle}", process::id()), None),
    };
    let marker = SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32));
    let words = secrets(category, member).ok_or(DriverError::Unshared { member })?;
    let sample = machine(category, member, &instance, &words.iter().map(|word| (*word, marker.clone())).collect::<BTreeMap<_, _>>()).ok_or_else(unkept)?;
    let names = containers(&project, &instance, &sample)?;
    let found = async || -> Result<Option<zirbana_store::Instance>, EngineError> {
        let (inspections, failures): (Vec<_>, Vec<_>) = future::join_all(names.iter().map(|container| inspected(docker, container))).await.into_iter().partition_result();
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
        let running = inspections.into_iter().map(|held| held.filter(|container| container.state.as_ref().is_some_and(|state| state.running == Some(true))));
        let Some(running) = running.collect::<Option<Vec<_>>>() else { return Ok(None) };
        let variable = sample.units.first().env.iter().find_map(|(variable, value)| (value.expose_secret() == marker.expose_secret()).then_some(*variable)).ok_or_else(unkept)?;
        let mut env = running.iter().flat_map(|container| container.config.iter().flat_map(|config| config.env.iter().flatten()));
        let password = env.find_map(|pair| pair.strip_prefix(variable)?.strip_prefix('=')).ok_or_else(unkept)?;
        let bindings = running.iter().flat_map(|container| container.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()));
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A binding that reads as no port is Docker's draw of a create the engine never sends"))]
        let ports = bindings.filter_map(|(exposed, bound)| Some((exposed.strip_suffix("/tcp")?.parse().ok()?, bound.iter().flatten().find_map(|binding| binding.host_port.as_deref()?.parse().ok())?)));
        Ok(Some(zirbana_store::Instance { secrets: BTreeMap::from([(Generated::Password, SecretString::from(password))]), ports: ports.collect(), shares: BTreeMap::new() }))
    };
    let made = async || -> Result<zirbana_store::Instance, EngineError> {
        let drawn = drawn(&Record::default(), &[Part { instance: instance.clone(), volume: "", secrets: words }], &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let daemon = daemon(docker).await?;
        let mut record = redrawn(docker, slice::from_ref(&instance), names.len(), async |refusing: &BTreeSet<NonZero<u16>>| {
            Box::pin(cleared(docker, &project, &names)).await?;
            let (record, _) = ported(&drawn, ports(member).iter().map(|port| (&instance, *port)), &BTreeSet::new(), refusing)?;
            let stored = record.instances.get(&instance).ok_or_else(unkept)?;
            let mut formed = machine(category, member, &instance, &stored.secrets).ok_or_else(unkept)?;
            let server = formed.units.first_mut();
            server.volume = None;
            server.command.extend(["fsync=off", "synchronous_commit=off", "full_page_writes=off"].into_iter().flat_map(|setting| ["-c".to_owned(), setting.to_owned()]));
            let parts = [part(&Project { name: &project, session: label }, &instance, member, formed, &stored.ports, &[], &daemon)?];
            let steps = zirbana_planner::docker::planned(&project, &[], &parts, &[], &[], &[], &[])?;
            Ok((record, steps))
        })
        .await?;
        record.instances.remove(&instance).ok_or_else(unkept)
    };
    let server = match Box::pin(found()).await? {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    let templating = templated(&instance, &server, &template).await?;
    if templating == Some(false) {
        fixed(&instance, &server, Fixture::Unmade { database: &template }).await?;
    }
    if templating != Some(true) {
        let owner = Owner::Backend { name: Name::try_new("fixture").map_err(refused)? };
        let holds = if files.is_some() { Holds::Migrated } else { Holds::Login };
        let record = shared(&Record { instances: BTreeMap::from([(instance.clone(), server.clone())]) }, &instance, [(template.as_str(), holds)], UnwrapErr(SysRng));
        let stored = record.instances.get(&instance).ok_or_else(unkept)?;
        let wanted = Wanted { owner: &owner, spelling: &template, extensions: &postgres.extensions, folder: files.as_ref(), replicas: 1, work: &[] };
        carried(&instance, stored, &planned(member, &instance, stored, &[wanted]).await?).await?;
        fixed(&instance, &server, Fixture::Template { database: &template }).await?;
    }
    drop(lock);
    let (copy, password) = (format!("{template}_{}", numbered(&instance, &server).await?), SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32)));
    fixed(&instance, &server, Fixture::Copy { database: &copy, template: &template, password: &password }).await?;
    let values = outputs(Connection::Database { spelling: &copy, password: &password }, member, &server.ports).ok_or_else(unkept)?;
    let own = match asked.instance {
        Instance::Shared => None,
        Instance::Own => Some((project, names)),
    };
    Ok((Held { copy, instance, server, own }, values))
}

pub(super) async fn released(docker: &Docker, Held { copy, instance, server, own }: Held) -> Result<(), EngineError> {
    match own {
        None => Ok(fixed(&instance, &server, Fixture::Drop { database: &copy }).await?),
        Some((project, names)) => Ok(Box::pin(cleared(docker, &project, &names)).await?),
    }
}
