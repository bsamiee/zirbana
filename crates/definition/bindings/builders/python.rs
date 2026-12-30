use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use serde_json::json;
use strum::VariantArray;
use zirbana::names::python_identifier;
use zirbana::resource::connection::Interface;
use zirbana::schema::Outputs;

use super::resolution::{Builder, Conversion, Parameter};
use super::{Module, Syntax};
use crate::annotations::Child;
use crate::declarations::{Admitted, Body, Declaration, Form, Type, Usage, quoted, split_qualified};
use crate::python::{Spelling, docstring, listed};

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

    fn parameters(&self, builder: &Builder<'_>) -> Vec<String> {
        builder.parameters().map(|parameter| python_identifier(parameter.argument)).chain(builder.parts.first().map(|_| "declarations".to_owned())).collect()
    }

    fn files(&self, module: Module<'_, '_>) -> Vec<(PathBuf, String)> {
        let apart = Module { name: Some("_records"), ..module };
        let written = module.types().filter(|(_, own)| !own.is_anonymous || own.body.fields().is_some()).collect::<Vec<_>>();
        let values = written.iter().any(|(_, own)| matches!(own.body, Body::Expression(_))).then_some(["Field", "Join", "Setting", "join", "setting"]);
        let (records, types): (Vec<_>, Vec<_>) = written.into_iter().partition_map(|(name, own)| {
            let is_apart = module.name.is_none() && own.body.fields().is_some();
            if is_apart { Either::Left((split_qualified(name).1.to_owned(), definition(apart, name, own))) } else { Either::Right((name, own)) }
        });
        let types = types.into_iter().flat_map(|(name, own)| iter::once((split_qualified(name).1.to_owned(), definition(module, name, own))).chain(variants(module, name, own)));
        let children = module.children().map(|(child, outputs)| {
            let summary = format!("One of the {} of `{}()`, for builders that take one.", child.field, python_identifier(&child.builder));
            let local = split_qualified(&child.handle()).1.to_owned();
            (local.clone(), class(&local, &summary, "Declaration", &output_members(module, outputs)))
        });
        let builders = module.builders().flat_map(|built| [(split_qualified(&built.handle).1.to_owned(), handle(module, built)), (python_identifier(&built.name), builder_function(module, built))]);
        let declared = types.chain(children).chain(builders).collect::<Vec<_>>();
        iter::once(file(module, &declared, &records, values.as_slice().as_flattened())).chain((!records.is_empty()).then(|| file(apart, &records, &[], &[]))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn spelling<'builders>(module: Module<'builders, 'builders>) -> Spelling<'builders, 'builders> {
    Spelling { catalog: module.catalog(), package: module.package, module: module.name, usage: Usage::Definition }
}

// --- [FILES]

fn file(module: Module<'_, '_>, declared: &[(String, String)], records: &[(String, String)], values: &[&'static str]) -> (PathBuf, String) {
    const RUNTIME: [(&str, &str); 15] = [
        ("Children", "=Children("),
        ("Data", ": Data("),
        ("Declaration", "Declaration"),
        ("Marker", "Marker["),
        ("Recorded", "(Recorded)"),
        ("ServiceRequest", "(ServiceRequest["),
        ("Unresolved", "(Unresolved["),
        ("build", "return build("),
        ("copied", ": copied("),
        ("linked", ": linked("),
        ("owned", ": owned("),
        ("recorded", ": recorded("),
        ("select", "return select("),
        ("setting", ""),
        ("sole", ": sole("),
    ];
    let (package, body) = (module.package, declared.iter().map(|(_, item)| item).join("\n\n"));
    let used = |names: &[(&'static str, &str)]| names.iter().filter(|(_, use_site)| !use_site.is_empty() && body.contains(use_site)).map(|(name, _)| (*name).to_owned()).collect::<Vec<_>>();
    let providers = module.others().flatten().filter(|_| module.name.is_none()).map(str::to_owned);
    let deferred = [
        ("collections.abc".to_owned(), used(&[("Mapping", "Mapping[")])),
        (package.to_owned(), providers.chain(used(&[("connections", "\"connections.")])).collect()),
        (format!("{package}._lists"), used(&[("ListOf", "ListOf[")])),
        (format!("{package}._records"), records.iter().map(|(name, _)| name.clone()).collect()),
        (format!("{package}._values"), values.iter().map(|&name| name.to_owned()).collect()),
        ("string.templatelib".to_owned(), used(&[("Template", "| Template")])),
        ("typing".to_owned(), used(&[("Any", "[Any]"), ("Literal", "Literal["), ("NotRequired", "NotRequired["), ("TypedDict", "TypedDict"), ("overload", "@overload")])),
    ];
    let deferred = deferred.into_iter().filter(|(_, names)| !names.is_empty()).collect::<Vec<_>>();
    let passed = deferred.iter().filter(|(source, _)| module.name.is_none() && source.starts_with(package)).flat_map(|(_, names)| names);
    let exports = declared.iter().map(|(name, _)| name).chain(passed).collect::<BTreeSet<_>>().into_iter().map(|name| quoted(name)).collect::<Vec<_>>();
    let runtime = used(&RUNTIME);
    let eager = [
        (!runtime.is_empty()).then(|| format!("from {package}._values import {}\n", runtime.join(", "))),
        body.contains(&format!("{package}._values.")).then(|| format!("import {package}._values\n")),
    ];
    let root = (module.name.is_some() && body.contains(&format!("{package}."))).then(|| format!("lazy import {package}\n"));
    let deferred = deferred.iter().map(|(source, names)| format!("lazy from {source} import {}\n", names.join(", ")));
    let imports = eager.into_iter().flatten().chain(root).chain(deferred).collect::<String>();
    let path = PathBuf::from("python").join(package).join(module.name.unwrap_or("__init__")).with_extension("py");
    (path, format!("{imports}\n{}\n\n\n{body}", listed(0, "__all__ = [", &exports, "]")))
}

// --- [DOCSTRINGS]

fn translate(module: Module<'_, '_>, doc: &str) -> String {
    let is_name = |word: &str| module.schema.functions.iter().any(|built| built.name == word || built.qualified(&built.name) == word || built.fields().any(|field| field == word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    built.description.map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&python_identifier(&built.name))), |doc| translate(module, doc))
}

fn documented(module: Module<'_, '_>, built: &Builder<'_>, parameters: &[&Parameter<'_>]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = translate(module, parameter.description?).lines().join("\n        ");
        Some(format!("    {}: {text}", python_identifier(parameter.argument)))
    });
    let described = described.collect::<Vec<_>>();
    iter::once(summary(module, built)).chain((!described.is_empty()).then(|| format!("Args:\n{}", described.join("\n")))).join("\n\n")
}

// --- [TYPE_DECLARATIONS]

fn definition(module: Module<'_, '_>, name: &str, own: &Declaration<'_>) -> String {
    let (local, spelling) = (split_qualified(name).1, spelling(module));
    let summary = translate(module, own.description.unwrap_or_default());
    match &own.body {
        Body::Expression(values) => format!("type {local} = {}\n{}", expression(module, name, values, false), docstring(0, &summary)),
        Body::Tree(leaf) => format!("type {local} = {}\n{}", tree(&spelling, local, leaf), docstring(0, &summary)),
        body => spelling.declaration(name, &summary, body, &|doc: &str| translate(module, doc)),
    }
}

fn variants(module: Module<'_, '_>, name: &str, own: &Declaration<'_>) -> Vec<(String, String)> {
    let public = format!("Public{name}");
    let restriction = format!("`{name}` without a private value, for a place that everybody can read, such as a build argument.");
    let alias = |local: &str, value: &str, doc: &str| (local.to_owned(), format!("type {local} = {value}\n{}", docstring(0, doc)));
    match &own.body {
        Body::Expression(values) => {
            let unnamed = values.iter().filter_map(|value| module.schema.built(value.handle())).filter(|built| built.leading().is_some()).map(|built| spelling(module).named(&built.handle));
            let entry = iter::once(name.to_owned()).chain(unnamed).join(" | ");
            vec![
                alias("Entry", &entry, &format!("`{name}` for a place whose key names a value that has no name of its own, such as a setting of an app.")),
                alias(&public, &expression(module, name, values, true), &restriction),
            ]
        }
        Body::Tree(leaf) => vec![alias(&public, &tree(&spelling(module), &public, &leaf.clone().admitting(Admitted::Public)), &restriction)],
        _ => Vec::new(),
    }
}

fn tree(spelling: &Spelling<'_, '_>, own: &str, leaf: &Type) -> String { format!("{} | float | None | Mapping[str, {own}] | ListOf[{own}]", spelling.annotation(leaf)) }

fn expression(module: Module<'_, '_>, name: &str, values: &[Type], is_public: bool) -> String {
    let handles = values.iter().map(|value| (value, module.schema.built(value.handle()))).filter(|(_, built)| !(is_public && built.is_some_and(Builder::is_private)));
    let handles = handles.map(|(value, built)| {
        let contents = built.into_iter().flat_map(Builder::contents).filter_map(|argument| argument.accepted.declared());
        let selected = built.and_then(|built| module.selection(built)).map(|(_, words)| {
            let open = words.iter().filter(|word| module.is_public(&word.text)).map(|word| quoted(&word.text)).join(", ");
            if is_public { format!("Literal[{open}]") } else { "Any".to_owned() }
        });
        let contents = contents.map(|content| if is_public { format!("Public{content}") } else { "Any".to_owned() }).chain(selected).unique().join(" | ");
        let argument = match built.and_then(Builder::leading) {
            Some(_) => "[Literal[True]]".to_owned(),
            None if contents.is_empty() => String::new(),
            None => format!("[{contents}]"),
        };
        format!("{}{argument}", spelling(module).annotation(value))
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

fn output_members(module: Module<'_, '_>, outputs: Option<&Outputs>) -> Vec<String> {
    let field = spelling(module).named("Field");
    let members = outputs.into_iter().flat_map(|Outputs { segment, fields }| {
        let fields = fields.iter().map(|(name, encoding)| property(name, &format!("{field}[Literal[{}]]", json!(encoding)), "", &format!("{field}(self, {})", quoted(name))));
        iter::once(format!("    _segment = {}", quoted(segment))).chain(fields).collect::<Vec<_>>()
    });
    members.collect()
}

fn child_members(module: Module<'_, '_>, child: &Child<'_>) -> [String; 2] {
    let rows = format!("Mapping[str, {}]", spelling(module).named(&child.handle()));
    let doc = format!("The {} by name. Without any stated, the only one is `{}`.", child.field, child.implied);
    [format!("    _children: {rows}"), property(child.field, &rows, &doc, "self._children")]
}

fn handle(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let local = split_qualified(&built.handle).1;
    let connection = built.outputs.as_ref().and(built.tag).and_then(|word| Interface::VARIANTS.iter().find(|interface| interface.request_word().as_deref() == Some(word)));
    let request = connection
        .map_or_else(|| if built.is_recorded() { "Recorded" } else { "Declaration" }.to_owned(), |interface| format!("ServiceRequest[{}]", quoted(&format!("connections.{}", interface.leased()))));
    let content = built.contents().next().or_else(|| module.selection(built).map(|(field, _)| field));
    let (parameter, bases) = match (built.is_expression, built.leading(), content) {
        (true, Some(_), _) => ("[Named: bool = bool]", "Unresolved[Named], Declaration".to_owned()),
        (true, None, Some(_)) => ("[Contents]", "Unresolved[Contents], Declaration".to_owned()),
        (true, None, None) => ("", "Unresolved[Any], Declaration".to_owned()),
        (false, Some(_), _) => ("[Named: bool = bool]", format!("{request}, Marker[Named]")),
        (false, None, _) => ("", request),
    };
    let selections = built.rows().map(|(_, rows)| {
        let doc = docstring(8, &format!("Select a {} by its declaration, to read its outputs elsewhere.", rows.word));
        let cases = if let Some(Body::Union(cases)) = rows.definition.and_then(|name| module.catalog().body(name)) { cases.as_slice() } else { &[] };
        let handles = cases.iter().filter_map(|case| case.value.handle()).map(|handle| spelling(module).named(handle)).join(" | ");
        let bound = if handles.is_empty() { format!("{}[Any]", spelling(module).named("Setting")) } else { handles };
        format!("\n    def {0}[Row: {bound}](self, {0}: Row, /) -> Row:\n{doc}        return select(self, {0})", rows.word)
    });
    let children = built.child().into_iter().flat_map(|(child, _)| child_members(module, child));
    let members = children.chain(output_members(module, built.outputs.as_ref())).chain(selections).collect::<Vec<_>>();
    class(&format!("{local}{parameter}"), &summary(module, built), &bases, &members)
}

// --- [BUILDERS]

fn builder_function(module: Module<'_, '_>, built: &Builder<'_>) -> String {
    let (spelling, function, local) = (spelling(module), python_identifier(&built.name), split_qualified(&built.handle).1);
    let parameters = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.required)).collect::<Vec<_>>();
    let helper = |item: &str| {
        let is_hidden = parameters.iter().any(|parameter| python_identifier(parameter.argument) == item);
        if is_hidden { format!("{}._values.{item}", module.package) } else { item.to_owned() }
    };
    let address = |kind: Option<&str>, name: &str| kind.map_or_else(|| name.to_owned(), |kind| format!("f{}", quoted(&format!("{kind}:{{{name}}}"))));
    let leading = built.leading().map(|argument| argument.key);
    let contents = built.contents().filter(|argument| leading != Some(argument.key)).map(|argument| {
        let bound = match &argument.accepted.0 {
            Form::Expression { .. } => spelling.named("Entry"),
            _ => spelling.annotation(&argument.accepted),
        };
        (argument.key, argument.argument.to_upper_camel_case(), bound)
    });
    let selected = module.selection(built).map(|(field, _)| (field.key, field.argument.to_upper_camel_case(), spelling.annotation(&field.accepted)));
    let contents = contents.chain(selected).collect::<Vec<_>>();
    let annotation = |parameter: &Parameter<'_>| {
        let origin = module.schema.built(parameter.accepted.handle());
        match (contents.iter().find(|(key, ..)| *key == parameter.key), &parameter.conversion) {
            (Some((_, content, _)), _) => content.clone(),
            (None, Some(Conversion::Copied { .. })) if origin.is_some_and(|origin| origin.leading().is_some()) => format!("{}[Literal[True]]", spelling.annotation(&parameter.accepted)),
            (None, _) => spelling.annotation(&parameter.accepted),
        }
    };
    let stated = |parameter: &&Parameter<'_>| {
        let name = python_identifier(parameter.argument);
        let given = match &parameter.conversion {
            Some(Conversion::Address(kind)) => address(*kind, &name),
            Some(Conversion::Sole(_)) => format!("{}({name})", helper("sole")),
            Some(Conversion::Linked { tag, child, .. }) => format!("{}({name}, {}, {})", helper("linked"), quoted(tag), spelling.named(&child.handle())),
            Some(Conversion::Recorded { tag, .. }) => format!("{}({name}, {})", helper("recorded"), quoted(tag)),
            Some(Conversion::Copied { dropped, .. }) => format!("{}({name}, ({}))", helper("copied"), dropped.iter().map(|key| format!("{},", quoted(key))).join(" ")),
            Some(Conversion::Tree(_)) => format!("{}({name})", helper("Data")),
            None if parameter.rows.is_some() => format!("{}({name})", helper("owned")),
            Some(Conversion::Children { .. }) | None => name,
        };
        format!("{}: {given}", quoted(parameter.key))
    };
    let fields = parameters.iter().map(stated).chain(built.constants.iter().map(|&key| format!("{}: {}", quoted(key), quoted(module.version)))).collect::<Vec<_>>();
    let rest = match built.parts.as_slice() {
        [] => built.options.first().map(|_| "*".to_owned()),
        parts => Some(format!("*declarations: {}", parts.iter().map(|part| spelling.named(&part.handle)).join(" | "))),
    };
    let options =
        parameters.iter().skip(built.arguments.len()).map(|option| format!("{}: {}{}", python_identifier(option.argument), annotation(option), if option.required { "" } else { " | None = None" }));
    let named = rest.into_iter().chain(options).collect::<Vec<_>>();
    let bounds = if contents.is_empty() { String::new() } else { format!("[{}]", contents.iter().map(|(_, content, bound)| format!("{content}: {bound}")).join(", ")) };
    let signature = |arguments: &[Parameter<'_>], is_stated: bool, returned: &str| {
        let arguments = arguments.iter().map(|argument| {
            let absent = if argument.required || is_stated { "" } else { " | None = None" };
            format!("{}: {}{absent}", python_identifier(argument.argument), annotation(argument))
        });
        let arguments = arguments.collect::<Vec<_>>();
        let slash = arguments.first().map(|_| "/".to_owned());
        let items = arguments.into_iter().chain(slash).chain(named.iter().cloned()).collect::<Vec<_>>();
        listed(0, &format!("def {function}{bounds}("), &items, &format!(") -> {returned}:"))
    };
    let forms = match (built.leading(), built.arguments.as_slice()) {
        (Some(_), [unnamed @ .., _]) => [(built.arguments.as_slice(), "True"), (unnamed, "False")]
            .map(|(arguments, is_named)| format!("@overload\n{} ...\n", signature(arguments, true, &format!("{local}[Literal[{is_named}]]"))))
            .concat(),
        _ => String::new(),
    };
    let returned = if contents.is_empty() { local.to_owned() } else { format!("{local}[{}]", contents.iter().map(|(_, content, _)| content).join(" | ")) };

    let (one, many): (Vec<_>, Vec<_>) = built.parts.iter().partition_map(|part| {
        let row = format!("{}: {}", spelling.named(&part.handle), quoted(part.field));
        if part.is_single { Either::Left(row) } else { Either::Right(row) }
    });
    let kinds = |word: &str, rows: &[String]| rows.first().map(|_| listed(8, &format!("{word}={{"), rows, "}"));
    let given = [
        Some(local.to_owned()),
        Some(listed(8, "{", &fields, "}")),
        built.parts.first().map(|_| "declarations".to_owned()),
        kinds("one", &one),
        kinds("many", &many),
        built.tag.map(|tag| format!("tag={}", quoted(tag))),
        built.shared.map(|(key, kind)| format!("reference=None if {0} is None else {1}", python_identifier(key), address(Some(kind), &python_identifier(key)))),
        built.identity().filter(|(_, kind)| kind.is_none()).map(|(key, _)| format!("reference={}", python_identifier(key))),
        built.child().map(|(child, _)| {
            let made = spelling.named(&child.handle());
            format!("children={}(field={}, kind={}, implied={}, made={made})", helper("Children"), quoted(child.field), quoted(child.kind), quoted(child.implied))
        }),
    ];
    let given = given.into_iter().flatten().collect::<Vec<_>>();
    let returning = listed(4, &format!("return {}(", helper("build")), &given, ")");
    format!("{forms}{}\n{}    {returning}\n", signature(&built.arguments, false, &returned), docstring(4, &documented(module, built, &parameters)))
}
