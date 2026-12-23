use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::{DiGraphMap, NodeTrait};
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::schema::Annotation;

use crate::errors::{BuilderFault, DeclarationError, FieldFault, KindFault, NameFault};
use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Language {
    TypeScript,
    Python,
}

impl Language {
    #[must_use]
    pub const fn header(self) -> &'static str {
        match self {
            Self::TypeScript => "// --- [DECLARATIONS] -------------------------------------------------------------------\n\n",
            Self::Python => "# --- [DECLARATIONS] --------------------------------------------------------------------\n\n",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Module<'description> {
    pub(crate) package: &'description str,
    pub(crate) segments: Vec<&'description str>,
}

impl<'description> Module<'description> {
    pub(crate) fn vendor(&self) -> Option<&'description str> { self.segments.last().copied() }

    pub(crate) fn last(&self) -> &'description str { self.vendor().unwrap_or(self.package) }
}

impl<'description> From<&'description str> for Module<'description> {
    fn from(value: &'description str) -> Self {
        match value.split_once('/') {
            Some((package, rest)) => Self { package, segments: rest.split('/').collect() },
            None => Self { package: value, segments: Vec::new() },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Name { word: &'description str, part: &'description str },
    Argument,
    Option,
    Version,
}

#[derive(Debug)]
pub(crate) enum Made<'description> {
    Word(&'description str),
    Record { tag: Option<Tag<'description>>, fields: Vec<Parameter<'description>> },
}

#[derive(Debug, Clone)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) field: Field<'description>,
    pub(crate) kind: ParameterKind<'description>,
    pub(crate) step: Option<Accepted<'description>>,
    pub(crate) project: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Naming<'made, 'description> {
    pub(crate) entry: &'made Parameter<'description>,
    pub(crate) word: &'description str,
    pub(crate) part: &'description str,
}

#[derive(Debug)]
pub(crate) struct Tag<'description> {
    pub(crate) key: &'description str,
    pub(crate) word: Option<Box<SchemaNode<'description>>>,
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) owner: Option<&'description str>,
    pub(crate) root: bool,
    pub(crate) form: Option<SchemaNode<'description>>,
    pub(crate) made: Made<'description>,
    pub(crate) keyed: Vec<Keyed<'description>>,
    pub(crate) attached: Vec<Attach<'description>>,
}

#[derive(Debug)]
pub(crate) struct Keyed<'description> {
    pub(crate) field: &'description str,
    pub(crate) by: &'description str,
    pub(crate) paths: Vec<Vec<Option<&'description str>>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Uncalled<'read, 'description> {
    pub(crate) word: &'description str,
    pub(crate) module: &'read Module<'description>,
    pub(crate) builder: &'read Builder<'description>,
}

#[derive(Debug)]
pub(crate) struct Attach<'description> {
    pub(crate) field: &'description str,
    pub(crate) shape: &'description str,
    pub(crate) row: &'description str,
    pub(crate) identity: &'description str,
    pub(crate) name: &'description str,
}

#[derive(Debug)]
pub(crate) struct Kind<'description> {
    pub(crate) word: &'description str,
    pub(crate) shape: &'description str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Constructor<'description> {
    pub(crate) word: &'description str,
    pub(crate) module: Module<'description>,
    pub(crate) name: &'description str,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Accepted<'description> {
    pub(crate) uncalled: bool,
    pub(crate) kinds: BTreeSet<&'description str>,
    pub(crate) rows: bool,
    pub(crate) builders: Vec<Constructor<'description>>,
    pub(crate) words: Vec<&'description str>,
    pub(crate) tags: Vec<&'description str>,
    pub(crate) nested: Option<Box<Self>>,
}

impl<'description> Accepted<'description> {
    fn active(&self) -> bool { !self.kinds.is_empty() || self.rows || !self.builders.is_empty() || self.nested.as_deref().is_some_and(Self::active) }

    fn populated(&self) -> bool { self.active() || !self.words.is_empty() || !self.tags.is_empty() || self.nested.as_deref().is_some_and(Self::populated) }

    fn push_word(&mut self, word: &'description str) {
        if !self.words.contains(&word) {
            self.words.push(word);
        }
    }

    fn push_tag(&mut self, tag: &'description str) {
        if !self.tags.contains(&tag) {
            self.tags.push(tag);
        }
    }

    fn push_builder(&mut self, candidate: Constructor<'description>) {
        if !self.builders.contains(&candidate) {
            self.builders.push(candidate);
        }
    }

    fn joined(mut self, other: Self) -> Self {
        self.kinds.extend(other.kinds);
        other.builders.into_iter().for_each(|candidate| self.push_builder(candidate));
        other.words.into_iter().for_each(|word| self.push_word(word));
        other.tags.into_iter().for_each(|tag| self.push_tag(tag));
        self.rows |= other.rows;
        self.uncalled &= other.uncalled;
        self.nested = match (self.nested, other.nested) {
            (Some(first), Some(second)) => Some(Box::new(first.joined(*second))),
            (first, second) => first.or(second),
        };
        self
    }
}

impl<'description> From<Uncalled<'_, 'description>> for Constructor<'description> {
    fn from(held: Uncalled<'_, 'description>) -> Self { Self { word: held.word, module: held.module.clone(), name: held.builder.name } }
}

#[derive(Debug)]
pub struct Bindings<'description> {
    title: &'description str,
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, SchemaNode<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, &'description str>,
    pub(crate) narrowed: BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
    pub(crate) keys: BTreeMap<usize, (SchemaNode<'description>, Option<&'description str>)>,
    makers: BTreeMap<(&'description str, &'description str), (Module<'description>, usize)>,
}

impl<'description> Bindings<'description> {
    #[must_use]
    pub const fn title(&self) -> &'description str { self.title }

    pub fn shape_names(&self) -> impl Iterator<Item = &'description str> { self.shapes.keys().copied() }

    pub fn builder_names(&self) -> impl Iterator<Item = &'description str> { self.modules.values().flatten().map(|builder| builder.name) }

    pub fn render(&self, language: Language, version: &str) -> Result<Vec<Artifact>, NEVec<DeclarationError>> {
        match language {
            Language::TypeScript => typescript::modules(self),
            Language::Python => python::modules(self, version),
        }
        .map(|files| files.into_iter().map(|(path, source)| Artifact { path, source }).collect())
    }

    pub fn render_all(&self, languages: impl IntoIterator<Item = Language>, version: &str) -> Result<Vec<(Language, Vec<Artifact>)>, NEVec<DeclarationError>> {
        languages
            .into_iter()
            .map(|language| match self.render(language, version) {
                Ok(files) => Validated::Good((language, files)),
                Err(faults) => Validated::Fail(faults),
            })
            .collect::<Validated<Vec<_>, _>>()
            .ok()
    }
}

// --- [COMPILATION]

#[derive(Clone, Copy)]
struct Scope<'shape, 'description> {
    shapes: &'shape BTreeMap<&'description str, SchemaNode<'description>>,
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
    node: &'shape SchemaNode<'description>,
    union: &'shape [SchemaNode<'description>],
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
    values: &'shape SchemaNode<'description>,
}

struct Walk<'shape, 'description> {
    path: Option<Vec<Option<&'description str>>>,
    crossed: Vec<&'shape BTreeMap<&'description str, Field<'description>>>,
    named: Vec<&'description str>,
}

struct Mark<'shape, 'description> {
    field: &'description str,
    path: Option<Vec<Option<&'description str>>>,
    node: &'shape SchemaNode<'description>,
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
                scope.shapes.get(name).is_none_or(|node| node.shape.record().is_some_and(|fields| sets.iter().flatten().all(|field| matches!(fields.get(field), Some(Field { required: false, .. })))))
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
            let fields = builders.flat_map(|builder| iter::repeat(builder.name).zip(parameters(&builder.made)));
            let unmade = |node: &SchemaNode<'_>| uncalled(read, node).is_some_and(|found| found.is_empty() || found.len() != words(read, node).len());
            let refused = fields
                .filter(|(_, entry)| {
                    let node = &entry.field.node;
                    let item = node.shape.item();
                    let reachable = iter::chain([node], node.members()).chain(item.into_iter().flat_map(SchemaNode::members)).collect::<Vec<_>>();
                    reachable.iter().any(|&held| unmade(held))
                        || inline(node, true).any(|(held, _)| matches!(held.role, Some(Annotation::Uncalled(_))) && !reachable.iter().any(|&seen| core::ptr::eq(seen, held)))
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
                            *held = Some(Box::new(SchemaNode { doc: said.doc, role: None, shape: SchemaType::Word(word), exclusive: Vec::new(), dependencies: BTreeMap::new(), key: None }));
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
                Some(Reference { from, target, bare, required, identity: matches!(held.role, Some(Annotation::Identity)) })
            })
            .collect::<Vec<_>>();
        let narrowing = references.iter().filter(|reference| !reference.required.is_empty());
        let narrowed = grouped::<_, _, BTreeSet<_>>(narrowing.map(|reference| (reference.target, [reference.required.clone()])));
        let kinds = shapes
            .iter()
            .filter_map(|(&name, node)| match node.role.as_ref()? {
                Annotation::Kind { word, part } => Some((name, (*word, *part))),
                Annotation::Builder { name: _, module: _, positional: _ } | Annotation::Version | Annotation::Identity | Annotation::Key { .. } | Annotation::Attach(_) | Annotation::Uncalled(_) =>
                    None,
            })
            .collect::<BTreeMap<_, _>>();
        let scope = Scope { shapes: &shapes, kinds: &kinds };
        let variants = shapes.iter().flat_map(|(&shape, node)| {
            let union = node.members();
            iter::chain([(shape, node, &[][..])], union.iter().map(move |member| (shape, member, union)))
        });
        let candidates = variants
            .filter_map(|(shape, node, union)| match node.role.as_ref()? {
                Annotation::Builder { name, module, positional } => Some(Candidate { module: Module::from(*module), shape, node, union, name, positional, root: shape == title }),
                Annotation::Version | Annotation::Identity | Annotation::Kind { word: _, part: _ } | Annotation::Key { .. } | Annotation::Attach(_) | Annotation::Uncalled(_) => None,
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
            .flat_map(|builder| parameters(&builder.made))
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

pub(crate) fn keyed_builder<'read, 'description>(read: &'read Bindings<'description>, node: &SchemaNode<'_>) -> Option<&'read Builder<'description>> {
    match node.role.as_ref()? {
        Annotation::Key { field: _, tag: Some(tag) } => {
            let (shape, _) = read.keys.get(&node.key?)?.0.shape.named()?;
            let (module, index) = read.makers.get(&(shape, tag))?;
            read.modules.get(module)?.get(*index)
        }
        _ => None,
    }
}

pub(crate) fn constraint_nodes<'read>(read: &'read Bindings<'_>, builder: &'read Builder<'_>) -> impl Iterator<Item = &'read SchemaNode<'read>> {
    let shaped = builder.owner.and_then(|owner| read.shapes.get(owner)).map(|(_, node)| node);
    let inline = match (&builder.made, &builder.form) {
        (Made::Record { tag: Some(Tag { key, word: _ }), fields: _ }, Some(form)) => form.shape.record().and_then(|fields| fields.get(key)).map(|field| &field.node),
        (Made::Record { tag: None, fields: _ }, Some(form)) => Some(form),
        (Made::Word(_), _) | (Made::Record { tag: _, fields: _ }, None) => None,
    };
    iter::chain(shaped, inline)
}

pub(crate) fn exclusive<'read>(read: &'read Bindings<'_>, builder: &'read Builder<'_>, argument: &str) -> Option<&'read str> {
    constraint_nodes(read, builder)
        .flat_map(|node| &node.exclusive)
        .filter(|fields| fields.len() == 2 && fields.contains(argument))
        .find_map(|fields| fields.iter().copied().find(|field| *field != argument))
}

pub(crate) fn requires_argument(read: &Bindings<'_>, builder: &Builder<'_>, field: &str, argument: &str) -> bool {
    constraint_nodes(read, builder).any(|node| node.dependencies.get(field).is_some_and(|requirements| requirements.contains(&argument)))
}

pub(crate) fn alternatives<'read, 'description>(
    declared: &'read SchemaNode<'description>,
    inferred: Option<&'read SchemaNode<'description>>,
    referred: bool,
) -> impl Iterator<Item = &'read SchemaNode<'description>> {
    iter::chain((inferred.is_none() || !referred).then_some(declared), inferred)
}

pub(crate) fn valued<'read, 'description>(read: &'read Bindings<'description>, node: &SchemaNode<'_>) -> Option<&'read SchemaNode<'description>> {
    match node.role.as_ref()? {
        Annotation::Key { field: _, tag: None } => read.keys.get(&node.key?).map(|(values, _)| values),
        Annotation::Key { field: _, tag: Some(_) } => keyed_builder(read, node)?.form.as_ref(),
        Annotation::Builder { name: _, module: _, positional: _ }
        | Annotation::Version
        | Annotation::Identity
        | Annotation::Kind { word: _, part: _ }
        | Annotation::Attach(_)
        | Annotation::Uncalled(_) => None,
    }
}

pub(crate) fn projected_map<'description>(read: &Bindings<'description>, node: &SchemaNode<'description>) -> BTreeSet<&'description str> {
    fn collect<'description>(read: &Bindings<'description>, shape: &SchemaType<'description>, seen: &mut BTreeSet<&'description str>, attached: &mut BTreeSet<&'description str>) {
        match shape {
            SchemaType::Named { name, .. } if read.attached.contains_key(name) => {
                attached.insert(name);
            }
            SchemaType::Named { name, .. } if seen.insert(name) => {
                read.shapes.get(name).iter().for_each(|(_, node)| collect(read, &node.shape, seen, attached));
            }
            SchemaType::Union(members) => members.iter().for_each(|member| collect(read, &member.shape, seen, attached)),
            _ => {}
        }
    }

    let mut attached = BTreeSet::new();
    node.shape.map_value().into_iter().for_each(|item| collect(read, &item.shape, &mut BTreeSet::new(), &mut attached));
    attached
}

pub(crate) fn lines<'node>(node: &'node SchemaNode<'_>) -> Vec<Cow<'node, str>> { node.doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

fn step<'description>(read: &Bindings<'description>, node: &SchemaNode<'description>) -> Option<Accepted<'description>> {
    fn collect<'description>(read: &Bindings<'description>, node: &SchemaNode<'description>, seen: &mut BTreeSet<&'description str>, out: &mut Accepted<'description>) {
        if let Some(builders) = uncalled(read, node) {
            builders.into_iter().map(Constructor::from).for_each(|candidate| out.push_builder(candidate));
            return;
        }
        match &node.shape {
            SchemaType::Named { name, required: _ } if read.attached.contains_key(name) => out.rows = true,
            SchemaType::Named { name, required: _ } if let Some(kind) = read.identities.get(name) => {
                out.kinds.insert(kind.word);
            }
            SchemaType::Named { name, required: _ }
                if !seen.contains(name)
                    && let Some((_, target)) = read.shapes.get(name) =>
            {
                seen.insert(*name);
                collect(read, target, seen, out);
                seen.remove(name);
            }
            SchemaType::Union(members) => members.iter().for_each(|member| collect(read, member, seen, out)),
            SchemaType::List { item, non_empty: _ } => {
                let mut child = Accepted::default();
                collect(read, item, seen, &mut child);
                if child.populated() {
                    out.nested = Some(match out.nested.take() {
                        Some(existing) => Box::new(existing.joined(child)),
                        None => Box::new(child),
                    });
                }
            }
            SchemaType::Word(word) => out.push_word(word),
            SchemaType::Record(fields) =>
                if let Some(tag) = fields.keys().next().filter(|_| fields.len() == 1) {
                    out.push_tag(tag);
                },
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Map(_) | SchemaType::Named { name: _, required: _ } => {}
        }
    }

    if let Some(builders) = uncalled(read, node) {
        return (!builders.is_empty()).then(|| Accepted { uncalled: true, builders: builders.into_iter().map(Constructor::from).collect(), ..Accepted::default() });
    }
    let mut found = Accepted::default();
    collect(read, node, &mut BTreeSet::new(), &mut found);
    found.active().then_some(found)
}

pub(crate) fn words<'description>(read: &Bindings<'description>, node: &SchemaNode<'description>) -> Vec<&'description str> {
    fn collect<'description>(read: &Bindings<'description>, node: &SchemaNode<'description>, seen: &mut BTreeSet<&'description str>, words: &mut Vec<&'description str>) {
        match &node.shape {
            SchemaType::Word(word) => words.push(word),
            SchemaType::Union(members) => members.iter().for_each(|member| collect(read, member, seen, words)),
            SchemaType::Named { name, .. }
                if seen.insert(name)
                    && let Some((_, named)) = read.shapes.get(name) =>
                collect(read, named, seen, words),
            _ => {}
        }
    }
    let mut words = Vec::new();
    collect(read, node, &mut BTreeSet::new(), &mut words);
    words
}

pub(crate) fn uncalled<'read, 'description>(read: &'read Bindings<'description>, node: &SchemaNode<'description>) -> Option<Vec<Uncalled<'read, 'description>>> {
    let shape = match node.role.as_ref()? {
        Annotation::Uncalled(shape) => Some(*shape),
        Annotation::Builder { name: _, module: _, positional: _ }
        | Annotation::Version
        | Annotation::Identity
        | Annotation::Kind { word: _, part: _ }
        | Annotation::Key { .. }
        | Annotation::Attach(_) => None,
    }?;
    let made = |word: &'description str| {
        let (module, index) = read.makers.get(&(shape, word))?;
        let (home, builders) = read.modules.get_key_value(module)?;
        builders.get(*index).map(|builder| Uncalled { word, module: home, builder })
    };
    Some(words(read, node).into_iter().filter_map(made).collect())
}

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

pub(crate) fn parameters<'made, 'description>(made: &'made Made<'description>) -> &'made [Parameter<'description>] {
    match made {
        Made::Word(_) => &[],
        Made::Record { tag: _, fields } => fields,
    }
}

pub(crate) fn naming<'made, 'description>(made: &'made Made<'description>) -> Option<Naming<'made, 'description>> {
    parameters(made).iter().find_map(|entry| match entry.kind {
        ParameterKind::Name { word, part } => Some(Naming { entry, word, part }),
        ParameterKind::Argument | ParameterKind::Option | ParameterKind::Version => None,
    })
}

impl<'description> Builder<'description> {
    pub(crate) fn arguments(&self) -> impl Iterator<Item = &Parameter<'description>> {
        parameters(&self.made).iter().filter(|entry| matches!(entry.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &Parameter<'description>> { parameters(&self.made).iter().filter(|entry| matches!(entry.kind, ParameterKind::Option)) }
}

pub(crate) const fn said<'description>(made: &Made<'description>) -> Option<(&'description str, Option<&'description str>)> {
    match made {
        Made::Record { tag: Some(Tag { key, word: Some(said) }), fields: _ } => Some((*key, said.doc)),
        Made::Word(_) | Made::Record { tag: Some(Tag { key: _, word: None }) | None, fields: _ } => None,
    }
}

// --- [COMPILATION]

pub(super) fn inline<'node, 'description>(node: &'node SchemaNode<'description>, bare: bool) -> impl Iterator<Item = (&'node SchemaNode<'description>, bool)> {
    let mut pending = vec![(node, bare)];
    iter::from_fn(move || {
        let (entry, unwrapped) = pending.pop()?;
        match &entry.shape {
            SchemaType::Union(members) => pending.extend(members.iter().rev().map(|member| (member, unwrapped))),
            SchemaType::Record(fields) => pending.extend(fields.values().rev().map(|field| (&field.node, false))),
            SchemaType::List { item, non_empty: _ } | SchemaType::Map(item) => pending.push((item, false)),
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) | SchemaType::Named { name: _, required: _ } => {}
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
            (true, Some(Annotation::Identity))
                if let SchemaType::Named { name: identity, required: _ } = &placed.node.shape
                    && let Some(&(word, part)) = scope.kinds.get(identity) =>
                Ok(ParameterKind::Name { word, part }),
            (true, Some(Annotation::Identity)) => refused(FieldFault::Kindless),
            (false, Some(Annotation::Identity)) => refused(FieldFault::Unnamed),
            (true, Some(Annotation::Version)) => refused(FieldFault::Filled),
            (false, Some(Annotation::Version)) => Ok(ParameterKind::Version),
            (
                true,
                Some(Annotation::Builder { name: _, module: _, positional: _ } | Annotation::Kind { word: _, part: _ } | Annotation::Key { .. } | Annotation::Attach(_) | Annotation::Uncalled(_))
                | None,
            ) => Ok(ParameterKind::Argument),
            (
                false,
                Some(Annotation::Builder { name: _, module: _, positional: _ } | Annotation::Kind { word: _, part: _ } | Annotation::Key { .. } | Annotation::Attach(_) | Annotation::Uncalled(_))
                | None,
            ) => Ok(ParameterKind::Option),
        }
    }

    fn unordered<'description>(fields: &[Parameter<'description>]) -> Option<&'description str> {
        let mut later = fields.iter().skip_while(|entry| !matches!(entry.kind, ParameterKind::Argument) || entry.field.required).skip(1);
        let found = later.find(|entry| match entry.kind {
            ParameterKind::Name { word: _, part: _ } => true,
            ParameterKind::Argument => entry.field.required,
            ParameterKind::Option | ParameterKind::Version => false,
        });
        found.map(|entry| entry.key)
    }

    fn marks<'shape, 'description>(
        scope: Scope<'shape, 'description>,
        walk: Walk<'shape, 'description>,
        key: Option<&'description str>,
        node: &'shape SchemaNode<'description>,
        variant: bool,
    ) -> Vec<Mark<'shape, 'description>> {
        let Walk { mut path, mut crossed, mut named } = walk;
        path.iter_mut().for_each(|steps| steps.extend(key.map(Some)));
        let (marked, builder) = match (key, &node.role) {
            (Some(field), Some(Annotation::Key { .. } | Annotation::Attach(_))) => {
                let each = matches!((&node.role, &node.shape), (Some(Annotation::Key { .. }), SchemaType::Map(_))).then_some(None);
                let path = path.as_ref().map(|path| iter::chain(path.iter().copied(), each).collect());
                (Some(Mark { field, path, node, crossed: crossed.clone() }), None)
            }
            (_, Some(Annotation::Builder { name: _, module: _, positional: _ })) => (None, placed(scope, node, variant).map(|(_, _, record)| record)),
            (None, Some(Annotation::Key { .. } | Annotation::Attach(_)))
            | (_, Some(Annotation::Version | Annotation::Identity | Annotation::Kind { word: _, part: _ } | Annotation::Uncalled(_)) | None) => (None, None),
        };
        crossed.extend(builder);
        let deeper = |trail, seen| Walk { path: trail, crossed: crossed.clone(), named: seen };
        let inner = match &node.shape {
            SchemaType::Record(fields) => fields.iter().flat_map(|(&inner, field)| marks(scope, deeper(path.clone(), named.clone()), Some(inner), &field.node, false)).collect(),
            SchemaType::Union(members) => members.iter().flat_map(|member| marks(scope, deeper(path.clone(), named.clone()), None, member, true)).collect(),
            SchemaType::Named { name, required: _ }
                if !named.contains(name)
                    && let Some(target) = scope.shapes.get(name) =>
            {
                named.push(*name);
                marks(scope, deeper(path, named), None, target, false)
            }
            SchemaType::List { item, non_empty: _ } => marks(scope, deeper(None, named), None, item, false),
            SchemaType::Map(item) => {
                path.iter_mut().for_each(|steps| steps.push(None));
                marks(scope, deeper(path, named), None, item, false)
            }
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) | SchemaType::Named { name: _, required: _ } => Vec::new(),
        };
        iter::chain(marked, inner).collect()
    }

    fn serve<'shape, 'description>(
        record: &'shape BTreeMap<&'description str, Field<'description>>,
        mark: &Mark<'shape, 'description>,
    ) -> Option<(Served<'shape, 'description>, &'description str, Vec<Option<&'description str>>)> {
        fn values<'shape, 'description>(record: &'shape BTreeMap<&'description str, Field<'description>>, by: &str) -> Option<&'shape SchemaNode<'description>> {
            record.get(by)?.node.shape.map_value()
        }

        let (by, tag) = match mark.node.role.as_ref()? {
            Annotation::Key { field, tag } => Some((*field, *tag)),
            Annotation::Builder { name: _, module: _, positional: _ }
            | Annotation::Version
            | Annotation::Identity
            | Annotation::Kind { word: _, part: _ }
            | Annotation::Attach(_)
            | Annotation::Uncalled(_) => None,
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
            map: &SchemaNode<'description>,
            reference: &'description str,
        ) -> Option<Attach<'description>> {
            matches!(made, Made::Record { tag: None, fields: _ }).then_some(())?;
            let (row, _) = match &map.shape {
                SchemaType::Map(inner) => inner.shape.named(),
                SchemaType::Null
                | SchemaType::String
                | SchemaType::Integer
                | SchemaType::Number
                | SchemaType::Boolean
                | SchemaType::Word(_)
                | SchemaType::List { item: _, non_empty: _ }
                | SchemaType::Record(_)
                | SchemaType::Union(_)
                | SchemaType::Named { name: _, required: _ } => None,
            }?;
            let held = scope.shapes.get(reference)?.shape.record()?;
            let owning = |entry: &Field<'_>| matches!(&entry.node.shape, SchemaType::Named { name: kind, required: _ } if Some(*kind) == identity);
            let own = held.iter().find_map(|(&key, field)| owning(field).then_some(key))?;
            let named = held.iter().find_map(|(&key, field)| matches!(&field.node.shape, SchemaType::String if key != own).then_some(key))?;
            (held.len() == 2).then_some(Attach { field: attached, shape: reference, row, identity: own, name: named })
        }

        let reference = match mark.node.role.as_ref()? {
            Annotation::Attach(reference) => mark.crossed.is_empty().then_some(*reference),
            Annotation::Builder { name: _, module: _, positional: _ }
            | Annotation::Version
            | Annotation::Identity
            | Annotation::Kind { word: _, part: _ }
            | Annotation::Key { .. }
            | Annotation::Uncalled(_) => None,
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
        SchemaType::Word(word) => match positional {
            [] => {
                let builder = builder(None, Made::Word(word), None, Vec::new(), Vec::new());
                Ok(Built { module: module.clone(), builder, served: Vec::new(), near: Vec::new() })
            }
            [first, ..] => Err(refused(first, FieldFault::Absent).into()),
        },
        SchemaType::Null
        | SchemaType::String
        | SchemaType::Integer
        | SchemaType::Number
        | SchemaType::Boolean
        | SchemaType::List { item: _, non_empty: _ }
        | SchemaType::Map(_)
        | SchemaType::Record(_)
        | SchemaType::Union(_)
        | SchemaType::Named { name: _, required: _ } => {
            let variant = !union.is_empty();
            let (tag, owner, record) = placed(scope, node, variant).ok_or_else(|| unbuilt(BuilderFault::Shape))?;
            let tag = tag.map(|key| Tag { key, word: union.iter().find(|member| matches!(member.shape, SchemaType::Word(word) if word == key)).cloned().map(Box::new) });
            let arguments = positional.iter().enumerate().map(|(index, wanted)| match record.get_key_value(wanted) {
                Some(_) if positional.iter().take(index).any(|before| before == wanted) => Err(refused(wanted, FieldFault::Duplicate)),
                Some(entry) => Ok((true, entry)),
                None => Err(refused(wanted, FieldFault::Absent)),
            });
            let options = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry)));
            let parameters = |(argument, (field, placed)): (bool, (&&'description str, &Field<'description>))| {
                place(scope, name, argument, field, placed).map(|kind| Parameter { key: field, field: placed.clone(), kind, step: None, project: false })
            };
            let fields = iter::chain(arguments, options).map(|entry| entry.and_then(parameters)).collect::<Validated<Vec<_>, _>>().ok()?;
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

fn worded(scope: Scope<'_, '_>, fields: &[Parameter<'_>]) -> bool {
    fn plain(scope: Scope<'_, '_>, node: &SchemaNode<'_>) -> bool {
        match &node.shape {
            SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) => true,
            SchemaType::Union(members) => members.iter().all(|member| plain(scope, member)),
            SchemaType::Named { name, required: _ } => !scope.kinds.contains_key(name) && scope.shapes.get(name).is_some_and(|named| plain(scope, named)),
            SchemaType::Null | SchemaType::List { item: _, non_empty: _ } | SchemaType::Map(_) | SchemaType::Record(_) => false,
        }
    }
    match fields {
        [Parameter { field: argument, kind: ParameterKind::Argument, .. }, options @ ..] => {
            let optional = options.iter().all(|option| matches!(option.kind, ParameterKind::Option) && !option.field.required);
            plain(scope, &argument.node) && optional
        }
        [] | [Parameter { kind: ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Version, .. }, ..] => false,
    }
}

fn placed<'shape, 'description>(
    scope: Scope<'shape, 'description>,
    node: &'shape SchemaNode<'description>,
    variant: bool,
) -> Option<(Option<&'description str>, Option<&'description str>, &'shape BTreeMap<&'description str, Field<'description>>)> {
    let fields = node.shape.record()?;
    Some(match fields.first_key_value() {
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let SchemaType::Record(inner) = &field.node.shape =>
            (Some(*tag), None, inner),
        Some((tag, field))
            if variant
                && fields.len() == 1
                && let SchemaType::Named { name: target, required: _ } = &field.node.shape
                && let Some(SchemaNode { shape: SchemaType::Record(inner), .. }) = scope.shapes.get(target) =>
            (Some(*tag), Some(*target), inner),
        Some(_) | None => (None, None, fields),
    })
}

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
