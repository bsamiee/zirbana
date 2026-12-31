use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use genco::lang::python;
use genco::{quote, tokens};
use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use serde_json::json;
use strum::VariantArray;
use zirbana::names::python_identifier;
use zirbana::resource::connection::Interface;
use zirbana::schema::Outputs;

use crate::builders::annotations::Child;
use crate::builders::declarations::{Admitted, Target, quoted, split_qualified};
use crate::builders::resolution::{Builder, Conversion, Parameter};
use crate::builders::{Module, Syntax};
use crate::python::{Member, documentation, is_plain, typed_dict, union};
use crate::source::format_line;
use crate::types::{Body, Declaration, Field, Shape, Type};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Python;

impl Syntax for Python {
    fn header(&self) -> &'static str {
        r#""""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

"#
    }

    fn parameters(&self, builder: &Builder) -> Vec<String> {
        builder.parameters().map(|parameter| python_identifier(&parameter.argument)).chain(builder.parts.first().map(|_| "declarations".to_owned())).collect()
    }

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)> {
        let apart = Module { name: Some("_records"), ..module };
        let written = module.types().filter(|(name, own)| !module.catalog().is_anonymous(name) || own.body.fields().is_some());
        let (records, types): (Vec<_>, Vec<_>) = written.partition_map(|(name, own)| {
            let is_apart = module.name.is_none() && own.body.fields().is_some();
            if is_apart { Either::Left((split_qualified(name).1.to_owned(), Spelling(apart).declaration(name, own))) } else { Either::Right((name, own)) }
        });
        let is_expressive = types.iter().any(|(name, _)| matches!(module.catalog().targets.get(*name), Some(Target::Expression { .. })));
        let types = types.into_iter().flat_map(|(name, own)| iter::once((split_qualified(name).1.to_owned(), Spelling(module).declaration(name, own))).chain(variants(module, name, own)));
        let children = module.children().map(|(child, outputs)| {
            let summary = child.description(&python_identifier(&child.builder));
            let local = split_qualified(&child.handle()).1.to_owned();
            (local.clone(), class(&local, &summary, "_values.Declaration", &output_members(module, outputs)))
        });
        let builders = module.builders().flat_map(|built| [(split_qualified(&built.handle).1.to_owned(), handle(module, built)), (python_identifier(&built.name), builder_function(module, built))]);
        let declared = types.chain(children).chain(builders).collect_vec();

        let package = module.package;
        let connections = module.builders().any(|built| connection(built).is_some()).then_some("connections");
        let names = |items: &[(String, String)]| items.iter().map(|(name, _)| name.clone()).collect_vec();
        let passed = [
            (package.to_owned(), module.others().flatten().chain(connections).map(str::to_owned).collect()),
            (format!("{package}._lists"), vec!["ListOf".to_owned()]),
            (format!("{package}._records"), names(&records)),
            (format!("{package}._values"), if is_expressive { ["Field", "Join", "Setting", "join", "setting"].map(str::to_owned).to_vec() } else { Vec::new() }),
        ];
        let passed = passed.into_iter().filter(|(_, names)| module.name.is_none() && !names.is_empty()).collect_vec();
        let exports = names(&declared).into_iter().chain(passed.iter().flat_map(|(_, names)| names.clone())).collect::<BTreeSet<_>>();
        let imports = passed.iter().map(|(source, names)| format!("lazy from {source} import {}\n", names.join(", "))).join("");
        let own = file(module, &format!("from {package} import _values\n{imports}"), &exports, &declared);
        iter::once(own).chain((!records.is_empty()).then(|| file(apart, "", &names(&records).into_iter().collect(), &records))).collect()
    }
}

#[derive(Clone, Copy)]
struct Spelling<'builders>(Module<'builders>);

impl Spelling<'_> {
    fn annotation(self, value: &Type) -> String { format_line(&self.spell(value)) }

    fn spell(self, value: &Type) -> python::Tokens {
        value.render(&|shape| match shape {
            Shape::List { item, .. } => quote!(ListOf[$item]),
            Shape::Map { values, .. } => quote!(Mapping[str, $values]),
            Shape::Tuple { items, .. } => quote!(ListOf[$(union(items.into_iter().unique()))]),
            shape => crate::python::Spelling { json: "Mapping[str, object] | bool", is_deferred: true }.spell(shape, |name| quote!($(self.target(&name)))),
        })
    }

    fn target(self, name: &str) -> String {
        let catalog = self.0.catalog();
        match (catalog.targets.get(name), catalog.body(name)) {
            (Some(Target::Key(request)), _) => format!("str | {}", self.named(request)),
            (Some(Target::Word(word)), _) => format!("Literal[{}]", quoted(&word.text)),
            (Some(Target::Expression { name, admitted: Admitted::Public }), _) => self.named(&format!("Public{name}")),
            (Some(Target::Expression { admitted: Admitted::Unnamed, .. }), _) => self.named("Entry"),
            (None, Some(body)) if catalog.is_anonymous(name) && body.fields().is_none() => self.body(body),
            (Some(Target::Handle | Target::Tree | Target::Expression { admitted: Admitted::Named, .. }) | None, _) => self.named(name),
        }
    }

    fn named(self, name: &str) -> String {
        match split_qualified(name) {
            (own, local) if own == self.0.name => local.to_owned(),
            (own, local) => format!("{}.{local}", own.unwrap_or(self.0.package)),
        }
    }

    fn body(self, body: &Body) -> String {
        match body {
            Body::Alias(value) => self.annotation(value),
            Body::Words { words, .. } => format!("Literal[{}]", words.iter().map(|word| quoted(&word.text)).join(", ")),
            Body::Union(union) => {
                let values = union.cases.iter().map(|case| &case.annotation);
                let (words, rest): (Vec<_>, Vec<_>) =
                    values.partition_map(|value| self.0.catalog().word(value).map_or_else(|| Either::Right(self.annotation(value)), |word| Either::Left(quoted(&word.text))));
                let words = (!words.is_empty()).then(|| format!("Literal[{}]", words.join(", ")));
                words.into_iter().chain(rest).unique().join(" | ")
            }
            Body::Record { .. } => "Mapping[str, object]".to_owned(),
        }
    }

    fn declaration(self, name: &str, own: &Declaration) -> String {
        let local = split_qualified(name).1;
        let summary = translate(self.0, own.description.as_deref().unwrap_or_default());
        let target = match (self.0.catalog().targets.get(name), &own.body) {
            (Some(Target::Expression { .. }), body) => expression(self.0, name, &body.annotations(), false),
            (Some(Target::Tree), body) => tree(local, &body.annotations().into_iter().map(|leaf| self.annotation(leaf)).join(" | ")),
            (_, Body::Record { fields, .. }) => return self.record(local, &summary, fields),
            (_, Body::Words { words, .. }) => listed(format!("type {local} = ").len(), "Literal[", &words.iter().map(|word| quoted(&word.text)).collect_vec(), "]"),
            (_, body) => self.body(body),
        };
        format!("type {local} = {target}\n{}", docstring(0, &summary))
    }

    fn record(self, name: &str, summary: &str, fields: &[Field]) -> String {
        let descriptions = fields.iter().map(|field| field.description.as_deref().map(|text| translate(self.0, text))).collect_vec();
        let members = iter::zip(fields, &descriptions).map(|(Field { key, is_required, is_deprecated, annotation, .. }, description)| Member {
            key,
            description: description.as_deref(),
            is_required: *is_required,
            is_deprecated: *is_deprecated,
            annotation: if is_plain(key) { self.spell(annotation) } else { quote!($(tokens::quoted(self.annotation(annotation)))) },
        });
        let documented = Some(summary).filter(|text| !text.is_empty()).map(documentation);
        format!("{}\n", format_line(&typed_dict(name, "", documented, &members.collect_vec(), &quote!(, closed=True))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn file(module: Module<'_>, imports: &str, exports: &BTreeSet<String>, declared: &[(String, String)]) -> (PathBuf, String) {
    let root = module.name.map_or_else(String::new, |_| format!("lazy import {}\nlazy from {0}._lists import ListOf\n", module.package));
    let standard = "lazy from collections.abc import Mapping\nlazy from string.templatelib import Template\nlazy from typing import Any, Literal, NotRequired, overload, TypedDict\n";
    let exports = exports.iter().map(|name| quoted(name)).collect_vec();
    let body = declared.iter().map(|(_, item)| item).join("\n\n");
    let path = PathBuf::from("python").join(module.package).join(module.name.unwrap_or("__init__")).with_extension("py");
    (path, format!("{imports}{root}{standard}\n{}\n\n\n{body}", listed(0, "__all__ = [", &exports, "]")))
}

fn listed(column: usize, open: &str, items: &[String], close: &str) -> String {
    const LINE_LENGTH: usize = 120;
    let line = format!("{open}{}{close}", items.join(", "));
    if column + line.len() < LINE_LENGTH && !line.contains('\n') {
        line
    } else {
        let indentation = " ".repeat(column);
        format!("{open}\n{}{indentation}{close}", items.iter().map(|item| format!("{indentation}    {item},\n")).join(""))
    }
}

// --- [DOCSTRINGS]

fn docstring(column: usize, text: &str) -> String {
    let indentation = " ".repeat(column);
    let lines = text.lines().map(|line| line.trim_end().replace('\\', r"\\").replace('"', r#"\""#)).collect_vec();
    match lines.as_slice() {
        [] => String::new(),
        [line] => format!("{indentation}\"\"\"{line}\"\"\"\n"),
        [first, rest @ ..] => {
            let rest = rest.iter().map(|line| if line.is_empty() { "\n".to_owned() } else { format!("{indentation}{line}\n") }).join("");
            format!("{indentation}\"\"\"{first}\n{rest}{indentation}\"\"\"\n")
        }
    }
}

fn translate(module: Module<'_>, doc: &str) -> String {
    let is_name = |word: &str| module.schema.functions.iter().any(|built| built.name == word || built.qualified(&built.name) == word || built.fields().any(|field| field == word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(module: Module<'_>, built: &Builder) -> String {
    built.description.as_deref().map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&python_identifier(&built.name))), |doc| translate(module, doc))
}

fn documented(module: Module<'_>, built: &Builder, parameters: &[&Parameter]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = translate(module, parameter.description.as_deref()?).lines().join("\n        ");
        Some(format!("    {}: {text}", python_identifier(&parameter.argument)))
    });
    let described = described.collect_vec();
    iter::once(summary(module, built)).chain((!described.is_empty()).then(|| format!("Args:\n{}", described.join("\n")))).join("\n\n")
}

// --- [EXPRESSIONS]

fn variants(module: Module<'_>, name: &str, own: &Declaration) -> Vec<(String, String)> {
    let public = format!("Public{name}");
    let restriction = format!("`{name}` without a private value, for a place that everybody can read, such as a build argument.");
    let alias = |local: &str, value: &str, doc: &str| (local.to_owned(), format!("type {local} = {value}\n{}", docstring(0, doc)));
    match module.catalog().targets.get(name) {
        Some(Target::Expression { .. }) => {
            let values = own.body.annotations();
            let unnamed =
                values.iter().filter_map(|value| module.schema.built(module.catalog().handle(value))).filter(|built| built.naming().is_some()).map(|built| Spelling(module).named(&built.handle));
            let entry = iter::once(name.to_owned()).chain(unnamed).join(" | ");
            vec![
                alias("Entry", &entry, &format!("`{name}` for a place whose key names a value that has no name of its own, such as a setting of an app.")),
                alias(&public, &expression(module, name, &values, true), &restriction),
            ]
        }
        Some(Target::Tree) => vec![alias(&public, &tree(&public, &own.body.annotations().into_iter().flat_map(Type::names).map(|leaf| format!("Public{leaf}")).join(" | ")), &restriction)],
        _ => Vec::new(),
    }
}

fn tree(own: &str, leaf: &str) -> String { format!("{leaf} | float | None | Mapping[str, {own}] | ListOf[{own}]") }

fn expression(module: Module<'_>, name: &str, values: &[&Type], is_public: bool) -> String {
    let handles = values.iter().map(|value| (value, module.schema.built(module.catalog().handle(value)))).filter(|(_, built)| !(is_public && built.is_some_and(Builder::is_private)));
    let handles = handles.map(|(value, built)| {
        let contents = built.into_iter().flat_map(Builder::contents).filter_map(|argument| argument.accepted.declared());
        let selected = built.and_then(|built| module.selection(built)).map(|(_, words)| {
            let open = words.iter().filter(|word| module.is_public(&word.text)).map(|word| quoted(&word.text)).join(", ");
            if is_public { format!("Literal[{open}]") } else { "Any".to_owned() }
        });
        let contents = contents.map(|content| if is_public { format!("Public{content}") } else { "Any".to_owned() }).chain(selected).unique().join(" | ");
        let argument = match built.and_then(Builder::naming) {
            Some(_) => "[Literal[True]]".to_owned(),
            None if contents.is_empty() => String::new(),
            None => format!("[{contents}]"),
        };
        format!("{}{argument}", Spelling(module).annotation(value))
    });
    let outputs = module.schema.functions.iter().flat_map(|built| built.outputs.iter().chain(built.child().and_then(|(_, outputs)| outputs)));
    let encodings = outputs.flat_map(|outputs| outputs.fields.values()).filter(|encoding| encoding.is_public()).map(|encoding| json!(encoding).to_string()).sorted().dedup().join(", ");
    let (field, value) = if is_public { (format!("Literal[{encodings}]"), format!("Public{name}")) } else { ("Any".to_owned(), "Any".to_owned()) };
    let template = (!is_public).then(|| "Template".to_owned());
    handles.chain([format!("Field[{field}]"), format!("Join[{value}]"), format!("Setting[{value}]")]).chain(template).join(" | ")
}

// --- [HANDLES]

fn class(target: &str, summary: &str, bases: &str, members: &[String]) -> String {
    let members = members.iter().map(|member| format!("{member}\n")).join("");
    format!("class {target}({bases}):\n{}\n    __slots__ = ()\n{members}", docstring(4, summary))
}

fn property(name: &str, returned: &str, doc: &str, value: &str) -> String {
    format!("\n    @property\n    def {}(self) -> {returned}:\n{}        return {value}", python_identifier(name), docstring(8, doc))
}

fn output_members(module: Module<'_>, outputs: Option<&Outputs>) -> Vec<String> {
    let field = Spelling(module).named("Field");
    let members = outputs.into_iter().flat_map(|Outputs { segment, fields }| {
        let fields = fields.iter().map(|(name, encoding)| property(name, &format!("{field}[Literal[{}]]", json!(encoding)), "", &format!("{field}(self, {})", quoted(name))));
        iter::once(format!("    _segment = {}", quoted(segment))).chain(fields).collect_vec()
    });
    members.collect()
}

fn child_members(module: Module<'_>, child: &Child) -> [String; 2] {
    let rows = format!("Mapping[str, {}]", Spelling(module).named(&child.handle()));
    [format!("    _children: {rows}"), property(&child.field, &rows, &child.listing(), "self._children")]
}

fn connection(built: &Builder) -> Option<&'static Interface> {
    let word = built.outputs.as_ref().and(built.tag.as_deref())?;
    Interface::VARIANTS.iter().find(|interface| interface.request_word().as_deref() == Some(word))
}

fn handle(module: Module<'_>, built: &Builder) -> String {
    let local = split_qualified(&built.handle).1;
    let request = connection(built).map_or_else(
        || if built.is_recorded() { "_values.Recorded" } else { "_values.Declaration" }.to_owned(),
        |interface| format!("_values.ServiceRequest[{}]", quoted(&format!("connections.{}", interface.leased()))),
    );
    let content = built.contents().next().or_else(|| module.selection(built).map(|(field, _)| field));
    let unresolved = |fact: &str| format!("_values.Unresolved[{fact}], _values.Declaration");
    let (parameter, bases) = match (built.is_expression, built.naming(), content) {
        (true, Some(_), _) => ("[Named: bool = bool]", unresolved("Named")),
        (true, None, Some(_)) => ("[Contents]", unresolved("Contents")),
        (true, None, None) => ("", unresolved("Any")),
        (false, Some(_), _) => ("[Named: bool = bool]", format!("{request}, _values.Marker[Named]")),
        (false, None, _) => ("", request),
    };
    let selections = built.rows().map(|(_, rows)| {
        let doc = docstring(8, &rows.description());
        let cases = rows.definition.as_deref().map_or(&[][..], |name| module.catalog().cases(name));
        let handles = cases.iter().filter_map(|case| module.catalog().handle(&case.annotation)).map(|handle| Spelling(module).named(handle)).join(" | ");
        let bound = if handles.is_empty() { format!("{}[Any]", Spelling(module).named("Setting")) } else { handles };
        format!("\n    def {0}[Row: {bound}](self, {0}: Row, /) -> Row:\n{doc}        return _values.select(self, {0})", rows.word)
    });
    let children = built.child().into_iter().flat_map(|(child, _)| child_members(module, child));
    let members = children.chain(output_members(module, built.outputs.as_ref())).chain(selections).collect_vec();
    class(&format!("{local}{parameter}"), &summary(module, built), &bases, &members)
}

// --- [BUILDERS]

fn address(kind: Option<&str>, name: &str) -> String { kind.map_or_else(|| name.to_owned(), |kind| format!("f{}", quoted(&format!("{kind}:{{{name}}}")))) }

fn stated(spelling: Spelling<'_>, parameter: &Parameter) -> String {
    let name = python_identifier(&parameter.argument);
    let given = match &parameter.conversion {
        Some(Conversion::Address(kind)) => address(kind.as_deref(), &name),
        Some(Conversion::Sole(_)) => format!("_values.sole({name})"),
        Some(Conversion::Linked { tag, child, .. }) => format!("_values.linked({name}, {}, {})", quoted(tag), spelling.named(&child.handle())),
        Some(Conversion::Recorded { tag, .. }) => format!("_values.recorded({name}, {})", quoted(tag)),
        Some(Conversion::Copied { dropped, .. }) => format!("_values.copied({name}, ({}))", dropped.iter().map(|key| format!("{},", quoted(key))).join(" ")),
        Some(Conversion::Tree(_)) => format!("_values.Data({name})"),
        None if parameter.rows.is_some() => format!("_values.owned({name})"),
        Some(Conversion::Children { .. }) | None => name,
    };
    format!("{}: {given}", quoted(&parameter.key))
}

fn builder_function(module: Module<'_>, built: &Builder) -> String {
    let (spelling, function, local) = (Spelling(module), python_identifier(&built.name), split_qualified(&built.handle).1);
    let parameters = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.is_required)).collect_vec();
    let naming = built.naming().map(|argument| &argument.key);
    let contents = built.contents().filter(|argument| naming != Some(&argument.key)).map(|argument| {
        let bound = if argument.is_expression { spelling.named("Entry") } else { spelling.annotation(&argument.accepted) };
        (&argument.key, argument.argument.to_upper_camel_case(), bound)
    });
    let selected = module.selection(built).map(|(field, _)| (&field.key, field.argument.to_upper_camel_case(), spelling.annotation(&field.accepted)));
    let contents = contents.chain(selected).collect_vec();
    let annotation = |parameter: &Parameter| {
        let origin = module.schema.built(module.catalog().handle(&parameter.accepted));
        match (contents.iter().find(|(key, ..)| **key == parameter.key), &parameter.conversion) {
            (Some((_, content, _)), _) => content.clone(),
            (None, Some(Conversion::Copied { .. })) if origin.is_some_and(|origin| origin.naming().is_some()) => format!("{}[Literal[True]]", spelling.annotation(&parameter.accepted)),
            (None, _) => spelling.annotation(&parameter.accepted),
        }
    };
    let fields = parameters.iter().map(|parameter| stated(spelling, parameter)).chain(built.constants.iter().map(|key| format!("{}: {}", quoted(key), quoted(module.version)))).collect_vec();
    let rest = match built.parts.as_slice() {
        [] => built.options.first().map(|_| "*".to_owned()),
        parts => Some(format!("*declarations: {}", parts.iter().map(|part| spelling.named(&part.handle)).join(" | "))),
    };
    let options = parameters.iter().skip(built.arguments.len());
    let options = options.map(|option| format!("{}: {}{}", python_identifier(&option.argument), annotation(option), if option.is_required { "" } else { " | None = None" }));
    let named = rest.into_iter().chain(options).collect_vec();
    let bounds = if contents.is_empty() { String::new() } else { format!("[{}]", contents.iter().map(|(_, content, bound)| format!("{content}: {bound}")).join(", ")) };
    let signature = |arguments: &[Parameter], is_stated: bool, returned: &str| {
        let arguments = arguments.iter().map(|argument| {
            let absent = if argument.is_required || is_stated { "" } else { " | None = None" };
            format!("{}: {}{absent}", python_identifier(&argument.argument), annotation(argument))
        });
        let arguments = arguments.collect_vec();
        let slash = arguments.first().map(|_| "/".to_owned());
        let items = arguments.into_iter().chain(slash).chain(named.iter().cloned()).collect_vec();
        listed(0, &format!("def {function}{bounds}("), &items, &format!(") -> {returned}:"))
    };
    let forms = match (built.naming(), built.arguments.as_slice()) {
        (Some(_), [unnamed @ .., _]) => [(built.arguments.as_slice(), "True"), (unnamed, "False")]
            .map(|(arguments, is_named)| format!("@overload\n{} ...\n", signature(arguments, true, &format!("{local}[Literal[{is_named}]]"))))
            .concat(),
        _ => String::new(),
    };
    let returned = if contents.is_empty() { local.to_owned() } else { format!("{local}[{}]", contents.iter().map(|(_, content, _)| content).join(" | ")) };

    let kinds = |word: &str, is_single: bool| {
        let rows = built.parts.iter().filter(|part| part.is_single == is_single).map(|part| format!("{}: {}", spelling.named(&part.handle), quoted(&part.field))).collect_vec();
        rows.first().map(|_| listed(8, &format!("{word}={{"), &rows, "}"))
    };
    let given = [
        Some(local.to_owned()),
        Some(listed(8, "{", &fields, "}")),
        built.parts.first().map(|_| "declarations".to_owned()),
        kinds("one", true),
        kinds("many", false),
        built.tag.as_deref().map(|tag| format!("tag={}", quoted(tag))),
        built.shared.as_ref().map(|(key, kind)| format!("reference=None if {0} is None else {1}", python_identifier(key), address(Some(kind), &python_identifier(key)))),
        built.identity().filter(|(_, kind)| kind.is_none()).map(|(parameter, _)| format!("reference={}", python_identifier(&parameter.argument))),
        built.child().map(|(child, _)| {
            let made = spelling.named(&child.handle());
            format!("children=_values.Children(field={}, kind={}, implied={}, made={made})", quoted(&child.field), quoted(&child.kind), quoted(&child.implied))
        }),
    ];
    let returning = listed(4, "return _values.build(", &given.into_iter().flatten().collect_vec(), ")");
    format!("{forms}{}\n{}    {returning}\n", signature(&built.arguments, false, &returned), docstring(4, &documented(module, built, &parameters)))
}
