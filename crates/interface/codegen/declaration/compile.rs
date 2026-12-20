use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use validated::Validated;
use zirbana_document::contract::Role;
use zirbana_document::error::grouped;

use super::{Attach, Bindings, Builder, Keyed, Kind, Made, Module, Naming, ParameterKind, RecordField, Tag, naming, placing, projected_map, step, uncalled, words};
use crate::DeclarationError;
use crate::declaration::schema::{Field, Node, Root, Shape};
use crate::error::{BuilderFault, FieldFault, KindFault, NameFault};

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
    identity: bool,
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
    near: Vec<(&'description str, usize)>,
}

#[derive(Clone, Copy)]
struct Served<'shape, 'description> {
    field: &'description str,
    key: usize,
    tag: Option<&'description str>,
    by: &'description str,
    values: &'shape Node<'description>,
}

struct Walk<'shape, 'description> {
    path: Option<Vec<Option<&'description str>>>,
    crossed: Vec<&'shape BTreeMap<&'description str, Field<'description>>>,
    named: Vec<&'description str>,
}

struct Mark<'shape, 'description> {
    field: &'description str,
    path: Option<Vec<Option<&'description str>>>,
    node: &'shape Node<'description>,
    crossed: Vec<&'shape BTreeMap<&'description str, Field<'description>>>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        fn unknown<'description>(scope: Scope<'_, 'description>, references: &[Reference<'_, 'description>]) -> impl Iterator<Item = DeclarationError> {
            let absent = references.iter().map(|reference| reference.target).filter(|target| !scope.shapes.contains_key(target));
            let absent = absent.collect::<BTreeSet<_>>();
            absent.into_iter().map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Unknown })
        }

        fn cycles(references: &[Reference<'_, '_>]) -> impl Iterator<Item = DeclarationError> {
            let edges = references.iter().filter(|reference| reference.bare).map(|reference| (reference.from, reference.target));
            looped(edges).into_iter().map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Cycle })
        }

        fn unnarrowed<'description>(scope: Scope<'_, 'description>, narrowed: &BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>) -> impl Iterator<Item = DeclarationError> {
            let held = |name: &str, sets: &BTreeSet<BTreeSet<&str>>| {
                scope.shapes.get(name).is_none_or(|node| {
                    node.shape.record().is_some_and(|fields| sets.iter().flatten().all(|field| matches!(fields.get(field), Some(Field { required: false, .. }))))
                })
            };
            let unheld = narrowed.iter().filter(|(name, sets)| !held(name, sets));
            let refused = unheld.map(|(&name, _)| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Narrowed });
            refused.collect::<Vec<_>>().into_iter()
        }

        fn segments(candidates: &[Candidate<'_, '_>]) -> impl Iterator<Item = DeclarationError> {
            let modules = candidates.iter().map(|candidate| &candidate.module).collect::<BTreeSet<_>>();
            let counted = grouped::<_, _, BTreeSet<_>>(modules.into_iter().map(|module| (module.last(), [module])));
            let shared = counted.iter().filter(|(_, matches)| matches.len() > 1);
            let shared = shared.map(|(&last, _)| DeclarationError::Name { name: last.to_owned(), fault: NameFault::Shared });
            shared.collect::<Vec<_>>().into_iter()
        }

        fn unkeyed<'description>(built: &[Built<'_, 'description>], served: &[(&'description str, &Served<'_, 'description>)]) -> impl Iterator<Item = DeclarationError> {
            let places = served.iter().map(|(_, served)| served.key).collect::<BTreeSet<_>>();
            let near = built.iter().flat_map(|built| built.near.iter().map(move |&(field, place)| (built.builder.name, field, place)));
            let unserved = near.filter(move |(_, _, place)| !places.contains(place));
            unserved.map(|(builder, field, _)| DeclarationError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: FieldFault::Unkeyed })
        }

        fn rekeyed<'description>(
            keys: &BTreeMap<usize, (&'description str, &Served<'_, 'description>)>,
            served: &[(&'description str, &Served<'_, 'description>)],
        ) -> impl Iterator<Item = DeclarationError> {
            let refused = served.iter().filter(|(_, entry)| keys.get(&entry.key).is_some_and(|(_, canonical)| canonical.values != entry.values));
            let refused = refused.map(|&(builder, entry)| DeclarationError::Field { builder: builder.to_owned(), field: entry.field.to_owned(), fault: FieldFault::Rekeyed });
            refused.collect::<Vec<_>>().into_iter()
        }

        fn recursive<'description>(keys: &BTreeMap<usize, (&'description str, &Served<'_, 'description>)>) -> impl Iterator<Item = DeclarationError> {
            let edges = keys.iter().flat_map(|(&site, (_, served))| inline(served.values, true).filter_map(|(node, _)| node.key).map(move |target| (site, target)));
            looped(edges)
                .into_iter()
                .filter_map(|key| keys.get(&key))
                .map(|&(builder, served)| DeclarationError::Field { builder: builder.to_owned(), field: served.field.to_owned(), fault: FieldFault::Recursive })
                .collect::<Vec<_>>()
                .into_iter()
        }

        fn home<'description>(built: &[Built<'_, 'description>], scope: Scope<'_, 'description>) -> BTreeMap<&'description str, Module<'description>> {
            let first = built.iter().map(|built| &built.module).find(|module| module.segments.is_empty()).or_else(|| built.iter().map(|built| &built.module).next());
            let held = grouped::<_, _, BTreeSet<_>>(built.iter().map(|built| (built.builder.shape, [&built.module])));
            let homed = |name: &'description str| match held.get(name).map(|homes| homes.iter().copied().collect::<Vec<_>>()) {
                Some([home]) => Some(home),
                Some(_) | None => first,
            };
            let named = scope.shapes.keys().copied().filter(|name| !scope.kinds.contains_key(name));
            named.filter_map(|name| homed(name).map(|module| (name, module.clone()))).collect()
        }

        fn rows<'description>(builders: &[(Module<'description>, Builder<'description>)]) -> Validated<BTreeMap<&'description str, &'description str>, DeclarationError> {
            let rows = builders.iter().flat_map(|(_, builder)| builder.attached.iter().map(move |attach| (builder.name, attach)));
            let rows = rows.collect::<Vec<_>>();
            let first = rows.iter().rev().map(|(_, attach)| (attach.shape, attach.row)).collect::<BTreeMap<_, _>>();
            let refused = rows.iter().filter(|(_, attach)| first.get(attach.shape).is_some_and(|&row| row != attach.row));
            let refused = refused.map(|&(builder, attach)| DeclarationError::Field { builder: builder.to_owned(), field: attach.field.to_owned(), fault: FieldFault::Unattached });
            refused.map(Err).collect::<Validated<Vec<()>, _>>().map(|_| first)
        }

        fn unreached(read: &Bindings<'_>) -> impl Iterator<Item = DeclarationError> {
            let builders = read.modules.values().flatten();
            let fields = builders.flat_map(|builder| iter::repeat(builder.name).zip(placing(&builder.made)));
            let unmade = |node: &Node<'_>| uncalled(read, node).is_some_and(|found| found.is_empty() || found.len() != words(read, node).len());
            let refused = fields
                .filter(|(_, entry)| {
                    let node = &entry.field.node;
                    let item = node.shape.item();
                    let reachable = iter::chain([node], node.members()).chain(item.into_iter().flat_map(Node::members)).collect::<Vec<_>>();
                    reachable.iter().any(|&held| unmade(held))
                        || inline(node, true).any(|(held, _)| matches!(held.role, Some(Role::Uncalled(_))) && !reachable.iter().any(|&seen| core::ptr::eq(seen, held)))
                })
                .map(|(builder, entry)| (builder, entry.key))
                .collect::<BTreeSet<_>>();
            refused.into_iter().map(|(builder, field)| DeclarationError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: FieldFault::Uncalled })
        }

        fn join<'description>(
            scope: Scope<'_, 'description>,
            name: &'description str,
            group: Vec<Builder<'description>>,
        ) -> Result<(Builder<'description>, Option<&'description str>), DeclarationError> {
            let invalid = || DeclarationError::Builder { builder: name.to_owned(), fault: BuilderFault::Word };
            let twice = || DeclarationError::Name { name: name.to_owned(), fault: NameFault::Twice };
            let mut group = group.into_iter();
            match (group.next(), group.next(), group.next()) {
                (Some(alone), None, _) => Ok((alone, None)),
                (Some(first), Some(second), None) => {
                    let (said, mut record) = match first.made {
                        Made::Word(_) => (first, second),
                        Made::Record { tag: _, fields: _ } => (second, first),
                    };
                    let word = match said.made {
                        Made::Word(word) => Some(word),
                        Made::Record { tag: _, fields: _ } => None,
                    }
                    .ok_or_else(twice)?;
                    match &mut record.made {
                        Made::Record { tag: Some(Tag { key, word: held @ None }), fields } if *key == word => {
                            worded(scope, fields).ok_or_else(invalid)?;
                            *held = Some(Box::new(Node { doc: said.doc, role: None, shape: Shape::Word(word), exclusive: Vec::new(), dependencies: BTreeMap::new(), key: None }));
                            Ok((record, Some(said.shape)))
                        }
                        Made::Record { tag: _, fields: _ } | Made::Word(_) => Err(twice()),
                    }
                }
                (None, _, _) | (Some(_), Some(_), Some(_)) => Err(twice()),
            }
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

        let Root { title, mut shapes, node: root } = Root::read(schema)?;
        shapes.insert(title, root).is_none().ok_or_else(|| DeclarationError::Name { name: title.to_owned(), fault: NameFault::Twice })?;
        let mut next_key = 0;
        shapes.values_mut().for_each(|node| node.number_keys(&mut next_key));
        let nodes = shapes.iter().flat_map(|(&from, node)| iter::repeat(from).zip(inline(node, true)));
        let references = nodes
            .filter_map(|(from, (held, bare))| {
                let (target, required) = held.shape.named()?;
                Some(Reference { from, target, bare, required, identity: matches!(held.role, Some(Role::Identity)) })
            })
            .collect::<Vec<_>>();
        let narrowing = references.iter().filter(|reference| !reference.required.is_empty());
        let narrowed = grouped::<_, _, BTreeSet<_>>(narrowing.map(|reference| (reference.target, [reference.required.clone()])));
        let kinds = shapes
            .iter()
            .filter_map(|(&name, node)| match node.role.as_ref()? {
                Role::Kind { word, part } => Some((name, (*word, *part))),
                Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Key { .. } | Role::Attach(_) | Role::Uncalled(_) => None,
            })
            .collect::<BTreeMap<_, _>>();
        let scope = Scope { shapes: &shapes, kinds: &kinds };
        let variants = shapes.iter().flat_map(|(&shape, node)| {
            let union = node.members();
            iter::chain([(shape, node, &[][..])], union.iter().map(move |member| (shape, member, union)))
        });
        let candidates = variants
            .filter_map(|(shape, node, union)| match node.role.as_ref()? {
                Role::Builder { name, module, positional } => Some(Candidate { module: Module::from(*module), shape, node, union, name, positional, root: shape == title }),
                Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Key { .. } | Role::Attach(_) | Role::Uncalled(_) => None,
            })
            .collect::<Vec<_>>();
        let faults = iter::chain(unknown(scope, &references), cycles(&references)).chain(unnarrowed(scope, &narrowed)).chain(segments(&candidates));
        faults.map(Err).collect::<Validated<Vec<()>, _>>().ok()?;
        let built = candidates.iter().map(|candidate| match build(scope, candidate) {
            Ok(built) => Validated::Good(built),
            Err(refusals) => Validated::Fail(refusals),
        });
        let built = built.collect::<Validated<Vec<_>, _>>().ok()?;
        let served = built.iter().flat_map(|built| built.served.iter().map(move |entry| (built.builder.name, entry))).collect::<Vec<_>>();
        let keys = served.iter().rev().map(|&(builder, entry)| (entry.key, (builder, entry))).collect::<BTreeMap<_, _>>();
        let checked = iter::chain(unkeyed(&built, &served), rekeyed(&keys, &served)).chain(recursive(&keys));
        let checked = checked.map(Err).collect::<Validated<Vec<()>, _>>();
        let homes = home(&built, scope);
        let keys = keys.into_iter().map(|(key, (_, entry))| (key, (entry.values.clone(), entry.tag))).collect();
        let builders = built.into_iter().map(|Built { module, builder, served: _, near: _ }| (module, builder)).collect::<Vec<_>>();
        let referred = references.iter().filter(|reference| !reference.identity).map(|reference| reference.target).collect::<BTreeSet<_>>();
        let rowed = rows(&builders);
        let kind_builders = builders.iter().filter_map(|(_, builder)| {
            let Naming { entry, word, part: _ } = naming(&builder.made)?;
            let read = match &builder.made {
                Made::Record { tag: None, fields: _ } => entry.key == "id",
                Made::Word(_) | Made::Record { tag: Some(_), fields: _ } => false,
            };
            Some((word, [(builder.shape, read)]))
        });
        let kind_builders = grouped::<_, _, Vec<_>>(kind_builders);
        let identified = kinds
            .iter()
            .map(|(&name, &(word, _))| {
                let refused = |fault| DeclarationError::Kind { kind: word.to_owned(), fault };
                let held = kind_builders.get(word).map_or_default(Vec::as_slice);
                let (&(shape, _), rest) = held.split_first().ok_or_else(|| refused(KindFault::Absent))?;
                let read = !referred.contains(name) || held.iter().all(|&(_, read)| read);
                match (read, rest.iter().all(|&(other, _)| other == shape)) {
                    (false, _) => Err(refused(KindFault::Misplaced)),
                    (true, false) => Err(refused(KindFault::Split)),
                    (true, true) => Ok((name, Kind { word, shape })),
                }
            })
            .collect::<Validated<BTreeMap<_, _>, _>>();
        let named = grouped::<_, _, Vec<_>>(builders.into_iter().enumerate().map(|(index, (module, builder))| ((module, builder.name), [(index, builder)])));
        let joined = named.into_iter().map(|((module, name), group)| {
            let first = group.first().map(|(index, _)| *index);
            (module, first, join(scope, name, group.into_iter().map(|(_, builder)| builder).collect()))
        });
        let joined = joined.map(|(module, first, held)| held.map(|(builder, absorbed)| (module, first, builder, absorbed)));
        let grouped = joined.collect::<Validated<Vec<_>, _>>().map(|mut joined| {
            joined.sort_by(|(module, first, _, _), (other, second, _, _)| (module, first).cmp(&(other, second)));
            let modules = grouped::<_, _, Vec<_>>(joined.into_iter().map(|(module, _, builder, absorbed)| (module, [(builder, absorbed)])));
            let placed = modules.iter().flat_map(|(module, held)| iter::repeat(module).zip(held.iter().enumerate()));
            let placed = placed.map(|(module, (index, (builder, absorbed)))| (module, index, builder, *absorbed));
            let made = placed.flat_map(|(module, index, builder, absorbed)| makes(module, index, builder, absorbed));
            let makers = grouped::<_, _, BTreeSet<_>>(made.map(|(key, place)| (key, [place])));
            let modules = modules.into_iter().map(|(module, held)| (module, held.into_iter().map(|(builder, _)| builder).collect::<Vec<_>>())).collect::<BTreeMap<_, _>>();
            (modules, makers)
        });
        let grouped = match grouped {
            Validated::Good((modules, makers)) => {
                let ambiguous = makers
                    .iter()
                    .filter(|(_, places)| places.len() > 1)
                    .map(|(&(_, word), _)| word)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|word| DeclarationError::Name { name: word.to_owned(), fault: NameFault::Twice })
                    .collect::<Vec<_>>();
                match NEVec::try_from_vec(ambiguous) {
                    Some(refused) => Validated::Fail(refused),
                    None => Validated::Good((modules, makers.into_iter().filter_map(|(key, places)| places.into_iter().next().map(|place| (key, place))).collect())),
                }
            }
            Validated::Fail(refused) => Validated::Fail(refused),
        };
        let (attached, identities, (modules, makers)) = checked.map4(rowed, identified, grouped, |_, rowed, identified, grouped| (rowed, identified, grouped)).ok()?;
        let shapes = shapes.into_iter().filter_map(|(name, node)| homes.get(name).map(|module| (name, (module.clone(), node)))).collect();
        let mut read = Self { title, shapes, modules, identities, attached, narrowed, keys, makers };
        let refusals = unreached(&read).collect::<Vec<_>>();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)?;
        let projections = read
            .modules
            .values()
            .flatten()
            .flat_map(|builder| placing(&builder.made))
            .map(|entry| (step(&read, &entry.field.node), !projected_map(&read, &entry.field.node).is_empty()))
            .collect::<Vec<_>>();
        let fields = read.modules.values_mut().flatten().flat_map(|builder| match &mut builder.made {
            Made::Word(_) => [].iter_mut(),
            Made::Record { fields, .. } => fields.iter_mut(),
        });
        fields.zip(projections).for_each(|(entry, (step, project))| {
            entry.step = step;
            entry.project = project;
        });
        Ok(read)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn inline<'node, 'description>(node: &'node Node<'description>, bare: bool) -> impl Iterator<Item = (&'node Node<'description>, bool)> {
    let mut pending = vec![(node, bare)];
    iter::from_fn(move || {
        let (entry, unwrapped) = pending.pop()?;
        match &entry.shape {
            Shape::Union(members) => pending.extend(members.iter().rev().map(|member| (member, unwrapped))),
            Shape::Record(fields) => pending.extend(fields.values().rev().map(|field| (&field.node, false))),
            Shape::List { item, non_empty: _ } | Shape::Map(item) => pending.push((item, false)),
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => {}
        }
        Some((entry, unwrapped))
    })
}

fn looped<N: NodeTrait>(edges: impl IntoIterator<Item = (N, N)>) -> BTreeSet<N> {
    let graph = DiGraphMap::<N, ()>::from_edges(edges);
    tarjan_scc(&graph).into_iter().filter(|part| part.len() > 1 || part.iter().any(|&node| graph.contains_edge(node, node))).flatten().collect()
}

fn build<'shape, 'description>(scope: Scope<'shape, 'description>, candidate: &Candidate<'shape, 'description>) -> Result<Built<'shape, 'description>, NEVec<DeclarationError>> {
    fn place<'description>(scope: Scope<'_, 'description>, builder: &str, argument: bool, field: &str, placed: &Field<'description>) -> Result<ParameterKind<'description>, DeclarationError> {
        let refused = |fault| Err(DeclarationError::Field { builder: builder.to_owned(), field: field.to_owned(), fault });
        match (argument, &placed.node.role) {
            (true, Some(Role::Identity))
                if let Shape::Named { name: identity, required: _ } = &placed.node.shape
                    && let Some(&(word, part)) = scope.kinds.get(identity) =>
                Ok(ParameterKind::Name { word, part }),
            (true, Some(Role::Identity)) => refused(FieldFault::Kindless),
            (false, Some(Role::Identity)) => refused(FieldFault::Unnamed),
            (true, Some(Role::Fill(_))) => refused(FieldFault::Filled),
            (false, Some(Role::Fill(fill))) => Ok(ParameterKind::Kernel(*fill)),
            (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key { .. } | Role::Attach(_) | Role::Uncalled(_)) | None) =>
                Ok(ParameterKind::Argument),
            (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key { .. } | Role::Attach(_) | Role::Uncalled(_)) | None) =>
                Ok(ParameterKind::Option),
        }
    }

    fn unordered<'description>(fields: &[RecordField<'description>]) -> Option<&'description str> {
        let mut later = fields.iter().skip_while(|entry| !matches!(entry.kind, ParameterKind::Argument) || entry.field.required).skip(1);
        let found = later.find(|entry| match entry.kind {
            ParameterKind::Name { word: _, part: _ } => true,
            ParameterKind::Argument => entry.field.required,
            ParameterKind::Option | ParameterKind::Kernel(_) => false,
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
        let Walk { mut path, mut crossed, mut named } = walk;
        path.iter_mut().for_each(|steps| steps.extend(key.map(Some)));
        let (marked, builder) = match (key, &node.role) {
            (Some(field), Some(Role::Key { .. } | Role::Attach(_))) => {
                let each = matches!((&node.role, &node.shape), (Some(Role::Key { .. }), Shape::Map(_))).then_some(None);
                let path = path.as_ref().map(|path| iter::chain(path.iter().copied(), each).collect());
                (Some(Mark { field, path, node, crossed: crossed.clone() }), None)
            }
            (_, Some(Role::Builder { name: _, module: _, positional: _ })) => (None, placed(scope, node, variant).map(|(_, _, record)| record)),
            (None, Some(Role::Key { .. } | Role::Attach(_))) | (_, Some(Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Uncalled(_)) | None) => (None, None),
        };
        crossed.extend(builder);
        let deeper = |trail, seen| Walk { path: trail, crossed: crossed.clone(), named: seen };
        let inner = match &node.shape {
            Shape::Record(fields) => fields.iter().flat_map(|(&inner, field)| marks(scope, deeper(path.clone(), named.clone()), Some(inner), &field.node, false)).collect(),
            Shape::Union(members) => members.iter().flat_map(|member| marks(scope, deeper(path.clone(), named.clone()), None, member, true)).collect(),
            Shape::Named { name, required: _ }
                if !named.contains(name)
                    && let Some(target) = scope.shapes.get(name) =>
            {
                named.push(*name);
                marks(scope, deeper(path, named), None, target, false)
            }
            Shape::List { item, non_empty: _ } => marks(scope, deeper(None, named), None, item, false),
            Shape::Map(item) => {
                path.iter_mut().for_each(|steps| steps.push(None));
                marks(scope, deeper(path, named), None, item, false)
            }
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
        };
        iter::chain(marked, inner).collect()
    }

    fn serve<'shape, 'description>(
        record: &'shape BTreeMap<&'description str, Field<'description>>,
        mark: &Mark<'shape, 'description>,
    ) -> Option<(Served<'shape, 'description>, &'description str, Vec<Option<&'description str>>)> {
        fn values<'shape, 'description>(record: &'shape BTreeMap<&'description str, Field<'description>>, by: &str) -> Option<&'shape Node<'description>> { record.get(by)?.node.shape.map_value() }

        let (by, tag) = match mark.node.role.as_ref()? {
            Role::Key { field, tag } => Some((*field, *tag)),
            Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_) => None,
        }?;
        let open = !mark.crossed.iter().any(|other| values(other, by).is_some());
        let (above, steps) = mark.path.as_deref().filter(|_| open)?.split_first()?;
        let values = values(record, by)?;
        Some((Served { field: mark.field, key: mark.node.key?, tag, by, values }, (*above)?, steps.to_vec()))
    }

    fn attach<'description>(
        scope: Scope<'_, 'description>,
        builder: &str,
        made: &Made<'description>,
        identity: Option<&'description str>,
        mark: &Mark<'_, 'description>,
    ) -> Option<Result<Attach<'description>, DeclarationError>> {
        fn attachment<'description>(
            scope: Scope<'_, 'description>,
            made: &Made<'description>,
            identity: Option<&'description str>,
            attached: &'description str,
            map: &Node<'description>,
            reference: &'description str,
        ) -> Option<Attach<'description>> {
            matches!(made, Made::Record { tag: None, fields: _ }).then_some(())?;
            let (row, _) = match &map.shape {
                Shape::Map(inner) => inner.shape.named(),
                Shape::Null
                | Shape::String
                | Shape::Integer
                | Shape::Number
                | Shape::Boolean
                | Shape::Word(_)
                | Shape::List { item: _, non_empty: _ }
                | Shape::Record(_)
                | Shape::Union(_)
                | Shape::Named { name: _, required: _ } => None,
            }?;
            let held = scope.shapes.get(reference)?.shape.record()?;
            let owning = |entry: &Field<'_>| matches!(&entry.node.shape, Shape::Named { name: kind, required: _ } if Some(*kind) == identity);
            let own = held.iter().find_map(|(&key, field)| owning(field).then_some(key))?;
            let named = held.iter().find_map(|(&key, field)| matches!(&field.node.shape, Shape::String if key != own).then_some(key))?;
            (held.len() == 2).then_some(Attach { field: attached, shape: reference, row, identity: own, name: named })
        }

        let reference = match mark.node.role.as_ref()? {
            Role::Attach(reference) => mark.crossed.is_empty().then_some(*reference),
            Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Key { .. } | Role::Uncalled(_) => None,
        }?;
        let alone = mark.path.as_deref() == Some(&[Some(mark.field)]);
        let attach = alone.then(|| attachment(scope, made, identity, mark.field, mark.node, reference)).flatten();
        let unattached = || DeclarationError::Field { builder: builder.to_owned(), field: mark.field.to_owned(), fault: FieldFault::Unattached };
        Some(attach.ok_or_else(unattached))
    }

    let &Candidate { module: _, shape, node, union, name, positional, root } = candidate;
    let module = &candidate.module;
    let refused = |field: &str, fault| DeclarationError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
    let unbuilt = |fault| DeclarationError::Builder { builder: name.to_owned(), fault };
    let builder = |owner, made, form, keyed, attached| Builder { name, doc: node.doc, shape, owner, root, form, made, keyed, attached };
    match node.shape {
        Shape::Word(word) => match positional {
            [] => {
                let builder = builder(None, Made::Word(word), None, Vec::new(), Vec::new());
                Ok(Built { module: module.clone(), builder, served: Vec::new(), near: Vec::new() })
            }
            [first, ..] => Err(refused(first, FieldFault::Absent).into()),
        },
        Shape::Null
        | Shape::String
        | Shape::Integer
        | Shape::Number
        | Shape::Boolean
        | Shape::List { item: _, non_empty: _ }
        | Shape::Map(_)
        | Shape::Record(_)
        | Shape::Union(_)
        | Shape::Named { name: _, required: _ } => {
            let variant = !union.is_empty();
            let (tag, owner, record) = placed(scope, node, variant).ok_or_else(|| unbuilt(BuilderFault::Shape))?;
            let tag = tag.map(|key| Tag { key, word: union.iter().find(|member| matches!(member.shape, Shape::Word(word) if word == key)).cloned().map(Box::new) });
            let arguments = positional.iter().enumerate().map(|(index, wanted)| match record.get_key_value(wanted) {
                Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, FieldFault::Duplicate)),
                Some(entry) => Ok((true, entry)),
                None => Err(refused(wanted, FieldFault::Absent)),
            });
            let options = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry)));
            let placing = |(argument, (field, placed)): (bool, (&&'description str, &Field<'description>))| {
                place(scope, name, argument, field, placed).map(|kind| RecordField { key: field, field: placed.clone(), kind, step: None, project: false })
            };
            let fields = iter::chain(arguments, options).map(|entry| entry.and_then(placing)).collect::<Validated<Vec<_>, _>>().ok()?;
            let unworded = match &tag {
                Some(Tag { key: _, word: Some(_) }) => (!worded(scope, &fields)).then(|| unbuilt(BuilderFault::Word)),
                Some(Tag { key: _, word: None }) | None => None,
            };
            let unordered = unordered(&fields).map(|field| refused(field, FieldFault::Order));
            let made = Made::Record { tag, fields };
            let identity = naming(&made).and_then(|naming| naming.entry.field.node.shape.named()).map(|(identity_shape, _)| identity_shape);
            let walk = || Walk { path: Some(Vec::new()), crossed: Vec::new(), named: vec![owner.unwrap_or(shape)] };
            let marked = record.iter().flat_map(|(&key, field)| marks(scope, walk(), Some(key), &field.node, false)).collect::<Vec<_>>();
            let attaching = marked.iter().filter_map(|mark| attach(scope, name, &made, identity, mark));
            let keyed = marked.iter().filter_map(|mark| serve(record, mark)).collect::<Vec<_>>();
            let near = marked.iter().filter(|mark| mark.crossed.is_empty()).filter_map(|mark| Some((mark.field, mark.node.key?))).collect();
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
    }
}

fn worded(scope: Scope<'_, '_>, fields: &[RecordField<'_>]) -> bool {
    fn plain(scope: Scope<'_, '_>, node: &Node<'_>) -> bool {
        match &node.shape {
            Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) => true,
            Shape::Union(members) => members.iter().all(|member| plain(scope, member)),
            Shape::Named { name, required: _ } => !scope.kinds.contains_key(name) && scope.shapes.get(name).is_some_and(|named| plain(scope, named)),
            Shape::Null | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => false,
        }
    }
    match fields {
        [RecordField { field: argument, kind: ParameterKind::Argument, .. }, options @ ..] => {
            let optional = options.iter().all(|option| matches!(option.kind, ParameterKind::Option) && !option.field.required);
            plain(scope, &argument.node) && optional
        }
        [] | [RecordField { kind: ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Kernel(_), .. }, ..] => false,
    }
}

fn placed<'shape, 'description>(
    scope: Scope<'shape, 'description>,
    node: &'shape Node<'description>,
    variant: bool,
) -> Option<(Option<&'description str>, Option<&'description str>, &'shape BTreeMap<&'description str, Field<'description>>)> {
    let fields = node.shape.record()?;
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
                && let Some(Node { shape: Shape::Record(inner), .. }) = scope.shapes.get(target) =>
            (Some(*tag), Some(*target), inner),
        Some(_) | None => (None, None, fields),
    })
}
