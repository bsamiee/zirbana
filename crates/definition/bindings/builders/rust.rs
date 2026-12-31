use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use heck::{ToSnakeCase, ToUpperCamelCase};
use itertools::Itertools;
use zirbana::resource::message::Scalar;
use zirbana::schema::{Annotation, Outputs};

use crate::builders::annotations::{Builder, Child, Conversion, Parameter};
use crate::builders::declarations::{Admitted, Target, split_qualified};
use crate::builders::{Content, Module, Syntax};
use crate::rust::{JSON, documentation, is_keyword, scalar_name};
use crate::types::{Body, Case, Declaration, Field, Shape, Type, Word};

// --- [VALUES] --------------------------------------------------------------------------

const ADDRESS: &str = "/// Address in a definition, as commands, plans and records name it.\npub fn address(&self) -> String { self.0.address() }";

const REQUESTED_ADDRESS: &str = "/// Address in a definition, or why no single one belongs to this handle. A request without a name has one within an app, as in `api.select(&db).address()`.
pub fn address(&self) -> std::io::Result<String> { self.0.requested_address() }";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Rust;

impl Syntax for Rust {
    fn header(&self) -> &'static str {
        "// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.\n\n#![cfg_attr(rustfmt, rustfmt::skip)]\n\n"
    }

    fn parameters(&self, builder: &Builder) -> Vec<String> {
        let names = builder.parameters().map(|parameter| if is_argument(builder, parameter) { variable(parameter.name()) } else { method(&parameter.key) });
        names.chain(builder.parts.iter().map(|part| method(&part.key))).collect()
    }

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)> {
        let types = module.nominal_types().map(|(name, own)| type_declaration(module, name, own));
        let keys = module.catalog.targets.values().filter_map(|target| if let Target::Key(request) = target { Some(request) } else { None }).collect::<BTreeSet<_>>();
        let keys = keys.into_iter().filter(|request| split_qualified(request).0 == module.name).map(|request| key(module, request));
        let children = module.children().map(|own| child(module, own));
        let handles = module.builders().filter(|built| !built.is_expression && original(module, built).is_none()).map(|built| handle(module, built));
        let (rows, blocks): (Vec<_>, Vec<_>) = types.chain(keys).chain(children).chain(handles).unzip();
        let words = module.nominal_types().filter_map(|(name, own)| if let Body::Words { words, .. } = &own.body { enumeration(name, own, words) } else { None });
        let tables = [("types", rows.concat()), ("words", words.collect())].map(|(table, rows)| block(&format!("{}declaration::{table}!", scope(module)), rows));
        let groups = module.name.is_none().then(|| groups(module)).into_iter().flatten();
        let types = tables.into_iter().flatten().chain(blocks.concat()).chain(groups).join("\n\n");
        let functions = module.builders().map(|built| function(module, built)).join("\n\n");
        let sections = [("TYPES", types), ("OPERATIONS", functions)].into_iter().filter(|(_, body)| !body.is_empty()).map(|(label, body)| format!("{}{body}\n", divider(label))).join("\n");
        let Some(provider) = module.name else {
            let providers = module.others().flatten().map(|provider| format!("pub mod {};", variable(provider))).join("\n");
            let modules = ["mod declaration;\nmod evaluation;", &providers].into_iter().filter(|group| !group.is_empty()).join("\n\n");
            let exports = concat!(
                "pub use declaration::{Admitted, Elements, Expression, Granted, Input, Named, Naming, Operand, Private, Public, Secrecy, Selection, Setting, Tree, Unnamed, setting};\n",
                "pub use serde_json::{self, json};"
            );
            let root = format!("use declaration::Body;\n\n{}{modules}\n\n{sections}\n{}{exports}\n", divider("MODULES"), divider("EXPORTS"));
            return vec![(PathBuf::from("lib.rs"), root)];
        };
        vec![(PathBuf::from(format!("{}.rs", variable(provider))), format!("use crate::declaration::Body;\n\n{sections}"))]
    }
}

struct Place {
    bound: String,
    generic: Option<String>,
    method: &'static str,
    is_row: bool,
}

impl Place {
    fn new(module: Module<'_>, owner: &str, form: String, value: &Type) -> Self {
        let resolved = module.catalog.resolved(value);
        let row = resolved.row().map(|row| module.catalog.resolved(row));
        let item = match spelled(module, resolved) {
            item if item == owner => "Self".to_owned(),
            item => item,
        };
        let [list, one] = if row.is_some() { ["with_row_items", "with_row"] } else { ["with_items", "with"] };
        match row.unwrap_or(resolved).item() {
            Some(_) => Self { bound: format!("impl {}Elements<{item}, {form}>", scope(module)), generic: Some(form), method: list, is_row: row.is_some() },
            None => Self { bound: format!("impl Into<{item}>"), generic: None, method: one, is_row: row.is_some() },
        }
    }
}

struct Argument {
    documentation: Option<String>,
    generic: Option<String>,
    parameter: String,
    call: String,
    level: Option<String> = None,
}

impl Argument {
    fn new(module: Module<'_>, name: &str, key: &str, description: Option<&str>, value: &Type) -> Self {
        let name = variable(name);
        let Place { generic, bound, method, is_row } = Place::new(module, "", format!("{}Form", name.to_upper_camel_case()), value);
        let (bound, call) = if is_row {
            (format!("impl IntoIterator<Item = (impl Into<String>, {bound})>"), format!(".with_rows({key:?}, {name}, Body::{method})"))
        } else {
            (bound, format!(".{method}({key:?}, {name})"))
        };
        Self { documentation: description.map(|text| format!("- `{name}`: {text}")), generic, parameter: format!("{name}: {bound}"), call, .. }
    }

    fn converted(module: Module<'_>, built: &Builder, parameter: &Parameter) -> Self {
        let (key, name, scope) = (&parameter.key, variable(parameter.name()), scope(module));
        let own = Self::new(module, parameter.name(), key, parameter.description(), module.catalog.accepted(parameter));
        let generic = |own: Self, mark: &str, bound: &str, level: &str, call: String| {
            let (generic, level) = (Some(format!("{mark}: {bound}")), Some(format!("{mark}::{level}")));
            Self { generic, parameter: format!("{name}: {mark}"), call, level, ..own }
        };
        let mark = parameter.name().to_upper_camel_case();
        match (module.content(built, parameter), module.annotations.conversion(parameter)) {
            _ if !parameter.is_required => generic(own, "Naming", "crate::Naming", "Secrecy", format!(".with_name({key:?}, {name})")),
            (Some(Content::Expression), _) => generic(own, &mark, &format!("{scope}Operand"), "Level", format!(".set({key:?}, {name}.into_expression())")),
            (Some(Content::Tree), _) => {
                let level = format!("{mark}Level");
                Self { generic: Some(level.clone()), parameter: format!("{name}: impl Into<{}<{level}>>", path(module, "Tree")), level: Some(level), ..own }
            }
            (_, Some(Conversion::Address(kind))) => Self { call: format!(".with_address({kind:?}, {name})"), ..own },
            (_, Some(Conversion::Copied { dropped, .. })) => Self { call: format!(".with_copy({key:?}, {name}, &{dropped:?})"), ..own },
            (Some(Content::Selection(_)) | None, Some(Conversion::Linked(_) | Conversion::Rows | Conversion::Sole | Conversion::Tree) | None) => own,
        }
    }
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

fn method(word: &str) -> String {
    let name = variable(word);
    if name == "from" { format!("{name}_") } else { name }
}

fn variant(word: &str) -> String {
    let name = word.to_upper_camel_case();
    if name.starts_with(char::is_alphabetic) { name } else { format!("_{name}") }
}

fn local(name: &str) -> &str { split_qualified(name).1 }

fn scope(module: Module<'_>) -> &'static str { module.name.map_or("", |_| "crate::") }

fn path(module: Module<'_>, name: &str) -> String {
    match split_qualified(name) {
        (owner, local) if owner == module.name => local.to_owned(),
        (None, local) => format!("crate::{local}"),
        (Some(owner), local) => format!("{}{}::{local}", scope(module), variable(owner)),
    }
}

fn marked(module: Module<'_>, name: &str, mark: &str) -> String { format!("{}<{}>", path(module, name), path(module, mark)) }

fn key_name(request: &str) -> String { format!("{request}Key") }

// --- [LAYOUT]

fn divider(label: &str) -> String { format!("{:-<90}\n\n", format!("// --- [{label}] ")) }

fn block(head: &str, members: impl IntoIterator<Item = String>) -> Option<String> {
    let body = members.into_iter().flat_map(|member| member.lines().map(|line| format!("    {line}\n")).collect_vec()).join("");
    (!body.is_empty()).then(|| format!("{head} {{\n{body}}}"))
}

fn row(documentation: &str, name: &str, sources: impl IntoIterator<Item = String>) -> String {
    let sources = sources.into_iter().join(", ");
    format!("{documentation}{name}{}{sources};", if sources.is_empty() { "" } else { " from " })
}

fn constructor(head: &str, description: Option<&str>, arguments: &[Argument], result: &str, start: &str) -> String {
    let listed = arguments.iter().filter_map(|argument| argument.documentation.as_deref()).join("\n");
    let description = description.map(|text| text.replacen(". ", ".\n\n", usize::from(!listed.is_empty())));
    let text = description.into_iter().chain((!listed.is_empty()).then_some(listed)).join("\n\n");
    let (generics, parameters) = (arguments.iter().filter_map(|argument| argument.generic.as_ref()).join(", "), arguments.iter().map(|argument| &argument.parameter).join(", "));
    let generics = if generics.is_empty() { generics } else { format!("<{generics}>") };
    format!("{}{head}{generics}({parameters}) -> {result} {{ {start}{}) }}", documentation("", Some(&text)), arguments.iter().map(|argument| &argument.call).join(""))
}

fn setter(module: Module<'_>, owner: &str, key: &str, description: Option<&str>, value: &Type, declaring: &str) -> String {
    let (name, Place { generic, bound, method, is_row }) = (method(key), Place::new(module, owner, "Form".to_owned(), value));
    let (parameters, arguments) = if is_row { (format!("name: impl Into<String>, value: {bound}"), "name, value") } else { (format!("{name}: {bound}"), name.as_str()) };
    let generic = generic.map_or_default(|generic| format!("<{generic}>"));
    format!("{}pub fn {name}{generic}(self, {parameters}) -> Self {{ Self(self.0.{method}({key:?}, {arguments}){declaring}) }}", documentation("", description))
}

// --- [MODEL]

fn spelled(module: Module<'_>, value: &Type) -> String {
    value.render(&|shape| match shape {
        Shape::Any | Shape::Tuple { .. } => JSON.to_owned(),
        Shape::Scalar(scalar) => scalar_name(scalar).to_owned(),
        Shape::Nullable(item) | Shape::List { item, .. } | Shape::OneOrMany(item) | Shape::Map { values: item, .. } => item,
        Shape::Named(name) | Shape::Applied { name, .. } => match module.catalog.targets.get(&name) {
            None => {
                let own = &Type(Shape::Named(name));
                let inner = module.catalog.resolved(own);
                if let (Some(name), true) = (own.declared(), inner == own) { path(module, name) } else { spelled(module, inner) }
            }
            Some(Target::Handle) => path(module, &name),
            Some(Target::Key(request)) => path(module, &key_name(request)),
            Some(Target::Expression { admitted: Admitted::Named, .. }) => path(module, "Input"),
            Some(Target::Expression { admitted: Admitted::Public, .. }) => marked(module, "Input", "Public"),
            Some(Target::Expression { admitted: Admitted::Unnamed, .. }) => marked(module, "Input", "Unnamed"),
            Some(Target::Tree) => path(module, "Tree"),
        },
        Shape::Formatted(_) | Shape::Constants(_) | Shape::Word { .. } | Shape::Parameter => scalar_name(Scalar::String).to_owned(),
    })
}

fn is_argument(built: &Builder, parameter: &Parameter) -> bool { parameter.is_required || built.naming().is_some_and(|naming| naming.key == parameter.key) }

fn original<'builders>(module: Module<'builders>, granted: &Builder) -> Option<&'builders Builder> {
    module.annotations.builders.iter().find(|built| granted.is_recorded() && !built.is_recorded() && built.outputs == granted.outputs && !module.is_told_by_name(built))
}

fn handles(module: Module<'_>, name: &str) -> Vec<String> {
    let built = module.annotations.built(name);
    let is_marked = built.is_some_and(|built| module.is_told_by_name(built)) || module.annotations.children().any(|child| child.handle() == name);
    match built.and_then(|built| original(module, built)) {
        Some(built) => vec![marked(module, &built.handle, "Granted")],
        None if is_marked => ["Named", "Unnamed"].map(|mark| marked(module, name, mark)).to_vec(),
        None => vec![path(module, name)],
    }
}

// --- [TYPE_DECLARATIONS]

fn type_declaration(module: Module<'_>, name: &str, own: &Declaration) -> (Vec<String>, Vec<String>) {
    let documentation = documentation("", own.description.as_deref());
    match &own.body {
        Body::Record { fields, .. } => record(module, local(name), &documentation, fields),
        Body::Union(union) => choice(module, name, &documentation, &union.cases),
        Body::Words { .. } | Body::Alias(_) | Body::Recursive(_) => (Vec::new(), Vec::new()),
    }
}

fn enumeration(name: &str, own: &Declaration, words: &[Word]) -> Option<String> {
    let words = words.iter().map(|Word { text, description }| format!("{}{} = {text:?},", documentation("", description.as_deref()), variant(text)));
    block(local(name), words).map(|words| format!("{}{words}", documentation("", own.description.as_deref())))
}

fn arguments(module: Module<'_>, fields: &[Field]) -> Vec<Argument> {
    fields.iter().filter(|field| field.is_required).map(|Field { key, description, annotation, .. }| Argument::new(module, key, key, description.as_deref(), annotation)).collect()
}

fn setters<'fields>(module: Module<'_>, owner: &str, fields: impl IntoIterator<Item = &'fields Field>) -> Vec<String> {
    let options = fields.into_iter().filter(|field| !field.is_required);
    options.map(|Field { key, description, annotation, .. }| setter(module, owner, key, description.as_deref(), annotation, "")).collect()
}

fn record(module: Module<'_>, name: &str, documentation: &str, fields: &[Field]) -> (Vec<String>, Vec<String>) {
    let (empty, new) = match arguments(module, fields).as_slice() {
        [] => (": Default", None),
        arguments => ("", Some(constructor("pub fn new", None, arguments, "Self", "Self(Body::default()"))),
    };
    let implementation = block(&format!("impl {name}"), new.into_iter().chain(setters(module, name, fields)));
    (vec![row(documentation, &format!("{name}{empty}"), [JSON.to_owned()])], implementation.into_iter().collect())
}

fn choice(module: Module<'_>, name: &str, own: &str, cases: &[Case]) -> (Vec<String>, Vec<String>) {
    let inline = |case: &Case| module.catalog.inline(&case.annotation);
    let options = |case: &Case| inline(case).and_then(|(_, record)| record.body.fields()).into_iter().flatten().filter(|field| !field.is_required).collect_vec();
    let shared = cases.iter().map(options).all_equal_value().ok();
    let apart = cases.iter().filter(|case| shared.is_none() && !options(case).is_empty()).filter_map(|case| Some((local(inline(case)?.0), options(case)))).collect_vec();
    let constructors = cases.iter().filter_map(|case| match (case.annotation.word(), inline(case)) {
        (Some(Word { text, description }), _) => Some(format!("{}pub fn {}() -> Self {{ Self(Body::of({text:?})) }}", documentation("", description.as_deref()), variable(text))),
        (None, Some((record, Declaration { description, body, .. }))) => {
            let result = if apart.iter().any(|(apart, _)| *apart == local(record)) { local(record) } else { "Self" };
            Some(constructor(&format!("pub fn {}", variable(&case.label)), description.as_deref(), &arguments(module, body.fields()?), result, &format!("{result}(Body::default()")))
        }
        (None, None) => None,
    });
    let shared = setters(module, local(name), shared.into_iter().flatten());
    let blocks = iter::once(block(&format!("impl {}", local(name)), constructors.chain(shared)));
    let blocks = blocks.chain(apart.iter().map(|(record, options)| block(&format!("impl {record}"), setters(module, record, options.iter().copied()))));

    let accepted = module.catalog.alternatives(cases);
    let is_input = accepted.iter().any(|case| matches!(module.catalog.target(module.catalog.resolved(&case.annotation)), Some(Target::Expression { .. })));
    let input = path(module, "Input");
    let conversion = is_input
        .then(|| format!("impl<Source> From<Source> for {} where {input}: From<Source> {{\n    fn from(source: Source) -> Self {{ Self(Body::of(<{input}>::from(source))) }}\n}}", local(name)));
    let sources = apart.iter().map(|(record, _)| (*record).to_owned()).chain(sources(module, name, &accepted)).unique();
    let rows = iter::once(row(own, local(name), sources)).chain(apart.iter().map(|(record, _)| row("", record, [])));
    (rows.collect(), blocks.chain([conversion]).flatten().collect())
}

fn sources(module: Module<'_>, name: &str, accepted: &[&Case]) -> Vec<String> {
    let (annotations, catalog) = (module.annotations, module.catalog);
    let accepted = accepted.iter().map(|case| (case.label.as_str(), catalog.resolved(&case.annotation))).collect_vec();
    let child = annotations.children().map(|child| (child.parent.handle.as_str(), child.handle())).find(|(_, child)| accepted.iter().any(|(_, value)| catalog.handle(value) == Some(child)));
    let tag = annotations.builders.iter().flat_map(Builder::parameters).find_map(|parameter| {
        let Some(Conversion::Linked(tag)) = annotations.conversion(parameter) else { return None };
        (catalog.accepted(parameter).row()?.declared()? == name).then_some(tag)
    });
    let tagged = |source: String| tag.map_or_else(|| source.clone(), |tag| format!("{source} => {tag:?}"));
    let sources = accepted.into_iter().flat_map(|(label, value)| match (&value.0, catalog.target(value)) {
        (Shape::Named(own), Some(Target::Handle)) => match &child {
            Some((parent, child)) if own == parent && label != local(own) => vec![tagged(format!("{} as {}", path(module, own), path(module, child)))],
            Some((_, child)) if own == child => handles(module, own).into_iter().map(tagged).collect(),
            _ if annotations.built(own).is_some_and(Builder::is_recorded) => handles(module, own).into_iter().map(tagged).collect(),
            _ => handles(module, own),
        },
        (Shape::Scalar(Scalar::Integer(_)), _) => ["i32", "i64", "u16", "u32"].map(str::to_owned).to_vec(),
        (Shape::Scalar(Scalar::String), _) => ["&str", "String"].map(str::to_owned).to_vec(),
        (Shape::Any | Shape::Scalar(_) | Shape::Tuple { .. }, _) | (Shape::Named(_), None | Some(Target::Key(_) | Target::Tree)) => vec![spelled(module, value)],
        _ => Vec::new(),
    });
    sources.collect()
}

fn key(module: Module<'_>, request: &str) -> (Vec<String>, Vec<String>) {
    let description = format!("A request of the same app, by its handle or by the key the app gives it, for `{}`.", variable(local(request)));
    let sources = ["&str", "String"].map(str::to_owned).into_iter().chain(handles(module, request));
    (vec![row(&documentation("", Some(&description)), local(&key_name(request)), sources)], Vec::new())
}

// --- [HANDLES]

fn groups(module: Module<'_>) -> impl Iterator<Item = String> {
    let apart = Module { name: Some(""), ..module };
    let groups = module.annotations.builders.iter().rev().flat_map(|built| built.options.iter().into_group_map_by(|parameter| parameter.group()));
    let groups = groups.filter_map(|(group, options)| Some((group?, options))).collect::<BTreeMap<_, _>>();
    groups.into_iter().filter_map(move |(group, options)| {
        let setters = options.into_iter().map(|parameter| option(apart, "", parameter, ""));
        Some(format!("{}\n\npub(crate) use {group};", block(&format!("macro_rules! {group}"), block("() =>", setters).map(|setters| format!("{setters};")))?))
    })
}

fn option(module: Module<'_>, owner: &str, parameter: &Parameter, declaring: &str) -> String {
    setter(module, owner, &parameter.key, parameter.description(), module.catalog.accepted(parameter), declaring)
}

fn outputs(module: Module<'_>, given: Option<&Outputs>, taken: &[String]) -> Vec<String> {
    let fields = given.into_iter().flat_map(|given| &given.fields);
    let fields = fields.map(|(field, encoding)| {
        let name = variable(field);
        let name = if taken.contains(&name) { format!("{name}_output") } else { name };
        format!("pub fn {name}(&self) -> {} {{ self.0.output({field:?}) }}", marked(module, "Expression", if encoding.is_public() { "Public" } else { "Private" }))
    });
    fields.collect()
}

fn child(module: Module<'_>, own: Child<'_>) -> (Vec<String>, Vec<String>) {
    let (handle, owner) = (own.handle(), path(module, &own.parent.handle));
    let (name, [named, unnamed]) = (local(&handle), ["Named", "Unnamed"].map(|mark| path(module, mark)));
    let documentation = documentation("", Some(&own.description(&variable(&own.parent.name()))));
    let selected = ["str", "String"].map(|key| {
        let part = format!("{name}<{named}>");
        format!(
            "impl {}Selection<{owner}> for {key} {{\n    type Selected = {part};\n\n    fn select(&self, owner: &{owner}) -> {part} {{ {name}(owner.0.child({:?}, self)) }}\n}}",
            scope(module),
            own.kind
        )
    });
    let blocks = [
        block(&format!("impl {name}"), [REQUESTED_ADDRESS.to_owned()]),
        block(&format!("impl {name}<{named}>"), [ADDRESS.to_owned()]),
        block(&format!("impl<Name> {name}<Name>"), outputs(module, own.outputs, &[])),
        block(&format!("impl From<&{owner}> for {name}"), [format!("fn from(owner: &{owner}) -> Self {{ Self(owner.0.only_child({:?}, {:?}, {:?})) }}", own.field, own.kind, own.implied)]),
        block(&format!("impl From<{owner}> for {name}"), [format!("fn from(owner: {owner}) -> Self {{ (&owner).into() }}")]),
    ];
    (vec![row(&documentation, &format!("{name}<Name = {unnamed}>"), [format!("{name}<{named}>")])], blocks.into_iter().flatten().chain(selected).collect())
}

fn handle(module: Module<'_>, built: &Builder) -> (Vec<String>, Vec<String>) {
    let (name, builder) = (local(&built.handle), variable(&built.name()));
    let options = built.parameters().filter(|parameter| !is_argument(built, parameter)).chain(&built.parts).collect_vec();
    let address = match (built.identity(), &built.outputs) {
        (Some(_), _) => Some(ADDRESS),
        (None, Some(_)) => Some(REQUESTED_ADDRESS),
        (None, None) => None,
    };
    let groups = options.iter().filter_map(|parameter| parameter.group()).unique().map(|group| format!("crate::{group}! {{}}"));
    let setters = options.iter().filter(|parameter| parameter.group().is_none()).map(|parameter| {
        let is_declared = matches!(parameter.role(), Some(Annotation::Rows(_))) || built.parts.iter().any(|part| part.key == parameter.key);
        option(module, name, parameter, &if is_declared { format!(".declaring({:?})", parameter.key) } else { String::new() })
    });
    let select = module.annotations.child(built).map(|_| {
        let text = documentation("", Some("Take a part of it for another place: a request or a setting by its handle, or a process by its name."));
        format!("{text}pub fn select<Part: {}Selection<Self> + ?Sized>(&self, part: &Part) -> Part::Selected {{ part.select(self) }}", scope(module))
    });
    let taken = options.iter().map(|parameter| method(&parameter.key)).collect_vec();
    let own = groups.chain(setters).chain(select);
    let read = address.map(str::to_owned).into_iter().chain(outputs(module, built.outputs.as_ref(), &taken));
    let is_lent = module.annotations.builders.iter().filter_map(|granted| original(module, granted)).any(|lent| lent.handle == built.handle);
    let (declared, blocks) = match (module.is_told_by_name(built), is_lent) {
        (true, _) => (format!("{name}<Name = {}>", path(module, "Named")), vec![block(&format!("impl<Name> {name}<Name>"), read.chain(own))]),
        (false, true) => (format!("{name}<Origin = ()>"), vec![block(&format!("impl {name}"), own), block(&format!("impl<Origin> {name}<Origin>"), read)]),
        (false, false) => (name.to_owned(), vec![block(&format!("impl {name}"), read.chain(own))]),
    };
    let parts = module.annotations.rows(built).flat_map(|rows| match rows.definition {
        Some(definition) => module.catalog.handles(definition).flat_map(|own| handles(module, own)).collect_vec(),
        None => ["Private", "Public"].map(|level| marked(module, "Setting", level)).to_vec(),
    });
    let parts = parts.unique().join(", ");
    let parts = (!parts.is_empty()).then(|| format!("{}declaration::parts! {{ {name}: {parts} }}", scope(module)));
    (vec![row("", &format!("{declared} by {builder}"), [])], blocks.into_iter().flatten().chain(parts).collect())
}

// --- [FUNCTIONS]

fn function(module: Module<'_>, built: &Builder) -> String {
    let (scope, name, handle) = (scope(module), variable(&built.name()), local(&built.handle));
    let head = format!("#[track_caller]\npub fn {name}");
    let description = built.description.as_deref();
    if built.is_recorded() {
        let (own, mark) = original(module, built).map_or_else(|| (handle.to_owned(), String::new()), |original| (path(module, &original.handle), format!("<{}>", path(module, "Granted"))));
        return format!("{}{head}(address: impl Into<String>) -> {own}{mark} {{ {own}(Body::granted(address)) }}", documentation("", description));
    }
    let arguments = built.parameters().filter(|parameter| is_argument(built, parameter)).map(|parameter| Argument::converted(module, built, parameter)).collect_vec();
    let constants = built.constants.iter().map(|constant| format!(".set({:?}, {:?})", constant.key, module.version)).join("");
    let segment = built.outputs.as_ref().map(|outputs| &outputs.segment);
    let start = format!("(Body::declared({name:?}, {:?}, {segment:?}){constants}", built.tag);
    if built.is_expression {
        let level = arguments.iter().filter_map(|argument| argument.level.clone()).reduce(|level, next| format!("<{level} as {scope}Secrecy>::With<{next}>"));
        let expression = path(module, "Expression");
        return constructor(&head, description, &arguments, &format!("{expression}{}", level.map_or_default(|level| format!("<{level}>"))), &format!("{expression}{start}"));
    }
    constructor(&head, description, &arguments, &format!("{handle}{}", if module.is_told_by_name(built) { "<Naming::Form>" } else { "" }), &format!("{handle}{start}"))
}
