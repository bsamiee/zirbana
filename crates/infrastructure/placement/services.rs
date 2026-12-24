use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::Serialize;
use validated::Validated;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, grouped, repeated};
use zirbana::hosting::{HostedService, Replicas, SelfHostedService, ServiceKind, Workload};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::aws;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_postgres::installation::{Installation, InvalidSettings};

use self::shares::{RequestedShare, requested};
use crate::catalog::{ServiceEngine, engines, instance, interface, major, requirements};
use crate::placement::{Candidates, candidates};
use crate::postgres::{POOLER, installation};

// --- [MODULES] -------------------------------------------------------------------------

mod shares;

pub use shares::{BucketPolicy, DeliveryMode, MessageBinding, Share, ShareKind, resource_name};
pub(crate) use shares::{connection_copies, owned};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeNames {
    pub instances: BTreeMap<Address, Name>,
    pub resources: BTreeMap<Address, String>,
}

impl NativeNames {
    #[must_use]
    pub fn resource(&self, owner: &Address, category: ServiceKind) -> String { self.resources.get(owner).cloned().unwrap_or_else(|| resource_name(owner, category)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instance<P = ServiceEngine> {
    #[serde(flatten)]
    pub identity: InstanceIdentity,
    pub category: ServiceKind,
    pub shares: Vec<Share>,
    pub placed: P,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstanceIdentity {
    Declared { id: Id<{ Kind::Instance }>, name: Name },
    Derived(Name),
}

impl<P> Instance<P> {
    #[must_use]
    pub const fn name(&self) -> &Name {
        match &self.identity {
            InstanceIdentity::Declared { name, .. } | InstanceIdentity::Derived(name) => name,
        }
    }

    #[must_use]
    pub fn address(&self) -> Address { self.declared().map_or_else(|| Segment::Instance(self.name().clone()).into(), Address::from) }

    pub(crate) fn site(&self, within: &Subject) -> Site { site(self.declared(), &self.shares, within) }

    #[must_use]
    pub const fn declared(&self) -> Option<&Id<{ Kind::Instance }>> {
        match &self.identity {
            InstanceIdentity::Declared { id, .. } => Some(id),
            InstanceIdentity::Derived(_) => None,
        }
    }
}

impl Instance<InstancePlacement<Candidates>> {
    pub(crate) fn assigned(self, machine: impl FnOnce(&Address) -> Option<Id<{ Kind::Machine }>>) -> Option<Instance<InstancePlacement>> {
        let hosting = match &self.placed.hosting {
            Hosting::Provider(offering) => Hosting::Provider(offering.clone()),
            Hosting::Machine { engine, .. } => Hosting::Machine { engine: *engine, on: machine(&self.address())? },
        };
        Some(Instance { placed: InstancePlacement { hosting, ..self.placed }, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstancePlacement<Machine = Id<{ Kind::Machine }>> {
    #[serde(flatten)]
    pub hosting: Hosting<Machine>,
    pub major: Option<NonZero<u16>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Hosting<Machine = Id<{ Kind::Machine }>> {
    Machine { engine: ServiceEngine, on: Machine },
    Provider(HostedService),
}

impl<Machine> InstancePlacement<Machine> {
    #[must_use]
    pub const fn machine(&self) -> Option<&Machine> {
        match &self.hosting {
            Hosting::Machine { on, .. } => Some(on),
            Hosting::Provider(_) => None,
        }
    }
}

pub trait ServicePlacement {
    fn engine(&self) -> Option<ServiceEngine>;

    fn provider(&self) -> Option<&HostedService>;
}

impl ServicePlacement for ServiceEngine {
    fn engine(&self) -> Option<ServiceEngine> { Some(*self) }

    fn provider(&self) -> Option<&HostedService> { None }
}

impl<Machine> ServicePlacement for InstancePlacement<Machine> {
    fn engine(&self) -> Option<ServiceEngine> {
        match self.hosting {
            Hosting::Machine { engine, .. } => Some(engine),
            Hosting::Provider(_) => None,
        }
    }

    fn provider(&self) -> Option<&HostedService> {
        match &self.hosting {
            Hosting::Machine { .. } => None,
            Hosting::Provider(offering) => Some(offering),
        }
    }
}

impl<P: ServicePlacement> Instance<P> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InvalidSettings> {
        (self.placed.engine() == Some(ServiceEngine::Postgres))
            .then(|| {
                installation(self.shares.iter().filter_map(|share| match &share.kind {
                    ShareKind::Database { extensions, .. } => Some((share.native_name.as_str(), extensions)),
                    _ => None,
                }))
            })
            .transpose()
    }
}

struct Group<'definition> {
    kind: ServiceKind,
    engine: ServiceEngine,
    declaration: Option<&'definition zirbana::hosting::Instance>,
    shares: Vec<Share>,
}

impl Group<'_> {
    fn self_hosted(&self, at: &Site) -> Validated<ServiceEngine, Refusal> {
        let Self { kind, engine, declaration, .. } = self;
        let pinned = major(*engine);
        let stated = declaration.and_then(|instance| instance.major).filter(|stated| *stated != pinned);
        let version = stated.map(|stated| at.key("major").refuse(format!("{engine} {stated} is unavailable. The catalog uses {pinned}")));
        let unsupported = requirements(kind.server(), *engine).is_none().then(|| at.clone().refuse(format!("self-hosted {engine} is unavailable")));
        [version, unsupported].into_iter().flatten().map(Err).collect::<Validated<(), _>>().map(|()| *engine)
    }

    fn into_instance<P>(self, within: &Site, native: &NativeNames, place: impl FnOnce(&Self, &Site) -> Validated<P, Refusal>) -> Result<Instance<P>, NEVec<Refusal>> {
        let (at, category) = (site(self.declaration.map(|instance| &instance.id), &self.shares, &within.subject), self.kind.server());
        let identity = match self.declaration {
            Some(instance) => Ok(InstanceIdentity::Declared { id: instance.id.clone(), name: native.instances.get(&(&instance.id).into()).unwrap_or(instance.id.name()).clone() }),
            None => {
                let held = self.shares.iter().find_map(|share| native.instances.get(&share.owner)).cloned();
                let name = held.map_or_else(|| derived(category, self.shares.first().map(|share| &share.owner)), Ok);
                name.map(InstanceIdentity::Derived).map_err(|invalid| at.clone().refuse(invalid.to_string()))
            }
        };
        let placed = place(&self, &at);
        Validated::from(identity).map2(placed, |identity, placed| Instance { identity, category, shares: self.shares, placed }).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn site(declared: Option<&Id<{ Kind::Instance }>>, shares: &[Share], within: &Subject) -> Site {
    let owner = || shares.first().map(|share| Site::from(share.owner.clone()));
    declared.map(Site::from).or_else(owner).unwrap_or_else(|| Site::from(within.clone()))
}

fn pooler(category: ServiceKind, name: &str) -> Option<String> { (category == ServiceKind::RelationalDatabase).then(|| format!("{name}-{POOLER}")) }

fn derived(category: ServiceKind, owner: Option<&Address>) -> Result<Name, InvalidValue> {
    let service = instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner.segments() {
        [Segment::App(app), request] => format!("app-{app}-{}", request.name().into_iter().format("")).replace('_', "-").to_ascii_lowercase(),
        shared => format!("shared-{}", shared.iter().filter_map(Segment::name).format("-")),
    };
    Name::derived(&service, &claim, (category == ServiceKind::RelationalDatabase).then_some(POOLER))
}

pub(crate) fn collisions<P: ServicePlacement>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let pooled = pooler(instance.category, name.as_ref()).filter(|_| instance.placed.engine().is_some());
        iter::once((name.to_string(), instance.site(within))).chain(pooled.map(|unit| (unit, instance.site(within))))
    });
    let shares = instances.iter().flat_map(|instance| {
        let namespace = match instance.placed.provider().filter(|_| instance.category == ServiceKind::ObjectStorage) {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) => offering.to_string(),
            None => format!("`{}`", instance.name()),
        };
        instance.shares.iter().map(move |share| ((namespace.clone(), &share.native_name), Site::from(share.owner.clone())))
    });
    let reserved = instances.iter().filter(|instance| matches!(instance.placed.provider(), Some(HostedService::AwsObjectStorage(_)))).flat_map(|instance| {
        instance
            .shares
            .iter()
            .filter(|share| aws::reserves_bucket_name(&share.native_name))
            .map(|share| Site::from(share.owner.clone()).refuse(format!("Amazon S3 reserves the bucket name {} in its global namespace", share.native_name)))
    });
    let names = repeated(claims, |name| format!("another instance is named `{name}`"));
    let long = instances.iter().filter(|instance| instance.placed.engine().is_some()).filter_map(|instance| {
        let invalid = Name::try_new(pooler(instance.category, instance.name().as_ref())?).err()?;
        Some(instance.site(within).refuse(invalid.to_string()))
    });
    long.chain(reserved).chain(names).chain(repeated(shares, |(namespace, native_name)| format!("another resource is named `{native_name}` at {namespace}"))).collect()
}

#[must_use]
pub fn hosted_service<'scope>(document: &'scope Document, environment: &'scope Environment, category: ServiceKind) -> Option<&'scope HostedService> {
    iter::chain(&environment.hosted, &document.hosted).find(|offering| offering.serves() == category)
}

pub(crate) fn reverse_proxy<P>(machine: Option<&Name>, placed: impl FnOnce(ServiceEngine) -> P) -> Result<Instance<P>, Refusal> {
    let base = instance(ServiceKind::ReverseProxy);
    let name = machine.map_or_else(|| Ok(base.clone()), |machine| Name::derived(&base, machine.as_ref(), None))?;
    Ok(Instance { identity: InstanceIdentity::Derived(name), category: ServiceKind::ReverseProxy, shares: Vec::new(), placed: placed(ServiceEngine::Traefik) })
}

pub(crate) fn duplicate_self_hosted_services(within: &Site, members: &[SelfHostedService]) -> Vec<Refusal> {
    let list = within.key("selfHosted");
    let kinds = members.iter().enumerate().flat_map(|(index, &engine)| engines(engine).map(move |(kind, _)| (kind, index)));
    repeated(kinds.map(|(kind, index)| (kind, list.index(index))), |kind| format!("more than one engine serves {kind}"))
}

fn grouped_shares<'definition>(
    requested: Vec<RequestedShare<'_>>,
    members: &[SelfHostedService],
    declared: &'definition [zirbana::hosting::Instance],
    within: &Site,
) -> (Vec<Group<'definition>>, Vec<Refusal>) {
    let at = |index| within.key("instances").index(index).key("serves");
    let declarations = declared.iter().enumerate().map(|(index, instance)| (index, ServiceKind::from(instance.service), instance));
    let defaults = grouped::<_, _, Vec<_>>(declarations.clone().filter(|(.., instance)| instance.serves.is_none()).map(|(index, kind, _)| (kind, [index])));
    let duplicates = defaults.iter().flat_map(|(kind, indices)| indices.iter().skip(1).map(move |&index| at(index).refuse(format!("another {kind} instance has no `serves` list"))));
    let queues = requested.iter().filter_map(RequestedShare::standalone_queue).collect::<BTreeSet<_>>();
    let misplaced = declarations.clone().filter_map(|(index, kind, instance)| {
        let reason = instance.serves.iter().flatten().filter(|serve| serve.kind() == Kind::Queue).find_map(|queue| match kind {
            ServiceKind::RelationalDatabase => (!queues.contains(queue)).then(|| format!("choose the receiving app to place `{queue}` with its database")),
            _ => Some(format!("`{queue}` needs a PostgreSQL instance")),
        });
        Some(at(index).refuse(reason?))
    });
    let claims = grouped::<_, _, Vec<_>>(declarations.clone().flat_map(|(index, kind, instance)| instance.serves.iter().flatten().map(move |serve| ((kind, serve.clone()), [index]))));
    let refused = duplicates.chain(misplaced).collect_vec();
    let assignments = requested.into_iter().map(|request| {
        let (kind, server) = (request.kind, request.kind.server());
        let claimed = |category, consumer| claims.get(&(category, consumer)).into_iter().flatten().copied();
        let serving = |category| request.consumers.iter().flat_map(move |app| claimed(category, Address::from(*app))).collect_vec();
        let consumers = [kind, server].into_iter().map(serving).find(|indices| !indices.is_empty()).unwrap_or_default();
        let queue = request.standalone_queue().into_iter().flat_map(|name| claimed(ServiceKind::RelationalDatabase, name.clone()));
        let stated = consumers
            .into_iter()
            .chain(queue)
            .unique()
            .sorted_unstable()
            .at_most_one()
            .map_err(|choices| Refusal { related: choices.map(at).collect(), ..Site::from(request.share.owner.clone()).refuse("more than one instance serves it") })?;
        let default = || [kind, server].iter().find_map(|category| defaults.get(category)?.first().copied());
        Ok((stated.or_else(default), request))
    });
    let (assigned, conflicts): (Vec<_>, Vec<_>) = assignments.partition_result();
    let (assigned, derived): (Vec<_>, Vec<_>) = assigned.into_iter().partition_map(|(index, RequestedShare { kind, share, .. })| match index {
        Some(index) => Either::Left((index, [share])),
        None => Either::Right((kind, None, vec![share])),
    });
    let mut assigned = grouped::<_, _, Vec<_>>(assigned);
    let explicit = declarations.map(|(index, kind, instance)| (kind, Some(instance), assigned.remove(&index).unwrap_or_default()));
    let groups = derived.into_iter().chain(explicit).filter_map(|(kind, declaration, shares)| {
        let selected = members.iter().copied().flat_map(engines).find(|(category, _)| *category == kind.server());
        let (_, engine) = selected.or_else(|| interface(kind.server()).instance)?;
        Some(Group { kind, engine, declaration, shares })
    });
    let groups = groups.sorted_by_key(|group| (group.kind.server(), group.engine, group.declaration.map(|instance| &instance.id))).collect();
    (groups, refused.into_iter().chain(conflicts).collect())
}

pub(crate) fn local_instances(document: &Document, native: &NativeNames) -> (Vec<Instance>, Vec<Refusal>) {
    let root = Site::from(Subject::Local);
    let (requests, unshared) = requested(&document.apps, (&root.subject, native), |app| connection_copies(app.processes().map(|(_, process)| (&process.run, 1))));
    let (groups, unassigned) = grouped_shares(requests, &document.local.self_hosted, &document.local.instances, &root);
    let (instances, unplaced): (Vec<_>, Vec<_>) = groups.into_iter().map(|group| group.into_instance(&root, native, Group::self_hosted)).partition_result();
    (instances, unshared.into_iter().chain(unassigned).chain(unplaced.into_iter().flatten()).collect())
}

pub(crate) fn instances<'scope>(
    document: &'scope Document,
    environment: &'scope Environment,
    native: &NativeNames,
    apps: impl IntoIterator<Item = &'scope App>,
    weight: impl Fn(&App) -> usize,
) -> (Vec<Instance<InstancePlacement<Candidates>>>, Vec<Refusal>) {
    let root = Site::from(&environment.id);
    let (requests, unshared) = requested(apps, (&root.subject, native), weight);
    let (groups, unassigned) = grouped_shares(requests, &environment.self_hosted, &environment.instances, &root);
    let rows = environment.place.iter().enumerate().map(|(index, row)| (root.key("place").index(index), row)).collect_vec();
    let placing = |group: &Group<'_>| {
        let matching = |kind| rows.iter().filter(move |(_, row)| matches!(row.workload, Workload::Service(part) if ServiceKind::from(part) == kind)).collect_vec();
        let named = group.declaration.into_iter().flat_map(|instance| rows.iter().filter(move |(_, row)| row.workload == Workload::from(&instance.id)));
        let general = group.declaration.is_none_or(|instance| instance.serves.is_none()).then(|| [group.kind, group.kind.server()].map(matching).into_iter().find(|matched| !matched.is_empty()));
        named.chain(general.flatten().into_iter().flatten()).collect_vec()
    };
    let hosted = |group: &Group<'scope>| {
        let unplaced = placing(group).first().is_none_or(|(_, row)| row.on.is_none());
        group.declaration.and_then(|instance| instance.hosted.as_ref()).or_else(|| hosted_service(document, environment, group.kind.server()).filter(|_| unplaced))
    };
    let used = groups.iter().filter(|group| hosted(group).is_none()).map(|group| (group.kind.server(), group.engine)).collect::<BTreeSet<_>>();
    let (instances, unplaced): (Vec<_>, Vec<_>) = groups
        .into_iter()
        .map(|group| {
            group.into_instance(&root, native, |group, at| {
                let row = match placing(group).as_slice() {
                    [] => None,
                    [row] => Some(*row),
                    [(first, _), rest @ ..] => {
                        let related = rest.iter().map(|(site, _)| site.clone()).collect();
                        return Validated::fail(Refusal { related, ..first.clone().refuse(format!("{} is placed more than once", at.subject)) });
                    }
                };
                let hosting = match hosted(group) {
                    Some(offering) => {
                        let copied = row.filter(|(_, row)| row.replicas != Replicas::default());
                        Validated::from(copied.map_or(Ok(Hosting::Provider(offering.clone())), |(site, _)| Err(site.key("replicas").refuse("a hosted service keeps its own copies"))))
                    }
                    None => group.self_hosted(at).map2(Validated::from(candidates(environment, &at.subject, row.map(|(site, row)| (site, *row)), 1)), |engine, on| Hosting::Machine { engine, on }),
                };
                hosting.map(|hosting| InstancePlacement { hosting, major: group.declaration.and_then(|instance| instance.major) })
            })
        })
        .partition_result();
    let list = root.key("selfHosted");
    let replaced = environment.self_hosted.iter().enumerate().filter(|(_, engine)| !engines(**engine).any(|engine| used.contains(&engine))).filter_map(|(index, engine)| {
        let serving = |kind| instances.iter().filter(|instance| instance.category == kind).find_map(|instance| instance.placed.provider()).or_else(|| hosted_service(document, environment, kind));
        let offering = engines(*engine).find_map(|(kind, _)| serving(kind))?;
        Some(list.index(index).refuse(format!("{offering} serves in its place")))
    });
    let refusals = unshared.into_iter().chain(unassigned).chain(unplaced.into_iter().flatten()).chain(replaced).collect();
    (instances, refusals)
}
