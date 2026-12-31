use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use heck::{ToSnakeCase, ToUpperCamelCase};
use itertools::Itertools;
use zirbana::resource::message::Scalar;
use zirbana::schema::Outputs;

use crate::builders::annotations::Child;
use crate::builders::declarations::{Admitted, Target, quoted, split_qualified};
use crate::builders::resolution::{Builder, Conversion, Parameter};
use crate::builders::{Module, Syntax};
use crate::rust::{JSON, documentation, is_keyword, scalar_name};
use crate::types::{Body, Case, Declaration, Field, Shape, Type, Word};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Rust;

impl Syntax for Rust {
    fn header(&self) -> &'static str {
        "// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.\n\n#![cfg_attr(rustfmt, rustfmt::skip)]\n\n"
    }

    fn parameters(&self, builder: &Builder) -> Vec<String> {
        let names = builder.parameters().map(|parameter| if is_argument(builder, parameter) { variable(&parameter.argument) } else { setter(&parameter.key) });
        names.chain(builder.parts.iter().map(|part| variable(&part.field))).collect()
    }

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)> {
        let types = module.nominal_types().filter_map(|(name, own)| type_declaration(module, name, own));
        let keys = module.values().filter_map(|value| if let Some(Target::Key(request)) = module.catalog().target(value) { Some(request) } else { None }).collect::<BTreeSet<_>>();
        let keys = keys.into_iter().filter(|request| split_qualified(request).0 == module.name).map(|request| key(module, request));
        let children = module.children().map(|(own, given)| child(module, own, given));
        let shared = module.name.is_none().then(|| shared(module)).into_iter().flatten();
        let functions = module.builders().map(|built| if built.is_expression { expression(module, built) } else { handle(module, built) }).join("\n\n");
        let sections = [("TYPES", types.chain(keys).chain(children).chain(shared).join("\n\n")), ("OPERATIONS", functions)];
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

struct Member<'builders> {
    key: &'builders str,
    name: String,
    description: Option<&'builders str>,
    shape: String,
}

impl Member<'_> {
    fn declaration(&self) -> String { format!("{}{}: {}", documentation("", self.description), keyed_name(&self.name, self.key), self.shape) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn variable(word: &str) -> String {
    match word.to_snake_case() {
        name if !name.starts_with(char::is_alphabetic) => format!("_{name}"),
        name if is_keyword(&name) => format!("{name}_"),
        name => name,
    }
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

fn scope(module: Module<'_>) -> &'static str { module.name.map_or("", |_| "crate::") }

fn path(module: Module<'_>, name: &str) -> String {
    match split_qualified(name) {
        (owner, local) if owner == module.name => local.to_owned(),
        (None, local) => format!("crate::{local}"),
        (Some(owner), local) => format!("{}{}::{local}", scope(module), variable(owner)),
    }
}

fn marked(module: Module<'_>, name: &str, marker: &str) -> String { format!("{}<{}>", path(module, name), path(module, marker)) }

fn key_name(request: &str) -> String { format!("{request}Key") }

// --- [LAYOUT]

fn divider(label: &str) -> String { format!("{:-<90}\n\n", format!("// --- [{label}] ")) }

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

fn invoked(module: Module<'_>, name: &str, description: Option<&str>, body: &str) -> String {
    block(&format!("{}declaration::{name}!", scope(module)), [format!("{}{body}", documentation("", description))])
}

// --- [MODEL]

fn spelled(module: Module<'_>, value: &Type) -> String {
    let catalog = module.catalog();
    let value = catalog.resolved(catalog.one_of_many(value).unwrap_or(value));
    match &value.0 {
        Shape::Any | Shape::Tuple { .. } => JSON.to_owned(),
        Shape::Scalar(Scalar::Integer(_)) => "i64".to_owned(),
        Shape::Scalar(scalar) => scalar_name(*scalar).to_owned(),
        Shape::List { item, .. } | Shape::Map { values: item, .. } | Shape::Nullable(item) => spelled(module, item),
        Shape::Named(name) | Shape::Applied { name, .. } => match catalog.target(value) {
            Some(Target::Handle | Target::Word(_)) | None => path(module, name),
            Some(Target::Key(request)) => path(module, &key_name(request)),
            Some(Target::Expression { admitted: Admitted::Named, .. }) => path(module, "Expression"),
            Some(Target::Expression { admitted: Admitted::Public, .. }) => marked(module, "Expression", "Public"),
            Some(Target::Expression { admitted: Admitted::Unnamed, .. }) => marked(module, "Expression", "Unnamed"),
            Some(Target::Tree) => path(module, "Tree"),
        },
        Shape::Formatted(_) | Shape::Constants(_) | Shape::Word { .. } | Shape::Parameter => scalar_name(Scalar::String).to_owned(),
    }
}

fn shaped(module: Module<'_>, value: &Type, argument: Option<&str>) -> String {
    let (own, item) = (module.catalog().resolved(value), spelled(module, value));
    let is_list = own.item().or_else(|| module.catalog().one_of_many(own)).is_some();
    match (own.row(), argument) {
        (Some(row), _) => format!("{{{}}}", shaped(module, row, None)),
        (None, Some(argument)) if is_list => format!("[{item}; {}Form]", argument.to_upper_camel_case()),
        (None, None) if is_list => format!("[{item}]"),
        (None, _) => item,
    }
}

fn is_argument(built: &Builder, parameter: &Parameter) -> bool { parameter.is_required || built.naming().is_some_and(|naming| naming.key == parameter.key) }

fn handles(module: Module<'_>, name: &str) -> Vec<String> {
    let own = path(module, name);
    let unnamed = module.schema.built(Some(name)).and_then(Builder::naming).map(|_| marked(module, name, "Unnamed"));
    let selected = module.schema.functions.iter().filter_map(Builder::child).any(|(child, _)| child.handle() == name).then(|| format!("{own}<String>"));
    iter::once(own).chain(unnamed).chain(selected).collect()
}

// --- [TYPE_DECLARATIONS]

fn type_declaration(module: Module<'_>, name: &str, own: &Declaration) -> Option<String> {
    let (keyword, body) = match &own.body {
        Body::Words { words, .. } => ("words", block(local(name), words.iter().map(word))),
        Body::Record { fields, .. } => ("record", record(module, local(name), fields)),
        Body::Union(union) => ("choice", choice(module, name, &union.cases)),
        Body::Alias(_) => return None,
    };
    Some(invoked(module, keyword, own.description.as_deref(), &body))
}

fn word(Word { text, description }: &Word) -> String { format!("{}{} = {},", documentation("", description.as_deref()), variant(text), quoted(text)) }

fn members<'builders>(module: Module<'_>, fields: &'builders [Field], is_required: bool) -> Vec<Member<'builders>> {
    let named = if is_required { variable } else { setter };
    let member = |field: &'builders Field| Member {
        key: &field.key,
        name: named(&field.key),
        description: field.description.as_deref(),
        shape: shaped(module, &field.annotation, is_required.then_some(&field.key)),
    };
    fields.iter().filter(|field| field.is_required == is_required).map(member).collect()
}

fn record(module: Module<'_>, name: &str, own: &[Field]) -> String {
    let required = members(module, own, true);
    let parameters = if required.is_empty() { String::new() } else { parenthesized(&required) };
    fields(&format!("{name}{parameters}"), &members(module, own, false))
}

fn choice(module: Module<'_>, name: &str, cases: &[Case]) -> String {
    let written = cases.iter().filter_map(|case| {
        let word = || module.catalog().word(&case.annotation).map(|Word { text, description }| format!("{}fn {} = {}", documentation("", description.as_deref()), variable(text), quoted(text)));
        let record = module.catalog().inline(&case.annotation).and_then(|(own, Declaration { description, body, .. })| {
            let (constructor, options) =
                (format!("{}fn {}{}", documentation("", description.as_deref()), variable(&case.label), parenthesized(&members(module, body.fields()?, true))), members(module, body.fields()?, false));
            Some(if options.is_empty() { constructor } else { fields(&format!("{constructor} -> {}", local(own)), &options) })
        });
        record.or_else(word)
    });
    let sources = sources(module, name, cases).into_iter().unique().into_group_map().into_iter().sorted();
    let sources = sources.map(|(tag, sources)| tag.map_or_else(|| format!("from {}", sources.join(", ")), |tag| format!("{}: {{ {} }}", quoted(tag), sources.join(", "))));
    block(local(name), written.chain(sources).map(|line| format!("{line};")))
}

fn sources<'builders>(module: Module<'builders>, name: &str, cases: &[Case]) -> Vec<(Option<&'builders str>, String)> {
    let functions = &module.schema.functions;
    let child = functions
        .iter()
        .filter_map(|built| Some((built.handle.as_str(), built.child()?.0.handle())))
        .find(|(_, child)| cases.iter().any(|case| module.catalog().handle(&case.annotation) == Some(child)));
    let tag = functions.iter().flat_map(Builder::parameters).find_map(|parameter| {
        let Some(Conversion::Linked { tag, .. } | Conversion::Recorded { tag, .. }) = &parameter.conversion else { return None };
        (parameter.accepted.row()?.declared()? == name).then_some(tag.as_str())
    });
    let catalog = module.catalog();
    let accepted = cases.iter().filter(|case| catalog.inline(&case.annotation).is_none()).flat_map(|case| {
        let value = catalog.resolved(&case.annotation);
        match (&value.0, catalog.target(value)) {
            (Shape::Named(own), Some(Target::Handle)) => match &child {
                Some((parent, child)) if own == parent && case.label != local(own) => vec![(tag, format!("{} as {}", path(module, own), path(module, child)))],
                child => {
                    let is_tagged = child.as_ref().is_some_and(|(_, child)| own == child) || module.schema.built(Some(own)).is_some_and(Builder::is_recorded);
                    handles(module, own).into_iter().map(|own| (tag.filter(|_| is_tagged), own)).collect()
                }
            },
            (_, Some(Target::Expression { .. })) => vec![(None, "expression".to_owned())],
            (Shape::Scalar(Scalar::Integer(_)), _) => ["i32", "i64", "u16", "u32"].map(|integer| (None, integer.to_owned())).to_vec(),
            (Shape::Scalar(Scalar::String), _) => vec![(None, "text".to_owned())],
            (Shape::Named(_), None) if let Some((own, nested)) = catalog.choice(value) => iter::once((None, path(module, own))).chain(sources(module, own, nested)).collect(),
            (Shape::Any | Shape::Scalar(_) | Shape::Tuple { .. }, _) | (Shape::Named(_), None | Some(Target::Key(_) | Target::Tree)) => vec![(None, spelled(module, value))],
            _ => Vec::new(),
        }
    });
    accepted.collect()
}

fn key(module: Module<'_>, request: &str) -> String {
    let description = format!("A request of the same app, by its handle or by the key the app gives it, for `{}`.", variable(local(request)));
    let sources = iter::once("text".to_owned()).chain(handles(module, request)).join(", ");
    invoked(module, "choice", Some(&description), &block(local(&key_name(request)), [format!("from {sources};")]))
}

// --- [HANDLES]

fn shared(module: Module<'_>) -> impl Iterator<Item = String> {
    let apart = Module { name: Some(""), ..module };
    let groups = module.schema.functions.iter().rev().flat_map(|built| built.options.iter().into_group_map_by(|parameter| parameter.group.as_deref()));
    let groups = groups.filter_map(|(group, options)| Some((group?, options))).collect::<BTreeMap<_, _>>();
    groups.into_iter().map(move |(group, options)| invoked(module, "shared", None, &fields(group, &options.into_iter().map(|parameter| option(apart, parameter)).collect_vec())))
}

fn outputs(module: Module<'_>, given: Option<&Outputs>, setters: &[Member<'_>]) -> Option<String> {
    let fields = given?.fields.iter().map(|(field, encoding)| {
        let method = variable(field);
        let method = if setters.iter().any(|setter| setter.name == method) { format!("{method}_output") } else { method };
        (!encoding.is_public(), keyed_name(&method, field))
    });
    let levels = fields.into_group_map().into_iter().sorted().filter_map(|(is_private, fields)| row(&path(module, if is_private { "Private" } else { "Public" }), &fields)).collect_vec();
    (!levels.is_empty()).then(|| block("outputs", levels))
}

fn child(module: Module<'_>, own: &Child, given: Option<&Outputs>) -> String {
    let handle = own.handle();
    let owner = module.schema.functions.iter().find(|built| built.child().is_some_and(|(child, _)| child.handle() == handle)).map_or(&own.definition, |built| &built.handle);
    let head = format!("{} of {} {{ field: {}, kind: {}, implied: {} }}", local(&handle), path(module, owner), quoted(&own.field), quoted(&own.kind), quoted(&own.implied));
    invoked(module, "child", Some(&own.description(&variable(&own.builder))), &iter::once(head).chain(outputs(module, given, &[])).join("\n"))
}

fn argument<'builders>(module: Module<'_>, built: &Builder, parameter: &'builders Parameter) -> Member<'builders> {
    let shape = shaped(module, &parameter.accepted, Some(&parameter.argument));
    let operand = |bound: &str, conversion: &str| format!("|{}: {}| => {conversion}()", parameter.argument.to_upper_camel_case(), path(module, bound));
    let shape = match &parameter.conversion {
        _ if !parameter.is_required => format!("{}<Naming> => name()", path(module, "Name")),
        _ if built.is_expression && parameter.is_expression => operand("Operand", "operand"),
        _ if built.is_expression && parameter.is_tree() => operand("Data", "data"),
        Some(Conversion::Address(kind)) => kind.as_deref().map_or_else(|| format!("{shape} => recorded()"), |kind| format!("{shape} => address({})", quoted(kind))),
        Some(Conversion::Copied { dropped, .. }) => format!("{shape} => without([{}])", dropped.iter().map(|key| quoted(key)).join(", ")),
        Some(Conversion::Children { .. } | Conversion::Linked { .. } | Conversion::Recorded { .. } | Conversion::Sole(_) | Conversion::Tree(_)) | None => shape,
    };
    Member { key: &parameter.key, name: variable(&parameter.argument), description: parameter.description.as_deref(), shape }
}

fn option<'builders>(module: Module<'_>, parameter: &'builders Parameter) -> Member<'builders> {
    Member { key: &parameter.key, name: setter(&parameter.key), description: parameter.description.as_deref(), shape: shaped(module, &parameter.accepted, None) }
}

fn handle(module: Module<'_>, built: &Builder) -> String {
    let (arguments, options): (Vec<_>, Vec<_>) = built.parameters().partition(|parameter| is_argument(built, parameter));
    let arguments = arguments.into_iter().map(|parameter| argument(module, built, parameter)).collect_vec();
    let (declared, given): (Vec<_>, Vec<_>) = options.into_iter().partition(|parameter| parameter.rows.is_some());
    let parts = built.parts.iter().map(|part| {
        let own = path(module, &part.handle);
        Member { key: &part.field, name: variable(&part.field), description: None, shape: if part.is_single { own } else { format!("[{own}]") } }
    });
    let groups = given.iter().filter_map(|parameter| parameter.group.as_deref()).unique().map(|group| format!("..{group};"));
    let own = given.iter().filter(|parameter| parameter.group.is_none()).map(|parameter| format!("{};", option(module, parameter).declaration()));
    let options = groups.chain(own).collect_vec();
    let given = given.into_iter().map(|parameter| option(module, parameter)).collect_vec();
    let declared = declared.into_iter().map(|parameter| option(module, parameter)).chain(parts).collect_vec();
    let kind = [
        built.tag.as_deref().map(|tag| format!("tag: {}", quoted(tag))),
        built.outputs.as_ref().map(|outputs| format!("segment: {}", quoted(&outputs.segment))),
        built.shared.as_ref().map(|(field, kind)| format!("shared: ({}, {})", quoted(field), quoted(kind))),
    ];
    let constants = built.constants.iter().map(|key| format!("{key}: {}", quoted(module.version))).collect_vec();
    let selected = built.rows().flat_map(|(_, rows)| match rows.definition.as_deref() {
        Some(definition) => module.catalog().cases(definition).iter().filter_map(|case| module.catalog().handle(&case.annotation)).flat_map(|own| handles(module, own)).collect(),
        None => vec![path(module, "Setting"), marked(module, "Setting", "Public")],
    });
    let selected = selected.collect_vec();
    let sections = [
        row("kind", &kind.into_iter().flatten().collect_vec()),
        row("constants", &constants),
        (!options.is_empty()).then(|| block("options", options)),
        section("declares", &declared),
        outputs(module, built.outputs.as_ref(), &iter::chain(given, declared).collect_vec()),
        row("selects", &selected).or_else(|| built.child().map(|_| "selects {}".to_owned())),
    ];
    let naming = built.naming().map_or("", |_| "<Naming>");
    let address = built.identity().map(|_| " at stated").or_else(|| built.outputs.as_ref().map(|_| " at requested")).unwrap_or_default();
    let head = format!("pub fn {}{naming}{} -> {}{naming}{address}", variable(&built.name), parenthesized(&arguments), local(&built.handle));
    invoked(module, "handle", built.description.as_deref().or(Some(&built.name)), &block(&head, sections.into_iter().flatten()))
}

// --- [EXPRESSIONS]

fn expression(module: Module<'_>, built: &Builder) -> String {
    let arguments = built.parameters().filter(|parameter| is_argument(built, parameter)).map(|parameter| argument(module, built, parameter)).collect_vec();
    let levels = built.contents().map(|parameter| format!("{}::Level", parameter.argument.to_upper_camel_case()));
    let joined = levels.reduce(|level, next| format!("<{level} as {}>::With<{next}>", path(module, "Secrecy")));
    let level = joined.or_else(|| built.naming().map(|_| "Naming::Secrecy".to_owned())).map_or_else(String::new, |level| format!("<{level}>"));
    let naming = built.naming().map_or("", |_| "<Naming: crate::Naming>");
    let head = format!("pub fn {}{naming}{} -> {}{level}", variable(&built.name), parenthesized(&arguments), path(module, "Expression"));
    invoked(module, "expression", built.description.as_deref(), &format!("{head} {{ tag: {} }}", quoted(built.tag.as_deref().unwrap_or(&built.name))))
}
