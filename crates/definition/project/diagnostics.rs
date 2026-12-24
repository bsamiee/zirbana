use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};

use crate::app::App;
use crate::decoding::decode;
use crate::environment::Environment;
use crate::errors::{Pointer, Refusal, Segment, Site, Subject, grouped};
use crate::project::Document;
use crate::provider::DnsZone;
use crate::reference::{Id, Kind, LOCAL, Owner, ProcessReference};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Diagnostic {
    pub position: Option<SourcePosition>,
    pub related: Vec<SourcePosition>,
    pub refusal: Refusal,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourcePosition(pub PathBuf, pub NonZero<u32>);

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
    pub fn locate(&self, document: &Document, environment: Option<&Environment>, refusals: NEVec<Refusal>) -> NEVec<Diagnostic> {
        let position = |site: &Site| self.position(&document.pointer(environment, site));
        refusals
            .into_nonempty_iter()
            .map(|refusal| {
                let at = position(&refusal.at);
                let related = refusal.related.iter().filter_map(position).filter(|&found| Some(found) != at).collect::<BTreeSet<_>>();
                Diagnostic { position: at.cloned(), related: related.into_iter().cloned().collect(), refusal }
            })
            .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Document {
    #[must_use]
    pub fn pointer(&self, environment: Option<&Environment>, site: &Site) -> Pointer { site.position().unwrap_or_else(|| self.declaration_pointer(environment, site)) }

    fn declaration_pointer(&self, environment: Option<&Environment>, site: &Site) -> Pointer {
        let Site { subject, field, .. } = site;
        let root = Pointer::default();
        let entry = |list: &Pointer, name: &str, index: Option<usize>| Some(list.join([key(name), Segment::Index(index?)]));
        let application = |app: &Id<{ Kind::App }>| entry(&root, "apps", position(&self.apps, |held| held.id == *app));
        let scope = environment.map(|selected| &selected.id);
        let environments = || self.environments.iter().enumerate().filter(|(_, held)| scope.is_none_or(|selected| held.id == *selected));
        let placed = |list: &str, locate: &dyn Fn(&Environment) -> Option<usize>| {
            environments().filter_map(|(index, held)| Some(root.join([key("environments"), Segment::Index(index), key(list), Segment::Index(locate(held)?)]))).at_most_one().ok().flatten()
        };
        let local = root.join([key(LOCAL)]);
        let selected = || scope.and_then(|id| entry(&root, "environments", position(&self.environments, |candidate| candidate.id == *id)));
        let found = match subject {
            Subject::Backend => Some(root.clone()),
            Subject::Local => Some(local),
            Subject::Named { kind: Kind::App, name } => entry(&root, "apps", position(&self.apps, |held| held.id.name() == name)),
            Subject::Named { kind: Kind::Environment, name } => entry(&root, "environments", position(&self.environments, |held| held.id.name() == name)),
            Subject::Named { kind: Kind::Machine, name } => placed("machines", &|held| position(&held.machines, |machine| machine.id.name() == name)),
            Subject::Named { kind: Kind::Instance, name } => match scope {
                None => entry(&local, "instances", position(&self.local.instances, |instance| instance.id.name() == name)),
                Some(_) => placed("instances", &|held| position(&held.instances, |instance| instance.id.name() == name)),
            },
            Subject::Named { kind: Kind::Container, name } => match scope {
                None => entry(&local, "containers", position(&self.local.containers, |container| container.id.name() == name)),
                Some(_) => placed("containers", &|held| position(&held.containers, |container| container.id.name() == name)),
            },
            Subject::Named { kind: Kind::Daemon, name } => match scope {
                None => entry(&local, "daemons", position(&self.local.daemons, |daemon| daemon.id.name() == name)),
                Some(_) => placed("daemons", &|held| position(&held.daemons, |daemon| daemon.id.name() == name)),
            },
            Subject::Process(ProcessReference { app, process }) => application(app).map(|path| path.join([key("processes"), key(process)])),
            Subject::Owner(Owner::App { app, key: held }) => application(app).map(|path| {
                let group = if self.apps.iter().any(|stated| stated.id == *app && stated.resources.contains_key(held)) { "resources" } else { "settings" };
                path.join([key(group), key(held)])
            }),
            Subject::Owner(Owner::Backend { name }) => {
                let shares = |app: &App| app.resources.iter().find_map(|(need, request)| request.sharing().filter(|(shared, _)| *shared == name).map(|_| need.clone()));
                self.apps.iter().enumerate().find_map(|(index, app)| Some(Pointer(vec![key("apps"), Segment::Index(index), key("resources"), key(&shares(app)?)])))
            }
            Subject::Network(name) => placed("networks", &|held| position(&held.networks, |network| network.name == *name)),
            Subject::MachineAsset(asset) => placed("machineAssets", &|held| position(&held.machine_assets.0, |stated| stated.key() == *asset)),
            Subject::Zone(zone) => {
                let states = |stated: Option<&DnsZone>| stated.is_some_and(|stated| stated.id() == zone);
                let own = environments().find(|(_, held)| states(held.zone.as_ref())).and_then(|(index, _)| entry(&root, "environments", Some(index)));
                own.or_else(|| placed("routes", &|held| position(&held.routes, |route| states(route.zone.as_ref())))).map(|path| path.join([key("zone")]))
            }
        };
        found.or_else(selected).unwrap_or_default().join(field.0.iter().cloned())
    }
}

fn key(text: &(impl AsRef<str> + ?Sized)) -> Segment { Segment::Key(text.as_ref().to_owned()) }

fn position<T>(rows: &[T], selected: impl Fn(&T) -> bool) -> Option<usize> { rows.iter().positions(selected).at_most_one().ok().flatten() }
