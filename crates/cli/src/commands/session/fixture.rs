use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use futures::future::OptionFuture;
use nonempty_collections::nev;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zirbana_catalog::{Property, interface, machine, ports, secrets};
use zirbana_document::Request;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, daemon, inspected};
use zirbana_drivers::share::postgres::{Fixture, fixed, numbered, read, templated};
use zirbana_drivers::share::{carried, planned};
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, Label, Project, name, network, part};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::share::{Wanted, structure_hash};
use zirbana_planner::variables::{Connection, outputs};
use zirbana_store::{Holds, Part, Record, StoreError, drawn, ported, shared};
use zirbana_types::{Category, Generated, Name, Owner, Scope};

use crate::commands::up::redrawn;
use crate::{EngineError, Operation};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Instance {
    Shared,
    Own,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Held {
    copy: String,
    instance: Name,
    server: zirbana_store::Instance,
    own: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn containers(project: &str, instance: &Name) -> [String; 2] {
    let server = name(project, instance);
    [format!("{server}-pgbouncer"), server]
}

async fn cleared(docker: &Docker, project: &str, instance: &Name) -> Result<(), EngineError> {
    for container in containers(project, instance) {
        Box::pin(changed(docker, Change::Remove { name: container })).await?;
    }
    Ok(Box::pin(changed(docker, Change::RemoveNetwork { name: network(project).name })).await?)
}

pub(super) async fn started(docker: &Docker, home: &Path, label: &str, handle: u64, request: &Request, form: &str, instance: Instance) -> Result<(Held, Vec<(Property, SecretString)>), EngineError> {
    let unfixed = |category| Err(EngineError::Unfixed { category });
    let asked = match request {
        Request::Postgres(asked) => asked,
        Request::Bucket(_) => return unfixed(Category::ObjectStorage),
        Request::Cache => return unfixed(Category::Cache),
        Request::Kv => return unfixed(Category::KeyValue),
        Request::Stream(_) => return unfixed(Category::Stream),
        Request::Identity(_) => return unfixed(Category::Identity),
        Request::Queue(_) | Request::Receive(_) => return unfixed(Category::Queue),
    };
    let (category, member) = interface(Category::RelationalDatabase).instance;
    let refused = |refusal| EngineError::from(PlanError::Refused(nev![refusal]));
    let instance_name = Name::try_new(zirbana_catalog::instance(category, member)).map_err(refused)?;
    let files = OptionFuture::from(asked.structure.as_ref().map(|structure| read(&structure.folder))).await.transpose()?;
    let hash = structure_hash(iter::once(form.as_bytes()).chain(files.iter().flatten().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()])));
    let template = format!("t_{}", hash.chars().take(16).collect::<String>());
    let own = (instance == Instance::Own).then(|| format!("fixture.{label}.{handle}"));
    let project = own.clone().unwrap_or_else(|| format!("fixture.{label}"));
    let unkept = || EngineError::Unkept { instance: instance_name.clone() };
    let found = async || -> Result<Option<zirbana_store::Instance>, EngineError> {
        let [pooling, serving] = containers(&project, &instance_name);
        let (Some(held), Some(pooler)) = (inspected(docker, &serving).await?, inspected(docker, &pooling).await?) else { return Ok(None) };
        let marker = SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32));
        let words = secrets(category, member).unwrap_or_default().iter().map(|word| (*word, marker.clone())).collect::<BTreeMap<_, _>>();
        let sample = machine(category, member, &instance_name, &words).ok_or_else(unkept)?;
        let variable = sample.units.first().env.iter().find_map(|(variable, value)| (value.expose_secret() == marker.expose_secret()).then_some(variable)).ok_or_else(unkept)?;
        let mut env = held.config.as_ref().and_then(|config| config.env.clone()).into_iter().flatten();
        let password = env.find_map(|pair| Some(pair.strip_prefix(variable)?.strip_prefix('=')?.to_owned())).ok_or_else(unkept)?;
        let bindings = [&held, &pooler].into_iter().flat_map(|container| container.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()));
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A binding that reads as no port is Docker's draw of a create the engine never sends"))]
        let ports = bindings.filter_map(|(exposed, bound)| Some((exposed.strip_suffix("/tcp")?.parse().ok()?, bound.iter().flatten().find_map(|binding| binding.host_port.as_deref()?.parse().ok())?)));
        Ok(Some(zirbana_store::Instance { secrets: BTreeMap::from([(Generated::Password, SecretString::from(password))]), ports: ports.collect(), shares: BTreeMap::new() }))
    };
    let made = async || -> Result<zirbana_store::Instance, EngineError> {
        let words = secrets(category, member).ok_or(DriverError::Unshared { member })?;
        let drawn = drawn(&Record::default(), &[Part { instance: instance_name.clone(), volume: "", secrets: words }], &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let (daemon, session) = (daemon(docker).await?, [(Label::Session.to_string(), label.to_owned()), (Label::Engine.to_string(), env!("CARGO_PKG_VERSION").to_owned())]);
        let mut record = redrawn(docker, slice::from_ref(&instance_name), const { NonZero::new(2).unwrap() }, async |refusing: &BTreeSet<NonZero<u16>>| {
            cleared(docker, &project, &instance_name).await?;
            let (record, _) = ported(&drawn, ports(member).iter().map(|port| (&instance_name, *port)), &BTreeSet::new(), refusing)?;
            let kept = record.instances.get(&instance_name).ok_or_else(unkept)?;
            let mut formed = machine(category, member, &instance_name, &kept.secrets).ok_or_else(unkept)?;
            let server = formed.units.first_mut();
            server.volume = None;
            server.command.extend(["fsync=off", "synchronous_commit=off", "full_page_writes=off"].into_iter().flat_map(|setting| ["-c".to_owned(), setting.to_owned()]));
            let part = part(&Project { name: &project, session: label }, &instance_name, member, formed, &kept.ports, &[], &daemon)?;
            let mut steps = zirbana_planner::docker::planned(&project, &[], &[part], &[], &[], &[], &[])?;
            let networks = steps.prepared.iter_mut().filter_map(|change| match change {
                Change::CreateNetwork(created) => Some(created),
                Change::Pull(_)
                | Change::RemoveNetwork { name: _ }
                | Change::CreateVolume { name: _, body: _ }
                | Change::Create(_)
                | Change::Recreate(_)
                | Change::Update { name: _, body: _ }
                | Change::Unchanged { name: _ }
                | Change::Remove { name: _ } => None,
            });
            networks.for_each(|created| created.labels = Some(created.labels.take().into_iter().flatten().chain(session.clone()).collect()));
            Ok((record, steps))
        })
        .await?;
        record.instances.remove(&instance_name).ok_or_else(unkept)
    };
    let lock = kept(Scope::User, home, Own::FixtureLock { instance: instance_name.as_ref() });
    let locking = |source| EngineError::Io { operation: Operation::Lock(lock.clone()), source };
    let opened = lock.clone();
    let locked = tokio::task::spawn_blocking(move || -> Result<fs_err::File, io::Error> {
        fs_err::create_dir_all(opened.parent().unwrap_or(&opened))?;
        let file = fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&opened)?;
        file.file().lock()?;
        Ok(file)
    });
    let held = locked.await.map_err(|joined| locking(joined.into()))?.map_err(locking)?;
    let server = match Box::pin(found()).await? {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    match templated(&instance_name, &server, &template).await? {
        Some(true) => {}
        unmarked => {
            if unmarked.is_some() {
                fixed(&instance_name, &server, Fixture::Unmade { database: &template }).await?;
            }
            let owner = Owner::Backend { name: Name::try_new("fixture").map_err(refused)? };
            let holds = if files.is_some() { Holds::Migrated } else { Holds::Login };
            let record = shared(&Record { instances: BTreeMap::from([(instance_name.clone(), server.clone())]) }, &instance_name, [(template.as_str(), holds)], UnwrapErr(SysRng));
            let kept = record.instances.get(&instance_name).ok_or_else(unkept)?;
            let wanted = Wanted { owner: &owner, spelling: &template, extensions: &asked.extensions, folder: files.as_ref(), replicas: 1, work: &[], senders: &[] };
            carried(&instance_name, kept, &planned(member, &instance_name, kept, &[wanted]).await?).await?;
            fixed(&instance_name, &server, Fixture::Template { database: &template }).await?;
        }
    }
    let number = numbered(&instance_name, &server).await?;
    drop(held);
    let copy = format!("{template}_{number}");
    let password = SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32));
    fixed(&instance_name, &server, Fixture::Copy { database: &copy, template: &template, password: &password }).await?;
    let values = outputs(Connection::Database { spelling: &copy, password: &password }, member, &server.ports).ok_or_else(unkept)?;
    Ok((Held { copy, instance: instance_name, server, own }, values))
}

pub(super) async fn released(docker: &Docker, held: Held) -> Result<(), EngineError> {
    let Held { copy, instance, server, own } = held;
    match own {
        None => Ok(fixed(&instance, &server, Fixture::Drop { database: &copy }).await?),
        Some(project) => cleared(docker, &project, &instance).await,
    }
}
