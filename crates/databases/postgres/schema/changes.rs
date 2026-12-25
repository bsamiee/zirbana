use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{EitherOrBoth, Itertools, chain};
use nonempty_collections::NEVec;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};

use crate::errors::PostgresError;
use crate::hazards::{Hazard, HazardKind};

// --- [VALUES] --------------------------------------------------------------------------

const STATEMENTS_PER_COMMIT: usize = 64;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Default, PartialEq, Eq, derive_more::Display)]
#[display("{}", self.statements().format("; "))]
pub struct Changes {
    pub before: Vec<String>,
    pub transactions: Vec<Vec<String>>,
    pub online: Vec<Online>,
    pub hazards: Vec<Hazard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Online {
    pub statement: String,
    pub blocks: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    #[display("briefly")]
    Definition,
    #[display("while its rows are read")]
    Scan,
    #[display("while it is rewritten")]
    Rewrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{relation} blocks {} {work}", if *reads { "reads and writes" } else { "writes" })]
pub struct Lock {
    pub relation: String,
    pub reads: bool,
    pub work: Work,
}

// --- [CATALOG]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Origin {
    #[default]
    Declared,
    Inherited,
    Managed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Completion {
    Built,
    Validated,
    Attached { index: String, constraint: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Visibility {
    guard: String,
    rows: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Object {
    path: String,
    place: i16,
    parent: Option<String>,
    needs: BTreeSet<String>,
    is_inline: bool,
    origin: Origin,
    links: BTreeSet<String>,
    follows_column: bool,
    definition: Option<String>,
    shape: Option<String>,
    create: String,
    alter: Option<String>,
    drop: Option<String>,
    online: Option<Completion>,
    aside: Option<(String, String)>,
    index: Option<String>,
    labels: Vec<String>,
    extend: String,
    owner: Option<String>,
    unused: bool,
    position: Option<i64>,
    bounds: Option<[i64; 2]>,
    loses: Option<HazardKind>,
    converts: Option<HazardKind>,
    hides: Option<Visibility>,
    shows: Option<Visibility>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Catalog {
    objects: BTreeMap<String, Object>,
    pub reserved: Vec<String>,
    pub unsupported: Vec<String>,
}

// --- [COMPARISON]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Created,
    Altered,
    Replaced,
    Dropped,
}

#[derive(PartialEq, Eq, Hash)]
enum Departure {
    Obsolete,
    Aside,
    Stated,
    Retired,
}

struct Comparison<'schema> {
    live: &'schema BTreeMap<String, Object>,
    desired: &'schema BTreeMap<String, Object>,
    dependents: HashMap<&'schema str, Vec<&'schema str>>,
    fates: BTreeMap<&'schema str, Fate>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Changes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.before.is_empty() && self.transactions.is_empty() && self.online.is_empty() }

    pub fn statements(&self) -> impl Iterator<Item = &String> { chain!(&self.before, self.transactions.iter().flatten(), self.online.iter().map(|online| &online.statement)) }
}

impl Object {
    fn stated(&self) -> &str { self.definition.as_deref().unwrap_or(&self.create) }

    fn requirements(&self) -> impl Iterator<Item = &String> { self.needs.iter().chain(&self.parent) }

    fn origin_beside(&self, desired: &BTreeMap<String, Self>) -> Origin {
        if !self.links.is_empty() && self.links.iter().all(|link| !desired.contains_key(link)) { Origin::Declared } else { self.origin }
    }

    fn fate(&self, origin: Origin, desired: &Self) -> Option<Fate> {
        if [origin, desired.origin] != [Origin::Declared; 2] || self.extended_by(desired).is_some() || self.labels == desired.labels && self.stated() == desired.stated() {
            return None;
        }
        let kept = self.shape.as_ref().filter(|shape| desired.shape.as_ref() == Some(shape));
        kept.map_or(Some(Fate::Replaced), |_| desired.alter.as_ref().map(|_| Fate::Altered))
    }

    fn extended_by(&self, desired: &Self) -> Option<Vec<String>> {
        let kept = desired.labels.iter().filter(|label| self.labels.contains(label)).eq(&self.labels);
        let first = self.labels.first().map(|label| format!("BEFORE {label}"));
        let places = first.into_iter().chain(desired.labels.iter().map(|label| format!("AFTER {label}")));
        let added = desired.labels.iter().zip(places).filter(|(label, _)| !self.labels.contains(label)).map(|(label, place)| format!("{}{label} {place}", desired.extend));
        (kept && !self.labels.is_empty() && self.labels.len() < desired.labels.len()).then(|| added.collect())
    }

    fn passes(&self, desired: &Self) -> bool { self.position.zip(desired.bounds).is_some_and(|(position, [least, most])| !(least..=most).contains(&position)) }
}

impl Catalog {
    #[cfg(feature = "docker")]
    pub(crate) const fn is_empty(&self) -> bool { self.objects.is_empty() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.objects.keys().map(String::as_str) }

    pub(crate) fn stated(&self) -> impl Iterator<Item = String> { self.objects.iter().map(|(id, object)| format!("{id}\0{}", object.stated())) }

    #[cfg(feature = "docker")]
    pub(crate) fn compared(&self) -> impl Iterator<Item = String> { self.objects.iter().map(|(id, object)| format!("{id}\0{:?}\0{}", object.origin, object.stated())) }

    pub(crate) fn columns(&self, table: &str) -> impl Iterator<Item = (&str, &str)> {
        let columns = self.objects.iter().filter(|(id, _)| id.starts_with("column ")).filter_map(|(_, held)| Some((held.path.rsplitn(3, '.').collect::<Vec<_>>(), held.definition.as_deref()?)));
        columns.filter_map(move |(path, definition)| matches!(path[..], [_, held, _] if held == table).then_some((path.first().copied()?, definition)))
    }

    pub(crate) fn offline(self) -> Self {
        let objects = self.objects.into_iter().filter(|(id, _)| !id.starts_with("comment of schema "));
        Self { objects: objects.map(|(id, object)| (id, Object { online: None, aside: None, ..object })).collect(), ..self }
    }

    pub(crate) fn installed(self, known: &BTreeSet<String>) -> Result<Self, String> {
        let is_known = |id: &str| core::iter::successors(Some(id), |held| self.objects.get(*held)?.parent.as_deref()).any(|held| known.contains(held));
        let foreign = self.objects.keys().filter(|id| !is_known(id)).cloned().collect::<BTreeSet<_>>();
        let routine = foreign.iter().find(|id| id.starts_with("routine ")).cloned();
        routine.map_or_else(|| Ok(Self { objects: self.objects.into_iter().filter(|(id, _)| !foreign.contains(id)).collect(), ..Self::default() }), Err)
    }

    pub(crate) fn added(&self, known: [&BTreeSet<String>; 2]) -> Option<&str> {
        self.objects.iter().find(|(id, object)| object.shape.as_deref() != Some("") && known.iter().all(|names| !names.contains(*id))).map(|(id, _)| id.as_str())
    }

    #[cfg(feature = "docker")]
    pub(crate) fn created(&self, database: &str) -> Result<Changes, PostgresError> {
        Comparison::new(&BTreeMap::new(), &self.objects).and_then(|compared| compared.changes()).map_err(|reason| PostgresError::refused(format_args!("database `{database}`"), reason))
    }

    pub fn changes(&self, desired: &Self, database: &str, allowed: &BTreeSet<HazardKind>) -> Result<Changes, PostgresError> {
        let refused = |reason: String| PostgresError::refused(format_args!("database `{database}`"), reason);
        let named = [("reserved", &desired.reserved), ("unsupported", &desired.unsupported)].into_iter().filter(|(_, objects)| !objects.is_empty());
        let named = named.map(|(kind, objects)| format!("declares {kind} {}", objects.iter().format(", "))).join(", ");
        named.is_empty().ok_or_else(|| refused(named))?;
        let compared = Comparison::new(&self.objects, &desired.objects).map_err(refused)?;
        let (permitted, denied): (BTreeSet<_>, BTreeSet<_>) = compared.hazards().partition(|hazard| allowed.contains(&hazard.kind));
        NEVec::try_from_vec(denied.into_iter().collect()).map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: database.to_owned(), hazards }))?;
        Ok(Changes { hazards: permitted.into_iter().collect(), ..compared.changes().map_err(refused)? })
    }
}

impl<'schema> Comparison<'schema> {
    fn new(live: &'schema BTreeMap<String, Object>, desired: &'schema BTreeMap<String, Object>) -> Result<Self, String> {
        let attachable = desired.values().filter_map(|wanted| match &wanted.online {
            Some(Completion::Attached { index, .. }) => Some((wanted.index.as_deref()?, index.as_str())),
            _ => None,
        });
        let attachable = attachable.collect::<BTreeSet<_>>();
        let fates = live.iter().merge_join_by(desired, |(held, _), (wanted, _)| held.cmp(wanted)).filter_map(|entry| match entry {
            EitherOrBoth::Left((id, held)) => (held.origin_beside(desired) == Origin::Declared && !attachable.contains(&(id.as_str(), held.stated()))).then_some((id.as_str(), Fate::Dropped)),
            EitherOrBoth::Right((id, wanted)) => (wanted.origin == Origin::Declared).then_some((id.as_str(), Fate::Created)),
            EitherOrBoth::Both((id, held), (_, wanted)) => held.fate(held.origin_beside(desired), wanted).map(|fate| (id.as_str(), fate)),
        });
        let dependents = live.iter().flat_map(|(id, held)| held.requirements().map(move |need| (need.as_str(), id.as_str()))).into_group_map();
        let mut compared = Self { live, desired, dependents, fates: fates.collect() };
        let mut disturbed = compared.fates.keys().copied().filter(|id| compared.leaves(id) || compared.converts(id)).collect::<Vec<_>>();
        while let Some(id) = disturbed.pop() {
            for dependent in compared.dependents.get(id).cloned().into_iter().flatten() {
                let held = &live[dependent];
                let is_within = held.parent.as_deref() == Some(id);
                let is_released = compared.converts(dependent) && !desired[dependent].needs.contains(id);
                if compared.leaves(dependent) || held.origin_beside(desired) == Origin::Inherited || is_released || held.follows_column && !compared.leaves(id) {
                    continue;
                }
                if held.origin == Origin::Managed || !is_within && (held.loses.is_some() || held.drop.is_none()) {
                    return Err(format!("cannot change {} while {} depends on it", live[id].path, held.path));
                }
                compared.fates.insert(dependent, if desired.contains_key(dependent) { Fate::Replaced } else { Fate::Dropped });
                disturbed.push(dependent);
            }
        }
        Ok(compared)
    }

    fn leaves(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Dropped | Fate::Replaced)) }

    fn arrives(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Created | Fate::Replaced)) }

    fn converts(&self, id: &str) -> bool { self.fates.get(id) == Some(&Fate::Altered) && self.desired[id].converts.is_some() }

    fn only_creates(&self) -> bool {
        let root = |id| core::iter::successors(Some(id), |held| self.desired.get(*held)?.parent.as_deref()).last();
        self.fates.keys().all(|id| root(*id).is_some_and(|root| self.fates.get(root) == Some(&Fate::Created)))
    }

    fn hazards(&self) -> impl Iterator<Item = Hazard> {
        let is_leaving = |parent: &String| self.leaves(parent) || self.live[parent].parent.as_ref().is_some_and(|parent| self.leaves(parent));
        let lost = self.fates.iter().filter_map(move |(&id, fate)| {
            let held = self.live.get(id)?;
            let kind = match (fate, self.desired.get(id)) {
                (Fate::Altered, Some(wanted)) => wanted.converts.or_else(|| held.passes(wanted).then_some(HazardKind::RestartSequence)),
                _ => held.loses.filter(|_| ![&held.parent, &held.owner].into_iter().flatten().any(is_leaving)),
            };
            Some((kind?, held))
        });
        let [shown, hidden] = [self.live.values().filter_map(|held| held.shows.as_ref()).collect::<BTreeSet<_>>(), self.desired.values().filter_map(|wanted| wanted.hides.as_ref()).collect()];
        let is_changed = move |rows: Option<&Visibility>, known: &BTreeSet<&Visibility>| rows.is_some_and(|rows| self.live.contains_key(&rows.guard) && !known.contains(rows));
        let revealed = self.live.iter().filter(move |(id, held)| is_changed(held.hides.as_ref(), &hidden) && self.desired.contains_key(held.parent.as_ref().unwrap_or(id)));
        let opened = self.desired.values().filter(move |wanted| is_changed(wanted.shows.as_ref(), &shown));
        let calls = |wanted: &Object| wanted.needs.iter().any(|need| need.starts_with("routine ") && self.fates.contains_key(need.as_str()));
        let guarded = self.desired.iter().filter(|(id, _)| id.starts_with("policy ") && self.live.contains_key(*id)).map(|(_, wanted)| wanted);
        let recalled = guarded.filter(move |wanted| wanted.hides.as_ref().or(wanted.shows.as_ref()).is_some_and(|rows| self.live.contains_key(&rows.guard)) && calls(wanted));
        let exposed = revealed.map(|(_, held)| held).chain(opened).chain(recalled).map(|object| (HazardKind::ExposeRows, object));
        lost.chain(exposed).map(|(kind, object)| Hazard { kind, path: object.path.clone() })
    }

    fn changes(&self) -> Result<Changes, String> {
        let live = self.live;
        let extended = live.iter().filter_map(|(id, held)| held.extended_by(self.desired.get(id)?)).flatten();
        let is_within = |id: &str| live[id].parent.as_ref().is_some_and(|parent| self.leaves(parent));
        let crosses = |id: &str| live[id].needs.iter().any(|need| self.leaves(need) && live[id].parent.as_ref() != Some(need));
        let renamed = self.desired.values().filter_map(|wanted| wanted.index.as_deref()).collect::<BTreeSet<_>>();
        let mut departures = self.fates.keys().copied().filter(|id| self.leaves(id)).into_group_map_by(|id| match &live[*id] {
            held if held.aside.is_none() || crosses(id) || is_within(id) => Departure::Stated,
            held if held.stated().ends_with(" INVALID") => Departure::Obsolete,
            _ if self.arrives(id) || renamed.contains(id) => Departure::Aside,
            _ => Departure::Retired,
        });
        let mut departing = |departure| departures.remove(&departure).unwrap_or_default();
        let is_stated = |id: &str| !is_within(id) || live[id].loses.is_none() && live[id].drop.is_some() && crosses(id);
        let leaving = ordered(live, departing(Departure::Stated).into_iter(), is_stated)?.into_iter().rev().sorted_by_key(|id| live[*id].place >= 0);
        let (dropped, trailing) = leaving.fold((Vec::new(), Vec::new()), |(mut dropped, mut trailing), id| {
            let is_held = self.dependents.get(id).into_iter().flatten().any(|dependent| self.converts(dependent) || trailing.contains(dependent));
            if is_held { &mut trailing } else { &mut dropped }.push(id);
            (dropped, trailing)
        });
        let stated = |ids: Vec<&str>| ids.into_iter().filter_map(|id| live[id].drop.clone()).collect::<Vec<_>>();
        let (asides, set_aside): (Vec<_>, Vec<_>) = departing(Departure::Aside).into_iter().filter_map(|id| live[id].aside.clone()).unzip();
        let [obsolete, retired] = [Departure::Obsolete, Departure::Retired].map(|departure| stated(departing(departure)).into_iter().map(|drop| concurrently(&drop)));
        let (created, arriving) = self.arrivals()?;
        let together = [asides, stated(dropped), created, stated(trailing)].concat();
        let retired = set_aside.into_iter().chain(retired).map(|statement| Online { statement, blocks: false });
        Ok(Changes {
            before: extended.chain(obsolete).collect(),
            transactions: together.chunks(if self.only_creates() { STATEMENTS_PER_COMMIT } else { usize::MAX }).map(<[_]>::to_vec).collect(),
            online: arriving.into_iter().chain(retired).collect(),
            ..Changes::default()
        })
    }

    fn arrivals(&self) -> Result<(Vec<String>, Vec<Online>), String> {
        let desired = self.desired;
        let has_new_parent = |id: &str| desired[id].parent.as_ref().is_some_and(|parent| self.arrives(parent));
        let arriving = ordered(desired, self.fates.iter().filter(|(_, fate)| **fate != Fate::Dropped).map(|(id, _)| *id), |id| !(desired[id].is_inline && has_new_parent(id)))?;
        let (mut late, mut together, mut online) = (BTreeSet::new(), Vec::new(), Vec::new());
        for id in arriving {
            let (fate, wanted) = (self.fates.get(id).copied().unwrap_or(Fate::Created), &desired[id]);
            let completion = wanted.online.as_ref().filter(|_| fate == Fate::Altered || !has_new_parent(id) && (fate == Fate::Created || wanted.index.is_none()));
            let (stated, built, attached) = match (completion, &wanted.alter) {
                (Some(Completion::Validated), Some(validate)) => ((fate != Fate::Altered).then(|| format!("{} NOT VALID", wanted.create)), Some(validate.clone()), None),
                (Some(Completion::Attached { index, constraint }), _) => {
                    let is_missing = wanted.index.as_ref().is_none_or(|held| !self.live.contains_key(held) || self.leaves(held));
                    (None, is_missing.then(|| concurrently(index)), Some(constraint.clone()))
                }
                (Some(_), _) => (None, Some(concurrently(&wanted.create)), None),
                (None, Some(alter)) if fate == Fate::Altered => {
                    let restarts = self.live.get(id).is_some_and(|held| held.unused || held.passes(wanted));
                    (Some(format!("{alter}{}", if restarts { " RESTART" } else { "" })), None, None)
                }
                _ => (Some(wanted.create.clone()), None, None),
            };
            let is_late = stated.is_none() || wanted.requirements().any(|need| late.contains(need.as_str()));
            (is_late || built.is_some()).then(|| late.insert(id));
            let (delayed, prompt) = if is_late { (stated, None) } else { (None, stated) };
            together.extend(prompt);
            online.extend([(delayed, true), (built, false), (attached, true)].into_iter().filter_map(|(statement, blocks)| Some(Online { statement: statement?, blocks })));
        }
        Ok((together, online))
    }
}

fn concurrently(statement: &str) -> String { statement.replacen(" INDEX ", " INDEX CONCURRENTLY ", 1) }

fn ordered<'schema>(objects: &'schema BTreeMap<String, Object>, selected: impl Iterator<Item = &'schema str>, is_stated: impl Fn(&str) -> bool) -> Result<Vec<&'schema str>, String> {
    let selected = selected.collect::<BTreeSet<_>>();
    let parent = |id: &&'schema str| objects.get(*id)?.parent.as_deref();
    let stating = |id: &'schema str| core::iter::successors(Some(id), parent).find(|held| selected.contains(held) && is_stated(held)).unwrap_or(id);
    let mut graph = DiGraphMap::<_, ()>::new();
    for id in selected.iter().copied().sorted_by_key(|id| (objects[*id].place, *id)).rev() {
        graph.add_node(stating(id));
    }
    for &id in &selected {
        let needs = objects[id].requirements().filter_map(|need| selected.get(need.as_str())).map(|need| (stating(need), stating(id)));
        graph.extend(needs.filter(|(need, statement)| need != statement));
    }
    toposort(&graph, None).map_err(|_| {
        let cycles = tarjan_scc(&graph).into_iter().filter(|members| members.len() > 1).flatten().map(|id| objects[id].path.as_str()).sorted();
        format!("holds objects that depend on each other: {}", cycles.format(", "))
    })
}
