use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{EitherOrBoth, Itertools, chain};
use nonempty_collections::NEVec;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};

use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum HazardKind {
    DropSchema,
    DropTable,
    DropColumn,
    DropSequence,
    DropType,
    AlterColumnType,
    RestartSequence,
    ExposeRows,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[display("{kind} at {path}")]
pub struct Hazard {
    pub kind: HazardKind,
    pub path: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Origin {
    #[default]
    Declared,
    Inherited,
    Managed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Guard {
    #[default]
    Open,
    Enabled,
    Forced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Policy {
    Permissive,
    Restrictive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Object {
    path: String,
    place: i16,
    parent: Option<String>,
    is_inline: bool,
    origin: Origin,
    follows_column: bool,
    definition: Option<String>,
    shape: Option<String>,
    create: String,
    alter: Option<String>,
    drop: Option<String>,
    pending: Option<String>,
    online: Option<String>,
    attach: Option<String>,
    aside: Option<(String, String)>,
    retire: Option<String>,
    index: Option<String>,
    labels: Vec<String>,
    extend: String,
    owner: Option<String>,
    position: Option<i64>,
    bounds: Option<[i64; 2]>,
    loses: Option<HazardKind>,
    converts: Option<HazardKind>,
    guard: Guard,
    policy: Option<Policy>,
    needs: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Catalog {
    objects: BTreeMap<String, Object>,
    pub reserved: Vec<String>,
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub before: Vec<String>,
    pub together: Vec<String>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Created,
    Altered,
    Replaced,
    Dropped,
}

impl fmt::Display for Changes {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}", self.statements().format("; ")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Changes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.before.is_empty() && self.together.is_empty() && self.online.is_empty() }

    pub fn statements(&self) -> impl Iterator<Item = &String> { chain!(&self.before, &self.together, self.online.iter().map(|online| &online.statement)) }
}

impl Object {
    fn stated(&self) -> &str { self.definition.as_deref().unwrap_or(&self.create) }

    fn fate(&self, desired: &Self) -> Option<Fate> {
        if [self.origin, desired.origin] != [Origin::Declared; 2] || self.extended_by(desired).is_some() || self.labels == desired.labels && self.stated() == desired.stated() {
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

    fn restarts(&self, desired: &Self) -> bool { self.position.zip(desired.bounds).is_some_and(|(position, [least, most])| !(least..=most).contains(&position)) }
}

struct Departures {
    obsolete: Vec<String>,
    asides: Vec<String>,
    dropped: Vec<String>,
    trailing: Vec<String>,
    retired: Vec<String>,
}

struct Comparison<'schema> {
    live: &'schema BTreeMap<String, Object>,
    desired: &'schema BTreeMap<String, Object>,
    fates: BTreeMap<&'schema str, Fate>,
}

impl Catalog {
    pub(crate) const fn is_empty(&self) -> bool { self.objects.is_empty() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.objects.keys().map(String::as_str) }

    pub(crate) fn stated(&self) -> impl Iterator<Item = String> { self.objects.iter().map(|(id, object)| format!("{id}\0{}", object.stated())) }

    pub(crate) fn compared(&self) -> impl Iterator<Item = String> { self.objects.iter().map(|(id, object)| format!("{id}\0{:?}\0{}", object.origin, object.stated())) }

    pub(crate) fn columns(&self, table: &str) -> impl Iterator<Item = (&str, &str)> {
        let columns = self.objects.iter().filter(|(id, _)| id.starts_with("column ")).filter_map(|(_, held)| Some((held.path.rsplitn(3, '.').collect::<Vec<_>>(), held.definition.as_deref()?)));
        columns.filter_map(move |(path, definition)| matches!(path[..], [_, held, _] if held == table).then_some((path.first().copied()?, definition)))
    }

    pub(crate) fn offline(self) -> Self {
        let objects = self.objects.into_iter().filter(|(id, _)| !id.starts_with("comment of schema "));
        let objects = objects.map(|(id, object)| (id, Object { pending: None, online: None, attach: None, aside: None, retire: None, ..object }));
        Self { objects: objects.collect(), ..self }
    }

    pub(crate) fn installed(self, known: &BTreeSet<String>) -> Result<Self, String> {
        let is_known = |id: &str| core::iter::successors(Some(id), |held| self.objects.get(*held)?.parent.as_deref()).any(|held| known.contains(held));
        let (kept, foreign): (BTreeMap<_, _>, BTreeMap<_, _>) = self.objects.iter().map(|(id, object)| (id.clone(), object.clone())).partition(|(id, _)| is_known(id));
        foreign.into_keys().find(|id| id.starts_with("routine ")).map_or(Ok(Self { objects: kept, ..Self::default() }), Err)
    }

    pub(crate) fn added(&self, known: [&BTreeSet<String>; 2]) -> Option<&str> {
        self.objects.iter().find(|(id, object)| object.shape.as_deref() != Some("") && known.iter().all(|names| !names.contains(*id))).map(|(id, _)| id.as_str())
    }

    pub(crate) fn created(&self, database: &str) -> Result<Changes, PostgresError> {
        let created = Self { reserved: Vec::new(), unsupported: Vec::new(), ..self.clone() };
        Self::default().changes(&created, database, &BTreeSet::new())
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
        let fates = live.iter().merge_join_by(desired, |(held, _), (wanted, _)| held.cmp(wanted)).filter_map(|entry| match entry {
            EitherOrBoth::Left((id, held)) => (held.origin == Origin::Declared).then_some((id.as_str(), Fate::Dropped)),
            EitherOrBoth::Right((id, wanted)) => (wanted.origin == Origin::Declared).then_some((id.as_str(), Fate::Created)),
            EitherOrBoth::Both((id, held), (_, wanted)) => held.fate(wanted).map(|fate| (id.as_str(), fate)),
        });
        let mut compared = Self { live, desired, fates: fates.collect() };
        let dependents = live.iter().flat_map(|(id, held)| held.needs.iter().map(move |need| (need.as_str(), id.as_str()))).into_group_map();
        let mut disturbed = compared.fates.keys().copied().filter(|id| compared.leaves(id) || compared.converts(id)).collect::<Vec<_>>();
        while let Some(id) = disturbed.pop() {
            for dependent in dependents.get(id).into_iter().flatten() {
                let held = &live[*dependent];
                let is_within = held.parent.as_deref() == Some(id);
                let is_released = compared.converts(dependent) && !desired[*dependent].needs.contains(id);
                if compared.leaves(dependent) || held.origin == Origin::Inherited || is_released || held.follows_column && !compared.leaves(id) {
                    continue;
                }
                if held.origin == Origin::Managed || !is_within && (held.loses.is_some() || held.drop.is_none()) {
                    return Err(format!("cannot change {} while {} depends on it", live[id].path, held.path));
                }
                compared.fates.insert(dependent, Fate::Replaced);
                disturbed.push(dependent);
            }
        }
        Ok(compared)
    }

    fn leaves(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Dropped | Fate::Replaced)) }

    fn arrives(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Created | Fate::Replaced)) }

    fn converts(&self, id: &str) -> bool { self.fates.get(id) == Some(&Fate::Altered) && self.desired[id].converts.is_some() }

    fn opens(&self, id: &str) -> bool {
        let (held, wanted) = (self.live.get(id), self.desired.get(id));
        let is_unguarded = held.zip(wanted).is_some_and(|(held, wanted)| held.guard > wanted.guard && !(self.leaves(id) && held.loses.is_some()));
        let table = held.or(wanted).and_then(|policy| policy.parent.as_ref()).filter(|table| !self.leaves(table));
        let is_guarded = table.and_then(|table| self.live.get(table)).is_some_and(|table| table.guard > Guard::Open);
        let admits = held.is_some_and(|held| held.policy == Some(Policy::Restrictive)) || wanted.is_some_and(|wanted| wanted.policy == Some(Policy::Permissive));
        let differs = |object: &str| self.live.get(object).map(Object::stated) != self.desired.get(object).map(Object::stated);
        let calls_changed = || wanted.is_some_and(|policy| policy.needs.iter().any(|need| need.starts_with("routine ") && differs(need)));
        is_unguarded || is_guarded && admits && (differs(id) || calls_changed())
    }

    fn hazards(&self) -> impl Iterator<Item = Hazard> {
        let objects = chain!(self.live, self.desired).filter(|(id, _)| self.opens(id));
        let opened = objects.map(|(_, object)| Hazard { kind: HazardKind::ExposeRows, path: object.path.clone() });
        let lost = self.fates.iter().filter_map(|(&id, fate)| {
            let leaving = |held: Option<&String>| held.is_some_and(|parent| self.leaves(parent) || self.live[parent].parent.as_ref().is_some_and(|parent| self.leaves(parent)));
            let kind = match (fate, self.live.get(id), self.desired.get(id)) {
                (Fate::Dropped | Fate::Replaced, Some(held), _) => held.loses.filter(|_| !leaving(held.parent.as_ref()) && !leaving(held.owner.as_ref())),
                (Fate::Altered, Some(held), Some(wanted)) => wanted.converts.or_else(|| held.restarts(wanted).then_some(HazardKind::RestartSequence)),
                _ => None,
            };
            Some(Hazard { kind: kind?, path: self.live.get(id)?.path.clone() })
        });
        lost.chain(opened)
    }

    fn changes(&self) -> Result<Changes, String> {
        let extended = self.live.iter().filter_map(|(id, held)| held.extended_by(self.desired.get(id)?)).flatten();
        let Departures { obsolete, asides, dropped, trailing, retired } = self.departures()?;
        let (created, online) = self.arrivals()?;
        let retired = retired.into_iter().map(|statement| Online { statement, blocks: false });
        Ok(Changes { before: extended.chain(obsolete).collect(), together: [asides, dropped, created, trailing].concat(), online: online.into_iter().chain(retired).collect(), ..Changes::default() })
    }

    fn departures(&self) -> Result<Departures, String> {
        let live = self.live;
        let has_leaving_parent = |id: &str| live[id].parent.as_ref().is_some_and(|parent| self.leaves(parent));
        let crosses = |id: &str| live[id].needs.iter().any(|need| self.leaves(need) && live[id].parent.as_ref() != Some(need));
        let is_unusable = |id: &str| live[id].definition.as_ref().is_some_and(|definition| definition.ends_with(" INVALID")) || self.desired.values().any(|wanted| wanted.index.as_deref() == Some(id));
        let (retiring, leaving): (Vec<_>, Vec<_>) = self.fates.keys().copied().filter(|id| self.leaves(id)).partition(|id| live[*id].retire.is_some() && !crosses(id) && !has_leaving_parent(id));
        let (obsolete, retiring): (Vec<_>, Vec<_>) = retiring.into_iter().map(|id| (id, &live[id])).partition(|(id, _)| is_unusable(id));
        let (replaced, retiring): (Vec<_>, Vec<_>) = retiring.into_iter().partition(|(id, _)| self.arrives(id));
        let is_stated = |id: &str| !has_leaving_parent(id) || live[id].loses.is_none() && live[id].drop.is_some() && crosses(id);
        let (dropped, trailing) = ordered(live, leaving.into_iter(), is_stated)?.into_iter().rev().fold((Vec::new(), Vec::new()), |(mut dropped, mut trailing), id| {
            let is_held = live.iter().any(|(dependent, held)| held.needs.contains(id) && (self.converts(dependent) || trailing.contains(&dependent.as_str())));
            if is_held { &mut trailing } else { &mut dropped }.push(id);
            (dropped, trailing)
        });
        let stated = |ids: Vec<&str>| ids.into_iter().filter_map(|id| live[id].drop.clone()).collect();
        let (asides, set_aside): (Vec<_>, Vec<_>) = replaced.into_iter().filter_map(|(_, held)| held.aside.clone()).unzip();
        let retired = |held: Vec<(&str, &Object)>| held.into_iter().filter_map(|(_, held)| held.retire.clone()).collect::<Vec<_>>();
        Ok(Departures { obsolete: retired(obsolete), asides, dropped: stated(dropped), trailing: stated(trailing), retired: [set_aside, retired(retiring)].concat() })
    }

    fn arrivals(&self) -> Result<(Vec<String>, Vec<Online>), String> {
        let desired = self.desired;
        let has_new_parent = |id: &str| desired[id].parent.as_ref().is_some_and(|parent| self.arrives(parent));
        let arriving = ordered(desired, self.fates.iter().filter(|(_, fate)| **fate != Fate::Dropped).map(|(id, _)| *id), |id| !(desired[id].is_inline && has_new_parent(id)))?;
        let (mut late, mut together, mut online) = (BTreeSet::new(), Vec::new(), Vec::new());
        for id in arriving {
            let (fate, wanted) = (self.fates.get(id).copied().unwrap_or(Fate::Created), &desired[id]);
            let builds = wanted.online.is_some() && !has_new_parent(id) && (fate == Fate::Created || fate == Fate::Replaced && wanted.index.is_none());
            let (stated, [built, attached]) = match (fate, &wanted.alter) {
                (Fate::Altered, Some(alter)) if wanted.pending.is_some() => (None, [Some(alter.clone()), None]),
                (Fate::Altered, Some(alter)) => (Some(self.live.get(id).filter(|held| held.restarts(wanted)).map_or_else(|| alter.clone(), |_| format!("{alter} RESTART"))), [None, None]),
                _ if builds => (wanted.pending.clone(), [wanted.online.clone(), wanted.attach.clone()]),
                _ => (Some(wanted.create.clone()), [None, None]),
            };
            let is_late = stated.is_none() || wanted.needs.iter().any(|need| late.contains(need.as_str()));
            (is_late || builds).then(|| late.insert(id));
            let (delayed, prompt) = if is_late { (stated, None) } else { (None, stated) };
            together.extend(prompt);
            online.extend([(delayed, true), (built, false), (attached, true)].into_iter().filter_map(|(statement, blocks)| Some(Online { statement: statement?, blocks })));
        }
        Ok((together, online))
    }
}

fn ordered<'schema>(objects: &'schema BTreeMap<String, Object>, selected: impl Iterator<Item = &'schema str>, is_stated: impl Fn(&str) -> bool) -> Result<Vec<&'schema str>, String> {
    let selected = selected.collect::<BTreeSet<_>>();
    let parent = |id: &&'schema str| objects.get(*id)?.parent.as_deref();
    let stating = |id: &'schema str| core::iter::successors(Some(id), parent).find(|held| selected.contains(held) && is_stated(held)).unwrap_or(id);
    let mut graph = DiGraphMap::<_, ()>::new();
    for id in selected.iter().copied().sorted_by_key(|id| (objects[*id].place, *id)).rev() {
        graph.add_node(stating(id));
    }
    for &id in &selected {
        let needs = objects[id].needs.iter().filter_map(|need| selected.get(need.as_str())).map(|need| (stating(need), stating(id)));
        graph.extend(needs.filter(|(need, statement)| need != statement));
    }
    toposort(&graph, None).map_err(|_| {
        let cycles = tarjan_scc(&graph).into_iter().filter(|members| members.len() > 1).flatten().map(|id| objects[id].path.as_str()).sorted();
        format!("holds objects that depend on each other: {}", cycles.format(", "))
    })
}
