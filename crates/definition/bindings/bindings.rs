use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::{Tokens, lang::Lang};
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana::schema::Annotation;

use crate::schema::{SchemaDocument, SchemaNode, SchemaType};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub header: &'static str,
    pub(crate) name: &'static str,
    pub(crate) identifier: fn(&str) -> String,
    pub(crate) options: Option<&'static str>,
    pub(crate) files: fn(RenderContext<'_, '_>) -> Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{at}` {reason}")]
pub struct DeclarationError {
    pub at: String,
    pub reason: String,
}

impl DeclarationError {
    fn new(at: &str, reason: String) -> Self { Self { at: at.to_owned(), reason } }
}

// --- [MODULE_RENDERING]

#[derive(Clone, Copy)]
pub(crate) struct RenderContext<'bindings, 'description> {
    pub(crate) bindings: &'bindings Bindings<'description>,
    pub(crate) module: Option<&'description str>,
    pub(crate) package: &'bindings str,
    pub(crate) version: &'bindings str,
}

impl<'bindings, 'description> RenderContext<'bindings, 'description> {
    pub(crate) fn builders(self) -> impl Iterator<Item = &'bindings Builder<'description>> { self.bindings.builders.iter().filter(move |built| built.module == self.module) }

    pub(crate) fn children(self) -> impl Iterator<Item = Child<'description>> {
        self.bindings.children().map(|(_, child)| child).filter(move |child| split_qualified(child.definition).0 == self.module)
    }
}

// --- [BUILDERS]

#[derive(Debug)]
pub(crate) struct Parameter<'description> {
    pub(crate) key: &'description str,
    pub(crate) argument: &'description str,
    pub(crate) node: SchemaNode<'description>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProgramInput<'description> {
    Owner(&'description str),
    Parts(&'description str),
}

#[derive(Debug)]
pub(crate) struct Builder<'description> {
    pub(crate) module: Option<&'description str>,
    pub(crate) name: String,
    pub(crate) definition: &'description str,
    pub(crate) tag: Option<&'description str>,
    pub(crate) node: SchemaNode<'description>,
    pub(crate) record: String,
    pub(crate) program_input: Option<ProgramInput<'description>>,
    pub(crate) fields: Vec<&'description str>,
    pub(crate) arguments: Vec<Parameter<'description>>,
    pub(crate) options: Vec<Parameter<'description>>,
    pub(crate) constants: Vec<Parameter<'description>>,
    pub(crate) declarations: Vec<(&'description str, &'description str, bool)>,
}

impl<'description> Builder<'description> {
    pub(crate) fn parameters(&self) -> impl Iterator<Item = &Parameter<'description>> { iter::chain(&self.arguments, &self.options) }

    pub(crate) fn child(&self) -> Option<Child<'description>> {
        self.parameters().find_map(|Parameter { key, node, .. }| match (&node.annotation, &node.schema_type) {
            (&Some(Annotation::Children { kind, implied }), SchemaType::Map(item)) if let Some(definition) = item.schema_type.reference() =>
                Some(Child { kind, implied, field: key, definition, handle: format!("{definition}Handle"), builder: self.name.clone() }),
            _ => None,
        })
    }

    pub(crate) fn qualified(&self, name: &str) -> String { self.module.into_iter().chain([name]).join(".") }

    pub(crate) fn optional_positional_name(&self) -> Option<&Parameter<'description>> {
        self.arguments.last().filter(|parameter| !parameter.node.required && parameter.node.schema_type == SchemaType::String)
    }

    pub(crate) fn identity(&self) -> Option<(&'description str, &'description str)> {
        self.parameters().find_map(|parameter| if let Some(Annotation::Kind { word, .. }) = parameter.node.annotation { Some((parameter.key, word)) } else { None })
    }

    pub(crate) fn reference_name(&self) -> Option<(&'description str, &'description str)> {
        self.parameters().find_map(|parameter| if let Some(Annotation::Named(kind)) = parameter.node.annotation { Some((parameter.key, kind)) } else { None })
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Child<'description> {
    pub(crate) kind: &'description str,
    pub(crate) implied: &'description str,
    pub(crate) field: &'description str,
    #[serde(rename = "row")]
    pub(crate) definition: &'description str,
    #[serde(skip)]
    pub(crate) handle: String,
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

// --- [COMPILED_SCHEMA]

#[derive(Debug)]
pub struct Bindings<'description> {
    pub(crate) definitions: BTreeMap<&'description str, SchemaNode<'description>>,
    pub(crate) builders: Vec<Builder<'description>>,
}

impl<'description> Bindings<'description> {
    pub fn compile(schema: &'description schemars::Schema) -> Result<Self, NEVec<DeclarationError>> {
        let SchemaDocument { title, mut definitions } = decode(schema)?;
        definitions.insert(title, decode(schema)?);
        let schema_bindings = Self { definitions, builders: Vec::new() };
        let candidates = schema_bindings.definitions.iter().flat_map(|(&name, node)| {
            let definition = node.positional().map(|_| node.clone());
            let variants = node.union_members().iter().filter(|member| member.positional().is_some()).map(move |member| SchemaNode { name: Some(variant_name(name, member)), ..member.clone() });
            definition.into_iter().chain(variants).map(move |candidate| (name, candidate))
        });
        let (builders, invalid): (Vec<_>, Vec<_>) = candidates.map(|(name, candidate)| schema_bindings.builder(name, candidate)).partition_result();
        let bindings = Self { builders, ..schema_bindings };
        let duplicate_builders =
            bindings.builders.iter().duplicates_by(|built| (built.module, &built.name)).map(|built| DeclarationError::new(built.definition, format!("makes a second builder `{}`", built.name)));
        let duplicate_parameters = bindings.builders.iter().cartesian_product([Language::TYPESCRIPT, Language::PYTHON]).flat_map(|(built, language)| {
            let individual = built.options.iter().filter(move |_| language.options.is_none());
            let grouped = if built.declarations.is_empty() { language.options.filter(|_| !built.options.is_empty()) } else { Some("declarations") };
            let names = built.arguments.iter().chain(individual).map(move |parameter| (language.identifier)(parameter.argument)).chain(grouped.map(str::to_owned)).duplicates();
            names.map(move |name| DeclarationError::new(built.tag.unwrap_or(built.definition), format!("gives two parameters the name `{name}` in {}", language.name)))
        });
        let missing_targets =
            bindings.definitions.iter().flat_map(|(&at, node)| bindings.unresolved(node).into_iter().map(move |name| DeclarationError::new(at, format!("refers to `{name}`, which nothing declares"))));
        let errors = invalid.into_iter().chain(duplicate_builders).chain(duplicate_parameters).chain(missing_targets).collect();
        NEVec::try_from_vec(errors).map_or(Ok(bindings), Err)
    }

    #[must_use]
    pub fn render(&self, language: Language, package: &str, version: &str) -> BTreeMap<PathBuf, String> {
        let files = self.modules().into_iter().flat_map(|module| (language.files)(RenderContext { bindings: self, module, package, version }));
        files.map(|(path, source)| (path, [language.header, &source].concat())).collect()
    }

    pub(crate) fn modules(&self) -> BTreeSet<Option<&'description str>> { self.definitions.keys().map(|name| split_qualified(name).0).chain(self.builders.iter().map(|built| built.module)).collect() }

    pub(crate) fn builder_for_return_type(&self, node: &SchemaNode<'_>) -> Option<&Builder<'description>> {
        self.builders.iter().find(|built| if built.node.name.is_some() { built.node.name == node.name } else { node.schema_type.reference() == Some(built.definition) })
    }

    pub(crate) fn resolve_definition(&self, name: &str) -> Option<SchemaNode<'description>> { self.definitions.get(name).map(|node| self.bind_type(node, name)) }

    pub(crate) fn program(&self, name: &str) -> Option<&'description str> {
        self.definitions.get_key_value(name).filter(|(_, node)| matches!(node.annotation, Some(Annotation::Program(_)))).map(|(&name, _)| name)
    }

    pub(crate) fn environment(&self, node: &SchemaNode<'description>) -> Option<&'description str> {
        match &node.schema_type {
            SchemaType::Map(row) => self.program(row.schema_type.reference()?),
            _ => None,
        }
    }

    pub(crate) fn return_type(&self, built: &Builder<'description>) -> SchemaNode<'description> {
        built.node.name.as_ref().map_or_else(|| SchemaNode::new(SchemaType::Reference(built.definition)), |name| self.bind_type(&built.node, name))
    }

    pub(crate) fn bind_parameter(&self, built: &Builder<'description>, Parameter { key, node, .. }: &Parameter<'description>) -> (SchemaNode<'description>, Option<Conversion<'description>>) {
        let typed = || self.bind_type(node, &suffixed(&built.record, [key]));
        match (&node.annotation, &node.schema_type) {
            (&Some(Annotation::Children { kind, .. }), shape) => (SchemaNode::new(shape.clone()), self.child(kind).map(Conversion::Children)),
            (Some(Annotation::Kind { .. }), shape) => (SchemaNode::new(shape.clone()), None),
            (&Some(Annotation::Copied(tag)), _) if let Some(source) = self.builder_for_tag(tag) => {
                let kept = self.resolved(node).schema_type.record();
                let dropped = source.fields.iter().copied().filter(|field| kept.is_some_and(|kept| !kept.contains_key(field))).collect();
                (self.return_type(source), Some(Conversion::Copied { tag, dropped }))
            }
            (_, SchemaType::Map(item)) => (typed(), self.linked_child(item).map(|(tag, shape, child)| Conversion::Linked { tag, shape, child })),
            _ => (typed(), iter::chain([node], node.union_members()).find_map(|target| self.reference_child(target)).map(Conversion::Sole)),
        }
    }

    fn linked_child(&self, item: &SchemaNode<'description>) -> Option<(&'description str, &'description str, Child<'description>)> {
        let shape = item.schema_type.reference()?;
        self.definitions.get(shape)?.union_members().iter().filter(|member| member.annotation.is_none()).find_map(|member| {
            let (&tag, field) = member.schema_type.record()?.first_key_value()?;
            Some((tag, shape, self.reference_child(self.definitions.get(field.schema_type.reference()?)?)?))
        })
    }

    fn reference_child(&self, target: &SchemaNode<'description>) -> Option<Child<'description>> {
        match &target.annotation {
            Some(Annotation::Reference(kinds)) if !matches!(target.schema_type, SchemaType::List { .. }) => kinds.iter().find_map(|kind| self.child(kind)),
            _ => None,
        }
    }

    fn children(&self) -> impl Iterator<Item = (&Builder<'description>, Child<'description>)> { self.builders.iter().filter_map(|built| Some((built, built.child()?))) }

    fn child(&self, kind: &str) -> Option<Child<'description>> { self.children().map(|(_, child)| child).find(|child| child.kind == kind) }

    pub(crate) fn builder_for_tag(&self, tag: &str) -> Option<&Builder<'description>> { self.builders.iter().find(|built| built.tag == Some(tag)) }

    fn resolved<'held>(&'held self, node: &'held SchemaNode<'description>) -> &'held SchemaNode<'description> {
        node.schema_type.reference().and_then(|name| self.definitions.get(name)).unwrap_or(node)
    }

    fn identified(&self, key: &str, node: &SchemaNode<'description>) -> SchemaNode<'description> {
        let address = Some(self.resolved(node)).filter(|target| key == "id" && matches!(target.annotation, Some(Annotation::Kind { .. })));
        SchemaNode { required: node.required, ..address.unwrap_or(node).clone() }
    }

    fn declaration(&self, node: &SchemaNode<'description>) -> Option<(&'description str, bool)> {
        let (item, single) = if let SchemaType::List { item, .. } = &node.schema_type { (&**item, false) } else { (node, true) };
        item.schema_type.reference().filter(|name| self.definitions.get(name).is_some_and(|target| target.positional().is_some())).map(|name| (name, single))
    }

    fn builder(&self, definition: &'description str, node: SchemaNode<'description>) -> Result<Builder<'description>, DeclarationError> {
        let label = node.name.as_deref().unwrap_or(definition);
        let tagged = node.tagged_record().filter(|_| node.name.is_some()).map(|(tag, payload)| {
            let record = payload.schema_type.reference().map_or_else(|| suffixed(label, ["fields"]), str::to_owned);
            (Some(tag), record, self.resolved(payload))
        });
        let (tag, record, payload) = tagged.filter(|(.., payload)| payload.schema_type.record().is_some()).unwrap_or_else(|| (None, label.to_owned(), &node));
        let fields = payload.schema_type.record().ok_or_else(|| DeclarationError::new(definition, "has a builder and no fields".to_owned()))?;
        let source = tag.unwrap_or(definition);

        let positional = node.positional().unwrap_or_default();
        let parameter = |key: &'description str, field: &SchemaNode<'description>| {
            let resolved_field = self.identified(key, field);
            Parameter { key, argument: if let Some(Annotation::Kind { part, .. }) = resolved_field.annotation { part } else { key }, node: resolved_field }
        };
        let arguments = positional
            .iter()
            .map(|&key| fields.get(key).map(|field| parameter(key, field)).ok_or_else(|| DeclarationError::new(source, format!("takes `{key}` by position and has no such field"))))
            .collect::<Result<Vec<_>, _>>()?;
        let declared = fields.values().filter_map(|field| self.declaration(field)).counts_by(|(target, _)| target);
        let (declarations, stated): (Vec<_>, Vec<Parameter<'_>>) = fields.iter().filter(|(key, _)| !positional.contains(key)).partition_map(|(&key, field)| match self.declaration(field) {
            Some((target, single)) if declared.get(target) == Some(&1) => Either::Left((key, target, single)),
            _ => Either::Right(parameter(key, field)),
        });
        let (constants, options) = stated.into_iter().partition(|option| option.node.annotation == Some(Annotation::Version));
        let program_input = self.program(definition).and_then(|program| {
            fields.iter().find_map(|(&key, field)| match (&field.schema_type, &field.annotation) {
                (SchemaType::List { item, .. }, _) if item.schema_type.reference() == Some(program) => Some(ProgramInput::Parts(key)),
                (_, Some(Annotation::Reference(_))) if !field.required => Some(ProgramInput::Owner(key)),
                _ => None,
            })
        });
        let (fields, node) = (fields.keys().copied().collect(), SchemaNode { description: node.description.or(payload.description), ..node });
        Ok(Builder { module: split_qualified(source).0, name: function_name(source), definition, tag, node, record, program_input, fields, arguments, options, constants, declarations })
    }

    fn unresolved(&self, node: &SchemaNode<'description>) -> Vec<&'description str> {
        let is_missing = |kind: &&'description str| self.targets(kind).next().is_none();
        let own = match &node.annotation {
            Some(Annotation::Reference(kinds)) => kinds.iter().copied().find(is_missing),
            &Some(Annotation::Children { kind, .. }) => Some(kind).filter(is_missing),
            &Some(Annotation::Key(tag) | Annotation::Copied(tag)) => Some(tag).filter(|name| self.builder_for_tag(name).is_none()),
            _ => node.schema_type.reference().filter(|name| !self.definitions.contains_key(name)),
        };
        own.into_iter().chain(node.children().flat_map(|child| self.unresolved(child))).collect()
    }

    fn targets<'bindings>(&'bindings self, kind: &'bindings str) -> impl Iterator<Item = SchemaNode<'description>> {
        let matching = self.builders.iter().filter(move |built| built.reference_name().or_else(|| built.identity().filter(|_| built.tag.is_none())).is_some_and(|(_, reference)| reference == kind));
        let children = self.children().filter(move |(_, child)| child.kind == kind).flat_map(|(built, child)| [self.return_type(built), SchemaNode::new(SchemaType::Handle(child.handle))]);
        matching.map(|built| self.return_type(built)).chain(children)
    }

    fn bind_type(&self, node: &SchemaNode<'description>, name: &str) -> SchemaNode<'description> {
        let within = |held: &SchemaNode<'description>, word: &str| self.bind_type(held, &suffixed(name, [word]));
        match (&node.annotation, &node.schema_type) {
            (annotation, SchemaType::List { item, non_empty }) => {
                let item = SchemaNode { annotation: annotation.as_ref().or(item.annotation.as_ref()).cloned(), ..SchemaNode::clone(item) };
                SchemaNode::new(SchemaType::List { item: within(&item, "item").into(), non_empty: *non_empty })
            }
            (Some(Annotation::Reference(kinds)), _) => SchemaNode::union(kinds.iter().flat_map(|kind| self.targets(kind))),
            (Some(Annotation::Key(tag)), _) => SchemaNode::union(iter::once(SchemaNode::new(SchemaType::String)).chain(self.builder_for_tag(tag).map(|built| self.return_type(built)))),
            (&Some(Annotation::Kind { word, .. }), _) => SchemaNode::new(SchemaType::Identifier(word)),
            (&Some(Annotation::Children { kind, .. }), _) if let Some(child) = self.child(kind) => SchemaNode::new(SchemaType::Map(SchemaNode::new(SchemaType::Handle(child.handle)).into())),
            (_, SchemaType::Reference(_)) if let Some(Annotation::Kind { word, .. }) = self.resolved(node).annotation =>
                NEVec::try_from_vec(self.targets(word).collect()).map_or_else(|| SchemaNode::new(SchemaType::Identifier(word)), SchemaNode::union),
            (_, SchemaType::Map(item)) => {
                let linked = self.linked_child(item).into_iter().flat_map(|(_, _, child)| self.targets(child.kind));
                SchemaNode::new(SchemaType::Map(SchemaNode::union(iter::once(within(item, "value")).chain(linked)).into()))
            }
            (_, SchemaType::Record(fields)) => {
                let is_payload = node.tagged_record().is_some_and(|(_, payload)| payload.schema_type.record().is_some());
                let fields = fields.iter().map(|(&key, field)| {
                    let held = self.identified(key, field);
                    (key, SchemaNode { description: held.description, required: held.required, ..within(&held, if is_payload { "fields" } else { key }) })
                });
                SchemaNode { description: node.description, name: Some(name.to_owned()), ..SchemaNode::new(SchemaType::Record(fields.collect())) }
            }
            (_, SchemaType::Union(members)) => SchemaNode::union(members.iter().map(|member| self.bind_type(member, &variant_name(name, member)))),
            (_, shape) => SchemaNode::new(shape.clone()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode<'description, T: Deserialize<'description>>(schema: &'description schemars::Schema) -> Result<T, NEVec<DeclarationError>> {
    serde_path_to_error::deserialize(schema.as_value()).map_err(|source| NEVec::new(DeclarationError::new(&source.path().to_string(), source.inner().to_string())))
}

pub(crate) fn split_qualified(name: &str) -> (Option<&str>, &str) { name.split_once('.').map_or((None, name), |(module, name)| (Some(module), name)) }

pub(crate) fn is_identifier(key: &str) -> bool { key.starts_with(|first: char| first.is_ascii_lowercase()) && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') }

pub(crate) fn function_name(source: &str) -> String { split_qualified(source).1.to_lower_camel_case() }

pub(crate) fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String {
    iter::once(name.to_owned()).chain(words.into_iter().map(|word| word.as_ref().to_upper_camel_case())).collect()
}

fn variant_name(name: &str, member: &SchemaNode<'_>) -> String { suffixed(name, member.schema_type.record().into_iter().flatten().filter(|(_, field)| field.required).map(|(key, _)| key)) }

#[expect(clippy::expect_used, reason = "Balanced tokens format into an in-memory string")]
pub(crate) fn formatted<L>(tokens: &Tokens<L>) -> String
where L: Lang<Config: Default> {
    tokens.to_file_string().expect("generated source has balanced tokens")
}
