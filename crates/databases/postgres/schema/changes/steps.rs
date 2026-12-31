use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use petgraph::Direction::Incoming;
use petgraph::algo::{kosaraju_scc, tarjan_scc, toposort};
use petgraph::graphmap::{DiGraphMap, UnGraphMap};

use super::comparison::{Change, Comparison};
use super::{Conflict, Mode, Step};
use crate::schema::catalog::{Detail, Id, Kind, Object, Origin, Retirement, Type, View, Work, lineage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Point<'schema> {
    Claim(&'schema str),
    Removal(&'schema Id),
    Build(&'schema Id),
    Arrival(&'schema Id),
    Completion(&'schema Id),
}

impl<'schema> Point<'schema> {
    const fn id(self) -> Option<&'schema Id> {
        match self {
            Self::Claim(_) => None,
            Self::Removal(id) | Self::Build(id) | Self::Arrival(id) | Self::Completion(id) => Some(id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    New,
    Addition,
    Routine,
    Removal,
}

struct Schedule<'schema> {
    compared: &'schema Comparison<'schema>,
    steps: BTreeMap<Point<'schema>, Step>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Step {
    fn transaction(work: Work, statements: impl IntoIterator<Item = String>) -> Self { Self { mode: Mode::Transaction(work), statements: statements.into_iter().collect(), .. } }

    fn definition(statement: impl Into<String>) -> Self { Self::transaction(Work::Definition, [statement.into()]) }

    fn joined(self, next: Self) -> Self {
        let mode = match (self.mode, next.mode) {
            (Mode::Transaction(work), Mode::Transaction(next)) => Mode::Transaction(work.max(next)),
            (mode, _) => mode,
        };
        Self { mode, statements: chain!(self.statements, next.statements).collect(), effects: chain!(self.effects, next.effects).collect() }
    }
}

impl<'schema> Comparison<'schema> {
    pub(super) fn steps(&'schema self) -> Result<Vec<Step>, Conflict> {
        let names = self.changes.keys().filter_map(|id| self.desired.get(id)?.name.as_deref()).collect::<BTreeSet<_>>();
        let leaving = self.changes.keys().filter(|id| self.leaves(id)).flat_map(|&id| self.removals(id, &names));
        let arriving = self.changes.iter().flat_map(|(&id, change)| self.arrivals(id, change));
        let transactions = Schedule { compared: self, steps: leaving.chain(arriving).collect() }.transactions()?;
        Ok(self.labels().chain(transactions).collect())
    }

    fn labels(&self) -> impl Iterator<Item = Step> {
        let enums = self.live.objects.iter().filter(|(id, _)| !self.changes.contains_key(*id)).filter_map(|(id, held)| match (&held.detail, &self.desired.get(id)?.detail) {
            (Detail::Type(Type::Enum(held)), Detail::Type(Type::Enum(labels))) => Some((&id.path, held, labels)),
            _ => None,
        });
        enums.flat_map(|(path, held, labels)| {
            let places = held.first().map(|label| format!("BEFORE {label}")).into_iter().chain(labels.iter().map(|label| format!("AFTER {label}")));
            let added = iter::zip(labels, places).filter(|(label, _)| !held.contains(label));
            added.map(move |(label, place)| Step { mode: Mode::Alone, statements: vec![format!("ALTER TYPE {path} ADD VALUE {label} {place}")], .. })
        })
    }

    // --- [REMOVALS]

    fn removals(&self, id: &'schema Id, names: &BTreeSet<&str>) -> Vec<(Point<'schema>, Step)> {
        let held = &self.live.objects[id];
        let is_bound = || self.held_needs(id).into_iter().any(|need| self.leaves(need) || self.converts(need));
        let is_claimed = held.name.as_deref().is_some_and(|name| names.contains(name));
        match held.retirement.as_ref().filter(|_| !is_bound()) {
            None => held.drop.iter().filter(|_| self.is_stated(id)).map(|statement| (Point::Removal(id), Step::definition(statement))).collect(),
            Some(_) if held.is_unfinished && self.arrives(id) => Vec::new(),
            Some(Retirement { drop, .. }) if held.is_unfinished => vec![(Point::Removal(id), drop.clone())],
            Some(Retirement { rename, former, .. }) if is_claimed => vec![(Point::Removal(id), Step::definition(rename)), (Point::Completion(id), former.clone())],
            Some(Retirement { drop, .. }) => vec![(Point::Completion(id), drop.clone())],
        }
    }

    fn is_stated(&self, id: &Id) -> bool {
        let Object { parent, origin, loss, drop, .. } = &self.live.objects[id];
        let parent = parent.as_ref().filter(|parent| self.leaves(parent));
        let is_apart = || *origin == Origin::Declared && loss.is_none() && drop.is_some() && self.held_needs(id).into_iter().any(|need| Some(need) != parent && self.leaves(need));
        parent.is_none() && self.partitioned_source(id).is_none() || is_apart()
    }

    fn partitioned_source(&self, id: &Id) -> Option<&'schema Id> {
        let held = self.live.objects.get(id).filter(|_| self.is_inherited(id))?;
        held.inherited().find(|(link, _)| link.kind == Kind::Partition).map(|(_, source)| source)
    }

    // --- [ARRIVALS]

    fn is_part(&self, id: &Id) -> bool {
        self.desired.get(id).is_some_and(|object| {
            let is_installed = id.kind == Kind::Index && object.parent.as_ref().is_some_and(|parent| self.changes.get(parent) == Some(&Change::Prepared));
            let is_attached = object.is_inline || object.origin != Origin::Declared || is_installed;
            self.is_given(object) || is_attached && object.parent.as_ref().is_some_and(|parent| self.arrives(parent))
        })
    }

    fn giver(&self, id: &Id) -> Option<&'schema Id> {
        let object = self.desired.get(id)?;
        let mut sources = object.inherited().map(|(_, source)| source).filter(|_| self.is_given(object));
        sources.find(|source| self.arrives(source)).or(object.parent.as_ref())
    }

    fn arrivals(&self, id: &'schema Id, change: &Change<'_>) -> Vec<(Point<'schema>, Step)> {
        let Some(&object) = self.desired.get(id) else { return Vec::new() };
        let completion = || object.completion.clone().map(|step| (Point::Completion(id), step));
        let is_separate = object.parent.as_ref().is_none_or(|parent| !self.arrives(parent));
        match (change, &object.beside, &object.online) {
            (Change::Altered { statements, work }, ..) => vec![(Point::Arrival(id), Step::transaction(*work, statements.iter().map(Cow::to_string)))],
            (Change::Validated, ..) => completion().into_iter().collect(),
            _ if self.is_part(id) => Vec::new(),
            (Change::Prepared, Some(beside), _) => {
                let standing = self.live.objects.get(&beside.place);
                let build = standing.is_none_or(|held| held.is_unfinished).then(|| (Point::Build(id), beside.build.clone()));
                let installed = chain!(standing.and_then(|held| held.renaming.clone()), [beside.install.clone()], self.privileges(id, object));
                chain!(build, [(Point::Arrival(id), Step::transaction(Work::Definition, installed))]).collect()
            }
            (Change::Exchanged, _, Some(online)) if is_separate => chain!([(Point::Arrival(id), online.clone())], completion()).collect(),
            (Change::Exchanged | Change::Prepared, ..) => vec![(Point::Arrival(id), self.creation(id, object))],
        }
    }

    fn creation(&self, id: &Id, object: &Object) -> Step {
        let is_numbered = |need: &Id| match need.kind {
            Kind::Column => self.live.objects.contains_key(need) && !self.arrives(need),
            Kind::Sequence => !self.live.objects.contains_key(need),
            _ => true,
        };
        let following = object.following.as_ref().filter(|_| match &self.live.objects.get(id).unwrap_or(object).detail {
            Detail::View(View { is_populated, .. }) => *is_populated,
            _ => object.requirements().all(is_numbered),
        });
        let is_new = object.parent.as_ref().is_some_and(|parent| parent.kind != Kind::MaterializedView && self.arrives(parent));
        let work = if is_new { Work::Definition } else { object.work };
        let work = following.map_or(work, |following| work.max(following.work));
        Step::transaction(work, chain!(object.create.clone(), following.map(|following| following.statement.clone()), self.privileges(id, object)))
    }

    fn privileges(&self, id: &Id, object: &Object) -> impl Iterator<Item = String> {
        let held = self.live.objects.get(id);
        let shown = held.into_iter().flat_map(Object::view_columns).filter(|column| object.view_columns().iter().any(|other| other.name == column.name));
        chain!(held.and_then(|held| held.privileges.clone()), shown.filter_map(|column| column.privileges.clone()))
    }

    // --- [ORDER]

    fn relation(&self, id: &'schema Id) -> Option<&'schema str> {
        let mut holders = lineage(|id| self.desired.get(id).copied().or_else(|| self.live.objects.get(id)), id);
        holders.find(|held| matches!(held.kind, Kind::Table | Kind::MaterializedView)).map(|table| table.path.as_str())
    }

    fn order(&self, id: &Id) -> Order {
        let is_held = |id: &Id| self.live.objects.contains_key(id);
        let locks = matches!(id.kind, Kind::Constraint | Kind::Partition | Kind::Inheritance).then(|| self.desired.get(id)).flatten();
        let locks_held = locks.is_some_and(|object| object.needs.iter().any(|need| is_held(need) && !self.leaves(need)));
        match id.kind {
            _ if !locks_held && !lineage(|id| self.desired.get(id).copied(), id).any(is_held) => Order::New,
            Kind::Routine | Kind::Aggregate | Kind::Trigger if self.desired.contains_key(id) => Order::Routine,
            _ if is_held(id) => Order::Removal,
            _ => Order::Addition,
        }
    }
}

// --- [SCHEDULE]

impl<'schema> Schedule<'schema> {
    fn stated(&self, point: Point<'schema>) -> Option<Point<'schema>> { self.steps.contains_key(&point).then_some(point) }

    fn removal(&self, id: &'schema Id) -> Option<Point<'schema>> {
        let holder = |held: &&'schema Id| self.compared.partitioned_source(held).or_else(|| self.compared.live.objects.get(*held)?.parent.as_ref());
        let mut holders = iter::successors(Some(id), holder);
        self.compared.leaves(id).then(|| holders.find(|held| self.compared.is_stated(held)).map(Point::Removal)).flatten()
    }

    fn arrival(&self, id: &'schema Id) -> Option<Point<'schema>> {
        let mut holders = iter::successors(Some(id), |held| self.compared.giver(held));
        self.compared.desired.contains_key(id).then(|| holders.find(|held| !self.compared.is_part(held)).map(Point::Arrival)).flatten()
    }

    fn entry(&self, id: &'schema Id) -> Option<Point<'schema>> { self.stated(Point::Build(id)).or_else(|| self.arrival(id)) }

    fn exit(&self, id: &'schema Id) -> Option<Point<'schema>> { self.stated(Point::Completion(id)).or_else(|| self.arrival(id)) }

    // --- [EDGES]

    fn edges(&self) -> impl Iterator<Item = (Point<'schema>, Point<'schema>)> {
        let Comparison { changes, recomputed, .. } = self.compared;
        let own = changes.keys().flat_map(|&id| chain!(self.stated(Point::Build(id)), self.removal(id), self.arrival(id), self.stated(Point::Completion(id))).tuple_windows());
        let domains = changes.keys().filter_map(|&id| Some((self.compared.desired.get(id)?.parent.as_ref().filter(|parent| parent.kind == Kind::Domain)?, id))).into_group_map();
        let needed = changes.keys().flat_map(move |&id| chain!(self.removals(id), self.arrivals(id, &domains), self.claims(id)));
        let parts = changes.keys().filter_map(|&id| Some((self.compared.relation(id)?, id))).into_group_map();
        let given = self.compared.desired.values().flat_map(|object| object.inherited()).into_group_map();
        let linked =
            changes.keys().copied().filter(|id| matches!(id.kind, Kind::Partition | Kind::Inheritance)).flat_map(move |link| self.links(link, &parts, given.get(link).map_or_default(Vec::as_slice)));
        let recomputed = recomputed.iter().filter_map(|&(routine, result)| self.exit(routine).zip(self.entry(result)));
        chain!(own, needed, linked, recomputed).filter(|(one, next)| one != next)
    }

    fn removals(&self, id: &'schema Id) -> Vec<(Point<'schema>, Point<'schema>)> {
        let Comparison { live, changes, .. } = self.compared;
        let (Some(held), removal) = (live.objects.get(id), self.removal(id)) else { return Vec::new() };
        let needed = self.compared.desired_needs(id);
        let needs = self.compared.held_needs(id).into_iter().map(|need| self.compared.taken.get(need).copied().unwrap_or(need)).filter(|need| changes.contains_key(*need));
        let ended = needs.filter_map(|need| match removal {
            Some(removal) => Some((removal, self.removal(need).or_else(|| self.entry(need))?)),
            None => Some((self.arrival(id)?, self.removal(need).filter(|_| !needed.contains(need))?)),
        });
        let stated = |id: &'schema Id| self.removal(id).filter(|point| *point == Point::Removal(id));
        let copied = held.inherited().flat_map(|(link, source)| {
            let first = stated(link).or_else(|| stated(source).filter(|_| self.compared.is_inherited(id)));
            let freed = first.zip(removal);
            let taken = self.removal(link).filter(|point| *point != Point::Removal(link)).zip(self.removal(source));
            let renewed = removal.filter(|_| self.compared.leaves(source) && self.compared.arrives(source)).zip(self.arrival(source));
            chain!(freed, taken, renewed)
        });
        ended.chain(copied).collect()
    }

    fn arrivals(&self, id: &'schema Id, domains: &HashMap<&'schema Id, Vec<&'schema Id>>) -> Vec<(Point<'schema>, Point<'schema>)> {
        let needs = self.compared.desired_needs(id);
        let parent = self.compared.desired.get(id).and_then(|object| object.parent.as_ref());
        let domains = needs.iter().filter(|need| need.kind == Kind::Domain && Some(**need) != parent).filter_map(|domain| domains.get(domain)).flatten();
        let settled = domains.filter_map(|part| self.arrival(part)).collect::<Vec<_>>();
        let needed = needs.into_iter().filter(|need| self.compared.changes.contains_key(*need)).filter_map(|need| self.exit(need));
        chain!(settled, needed).filter_map(|point| Some((point, self.entry(id)?))).collect()
    }

    fn claims(&self, id: &'schema Id) -> impl Iterator<Item = (Point<'schema>, Point<'schema>)> {
        let Comparison { live, desired, .. } = self.compared;
        let claims = |object: Option<&'schema Object>| object.into_iter().flat_map(|object| chain!(&object.name, &object.role)).map(String::as_str);
        let (held, object) = (live.objects.get(id), desired.get(id).copied());
        let (removal, arrival) = (self.removal(id), self.arrival(id));
        let freed = claims(held).filter(move |claim| removal.is_some() || !claims(object).any(|other| other == *claim)).filter_map(move |claim| Some((removal.or(arrival)?, Point::Claim(claim))));
        freed.chain(claims(object).filter_map(move |claim| Some((Point::Claim(claim), arrival?))))
    }

    fn links(&self, link: &'schema Id, parts: &HashMap<&'schema str, Vec<&'schema Id>>, given: &[&'schema Id]) -> Vec<(Point<'schema>, Point<'schema>)> {
        let Comparison { live, desired, .. } = self.compared;
        let objects = [live.objects.get(link), desired.get(link).copied()];
        let child = objects.into_iter().flatten().find_map(|object| object.parent.as_ref()).filter(|child| !self.compared.leaves(child));
        let [former, next] = objects.map(|object| object?.needs.first());
        let (detached, attached) = (self.removal(link), self.arrival(link).filter(|_| self.compared.arrives(link)));
        let tables = chain!(child, former, next).filter(|table| child.is_some() && !self.compared.arrives(table)).unique();
        let parts = tables.flat_map(|table| parts.get(table.path.as_str()).into_iter().flatten().map(move |part| (table, *part))).filter(|(_, part)| *part != link);
        let ordered = parts.flat_map(|(table, part)| {
            let (removal, arrival) = (self.removal(part), self.arrival(part));
            let points = match next {
                _ if former == next => [detached, attached, removal, arrival, None],
                Some(next) if table == next && !given.contains(&part) => [removal, attached, None, None, None],
                _ => [detached, removal, arrival, self.exit(part), attached],
            };
            points.into_iter().flatten().tuple_windows()
        });
        ordered.collect()
    }

    // --- [TRANSACTIONS]

    fn is_apart(&self, point: Point<'schema>) -> bool { matches!(point, Point::Completion(_)) || self.steps.get(&point).is_some_and(|step| !matches!(step.mode, Mode::Transaction(_))) }

    fn graph(&self) -> DiGraphMap<Point<'schema>, ()> {
        let Comparison { live, desired, .. } = self.compared;
        let ordinal = |point: Point<'schema>| match point {
            Point::Claim(_) => None,
            Point::Removal(id) => live.objects.get(id).map(|held| held.ordinal),
            Point::Build(id) | Point::Arrival(id) | Point::Completion(id) => desired.get(id).map(|object| object.ordinal),
        };
        let edges = self.edges().collect::<Vec<_>>();
        let points = edges.iter().copied().flat_map(<[Point<'schema>; 2]>::from).chain(self.steps.keys().copied()).unique();
        let mut graph = DiGraphMap::new();
        for point in points.sorted_unstable_by_key(|&point| (ordinal(point).unwrap_or_default(), point)).rev() {
            graph.add_node(point);
        }
        graph.extend(edges);
        graph
    }

    fn transactions(&self) -> Result<Vec<Step>, Conflict> {
        const LARGEST_ADDITION: usize = 64;
        let graph = self.graph();
        let points = toposort(&graph, None).or_else(|_| {
            let cycles = tarjan_scc(&graph).into_iter().filter(|members| members.len() > 1).flatten().filter_map(Point::id).unique().sorted_unstable().cloned();
            NEVec::try_from_vec(cycles.collect()).map_or_else(|| Ok(Vec::new()), |cycles| Err(Conflict::Cycle(cycles)))
        })?;
        let stages = points.iter().fold(HashMap::with_capacity(points.len()), |mut stages: HashMap<_, usize>, &point| {
            let former = graph.neighbors_directed(point, Incoming).filter_map(|former| Some(stages.get(&former)? + usize::from(self.is_apart(former))));
            let stage = former.fold(usize::from(!matches!(point, Point::Build(_))), usize::max);
            stages.insert(point, stage);
            stages
        });
        let is_joined = |one: Point<'schema>, next: Point<'schema>| !self.is_apart(one) && !self.is_apart(next) && stages.get(&one) == stages.get(&next);
        let joined = graph.all_edges().map(|(one, next, ())| (one, next)).filter(|&(one, next)| is_joined(one, next)).chain(points.iter().map(|&point| (point, point)));
        let groups = kosaraju_scc(&joined.collect::<UnGraphMap<_, ()>>()).into_iter().flat_map(|members| {
            let stated = members.iter().filter(|point| self.steps.contains_key(*point)).filter_map(|point| Some((self.compared.order(point.id()?), point.id()?)));
            let group = stated.reduce(|(order, first), (next, id)| (order.max(next), first.min(id)));
            members.into_iter().filter_map(move |point| Some((point, group?)))
        });
        let groups = groups.collect::<HashMap<_, _>>();
        let stated = points.into_iter().filter_map(|point| Some(((*stages.get(&point)?, self.is_apart(point), *groups.get(&point)?), self.steps.get(&point)?)));
        let stated = stated.sorted_by_key(|(place, _)| *place).collect::<Vec<_>>();
        let is_addition = |((_, is_apart, (order, _)), _): &((usize, bool, (Order, &Id)), &Step)| !is_apart && *order == Order::New;
        let grouped = stated.chunk_by(|one, next| one.0 == next.0 && !one.0.1 || one.0.0 == next.0.0 && is_addition(one) && is_addition(next));
        let limited = grouped.flat_map(|group| group.chunks(if group.first().is_some_and(is_addition) { LARGEST_ADDITION } else { usize::MAX }));
        Ok(limited.filter_map(|group| group.iter().map(|&(_, step)| step.clone()).reduce(Step::joined)).collect())
    }
}
