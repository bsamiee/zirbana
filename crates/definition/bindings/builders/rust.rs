use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use heck::{ToSnakeCase, ToUpperCamelCase};
use itertools::Itertools;
use zirbana::schema::Outputs;

use super::resolution::{Builder, Conversion, Parameter};
use super::{Module, Syntax};
use crate::annotations::Child;
use crate::declarations::{Admitted, Body, Case, Declaration, Field, Form, Type, quoted, split_qualified};
use crate::schema::Word;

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
        let names = builder.parameters().map(|parameter| if is_argument(builder, parameter) { variable(parameter.argument) } else { setter(parameter.key) });
        names.chain(builder.parts.iter().map(|part| variable(part.field))).collect()
    }

    fn files(&self, module: Module<'_, '_>) -> Vec<(PathBuf, String)> {
        let types = module.types().filter_map(|(name, own)| type_declaration(module, name, own));
        let keys = keyed(module).into_iter().filter(|request| split_qualified(request).0 == module.name).map(|request| key(module, request));
        let children = module.children().map(|(own, given)| child(module, own, given));
        let functions = module.builders().map(|built| if built.is_expression { expression(module, built) } else { handle(module, built) }).join("\n\n");
        let sections = [("TYPES", types.chain(keys).chain(children).join("\n\n")), ("OPERATIONS", functions)];
        let sections = sections.into_iter().filter(|(_, body)| !body.is_empty()).map(|(label, body)| format!("{}{body}\n", divider(label))).join("\n");
        let Some(provider) = module.name else {
            let providers = module.others().flatten().map(|provider| format!("pub mod {};", variable(provider))).join("\n");
            let modules = ["mod declaration;\nmod evaluation;", &providers].into_iter().filter(|group| !group.is_empty()).join("\n\n");
            let exports = concat!(
                "pub use declaration::{Admitted, Data, Elements, Expression, Name, Named, Naming, Operand, Private, Public, Secrecy, Selection, Setting, Tree, Unnamed, setting};\n",
                "pub use serde_json::{self, json};"
            );
            let root = format!("{}{modules}\n\n{sections}\n{}{exports}\n", divider("MODULES"), divider("EXPORTS"));
            return vec![(PathBuf::from("lib.rs"), root)];
        };
        vec![(PathBuf::from(format!("{}.rs", variable(provider))), sections)]
    }
}

struct Member<'schema> {
    key: &'schema str,
    name: String,
    description: Option<&'schema str>,
    shape: String,
}

impl Member<'_> {
    fn declaration(&self) -> String { format!("{}{}: {}", documentation(self.description), keyed_name(&self.name, self.key), self.shape) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn variable(word: &str) -> String {
    let name = word.to_snake_case();
    let name = if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") };
    if KEYWORDS.contains(&name.as_str()) { format!("{name}_") } else { name }
}

fn setter(word: &str) -> String {
    let name = variable(word);
    if name == "from" { format!("{name}_") } else { name }
}

fn variant(word: &str) -> String {
    let name = word.to_upper_camel_case();
    if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") }
}

fn keyed_name(name: &str, key: &str) -> String { if name == key { name.to_owned() } else { format!("{name} = {}", quoted(key)) } }

fn local(name: &str) -> &str { split_qualified(name).1 }

fn scope(module: Module<'_, '_>) -> &'static str { module.name.map_or("", |_| "crate::") }

fn path(module: Module<'_, '_>, name: &str) -> String {
    match split_qualified(name) {
        (owner, local) if owner == module.name => local.to_owned(),
        (None, local) => format!("crate::{local}"),
        (Some(owner), local) => format!("{}{}::{local}", scope(module), variable(owner)),
    }
}

fn marked(module: Module<'_, '_>, name: &str, marker: &str) -> String { format!("{}<{}>", path(module, name), path(module, marker)) }

fn key_name(request: &str) -> String { format!("{request}Key") }

// --- [LAYOUT]

fn divider(label: &str) -> String { format!("{:-<90}\n\n", format!("// --- [{label}] ")) }

fn documentation(text: Option<&str>) -> String {
    let line = text.map(|text| text.lines().map(str::trim).filter(|line| !line.is_empty()).join(" "));
    line.map_or_else(String::new, |line| format!("/// {line}\n"))
}

fn indented(text: &str) -> String { text.lines().map(|line| format!("    {line}")).join("\n") }

fn block(head: &str, lines: impl IntoIterator<Item = String>) -> String {
    let body = lines.into_iter().map(|line| indented(&line)).join("\n");
    if body.is_empty() { format!("{head} {{}}") } else { format!("{head} {{\n{body}\n}}") }
}

fn row(head: &str, items: &[String]) -> Option<String> { (!items.is_empty()).then(|| format!("{head} {{ {} }}", items.join(", "))) }

fn fields(head: &str, members: &[Member<'_>]) -> String { block(head, members.iter().map(|member| format!("{};", member.declaration()))) }

fn section(head: &str, members: &[Member<'_>]) -> Option<String> { (!members.is_empty()).then(|| fields(head, members)) }

fn parenthesized(parameters: &[Member<'_>]) -> String {
    if parameters.iter().any(|parameter| parameter.description.is_some()) {
        format!("(\n{}\n)", parameters.iter().map(|parameter| indented(&format!("{},", parameter.declaration()))).join("\n"))
    } else {
        format!("({})", parameters.iter().map(Member::declaration).join(", "))
    }
}

fn invoked(module: Module<'_, '_>, name: &str, description: Option<&str>, body: &str) -> String {
    block(&format!("{}declaration::{name}!", scope(module)), [format!("{}{body}", documentation(description))])
}

// --- [MODEL]

fn spelled(module: Module<'_, '_>, value: &Type) -> String {
    match &module.catalog().resolved(value).0 {
        Form::Json => "serde_json::Value".to_owned(),
        Form::Boolean => "bool".to_owned(),
        Form::Integer(_) => "i64".to_owned(),
        Form::Number => "f64".to_owned(),
        Form::Text | Form::Uuid | Form::Microseconds | Form::Literal(_) | Form::Tuple(_) | Form::Parameter => "String".to_owned(),
        Form::Null | Form::Tree(_) => path(module, "Tree"),
        Form::Expression { admitted: Admitted::Named, .. } => path(module, "Expression"),
        Form::Expression { admitted: Admitted::Public, .. } => marked(module, "Expression", "Public"),
        Form::Expression { admitted: Admitted::Unnamed, .. } => marked(module, "Expression", "Unnamed"),
        Form::Handle(name) | Form::Declared(name) | Form::Applied { name, .. } => path(module, name),
        Form::Key(request) => path(module, &key_name(request)),
        Form::List { item, .. } | Form::OneOrMany { item, .. } | Form::Map(item) | Form::Nullable(item) => spelled(module, item),
    }
}

fn shaped(module: Module<'_, '_>, value: &Type, argument: Option<&str>) -> String {
    let item = spelled(module, value);
    match (&module.catalog().resolved(value).0, argument) {
        (Form::List { .. } | Form::OneOrMany { .. }, Some(argument)) => format!("[{item}; {}Form]", argument.to_upper_camel_case()),
        (Form::List { .. } | Form::OneOrMany { .. }, None) => format!("[{item}]"),
        (Form::Map(row), _) => format!("{{{}}}", shaped(module, row, None)),
        _ => item,
    }
}

fn inline<'module, 'schema>(module: Module<'module, 'schema>, value: &Type) -> Option<(&'module str, &'module [Field<'schema>])> {
    let (name, own) = module.catalog().declarations.get_key_value(value.declared()?).filter(|(_, own)| own.is_anonymous)?;
    Some((name, own.body.fields()?))
}

fn cases<'module, 'schema>(module: Module<'module, 'schema>) -> impl Iterator<Item = &'module Case<'schema>> {
    module.catalog().declarations.values().filter_map(|own| if let Body::Union(cases) = &own.body { Some(cases) } else { None }).flatten()
}

fn keyed<'module>(module: Module<'module, '_>) -> BTreeSet<&'module str> { module.values().filter_map(|value| if let Form::Key(request) = &value.0 { Some(request.as_str()) } else { None }).collect() }

fn is_argument(built: &Builder<'_>, parameter: &Parameter<'_>) -> bool { parameter.required || built.leading().is_some_and(|leading| leading.key == parameter.key) }

fn handles(module: Module<'_, '_>, name: &str) -> Vec<String> {
    let unnamed = module.schema.built(Some(name)).and_then(Builder::leading).map(|_| marked(module, name, "Unnamed"));
    iter::once(path(module, name)).chain(unnamed).collect()
}

// --- [TYPE_DECLARATIONS]

fn type_declaration(module: Module<'_, '_>, name: &str, own: &Declaration<'_>) -> Option<String> {
    let value = Type(Form::Declared(name.to_owned()));
    let (keyword, body) = match &own.body {
        Body::Words(words) => ("words", block(local(name), words.iter().map(word))),
        Body::Record(_) if cases(module).any(|case| own.is_anonymous && case.value == value) => return None,
        Body::Record(fields) => ("record", record(module, local(name), fields)),
        Body::Union(cases) if *module.catalog().resolved(&value) == value => ("choice", choice(module, name, cases)),
        Body::Union(_) | Body::Alias(_) | Body::Expression(_) | Body::Tree(_) => return None,
    };
    Some(invoked(module, keyword, own.description, &body))
}

fn word(Word { text, description }: &Word<'_>) -> String { format!("{}{} = {},", documentation(*description), variant(text), quoted(text)) }

fn members<'schema>(module: Module<'_, '_>, fields: &[Field<'schema>], is_required: bool) -> Vec<Member<'schema>> {
    let named = if is_required { variable } else { setter };
    let member = |field: &Field<'schema>| Member { key: field.name, name: named(field.name), description: field.description, shape: shaped(module, &field.value, is_required.then_some(field.name)) };
    fields.iter().filter(|field| field.is_required() == is_required).map(member).collect()
}

fn record(module: Module<'_, '_>, name: &str, own: &[Field<'_>]) -> String {
    let required = members(module, own, true);
    let parameters = if required.is_empty() { String::new() } else { parenthesized(&required) };
    fields(&format!("{name}{parameters}"), &members(module, own, false))
}

fn choice(module: Module<'_, '_>, name: &str, cases: &[Case<'_>]) -> String {
    let written = cases.iter().filter_map(|case| {
        let word = || case.value.literal().map(|word| format!("{} = {}", variable(word), quoted(word)));
        let record = inline(module, &case.value).map(|(own, stated)| {
            let (constructor, options) = (format!("{}{}", variable(&case.name), parenthesized(&members(module, stated, true))), members(module, stated, false));
            if options.is_empty() { constructor } else { fields(&format!("{constructor} -> {}", local(own)), &options) }
        });
        Some(format!("{}fn {}", documentation(case.description), record.or_else(word)?))
    });
    let sources = sources(module, name, cases).into_iter().unique().into_group_map().into_iter().sorted();
    let sources = sources.map(|(tag, sources)| tag.map_or_else(|| format!("from {}", sources.join(", ")), |tag| format!("{}: {{ {} }}", quoted(tag), sources.join(", "))));
    block(local(name), written.chain(sources).map(|line| format!("{line};")))
}

fn sources<'module>(module: Module<'module, '_>, name: &str, cases: &[Case<'_>]) -> Vec<(Option<&'module str>, String)> {
    let functions = &module.schema.functions;
    let child = functions.iter().filter_map(|built| Some((built.handle.as_str(), built.child()?.0.handle()))).find(|(_, child)| cases.iter().any(|case| case.value.handle() == Some(child)));
    let tag = functions.iter().flat_map(Builder::parameters).find_map(|parameter| match (&parameter.conversion, &parameter.accepted.0) {
        (Some(Conversion::Linked { tag, .. } | Conversion::Recorded { tag, .. }), Form::Map(row)) if row.declared() == Some(name) => Some(*tag),
        _ => None,
    });
    let accepted = cases.iter().filter(|case| inline(module, &case.value).is_none()).flat_map(|case| {
        let value = module.catalog().resolved(&case.value);
        match (&value.0, &child) {
            (Form::Handle(own), Some((parent, child))) if own == parent && case.name != local(own) => vec![(tag, format!("{} as {}", path(module, own), path(module, child)))],
            (Form::Handle(own), Some((_, child))) if own == child => vec![(tag, path(module, own))],
            (Form::Handle(own), _) if module.schema.built(Some(own)).is_some_and(Builder::is_recorded) => vec![(tag, path(module, own))],
            (Form::Handle(own), _) => handles(module, own).into_iter().map(|own| (None, own)).collect(),
            (Form::Text | Form::Uuid | Form::Microseconds, _) => vec![(None, "text".to_owned())],
            (Form::Expression { .. }, _) => vec![(None, "expression".to_owned())],
            (Form::Integer(_), _) => ["i32", "i64", "u16", "u32"].map(|integer| (None, integer.to_owned())).to_vec(),
            (Form::Declared(own), _) if let Some(Body::Union(nested)) = module.catalog().body(own) => iter::once((None, path(module, own))).chain(sources(module, own, nested)).collect(),
            (Form::Json | Form::Boolean | Form::Number | Form::Declared(_) | Form::Applied { .. } | Form::Key(_) | Form::Tree(_), _) => vec![(None, spelled(module, value))],
            (Form::Null | Form::Literal(_) | Form::List { .. } | Form::OneOrMany { .. } | Form::Tuple(_) | Form::Map(_) | Form::Nullable(_) | Form::Parameter, _) => Vec::new(),
        }
    });
    accepted.collect()
}

fn key(module: Module<'_, '_>, request: &str) -> String {
    let description = format!("A request of the same app, by its handle or by the key the app gives it, for `{}`.", variable(local(request)));
    let sources = iter::once("text".to_owned()).chain(handles(module, request)).join(", ");
    invoked(module, "choice", Some(&description), &block(local(&key_name(request)), [format!("from {sources};")]))
}

// --- [HANDLES]

fn outputs(module: Module<'_, '_>, given: Option<&Outputs>, setters: &[Member<'_>]) -> Option<String> {
    let fields = given?.fields.iter().map(|(field, encoding)| {
        let method = variable(field);
        let method = if setters.iter().any(|setter| setter.name == method) { format!("{method}_output") } else { method };
        (!encoding.is_public(), keyed_name(&method, field))
    });
    let levels = fields.into_group_map().into_iter().sorted().filter_map(|(is_private, fields)| row(&path(module, if is_private { "Private" } else { "Public" }), &fields)).collect::<Vec<_>>();
    (!levels.is_empty()).then(|| block("outputs", levels))
}

fn child(module: Module<'_, '_>, own: &Child<'_>, given: Option<&Outputs>) -> String {
    let handle = own.handle();
    let owner = module.schema.functions.iter().find(|built| built.child().is_some_and(|(child, _)| child.handle() == handle)).map_or(own.definition, |built| &built.handle);
    let head = format!("{} of {} {{ field: {}, kind: {}, implied: {} }}", local(&handle), path(module, owner), quoted(own.field), quoted(own.kind), quoted(own.implied));
    let description = format!("One of the {} of `{}`, for builders that take one.", own.field, variable(&own.builder));
    invoked(module, "child", Some(&description), &iter::once(head).chain(outputs(module, given, &[])).join("\n"))
}

fn argument<'schema>(module: Module<'_, '_>, built: &Builder<'_>, parameter: &Parameter<'schema>) -> Member<'schema> {
    let shape = shaped(module, &parameter.accepted, Some(parameter.argument));
    let operand = |bound: &str, conversion: &str| format!("|{}: {}| => {conversion}()", parameter.argument.to_upper_camel_case(), path(module, bound));
    let shape = match (&parameter.conversion, &parameter.accepted.0) {
        _ if !parameter.required => format!("{}<Naming> => name()", path(module, "Name")),
        (_, Form::Expression { .. }) if built.is_expression => operand("Operand", "operand"),
        (_, Form::Tree(_)) if built.is_expression => operand("Data", "data"),
        (Some(Conversion::Address(kind)), _) => kind.map_or_else(|| format!("{shape} => recorded()"), |kind| format!("{shape} => address({})", quoted(kind))),
        (Some(Conversion::Copied { dropped, .. }), _) => format!("{shape} => without([{}])", dropped.iter().map(|key| quoted(key)).join(", ")),
        (Some(Conversion::Children { .. } | Conversion::Linked { .. } | Conversion::Recorded { .. } | Conversion::Sole(_) | Conversion::Tree(_)) | None, _) => shape,
    };
    Member { key: parameter.key, name: variable(parameter.argument), description: parameter.description, shape }
}

fn option<'schema>(module: Module<'_, '_>, parameter: &Parameter<'schema>) -> Member<'schema> {
    Member { key: parameter.key, name: setter(parameter.key), description: parameter.description, shape: shaped(module, &parameter.accepted, None) }
}

fn handle(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let (arguments, options): (Vec<_>, Vec<_>) = built.parameters().partition(|parameter| is_argument(built, parameter));
    let arguments = arguments.into_iter().map(|parameter| argument(module, built, parameter)).collect::<Vec<_>>();
    let (declared, given): (Vec<_>, Vec<_>) = options.into_iter().partition(|parameter| parameter.rows.is_some());
    let parts = built.parts.iter().map(|part| {
        let own = path(module, &part.handle);
        Member { key: part.field, name: variable(part.field), description: None, shape: if part.is_single { own } else { format!("[{own}]") } }
    });
    let given = given.into_iter().map(|parameter| option(module, parameter)).collect::<Vec<_>>();
    let declared = declared.into_iter().map(|parameter| option(module, parameter)).chain(parts).collect::<Vec<_>>();
    let kind = [
        built.tag.map(|tag| format!("tag: {}", quoted(tag))),
        built.outputs.as_ref().map(|outputs| format!("segment: {}", quoted(&outputs.segment))),
        built.shared.map(|(field, kind)| format!("shared: ({}, {})", quoted(field), quoted(kind))),
    ];
    let constants = built.constants.iter().map(|key| format!("{key}: {}", quoted(module.version))).collect::<Vec<_>>();
    let selected = built.rows().flat_map(|(_, rows)| match rows.definition.map(|definition| module.catalog().body(definition)) {
        Some(Some(Body::Union(cases))) => cases.iter().filter_map(|case| case.value.handle()).flat_map(|own| handles(module, own)).collect(),
        Some(_) => Vec::new(),
        None => vec![path(module, "Setting"), marked(module, "Setting", "Public")],
    });
    let selected = selected.collect::<Vec<_>>();
    let sections = [
        row("kind", &kind.into_iter().flatten().collect::<Vec<_>>()),
        row("constants", &constants),
        section("options", &given),
        section("declares", &declared),
        outputs(module, built.outputs.as_ref(), &iter::chain(given, declared).collect::<Vec<_>>()),
        row("selects", &selected).or_else(|| built.child().map(|_| "selects {}".to_owned())),
    ];
    let naming = built.leading().map_or("", |_| "<Naming>");
    let head = format!("pub fn {}{naming}{} -> {}{naming}", variable(&built.name), parenthesized(&arguments), local(&built.handle));
    invoked(module, "handle", built.description.or(Some(&built.name)), &block(&head, sections.into_iter().flatten()))
}

// --- [EXPRESSIONS]

fn expression(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let arguments = built.parameters().filter(|parameter| is_argument(built, parameter)).map(|parameter| argument(module, built, parameter)).collect::<Vec<_>>();
    let levels = built.contents().map(|parameter| format!("{}::Level", parameter.argument.to_upper_camel_case()));
    let joined = levels.reduce(|level, next| format!("<{level} as {}>::With<{next}>", path(module, "Secrecy")));
    let level = joined.or_else(|| built.leading().map(|_| "Naming::Secrecy".to_owned())).map_or_else(String::new, |level| format!("<{level}>"));
    let naming = built.leading().map_or("", |_| "<Naming: crate::Naming>");
    let head = format!("pub fn {}{naming}{} -> {}{level}", variable(&built.name), parenthesized(&arguments), path(module, "Expression"));
    invoked(module, "expression", built.description, &format!("{head} {{ tag: {} }}", quoted(built.tag.unwrap_or(&built.name))))
}
