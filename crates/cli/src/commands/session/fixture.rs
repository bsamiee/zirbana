use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use nonempty_collections::NEVec;
use rand::distr::{Alphanumeric, SampleString as _};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use serde::Deserialize;
use zirbana_catalog::{Category, Member, Property, interface, machine, ports, secrets};
use zirbana_document::{Request, Scope};
use zirbana_drivers::docker::{Docker, changed, daemon, inspected};
use zirbana_drivers::postgres::{Address, Fixture, fixed, numbered, read, templated};
use zirbana_drivers::procedure::{ShareError, carried, planned};
use zirbana_executor::applied;
use zirbana_planner::docker::{Change, ENGINE, PartError, Project, SESSION, image, name, network, part};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::share::Wanted;
use zirbana_planner::variables::outputs;
use zirbana_store::{Asked, Holds, Part, Record, StoreError, drawn, ported, shared, structure_hash};
use zirbana_types::{Generated, Name, Owner};

use crate::{EngineError, Operation, SYSTEM};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Instance {
    Shared,
    Own,
}

#[derive(Debug)]
pub(super) struct Held {
    copy: String,
    server: Server,
    own: Option<String>,
}

#[derive(Debug, Clone)]
struct Server {
    ports: BTreeMap<u16, u16>,
    password: SecretString,
}

impl Server {
    fn address(&self) -> Result<Address<'_>, EngineError> {
        let port = |container: NonZero<u16>| self.ports.get(&container.get()).copied().ok_or(ShareError::Unported { port: container.get() });
        let [server, pooler] = ports(Member::Postgres) else { return Err(ShareError::Unshared { member: Member::Postgres }.into()) };
        Ok(Address { server: port(*server)?, pooler: port(*pooler)?, password: &self.password })
    }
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
    let refused = |refusal| EngineError::from(PartError::Refused(NEVec::new(refusal)));
    let instance_name = Name::try_new(zirbana_catalog::instance(category, member)).map_err(refused)?;
    let files = asked.structure.as_ref().map(|structure| read(&structure.folder)).transpose()?;
    let named = files.iter().flatten().map(|(path, bytes)| Some((path.to_str()?, bytes.as_slice()))).collect::<Option<Vec<_>>>().ok_or(EngineError::Unfolded)?;
    let hash = structure_hash(form.as_bytes(), named.iter().copied());
    let template = format!("t_{}", hash.chars().take(16).collect::<String>());
    let own = (instance == Instance::Own).then(|| format!("fixture.{label}.{handle}"));
    let project = own.clone().unwrap_or_else(|| format!("fixture.{label}"));
    let unkept = || EngineError::Unkept { instance: instance_name.clone() };
    let found = async || -> Result<Option<Server>, EngineError> {
        let server = name(&project, &instance_name);
        let (Some(held), Some(pooler)) = (inspected(docker, &server).await?, inspected(docker, &format!("{server}-pgbouncer")).await?) else { return Ok(None) };
        let marker = SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32));
        let words = secrets(category, member).unwrap_or_default().iter().map(|word| (*word, marker.clone())).collect::<BTreeMap<_, _>>();
        let sample = machine(category, member, &instance_name, &words).ok_or_else(unkept)?;
        let variable = sample.server.env.into_iter().find_map(|(variable, value)| (value.expose_secret() == marker.expose_secret()).then_some(variable)).ok_or_else(unkept)?;
        let mut env = held.config.as_ref().and_then(|config| config.env.clone()).into_iter().flatten();
        let password = env.find_map(|pair| Some(pair.strip_prefix(variable)?.strip_prefix('=')?.to_owned())).ok_or_else(unkept)?;
        let bindings = [&held, &pooler].into_iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flatten()));
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A binding that reads as no port is Docker's draw of a create the engine never sends"))]
        let ports = bindings.filter_map(|(exposed, bound)| Some((exposed.strip_suffix("/tcp")?.parse().ok()?, bound.iter().flatten().find_map(|binding| binding.host_port.as_deref()?.parse().ok())?)));
        Ok(Some(Server { ports: ports.collect(), password: SecretString::from(password) }))
    };
    let made = async || -> Result<Server, EngineError> {
        let words = secrets(category, member).ok_or(ShareError::Unshared { member })?;
        let drawn = drawn(&Record::default(), &[Part { instance: instance_name.clone(), volume: "", secrets: words }], &BTreeSet::new(), UnwrapErr(SysRng)).map_err(StoreError::Lost)?;
        let (drawn, _) =
            ported(&drawn, ports(member).iter().map(|port| (&instance_name, port.get())), &BTreeSet::new()).map_err(|source| EngineError::Io { operation: Operation::Lock("store"), source })?;
        let kept = drawn.instances.get(&instance_name).ok_or_else(unkept)?;
        let mut formed = machine(category, member, &instance_name, &kept.secrets).ok_or_else(unkept)?;
        formed.server.volume = None;
        formed.server.command.extend(["fsync=off", "synchronous_commit=off", "full_page_writes=off"].into_iter().flat_map(|setting| ["-c".to_owned(), setting.to_owned()]));
        let part = part(&Project { name: &project, session: label }, &instance_name, &image(member, &daemon(docker).await?)?, formed, &kept.ports, &[], SYSTEM)?;
        let mut steps = zirbana_planner::docker::planned(&project, &[], &[part], &[], &[], &[], &[]).map_err(EngineError::Held)?;
        for change in &mut steps.prepared {
            if let Change::CreateNetwork(created) = change {
                let labels = created.labels.take().into_iter().flatten().chain([(SESSION.to_owned(), label.to_owned()), (ENGINE.to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
                created.labels = Some(labels.collect());
            }
        }
        applied(async |change| Box::pin(changed(docker, change)).await, const { NonZero::new(2).unwrap() }, steps).await.map_err(EngineError::Docker)?;
        Ok(Server { ports: kept.ports.clone(), password: kept.secrets.get(&Generated::Password).cloned().ok_or_else(unkept)? })
    };
    let lock = kept(Scope::User, home, Own::Folder).join(format!("fixture/{instance_name}.lock"));
    let locking = |source| EngineError::Io { operation: Operation::Lock("fixture"), source };
    let locked = tokio::task::spawn_blocking(move || -> Result<fs_err::File, io::Error> {
        fs_err::create_dir_all(lock.parent().unwrap_or(&lock))?;
        let file = fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(&lock)?;
        file.file().lock()?;
        Ok(file)
    });
    let held = locked.await.map_err(|joined| locking(joined.into()))?.map_err(locking)?;
    let server = match Box::pin(found()).await? {
        Some(server) => server,
        None => Box::pin(made()).await?,
    };
    let address = server.address()?;
    match templated(&address, &template).await? {
        Some(true) => {}
        unmarked => {
            if unmarked.is_some() {
                fixed(&address, Fixture::Unmade { database: &template }).await?;
            }
            let owner = Owner::Backend { name: Name::try_new("fixture").map_err(refused)? };
            let holds = if files.is_some() { Holds::Migrated } else { Holds::Login };
            let record = zirbana_store::Instance { secrets: BTreeMap::from([(Generated::Password, server.password.clone())]), ports: server.ports.clone(), shares: BTreeMap::new() };
            let record = shared(&Record { instances: BTreeMap::from([(instance_name.clone(), record)]) }, &instance_name, &[Asked { spelling: &template, holds }], UnwrapErr(SysRng));
            let kept = record.instances.get(&instance_name).ok_or_else(unkept)?;
            let extensions = asked.extensions.iter().cloned().collect::<BTreeSet<_>>();
            let wanted = Wanted { owner: &owner, spelling: &template, extensions: &extensions, folder: files.as_ref(), replicas: 1, work: &[], senders: &[] };
            carried(kept, &planned(member, kept, &[wanted]).await?).await?;
            fixed(&address, Fixture::Template { database: &template }).await?;
        }
    }
    let number = numbered(&address).await?;
    drop(held);
    let copy = format!("{template}_{number}");
    let password = SecretString::from(Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32));
    fixed(&address, Fixture::Copy { database: &copy, template: &template, password: &password }).await?;
    let values = outputs(category, member, &copy, &server.ports, &BTreeMap::from([(copy.clone(), password)])).ok_or_else(unkept)?;
    Ok((Held { copy, server, own }, values))
}

pub(super) async fn released(docker: &Docker, held: Held) -> Result<(), EngineError> {
    let Held { copy, server, own } = held;
    match own {
        None => fixed(&server.address()?, Fixture::Drop { database: &copy }).await?,
        Some(project) => {
            let instance = zirbana_catalog::instance(Category::RelationalDatabase, Member::Postgres);
            let named = name(&project, &Name::try_new(instance).map_err(|refusal| PartError::Refused(NEVec::new(refusal)))?);
            for change in [Change::Remove { name: format!("{named}-pgbouncer") }, Change::Remove { name: named }, Change::RemoveNetwork { name: network(&project).name }] {
                Box::pin(changed(docker, change)).await.map_err(EngineError::Docker)?;
            }
        }
    }
    Ok(())
}
