use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graph::DiGraph;
use serde_json::Value;
use validated::Validated;
use zirbana_document::{Role, grouped};

use super::{Attach, Builder, Description, Keyed, Kind, Made, Module, Naming, ParameterKind, RecordField, Tag, identifier, naming, placing, said, uncalled, words};
use crate::python::types::spoken;
use crate::schema::{Field, Fields, Node, Root, Shape};
use crate::{BuilderFault, CodegenError, FieldFault, KindFault, NameFault};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Scope<'shape, 'description> {
    shapes: &'shape BTreeMap<&'description str, Node<'description>>,
    kinds: &'shape BTreeMap<&'description str, (&'description str, &'description str)>,
}

struct Reference<'node, 'description> {
    from: &'description str,
    target: &'description str,
    bare: bool,
    required: &'node BTreeSet<&'description str>,
}

struct Candidate<'shape, 'description> {
    module: Module<'description>,
    shape: &'description str,
    node: &'shape Node<'description>,
    union: &'shape [Node<'description>],
    name: &'description str,
    positional: &'shape [&'description str],
    root: bool,
}

struct Built<'shape, 'description> {
    module: Module<'description>,
    builder: Builder<'description>,
    served: Vec<Served<'shape, 'description>>,
    near: Vec<(&'description str, (&'description str, &'description str))>,
}

#[derive(Clone, Copy)]
struct Served<'shape, 'description> {
    field: &'description str,
    place: (&'description str, &'description str),
    by: &'description str,
    values: &'shape Node<'description>,
}

struct Walk<'shape, 'description> {
    within: &'description str,
    path: Option<Vec<Option<&'description str>>>,
    crossed: Vec<&'shape Fields<'description>>,
    named: Vec<&'description str>,
}

struct Mark<'shape, 'description> {
    field: &'description str,
    path: Option<Vec<Option<&'description str>>>,
    node: &'shape Node<'description>,
    crossed: Vec<&'shape Fields<'description>>,
    place: (&'description str, &'description str),
}

impl<'description> Description<'description> {
    pub fn read(description: &'description Value) -> Result<Self, NEVec<CodegenError>> {
        fn unknown<'description>(scope: Scope<'_, 'description>, references: &[Reference<'_, 'description>]) -> impl Iterator<Item = CodegenError> {
            let absent = references.iter().map(|reference| reference.target).filter(|target| !scope.shapes.contains_key(target));
            let absent = absent.collect::<BTreeSet<_>>();
            absent.into_iter().map(|name| CodegenError::Name { name: name.to_owned(), fault: NameFault::Unknown })
        }

        fn cycles(references: &[Reference<'_, '_>]) -> impl Iterator<Item = CodegenError> {
            let unions = grouped::<_, _, Vec<_>>(references.iter().filter(|reference| reference.bare).map(|reference| (reference.from, [reference.target])));
            looped(&unions).map(|name| CodegenError::Name { name: name.to_owned(), fault: NameFault::Cycle })
        }

        fn unnarrowed<'description>(scope: Scope<'_, 'description>, narrowed: &BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>) -> impl Iterator<Item = CodegenError> {
            let held = |name: &str, sets: &BTreeSet<BTreeSet<&str>>| match scope.shapes.get(name).map(|node| &node.shape) {
                Some(Shape::Record(fields)) => sets.iter().flatten().all(|field| fields.get(field).is_some_and(|held| !held.required)),
                Some(
                    Shape::Null
                    | Shape::String
                    | Shape::Integer
                    | Shape::Boolean
                    | Shape::Word(_)
                    | Shape::List { item: _, non_empty: _ }
                    | Shape::Map(_)
                    | Shape::Union(_)
                    | Shape::Named { name: _, required: _ },
                )
                | None => false,
            };
            let unheld = narrowed.iter().filter(|(name, sets)| !held(name, sets));
            let refused = unheld.map(|(name, _)| CodegenError::Name { name: (*name).to_owned(), fault: NameFault::Narrowed });
            refused.collect::<Vec<_>>().into_iter()
        }

        fn segments(candidates: &[Candidate<'_, '_>]) -> impl Iterator<Item = CodegenError> {
            let counted = grouped::<_, _, BTreeSet<_>>(candidates.iter().map(|candidate| (candidate.module.last(), [&candidate.module])));
            let unspelled = counted.keys().filter(|last| !strict(last));
            let unspelled = unspelled.map(|last| CodegenError::Name { name: (*last).to_owned(), fault: NameFault::Unspelled });
            let shared = counted.iter().filter(|(_, modules)| modules.len() > 1);
            let shared = shared.map(|(last, _)| CodegenError::Name { name: (*last).to_owned(), fault: NameFault::Shared });
            iter::chain(unspelled, shared).collect::<Vec<_>>().into_iter()
        }

        fn unkeyed<'description>(built: &[Built<'_, 'description>], served: &[(&'description str, &Served<'_, 'description>)]) -> impl Iterator<Item = CodegenError> {
            let places = served.iter().map(|(_, served)| served.place).collect::<BTreeSet<_>>();
            let near = built.iter().flat_map(|built| built.near.iter().map(move |(field, place)| (built.builder.name, *field, *place)));
            let unserved = near.filter(move |(_, _, place)| !places.contains(place));
            unserved.map(|(builder, field, _)| CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: FieldFault::Unkeyed })
        }

        fn rekeyed<'description>(
            keys: &BTreeMap<&'description str, (&'description str, &Node<'description>)>,
            served: &[(&'description str, &Served<'_, 'description>)],
        ) -> impl Iterator<Item = CodegenError> {
            let refused = served.iter().filter(|(_, entry)| keys.get(entry.by).is_some_and(|(_, values)| *values != entry.values));
            let refused = refused.map(|(builder, entry)| CodegenError::Field { builder: (*builder).to_owned(), field: entry.field.to_owned(), fault: FieldFault::Rekeyed });
            refused.collect::<Vec<_>>().into_iter()
        }

        fn recursive<'description>(keys: &BTreeMap<&'description str, (&'description str, &Node<'description>)>) -> impl Iterator<Item = CodegenError> {
            let reached = |values: &Node<'description>| {
                let held = inline(values, true).into_iter().filter_map(|(held, _)| match held.role {
                    Some(Role::Key(other)) => Some(other),
                    Some(
                        Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_) | Role::Forms(_),
                    )
                    | None => None,
                });
                held.collect::<Vec<_>>()
            };
            let reaching = keys.iter().map(|(by, (_, values))| (*by, reached(values))).collect::<BTreeMap<_, _>>();
            let found = looped(&reaching).filter_map(|key| keys.get_key_value(key)).map(|(by, (builder, _))| (*builder, *by));
            let refused = found.map(|(builder, by)| CodegenError::Field { builder: builder.to_owned(), field: by.to_owned(), fault: FieldFault::Recursive });
            refused.collect::<Vec<_>>().into_iter()
        }

        fn home<'description>(built: &[Built<'_, 'description>], scope: Scope<'_, 'description>) -> BTreeMap<&'description str, Module<'description>> {
            let first = built.iter().map(|built| &built.module).min();
            let held = grouped::<_, _, BTreeSet<_>>(built.iter().map(|built| (built.builder.shape, [&built.module])));
            let homed = |name: &'description str| match held.get(name).map(|homes| homes.iter().copied().collect::<Vec<_>>()) {
                Some([home]) => Some(home),
                Some(_) | None => first,
            };
            let named = scope.shapes.keys().copied().filter(|name| !scope.kinds.contains_key(name));
            named.filter_map(|name| homed(name).map(|module| (name, module.clone()))).collect()
        }

        fn rows<'description>(builders: &[(Module<'description>, Builder<'description>)]) -> Validated<BTreeMap<&'description str, &'description str>, CodegenError> {
            let rows = builders.iter().flat_map(|(_, builder)| builder.attached.iter().map(move |attach| (builder.name, attach)));
            let rows = rows.collect::<Vec<_>>();
            let first = rows.iter().rev().map(|(_, attach)| (attach.shape, attach.row)).collect::<BTreeMap<_, _>>();
            let refused = rows.iter().filter(|(_, attach)| first.get(attach.shape).is_some_and(|row| *row != attach.row));
            let refused = refused.map(|(builder, attach)| CodegenError::Field { builder: (*builder).to_owned(), field: attach.field.to_owned(), fault: FieldFault::Unattached });
            refused.map(Err).collect::<Validated<Vec<()>, _>>().map(|_| first)
        }

        fn unreached(read: &Description<'_>) -> impl Iterator<Item = CodegenError> {
            let builders = read.modules.values().flatten();
            let fields = builders.flat_map(|builder| iter::repeat(builder.name).zip(placing(&builder.made)));
            let fields = fields.map(|(builder, entry)| (builder, entry.key, &entry.field.node));
            let nodes = fields.flat_map(|(builder, field, node)| {
                let item = match &node.shape {
                    Shape::List { item, non_empty: _ } => Some(&**item),
                    Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named { name: _, required: _ } => None,
                };
                let listed = item.is_some_and(|item| matches!(item.role, Some(Role::Uncalled(_))));
                iter::chain([node], item).flat_map(|held| iter::chain([held], members(held))).map(move |held| (builder, field, held, listed))
            });
            let unmade = |node: &Node<'_>| uncalled(read, node).is_some_and(|found| found.is_empty() || found.len() != words(read, node).len());
            let unreached = nodes.filter(|(_, _, node, listed)| *listed || unmade(node));
            let unreached = unreached.map(|(builder, field, _, _)| (builder, field)).collect::<BTreeSet<_>>();
            let refused = unreached.into_iter().map(|(builder, field)| (builder.to_owned(), field.to_owned()));
            refused.map(|(builder, field)| CodegenError::Field { builder, field, fault: FieldFault::Uncalled })
        }

        let Root { title, mut shapes, node: root } = serde_path_to_error::deserialize(description).map_err(CodegenError::from)?;
        if shapes.insert(title, root).is_some() {
            return Err(CodegenError::Name { name: title.to_owned(), fault: NameFault::Twice }.into());
        }
        let references = shapes.iter().flat_map(|(from, node)| references(from, node)).collect::<Vec<_>>();
        let narrowing = references.iter().filter(|reference| !reference.required.is_empty());
        let narrowed = grouped::<_, _, BTreeSet<_>>(narrowing.map(|reference| (reference.target, [reference.required.clone()])));
        let kinds = shapes
            .iter()
            .filter_map(|(name, node)| {
                let Some(Role::Kind { word, part }) = node.role else { return None };
                Some((*name, (word, part)))
            })
            .collect::<BTreeMap<_, _>>();
        let scope = Scope { shapes: &shapes, kinds: &kinds };
        let candidates = candidates(scope, title);
        let faults = iter::chain(unknown(scope, &references), cycles(&references)).chain(unnarrowed(scope, &narrowed));
        let faults = faults.chain(segments(&candidates));
        let built = candidates.iter().map(|candidate| match build(scope, candidate) {
            Ok(built) => Validated::Good(built),
            Err(refusals) => Validated::Fail(refusals),
        });
        let built = faults.map(Err).collect::<Validated<Vec<()>, _>>().map2(built.collect(), |_, built: Vec<_>| built).ok()?;
        let served = built.iter().flat_map(|built| built.served.iter().map(move |entry| (built.builder.name, entry))).collect::<Vec<_>>();
        let keys = served.iter().rev().map(|(builder, entry)| (entry.by, (*builder, entry.values))).collect::<BTreeMap<_, _>>();
        let checked = iter::chain(unkeyed(&built, &served), rekeyed(&keys, &served)).chain(recursive(&keys));
        let checked = checked.map(Err).collect::<Validated<Vec<()>, _>>();
        let homes = home(&built, scope);
        let keys = keys.into_iter().map(|(by, (_, values))| (by, values.clone())).collect();
        let builders = built.into_iter().map(|Built { module, builder, served: _, near: _ }| (module, builder)).collect::<Vec<_>>();
        let referred = shapes.values().flat_map(|node| inline(node, true)).filter_map(|(held, _)| match &held.shape {
            Shape::Named { name, required: _ } if !matches!(held.role, Some(Role::Identity)) => Some(*name),
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Map(_)
            | Shape::Record(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ } => None,
        });
        let referred = referred.collect::<BTreeSet<_>>();
        let (rowed, identified) = (rows(&builders), identify(&kinds, &builders, &referred));
        let joined = checked.map4(rowed, identified, group(scope, builders), |_, rowed, identified, grouped| (rowed, identified, grouped));
        let (attached, identities, (modules, makers)) = joined.ok()?;
        let unspoken = unspoken(&modules, &narrowed).collect::<Vec<_>>();
        let shapes = shapes.into_iter().filter_map(|(name, node)| homes.get(name).map(|module| (name, (module.clone(), node)))).collect();
        let read = Self { shapes, modules, identities, attached, narrowed, keys, makers };
        let refusals = iter::chain(unspoken, unreached(&read)).collect::<Vec<_>>();
        NEVec::try_from_vec(refusals).map_or(Ok(read), Err)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn members<'node, 'description>(node: &'node Node<'description>) -> &'node [Node<'description>] {
    match &node.shape {
        Shape::Union(members) => members,
        Shape::Null
        | Shape::String
        | Shape::Integer
        | Shape::Boolean
        | Shape::Word(_)
        | Shape::List { item: _, non_empty: _ }
        | Shape::Map(_)
        | Shape::Record(_)
        | Shape::Named { name: _, required: _ } => &[],
    }
}

fn inline<'node, 'description>(node: &'node Node<'description>, bare: bool) -> Vec<(&'node Node<'description>, bool)> {
    let inner = match &node.shape {
        Shape::Union(members) => members.iter().flat_map(|member| inline(member, bare)).collect(),
        Shape::Record(fields) => fields.values().flat_map(|field| inline(&field.node, false)).collect(),
        Shape::List { item, non_empty: _ } | Shape::Map(item) => inline(item, false),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
    };
    iter::chain([(node, bare)], inner).collect()
}

fn references<'node, 'description>(from: &'description str, node: &'node Node<'description>) -> impl Iterator<Item = Reference<'node, 'description>> {
    inline(node, true).into_iter().filter_map(move |(held, bare)| {
        let Shape::Named { name: target, required } = &held.shape else { return None };
        Some(Reference { from, target, bare, required })
    })
}

fn looped<'description>(reaching: &BTreeMap<&'description str, Vec<&'description str>>) -> impl Iterator<Item = &'description str> + use<'description> {
    let names = reaching.keys().copied().collect::<Vec<_>>();
    let positions = names.iter().enumerate().map(|(position, name)| (*name, position)).collect::<BTreeMap<_, _>>();
    let edges = reaching.values().enumerate().flat_map(|(from, next)| next.iter().filter_map(|to| positions.get(to)).map(move |to| (from, *to)));
    let graph = DiGraph::<(), (), usize>::from_edges(edges);
    let looped = tarjan_scc(&graph).into_iter().filter(|part| part.len() > 1 || part.iter().any(|node| graph.contains_edge(*node, *node)));
    let looped = looped.flatten().filter_map(|node| names.get(node.index()).copied()).collect::<BTreeSet<_>>();
    looped.into_iter()
}

fn candidates<'shape, 'description>(scope: Scope<'shape, 'description>, title: &'description str) -> Vec<Candidate<'shape, 'description>> {
    let candidate = |shape: &'description str, member: &'shape Node<'description>, union: &'shape [Node<'description>]| {
        let Some(Role::Builder { name, module, positional }) = &member.role else { return None };
        Some(Candidate { module: Module::from(*module), shape, node: member, union, name, positional, root: shape == title })
    };
    let each = |(shape, node): (&'shape &'description str, &'shape Node<'description>)| {
        let union = members(node);
        let variants = union.iter().map(move |variant| (variant, union));
        iter::chain([(node, &[][..])], variants).filter_map(move |(member, within)| candidate(shape, member, within))
    };
    scope.shapes.iter().flat_map(each).collect()
}

fn build<'shape, 'description>(scope: Scope<'shape, 'description>, candidate: &Candidate<'shape, 'description>) -> Result<Built<'shape, 'description>, NEVec<CodegenError>> {
    fn place<'description>(scope: Scope<'_, 'description>, builder: &str, argument: bool, field: &str, placed: &Field<'description>) -> Result<ParameterKind<'description>, CodegenError> {
        let refused = |fault| Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault });
        match (argument, &placed.node.role) {
            (true, Some(Role::Identity))
                if let Shape::Named { name: identity, required: _ } = &placed.node.shape
                    && let Some(&(word, part)) = scope.kinds.get(identity) =>
                Ok(ParameterKind::Name { word, part }),
            (true, Some(Role::Identity)) => refused(FieldFault::Kindless),
            (false, Some(Role::Identity)) => refused(FieldFault::Unnamed),
            (true, Some(Role::Fill(_))) => refused(FieldFault::Filled),
            (false, Some(Role::Fill(fill))) => Ok(ParameterKind::Kernel(*fill)),
            (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_) | Role::Forms(_)) | None)
                if !strict(field) =>
                refused(FieldFault::Unspelled),
            (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_) | Role::Forms(_)) | None) =>
                Ok(ParameterKind::Argument),
            (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_) | Role::Forms(_)) | None) =>
                Ok(ParameterKind::Option),
        }
    }

    fn unordered<'description>(fields: &[RecordField<'description>]) -> Option<&'description str> {
        let mut later = fields.iter().skip_while(|entry| !matches!(entry.kind, ParameterKind::Argument) || entry.field.required).skip(1);
        let found = later.find(|entry| match entry.kind {
            ParameterKind::Name { word: _, part: _ } => true,
            ParameterKind::Argument | ParameterKind::Option => entry.field.required,
            ParameterKind::Kernel(_) => false,
        });
        found.map(|entry| entry.key)
    }

    fn marks<'shape, 'description>(
        scope: Scope<'shape, 'description>,
        walk: Walk<'shape, 'description>,
        key: Option<&'description str>,
        node: &'shape Node<'description>,
        variant: bool,
    ) -> Vec<Mark<'shape, 'description>> {
        let Walk { within, path, crossed, named } = walk;
        let path = path.map(|path| iter::chain(path, key.map(Some)).collect::<Vec<_>>());
        let (marked, builder) = match (key, &node.role) {
            (Some(field), Some(Role::Key(_) | Role::Attach(_))) => {
                let each = matches!((&node.role, &node.shape), (Some(Role::Key(_)), Shape::Map(_))).then_some(None);
                let path = path.as_ref().map(|path| iter::chain(path.iter().copied(), each).collect());
                (Some(Mark { field, path, node, crossed: crossed.clone(), place: (within, field) }), None)
            }
            (_, Some(Role::Builder { name: _, module: _, positional: _ })) => (None, placed(scope, node, variant).map(|(_, _, record)| record)),
            (None, Some(Role::Key(_) | Role::Attach(_))) | (_, Some(Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Uncalled(_) | Role::Forms(_)) | None) => (None, None),
        };
        let crossed = iter::chain(crossed, builder).collect::<Vec<_>>();
        let deeper = |at, trail, seen| Walk { within: at, path: trail, crossed: crossed.clone(), named: seen };
        let inner = match &node.shape {
            Shape::Record(fields) => fields.iter().flat_map(|(inner, field)| marks(scope, deeper(within, path.clone(), named.clone()), Some(*inner), &field.node, false)).collect(),
            Shape::Union(members) => members.iter().flat_map(|member| marks(scope, deeper(within, path.clone(), named.clone()), None, member, true)).collect(),
            Shape::Named { name, required: _ }
                if !named.contains(name)
                    && let Some(target) = scope.shapes.get(name) =>
                marks(scope, deeper(*name, path, iter::chain(named.iter().copied(), [*name]).collect()), None, target, false),
            Shape::List { item, non_empty: _ } => marks(scope, deeper(within, None, named.clone()), None, item, false),
            Shape::Map(item) => marks(scope, deeper(within, path.map(|path| iter::chain(path, [None]).collect()), named.clone()), None, item, false),
            Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
        };
        iter::chain(marked, inner).collect()
    }

    fn serve<'shape, 'description>(
        record: &'shape Fields<'description>,
        mark: &Mark<'shape, 'description>,
    ) -> Option<(Served<'shape, 'description>, &'description str, Vec<Option<&'description str>>)> {
        fn values<'shape, 'description>(record: &'shape Fields<'description>, by: &str) -> Option<&'shape Node<'description>> {
            record.get(by).and_then(|field| match &field.node.shape {
                Shape::Map(item) => Some(&**item),
                Shape::Null
                | Shape::String
                | Shape::Integer
                | Shape::Boolean
                | Shape::Word(_)
                | Shape::List { item: _, non_empty: _ }
                | Shape::Record(_)
                | Shape::Union(_)
                | Shape::Named { name: _, required: _ } => None,
            })
        }

        let Some(Role::Key(by)) = mark.node.role else { return None };
        let open = !mark.crossed.iter().any(|other| values(other, by).is_some());
        let (above, steps) = mark.path.as_deref().filter(|_| open)?.split_first()?;
        let values = values(record, by)?;
        Some((Served { field: mark.field, place: mark.place, by, values }, (*above)?, steps.to_vec()))
    }

    fn attach<'description>(
        scope: Scope<'_, 'description>,
        builder: &str,
        record: &Fields<'description>,
        made: &Made<'description>,
        identity: Option<&'description str>,
        mark: &Mark<'_, 'description>,
    ) -> Option<Result<Attach<'description>, CodegenError>> {
        fn attachment<'description>(
            scope: Scope<'_, 'description>,
            made: &Made<'description>,
            identity: Option<&'description str>,
            attached: &'description str,
            map: &Node<'description>,
            reference: &'description str,
        ) -> Option<Attach<'description>> {
            let Made::Record { tag: None, fields: _ } = made else { return None };
            let Shape::Map(Node { doc: _, role: _, shape: Shape::Named { name: row, required: _ } }) = &map.shape else { return None };
            let Some(Node { doc: _, role: _, shape: Shape::Record(held) }) = scope.shapes.get(reference) else { return None };
            let owning = |entry: &Field<'_>| matches!(&entry.node.shape, Shape::Named { name: kind, required: _ } if Some(*kind) == identity);
            let own = held.iter().find_map(|(key, field)| owning(field).then_some(*key))?;
            let named = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::String if *key != own).then_some(*key))?;
            (held.len() == 2).then_some(Attach { field: attached, shape: reference, row, identity: own, name: named })
        }

        let (Some(Role::Attach(reference)), true) = (&mark.node.role, mark.crossed.is_empty()) else { return None };
        let kept = record.get(mark.field).is_some_and(|held| held.required || spoken(mark.field));
        let alone = mark.path.as_deref() == Some(&[Some(mark.field)]) && kept;
        let attach = alone.then(|| attachment(scope, made, identity, mark.field, mark.node, reference)).flatten();
        let unattached = || CodegenError::Field { builder: builder.to_owned(), field: mark.field.to_owned(), fault: FieldFault::Unattached };
        Some(attach.ok_or_else(unattached))
    }

    let &Candidate { module: _, shape, node, union, name, positional, root } = candidate;
    let module = &candidate.module;
    let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
    let unbuilt = |fault| CodegenError::Builder { builder: name.to_owned(), fault };
    let builder = |owner, made, form, keyed, attached| Builder { name, doc: node.doc, shape, owner, root, form, made, keyed, attached };
    if !strict(name) {
        return Err(unbuilt(BuilderFault::Unspelled).into());
    }
    if let Shape::Word(word) = node.shape {
        return match positional {
            [] => {
                let builder = builder(None, Made::Word(word), None, Vec::new(), Vec::new());
                Ok(Built { module: module.clone(), builder, served: Vec::new(), near: Vec::new() })
            }
            [first, ..] => Err(refused(first, FieldFault::Absent).into()),
        };
    }
    let variant = !union.is_empty();
    let (tag, owner, record) = placed(scope, node, variant).ok_or_else(|| unbuilt(BuilderFault::Shape))?;
    let tag = tag.map(|key| Tag { key, word: union.iter().find(|member| matches!(member.shape, Shape::Word(word) if word == key)).cloned() });
    let arguments = positional.iter().enumerate().map(|(index, wanted)| match record.get_key_value(wanted) {
        Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, FieldFault::Duplicate)),
        Some(entry) => Ok((true, entry)),
        None => Err(refused(wanted, FieldFault::Absent)),
    });
    let options = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry)));
    let placing = |(argument, (field, placed)): (bool, (&&'description str, &Field<'description>))| {
        place(scope, name, argument, field, placed).map(|kind| RecordField { key: field, field: placed.clone(), kind })
    };
    let fields = iter::chain(arguments, options).map(|entry| entry.and_then(placing)).collect::<Validated<Vec<_>, _>>().ok()?;
    let unworded = match &tag {
        Some(Tag { key: _, word: Some(_) }) => (!worded(scope, &fields)).then(|| unbuilt(BuilderFault::Word)),
        Some(Tag { key: _, word: None }) | None => None,
    };
    let unordered = unordered(&fields).map(|field| refused(field, FieldFault::Order));
    let made = Made::Record { tag, fields };
    let identity = naming(&made).and_then(|naming| {
        let Shape::Named { name: identity, required: _ } = &naming.entry.field.node.shape else { return None };
        Some(*identity)
    });
    let walk = || Walk { within: owner.unwrap_or(shape), path: Some(Vec::new()), crossed: Vec::new(), named: iter::chain([shape], owner).collect() };
    let marked = record.iter().flat_map(|(key, field)| marks(scope, walk(), Some(*key), &field.node, false)).collect::<Vec<_>>();
    let attaching = marked.iter().filter_map(|mark| attach(scope, name, record, &made, identity, mark));
    let keyed = marked.iter().filter_map(|mark| serve(record, mark)).collect::<Vec<_>>();
    let near = marked.iter().filter(|mark| matches!(mark.node.role, Some(Role::Key(_))) && mark.crossed.is_empty());
    let near = near.map(|mark| (mark.field, mark.place)).collect();
    let served = keyed.iter().map(|(entry, _, _)| *entry).collect();
    let runs = grouped::<_, _, Vec<_>>(keyed.into_iter().map(|(entry, above, steps)| ((above, entry.by), [steps])));
    let runs = runs.into_iter().map(|((field, by), paths)| Keyed { field, by, paths }).collect();
    let checked = iter::chain(unworded, unordered).map(Err).collect::<Validated<Vec<()>, _>>();
    let checked = checked.map2(attaching.collect(), |_, attached: Vec<_>| attached);
    let attached = checked.ok()?;
    let form = variant.then(|| node.clone());
    let record_owner = owner.or_else(|| (!variant).then_some(shape));
    Ok(Built { module: module.clone(), builder: builder(record_owner, made, form, runs, attached), served, near })
}

fn identify<'description>(
    kinds: &BTreeMap<&'description str, (&'description str, &'description str)>,
    builders: &[(Module<'description>, Builder<'description>)],
    referred: &BTreeSet<&'description str>,
) -> Validated<BTreeMap<&'description str, Kind<'description>>, CodegenError> {
    const IDENTITY: &str = "id";
    let makers = builders.iter().filter_map(|(_, builder)| {
        let Naming { entry, word, part: _ } = naming(&builder.made)?;
        let read = match &builder.made {
            Made::Record { tag: None, fields: _ } => entry.key == IDENTITY,
            Made::Word(_) | Made::Record { tag: Some(_), fields: _ } => false,
        };
        Some((word, (builder.shape, read)))
    });
    let makers = grouped::<_, _, Vec<_>>(makers.map(|(word, maker)| (word, [maker])));
    let identified = |(name, &(word, _)): (&&'description str, &(&'description str, &'description str))| {
        let refused = |fault| CodegenError::Kind { kind: word.to_owned(), fault };
        let Some(held @ [(shape, _), rest @ ..]) = makers.get(word).map(Vec::as_slice) else { return Err(refused(KindFault::Absent)) };
        let read = !referred.contains(*name) || held.iter().all(|(_, read)| *read);
        match (read, rest.iter().all(|(other, _)| other == shape)) {
            (false, _) => Err(refused(KindFault::Misplaced)),
            (true, false) => Err(refused(KindFault::Split)),
            (true, true) => Ok((*name, Kind { word, shape })),
        }
    };
    kinds.iter().map(identified).collect()
}

#[expect(clippy::type_complexity, reason = "Each module's builders beside each maker's place, the two results of one join")]
fn group<'description>(
    scope: Scope<'_, 'description>,
    builders: Vec<(Module<'description>, Builder<'description>)>,
) -> Validated<(BTreeMap<Module<'description>, Vec<Builder<'description>>>, BTreeMap<(&'description str, &'description str), (Module<'description>, usize)>), CodegenError> {
    fn join<'description>(scope: Scope<'_, 'description>, name: &'description str, group: Vec<Builder<'description>>) -> Result<(Builder<'description>, Option<&'description str>), CodegenError> {
        fn joined<'description>(scope: Scope<'_, 'description>, said: &Builder<'description>, record: &mut Builder<'description>) -> Result<bool, CodegenError> {
            let builder = record.name;
            let Made::Word(word) = &said.made else { return Ok(false) };
            let Made::Record { tag: Some(Tag { key, word: held @ None }), fields } = &mut record.made else { return Ok(false) };
            if key != word {
                return Ok(false);
            }
            if !worded(scope, fields) {
                return Err(CodegenError::Builder { builder: builder.to_owned(), fault: BuilderFault::Word });
            }
            *held = Some(Node { doc: said.doc, role: None, shape: Shape::Word(word) });
            Ok(true)
        }

        let twice = || CodegenError::Name { name: name.to_owned(), fault: NameFault::Twice };
        let mut group = group.into_iter();
        let (mut first, mut second) = match (group.next(), group.next(), group.next()) {
            (Some(alone), None, _) => return Ok((alone, None)),
            (Some(first), Some(second), None) => (first, second),
            (None, _, _) | (Some(_), Some(_), Some(_)) => return Err(twice()),
        };
        if joined(scope, &first, &mut second)? {
            return Ok((second, Some(first.shape)));
        }
        if joined(scope, &second, &mut first)? {
            return Ok((first, Some(second.shape)));
        }
        Err(twice())
    }

    fn makes<'held, 'description>(
        module: &'held Module<'description>,
        index: usize,
        builder: &'held Builder<'description>,
        absorbed: Option<&'description str>,
    ) -> impl Iterator<Item = ((&'description str, &'description str), (Module<'description>, usize))> {
        let maker = match &builder.made {
            Made::Word(word) | Made::Record { tag: Some(Tag { key: word, word: _ }), fields: _ } => Some(*word),
            Made::Record { tag: None, fields: _ } => None,
        };
        maker.into_iter().flat_map(move |word| iter::chain([builder.shape], absorbed).map(move |shape| ((shape, word), (module.clone(), index))))
    }

    let named = grouped::<_, _, Vec<_>>(builders.into_iter().enumerate().map(|(index, (module, builder))| ((module, builder.name), [(index, builder)])));
    let joined = named.into_iter().map(|((module, name), group)| {
        let first = group.first().map(|(index, _)| *index);
        (module, first, join(scope, name, group.into_iter().map(|(_, builder)| builder).collect()))
    });
    let joined = joined.map(|(module, first, held)| held.map(|(builder, absorbed)| (module, first, builder, absorbed)));
    joined.collect::<Validated<Vec<_>, _>>().map(|mut joined| {
        joined.sort_by(|(module, first, _, _), (other, second, _, _)| (module, first).cmp(&(other, second)));
        let modules = grouped::<_, _, Vec<_>>(joined.into_iter().map(|(module, _, builder, absorbed)| (module, [(builder, absorbed)])));
        let placed = modules.iter().flat_map(|(module, held)| iter::repeat(module).zip(held.iter().enumerate()));
        let placed = placed.map(|(module, (index, (builder, absorbed)))| (module, index, builder, *absorbed));
        let made = placed.flat_map(|(module, index, builder, absorbed)| makes(module, index, builder, absorbed));
        let makers = made.collect::<BTreeMap<_, _>>();
        (modules.into_iter().map(|(module, held)| (module, held.into_iter().map(|(builder, _)| builder).collect())).collect(), makers)
    })
}

fn unspoken<'read, 'description>(
    modules: &'read BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    narrowed: &'read BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
) -> impl Iterator<Item = CodegenError> {
    let unspoken = modules.values().flatten().filter_map(|builder| {
        let (key, _) = said(&builder.made)?;
        let Some(Node { doc: _, role: _, shape: Shape::Record(fields) }) = &builder.form else { return None };
        let Shape::Named { name, required: _ } = &fields.get(key)?.node.shape else { return None };
        (narrowed.contains_key(name) && !spoken(key)).then_some(*name)
    });
    unspoken.map(|name| CodegenError::Name { name: name.to_owned(), fault: NameFault::Narrowed })
}

fn strict(word: &str) -> bool {
    identifier(word)
        && !matches!(
            word,
            "arguments"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "eval"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        )
}

fn worded(scope: Scope<'_, '_>, fields: &[RecordField<'_>]) -> bool {
    fn plain(scope: Scope<'_, '_>, node: &Node<'_>) -> bool {
        match &node.shape {
            Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) => true,
            Shape::Union(members) => members.iter().all(|member| plain(scope, member)),
            Shape::Named { name, required: _ } => !scope.kinds.contains_key(name) && scope.shapes.get(name).is_some_and(|named| plain(scope, named)),
            Shape::Null | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => false,
        }
    }
    match fields {
        [RecordField { key: _, field: argument, kind: ParameterKind::Argument }, options @ ..] => {
            let optional = options.iter().all(|option| matches!(option.kind, ParameterKind::Option) && !option.field.required);
            plain(scope, &argument.node) && (options.is_empty() || !argument.required) && optional
        }
        [] | [RecordField { key: _, field: _, kind: ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Kernel(_) }, ..] => false,
    }
}

fn placed<'shape, 'description>(
    scope: Scope<'shape, 'description>,
    node: &'shape Node<'description>,
    variant: bool,
) -> Option<(Option<&'description str>, Option<&'description str>, &'shape Fields<'description>)> {
    let Shape::Record(fields) = &node.shape else { return None };
    Some(match fields.first_key_value() {
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Record(inner) = &field.node.shape =>
            (Some(*tag), None, inner),
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Named { name: target, required: _ } = &field.node.shape
                && let Some(Node { doc: _, role: _, shape: Shape::Record(inner) }) = scope.shapes.get(target) =>
            (Some(*tag), Some(*target), inner),
        Some(_) | None => (None, None, fields),
    })
}
