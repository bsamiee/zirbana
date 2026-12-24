use core::{iter, mem};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::schema::Annotation;

use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) modules: fn(&Bindings<'_>, &str) -> Vec<Artifact>,
}

impl Language {
    pub const PYTHON: Self = python::LANGUAGE;
    pub const TYPESCRIPT: Self = typescript::LANGUAGE;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Module<'description> {
    pub(crate) package: &'description str,
    pub(crate) segments: Vec<&'description str>,
}

impl<'description> Module<'description> {
    pub(crate) fn provider(&self) -> Option<&'description str> { self.segments.last().copied() }
}

impl<'description> From<&'description str> for Module<'description> {
    fn from(value: &'description str) -> Self {
        let mut segments = value.split('/');
        Self { package: segments.next().unwrap_or(value), segments: segments.collect() }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Name { word: &'description str, part: &'description str },
    Declarations { word: &'description str, shape: &'description str },
    Argument,
    Option,
    Version,
}

#[derive(Debug)]
pub(crate) enum Made<'description> {
    Word(&'description str),
    Record { tag: Option<Tag<'description>>, fields: Vec<Parameter<'description>> },
}

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) field: Field<'description>,
    pub(crate) kind: ParameterKind<'description>,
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
    pub(crate) said: Option<(&'description str, Option<&'description str>)>,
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
    pub(crate) keyed: BTreeMap<(&'description str, &'description str), Vec<Vec<Option<&'description str>>>>,
    pub(crate) attached: Vec<Attach<'description>>,
}

impl<'description> Builder<'description> {
    pub(crate) fn parameters(&self) -> &[Parameter<'description>] {
        match &self.made {
            Made::Word(_) => &[],
            Made::Record { fields, .. } => fields,
        }
    }

    pub(crate) fn arguments(&self) -> impl Iterator<Item = &Parameter<'description>> {
        self.parameters().iter().filter(|entry| matches!(entry.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &Parameter<'description>> { self.parameters().iter().filter(|entry| matches!(entry.kind, ParameterKind::Option)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'description str, &'description str, &'description str)> {
        self.parameters().iter().filter_map(|entry| match entry.kind {
            ParameterKind::Declarations { word, shape } => Some((entry.key, word, shape)),
            _ => None,
        })
    }

    pub(crate) fn naming(&self) -> Option<Naming<'_, 'description>> {
        self.parameters().iter().find_map(|entry| match entry.kind {
            ParameterKind::Name { word, part } => Some(Naming { entry, word, part }),
            _ => None,
        })
    }

    pub(crate) const fn said(&self) -> Option<(&'description str, Option<&'description str>)> {
        match &self.made {
            Made::Record { tag: Some(Tag { key, said: Some((_, doc)) }), .. } => Some((*key, *doc)),
            _ => None,
        }
    }

    pub(crate) fn keyed_by(&self, field: &str) -> impl Iterator<Item = (&'description str, &[Vec<Option<&'description str>>])> {
        self.keyed.iter().filter(move |((held, _), _)| *held == field).map(|((_, by), paths)| (*by, paths.as_slice()))
    }

    pub(crate) fn attach(&self, field: &str) -> Option<&Attach<'description>> { self.attached.iter().find(|attach| attach.field == field) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Uncalled<'read, 'description> {
    pub(crate) word: &'description str,
    pub(crate) module: &'read Module<'description>,
    pub(crate) builder: &'read Builder<'description>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Attach<'description> {
    pub(crate) field: &'description str,
    pub(crate) parent: &'description str,
    pub(crate) implied: &'description str,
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

#[derive(Debug, Default)]
pub(crate) struct Accepted<'read, 'description> {
    pub(crate) kinds: BTreeSet<&'description str>,
    pub(crate) rows: bool,
    pub(crate) builders: Vec<Uncalled<'read, 'description>>,
    pub(crate) words: Vec<&'description str>,
    pub(crate) tags: Vec<&'description str>,
    pub(crate) nested: Option<Box<Self>>,
}

impl<'read, 'description> Accepted<'read, 'description> {
    fn active(&self) -> bool { !self.kinds.is_empty() || self.rows || !self.builders.is_empty() || self.nested.as_deref().is_some_and(Self::active) }

    fn populated(&self) -> bool { self.active() || !self.words.is_empty() || !self.tags.is_empty() || self.nested.is_some() }

    fn collect(&mut self, read: &'read Bindings<'description>, node: &SchemaNode<'description>, seen: &mut BTreeSet<&'description str>) {
        match &node.shape {
            _ if let Some(builders) = read.uncalled(node) => self.builders.extend(builders),
            SchemaType::Named { name, .. } if read.attached.contains_key(name) => self.rows = true,
            SchemaType::Named { name, .. } if let Some(kind) = read.identities.get(name) => self.kinds.extend([kind.word]),
            SchemaType::Named { name, .. }
                if let Some((_, target)) = read.shapes.get(name)
                    && seen.insert(name) =>
            {
                self.collect(read, target, seen);
                seen.remove(name);
            }
            SchemaType::Union(members) => members.iter().for_each(|member| self.collect(read, member, seen)),
            SchemaType::List { item, .. } => {
                let mut nested = self.nested.take().unwrap_or_default();
                nested.collect(read, item, seen);
                self.nested = nested.populated().then_some(nested);
            }
            SchemaType::Word(word) => self.words.push(word),
            SchemaType::Record(fields) if fields.len() == 1 => self.tags.extend(fields.keys().copied()),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct Bindings<'description> {
    pub(crate) singletons: BTreeSet<&'description str>,
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, SchemaNode<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    pub(crate) identities: BTreeMap<&'description str, Kind<'description>>,
    pub(crate) attached: BTreeMap<&'description str, Attach<'description>>,
    pub(crate) narrowed: BTreeMap<&'description str, BTreeSet<BTreeSet<&'description str>>>,
    pub(crate) keys: BTreeMap<usize, (SchemaNode<'description>, Option<&'description str>)>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let Root { title, mut shapes, node: root } =
            serde_path_to_error::deserialize(schema.as_value()).map_err(|source| NEVec::new(DeclarationError { at: source.path().to_string(), reason: source.into_inner().to_string() }))?;
        shapes.insert(title, root);
        shapes.values_mut().fold(0.., |mut next, node| {
            node.number_keys(&mut next);
            next
        });
        let references = shapes.values().flat_map(SchemaNode::nested).filter_map(|node| match &node.shape {
            SchemaType::Named { name, required } => Some((*name, required)),
            _ => None,
        });
        let references = references.collect::<Vec<_>>();
        let unknown = references.iter().filter(|(name, _)| !shapes.contains_key(name)).map(|&(name, _)| DeclarationError { at: name.to_owned(), reason: "is named by no definition".to_owned() });
        NEVec::try_from_vec(unknown.collect()).map_or(Ok(()), Err)?;
        let narrowed = grouped::<_, _, BTreeSet<_>>(references.iter().filter(|(_, required)| !required.is_empty()).map(|&(name, required)| (name, [required.clone()])));
        let kinds = shapes.iter().filter_map(|(&name, node)| match node.role {
            Some(Annotation::Kind { word, part }) => Some((name, (word, part))),
            _ => None,
        });
        let scope = Scope { shapes: &shapes, kinds: &kinds.collect() };
        let variants = shapes.iter().flat_map(|(&shape, node)| iter::chain([(shape, node, &[][..])], node.members().iter().map(move |member| (shape, member, node.members()))));
        let built = variants.filter_map(|(shape, node, union)| match &node.role {
            Some(Annotation::Builder { name, module, positional }) =>
                Some(scope.build(node, union, (name, shape, shape == title), positional).map(|(builder, served)| (Module::from(*module), builder, served))),
            _ => None,
        });
        let built = built.map(Validated::from).collect::<Validated<Vec<_>, _>>().ok()?;
        let singletons = built
            .iter()
            .flat_map(|(_, builder, _)| builder.parameters())
            .filter_map(|parameter| match parameter.kind {
                ParameterKind::Declarations { .. } => parameter.field.node.shape.named(),
                _ => None,
            })
            .collect();
        let homes = grouped::<_, _, BTreeSet<_>>(built.iter().map(|(module, builder, _)| (builder.shape, [module.clone()])));
        let first = built.iter().map(|(module, ..)| module).min_by_key(|module| module.segments.len()).cloned();
        let keys = built.iter().rev().flat_map(|(_, _, served)| served.iter().map(|&Served { key, values, tag }| (key, (values.clone(), tag)))).collect();
        let attached = built.iter().rev().flat_map(|(_, builder, _)| &builder.attached).map(|&attach| (attach.shape, attach)).collect();
        let makers = built.iter().rev().filter_map(|(_, builder, _)| Some((builder.naming()?.word, builder.shape))).collect::<BTreeMap<_, _>>();
        let identities = scope.kinds.iter().filter_map(|(&name, &(word, _))| Some((name, Kind { word, shape: makers.get(word)? }))).collect::<BTreeMap<_, _>>();
        let modules = grouped::<_, _, Vec<_>>(built.into_iter().map(|(module, builder, _)| (module, [builder])));
        let modules = modules.into_iter().map(|(module, builders)| (module, joined(builders))).collect();
        let shapes = shapes.into_iter().filter(|(name, _)| !identities.contains_key(name)).filter_map(|(name, node)| {
            let home = homes.get(name).filter(|homes| homes.len() == 1).and_then(BTreeSet::first).or(first.as_ref())?;
            Some((name, (home.clone(), node)))
        });
        Ok(Self { singletons, shapes: shapes.collect(), modules, identities, attached, narrowed, keys })
    }

    #[must_use]
    pub fn render(&self, language: Language, version: &str) -> Vec<Artifact> { (language.modules)(self, version) }

    pub(crate) fn home(&self, shape: &str) -> Option<&Module<'description>> { self.shapes.get(shape).map(|(home, _)| home) }

    fn maker(&self, shape: &str, word: &'description str) -> Option<Uncalled<'_, 'description>> {
        let makes = |builder: &Builder<'_>| match &builder.made {
            Made::Word(made) => *made == word && builder.shape == shape,
            Made::Record { tag: Some(Tag { key, said }), .. } => *key == word && (builder.shape == shape || said.is_some_and(|(said, _)| said == shape)),
            Made::Record { tag: None, .. } => false,
        };
        self.modules.iter().find_map(|(module, builders)| builders.iter().find(|builder| makes(builder)).map(|builder| Uncalled { word, module, builder }))
    }

    pub(crate) fn keyed_builder(&self, node: &SchemaNode<'description>) -> Option<&Builder<'description>> {
        let Some(Annotation::Key { tag: Some(tag), .. }) = node.role else { return None };
        self.maker(self.keys.get(&node.key?)?.0.shape.named()?, tag).map(|found| found.builder)
    }

    pub(crate) fn valued(&self, node: &SchemaNode<'description>) -> Option<&SchemaNode<'description>> {
        match node.role {
            Some(Annotation::Key { tag: None, .. }) => self.keys.get(&node.key?).map(|(values, _)| values),
            Some(Annotation::Key { tag: Some(_), .. }) => self.keyed_builder(node)?.form.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn uncalled(&self, node: &SchemaNode<'description>) -> Option<Vec<Uncalled<'_, 'description>>> {
        let Some(Annotation::Uncalled(shape)) = node.role else { return None };
        Some(self.words(node).into_iter().filter_map(|word| self.maker(shape, word)).collect())
    }

    pub(crate) fn words(&self, node: &SchemaNode<'description>) -> Vec<&'description str> {
        match &node.shape {
            SchemaType::Word(word) => vec![word],
            SchemaType::Union(members) => members.iter().flat_map(|member| self.words(member)).collect(),
            SchemaType::Named { name, .. } => self.shapes.get(name).map_or_default(|(_, named)| self.words(named)),
            _ => Vec::new(),
        }
    }

    pub(crate) fn accepted(&self, node: &SchemaNode<'description>) -> Option<Accepted<'_, 'description>> {
        let mut found = Accepted::default();
        found.collect(self, node, &mut BTreeSet::new());
        found.active().then_some(found)
    }

    pub(crate) fn projected_map(&self, node: &SchemaNode<'description>) -> BTreeSet<&'description str> {
        fn collect<'description>(read: &Bindings<'description>, shape: &SchemaType<'description>, seen: &mut BTreeSet<&'description str>) {
            match shape {
                SchemaType::Named { name, .. } if seen.insert(name) && !read.attached.contains_key(name) => read.shapes.get(name).into_iter().for_each(|(_, node)| collect(read, &node.shape, seen)),
                SchemaType::Union(members) => members.iter().for_each(|member| collect(read, &member.shape, seen)),
                _ => {}
            }
        }
        let mut seen = BTreeSet::new();
        node.shape.map_value().into_iter().for_each(|item| collect(self, &item.shape, &mut seen));
        seen.retain(|name| self.attached.contains_key(name));
        seen
    }

    pub(crate) fn constraints<'read>(&'read self, builder: &'read Builder<'description>) -> impl Iterator<Item = &'read SchemaNode<'description>> {
        let shaped = builder.owner.and_then(|owner| self.shapes.get(owner)).map(|(_, node)| node);
        let inline = builder.form.as_ref().and_then(|form| match &builder.made {
            Made::Record { tag: Some(Tag { key, .. }), .. } => form.shape.record()?.get(key).map(|field| &field.node),
            Made::Record { tag: None, .. } => Some(form),
            Made::Word(_) => None,
        });
        iter::chain(shaped, inline)
    }

    pub(crate) fn exclusive<'read>(&'read self, builder: &'read Builder<'description>, argument: &str) -> Option<&'description str> {
        self.constraints(builder).filter_map(|node| node.exclusive.as_ref()).filter(|fields| fields.len() == 2 && fields.contains(argument)).flatten().copied().find(|&field| field != argument)
    }

    pub(crate) fn requires_argument(&self, builder: &Builder<'description>, field: &str, argument: &str) -> bool {
        self.constraints(builder).any(|node| node.dependencies.get(field).is_some_and(|requirements| requirements.contains(argument)))
    }
}

struct Served<'shape, 'description> {
    key: usize,
    values: &'shape SchemaNode<'description>,
    tag: Option<&'description str>,
}

struct Mark<'shape, 'description> {
    field: &'description str,
    path: Option<Vec<Option<&'description str>>>,
    node: &'shape SchemaNode<'description>,
    crossed: Vec<&'shape BTreeMap<&'description str, Field<'description>>>,
}

#[derive(Clone, Copy)]
struct Scope<'shape, 'description> {
    shapes: &'shape BTreeMap<&'description str, SchemaNode<'description>>,
    kinds: &'shape BTreeMap<&'description str, (&'description str, &'description str)>,
}

impl<'shape, 'description> Scope<'shape, 'description> {
    fn build(
        self,
        node: &'shape SchemaNode<'description>,
        union: &'shape [SchemaNode<'description>],
        (name, shape, root): (&'description str, &'description str, bool),
        positional: &[&'description str],
    ) -> Result<(Builder<'description>, Vec<Served<'shape, 'description>>), DeclarationError> {
        let refused = |reason: String| DeclarationError { at: name.to_owned(), reason };
        let builder = |owner, form, made, keyed, attached| Builder { name, doc: node.doc, shape, owner, root, form, made, keyed, attached };
        if let SchemaType::Word(word) = node.shape {
            return Ok((builder(None, None, Made::Word(word), BTreeMap::new(), Vec::new()), Vec::new()));
        }
        let variant = !union.is_empty();
        let (tag, owner, record) = self.placed(node, variant).ok_or_else(|| refused("makes a shape that is neither a record nor a word".to_owned()))?;
        let tag = tag.map(|key| Tag { key, said: union.iter().find(|member| matches!(member.shape, SchemaType::Word(word) if word == key)).map(|member| (shape, member.doc)) });
        let arguments =
            positional.iter().map(|&wanted| record.get_key_value(wanted).map(|entry| (true, entry)).ok_or_else(|| refused(format!("takes `{wanted}` by position, and its shape holds no such field"))));
        let options = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| Ok((false, entry)));
        let fields = iter::chain(arguments, options).map(|entry| {
            let (argument, (&key, field)) = entry?;
            let kind = match (field.node.role.as_ref(), field.node.shape.named().and_then(|identity| self.kinds.get(identity))) {
                (Some(Annotation::Identity), Some(&(word, part))) => ParameterKind::Name { word, part },
                (Some(Annotation::Declarations), _) => self.declarations(&field.node).ok_or_else(|| refused(format!("`{key}` must accept one declaration or a list of named declarations")))?,
                (Some(Annotation::Version), _) => ParameterKind::Version,
                _ if argument => ParameterKind::Argument,
                _ => ParameterKind::Option,
            };
            Ok(Parameter { key, field: field.clone(), kind })
        });
        let made = Made::Record { tag, fields: fields.collect::<Result<_, DeclarationError>>()? };
        let marks = record.iter().flat_map(|(&key, field)| self.marks((Some(Vec::new()), Vec::new(), vec![owner.unwrap_or(shape)]), Some(key), &field.node, false)).collect::<Vec<_>>();
        let (served, runs): (Vec<_>, Vec<_>) = marks.iter().filter_map(|mark| mark.serve(record)).map(|(served, run, steps)| (served, (run, [steps]))).unzip();
        let form = variant.then(|| node.clone());
        let mut built = builder(owner.or_else(|| (!variant).then_some(shape)), form, made, grouped(runs), Vec::new());
        built.attached =
            built.naming().and_then(|naming| naming.entry.field.node.shape.named()).map_or_default(|identity| marks.iter().filter_map(|mark| self.attachment(shape, identity, mark)).collect());
        Ok((built, served))
    }

    fn declarations(self, node: &SchemaNode<'description>) -> Option<ParameterKind<'description>> {
        let (word, shape) = match &node.shape {
            SchemaType::List { item, .. } => {
                let shape = item.shape.named()?;
                let fields = self.shapes.get(shape)?.shape.record()?;
                let identity = fields.values().find(|field| matches!(field.node.role, Some(Annotation::Identity)))?;
                let &(word, _) = self.kinds.get(identity.node.shape.named()?)?;
                (word, shape)
            }
            SchemaType::Named { name, .. } => {
                let Some(Annotation::Builder { name: word, .. }) = self.shapes.get(name)?.role else { return None };
                (word, *name)
            }
            _ => return None,
        };
        Some(ParameterKind::Declarations { word, shape })
    }

    fn placed(self, node: &'shape SchemaNode<'description>, variant: bool) -> Option<(Option<&'description str>, Option<&'description str>, &'shape BTreeMap<&'description str, Field<'description>>)> {
        let fields = node.shape.record()?;
        let tagged = fields.first_key_value().filter(|_| variant && fields.len() == 1).and_then(|(&tag, field)| match &field.node.shape {
            SchemaType::Record(inner) => Some((Some(tag), None, inner)),
            SchemaType::Named { name, .. } => Some((Some(tag), Some(*name), self.shapes.get(name)?.shape.record()?)),
            _ => None,
        });
        Some(tagged.unwrap_or((None, None, fields)))
    }

    fn marks(
        self,
        (mut path, mut crossed, mut named): (Option<Vec<Option<&'description str>>>, Vec<&'shape BTreeMap<&'description str, Field<'description>>>, Vec<&'description str>),
        key: Option<&'description str>,
        node: &'shape SchemaNode<'description>,
        variant: bool,
    ) -> Vec<Mark<'shape, 'description>> {
        if matches!(node.role, Some(Annotation::Shared { .. })) {
            return Vec::new();
        }
        path.iter_mut().for_each(|steps| steps.extend(key.map(Some)));
        let marked = key.filter(|_| matches!(node.role, Some(Annotation::Key { .. } | Annotation::Attach { .. }))).map(|field| {
            let each = matches!((&node.role, &node.shape), (Some(Annotation::Key { .. }), SchemaType::Map(_))).then_some(None);
            Mark { field, path: path.as_ref().map(|path| iter::chain(path.iter().copied(), each).collect()), node, crossed: crossed.clone() }
        });
        crossed.extend(matches!(node.role, Some(Annotation::Builder { .. })).then(|| self.placed(node, variant)).flatten().map(|(_, _, record)| record));
        let inner = match &node.shape {
            SchemaType::Record(fields) => fields.iter().flat_map(|(&inner, field)| self.marks((path.clone(), crossed.clone(), named.clone()), Some(inner), &field.node, false)).collect(),
            SchemaType::Union(members) => members.iter().flat_map(|member| self.marks((path.clone(), crossed.clone(), named.clone()), None, member, true)).collect(),
            SchemaType::Named { name, .. } if !named.contains(name) => {
                named.push(name);
                self.shapes.get(name).map_or_default(|target| self.marks((path, crossed, named), None, target, false))
            }
            SchemaType::List { item, .. } => self.marks((None, crossed, named), None, item, false),
            SchemaType::Map(item) => {
                path.iter_mut().for_each(|steps| steps.push(None));
                self.marks((path, crossed, named), None, item, false)
            }
            _ => Vec::new(),
        };
        iter::chain(marked, inner).collect()
    }

    fn attachment(self, parent: &'description str, identity: &str, mark: &Mark<'_, 'description>) -> Option<Attach<'description>> {
        let Some(Annotation::Attach { reference, implied }) = mark.node.role else { return None };
        let held = self.shapes.get(reference)?.shape.record()?;
        let own = held.iter().find_map(|(&key, field)| (field.node.shape.named() == Some(identity)).then_some(key))?;
        let name = held.keys().copied().find(|&key| key != own)?;
        let alone = mark.crossed.is_empty() && mark.path.as_deref() == Some(&[Some(mark.field)]);
        alone.then_some(Attach { field: mark.field, parent, implied, shape: reference, row: mark.node.shape.map_value()?.shape.named()?, identity: own, name })
    }
}

impl<'shape, 'description> Mark<'shape, 'description> {
    fn serve(
        &self,
        fields: &'shape BTreeMap<&'description str, Field<'description>>,
    ) -> Option<(Served<'shape, 'description>, (&'description str, &'description str), Vec<Option<&'description str>>)> {
        let Some(Annotation::Key { field: by, tag }) = self.node.role else { return None };
        let values = |record: &'shape BTreeMap<&'description str, Field<'description>>| record.get(by)?.node.shape.map_value();
        let (above, steps) = self.path.as_deref().filter(|_| self.crossed.iter().all(|other| values(other).is_none()))?.split_first()?;
        Some((Served { key: self.node.key?, values: values(fields)?, tag }, ((*above)?, by), steps.to_vec()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn joined(builders: Vec<Builder<'_>>) -> Vec<Builder<'_>> {
    let mut joined = Vec::<Builder<'_>>::with_capacity(builders.len());
    for builder in builders {
        match joined.iter_mut().find(|held| held.name == builder.name) {
            None => joined.push(builder),
            Some(held) => {
                let word = if matches!(held.made, Made::Word(_)) { mem::replace(held, builder) } else { builder };
                if let Made::Record { tag: Some(tag), .. } = &mut held.made {
                    tag.said = Some((word.shape, word.doc));
                }
            }
        }
    }
    joined
}

pub(crate) fn lines<'node>(node: &'node SchemaNode<'_>) -> Vec<Cow<'node, str>> { node.doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
