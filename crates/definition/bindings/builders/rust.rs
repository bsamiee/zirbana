use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use heck::{ToSnakeCase, ToUpperCamelCase};
use itertools::Itertools;
use serde_json::Value;
use zirbana::schema::Outputs;

use super::declarations::{Declarations, Declared, Form, alternatives, literals};
use super::resolution::{Admitted, Builder, Child, Conversion, Parameter, Record, Type};
use super::{Builders, Module, Syntax, split_qualified};
use crate::schema::suffixed;

// --- [VALUES] --------------------------------------------------------------------------

const KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let",
    "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof", "unsafe", "unsized",
    "use", "virtual", "where", "while", "yield",
];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Rust;

impl Syntax for Rust {
    fn header(&self) -> &'static str {
        "// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.\n\n#![cfg_attr(rustfmt, rustfmt::skip)]\n\n"
    }

    fn parameters(&self, builder: &Builder<'_>) -> Vec<String> {
        let arguments = builder.arguments.iter().filter(|argument| argument.required).map(|argument| variable(argument.argument));
        arguments.chain(setters(builder).into_iter().map(|setter| setter.method)).collect()
    }

    fn files(&self, module: Module<'_, '_>) -> Vec<(PathBuf, String)> {
        let declared = Declarations::new(module.schema);
        let types = declared.0.iter().filter(|(name, _)| split_qualified(name).0 == module.name).filter_map(|(name, own)| type_declaration(module, name, own));
        let keys = keyed(module.schema).into_iter().filter(|request| split_qualified(request).0 == module.name).map(|request| key(module, request));
        let children = module.children().map(|(own, outputs)| child(module, own, outputs));
        let handles = module.builders().filter(|built| !built.is_expression).map(|built| handle(module, built));
        let types = types.chain(keys).chain(children).chain(handles).join("\n\n");
        let functions = module.builders().map(|built| function(module, built)).join("\n\n");
        let declarations = format!("{}{types}\n\n{}{functions}\n", divider("TYPES"), divider("OPERATIONS"));
        let Some(provider) = module.name else {
            let providers = module.schema.modules().into_iter().flatten().map(|provider| format!("pub mod {};", variable(provider))).join("\n");
            let exports = "pub use declaration::{Expression, Output, PrivateOutput, PublicExpression, Selection, Setting, Tree, setting};\npub use serde_json::{self, json};";
            let declarations = declarations.replace("crate::", "");
            let root = format!("{}mod declaration;\nmod evaluation;\n\n{providers}\n\n{declarations}\n{}{exports}\n", divider("MODULES"), divider("EXPORTS"));
            return vec![(PathBuf::from("lib.rs"), root)];
        };
        vec![(PathBuf::from(format!("{}.rs", variable(provider))), declarations)]
    }
}

enum Accepted {
    Flag,
    Integer,
    Number,
    Text,
    Words(String),
    Named(String),
}

impl Accepted {
    fn new(module: Module<'_, '_>, value: &Type<'_>, name: &str) -> Self {
        let (value, name) = resolved(module.schema, value, name);
        match value {
            Type::Boolean => Self::Flag,
            Type::Integer => Self::Integer,
            Type::Number => Self::Number,
            Type::String | Type::Identifier(_) => Self::Text,
            Type::Expression { admitted: Admitted::Public, .. } => Self::Named(path(module, "PublicExpression")),
            Type::Expression { admitted: Admitted::Named | Admitted::Unnamed, .. } => Self::Named(path(module, "Expression")),
            Type::Tree { .. } | Type::Null => Self::Named(path(module, "Tree")),
            Type::Literal(_) => Self::Words(path(module, &name)),
            Type::Handle(own) => Self::Named(path(module, own)),
            Type::Record(record) => Self::Named(path(module, &record.name)),
            Type::Definition(own) => Self::Named(path(module, own)),
            Type::List { item, .. } | Type::Map(item) => Self::new(module, item, &name),
            Type::Union(members) => match Form::of(members) {
                Form::OneOrMany(item) => Self::new(module, item, &name),
                Form::Key(request) => Self::Named(path(module, &key_name(request))),
                Form::Words => Self::Words(path(module, &name)),
                Form::Choice => Self::Named(path(module, &name)),
            },
        }
    }

    fn annotation(&self) -> String {
        match self {
            Self::Flag => "bool".to_owned(),
            Self::Integer => "impl Into<i64>".to_owned(),
            Self::Number => "impl Into<f64>".to_owned(),
            Self::Text => "impl Into<String>".to_owned(),
            Self::Words(words) => words.clone(),
            Self::Named(own) => format!("impl Into<{own}>"),
        }
    }

    fn within(self, own: &str) -> Self {
        match self {
            Self::Named(name) if name == own => Self::Named("Self".to_owned()),
            other => other,
        }
    }

    fn item(&self, placement: &str) -> String {
        match (self, placement) {
            (Self::Words(words), "") => format!("{words}::into_content"),
            _ => format!("|item| {}{placement}", self.convert("item")),
        }
    }

    fn convert(&self, value: &str) -> String {
        match self {
            Self::Flag => format!("crate::declaration::Content::flag({value})"),
            Self::Integer => format!("crate::declaration::Content::integer({value})"),
            Self::Number => format!("crate::declaration::Content::number({value})"),
            Self::Text => format!("crate::declaration::Content::text({value})"),
            Self::Words(_) => format!("{value}.into_content()"),
            Self::Named(own) => format!("{own}::into_content({value}.into())"),
        }
    }
}

#[derive(Clone, Copy)]
enum Shape<'types, 'schema> {
    One(&'types Type<'schema>),
    List(&'types Type<'schema>),
    Rows(&'types Type<'schema>),
}

impl<'types, 'schema> From<&'types Type<'schema>> for Shape<'types, 'schema> {
    fn from(value: &'types Type<'schema>) -> Self {
        match value {
            Type::List { item, .. } => Self::List(item),
            Type::Map(item) => Self::Rows(item),
            Type::Union(members) => match Form::of(members) {
                Form::OneOrMany(item) => Self::List(item),
                Form::Key(_) | Form::Words | Form::Choice => Self::One(value),
            },
            Type::Boolean
            | Type::Integer
            | Type::Null
            | Type::Number
            | Type::String
            | Type::Literal(_)
            | Type::Identifier(_)
            | Type::Definition(_)
            | Type::Expression { .. }
            | Type::Handle(_)
            | Type::Record(_)
            | Type::Tree { .. } => Self::One(value),
        }
    }
}

impl Shape<'_, '_> {
    fn whole(self, module: Module<'_, '_>, name: &str, argument: &str) -> (String, String) {
        let accepted = |value| Accepted::new(module, value, name);
        match self {
            Self::One(value) => (accepted(value).annotation(), accepted(value).convert(argument)),
            Self::List(item) =>
                (format!("impl IntoIterator<Item = {}>", accepted(item).annotation()), format!("crate::declaration::Content::List({argument}.into_iter().map({}).collect())", accepted(item).item(""))),
            Self::Rows(row) => (
                format!("impl IntoIterator<Item = (String, {})>", accepted(row).annotation()),
                format!("crate::declaration::Content::Map({argument}.into_iter().map(|(name, row)| (name, {})).collect())", accepted(row).convert("row")),
            ),
        }
    }
}

struct Setter<'types, 'schema> {
    key: &'schema str,
    method: String,
    description: Option<&'schema str>,
    shape: Shape<'types, 'schema>,
    name: String,
    placement: String,
}

impl Setter<'_, '_> {
    fn render(&self, module: Module<'_, '_>, own: &str) -> String {
        let Self { key, method, description, shape, name, placement } = self;
        let accepted = |value| Accepted::new(module, value, name).within(own);
        let (parameters, call) = match *shape {
            Shape::One(value) => (format!("{method}: {}", accepted(value).annotation()), format!("with({}, {}{placement})", quoted(key), accepted(value).convert(method))),
            Shape::List(item) =>
                (format!("{method}: impl IntoIterator<Item = {}>", accepted(item).annotation()), format!("extended({}, {method}.into_iter().map({}))", quoted(key), accepted(item).item(placement))),
            Shape::Rows(row) => (format!("name: impl Into<String>, value: {}", accepted(row).annotation()), format!("entered({}, name, {}{placement})", quoted(key), accepted(row).convert("value"))),
        };
        format!("{}    pub fn {method}(self, {parameters}) -> Self {{ Self(self.0.{call}) }}", documentation("    ", *description))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn variable(word: &str) -> String {
    let name = word.to_snake_case();
    let name = if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") };
    if KEYWORDS.contains(&name.as_str()) { format!("{name}_") } else { name }
}

fn variant(word: &str) -> String {
    let name = word.to_upper_camel_case();
    if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") }
}

fn local(name: &str) -> &str { split_qualified(name).1 }

fn path(module: Module<'_, '_>, name: &str) -> String {
    match split_qualified(name) {
        (owner, local) if owner == module.name => local.to_owned(),
        (None, local) => format!("crate::{local}"),
        (Some(owner), local) => format!("crate::{}::{local}", variable(owner)),
    }
}

fn key_name(request: &str) -> String { format!("{request}Key") }

fn quoted(text: &str) -> String { Value::from(text).to_string() }

fn divider(label: &str) -> String { format!("{:-<90}\n\n", format!("// --- [{label}] ")) }

fn documentation(indent: &str, text: Option<&str>) -> String {
    let line = text.map(|text| text.lines().map(str::trim).filter(|line| !line.is_empty()).join(" "));
    line.map_or_else(String::new, |line| format!("{indent}/// {line}\n"))
}

// --- [MODEL]

fn resolved<'types, 'schema>(schema: &'types Builders<'schema>, value: &'types Type<'schema>, name: &str) -> (&'types Type<'schema>, String) {
    match value {
        Type::Definition(own) => schema.definitions.get(own).map_or_else(|| (value, (*own).to_owned()), |definition| resolved(schema, &definition.value, own)),
        _ => (value, name.to_owned()),
    }
}

fn keyed<'types>(schema: &'types Builders<'_>) -> BTreeSet<&'types str> {
    fn within<'types>(value: &'types Type<'_>) -> Vec<&'types str> {
        let own = if let Type::Union(members) = value
            && let Form::Key(request) = Form::of(members)
        {
            Some(request)
        } else {
            None
        };
        own.into_iter().chain(value.children().into_iter().flat_map(within)).collect()
    }
    accepted_types(schema).flat_map(within).collect()
}

fn accepted_types<'types, 'schema>(schema: &'types Builders<'schema>) -> impl Iterator<Item = &'types Type<'schema>> {
    let parameters = schema.functions.iter().flat_map(Builder::parameters).map(|parameter| &parameter.accepted);
    parameters.chain(schema.definitions.values().map(|definition| &definition.value))
}

fn handles<'types>(value: &'types Type<'_>) -> Vec<&'types str> {
    let parts = match value {
        Type::Handle(own) => return vec![own.as_str()],
        Type::Union(members) if matches!(Form::of(members), Form::Choice) => alternatives(members).into_iter().filter(|member| !matches!(member, Type::Handle(_))).collect(),
        _ => value.children(),
    };
    parts.into_iter().flat_map(handles).collect()
}

fn setters<'types, 'schema>(built: &'types Builder<'schema>) -> Vec<Setter<'types, 'schema>> {
    let options = built.arguments.iter().filter(|argument| !argument.required).chain(&built.options).map(|parameter| {
        let shape = Shape::from(&parameter.accepted);
        let word = match (shape, &parameter.conversion, parameter.rows) {
            (Shape::Rows(_), _, Some(rows)) => rows.word,
            (Shape::Rows(_), Some(Conversion::Children { child, .. }), None) => child.kind,
            _ => parameter.key,
        };
        let placement = match (&parameter.conversion, parameter.rows) {
            (Some(Conversion::Linked { tag, .. }), _) => format!(".linked({})", quoted(tag)),
            (_, Some(_)) => ".declared()".to_owned(),
            (_, None) => String::new(),
        };
        Setter { key: parameter.key, method: variable(word), description: parameter.description, shape, name: suffixed(&built.handle, [parameter.key]), placement }
    });
    let parts = built.parts.iter().map(|part| Setter {
        key: part.field,
        method: variable(part.field),
        description: None,
        shape: if part.is_single { Shape::One(&part.handle) } else { Shape::List(&part.handle) },
        name: String::new(),
        placement: ".declared()".to_owned(),
    });
    options.chain(parts).collect()
}

// --- [TYPE_DECLARATIONS]

fn type_declaration(module: Module<'_, '_>, name: &str, Declared { description, value }: &Declared<'_, '_>) -> Option<String> {
    let own = local(name);
    match value {
        Type::Record(record) => Some(record_type(module, own, *description, record)),
        Type::Union(members) if matches!(Form::of(members), Form::Choice) => Some(choice(module, own, *description, members)),
        _ => {
            let words = literals(value)?.into_iter().map(|word| format!("        {} = {},", variant(word), quoted(word))).join("\n");
            Some(format!("crate::declaration::words! {{\n{}    {own} {{\n{words}\n    }}\n}}", documentation("    ", *description)))
        }
    }
}

fn record_type(module: Module<'_, '_>, own: &str, description: Option<&str>, record: &Record<'_>) -> String {
    let setters = record.fields.iter().map(|(&key, property)| {
        let (method, shape) = (variable(key), Shape::from(&property.value));
        Setter { key, method, description: property.description, shape, name: suffixed(&record.name, [key]), placement: String::new() }.render(module, own)
    });
    format!("crate::declaration::record! {{\n{}    {own};\n}}\n\nimpl {own} {{\n{}\n}}", documentation("    ", description), setters.collect::<Vec<_>>().join("\n\n"))
}

fn choice(module: Module<'_, '_>, own: &str, description: Option<&str>, members: &[Type<'_>]) -> String {
    let sources = sources(module, members).into_iter().unique_by(|(source, _)| source.clone()).map(|(source, build)| format!("        {source} => |value| {build};"));
    let words = alternatives(members).into_iter().filter_map(|member| if let Type::Literal(word) = member { Some(word) } else { None });
    let words = words.map(|word| format!("    pub fn {}() -> Self {{ Self(crate::declaration::Content::text({})) }}", variable(word), quoted(word)));
    let records = alternatives(members).into_iter().filter_map(Type::record).collect::<Vec<_>>();
    let constructors = records.iter().map(|record| constructor(module, record));
    let optional = records.iter().flat_map(|record| record.fields.iter().filter(|(_, property)| !property.required).map(move |(key, property)| (*record, *key, property)));
    let amendments = optional.unique_by(|&(_, key, _)| key).map(|(record, key, property)| {
        let method = variable(key);
        let (annotation, value) = Shape::from(&property.value).whole(module, &suffixed(&record.name, [key]), &method);
        format!("{}    pub fn {method}(self, {method}: {annotation}) -> Self {{ Self(self.0.with({}, {value})) }}", documentation("    ", property.description), quoted(key))
    });
    let methods = words.chain(constructors).chain(amendments).join("\n\n");
    let declared = format!("crate::declaration::choice! {{\n{}    {own} {{\n{}\n    }}\n}}", documentation("    ", description), sources.collect::<Vec<_>>().join("\n"));
    if methods.is_empty() { declared } else { format!("{declared}\n\nimpl {own} {{\n{methods}\n}}") }
}

fn constructor(module: Module<'_, '_>, record: &Record<'_>) -> String {
    let required = record.fields.iter().filter(|(_, property)| property.required).collect::<Vec<_>>();
    let name = if let [(key, _)] = required.as_slice() { variable(key) } else { "new".to_owned() };
    let (parameters, fields): (Vec<_>, Vec<_>) = required
        .into_iter()
        .map(|(key, property)| {
            let argument = variable(key);
            let (annotation, value) = Shape::from(&property.value).whole(module, &suffixed(&record.name, [key]), &argument);
            (format!("{argument}: {annotation}"), format!(".with({}, {value})", quoted(key)))
        })
        .unzip();
    let description = documentation("    ", record.description);
    format!("{description}    pub fn {name}({}) -> Self {{ Self(crate::declaration::Content::record(){}) }}", parameters.join(", "), fields.concat())
}

fn sources(module: Module<'_, '_>, members: &[Type<'_>]) -> Vec<(String, String)> {
    const INTEGERS: [&str; 4] = ["i32", "i64", "u16", "u32"];
    const LITERALS: [&str; 3] = ["&str", "String", "bool"];
    let schema = module.schema;
    let [expression, tree, setting] = ["Expression", "Tree", "Setting"].map(|name| path(module, name));
    let values = [path(module, "Output"), path(module, "PrivateOutput"), format!("&{setting}"), setting, expression.clone()];
    let literal = iter::chain(LITERALS, INTEGERS).map(str::to_owned).collect::<Vec<_>>();
    let parent = schema.functions.iter().filter_map(|built| Some((built.handle.as_str(), built.child()?.0.handle())));
    let parent = parent.filter(|(_, child)| alternatives(members).into_iter().any(|member| matches!(member, Type::Handle(own) if own == child))).map(|(handle, _)| handle).next();
    let rows = |types: &[&str], build: &str| types.iter().map(|own| ((*own).to_owned(), build.to_owned())).collect::<Vec<_>>();
    let content = |own: &str, more: Vec<String>| {
        literal
            .iter()
            .cloned()
            .chain(more)
            .chain(values.clone())
            .map(|source| {
                let conversion = if source == own { "value" } else { &format!("{own}::from(value)") };
                let build = format!("{conversion}.into_content()");
                (source, build)
            })
            .collect::<Vec<_>>()
    };
    let both = |own: &str, build: &str| vec![(own.to_owned(), build.replace("{}", "value")), (format!("&{own}"), build.replace("{}", "value.clone()"))];
    let sources = alternatives(members).into_iter().flat_map(|member| {
        let (value, name) = resolved(schema, member, "");
        let own = path(module, &name);
        match value {
            Type::Boolean => rows(&["bool"], "crate::declaration::Content::flag(value)"),
            Type::Integer => rows(&INTEGERS, "crate::declaration::Content::integer(value)"),
            Type::Number => rows(&["f64"], "crate::declaration::Content::number(value)"),
            Type::String | Type::Identifier(_) => rows(&["&str", "String"], "crate::declaration::Content::text(value)"),
            Type::Expression { .. } => content(&expression, Vec::new()),
            Type::Tree { .. } | Type::Null => content(&tree, vec!["f64".to_owned(), tree.clone()]),
            Type::Handle(handle) if parent == Some(handle.as_str()) => both(&path(module, handle), "crate::declaration::Content::Only({}.0)"),
            Type::Handle(handle) => both(&path(module, handle), "{}.into_content()"),
            Type::Record(_) if matches!(member, Type::Definition(_)) => both(&own, "{}.into_content()"),
            Type::Union(nested) if matches!(member, Type::Definition(_)) => match Form::of(nested) {
                Form::Words => rows(&[&own], "value.into_content()"),
                Form::Choice => iter::once((own, "value.into_content()".to_owned())).chain(sources(module, nested)).collect(),
                Form::OneOrMany(_) | Form::Key(_) => Vec::new(),
            },
            Type::Literal(_) if matches!(member, Type::Definition(_)) => rows(&[&own], "value.into_content()"),
            Type::Record(_) | Type::Union(_) | Type::Literal(_) | Type::Definition(_) | Type::List { .. } | Type::Map(_) => Vec::new(),
        }
    });
    sources.collect()
}

fn key(module: Module<'_, '_>, request: &str) -> String {
    let (own, handle) = (key_name(local(request)), path(module, request));
    let rows = [
        ("&str".to_owned(), "crate::declaration::Content::text(value)"),
        ("String".to_owned(), "crate::declaration::Content::text(value)"),
        (handle.clone(), "value.into_content()"),
        (format!("&{handle}"), "value.clone().into_content()"),
    ];
    let rows = rows.into_iter().map(|(source, build)| format!("        {source} => |value| {build};")).join("\n");
    let description = format!("A request of the same app, by its handle or by the key the app gives it, for `{}`.", local(request).to_snake_case());
    format!("crate::declaration::choice! {{\n{}    {own} {{\n{rows}\n    }}\n}}", documentation("    ", Some(&description)))
}

// --- [HANDLES]

fn output_methods(module: Module<'_, '_>, outputs: Option<&Outputs>, producer: &str, taken: &[String]) -> Vec<String> {
    let fields = outputs.into_iter().flat_map(|outputs| &outputs.fields).map(|(field, encoding)| {
        let method = variable(field);
        let method = if taken.contains(&method) { format!("{method}_output") } else { method };
        let output = path(module, if encoding.is_public() { "Output" } else { "PrivateOutput" });
        format!("    pub fn {method}(&self) -> {output} {{ {output}::new({producer}, {}) }}", quoted(field))
    });
    fields.collect()
}

fn child(module: Module<'_, '_>, own: &Child<'_>, outputs: Option<&Outputs>) -> String {
    let handle = own.handle();
    let (handle, description) = (local(&handle), format!("One of the {} of `{}`, for builders that take one.", own.field, variable(&own.builder)));
    let methods = output_methods(module, outputs, "crate::declaration::Producer::Child(self.0.clone())", &[]).join("\n\n");
    format!("crate::declaration::child! {{\n{}    {handle};\n}}\n\nimpl {handle} {{\n{methods}\n}}", documentation("    ", Some(&description)))
}

fn handle(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let own = local(&built.handle);
    let some = |value: Option<String>| value.map_or_else(|| "None".to_owned(), |value| format!("Some({value})"));
    let children = built.child().map(|(child, _)| format!("crate::declaration::Child {{ field: {}, kind: {}, implied: {} }}", quoted(child.field), quoted(child.kind), quoted(child.implied)));
    let kind = [
        format!("builder: {}", quoted(&built.name)),
        format!("tag: {}", some(built.tag.map(quoted))),
        format!("identity: {}", some(built.identity().map(|(field, _)| quoted(field)))),
        format!("shared: {}", some(built.shared.map(|(field, kind)| format!("({}, {})", quoted(field), quoted(kind))))),
        format!("segment: {}", some(built.outputs.as_ref().map(|outputs| quoted(&outputs.segment)))),
        format!("child: {}", some(children)),
    ];
    let setters = setters(built);
    let taken = setters.iter().map(|setter| setter.method.clone()).collect::<Vec<_>>();
    let outputs = output_methods(module, built.outputs.as_ref(), "crate::declaration::Producer::Declared(self.0.clone())", &taken);
    let selections = selections(module, built);
    let select = (!selections.is_empty()).then(|| {
        let description = documentation("    ", Some("Take a part of it for another place: a request or a setting by its handle, or a process by its name."));
        format!("{description}    #[must_use]\n    pub fn select<Part: {}<Self>>(&self, part: Part) -> Part::Selected {{ part.select(self) }}", path(module, "Selection"))
    });
    let methods = setters.iter().map(|setter| setter.render(module, own)).chain(outputs).chain(select).join("\n\n");
    let declared = format!("crate::declaration::handle! {{\n{}    {own} = crate::declaration::Kind {{ {} }};\n}}", documentation("    ", built.description.or(Some(&built.name))), kind.join(", "));
    let methods = (!methods.is_empty()).then(|| format!("impl {own} {{\n{methods}\n}}"));
    let parts = module.schema.functions.iter().flat_map(|function| &function.parts).map(|part| &part.handle);
    let is_accepted = accepted_types(module.schema).chain(parts).flat_map(handles).any(|handle| handle == built.handle);
    let conversion = is_accepted.then(|| format!("impl From<&Self> for {own} {{\n    fn from(handle: &Self) -> Self {{ handle.clone() }}\n}}"));
    iter::once(declared).chain(conversion).chain(methods).chain(selections).join("\n\n")
}

fn selections(module: Module<'_, '_>, built: &Builder<'_>) -> Vec<String> {
    let owner = local(&built.handle);
    let [selection, setting] = ["Selection", "Setting"].map(|name| path(module, name));
    let implementation = |part: &str, selected: &str, build: &str| {
        format!("impl {selection}<{owner}> for {part} {{\n    type Selected = {selected};\n\n    fn select(self, owner: &{owner}) -> {selected} {{ {build} }}\n}}")
    };
    let rows = built.rows().flat_map(|(_, rows)| match rows.definition {
        None => vec![implementation(&format!("&{setting}"), &setting, "self.held_by(&owner.0)")],
        Some(definition) => {
            let members = module.schema.definitions.get(definition).map_or(&[][..], |own| if let Type::Union(members) = &own.value { members.as_slice() } else { &[] });
            let handles = alternatives(members).into_iter().filter_map(|member| if let Type::Handle(own) = member { Some(path(module, own)) } else { None });
            handles.map(|own| implementation(&format!("&{own}"), &own, &format!("{own}(self.0.held_by(&owner.0))"))).collect()
        }
    });
    let children = built.child().map(|(child, _)| {
        let own = path(module, &child.handle());
        implementation("&str", &own, &format!("{own}(owner.0.child(self))"))
    });
    rows.chain(children).collect()
}

// --- [BUILDERS]

fn argument(module: Module<'_, '_>, built: &Builder<'_>, parameter: &Parameter<'_>) -> (String, String) {
    let name = variable(parameter.argument);
    let (annotation, value) = Shape::from(&parameter.accepted).whole(module, &suffixed(&built.handle, [parameter.key]), &name);
    let value = match &parameter.conversion {
        Some(Conversion::Address(kind)) => format!("crate::declaration::Content::address({}, {name})", quoted(kind)),
        Some(Conversion::Copied { dropped, .. }) => {
            let source = if let Type::Handle(own) = &parameter.accepted { &path(module, own) } else { &annotation };
            format!("crate::declaration::Content::Copied(Into::<{source}>::into({name}).0, &[{}])", dropped.iter().map(|key| quoted(key)).join(", "))
        }
        Some(Conversion::Children { .. } | Conversion::Linked { .. } | Conversion::Sole(_) | Conversion::Tree(_)) | None => value,
    };
    if parameter.required {
        (format!("{name}: {annotation}"), format!(".with({}, {value})", quoted(parameter.key)))
    } else {
        (format!("{name}: impl Into<Option<&'static str>>"), format!(".given({}, {name}.into().map(crate::declaration::Content::text))", quoted(parameter.key)))
    }
}

fn function(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let own = local(&built.handle);
    let arguments = built.parameters().filter(|parameter| built.is_expression || parameter.required && built.arguments.iter().any(|argument| argument.key == parameter.key));
    let (parameters, fields): (Vec<_>, Vec<_>) = arguments.map(|parameter| argument(module, built, parameter)).unzip();
    let constants = built.constants.iter().map(|key| format!(".with({}, crate::declaration::Content::text({}))", quoted(key), quoted(module.version)));
    let fields = fields.into_iter().chain(constants).collect::<String>();
    let (result, declared) = if built.is_expression {
        let kind = format!(
            "crate::declaration::Kind {{ builder: {}, tag: {}, identity: None, shared: None, segment: None, child: None }}",
            quoted(&built.name),
            built.tag.map_or_else(|| "None".to_owned(), |tag| format!("Some({})", quoted(tag)))
        );
        {
            let expression = path(module, "Expression");
            let declared = format!("{expression}(crate::declaration::Content::Given(crate::declaration::Declaration::new(&{kind}){fields}))");
            (expression, declared)
        }
    } else {
        (own.to_owned(), format!("{own}(crate::declaration::Declaration::new(&{own}::KIND){fields})"))
    };
    let description = documentation("", built.description);
    format!("{description}#[track_caller]\npub fn {}({}) -> {result} {{ {declared} }}", variable(&built.name), parameters.join(", "))
}
