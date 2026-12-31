use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::resource::connection::Encoding;
use zirbana::schema::{Annotation, Outputs};

use crate::builders::annotations::{Builder, Conversion, Parameter};
use crate::builders::declarations::{Admitted, Target, split_qualified};
use crate::builders::{Content, Module, Syntax};
use crate::types::{Body, Case, Declaration, Type, Word};
use crate::typescript::{self, documentation, identifier, indented, literal_key, member, object, text};

// --- [VALUES] --------------------------------------------------------------------------

const SPELLING: typescript::Spelling = typescript::Spelling { json: "object | boolean" };

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct TypeScript;

impl Syntax for TypeScript {
    fn header(&self) -> &'static str {
        "// Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.

// --- [DECLARATIONS] --------------------------------------------------------------------

"
    }

    fn parameters(&self, builder: &Builder) -> Vec<String> {
        let rest = has_options_apart(builder).then_some("options").into_iter().chain(builder.parts.first().map(|_| "declarations"));
        builder.arguments.iter().map(|argument| argument_identifier(argument.name())).chain(rest.map(str::to_owned)).collect()
    }

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)> {
        let types = module.types().filter(|(name, _)| !module.catalog.is_anonymous(name)).map(|(name, own)| Spelling(module).declaration(name, own));
        let children = module.children().map(|child| {
            interface(split_qualified(&child.handle()).1, &child.description(&child.parent.name()), &format!("values.Declared<{}>", text(child.definition)), &output_members(child.outputs))
        });
        let body = types.chain(children).chain(module.builders().map(|built| builder(module, built))).join("\n\n");
        let referenced = module.referenced();
        let others = module.others().filter(|other| referenced.contains(other)).map(|other| format!("import type * as {} from \"#{}\";\n", other.unwrap_or("definition"), stem(module, other)));
        let values = "import { build } from \"#values\";\nimport type * as values from \"#values\";\n".to_owned();
        let is_expressive = module.types().any(|(name, _)| matches!(module.catalog.targets.get(name), Some(Target::Expression { .. })));
        let exports = is_expressive.then(|| "export { type Encoding, type Entry, join, type Output, type Public, type Setting, setting } from \"#values\";\n".to_owned());
        let recorded = module.others().flatten().filter(|_| module.name.is_none()).filter(|&other| is_recorded(module, Some(other)));
        let recorded = recorded.map(|other| format!("export {{ {other} }} from \"#{}\";\n", stem(module, Some(other))));
        let provided = module.name.map(|provider| format!("\nexport const {provider} = {{ {} }};\n", module.builders().map(function_identifier).join(", ")));
        let source = others.chain([values]).chain(exports).chain(recorded).chain([format!("\n{body}\n")]).chain(provided).collect();
        vec![(PathBuf::from(stem(module, module.name)).with_extension("ts"), source)]
    }
}

#[derive(Clone, Copy)]
struct Spelling<'builders>(Module<'builders>);

impl Spelling<'_> {
    fn annotation(self, value: &Type) -> String { SPELLING.spelled(value, &|name| self.target(name)) }

    fn body(self, body: &Body) -> String { SPELLING.body(&self.0.catalog.types, body, &|name| self.target(name)) }

    fn target(self, name: &str) -> String {
        let catalog = self.0.catalog;
        match (catalog.targets.get(name), catalog.body(name)) {
            (Some(Target::Key(request)), _) => format!("string | {}", self.named(request)),
            (Some(Target::Expression { name, admitted: Admitted::Public }), _) => format!("{}<values.Public>", self.named(name)),
            (Some(Target::Expression { name, admitted: Admitted::Unnamed }), _) => format!("{} | values.Entry<values.Encoding>", self.named(name)),
            (None, Some(body)) if catalog.is_anonymous(name) => self.body(body),
            (Some(Target::Handle | Target::Tree | Target::Expression { admitted: Admitted::Named, .. }) | None, _) => self.named(name),
        }
    }

    fn named(self, name: &str) -> String { self.0.spelled(name, "definition") }

    fn declaration(self, name: &str, Declaration { description, body, .. }: &Declaration) -> String {
        let local = split_qualified(name).1;
        let declared = match (self.0.catalog.targets.get(name), body) {
            (Some(Target::Expression { .. }), _) => format!("{local}<Type extends values.Encoding = values.Encoding> = values.Literals[Type] | values.Output<Type>"),
            (Some(Target::Tree), Body::Alias(leaf)) => {
                let leaf = self.annotation(leaf);
                format!("{local}<Type extends values.Encoding = values.Encoding> = {leaf}<Type> | bigint | null | ReadonlyArray<{local}<Type>> | {{ readonly [key: string]: {local}<Type> }}")
            }
            (_, body) => format!("{local} = {}", self.body(body)),
        };
        format!("{}export type {declared};", documentation("", description.as_deref()))
    }
}

struct Keyed<'builders> {
    key: &'builders str,
    name: String,
    constraint: String,
    default: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn stem(module: Module<'_>, name: Option<&str>) -> String {
    match name {
        None => "definition".to_owned(),
        Some(own) if is_recorded(module, name) => own.to_owned(),
        Some(provider) => format!("providers/{provider}"),
    }
}

fn is_recorded(module: Module<'_>, name: Option<&str>) -> bool { module.annotations.builders.iter().any(|built| built.module() == name && built.is_recorded()) }

fn function_identifier(built: &Builder) -> String { identifier(built.name()) }

fn argument_identifier(word: &str) -> String { identifier(word.to_lower_camel_case()) }

fn generic_identifier(key: &str) -> String { identifier(key.to_upper_camel_case()) }

fn applied(name: &str, arguments: &[String]) -> String { if arguments.is_empty() { name.to_owned() } else { format!("{name}<{}>", arguments.join(", ")) } }

fn has_required_options(built: &Builder) -> bool { built.options.iter().any(|option| option.is_required) }

fn has_options_apart(built: &Builder) -> bool { !built.options.is_empty() && (built.parts.is_empty() || has_required_options(built)) }

fn interface(name: &str, description: &str, base: &str, members: &[String]) -> String {
    let members = if members.is_empty() { String::new() } else { format!("\n{}\n", indented(&members.join("\n"))) };
    format!("{}export interface {name} extends {base} {{{members}}}", documentation("", Some(description)))
}

// --- [HANDLES]

fn output_members(outputs: Option<&Outputs>) -> Vec<String> {
    outputs.into_iter().flat_map(|outputs| &outputs.fields).map(|(field, encoding)| format!("readonly {}: values.Output<{}>;", literal_key(field), json!(encoding))).collect()
}

fn handle(module: Module<'_>, built: &Builder, keyed: &[Keyed<'_>]) -> String {
    let (local, spelling, child) = (split_qualified(&built.handle).1, Spelling(module), module.annotations.child(built));
    let brand = text(&built.qualified(&built.name()));
    let selections = module.annotations.rows(built).map(|rows| {
        let row = rows.definition.map_or_else(|| "values.Setting".to_owned(), |definition| spelling.named(definition));
        format!("{}{}<Row extends {row}>(row: Row): Row;", documentation("", Some(&rows.description())), literal_key(rows.word))
    });
    let children = child.map(|child| format!("readonly {}: {{ readonly [key: string]: {} }};", literal_key(child.field), spelling.named(&child.handle())));
    let members = output_members(built.outputs.as_ref()).into_iter().chain(children).chain(selections).collect_vec();
    let description = built.description.as_deref().unwrap_or_default();
    let (name, base) = match built.naming() {
        Some(_) => (format!("{local}<Named extends boolean = boolean>"), format!("values.Declared<{brand}, Named>")),
        None => (local.to_owned(), format!("values.Declared<{brand}>")),
    };
    let narrowed = (!keyed.is_empty()).then(|| {
        let parameters = keyed.iter().map(|Keyed { name, constraint, .. }| format!("{name} extends {constraint}")).collect_vec();
        let rows = module.annotations.rows(built).map(|rows| format!("readonly {}: {}", literal_key(&rows.parameter.key), generic_identifier(&rows.parameter.key))).join("; ");
        let entries = child.map(|child| format!("readonly {}: {{ readonly [Key in {}]: {} }};", literal_key(child.field), generic_identifier(child.field), spelling.named(&child.handle())));
        interface(&applied(&format!("{local}With"), &parameters), description, &format!("{local}, values.Carrying<{{ {rows} }}>"), entries.as_slice())
    });
    iter::once(interface(&name, description, &base, &members)).chain(narrowed).join("\n\n")
}

// --- [OPTIONS]

fn keyed_options<'builders>(module: Module<'builders>, built: &'builders Builder) -> Vec<Keyed<'builders>> {
    let children = module.annotations.child(built).map(|child| (child.field, "string".to_owned(), text(child.implied)));
    let rows = module.annotations.rows(built).map(|rows| (rows.parameter.key.as_str(), Spelling(module).annotation(module.catalog.accepted(rows.parameter)), "Record<never, never>".to_owned()));
    children.into_iter().chain(rows).map(|(key, constraint, default)| Keyed { key, name: generic_identifier(key), constraint, default }).collect()
}

fn selected<'builders>(module: Module<'builders>, built: &Builder) -> Option<&'builders Builder> {
    let source = built.arguments.iter().find_map(|argument| module.origin(module.catalog.accepted(argument)))?;
    built.options.iter().any(|option| selects(module, source, option)).then_some(source)
}

fn selects(module: Module<'_>, source: &Builder, option: &Parameter) -> bool { module.annotations.rows(source).any(|rows| rows.parameter.key == option.key) }

fn option_type(module: Module<'_>, option: &Parameter, keyed: &[Keyed<'_>], source: Option<&Builder>) -> String {
    let (spelling, accepted) = (Spelling(module), module.catalog.accepted(option));
    let own = keyed.iter().find(|own| own.key == option.key);
    match (accepted.row(), own) {
        (Some(row), Some(Keyed { name, .. })) if matches!(option.role(), Some(Annotation::Children { .. })) => format!("{{ readonly [Key in {name}]: {} }}", spelling.annotation(row)),
        (_, Some(own)) => own.name.clone(),
        (Some(row), None) if source.is_some_and(|source| selects(module, source, option)) => {
            let rows = format!("values.RowsOf<Given, {}>", text(&option.key));
            let row = match (module.catalog.target(row), module.catalog.choice(row)) {
                (Some(Target::Expression { name, .. }), _) => format!("{0}<values.EncodingOf<{rows}[Key]>> | values.Entry<values.EncodingOf<{rows}[Key]>>", spelling.named(name)),
                (None, Some((_, cases))) => substitutes(module, cases, &rows),
                (..) => spelling.annotation(row),
            };
            format!("{{ readonly [Key in keyof {rows}]?: {row} }}")
        }
        (_, None) => spelling.annotation(accepted),
    }
}

fn substitutes(module: Module<'_>, cases: &[Case], requests: &str) -> String {
    let (recorded, others): (Vec<_>, Vec<_>) =
        cases.iter().map(|case| (&case.annotation, module.origin(&case.annotation).filter(|built| built.is_recorded()))).partition(|(_, recorded)| recorded.is_some());
    let segment = |built: &Builder| built.outputs.as_ref().map(|outputs| outputs.segment.clone());
    let kinds = module.annotations.builders.iter().filter(|built| built.tag.is_some()).filter_map(|request| {
        let own = recorded.iter().find_map(|(_, own)| own.filter(|own| segment(own) == segment(request)))?;
        Some(member(&request.qualified(&request.name()), None, true, &Spelling(module).named(&own.handle)))
    });
    let substitute = (!recorded.is_empty()).then(|| format!("values.Substitute<{}, {requests}[Key]>", object(&kinds.collect_vec())));
    others.into_iter().map(|(annotation, _)| Spelling(module).annotation(annotation)).chain(substitute).join(" | ")
}

// --- [BUILDERS]

fn alternatives(members: &[String]) -> String {
    match members {
        [only] => format!("{only}[]"),
        [_, _] | [_, _, _] => format!("({})[]", members.join(" | ")),
        members => format!("(\n{}\n)[]", indented(&members.iter().map(|member| format!("| {member}")).join("\n"))),
    }
}

fn documented(built: &Builder, arguments: &[Parameter]) -> String {
    let described = arguments.iter().filter_map(|argument| Some(format!("@param {} {}", argument_identifier(argument.name()), argument.description()?)));
    let options = if has_required_options(built) { "" } else { ", and one object with its options" };
    let composed = built.parts.first().map(|_| format!("@param declarations What it holds, as the builders return it{options}."));
    let described = Some(described.chain(composed).join("\n")).filter(|described| !described.is_empty());
    documentation("", Some(&built.description.clone().into_iter().chain(described).join("\n\n")))
}

fn call_metadata(module: Module<'_>, built: &Builder) -> Value {
    let naming = built.naming().map(|argument| &argument.key);
    let converted = built.parameters().filter_map(|parameter| match module.annotations.conversion(parameter)? {
        Conversion::Address(_) | Conversion::Rows => None,
        conversion @ (Conversion::Copied { .. } | Conversion::Linked(_) | Conversion::Sole | Conversion::Tree) => Some((parameter.key.clone(), json!(conversion))),
    });
    let declared = built.parts.iter().filter_map(|part| Some((module.origin(module.part(part))?.kind(), if part.is_list() { json!([part.key]) } else { json!(part.key) })));
    let rows = module.annotations.rows(built).map(|rows| (rows.word.to_owned(), json!({ "field": rows.parameter.key, "kind": rows.definition.unwrap_or(rows.word) })));
    let fields = [
        ("builder", json!(built.qualified(&function_identifier(built)))),
        ("kind", json!(built.kind())),
        ("tag", json!(built.tag)),
        ("arguments", built.arguments.iter().map(|argument| &argument.key).filter(|key| naming != Some(*key)).cloned().collect()),
        ("leading", json!(naming)),
        ("identity", json!(built.identity().map(|(parameter, kind)| (&parameter.key, kind)))),
        ("shared", json!(built.shared().map(|(parameter, kind)| (&parameter.key, kind)))),
        ("isValue", built.is_expression.then_some(true).into()),
        ("constants", built.constants.iter().map(|constant| (constant.key.clone(), Value::from(module.version))).collect()),
        ("declarations", declared.collect()),
        ("converted", converted.collect()),
        ("children", json!(module.annotations.child(built))),
        ("outputs", json!(built.outputs)),
        ("rows", rows.collect()),
    ];
    fields.into_iter().filter(|(_, value)| ![json!(null), json!([]), json!({})].contains(value)).map(|(key, value)| (key.to_owned(), value)).collect()
}

fn field_encodings(module: Module<'_>, words: &[Word]) -> String {
    let union = |encodings: BTreeSet<String>| if encodings.is_empty() { "values.Encoding".to_owned() } else { encodings.iter().join(" | ") };
    let row = |field: &str, encodings: BTreeSet<String>| format!("readonly {}: {};", literal_key(field), union(encodings));
    let spelled = |encoding: Encoding| json!(encoding).to_string();
    let any = words.iter().map(|word| row(&word.text, module.encodings().filter(|(_, field, _)| *field == word.text).map(|(_, _, encoding)| spelled(encoding)).collect())).join("\n");
    let kinds = module.encodings().map(|(kind, field, encoding)| (kind, (field, spelled(encoding)))).into_group_map().into_iter().sorted();
    let kinds = kinds.map(|(kind, fields)| {
        let fields = fields.into_iter().into_group_map().into_iter().sorted().map(|(field, encodings)| row(field, encodings.into_iter().collect())).join("\n");
        format!("readonly {}: {{\n{}\n}};", literal_key(kind), indented(&fields))
    });
    let blocks = [("any", any), ("kinds", kinds.collect_vec().join("\n"))].map(|(name, rows)| format!("readonly {name}: {{\n{}\n}};", indented(&rows)));
    indented(&blocks.join("\n"))
}

fn builder(module: Module<'_>, built: &Builder) -> String {
    let (name, exported, spelling) = (&function_identifier(built), if module.name.is_none() { "export " } else { "" }, Spelling(module));
    let (keyed, source, local) = (keyed_options(module, built), selected(module, built), split_qualified(&built.handle).1);
    let accepted = |parameter: &Parameter| spelling.annotation(module.catalog.accepted(parameter));
    let given = source.map(|source| spelling.named(&source.handle)).map(|handle| Keyed { key: "", name: "Given".to_owned(), constraint: handle.clone(), default: handle });
    let open = iter::chain(&keyed, &given).collect_vec();
    let alias = format!("{local}Options");

    let options = built.options.first().map(|_| {
        let parameters = open.iter().map(|Keyed { name, constraint, .. }| format!("{name} extends {constraint} = {constraint}")).collect_vec();
        let members = built.options.iter().map(|option| member(&option.key, option.description(), option.is_required, &option_type(module, option, &keyed, source))).collect_vec();
        format!("export type {} = {}{};", applied(&alias, &parameters), object(&members), if built.parts.is_empty() { "" } else { " & values.Undeclared" })
    });
    let stated = applied(&alias, &open.iter().map(|own| own.name.clone()).collect_vec());
    let apart = has_options_apart(built).then(|| format!("options{}: {stated}", if has_required_options(built) { "" } else { "?" }));
    let composed = built.parts.first().map(|_| {
        let members = built.parts.iter().map(|part| spelling.annotation(module.part(part))).chain(options.as_ref().filter(|_| !has_options_apart(built)).map(|_| stated.clone())).collect_vec();
        format!("...declarations: {}", alternatives(&members))
    });

    let contents = module.contents(built).collect_vec();
    let variable = |argument: &Parameter| generic_identifier(&argument.key);
    let selection = contents.iter().find_map(|(field, content)| {
        let Content::Selection(words) = content else { return None };
        Some((built.arguments.iter().find(|argument| contents.iter().all(|(own, _)| own.key != argument.key))?, *field, *words))
    });
    let encodings = selection.map(|(address, field, words)| {
        let description = documentation("", Some(&format!("Encoding of each field, for any object and for each kind that `{}` can name.", argument_identifier(address.name()))));
        format!("{description}export interface {}Encodings {{\n{}\n}}", variable(field), field_encodings(module, words))
    });
    let inputs = contents.iter().filter(|(_, content)| matches!(content, Content::Expression)).map(|(argument, _)| (variable(argument), *argument)).collect_vec();
    let values = inputs.iter().enumerate().map(|(index, (input, argument))| {
        let compatible = inputs.first().filter(|_| index > 0).map(|(first, _)| format!("<values.Compatible<values.EncodingOf<{first}>>>"));
        let entry = compatible.as_deref().unwrap_or("<values.Encoding>");
        format!("const {input} extends {}{} | values.Entry{entry}", accepted(argument), compatible.as_deref().unwrap_or_default())
    });
    let closed = open.iter().map(|Keyed { name, constraint, default, .. }| format!("{name} extends {constraint} = {default}"));
    let read = selection.iter().flat_map(|(address, field, _)| {
        let (from, name) = (variable(address), variable(field));
        [format!("const {from} extends {}", accepted(address)), format!("const {name} extends keyof values.EncodingsAt<{name}Encodings, {from}>")]
    });
    let generics = closed.chain(values).chain(read).collect_vec();

    let result = |is_named: Option<bool>, serialized: Option<Encoding>| match (is_named, serialized.or_else(|| built.encoding())) {
        (Some(is_named), _) if !built.is_expression => format!("{local}<{is_named}>"),
        (None, _) if !built.is_expression && keyed.is_empty() => local.to_owned(),
        (None, _) if !built.is_expression => applied(&format!("{local}With"), &keyed.iter().map(|own| own.name.clone()).collect_vec()),
        (_, None) if let Some((address, field, _)) = selection => format!("values.Output<Extract<values.EncodingsAt<{0}Encodings, {1}>[{0}], values.Encoding>>", variable(field), variable(address)),
        (_, None) if inputs.is_empty() => "values.Output<values.Encoding>".to_owned(),
        (_, None) => format!("values.Derived<{}>", inputs.iter().map(|(input, _)| input).join(" | ")),
        (Some(false), Some(encoding)) => format!("values.Entry<{}>", json!(encoding)),
        (_, Some(encoding)) => format!("values.Output<{}>", json!(encoding)),
    };
    let is_serialized = contents.iter().any(|(_, content)| matches!(content, Content::Tree));
    let serialized = if is_serialized { [Encoding::Text, Encoding::Secret].map(Some).to_vec() } else { vec![None] };
    let signatures = built.forms().into_iter().cartesian_product(serialized).map(|((taken, is_named), serialized)| {
        let parameters = taken.iter().map(|argument| {
            let origin = module.origin(module.catalog.accepted(argument));
            let own = match module.content(built, argument) {
                _ if origin.zip(source).is_some_and(|(origin, source)| origin.handle == source.handle) => "Given".to_owned(),
                Some(Content::Expression | Content::Selection(_)) => variable(argument),
                None if selection.is_some_and(|(address, ..)| address.key == argument.key) => variable(argument),
                Some(Content::Tree) if serialized.is_some_and(Encoding::is_public) => format!("{}<values.Public>", accepted(argument)),
                None if module.takes_named(argument) => format!("{}<true>", accepted(argument)),
                Some(Content::Tree) | None => accepted(argument),
            };
            format!("{}{}: {own}", argument_identifier(argument.name()), if argument.is_required || is_named == Some(true) { "" } else { "?" })
        });
        let parameters = parameters.chain(apart.clone()).chain(composed.clone()).join(", ");
        format!("{}{exported}function {}({parameters}): {};", documented(built, taken), applied(name, &generics), result(is_named, serialized))
    });
    let signatures = signatures.collect_vec().join("\n");
    let implementation = format!("{exported}function {name}(...stated: unknown[]): unknown {{\n    return build({}, stated);\n}}", call_metadata(module, built));
    let declared = (!built.is_expression).then(|| handle(module, built, &keyed));
    options.into_iter().chain(encodings).chain(declared).chain([format!("{signatures}\n{implementation}")]).join("\n\n")
}
