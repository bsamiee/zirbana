use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Serialize};

use crate::app::source::{Base, Files, Source};
use crate::decoding::decode;
use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Row, Subject, grouped};
use crate::project::{Document, Project};
use crate::provider::github::Delivery;
use crate::reference::{Kind, LOCAL, Owner, ProcessReference};
use crate::service::Thing;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Diagnostic {
    pub pointer: Pointer,
    pub related: Vec<Pointer>,
    pub refusal: Refusal,
}

#[derive(Debug)]
pub struct SourceDiagnostic {
    pub position: Option<SourcePosition>,
    pub related: Vec<SourcePosition>,
    pub refusal: Refusal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Pointer(pub Vec<Segment>);

impl core::borrow::Borrow<[Segment]> for Pointer {
    fn borrow(&self) -> &[Segment] { &self.0 }
}

impl Pointer {
    fn key(&self, word: &str) -> Self { Self(self.0.iter().cloned().chain((!word.is_empty()).then(|| Segment::Key(word.to_owned()))).collect()) }

    fn index(&self, index: usize) -> Self { Self(self.0.iter().cloned().chain([Segment::Index(index)]).collect()) }

    fn rows<T>(self, rows: impl IntoIterator<Item = T>, subject: impl Fn(T) -> Subject) -> impl Iterator<Item = (Subject, Self)> {
        rows.into_iter().enumerate().map(move |(index, row)| (subject(row), self.index(index)))
    }

    fn global(&self) -> bool { !matches!(self.0.first(), Some(Segment::Key(key)) if key == "environments" || key == LOCAL) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Segment {
    Index(usize),
    Key(String),
}

#[derive(Debug)]
pub struct SourceMap(BTreeMap<Pointer, BTreeSet<SourcePosition>>);

impl SourceMap {
    pub fn read(bytes: &[u8]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        decode::<Vec<(Pointer, PathBuf, NonZero<u32>)>>(bytes).map(|rows| Self(grouped(rows.into_iter().map(|(path, file, line)| (path, [SourcePosition(file, line)])))))
    }

    #[must_use]
    pub fn position(&self, pointer: &Pointer) -> Option<&SourcePosition> {
        let steps = pointer.0.as_slice();
        iter::successors(Some(steps), |steps| steps.split_last().map(|(_, parent)| parent)).find_map(|prefix| self.0.get(prefix).filter(|sites| sites.len() == 1).and_then(BTreeSet::first))
    }

    #[must_use]
    pub fn shape(&self, error: &serde_path_to_error::Error<serde_json::Error>) -> Option<&SourcePosition> {
        let path = error.path().iter().map_while(|segment| match segment {
            serde_path_to_error::Segment::Seq { index } => Some(Segment::Index(*index)),
            serde_path_to_error::Segment::Map { key } | serde_path_to_error::Segment::Enum { variant: key } => Some(Segment::Key(key.clone())),
            serde_path_to_error::Segment::Unknown => None,
        });
        self.position(&Pointer(path.collect()))
    }

    #[must_use]
    pub fn locate(&self, Diagnostic { pointer, related, refusal }: Diagnostic) -> SourceDiagnostic {
        let site = self.position(&pointer);
        let related = related.iter().filter_map(|related| self.position(related)).filter(|found| Some(*found) != site).collect::<BTreeSet<_>>();
        SourceDiagnostic { position: site.cloned(), related: related.into_iter().cloned().collect(), refusal }
    }

    #[must_use]
    pub fn refusals(&self, project: &Project, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> NEVec<SourceDiagnostic> {
        refusals.into_nonempty_iter().map(|refusal| self.locate(project.diagnostic(environment, refusal))).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourcePosition(pub PathBuf, pub NonZero<u32>);

#[derive(Debug)]
pub(crate) struct SubjectIndex {
    definitions: BTreeMap<Subject, Vec<Pointer>>,
    delivery: BTreeMap<Subject, Vec<Pointer>>,
    retirements: BTreeMap<Subject, Vec<Pointer>>,
    build_env: BTreeMap<Subject, Vec<Pointer>>,
}

impl SubjectIndex {
    pub(crate) fn new(document: &Document) -> Self {
        let definitions = grouped(records(document).map(|(subject, path)| (subject, [path])));
        let delivery = grouped(
            document.delivery.iter().flat_map(Delivery::targets).map(|(target, keys)| (Subject::from(target), [keys.iter().fold(Pointer::default().key("delivery"), |path, key| path.key(key))])),
        );
        let retirements = grouped(
            document
                .environments
                .iter()
                .enumerate()
                .flat_map(|(ordinal, environment)| {
                    Pointer::default().key("environments").index(ordinal).key("retireMachines").rows(&environment.retire_machines, |retired| Subject::from(&retired.machine))
                })
                .map(|(subject, path)| (subject, [path])),
        );
        let build_env = grouped(document.apps.iter().enumerate().flat_map(|(index, app)| {
            let app_path = Pointer::default().key("apps").index(index);
            base_path(&app.source, &app_path).into_iter().flat_map(move |(base, root)| {
                let env_root = root.key("env");
                base.environment().keys().map(move |name| (Subject::Variable { app: app.id.clone(), name: name.to_string() }, [env_root.key(name.as_ref())]))
            })
        }));
        Self { definitions, delivery, retirements, build_env }
    }

    fn paths(&self, subject: &Subject) -> &[Pointer] { self.definitions.get(subject).map_or_default(Vec::as_slice) }

    pub(crate) fn locate(&self, environment: Option<&Environment>, refusal: Refusal) -> Diagnostic {
        let is_scope = |target: &Subject| matches!(target, Subject::Local | Subject::Thing { kind: Kind::Environment, .. });
        let (subject, scope, duplicates, field) = match &refusal {
            Refusal::Duplicate { subject, by } => (subject.clone(), by.iter().next().filter(|owner| by.len() == NonZero::<usize>::MIN && is_scope(owner)), Some(by), None),
            Refusal::Unresolved { subject, within, .. } => (subject.clone(), Some(&**within), None, None),
            Refusal::Unhonored { subject, field, within, .. } => ((**subject).clone(), Some(&**within), None, Some(field)),
            Refusal::Cycle { daemon, within } => (Subject::from(daemon), Some(&**within), None, Some(&Field::After)),
            Refusal::Value { .. } => (Subject::Backend, None, None, None),
        };
        let selected = environment.map(|named| Subject::from(&named.id));
        let scope = scope.filter(|target| is_scope(target)).or(selected.as_ref()).map_or_else(<&[Pointer]>::default, |holder| self.paths(holder));
        let belongs = |path: &&Pointer| scope.is_empty() || scope.iter().any(|scope| path.0.starts_with(&scope.0)) || path.global();
        let is_retirement = matches!(&refusal, Refusal::Unhonored { field: Field::RetireMachine, .. })
            || matches!(
                &refusal,
                Refusal::Duplicate { subject: Subject::Thing { kind: Kind::Machine, .. }, by }
                    if by.len() == NonZero::<usize>::MIN && by.iter().any(|owner| matches!(owner, Subject::Thing { kind: Kind::Environment, .. }))
            );
        let is_build_env = matches!((&refusal, &subject), (Refusal::Unhonored { field: Field::Env(_), .. } | Refusal::Unresolved { .. }, Subject::Variable { .. }))
            || matches!(&refusal, Refusal::Duplicate { subject: Subject::Variable { .. }, by } if by.iter().any(|cause| *cause == Subject::Backend));
        let sites = match &refusal {
            Refusal::Unresolved { subject: Subject::Backend, names, .. } => self.delivery.get(names).map(Vec::as_slice),
            _ if is_retirement => self.retirements.get(&subject).map(Vec::as_slice),
            _ if is_build_env => self.build_env.get(&subject).map(Vec::as_slice),
            _ => None,
        };
        let exact = sites.unwrap_or_else(|| self.paths(&subject)).iter().filter(belongs);
        let witnesses = duplicates
            .into_iter()
            .flat_map(|by| by.iter().filter(move |&cause| !(is_scope(cause) || by.len() == NonZero::<usize>::MIN && *cause == Subject::Backend)))
            .flat_map(|cause| self.paths(cause))
            .filter(belongs);
        let target = match &refusal {
            Refusal::Unresolved { names, .. } => self.paths(names),
            _ => &[],
        };
        let fallback = || holder(&subject).and_then(|parent| self.paths(&parent).iter().find(belongs)).or_else(|| scope.last());
        let primary = match duplicates {
            Some(_) => exact.clone().next_back().or_else(|| witnesses.clone().max()),
            None => exact.clone().min_by_key(|path| path.global()),
        }
        .or_else(fallback);
        let state = matches!(refusal, Refusal::Unhonored { field: Field::Backup, by: By::Backup, .. }).then(|| Pointer::default().key("state"));
        let conflicting = matches!(refusal, Refusal::Unhonored { field: Field::RetireMachine, by: By::Retired, .. }).then(|| self.paths(&subject)).unwrap_or_default();
        let secret_setting = match (field, &subject) {
            (Some(Field::Env(setting)), Subject::Variable { app, .. }) => self.paths(&Subject::Owner(Owner::App { app: app.clone(), key: setting.clone() })),
            _ => &[],
        };
        let initial = primary.cloned().unwrap_or_default();
        let (resolved, prefix_related) = match field {
            Some(Field::Prefix(prefix)) => {
                let candidates = self.paths(&Subject::Prefix(prefix.trunc()));
                match candidates.iter().find(|candidate| candidate.0.starts_with(&initial.0)) {
                    Some(found) => (found.clone(), [].as_slice()),
                    None => (initial, candidates),
                }
            }
            _ => (initial, [].as_slice()),
        };
        let related = exact
            .chain(witnesses)
            .chain(target.iter().filter(belongs))
            .chain(conflicting.iter().filter(belongs))
            .chain(secret_setting.iter().filter(belongs))
            .chain(prefix_related.iter().filter(belongs))
            .chain(&state)
            .filter(|candidate| Some(*candidate) != primary)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect();
        let path = match field {
            Some(Field::Postgres) if matches!(subject, Subject::Owner(_)) => resolved.key("postgres").key("settings"),
            Some(Field::Structure | Field::StructureFile(_)) if matches!(subject, Subject::Owner(_)) => resolved.key("postgres").key("structure"),
            Some(Field::NatUplink) => resolved.key("nat").key("uplink"),
            Some(Field::Callback) => resolved.key("identity").key("callback"),
            Some(Field::Value(key)) => resolved.key("values").key(key.as_ref()),
            Some(Field::Program(_)) => resolved.key("command").index(0),
            Some(Field::Start) => resolved.key("keep").key("start"),
            Some(Field::Restart) => resolved.key("keep").key("restart"),
            Some(Field::Attempts) => resolved.key("keep").key("attempts"),
            Some(Field::Ready) => resolved.key("keep").key("ready"),
            Some(Field::Signal) => resolved.key("keep").key("stop").key("signal"),
            Some(Field::Memory) => resolved.key("limits").key("memory"),
            Some(Field::Cpus) => resolved.key("limits").key("cpus"),
            Some(Field::Files) => resolved.key("limits").key("files"),
            Some(Field::Jump) => resolved.key("connection").key("jump"),
            Some(field) => resolved.key(match field {
                Field::Nat => "nat",
                Field::RoutePath => "path",
                Field::Gateway => "via",
                Field::Operators => "operators",
                Field::Postgres => "postgres",
                Field::Needs => "needs",
                Field::Entry => "entry",
                Field::Port => "port",
                Field::After => "after",
                Field::Logs => "logs",
                Field::User => "user",
                Field::Forms => "forms",
                Field::Machines => "machines",
                Field::Server => "server",
                Field::Attachment => "attachment",
                Field::Machine => "machine",
                Field::Scope => "scope",
                Field::Source => "source",
                Field::State => "state",
                Field::Backup => "backup",
                Field::BackupPolicy => "backupPolicy",
                Field::Routes => "routes",
                Field::Subdomain => "subdomain",
                Field::Edge => "edge",
                Field::Target => "target",
                Field::On => "on",
                Field::Members => "members",
                Field::Scheduling => "scheduling",
                Field::Major => "major",
                Field::Place => "place",
                Field::Serves => "serves",
                Field::Replicas => "replicas",
                Field::Database => "database",
                Field::From => "from",
                Field::Structure | Field::StructureFile(_) => "structure",
                Field::Name
                | Field::Prefix(_)
                | Field::Env(_)
                | Field::Program(_)
                | Field::RetireMachine
                | Field::Start
                | Field::Restart
                | Field::Attempts
                | Field::Ready
                | Field::Signal
                | Field::Memory
                | Field::Cpus
                | Field::Files
                | Field::Jump
                | Field::Value(_)
                | Field::Callback
                | Field::NatUplink => "",
            }),
            None => resolved,
        };
        Diagnostic { pointer: path, related, refusal }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn records(document: &Document) -> impl Iterator<Item = (Subject, Pointer)> {
    let root = Pointer::default();
    let apps = root.key("apps");
    let local = root.key(LOCAL);
    let environments = root.key("environments");
    let children = document.apps.iter().enumerate().flat_map(move |(index, app)| {
        let path = apps.index(index);
        let need = |group: &str| path.key(group);
        let owner = move |key: &crate::names::Key| Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
        let settings = app.settings.keys().map(|key| (owner(key), need("settings").key(key.as_ref()))).collect::<Vec<_>>();
        let resources = app
            .needs
            .iter()
            .flat_map(|(key, request)| {
                let resource = need("needs").key(key.as_ref());
                let shared = request.sharing().map(|(name, _)| (Subject::Owner(Owner::Backend { name: name.clone() }), resource.clone()));
                iter::once((owner(key), resource)).chain(shared)
            })
            .collect::<Vec<_>>();
        let processes = app
            .processes
            .keys()
            .map(|process| {
                let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
                (Subject::Process(reference), need("processes").key(process.as_ref()))
            })
            .collect::<Vec<_>>();
        iter::once((Subject::from(&app.id), path)).chain(resources).chain(settings).chain(processes)
    });
    let scoped = document.environments.iter().enumerate().flat_map(move |(ordinal, environment)| {
        let path = environments.index(ordinal);
        let routes = environment
            .routes
            .iter()
            .enumerate()
            .flat_map(|(index, route)| {
                let occurrence = path.key("routes").index(index);
                let local_zone = route.zone.as_ref().map(|zone| (Subject::from(zone.id()), occurrence.key("zone")));
                let resolved = environment.route_address(route).ok().flatten();
                let host = resolved.as_ref().map(|address| (Subject::RouteHost { host: address.fqdn.clone(), visibility: route.visibility }, occurrence.clone()));
                let row = resolved
                    .map(|address| (address.zone, address.subdomain))
                    .or_else(|| route.zone.as_ref().or(environment.zone.as_ref()).map(|zone| (zone.id().clone(), route.subdomain.clone())))
                    .map(|(zone, subdomain)| (route.subject(&zone, subdomain.as_ref()), occurrence));
                local_zone.into_iter().chain(row).chain(host)
            })
            .collect::<Vec<_>>();
        let networks = environment
            .networks
            .iter()
            .enumerate()
            .flat_map(|(position, network)| {
                let row = path.key("networks").index(position);
                let blocks = row.key("blocks").rows(network.blocks.iter(), |prefix| Subject::Prefix(prefix.trunc()));
                let subnets = network
                    .subnets
                    .iter()
                    .enumerate()
                    .flat_map(|(index, subnet)| {
                        let row = row.key("subnets").index(index);
                        let destinations = row.key("routes").rows(&subnet.routes, |route| Subject::Prefix(route.to.trunc()));
                        iter::once((Subject::Prefix(subnet.cidr.trunc()), row)).chain(destinations)
                    })
                    .collect::<Vec<_>>();
                let peers = row.key("peers").rows(&network.peers, |peer| {
                    let name = &network.name;
                    Subject::Peering { network: name.min(peer).clone(), peer: name.max(peer).clone() }
                });
                iter::once((Subject::Network(network.name.clone()), row)).chain(blocks).chain(subnets).chain(peers)
            })
            .collect::<Vec<_>>();
        let zone = environment.zone.as_ref().map(|zone| (Subject::from(zone.id()), path.key("zone")));
        iter::once((Subject::from(&environment.id), path.clone()))
            .chain(path.key("machines").rows(&environment.machines, |machine| Subject::from(&machine.id)))
            .chain(path.key("machineAssets").rows(environment.machine_assets.assets(), |asset| Subject::MachineAsset(asset.key())))
            .chain(path.key("instances").rows(&environment.instances, |instance| Subject::from(&instance.id)))
            .chain(path.key("containers").rows(&environment.containers, |container| Subject::from(&container.id)))
            .chain(path.key("daemons").rows(&environment.daemons, |daemon| Subject::from(&daemon.id)))
            .chain(path.key("place").rows(&environment.place, |place| Row::Place { thing: place.thing.clone() }.into()))
            .chain(path.key("settings").rows(&environment.settings, |settings| Row::Override { app: settings.app.clone() }.into()))
            .chain(environment.prometheus.iter().enumerate().flat_map(move |(index, scrape)| {
                let row = path.key("prometheus").index(index);
                [(Subject::Scrape(scrape.service.clone()), row.key("service")), (Subject::ScrapeEndpoint(scrape.endpoint.to_string()), row.key("endpoint"))]
            }))
            .chain(zone)
            .chain(routes)
            .chain(networks)
    });
    iter::once((Subject::Backend, root))
        .chain([(Subject::Local, local.clone())])
        .chain(local.key("containers").rows(&document.local.containers, |container| Subject::from(&container.id)))
        .chain(local.key("daemons").rows(&document.local.daemons, |daemon| Subject::from(&daemon.id)))
        .chain(children)
        .chain(scoped)
}

fn base_path<'document>(source: &'document Source, app_path: &Pointer) -> Option<(&'document Base, Pointer)> {
    let (base, root) = match source {
        Source::Base(base) => (base, app_path.key("source")),
        Source::Files(Files { from: Some(base), .. }) => (base, app_path.key("source").key("files").key("from")),
        Source::Files(Files { from: None, .. }) | Source::Image(_) => return None,
    };
    let tag = match base {
        Base::Node(_) => "node",
        Base::Python(_) => "python",
        Base::Dotnet(_) => "dotnet",
        Base::Rust(_) => "rust",
    };
    Some((base, root.key(tag)))
}

fn holder(subject: &Subject) -> Option<Subject> {
    match subject {
        Subject::Peering { network, .. } => Some(Subject::Network(network.clone())),
        Subject::Owner(Owner::App { app, .. }) | Subject::Variable { app, .. } | Subject::Process(ProcessReference { app, .. }) => Some(Subject::from(app)),
        Subject::Row(row) => match row.as_ref() {
            Row::Route { zone, .. } => Some(Subject::from(zone)),
            Row::Place { thing: Thing::Process(ProcessReference { app, .. }) } | Row::Override { app } => Some(Subject::from(app)),
            Row::Place { thing: Thing::Container(id) } => Some(Subject::from(id)),
            Row::Place { thing: Thing::Daemon(id) } => Some(Subject::from(id)),
            Row::Place { thing: Thing::Instance(id) } => Some(Subject::from(id)),
            Row::Place { thing: Thing::Part(_) } => None,
        },
        _ => None,
    }
}
