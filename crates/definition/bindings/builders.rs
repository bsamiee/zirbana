use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use heck::AsUpperCamelCase;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use zirbana::errors::grouped;
use zirbana::schema::Annotation;

use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) file: for<'read, 'description> fn(Site<'read, 'description>, &'read [Builder<'description>]) -> (PathBuf, String),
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

impl DeclarationError {
    fn new(at: impl Into<String>, reason: impl Into<String>) -> Self { Self { at: at.into(), reason: reason.into() } }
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

#[derive(Clone, Copy)]
pub(crate) struct Site<'read, 'description> {
    pub(crate) read: &'read Bindings<'description>,
    pub(crate) module: &'read Module<'description>,
    pub(crate) version: &'read str,
}

// --- [BUILDERS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Version,
    Name { kind: &'description str, part: &'description str },
    Declarations { builder: &'description str, shape: &'description str, single: bool },
    Argument,
    Option,
}

#[derive(Debug, Clone)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) required: bool,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) kind: ParameterKind<'description>,
}

#[derive(Debug, Clone)]
pub(crate) struct Form<'description> {
    pub(crate) doc: Option<&'description str>,
    pub(crate) owner: Option<&'description str>,
    pub(crate) member: Option<SchemaNode<'description>>,
    pub(crate) parameters: Vec<Parameter<'description>>,
}

impl<'description> Form<'description> {
    pub(crate) fn arguments(&self) -> impl Iterator<Item = &Parameter<'description>> {
        self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &Parameter<'description>> { self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Option)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'description str, &'description str, &'description str, bool)> {
        self.parameters.iter().filter_map(|parameter| match parameter.kind {
            ParameterKind::Declarations { builder, shape, single } => Some((parameter.key, builder, shape, single)),
            _ => None,
        })
    }

    pub(crate) fn naming(&self) -> Option<(&'description str, &'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let ParameterKind::Name { kind, part } = parameter.kind { Some((parameter.key, kind, part)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.role { Some((parameter.key, kind)) } else { None })
    }
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) name: &'description str,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) forms: NEVec<Form<'description>>,
}

impl<'description> Builder<'description> {
    pub(crate) fn leading(&self) -> Option<&'description str> { self.forms.first().arguments().last().filter(|_| self.forms.len().get() > 1).map(|parameter| parameter.key) }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct Child<'description> {
    pub(crate) kind: &'description str,
    pub(crate) implied: &'description str,
    pub(crate) field: &'description str,
    pub(crate) row: &'description str,
    #[serde(skip)]
    pub(crate) parent: &'description str,
    pub(crate) builder: &'description str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Conversion<'description> {
    Children(Child<'description>),
    Linked { tag: &'description str, shape: &'description str, child: Child<'description> },
    Sole(Child<'description>),
    Copied { tag: &'description str, dropped: &'description str },
}

#[skip_serializing_none]
#[derive(Debug, Serialize)]
struct Call<'description> {
    builder: String,
    kind: &'description str,
    tag: Option<&'description str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<&'description str>,
    leading: Option<&'description str>,
    identity: Option<(&'description str, &'description str)>,
    shared: Option<(&'description str, &'description str)>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    constants: BTreeMap<&'description str, &'description str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    declarations: BTreeMap<&'description str, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    converted: BTreeMap<&'description str, Conversion<'description>>,
}

// --- [COMPILED_SCHEMA]

#[derive(Debug)]
pub struct Bindings<'description> {
    pub(crate) shapes: BTreeMap<&'description str, (Module<'description>, SchemaNode<'description>)>,
    pub(crate) modules: BTreeMap<Module<'description>, Vec<Builder<'description>>>,
    kinds: BTreeMap<&'description str, &'description str>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let read = serde_path_to_error::deserialize(schema.as_value());
        let Root { title, mut shapes, node: root } = read.map_err(|source| NEVec::new(DeclarationError::new(source.path().to_string(), source.into_inner().to_string())))?;
        shapes.insert(title, root);
        let absent = shapes.values().flat_map(SchemaNode::nested).filter_map(|node| node.shape.named()).filter(|name| !shapes.contains_key(name)).unique();
        NEVec::try_from_vec(absent.map(|name| DeclarationError::new(name, "is named by no definition")).collect()).map_or(Ok(()), Err)?;
        let shapes = shapes.iter().map(|(&name, node)| (name, split(node, &shapes))).collect::<BTreeMap<_, _>>();
        let kinds = shapes.iter().filter_map(|(&name, node)| if let Some(Annotation::Kind { word, part }) = node.role { Some((name, (word, part))) } else { None }).collect();
        let variants = shapes.iter().flat_map(|(&shape, node)| iter::chain([node], node.members()).map(move |member| (shape, member)));
        let (built, refused): (Vec<_>, Vec<_>) = variants.filter_map(|variant| build(&shapes, &kinds, variant).transpose()).partition_result();
        NEVec::try_from_vec(refused).map_or(Ok(()), Err)?;
        let homes = homes(&shapes, title);
        let modules = built.into_iter().fold(BTreeMap::<_, Vec<Builder<'_>>>::new(), |mut modules, (module, builder)| {
            let held = modules.entry(module).or_default();
            match held.iter_mut().find(|held| held.name == builder.name) {
                Some(first) => first.forms.extend(builder.forms),
                None => held.push(builder),
            }
            modules
        });
        let shapes = shapes.into_iter().filter(|(name, _)| !kinds.contains_key(name)).filter_map(|(name, node)| Some((name, (homes.get(name)?.clone(), node)))).collect();
        Ok(Self { shapes, modules, kinds: kinds.into_iter().map(|(name, (kind, _))| (name, kind)).collect() })
    }

    #[must_use]
    pub fn render(&self, language: Language, version: &str) -> Vec<Artifact> {
        let files = self.modules.iter().map(|(module, builders)| (language.file)(Site { read: self, module, version }, builders));
        files.map(|(path, source)| Artifact { path, source: [language.header, &source].concat() }).collect()
    }

    pub(crate) fn home(&self, shape: &str) -> Option<&Module<'description>> { self.shapes.get(shape).map(|(home, _)| home) }

    pub(crate) fn builders(&self) -> impl Iterator<Item = (&Module<'description>, &Builder<'description>)> {
        self.modules.iter().flat_map(|(module, builders)| builders.iter().map(move |builder| (module, builder)))
    }

    pub(crate) fn children(&self) -> impl Iterator<Item = Child<'description>> {
        self.builders().flat_map(|(_, builder)| {
            builder.forms.first().parameters.iter().filter_map(|parameter| match (&parameter.node.role, &parameter.node.shape) {
                (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) =>
                    Some(Child { kind, implied, field: parameter.key, row: item.shape.named()?, parent: builder.shape, builder: builder.name }),
                _ => None,
            })
        })
    }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.children().find(|child| child.kind == kind) }

    fn targets(&self, kind: &str) -> Vec<SchemaNode<'description>> {
        let own = self.builders().find_map(|(_, builder)| {
            let named = builder.tag.is_none() && builder.forms.first().naming().is_some_and(|(_, held, _)| held == kind);
            let shared = || builder.forms.iter().find(|form| form.shared().is_some_and(|(_, held)| held == kind)).map(|form| self.returned(builder, form));
            named.then(|| SchemaNode::bare(SchemaType::Named(builder.shape))).or_else(shared)
        });
        let child = self.child(kind).into_iter().flat_map(|child| [SchemaType::Named(child.parent), SchemaType::Handle(child.row)]);
        own.into_iter().chain(child.map(SchemaNode::bare)).collect()
    }

    fn tagged(&self, tag: &str) -> Option<&Builder<'description>> { self.builders().map(|(_, builder)| builder).find(|builder| builder.tag == Some(tag)) }

    pub(crate) fn typed(&self, node: &SchemaNode<'description>, home: &'description str, name: &str) -> SchemaNode<'description> {
        let held = |item: &SchemaNode<'description>, suffix: &str| self.typed(item, home, &format!("{name}{suffix}"));
        match (&node.role, &node.shape) {
            (Some(Annotation::Reference(kinds)), shape) => {
                let targets = SchemaNode::union(kinds.iter().flat_map(|kind| self.targets(kind)));
                if let &SchemaType::List { non_empty, .. } = shape { SchemaNode::bare(SchemaType::List { item: targets.into(), non_empty }) } else { targets }
            }
            (Some(Annotation::Key(tag)), _) => SchemaNode::union(iter::once(SchemaNode::bare(SchemaType::String)).chain(self.tagged(tag).map(|built| self.returned(built, built.forms.first())))),
            (Some(Annotation::Children { .. }), SchemaType::Map(item)) if let Some(row) = item.shape.named() => SchemaNode::bare(SchemaType::Map(SchemaNode::bare(SchemaType::Handle(row)).into())),
            (role, SchemaType::Named(shape)) if let Some(kind) = self.kinds.get(shape) => match if *role == Some(Annotation::Identity) { Vec::new() } else { self.targets(kind) } {
                targets if targets.is_empty() => SchemaNode::bare(SchemaType::Identifier(kind)),
                targets => SchemaNode::union(targets),
            },
            (_, SchemaType::List { item, non_empty }) => SchemaNode::bare(SchemaType::List { item: held(item, "Item").into(), non_empty: *non_empty }),
            (_, SchemaType::Map(item)) => {
                let linked = if let Some(Conversion::Linked { child, .. }) = self.conversion(node) { self.targets(child.kind) } else { Vec::new() };
                SchemaNode::bare(SchemaType::Map(SchemaNode::union(iter::once(held(item, "Value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
                let fields = fields.iter().map(|(&key, field)| {
                    let inner = if payload { format!("{name}Fields") } else { suffixed(name, [key]) };
                    (key, Field { required: field.required, node: SchemaNode { doc: field.node.doc, ..self.typed(&field.node, home, &inner) } })
                });
                SchemaNode { doc: node.doc, name: Some((home, name.to_owned())), ..SchemaNode::bare(SchemaType::Record(fields.collect())) }
            }
            (_, SchemaType::Union(members)) => SchemaNode::union(members.iter().map(|member| self.typed(member, home, &variant(name, member, members)))),
            (_, shape) => SchemaNode::bare(shape.clone()),
        }
    }

    pub(crate) fn returned(&self, built: &Builder<'description>, form: &Form<'description>) -> SchemaNode<'description> {
        form.member.as_ref().map_or(SchemaNode::bare(SchemaType::Named(built.shape)), |member| self.typed(member, built.shape, &self.variant(built, member)))
    }

    pub(crate) fn accepted(&self, built: &Builder<'description>, form: &Form<'description>, parameter: &Parameter<'description>) -> SchemaNode<'description> {
        match (&parameter.node.role, &parameter.node.shape) {
            (Some(Annotation::Copied(tag)), _) if let Some(source) = self.tagged(tag) => self.returned(source, source.forms.first()),
            (Some(Annotation::Children { .. }), shape) => SchemaNode::bare(shape.clone()),
            _ => {
                let owner = form.owner.map_or_else(|| form.member.as_ref().map_or_else(|| built.shape.to_owned(), |member| format!("{}Fields", self.variant(built, member))), str::to_owned);
                self.typed(&parameter.node, built.shape, &suffixed(&owner, [parameter.key]))
            }
        }
    }

    fn variant(&self, built: &Builder<'description>, member: &SchemaNode<'description>) -> String { variant(built.shape, member, self.shapes.get(built.shape).map_or(&[], |(_, node)| node.members())) }

    fn conversion(&self, node: &SchemaNode<'description>) -> Option<Conversion<'description>> {
        let referred = |target: &SchemaNode<'description>| match &target.role {
            Some(Annotation::Reference(kinds)) if !matches!(target.shape, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        };
        match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, .. }), _) => self.child(kind).map(Conversion::Children),
            (&Some(Annotation::Copied(tag)), SchemaType::Named(copied)) => {
                let kept = self.shapes.get(copied)?.1.shape.record()?;
                let source = self.tagged(tag)?.forms.first();
                source.parameters.iter().map(|parameter| parameter.key).find(|key| !kept.contains_key(key)).map(|dropped| Conversion::Copied { tag, dropped })
            }
            (_, SchemaType::Map(item)) => {
                let shape = item.shape.named()?;
                self.shapes.get(shape)?.1.members().iter().filter(|member| member.role.is_none()).find_map(|member| {
                    let (&tag, field) = member.shape.record()?.first_key_value()?;
                    let child = referred(&self.shapes.get(field.node.shape.named()?)?.1)?;
                    Some(Conversion::Linked { tag, shape, child })
                })
            }
            _ => iter::chain([node], node.members()).find_map(referred).map(Conversion::Sole),
        }
    }

    #[expect(clippy::expect_used, reason = "A call holds text alone, which JSON writes")]
    pub(crate) fn call(Site { read, module, version }: Site<'_, 'description>, built: &Builder<'description>) -> String {
        let form = built.forms.first();
        let leading = built.leading();
        let call = Call {
            builder: module.provider().into_iter().chain([built.name]).join("."),
            kind: if form.member.is_some() { built.shape } else { built.name },
            tag: built.tag,
            arguments: form.arguments().map(|parameter| parameter.key).filter(|key| leading != Some(*key)).collect(),
            leading,
            identity: form.naming().map(|(field, kind, _)| (field, kind)),
            shared: form.shared(),
            constants: form.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Version)).map(|parameter| (parameter.key, version)).collect(),
            declarations: form.declarations().map(|(field, builder, _, single)| (builder, if single { json!(field) } else { json!([field]) })).collect(),
            converted: form.parameters.iter().filter_map(|parameter| Some((parameter.key, read.conversion(&parameter.node)?))).collect(),
        };
        serde_json::to_string(&call).expect("a call JSON writes")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split<'description>(node: &SchemaNode<'description>, shapes: &BTreeMap<&'description str, SchemaNode<'description>>) -> SchemaNode<'description> {
    let records = |payload: &SchemaNode<'description>| {
        let members = shapes.get(payload.shape.named()?)?.members();
        members.iter().all(|member| member.shape.named().and_then(|name| shapes.get(name)).is_some_and(|shape| shape.shape.record().is_some())).then_some(members).filter(|members| !members.is_empty())
    };
    let members = node.members().iter().flat_map(|member| {
        let parts = member.tagged().and_then(|(tag, payload)| Some((tag, records(payload)?)));
        parts.map_or_else(
            || vec![member.clone()],
            |(tag, parts)| parts.iter().map(|part| SchemaNode { shape: SchemaType::Record([(tag, Field { required: true, node: part.clone() })].into()), ..member.clone() }).collect(),
        )
    });
    match &node.shape {
        SchemaType::Union(_) => SchemaNode { shape: SchemaType::Union(members.collect()), ..node.clone() },
        _ => node.clone(),
    }
}

fn build<'read, 'description>(
    shapes: &'read BTreeMap<&'description str, SchemaNode<'description>>,
    kinds: &BTreeMap<&'description str, (&'description str, &'description str)>,
    (shape, member): (&'description str, &'read SchemaNode<'description>),
) -> Result<Option<(Module<'description>, Builder<'description>)>, DeclarationError> {
    let Some(Annotation::Builder { name, module, positional }) = &member.role else { return Ok(None) };
    let refused = |reason: String| DeclarationError::new(*name, reason);
    let resolved = |node: &'read SchemaNode<'description>| node.shape.named().map_or(Some((None, node)), |named| shapes.get(named).map(|held| (Some(named), held)));
    let variant = shapes.get(shape).is_some_and(|whole| whole != member);
    let tagged = member.tagged().filter(|_| variant).and_then(|(tag, payload)| resolved(payload).filter(|(_, payload)| payload.shape.record().is_some()).map(|payload| (tag, payload)));
    let (owner, payload) = tagged.map_or(((!variant).then_some(shape), member), |(_, held)| held);
    let record = payload.shape.record().ok_or_else(|| refused("makes a shape that is not a record".to_owned()))?;
    let arguments = positional.iter().filter_map(|field| record.get_key_value(field)).map(|entry| (true, entry));
    let rest = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| (false, entry));
    let parameters = iter::chain(arguments, rest).map(|(positioned, (&key, field))| {
        let kind = match (&field.node.role, field.node.shape.named().and_then(|identity| kinds.get(identity))) {
            (Some(Annotation::Identity), Some(&(kind, part))) => ParameterKind::Name { kind, part },
            (Some(Annotation::Declarations), _) => declarations(shapes, &field.node).ok_or_else(|| refused(format!("`{key}` holds neither one declaration nor a list of them")))?,
            (Some(Annotation::Version), _) => ParameterKind::Version,
            _ if positioned => ParameterKind::Argument,
            _ => ParameterKind::Option,
        };
        Ok(Parameter { key, required: field.required, node: field.node.clone(), kind })
    });
    let form = Form { doc: payload.doc, owner, member: variant.then(|| member.clone()), parameters: parameters.collect::<Result<_, DeclarationError>>()? };
    let last = form.arguments().last().filter(|parameter| !parameter.required && parameter.node.shape == SchemaType::String).map(|parameter| parameter.key);
    let forms = match last {
        None => NEVec::new(form),
        Some(key) => {
            let named = form.parameters.iter().cloned().map(|parameter| Parameter { required: parameter.required || parameter.key == key, ..parameter }).collect();
            let unnamed = form.parameters.iter().filter(|parameter| parameter.key != key).cloned().collect();
            NEVec::from((Form { parameters: named, ..form.clone() }, vec![Form { parameters: unnamed, ..form }]))
        }
    };
    let builder = Builder { name, doc: member.doc.or(payload.doc), shape, tag: tagged.map(|(tag, _)| tag), forms };
    Ok(Some((Module::from(*module), builder)))
}

fn declarations<'description>(shapes: &BTreeMap<&'description str, SchemaNode<'description>>, node: &SchemaNode<'description>) -> Option<ParameterKind<'description>> {
    let (shape, single) = match &node.shape {
        SchemaType::List { item, .. } => (item.shape.named()?, false),
        shape => (shape.named()?, true),
    };
    let Some(Annotation::Builder { name: builder, .. }) = shapes.get(shape)?.role else { return None };
    Some(ParameterKind::Declarations { builder, shape, single })
}

fn homes<'description>(shapes: &BTreeMap<&'description str, SchemaNode<'description>>, root: &'description str) -> BTreeMap<&'description str, Module<'description>> {
    let built = |node: &SchemaNode<'description>| if let Some(Annotation::Builder { module, .. }) = node.role { Some(Module::from(module)) } else { None };
    let mentions = shapes.iter().flat_map(|(&name, node)| {
        let parts = if node.members().is_empty() { vec![node] } else { node.members().iter().collect() };
        parts.into_iter().flat_map(move |part| part.nested().filter_map(|inner| inner.shape.named()).map(move |held| (held, (name, built(part)))))
    });
    let mentions = mentions.collect::<Vec<_>>();
    let stated = shapes.iter().filter_map(|(&name, node)| Some((name, [built(node)?])));
    let direct = mentions.iter().filter_map(|(held, (_, module))| Some((*held, [module.clone()?])));
    let spread = |found: &BTreeMap<&'description str, BTreeSet<Module<'description>>>| {
        let reached = mentions.iter().filter(|(_, (_, module))| module.is_none()).filter_map(|(held, (name, _))| Some((*held, found.get(name)?.clone())));
        let next = grouped::<_, _, BTreeSet<_>>(iter::chain(found.iter().map(|(&name, modules)| (name, modules.clone())), reached));
        (next != *found).then_some(next)
    };
    let found = iter::successors(Some(grouped::<_, _, BTreeSet<_>>(iter::chain(stated, direct))), spread).last().unwrap_or_default();
    let shared = found.get(root).and_then(BTreeSet::first).cloned();
    let home = |name: &str| found.get(name).filter(|modules| modules.len() == 1).and_then(BTreeSet::first).cloned().or_else(|| shared.clone());
    shapes.keys().filter_map(|&name| Some((name, home(name)?))).collect()
}

fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String { iter::once(name.to_owned()).chain(words.into_iter().map(|word| AsUpperCamelCase(word).to_string())).collect() }

fn variant(name: &str, member: &SchemaNode<'_>, members: &[SchemaNode<'_>]) -> String {
    let Some(fields) = member.shape.record() else { return name.to_owned() };
    let twin = |(tag, payload): (&str, &SchemaNode<'_>)| {
        let shared = members.iter().filter_map(SchemaNode::tagged).filter(|(held, _)| *held == tag).count() > 1;
        payload.shape.named().filter(|_| shared).map(|payload| format!("{name}{payload}"))
    };
    member.tagged().and_then(twin).unwrap_or_else(|| suffixed(name, fields.iter().filter(|(_, field)| field.required).map(|(key, _)| key)))
}

pub(crate) fn lines(doc: Option<&str>) -> Vec<Cow<'_, str>> { doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
