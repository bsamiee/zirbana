//! Reading the description: each builder placed from its shape, each kind from its builders, and the description whole, each refused where no generator
//! writes it.

use core::{iter, ptr};
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{Attach, Builder, Description, Kind, Made, ParameterKind, Tag, identifier, naming, placing, uncalled, words};
use crate::refusal::{CodegenError, Fault, Named, Unbuilt, Unmade};
use crate::schema::{Field, Fields, Node, Role, Root, Shape};

/// Whether a builder that places `fields` of shapes under `shapes`, of which `kinds` are identities, may return a word where its argument and options are
/// absent: it takes one argument of text, a count, a truth, or a word, then options alone, each of which it may leave out.
fn worded(shapes: &BTreeMap<&str, Node<'_>>, kinds: &BTreeMap<&str, &str>, fields: &[(&str, Field<'_>, ParameterKind<'_>)]) -> bool {
    fn plain(shapes: &BTreeMap<&str, Node<'_>>, kinds: &BTreeMap<&str, &str>, node: &Node<'_>) -> bool {
        match &node.shape {
            Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) => true,
            Shape::Union(members) => members.iter().all(|member| plain(shapes, kinds, member)),
            Shape::Named(name) => !kinds.contains_key(name) && shapes.get(name).is_some_and(|named| plain(shapes, kinds, named)),
            Shape::Null | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => false,
        }
    }
    match fields {
        [(_, argument, ParameterKind::Argument), options @ ..] =>
            plain(shapes, kinds, &argument.node) && options.iter().all(|(_, option, place)| matches!(place, ParameterKind::Option) && !option.required),
        [] | [(_, _, ParameterKind::Name(_) | ParameterKind::Option | ParameterKind::Kernel(_)), ..] => false,
    }
}

/// The record a builder of `node` places, with the key that tags it where `node` is a form of a union whose one key holds a record, inline or named: none where
/// `node` is no record.
fn placed<'shape, 'description>(
    shapes: &'shape BTreeMap<&'description str, Node<'description>>,
    node: &'shape Node<'description>,
    variant: bool,
) -> Option<(Option<&'description str>, &'shape Fields<'description>)> {
    let Shape::Record(fields) = &node.shape else { return None };
    Some(match fields.first_key_value() {
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Record(inner) = &field.node.shape =>
            (Some(*tag), inner),
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let Shape::Named(target) = &field.node.shape
                && let Some(Node { doc: _, role: _, shape: Shape::Record(inner) }) = shapes.get(target) =>
            (Some(*tag), inner),
        Some(_) | None => (None, fields),
    })
}

/// What one builder makes, with each map below its record a key role marks that its record prints the keys of, with that map's field, the map, and the
/// values it prints, and each such map no other builder stands above, with its key.
type Built<'shape, 'description> =
    (Builder<'description>, Vec<(&'description str, &'shape Node<'description>, &'description str, &'shape Node<'description>)>, Vec<(&'description str, &'shape Node<'description>)>);

/// Places each field of the shape `node` holds as builder `name` declares it, with each map below its record a key role marks.
///
/// A form of a `union`, empty for a node that is none, whose one key holds a record, inline or named, is tagged by that key, and its builder places that
/// record's fields. Where the union holds that key as a word too, the builder returns the word where it is given none of the one plain field it takes by
/// position, and no other field. The fields it takes by position come first, then each key of its options and each kernel value. A field taken by
/// position that may be left out is followed by no required field, which no language writes after an optional parameter. An attach role it cannot serve
/// is refused.
impl<'description> Builder<'description> {
    fn built<'shape>(
        shapes: &'shape BTreeMap<&'description str, Node<'description>>,
        kinds: &BTreeMap<&'description str, &'description str>,
        (shape, node, union): (&'description str, &'shape Node<'description>, &[Node<'description>]),
        (name, positional): (&'description str, &[&'description str]),
    ) -> Result<Built<'shape, 'description>, CodegenError> {
        /// A node marked with a role that reads a builder, the key it sits under, each step from the builder's record to it where no list stands between, a
        /// key or each value of a map, a marked map's own values last, and the record of each other builder crossed on the way.
        type Mark<'shape, 'description> = (&'description str, Option<Vec<Option<&'description str>>>, &'shape Node<'description>, Vec<&'shape Fields<'description>>);
        /// Each node marked with a role that reads a builder at or below `node`, the value of `key` of a record where it is one, through records, unions, named
        /// shapes but those of `named`, and maps, and through lists with no path, into `marked`. `node` is a form of a union where `variant`, and its record
        /// joins `crossed` where it is a builder's.
        fn marks<'shape, 'description>(
            shapes: &'shape BTreeMap<&'description str, Node<'description>>,
            (key, node, variant): (Option<&'description str>, &'shape Node<'description>, bool),
            mut path: Option<&mut Vec<Option<&'description str>>>,
            crossed: &mut Vec<&'shape Fields<'description>>,
            named: &mut Vec<&'description str>,
            marked: &mut Vec<Mark<'shape, 'description>>,
        ) {
            path.as_deref_mut().into_iter().for_each(|path| path.extend(key.map(Some)));
            let builder = match (key, &node.role) {
                (Some(key), Some(Role::Key(_) | Role::Attach(_))) => {
                    let each = matches!((&node.role, &node.shape), (Some(Role::Key(_)), Shape::Map(_))).then_some(None);
                    marked.push((key, path.as_deref().map(|path| iter::chain(path.iter().copied(), each).collect()), node, crossed.clone()));
                    None
                }
                (_, Some(Role::Builder { name: _, module: _, positional: _ })) => placed(shapes, node, variant).map(|(_, record)| record),
                (None, Some(Role::Key(_) | Role::Attach(_))) | (_, Some(Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Uncalled(_)) | None) => None,
            };
            crossed.extend(builder);
            match &node.shape {
                Shape::Record(fields) => fields.iter().for_each(|(inner, field)| marks(shapes, (Some(inner), &field.node, false), path.as_deref_mut(), crossed, named, marked)),
                Shape::Union(members) => members.iter().for_each(|member| marks(shapes, (None, member, true), path.as_deref_mut(), crossed, named, marked)),
                Shape::Named(name)
                    if !named.contains(name)
                        && let Some(target) = shapes.get(name) =>
                {
                    named.push(name);
                    marks(shapes, (None, target, false), path.as_deref_mut(), crossed, named, marked);
                    named.pop();
                }
                Shape::List { item, non_empty: _ } => marks(shapes, (None, item, false), None, crossed, named, marked),
                Shape::Map(item) => {
                    path.as_deref_mut().into_iter().for_each(|path| path.push(None));
                    marks(shapes, (None, item, false), path.as_deref_mut(), crossed, named, marked);
                    path.as_deref_mut().into_iter().for_each(|path| path.truncate(path.len() - 1));
                }
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named(_) => (),
            }
            crossed.truncate(crossed.len() - usize::from(builder.is_some()));
            if let Some(path) = path {
                path.truncate(path.len() - usize::from(key.is_some()));
            }
        }
        /// The values of the map field `by` of `record` holds, where it holds one.
        fn values<'shape, 'description>(record: &'shape Fields<'description>, by: &str) -> Option<&'shape Node<'description>> {
            record.get(by).and_then(|field| match &field.node.shape {
                Shape::Map(item) => Some(&**item),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Record(_) | Shape::Union(_) | Shape::Named(_) => None,
            })
        }
        let refused = |field: &str, fault| CodegenError::Field { builder: name.to_owned(), field: field.to_owned(), fault };
        // Whether a word is reserved in a module's strict JavaScript, or is `arguments` or `eval`, which strict code names no parameter.
        let reserved = |word: &str| {
            matches!(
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
        };
        if !identifier(name) || reserved(name) {
            return Err(CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Unspelled });
        }
        if let Shape::Word(word) = node.shape {
            return Ok((Builder { name, doc: node.doc, shape, form: None, made: Made::Word(word), keyed: vec![], attached: vec![] }, vec![], vec![]));
        }
        let form = (!union.is_empty()).then(|| node.clone());
        let (tag, record) = placed(shapes, node, !union.is_empty()).ok_or_else(|| CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Shape })?;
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
                        if let Shape::Named(identity) = &placed.node.shape
                            && let Some(word) = kinds.get(identity) =>
                        Ok(ParameterKind::Name(word)),
                    (true, Some(Role::Identity)) => Err(refused(field, Fault::Kindless)),
                    (false, Some(Role::Identity)) => Err(refused(field, Fault::Unnamed)),
                    (true, Some(Role::Fill(_))) => Err(refused(field, Fault::Filled)),
                    (false, Some(Role::Fill(fill))) => Ok(ParameterKind::Kernel(*fill)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None)
                        if !identifier(field) || reserved(field) =>
                        Err(refused(field, Fault::Unspelled)),
                    (true, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) => Ok(ParameterKind::Argument),
                    (false, Some(Role::Builder { name: _, module: _, positional: _ } | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None) => Ok(ParameterKind::Option),
                };
                place.map(|place| (*field, placed.clone(), place))
            })
            .try_collect::<Vec<_>>()?;
        if let Some(Tag { key: _, word: Some(_) }) = tag
            && !worded(shapes, kinds, &fields)
        {
            return Err(CodegenError::Unbuilt { builder: name.to_owned(), fault: Unbuilt::Word });
        }
        let mut later = fields.iter().skip_while(|(_, placed, place)| !matches!(place, ParameterKind::Argument) || placed.required).skip(1);
        if let Some((field, _, _)) = later.find(|(_, placed, place)| match place {
            ParameterKind::Name(_) => true,
            ParameterKind::Argument | ParameterKind::Option => placed.required,
            ParameterKind::Kernel(_) => false,
        }) {
            return Err(refused(field, Fault::Order));
        }
        let made = Made::Record { tag, fields };
        // The reference of named shape `reference` this builder attaches to each value of the map `node`: none where it tags what it makes, makes no identity,
        // those values are no named shape, or that shape is no record of two fields, one of this builder's identity and one of text.
        let identity = naming(&made).and_then(|(_, _, word)| kinds.iter().find_map(|(identity, kind)| (*kind == word).then_some(*identity)));
        let attachment = |map: &Node<'description>, reference: &'description str| {
            let Made::Record { tag: None, fields: _ } = made else { return None };
            let Shape::Map(Node { doc: _, role: _, shape: Shape::Named(row) }) = &map.shape else { return None };
            let Some(Node { doc: _, role: _, shape: Shape::Record(held) }) = shapes.get(reference) else { return None };
            let own = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::Named(kind) if Some(*kind) == identity).then_some(*key))?;
            let named = held.iter().find_map(|(key, field)| matches!(&field.node.shape, Shape::String if *key != own).then_some(*key))?;
            (held.len() == 2).then_some(Attach { shape: reference, row, identity: own, name: named })
        };
        let mut marked = Vec::new();
        for (key, field) in record {
            marks(shapes, (Some(key), &field.node, false), Some(&mut Vec::new()), &mut Vec::new(), &mut vec![shape], &mut marked);
        }
        let (mut keyed, mut attached, mut served, mut near) = (Vec::<(&str, &str, Vec<Vec<Option<&str>>>)>::new(), Vec::new(), Vec::new(), Vec::new());
        // A path to a node below `above` whose values print keys of `by`, where one prints, beside each other path below `above` to such a node.
        let mut run = |by: &'description str, printed: Option<(&'description str, &[Option<&'description str>])>| {
            let Some((above, steps)) = printed else { return };
            match keyed.iter_mut().find(|(last, of, _)| (*last, *of) == (above, by)) {
                Some((_, _, runs)) => runs.push(steps.to_vec()),
                None => keyed.push((above, by, vec![steps.to_vec()])),
            }
        };
        for (field, path, map, crossed) in marked {
            match (&map.role, path) {
                (Some(Role::Key(by)), path) => {
                    near.extend(crossed.is_empty().then_some((field, map)));
                    let open = !crossed.iter().any(|other| values(other, by).is_some());
                    let printed = path.as_deref().filter(|_| open).and_then(<[_]>::split_first).and_then(|(above, steps)| Some((above.as_ref()?, steps))).zip(values(record, by));
                    served.extend(printed.map(|(_, held)| (field, map, *by, held)));
                    run(by, printed.map(|((above, steps), _)| (*above, steps)));
                }
                (Some(Role::Attach(reference)), Some(path))
                    if crossed.is_empty()
                        && path == [Some(field)]
                        && let Some(attach) = attachment(map, reference) =>
                    attached.push((field, attach)),
                (Some(Role::Attach(_)), _) if crossed.is_empty() => return Err(refused(field, Fault::Unattached)),
                (Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Attach(_) | Role::Uncalled(_)) | None, _) => {}
            }
        }
        Ok((Builder { name, doc: node.doc, shape, form, made, keyed, attached }, served, near))
    }
}

/// Each identity shape of `kinds`, by its name, with the shape and the field of the things `builders` make of its kind, and each tag they hold it under.
impl<'description> Kind<'description> {
    fn identified(kinds: &BTreeMap<&'description str, &'description str>, builders: &[(&str, Builder<'description>)]) -> Result<BTreeMap<&'description str, Self>, CodegenError> {
        let mut makers = BTreeMap::<_, Vec<_>>::new();
        for (_, Builder { name: _, doc: _, shape, form: _, made, keyed: _, attached: _ }) in builders {
            let Some((field, _, word)) = naming(made) else { continue };
            let tag = match made {
                Made::Record { tag: Some(Tag { key, word: _ }), fields: _ } => Some(*key),
                Made::Word(_) | Made::Record { tag: None, fields: _ } => None,
            };
            makers.entry(word).or_default().push((*shape, field, tag));
        }
        kinds
            .iter()
            .map(|(name, word)| {
                let refused = |fault| CodegenError::Kind { kind: (*word).to_owned(), fault };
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
    /// Refuses a name a node refers to that names no shape, and a shape holding itself through unions and names alone, which no language types.
    fn referable(shapes: &BTreeMap<&str, Node<'_>>) -> Result<(), CodegenError> {
        /// Each name `node` refers to, with whether it sits below no record, list, or map.
        fn names<'description>(node: &Node<'description>, bare: bool, found: &mut Vec<(&'description str, bool)>) {
            match &node.shape {
                Shape::Named(name) => found.push((name, bare)),
                Shape::Union(members) => members.iter().for_each(|member| names(member, bare, found)),
                Shape::Record(fields) => fields.values().for_each(|field| names(&field.node, false, found)),
                Shape::List { item, non_empty: _ } | Shape::Map(item) => names(item, false, found),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) => (),
            }
        }
        let refused = |name: &str, fault| CodegenError::Name { name: name.to_owned(), fault };
        let edges = shapes.iter().map(|(name, node)| {
            let mut found = Vec::new();
            names(node, true, &mut found);
            (*name, found)
        });
        let edges = edges.collect::<BTreeMap<_, _>>();
        if let Some((name, _)) = edges.values().flatten().find(|(name, _)| !shapes.contains_key(name)) {
            return Err(refused(name, Named::Unknown));
        }
        let bare = |name: &str| edges.get(name).into_iter().flatten().filter(|(_, bare)| *bare).map(|(name, _)| *name);
        // Whether a name reaches itself: each name it reaches, once, until none is left.
        let cycle = shapes.keys().find(|start| {
            let (mut reached, mut seen) = (bare(start).collect::<Vec<_>>(), BTreeSet::new());
            while let Some(name) = reached.pop() {
                reached.extend(seen.insert(name).then(|| bare(name)).into_iter().flatten());
            }
            seen.contains(*start)
        });
        cycle.map_or(Ok(()), |name| Err(refused(name, Named::Cycle)))
    }

    /// Reads every shape and builder the description declares, at its root and under `$defs`, each builder of a union among its variants.
    pub(crate) fn read(description: &'description Value) -> Result<Self, CodegenError> {
        let Root { title, mut shapes } = serde_path_to_error::deserialize(description)?;
        if shapes.insert(title, serde_path_to_error::deserialize(description)?).is_some() {
            return Err(CodegenError::Name { name: title.to_owned(), fault: Named::Twice });
        }
        Self::referable(&shapes)?;
        let kinds = shapes
            .iter()
            .filter_map(|(name, node)| match node.role {
                Some(Role::Kind(word)) => Some((*name, word)),
                Some(Role::Builder { name: _, module: _, positional: _ } | Role::Fill(_) | Role::Identity | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
            })
            .collect::<BTreeMap<_, _>>();
        let (named, kinds) = (&shapes, &kinds);
        let built = named
            .iter()
            .flat_map(|(shape, node)| {
                let variants = match &node.shape {
                    Shape::Union(variants) => variants.as_slice(),
                    Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) => &[],
                };
                iter::once((node, &[][..])).chain(variants.iter().map(move |variant| (variant, variants))).filter_map(move |(node, union)| match &node.role {
                    Some(Role::Builder { name, module, positional }) => Some(Builder::built(named, kinds, (shape, node, union), (name, positional)).map(|built| (*module, built))),
                    Some(Role::Fill(_) | Role::Identity | Role::Kind(_) | Role::Key(_) | Role::Attach(_) | Role::Uncalled(_)) | None => None,
                })
            })
            .try_collect::<Vec<_>>()?;
        // A map a builder reaches with no other builder between is refused where no builder prints its values as keys, and a field two builders hold as maps of
        // different values is refused where a map prints its keys.
        let served = built.iter().flat_map(|(_, (builder, served, _))| served.iter().map(|(field, map, by, values)| (builder.name, *field, *map, *by, *values))).collect::<Vec<_>>();
        let unserved = built.iter().flat_map(|(_, (builder, _, near))| near.iter().map(|(field, map)| (builder.name, *field, *map)));
        if let Some((builder, field, _)) = unserved.into_iter().find(|(_, _, map)| !served.iter().any(|(_, _, other, _, _)| ptr::eq(*other, *map))) {
            return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Unkeyed });
        }
        let mut keys = BTreeMap::new();
        if let Some((builder, field, _, _, _)) = served.iter().find(|(_, _, _, by, values)| keys.insert(*by, (*values).clone()).is_some_and(|held| held != **values)) {
            return Err(CodegenError::Field { builder: (*builder).to_owned(), field: (*field).to_owned(), fault: Fault::Rekeyed });
        }
        let builders = built.into_iter().map(|(module, (builder, _, _))| (module, builder)).collect::<Vec<_>>();
        let attached = builders.iter().flat_map(|(_, builder)| builder.attached.iter().map(|(_, attach)| (attach.shape, attach.row))).collect();
        let identities = Kind::identified(kinds, &builders)?;
        // A shape built in one module sits in it, and one built in several, which no vendor's module owns, sits in the first.
        let first = builders.iter().map(|(module, _)| *module).min();
        let home = |name: &str| {
            let mut homes = builders.iter().filter(|(_, builder)| builder.shape == name).map(|(module, _)| *module);
            homes.next().filter(|module| homes.all(|other| other == *module)).or(first)
        };
        let homes = shapes.keys().filter(|name| !identities.contains_key(*name)).filter_map(|name| home(name).map(|module| (*name, module))).collect::<BTreeMap<_, _>>();
        // Two builders of one name in one module are one where one returns a word of its shape and the other, of another shape, a form tagged by that word with one
        // plain argument and options after it: that builder returns the word where its argument and options are absent. Any other two are refused.
        let joined = |said: &Builder<'description>, record: &mut Builder<'description>| match (&said.made, &mut record.made) {
            (Made::Word(word), Made::Record { tag: Some(Tag { key, word: held @ None }), fields }) if key == word && worded(named, kinds, fields) => {
                *held = Some(Node { doc: said.doc, role: None, shape: Shape::Word(word) });
                true
            }
            (Made::Word(_) | Made::Record { tag: _, fields: _ }, Made::Word(_) | Made::Record { tag: _, fields: _ }) => false,
        };
        let modules = builders.into_iter().try_fold(BTreeMap::<_, Vec<Builder<'_>>>::new(), |mut modules, (module, mut builder)| {
            let held = modules.entry(module).or_default();
            let found = held.iter().position(|other| other.name == builder.name);
            let Some((index, mut other)) = found.and_then(|index| held.try_remove(index).map(|other| (index, other))) else {
                held.push(builder);
                return Ok(modules);
            };
            if joined(&other, &mut builder) {
                held.insert(index, builder);
            } else if joined(&builder, &mut other) {
                held.insert(index, other);
            } else {
                return Err(CodegenError::Duplicate { module: module.to_owned(), builder: builder.name.to_owned() });
            }
            Ok(modules)
        })?;
        let shapes = shapes.into_iter().filter_map(|(name, node)| homes.get(name).map(|module| (name, (*module, node)))).collect();
        let read = Self { root: title, shapes, modules, identities, attached, keys };
        // A field that takes builders uncalled, or a member of its union that does, is refused where a word it holds no builder of that role's shape makes.
        let fields = read.modules.values().flatten().flat_map(|builder| placing(&builder.made).iter().map(move |(field, placed, _)| (builder.name, *field, &placed.node)));
        let mut nodes = fields.flat_map(|(builder, field, node)| {
            let members = match &node.shape {
                Shape::Union(members) => members.as_slice(),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Named(_) => &[],
            };
            iter::once(node).chain(members).map(move |node| (builder, field, node))
        });
        if let Some((builder, field, _)) = nodes.find(|(_, _, node)| uncalled(&read, node).is_some_and(|found| found.is_empty() || found.len() != words(&read, node).len())) {
            return Err(CodegenError::Field { builder: builder.to_owned(), field: field.to_owned(), fault: Fault::Uncalled });
        }
        Ok(read)
    }
}
