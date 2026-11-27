use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use zirbana_types::Role;

use super::{Attach, Builder, Description, Kind, Made, ParameterKind, Tag, identifier, naming, placing, said, uncalled, words};
use crate::error::{CodegenError, Fault, Named, Unbuilt, Unmade};
use crate::python::types::spoken;
use crate::schema::{Field, Fields, Node, Root, Shape};

// --- [TYPES] ---------------------------------------------------------------------------

type Built<'shape, 'description> = (
    Builder<'description>,
    Vec<(&'description str, (&'description str, &'description str), &'description str, &'shape Node<'description>)>,
    Vec<(&'description str, (&'description str, &'description str))>,
);

// --- [MODELS] --------------------------------------------------------------------------

impl<'description> Builder<'description> {
    fn built<'shape>(
        shapes: &'shape BTreeMap<&'description str, Node<'description>>,
        kinds: &BTreeMap<&'description str, (&'description str, &'description str)>,
        (shape, node, union): (&'description str, &'shape Node<'description>, &[Node<'description>]),
        (name, positional): (&'description str, &[&'description str]),
    ) -> Result<Built<'shape, 'description>, CodegenError> {
        type Mark<'shape, 'description> =
            (&'description str, Option<Vec<Option<&'description str>>>, &'shape Node<'description>, Vec<&'shape Fields<'description>>, (&'description str, &'description str));
        fn marks<'shape, 'description>(
            shapes: &'shape BTreeMap<&'description str, Node<'description>>,
            (key, node, variant, within): (Option<&'description str>, &'shape Node<'description>, bool, &'description str),
            mut path: Option<&mut Vec<Option<&'description str>>>,
            crossed: &mut Vec<&'shape Fields<'description>>,
            named: &mut Vec<&'description str>,
            marked: &mut Vec<Mark<'shape, 'description>>,
        ) {
            path.as_deref_mut().into_iter().for_each(|path| path.extend(key.map(Some)));
            let builder = match (key, &node.role) {
                (Some(key), Some(Role::Key(_) | Role::Attach(_))) => {
                    let each = matches!((&node.role, &node.shape), (Some(Role::Key(_)), Shape::Map(_))).then_some(None);
                    marked.push((key, path.as_deref().map(|path| iter::chain(path.iter().copied(), each).collect()), node, crossed.clone(), (within, key)));
                    None
                }
                (_, Some(Role::Builder { name: _, module: _, positional: _ })) => placed(shapes, node, variant).map(|(_, _, record)| record),
                (None, Some(Role::Key(_) | Role::Attach(_))) | (_, Some(Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Uncalled(_)) | None) => None,
            };
            crossed.extend(builder);
            match &node.shape {
                Shape::Record(fields) => fields.iter().for_each(|(inner, field)| marks(shapes, (Some(inner), &field.node, false, within), path.as_deref_mut(), crossed, named, marked)),
                Shape::Union(members) => members.iter().for_each(|member| marks(shapes, (None, member, true, within), path.as_deref_mut(), crossed, named, marked)),
                Shape::Named { name, required: _ }
                    if !named.contains(name)
                        && let Some(target) = shapes.get(name) =>
                {
                    named.push(*name);
                    marks(shapes, (None, target, false, *name), path.as_deref_mut(), crossed, named, marked);
                    named.pop();
                }
                Shape::List { item, non_empty: _ } => marks(shapes, (None, item, false, within), None, crossed, named, marked),
                Shape::Map(item) => {
                    path.as_deref_mut().into_iter().for_each(|path| path.push(None));
                    marks(shapes, (None, item, false, within), path.as_deref_mut(), crossed, named, marked);
                    path.as_deref_mut().into_iter().for_each(|path| path.truncate(path.len() - 1));
                }
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => (),
            }
            crossed.truncate(crossed.len() - usize::from(builder.is_some()));
            if let Some(path) = path {
                path.truncate(path.len() - usize::from(key.is_some()));
            }
        }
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
        let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
        if !strict(name) {
            return Err(CodegenError::Builder { builder: name.to_owned(), fault: Unbuilt::Unspelled });
        }
        if let Shape::Word(word) = node.shape {
            return match positional {
                [] => Ok((Builder { name, doc: node.doc, shape, form: None, made: Made::Word(word), keyed: vec![], attached: vec![] }, vec![], vec![])),
                [first, ..] => Err(refused(first, Fault::Absent)),
            };
        }
        let form = (!union.is_empty()).then(|| node.clone());
        let (tag, owner, record) = placed(shapes, node, !union.is_empty()).ok_or_else(|| CodegenError::Builder { builder: name.to_owned(), fault: Unbuilt::Shape })?;
        let tag = tag.map(|key| Tag { key, word: union.iter().find(|member| matches!(member.shape, Shape::Word(word) if word == key)).cloned() });
        let arguments = positional.iter().enumerate().map(|(index, wanted)| match record.get_key_value(wanted) {
            Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, Fault::Duplicate)),
            Some(entry) => Ok((true, entry)),
            None => Err(refused(wanted, Fault::Absent)),
        });
        let fields = iter::chain(arguments, record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry))))
            .map(|entry| {
                let (argument, (field, placed)) = entry?;
                let place = match (argument, &placed.node.role) {
                    (true, Some(Role::Identity))
                        if let Shape::Named { name: identity, required: _ } = &placed.node.shape
                            && let Some(&(word, part)) = kinds.get(identity) =>
                        Ok(ParameterKind::Name { word, part }),
                    (true, Some(Role::Identity)) => Err(refused(field, Fault::Kindless)),
                    (false, Some(Role::Identity)) => Err(refused(field, Fault::Unnamed)),
                    (true, Some(Role::Fill(_))) => Err(refused(field, Fault::Filled)),
                    (false, Some(Role::Fill(fill))) => Ok(ParameterKind::Kernel(*fill)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None)
                        if !strict(field) =>
                        Err(refused(field, Fault::Unspelled)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) =>
                        Ok(ParameterKind::Argument),
                    (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) =>
                        Ok(ParameterKind::Option),
                };
                place.map(|place| (*field, placed.clone(), place))
            })
            .try_collect::<Vec<_>>()?;
        if let Some(Tag { key: _, word: Some(_) }) = tag
            && !worded(shapes, kinds, &fields)
        {
            return Err(CodegenError::Builder { builder: name.to_owned(), fault: Unbuilt::Word });
        }
        let mut later = fields.iter().skip_while(|(_, placed, place)| !matches!(place, ParameterKind::Argument) || placed.required).skip(1);
        if let Some((field, _, _)) = later.find(|(_, placed, place)| match place {
            ParameterKind::Name { word: _, part: _ } => true,
            ParameterKind::Argument | ParameterKind::Option => placed.required,
            ParameterKind::Kernel(_) => false,
        }) {
            return Err(refused(field, Fault::Order));
        }
        let made = Made::Record { tag, fields };
        let identity = naming(&made).and_then(|(_, placed, _, _)| {
            let Shape::Named { name: identity, required: _ } = &placed.node.shape else { return None };
            Some(*identity)
        });
        let attachment = |map: &Node<'description>, reference: &'description str| {
            let Made::Record { tag: None, fields: _ } = made else { return None };
            let Shape::Map(Node { doc: _, role: _, shape: Shape::Named { name: row, required: _ } }) = &map.shape else { return None };
            let Some(Node { doc: _, role: _, shape: Shape::Record(held) }) = shapes.get(reference) else { return None };
            let own = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::Named { name: kind, required: _ } if Some(*kind) == identity).then_some(*key))?;
            let named = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::String if *key != own).then_some(*key))?;
            (held.len() == 2).then_some(Attach { shape: reference, row, identity: own, name: named })
        };
        let mut marked = Vec::new();
        for (key, field) in record {
            marks(shapes, (Some(key), &field.node, false, owner.unwrap_or(shape)), Some(&mut Vec::new()), &mut Vec::new(), &mut iter::chain([shape], owner).collect(), &mut marked);
        }
        let (mut keyed, mut attached, mut served, mut near) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (field, path, map, crossed, place) in marked {
            match (&map.role, path) {
                (Some(Role::Key(by)), path) => {
                    near.extend(crossed.is_empty().then_some((field, place)));
                    let open = !crossed.iter().any(|other| values(other, by).is_some());
                    let printed = path.as_deref().filter(|_| open).and_then(<[_]>::split_first).and_then(|(above, steps)| Some((above.as_ref()?, steps))).zip(values(record, by));
                    served.extend(printed.map(|(_, held)| (field, place, *by, held)));
                    keyed.extend(printed.map(|((above, steps), _)| ((*above, *by), steps.to_vec())));
                }
                (Some(Role::Attach(reference)), Some(path))
                    if crossed.is_empty()
                        && path == [Some(field)]
                        && record.get(field).is_some_and(|held| held.required || spoken(field))
                        && let Some(attach) = attachment(map, reference) =>
                    attached.push((field, attach)),
                (Some(Role::Attach(_)), _) if crossed.is_empty() => return Err(refused(field, Fault::Unattached)),
                (Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_)) | None, _) => {}
            }
        }
        let keyed = keyed
            .into_iter()
            .fold(BTreeMap::<_, Vec<_>>::new(), |mut runs, (at, steps)| {
                runs.entry(at).or_default().push(steps);
                runs
            })
            .into_iter()
            .map(|((above, by), paths)| (above, by, paths))
            .collect();
        Ok((Builder { name, doc: node.doc, shape, form, made, keyed, attached }, served, near))
    }
}

impl<'description> Kind<'description> {
    fn identified(kinds: &BTreeMap<&'description str, (&'description str, &'description str)>, builders: &[(&str, Builder<'description>)]) -> Result<BTreeMap<&'description str, Self>, CodegenError> {
        let mut makers = BTreeMap::<_, Vec<_>>::new();
        for (_, Builder { name: _, doc: _, shape, form: _, made, keyed: _, attached: _ }) in builders {
            let Some((field, _, word, _)) = naming(made) else { continue };
            let tag = match made {
                Made::Record { tag: Some(Tag { key, word: _ }), fields: _ } => Some(*key),
                Made::Word(_) | Made::Record { tag: None, fields: _ } => None,
            };
            makers.entry(word).or_default().push((*shape, field, tag));
        }
        kinds
            .iter()
            .map(|(name, &(word, _))| {
                let refused = |fault| CodegenError::Kind { kind: word.to_owned(), fault };
                let made = makers.get(word).ok_or_else(|| refused(Unmade::Absent))?;
                let [(shape, field, tag), rest @ ..] = made else { return Err(refused(Unmade::Absent)) };
                let agreed = rest.iter().all(|(other, held, under)| (other, held, under.is_some()) == (shape, field, tag.is_some()));
                let tags = made.iter().filter_map(|(_, _, under)| *under).collect();
                if agreed { Ok((*name, Kind { word, shape, field, tags })) } else { Err(refused(Unmade::Split)) }
            })
            .try_collect()
    }
}

impl<'description> Description<'description> {
    pub fn read(description: &'description Value) -> Result<Self, CodegenError> {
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
        fn inline<'node, 'description>(node: &'node Node<'description>, bare: bool, found: &mut Vec<(&'node Node<'description>, bool)>) {
            found.push((node, bare));
            match &node.shape {
                Shape::Union(members) => members.iter().for_each(|member| inline(member, bare, found)),
                Shape::Record(fields) => fields.values().for_each(|field| inline(&field.node, false, found)),
                Shape::List { item, non_empty: _ } | Shape::Map(item) => inline(item, false, found),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => (),
            }
        }
        fn cycle<'description>(name: &'description str, graph: &BTreeMap<&'description str, Vec<&'description str>>, finished: &mut BTreeMap<&'description str, bool>) -> Option<&'description str> {
            if let Some(done) = finished.get(name) {
                return (!*done).then_some(name);
            }
            finished.insert(name, false);
            let found = graph.get(name).into_iter().flatten().find_map(|next| cycle(next, graph, finished));
            finished.insert(name, true);
            found
        }
        let Root { title, mut shapes, node: root } = serde_path_to_error::deserialize(description)?;
        if shapes.insert(title, root).is_some() {
            return Err(CodegenError::Name { name: title.to_owned(), fault: Named::Twice });
        }
        let walked = shapes
            .iter()
            .map(|(name, node)| {
                let mut found = Vec::new();
                inline(node, true, &mut found);
                (*name, found)
            })
            .collect::<Vec<_>>();
        let references = walked
            .iter()
            .flat_map(|(name, found)| found.iter().map(move |(held, bare)| (*name, held, *bare)))
            .filter_map(|(name, held, bare)| {
                let Shape::Named { name: target, required } = &held.shape else { return None };
                Some((name, *target, bare, required))
            })
            .collect::<Vec<_>>();
        if let Some((_, target, _, _)) = references.iter().find(|(_, target, _, _)| !shapes.contains_key(target)) {
            return Err(CodegenError::Name { name: (*target).to_owned(), fault: Named::Unknown });
        }
        let unions = references.iter().filter(|(_, _, bare, _)| *bare).fold(BTreeMap::<_, Vec<_>>::new(), |mut unions, (name, target, _, _)| {
            unions.entry(*name).or_default().push(*target);
            unions
        });
        let narrowed = references.iter().filter(|(_, _, _, required)| !required.is_empty()).fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut narrowed, (_, target, _, required)| {
            narrowed.entry(*target).or_default().insert((*required).clone());
            narrowed
        });
        let mut visited = BTreeMap::new();
        if let Some(name) = unions.keys().find_map(|name| cycle(name, &unions, &mut visited)) {
            return Err(CodegenError::Name { name: name.to_owned(), fault: Named::Cycle });
        }
        let unnarrowed = narrowed.iter().find(|(name, sets)| match shapes.get(*name).map(|node| &node.shape) {
            Some(Shape::Record(fields)) => !sets.iter().flatten().all(|field| fields.get(field).is_some_and(|held| !held.required)),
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
            | None => true,
        });
        if let Some((name, _)) = unnarrowed {
            return Err(CodegenError::Name { name: (*name).to_owned(), fault: Named::Narrowed });
        }
        let kinds = shapes
            .iter()
            .filter_map(|(name, node)| {
                let Some(Role::Kind { word, part }) = node.role else { return None };
                Some((*name, (word, part)))
            })
            .collect::<BTreeMap<_, _>>();
        let candidates = shapes
            .iter()
            .flat_map(|(shape, node)| {
                let variants = members(node);
                iter::once((node, &[][..])).chain(variants.iter().map(move |variant| (variant, variants))).filter_map(move |(member, union)| match &member.role {
                    Some(Role::Builder { name, module, positional }) => Some((*module, (*shape, member, union), (*name, positional.as_slice()))),
                    Some(Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
                })
            })
            .collect::<Vec<_>>();
        let declared = candidates.iter().map(|(module, _, _)| *module).collect::<BTreeSet<_>>();
        let segments = declared.into_iter().map(|module| module.rsplit_once('/').map_or(module, |(_, last)| last)).collect::<Vec<_>>();
        if let Some(segment) = segments.iter().find(|segment| !strict(segment)) {
            return Err(CodegenError::Name { name: (*segment).to_owned(), fault: Named::Unspelled });
        }
        let mut seen = BTreeSet::new();
        if let Some(segment) = segments.iter().find(|segment| !seen.insert(**segment)) {
            return Err(CodegenError::Name { name: (*segment).to_owned(), fault: Named::Shared });
        }
        let built = candidates.into_iter().map(|(module, made, named)| Builder::built(&shapes, &kinds, made, named).map(|built| (module, built))).try_collect::<Vec<_>>()?;
        let served = built.iter().flat_map(|(_, (builder, served, _))| served.iter().map(|(field, place, by, values)| (builder.name, *field, *place, *by, *values))).collect::<Vec<_>>();
        let places = served.iter().map(|(_, _, place, _, _)| *place).collect::<BTreeSet<_>>();
        let mut unserved = built.iter().flat_map(|(_, (builder, _, near))| near.iter().map(|(field, place)| (builder.name, *field, *place)));
        if let Some((builder, field, _)) = unserved.find(|(_, _, place)| !places.contains(place)) {
            return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Unkeyed });
        }
        let keys = served.iter().try_fold(BTreeMap::new(), |mut keys, (builder, field, _, by, values)| {
            let rekeyed = keys.entry(*by).or_insert_with(|| (*builder, (*values).clone())).1 != **values;
            if rekeyed { Err(CodegenError::Field { builder: (*builder).to_owned(), field: (*field).to_owned(), fault: Fault::Rekeyed }) } else { Ok(keys) }
        })?;
        let looped = keys
            .iter()
            .map(|(by, (_, values))| {
                let mut found = Vec::new();
                inline(values, true, &mut found);
                let reached = found.into_iter().filter_map(|(held, _)| match held.role {
                    Some(Role::Key(other)) => Some(other),
                    Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind { word: _, part: _ } | Role::Attach(_) | Role::Uncalled(_)) | None => None,
                });
                (*by, reached.collect::<Vec<_>>())
            })
            .collect::<BTreeMap<_, _>>();
        let mut followed = BTreeMap::new();
        if let Some((by, (builder, _))) = looped.keys().find_map(|key| cycle(key, &looped, &mut followed)).and_then(|key| keys.get_key_value(key)) {
            return Err(CodegenError::Field { builder: (*builder).to_owned(), field: (*by).to_owned(), fault: Fault::Recursive });
        }
        let builders = built.into_iter().map(|(module, (builder, _, _))| (module, builder)).collect::<Vec<_>>();
        let attached = builders.iter().flat_map(|(_, builder)| builder.attached.iter().map(|(field, attach)| (builder.name, *field, attach))).try_fold(
            BTreeMap::new(),
            |mut attached, (builder, field, attach)| match attached.insert(attach.shape, attach.row) {
                Some(row) if row != attach.row => Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Unattached }),
                Some(_) | None => Ok(attached),
            },
        )?;
        let identities = Kind::identified(&kinds, &builders)?;
        let first = builders.iter().map(|(module, _)| *module).min();
        let home = |name: &str| {
            let mut homes = builders.iter().filter(|(_, builder)| builder.shape == name).map(|(module, _)| *module);
            homes.next().filter(|module| homes.all(|other| other == *module)).or(first)
        };
        let homes = shapes.keys().filter(|name| !identities.contains_key(*name)).filter_map(|name| home(name).map(|module| (*name, module))).collect::<BTreeMap<_, _>>();
        let joined = |said: &Builder<'description>, record: &mut Builder<'description>| {
            let builder = record.name;
            let Made::Word(word) = &said.made else { return Ok(false) };
            let Made::Record { tag: Some(Tag { key, word: held @ None }), fields } = &mut record.made else { return Ok(false) };
            if key != word {
                return Ok(false);
            }
            if !worded(&shapes, &kinds, fields) {
                return Err(CodegenError::Builder { builder: builder.to_owned(), fault: Unbuilt::Word });
            }
            *held = Some(Node { doc: said.doc, role: None, shape: Shape::Word(word) });
            Ok(true)
        };
        let (mut positions, mut absorbed) = (BTreeMap::new(), BTreeMap::new());
        let modules = builders.into_iter().try_fold(BTreeMap::<_, Vec<Builder<'_>>>::new(), |mut modules, (module, mut builder)| {
            let held = modules.entry(module).or_default();
            let place = (module, builder.name);
            let Some((index, other)) = positions.get(&place).and_then(|index| held.get_mut(*index).map(|other| (*index, other))) else {
                positions.insert(place, held.len());
                held.push(builder);
                return Ok(modules);
            };
            if joined(other, &mut builder)? {
                absorbed.insert((module, index), other.shape);
                *other = builder;
            } else if joined(&builder, other)? {
                absorbed.insert((module, index), builder.shape);
            } else {
                return Err(CodegenError::Name { name: builder.name.to_owned(), fault: Named::Twice });
            }
            Ok(modules)
        })?;
        let unspoken = modules.values().flatten().find_map(|builder| {
            let (key, _) = said(&builder.made)?;
            let Some(Node { doc: _, role: _, shape: Shape::Record(fields) }) = &builder.form else { return None };
            let Shape::Named { name, required: _ } = &fields.get(key)?.node.shape else { return None };
            (narrowed.contains_key(name) && !spoken(key)).then_some(*name)
        });
        if let Some(name) = unspoken {
            return Err(CodegenError::Name { name: name.to_owned(), fault: Named::Narrowed });
        }
        let makers = modules
            .iter()
            .flat_map(|(module, held)| held.iter().enumerate().map(move |(index, builder)| (*module, index, builder)))
            .filter_map(|(module, index, builder)| {
                let maker = match &builder.made {
                    Made::Word(word) | Made::Record { tag: Some(Tag { key: word, word: _ }), fields: _ } => Some(*word),
                    Made::Record { tag: None, fields: _ } => None,
                };
                let made = iter::chain(iter::once(builder.shape), absorbed.get(&(module, index)).copied());
                maker.map(|word| made.map(move |shape| ((shape, word), (module, index))))
            })
            .flatten()
            .collect();
        let keys = keys.into_iter().map(|(by, (_, values))| (by, values)).collect();
        let shapes = shapes.into_iter().filter_map(|(name, node)| homes.get(name).map(|module| (name, (*module, node)))).collect();
        let read = Self { root: title, shapes, modules, identities, attached, narrowed, keys, makers };
        let fields = read.modules.values().flatten().flat_map(|builder| placing(&builder.made).iter().map(move |(field, placed, _)| (builder.name, *field, &placed.node)));
        let mut nodes = fields.flat_map(|(builder, field, node)| {
            let item = match &node.shape {
                Shape::List { item, non_empty: _ } => Some(&**item),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named { name: _, required: _ } => None,
            };
            let listed = item.is_some_and(|item| matches!(item.role, Some(Role::Uncalled(_))));
            iter::chain(iter::once(node), item).flat_map(|held| iter::once(held).chain(members(held))).map(move |held| (builder, field, held, listed))
        });
        if let Some((builder, field, _, _)) = nodes.find(|(_, _, node, listed)| *listed || uncalled(&read, node).is_some_and(|found| found.is_empty() || found.len() != words(&read, node).len())) {
            return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Uncalled });
        }
        Ok(read)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn worded(shapes: &BTreeMap<&str, Node<'_>>, kinds: &BTreeMap<&str, (&str, &str)>, fields: &[(&str, Field<'_>, ParameterKind<'_>)]) -> bool {
    fn plain(shapes: &BTreeMap<&str, Node<'_>>, kinds: &BTreeMap<&str, (&str, &str)>, node: &Node<'_>) -> bool {
        match &node.shape {
            Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) => true,
            Shape::Union(members) => members.iter().all(|member| plain(shapes, kinds, member)),
            Shape::Named { name, required: _ } => !kinds.contains_key(name) && shapes.get(name).is_some_and(|named| plain(shapes, kinds, named)),
            Shape::Null | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => false,
        }
    }
    match fields {
        [(_, argument, ParameterKind::Argument), options @ ..] =>
            plain(shapes, kinds, &argument.node) && (options.is_empty() || !argument.required) && options.iter().all(|(_, option, place)| matches!(place, ParameterKind::Option) && !option.required),
        [] | [(_, _, ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Kernel(_)), ..] => false,
    }
}

fn placed<'shape, 'description>(
    shapes: &'shape BTreeMap<&'description str, Node<'description>>,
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
                && let Some(Node { doc: _, role: _, shape: Shape::Record(inner) }) = shapes.get(target) =>
            (Some(*tag), Some(*target), inner),
        Some(_) | None => (None, None, fields),
    })
}
