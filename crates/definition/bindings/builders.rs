use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::Tokens;
use genco::lang::Lang;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use zirbana::schema::Annotation;

use crate::schema::{Field, Root, SchemaNode, SchemaType};
use crate::{python, typescript};

// --- [VALUES] --------------------------------------------------------------------------

const IDENTITY: &str = "id";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) files: fn(Site<'_, '_>) -> Vec<(PathBuf, String)>,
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

#[derive(Clone, Copy)]
pub(crate) struct Site<'read, 'description> {
    pub(crate) read: &'read Bindings<'description>,
    pub(crate) module: Option<&'description str>,
    pub(crate) package: &'read str,
    pub(crate) version: &'read str,
}

impl<'read, 'description> Site<'read, 'description> {
    pub(crate) fn builders(self) -> impl Iterator<Item = &'read Builder<'description>> { self.read.builders.iter().filter(move |built| built.module == self.module) }

    pub(crate) fn shapes(self) -> impl Iterator<Item = (&'description str, &'read SchemaNode<'description>)> {
        self.read.shapes.iter().map(|(&name, node)| (name, node)).filter(move |(name, _)| homed(name).0 == self.module)
    }

    pub(crate) fn children(self) -> impl Iterator<Item = Child<'description>> { self.read.children().filter(move |child| homed(child.row).0 == self.module) }
}

// --- [BUILDERS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum ParameterKind<'description> {
    Version,
    Name { kind: &'description str, part: &'description str },
    Declarations { shape: &'description str, single: bool },
    Argument,
    Option,
}

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) required: bool,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) kind: ParameterKind<'description>,
}

impl<'description> Parameter<'description> {
    pub(crate) const fn argument(&self) -> &'description str { if let ParameterKind::Name { part, .. } = self.kind { part } else { self.key } }
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) module: Option<&'description str>,
    pub(crate) name: String,
    pub(crate) doc: Option<&'description str>,
    pub(crate) shape: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) owner: Option<&'description str>,
    pub(crate) member: Option<SchemaNode<'description>>,
    pub(crate) parameters: Vec<Parameter<'description>>,
}

impl<'description> Builder<'description> {
    pub(crate) fn arguments(&self) -> impl Iterator<Item = &Parameter<'description>> {
        self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Name { .. } | ParameterKind::Argument))
    }

    pub(crate) fn options(&self) -> impl Iterator<Item = &Parameter<'description>> { self.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Option)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = (&'description str, &'description str, bool)> {
        self.parameters.iter().filter_map(|parameter| if let ParameterKind::Declarations { shape, single } = parameter.kind { Some((parameter.key, shape, single)) } else { None })
    }

    pub(crate) fn leading(&self) -> Option<&Parameter<'description>> { self.arguments().last().filter(|parameter| !parameter.required && parameter.node.shape == SchemaType::String) }

    fn naming(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let ParameterKind::Name { kind, .. } = parameter.kind { Some((parameter.key, kind)) } else { None })
    }

    pub(crate) fn shared(&self) -> Option<(&'description str, &'description str)> {
        self.parameters.iter().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.role { Some((parameter.key, kind)) } else { None })
    }
}

#[derive(Debug, Clone, Copy)]
struct Identity<'description> {
    kind: &'description str,
    part: &'description str,
    doc: Option<&'description str>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Child<'description> {
    pub(crate) kind: &'description str,
    pub(crate) implied: &'description str,
    pub(crate) field: &'description str,
    pub(crate) row: &'description str,
    #[serde(skip)]
    pub(crate) parent: &'description str,
    pub(crate) builder: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Conversion<'description> {
    Children(Child<'description>),
    Linked { tag: &'description str, shape: &'description str, child: Child<'description> },
    Sole(Child<'description>),
    Copied { tag: &'description str, dropped: Vec<&'description str> },
}

#[skip_serializing_none]
#[derive(Debug, Serialize)]
struct Call<'description> {
    builder: String,
    kind: Cow<'description, str>,
    tag: Option<&'description str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<&'description str>,
    leading: Option<&'description str>,
    identity: Option<(&'description str, &'description str)>,
    shared: Option<(&'description str, &'description str)>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    constants: BTreeMap<&'description str, &'description str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    declarations: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    converted: BTreeMap<&'description str, Conversion<'description>>,
}

// --- [COMPILED_SCHEMA]

#[derive(Debug)]
pub struct Bindings<'description> {
    shapes: BTreeMap<&'description str, SchemaNode<'description>>,
    builders: Vec<Builder<'description>>,
    kinds: BTreeMap<&'description str, Identity<'description>>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let refused = |at: &str, reason: &str| DeclarationError { at: at.to_owned(), reason: reason.to_owned() };
        let read = serde_path_to_error::deserialize(schema.as_value());
        let Root { title, mut shapes, node: root } = read.map_err(|source| NEVec::new(refused(&source.path().to_string(), &source.inner().to_string())))?;
        shapes.insert(title, root);
        let absent = shapes.values().flat_map(SchemaNode::nested).filter_map(|node| node.shape.named()).filter(|name| !shapes.contains_key(name)).unique();
        NEVec::try_from_vec(absent.map(|name| refused(name, "is named by no definition")).collect()).map_or(Ok(()), Err)?;
        let kinds = shapes.extract_if(.., |_, node| matches!(node.role, Some(Annotation::Kind { .. })));
        let kinds = kinds.filter_map(|(name, node)| if let Some(Annotation::Kind { word, part }) = node.role { Some((name, Identity { kind: word, part, doc: node.doc })) } else { None }).collect();
        let variants = shapes.iter().flat_map(|(&shape, node)| iter::once((shape, node, false)).chain(node.members().iter().map(move |member| (shape, member, true))));
        let built = variants.filter_map(|(shape, node, variant)| {
            let positional = node.positional()?;
            Some(build(&shapes, &kinds, shape, node, variant, positional).ok_or_else(|| refused(shape, "makes a shape that is not a record")))
        });
        let (builders, unbuilt): (Vec<_>, Vec<_>) = built.partition_result();
        NEVec::try_from_vec(unbuilt).map_or(Ok(()), Err)?;
        Ok(Self { shapes, builders, kinds })
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> Vec<Artifact> {
        let modules = self.modules().into_iter().flat_map(|module| (language.files)(Site { read: self, module, package, version }));
        modules.map(|(path, source)| Artifact { path, source: [language.header, &source].concat() }).collect()
    }

    pub(crate) fn modules(&self) -> BTreeSet<Option<&'description str>> { self.shapes.keys().map(|name| homed(name).0).chain(self.builders.iter().map(|built| built.module)).collect() }

    pub(crate) fn builders(&self) -> impl Iterator<Item = &Builder<'description>> { self.builders.iter() }

    pub(crate) fn maker(&self, node: &SchemaNode<'_>) -> Option<&Builder<'description>> {
        let (home, name) = match (&node.shape, &node.name) {
            (SchemaType::Named(shape), _) => Some((*shape, *shape)),
            (SchemaType::Record(_), Some((home, name))) => Some((*home, name.as_str())),
            _ => None,
        }?;
        self.builders.iter().find(|built| built.shape == home && built.member.as_ref().map_or(built.shape == name, |member| variant(built.shape, member) == name))
    }

    pub(crate) fn shape(&self, name: &str) -> Option<&SchemaNode<'description>> { self.shapes.get(name) }

    pub(crate) fn children(&self) -> impl Iterator<Item = Child<'description>> {
        self.builders.iter().flat_map(|built| {
            built.parameters.iter().filter_map(|parameter| match (&parameter.node.role, &parameter.node.shape) {
                (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) =>
                    Some(Child { kind, implied, field: parameter.key, row: item.shape.named()?, parent: built.shape, builder: built.name.clone() }),
                _ => None,
            })
        })
    }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.children().find(|child| child.kind == kind) }

    fn targets(&self, kind: &str) -> Vec<SchemaNode<'description>> {
        let own = self.builders.iter().find(|built| built.shared().is_some_and(|(_, held)| held == kind) || built.tag.is_none() && built.naming().is_some_and(|(_, held)| held == kind));
        let child = self.child(kind).into_iter().flat_map(|child| [SchemaType::Named(child.parent), SchemaType::Handle(child.row)]);
        own.map(|built| self.returned(built)).into_iter().chain(child.map(SchemaNode::bare)).collect()
    }

    pub(crate) fn copied(&self, node: &SchemaNode<'description>) -> Option<&Builder<'description>> { if let Some(Annotation::Copied(tag)) = node.role { self.tagged(tag) } else { None } }

    fn tagged(&self, tag: &str) -> Option<&Builder<'description>> { self.builders.iter().find(|built| built.tag == Some(tag)) }

    pub(crate) fn typed(&self, node: &SchemaNode<'description>, home: &'description str, name: &str) -> SchemaNode<'description> {
        let held = |item: &SchemaNode<'description>, suffix: &str| self.typed(item, home, &format!("{name}{suffix}"));
        match (&node.role, &node.shape) {
            (Some(Annotation::Reference(kinds)), shape) => {
                let targets = SchemaNode::union(kinds.iter().flat_map(|kind| self.targets(kind)));
                if let &SchemaType::List { non_empty, .. } = shape { SchemaNode::bare(SchemaType::List { item: targets.into(), non_empty }) } else { targets }
            }
            (Some(Annotation::Key(tag)), _) => SchemaNode::union(iter::once(SchemaNode::bare(SchemaType::String)).chain(self.tagged(tag).map(|built| self.returned(built)))),
            (Some(Annotation::Children { .. }), SchemaType::Map(item)) if let Some(row) = item.shape.named() => SchemaNode::bare(SchemaType::Map(SchemaNode::bare(SchemaType::Handle(row)).into())),
            (_, SchemaType::Named(shape)) if let Some(identity) = self.kinds.get(shape) => SchemaNode::union(self.targets(identity.kind)),
            (_, SchemaType::List { item, non_empty }) => SchemaNode::bare(SchemaType::List { item: held(item, "Item").into(), non_empty: *non_empty }),
            (_, SchemaType::Map(item)) => {
                let linked = if let Some(Conversion::Linked { child, .. }) = self.conversion(node, &[]) { self.targets(child.kind) } else { Vec::new() };
                SchemaNode::bare(SchemaType::Map(SchemaNode::union(iter::once(held(item, "Value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
                let fields = fields.iter().map(|(&key, field)| {
                    let inner = if payload { format!("{name}Fields") } else { suffixed(name, [key]) };
                    let typed = match field.node.shape.named().filter(|_| key == IDENTITY).and_then(|shape| self.kinds.get(shape)) {
                        Some(&Identity { kind, doc, .. }) => SchemaNode { doc, ..SchemaNode::bare(SchemaType::Identifier(kind)) },
                        None => SchemaNode { doc: field.node.doc, ..self.typed(&field.node, home, &inner) },
                    };
                    (key, Field { required: field.required, node: typed })
                });
                SchemaNode { doc: node.doc, name: Some((home, name.to_owned())), ..SchemaNode::bare(SchemaType::Record(fields.collect())) }
            }
            (_, SchemaType::Union(members)) => SchemaNode::union(members.iter().map(|member| self.typed(member, home, &variant(name, member)))),
            (_, shape) => SchemaNode::bare(shape.clone()),
        }
    }

    pub(crate) fn returned(&self, built: &Builder<'description>) -> SchemaNode<'description> {
        built.member.as_ref().map_or(SchemaNode::bare(SchemaType::Named(built.shape)), |member| self.typed(member, built.shape, &variant(built.shape, member)))
    }

    pub(crate) fn accepted(&self, built: &Builder<'description>, parameter: &Parameter<'description>) -> SchemaNode<'description> {
        match (&parameter.node.role, &parameter.node.shape) {
            _ if let Some(source) = self.copied(&parameter.node) => self.returned(source),
            (Some(Annotation::Children { .. }), shape) => SchemaNode::bare(shape.clone()),
            _ => {
                let inline = || built.member.as_ref().map(|member| format!("{}Fields", variant(built.shape, member)));
                let owner = built.owner.map(str::to_owned).or_else(inline).unwrap_or_else(|| built.shape.to_owned());
                self.typed(&parameter.node, built.shape, &suffixed(&owner, [parameter.key]))
            }
        }
    }

    pub(crate) fn conversion(&self, node: &SchemaNode<'description>, beside: &[Parameter<'description>]) -> Option<Conversion<'description>> {
        let referred = |target: &SchemaNode<'description>| match &target.role {
            Some(Annotation::Reference(kinds)) if !matches!(target.shape, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        };
        match (&node.role, &node.shape) {
            (&Some(Annotation::Children { kind, .. }), _) => self.child(kind).map(Conversion::Children),
            (&Some(Annotation::Copied(tag)), SchemaType::Named(copied)) => {
                let kept = self.shapes.get(copied)?.shape.record()?;
                Some(Conversion::Copied { tag, dropped: beside.iter().map(|parameter| parameter.key).filter(|key| kept.contains_key(key)).collect() })
            }
            (_, SchemaType::Map(item)) => {
                let shape = item.shape.named()?;
                self.shapes.get(shape)?.members().iter().filter(|member| member.role.is_none()).find_map(|member| {
                    let (&tag, field) = member.shape.record()?.first_key_value()?;
                    let child = referred(self.shapes.get(field.node.shape.named()?)?)?;
                    Some(Conversion::Linked { tag, shape, child })
                })
            }
            _ => iter::chain([node], node.members()).find_map(referred).map(Conversion::Sole),
        }
    }

    #[expect(clippy::expect_used, reason = "A call holds text alone, which JSON writes")]
    pub(crate) fn call(Site { read, version, .. }: Site<'_, 'description>, built: &Builder<'description>) -> String {
        let leading = built.leading().map(|parameter| parameter.key);
        let kinds = built.declarations().map(|(field, shape, single)| (named(shape), if single { json!(field) } else { json!([field]) }));
        let call = Call {
            builder: built.module.into_iter().chain([built.name.as_str()]).join("."),
            kind: if built.member.is_some() { built.shape.into() } else { built.name.clone().into() },
            tag: built.tag,
            arguments: built.arguments().map(|parameter| parameter.key).filter(|key| leading != Some(*key)).collect(),
            leading,
            identity: built.naming(),
            shared: built.shared(),
            constants: built.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Version)).map(|parameter| (parameter.key, version)).collect(),
            declarations: kinds.collect(),
            converted: built.parameters.iter().filter_map(|parameter| Some((parameter.key, read.conversion(&parameter.node, &built.parameters)?))).collect(),
        };
        serde_json::to_string(&call).expect("a call JSON writes")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn build<'description>(
    shapes: &BTreeMap<&'description str, SchemaNode<'description>>,
    kinds: &BTreeMap<&'description str, Identity<'description>>,
    shape: &'description str,
    node: &SchemaNode<'description>,
    variant: bool,
    positional: &[&'description str],
) -> Option<Builder<'description>> {
    let tagged = node.tagged().filter(|_| variant).and_then(|(tag, payload)| {
        let owner = payload.shape.named();
        let payload = owner.map_or(Some(payload), |name| shapes.get(name)).filter(|payload| payload.shape.record().is_some())?;
        Some((tag, owner, payload))
    });
    let (tag, owner, payload) = tagged.map_or((None, (!variant).then_some(shape), node), |(tag, owner, payload)| (Some(tag), owner, payload));
    let record = payload.shape.record()?;
    let declared = |held: &SchemaNode<'description>| {
        let (item, single) = if let SchemaType::List { item, .. } = &held.shape { (&**item, false) } else { (held, true) };
        item.shape.named().filter(|name| shapes.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, single))
    };
    let alone = |name: &str| record.values().filter_map(|field| declared(&field.node)).filter(|(target, _)| *target == name).count() == 1;
    let stated = positional.iter().filter_map(|field| record.get_key_value(field)).map(|entry| (true, entry));
    let rest = record.iter().filter(|(field, _)| !positional.contains(field)).map(|entry| (false, entry));
    let parameters = stated.chain(rest).map(|(positioned, (&key, Field { required, node: field }))| {
        let identity = field.shape.named().filter(|_| key == IDENTITY).and_then(|name| kinds.get(name));
        let kind = match (identity, declared(field)) {
            (Some(&Identity { kind, part, .. }), _) => ParameterKind::Name { kind, part },
            _ if positioned => ParameterKind::Argument,
            (_, Some((target, single))) if alone(target) => ParameterKind::Declarations { shape: target, single },
            _ if field.role == Some(Annotation::Version) => ParameterKind::Version,
            _ => ParameterKind::Option,
        };
        Parameter { key, required: *required, node: SchemaNode { doc: field.doc.or_else(|| identity?.doc), ..field.clone() }, kind }
    });
    let source = tag.unwrap_or(shape);
    Some(Builder { module: homed(source).0, name: named(source), doc: node.doc.or(payload.doc), shape, tag, owner, member: variant.then(|| node.clone()), parameters: parameters.collect() })
}

pub(crate) fn homed(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

fn named(source: &str) -> String { AsLowerCamelCase(homed(source).1).to_string() }

fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String { iter::once(name.to_owned()).chain(words.into_iter().map(|word| AsUpperCamelCase(word).to_string())).collect() }

fn variant(name: &str, member: &SchemaNode<'_>) -> String { suffixed(name, member.shape.record().into_iter().flatten().filter(|(_, field)| field.required).map(|(key, _)| key)) }

pub(crate) fn lines(doc: Option<&str>) -> Vec<Cow<'_, str>> { doc.into_iter().flat_map(str::lines).map(Cow::Borrowed).collect() }

pub(crate) fn identifier(name: &str) -> bool { !name.is_empty() && name.bytes().enumerate().all(|position| matches!(position, (_, b'_' | b'$' | b'a'..=b'z' | b'A'..=b'Z') | (1.., b'0'..=b'9'))) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
