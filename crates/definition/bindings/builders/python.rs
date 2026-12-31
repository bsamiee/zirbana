use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::ToUpperCamelCase;
use itertools::Itertools;
use serde_json::json;
use strum::VariantArray;
use zirbana::resource::connection::Interface;
use zirbana::schema::Outputs;

use crate::builders::annotations::{Builder, Conversion, Parameter};
use crate::builders::declarations::{Admitted, Target, split_qualified};
use crate::builders::{Content, Module, Syntax};
use crate::python::{blocks, documentation, identifier, listed, union};
use crate::source::format_body;
use crate::types::{Body, Declaration, Type};

// --- [VALUES] --------------------------------------------------------------------------

const SPELLING: crate::python::Spelling = crate::python::Spelling { json: "Mapping[str, object] | bool", list: "ListOf", map: "Mapping", is_deferred: true };

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Python;

impl Syntax for Python {
    fn header(&self) -> &'static str {
        r#""""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

"#
    }

    fn parameters(&self, builder: &Builder) -> Vec<String> {
        builder.parameters().map(|parameter| identifier(parameter.name())).chain(builder.parts.first().map(|_| "declarations".to_owned())).collect()
    }

    fn files(&self, module: Module<'_>) -> Vec<(PathBuf, String)> {
        let apart = Module { name: Some("_records"), ..module };
        let written = module.types().filter(|(name, own)| !module.catalog.is_anonymous(name) || own.body.fields().is_some());
        let (records, types): (Vec<_>, Vec<_>) = written.partition(|(_, own)| module.name.is_none() && own.body.fields().is_some());
        let records = records.into_iter().map(|(name, own)| (local(name), Spelling(apart).declaration(name, own))).collect_vec();
        let is_expressive = types.iter().any(|(name, _)| matches!(module.catalog.targets.get(*name), Some(Target::Expression { .. })));
        let types = types.into_iter().flat_map(|(name, own)| iter::once((local(name), Spelling(module).declaration(name, own))).chain(variants(module, name, own)));
        let children = module.children().map(|child| {
            let (name, summary) = (local(&child.handle()), child.description(&identifier(&child.parent.name())));
            let class = class(&quote!($(name.as_str())), &summary, &quote!(_values.Declaration), output_members(module, child.outputs));
            (name, class)
        });
        let builders = module.builders().flat_map(|built| [(local(&built.handle), handle(module, built)), (identifier(&built.name()), builder_function(module, built))]);
        let declared = types.chain(children).chain(builders).collect_vec();

        let package = module.package;
        let connections = module.builders().any(|built| connection(built).is_some()).then_some("connections");
        let passed = [
            (package.to_owned(), module.others().flatten().chain(connections).map(str::to_owned).collect()),
            (format!("{package}._lists"), vec!["ListOf".to_owned()]),
            (format!("{package}._records"), records.iter().map(|(name, _)| name.clone()).collect_vec()),
            (format!("{package}._values"), ["Field", "Join", "Setting", "join", "setting"].into_iter().filter(|_| is_expressive).map(str::to_owned).collect()),
        ];
        let passed = passed.into_iter().filter(|(_, names)| module.name.is_none() && !names.is_empty()).collect_vec();
        let imports = passed.iter().map(|(source, names)| format!("lazy from {source} import {}\n", names.join(", "))).join("");
        let own = file(module, &format!("from {package} import _values\n{imports}"), passed.into_iter().flat_map(|(_, names)| names), declared);
        iter::once(own).chain((!records.is_empty()).then(|| file(apart, "", iter::empty(), records))).collect()
    }
}

#[derive(Clone, Copy)]
struct Spelling<'builders>(Module<'builders>);

impl Spelling<'_> {
    fn annotation(self, value: &Type) -> python::Tokens { SPELLING.spelled(value, &|name| self.target(name)) }

    fn target(self, name: &str) -> python::Tokens {
        let catalog = self.0.catalog;
        match (catalog.targets.get(name), catalog.body(name)) {
            (Some(Target::Key(request)), _) => quote!(str | $(self.named(request))),
            (Some(Target::Expression { name, admitted: Admitted::Public }), _) => quote!($(self.named(&format!("Public{name}")))),
            (Some(Target::Expression { admitted: Admitted::Unnamed, .. }), _) => quote!($(self.named("Entry"))),
            (None, Some(body)) if catalog.is_anonymous(name) && body.fields().is_none() => SPELLING.body(body, &|name| self.target(name)),
            (Some(Target::Handle | Target::Tree | Target::Expression { admitted: Admitted::Named, .. }) | None, _) => quote!($(self.named(name))),
        }
    }

    fn named(self, name: &str) -> String { self.0.spelled(name, self.0.package) }

    fn declaration(self, name: &str, own: &Declaration) -> python::Tokens {
        let (local, summary) = (local(name), translate(self.0, own.description.as_deref().unwrap_or_default()));
        match self.0.catalog.targets.get(name) {
            Some(Target::Expression { .. }) => alias(&local, &expression(self.0, &own.body, None), &summary),
            Some(Target::Tree) => alias(&local, &tree(&local, own.body.annotations().into_iter().map(|leaf| self.annotation(leaf))), &summary),
            Some(Target::Handle | Target::Key(_)) | None => SPELLING.declared(&local, own, &|name| self.target(name), &|text| translate(self.0, text)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn local(name: &str) -> String { split_qualified(name).1.to_owned() }

fn file(module: Module<'_>, imports: &str, passed: impl Iterator<Item = String>, declared: Vec<(String, python::Tokens)>) -> (PathBuf, String) {
    let root = module.name.map_or_else(String::new, |_| format!("lazy import {}\nlazy from {0}._lists import ListOf\n", module.package));
    let standard = "lazy from collections.abc import Mapping\nlazy from string.templatelib import Template\nlazy from typing import Any, Literal, NotRequired, overload, TypedDict\n";
    let (names, items): (Vec<_>, Vec<_>) = declared.into_iter().unzip();
    let exports = passed.chain(names).collect::<BTreeSet<_>>().into_iter().map(|name| quote!($(quoted(name)))).collect_vec();
    let body = blocks(iter::once(listed(&quote!(__all__ = $("[")), &exports, "]")).chain(items));
    let path = PathBuf::from("python").join(module.package).join(module.name.unwrap_or("__init__")).with_extension("py");
    (path, format!("{imports}{root}{standard}{}\n", format_body(&body)))
}

fn alias(name: &str, value: &python::Tokens, summary: &str) -> python::Tokens {
    quote! {
        type $name = $value
        $(documentation(summary))
    }
}

fn translate(module: Module<'_>, doc: &str) -> String {
    let is_name = |word: &str| module.annotations.builders.iter().any(|built| built.name() == word || built.qualified(&built.name()) == word || built.fields().any(|field| field.key == word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(module: Module<'_>, built: &Builder) -> String {
    built.description.as_deref().map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&identifier(&built.name()))), |doc| translate(module, doc))
}

fn documented(module: Module<'_>, built: &Builder, parameters: &[&Parameter]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = translate(module, parameter.description()?).lines().join("\n        ");
        Some(format!("\n    {}: {text}", identifier(parameter.name())))
    });
    let described = described.collect::<String>();
    iter::once(summary(module, built)).chain((!described.is_empty()).then(|| format!("Args:{described}"))).join("\n\n")
}

// --- [EXPRESSIONS]

fn variants(module: Module<'_>, name: &str, own: &Declaration) -> Vec<(String, python::Tokens)> {
    let public = format!("Public{name}");
    let restriction = format!("`{name}` without a private value, for a place that everybody can read, such as a build argument.");
    match module.catalog.targets.get(name) {
        Some(Target::Expression { .. }) => {
            let unnamed = own.body.annotations().into_iter().filter_map(|value| module.origin(value)).filter(|built| built.naming().is_some()).map(|built| Spelling(module).named(&built.handle));
            let entry = union(iter::once(name.to_owned()).chain(unnamed).map(|name| quote!($name)));
            let summary = format!("`{name}` for a place whose key names a value that has no name of its own, such as a setting of an app.");
            let restricted = alias(&public, &expression(module, &own.body, Some(&public)), &restriction);
            vec![("Entry".to_owned(), alias("Entry", &entry, &summary)), (public, restricted)]
        }
        Some(Target::Tree) => {
            let leaves = own.body.annotations().into_iter().flat_map(Type::names).map(|leaf| quote!($(format!("Public{leaf}"))));
            let restricted = alias(&public, &tree(&public, leaves), &restriction);
            vec![(public, restricted)]
        }
        Some(Target::Handle | Target::Key(_)) | None => Vec::new(),
    }
}

fn tree(own: &str, leaves: impl Iterator<Item = python::Tokens>) -> python::Tokens { quote!($(union(leaves)) | float | None | Mapping[str, $own] | ListOf[$own]) }

fn expression(module: Module<'_>, body: &Body, public: Option<&str>) -> python::Tokens {
    let handles = body.annotations().into_iter().map(|value| (value, module.origin(value))).filter(|(_, built)| public.is_none() || !built.is_some_and(Builder::is_private));
    let handles = handles.map(|(value, built)| {
        let contents = built.into_iter().flat_map(|built| module.contents(built)).map(|(argument, content)| match (public, content) {
            (None, _) => quote!(Any),
            (Some(_), Content::Selection(words)) => quote!(Literal[$(words.iter().filter(|word| module.is_public(&word.text)).map(|word| json!(word.text)).join(", "))]),
            (Some(_), Content::Expression | Content::Tree) => quote!(Public$(module.catalog.accepted(argument).declared())),
        });
        let contents = contents.unique().collect_vec();
        let argument: Option<python::Tokens> = match (built.and_then(Builder::naming), contents.as_slice()) {
            (Some(_), _) => Some(quote!([Literal[True]])),
            (None, []) => None,
            (None, contents) => Some(quote!([$(union(contents.iter().cloned()))])),
        };
        quote!($(Spelling(module).annotation(value))$argument)
    });
    let outputs = module.annotations.builders.iter().filter_map(|built| built.outputs.as_ref()).chain(module.annotations.children().filter_map(|child| child.outputs));
    let encodings = outputs.flat_map(|outputs| outputs.fields.values()).filter(|encoding| encoding.is_public()).map(|encoding| json!(encoding).to_string()).sorted().dedup().join(", ");
    let (field, value) = public.map_or_else(|| (quote!(Any), quote!(Any)), |public| (quote!(Literal[$encodings]), quote!($public)));
    let made = [quote!(Field[$field]), quote!(Join[$(&value)]), quote!(Setting[$value])];
    let template = public.is_none().then(|| quote!(Template));
    union(handles.chain(made).chain(template))
}

// --- [HANDLES]

fn class(head: &python::Tokens, summary: &str, bases: &python::Tokens, members: Vec<python::Tokens>) -> python::Tokens {
    quote! {
        class $head($bases):
            $(documentation(summary))
            $['\n']
            __slots__ = ()
            $(for member in members => $member$['\r'])
    }
}

fn property(name: &str, returned: &python::Tokens, doc: &str, value: &python::Tokens) -> python::Tokens {
    quote! {
        $['\n']
        @property
        def $(identifier(name))(self) -> $returned:
            $(documentation(doc))
            return $value
    }
}

fn output_members(module: Module<'_>, outputs: Option<&Outputs>) -> Vec<python::Tokens> {
    let field = &Spelling(module).named("Field");
    let members = outputs.into_iter().flat_map(|Outputs { segment, fields }| {
        let fields = fields.iter().map(move |(name, encoding)| property(name, &quote!($field[Literal[$(json!(encoding).to_string())]]), "", &quote!($field(self, $(quoted(name))))));
        iter::once(quote!(_segment = $(quoted(segment)))).chain(fields)
    });
    members.collect()
}

fn connection(built: &Builder) -> Option<&'static Interface> {
    let word = built.outputs.as_ref().and(built.tag.as_deref())?;
    Interface::VARIANTS.iter().find(|interface| interface.request_word().as_deref() == Some(word))
}

fn handle(module: Module<'_>, built: &Builder) -> python::Tokens {
    let local = &local(&built.handle);
    let request: python::Tokens = match connection(built) {
        Some(interface) => quote!(_values.ServiceRequest[$(quoted(format!("connections.{}", interface.leased())))]),
        None if built.is_recorded() => quote!(_values.Recorded),
        None => quote!(_values.Declaration),
    };
    let (head, bases): (python::Tokens, python::Tokens) = match (built.is_expression, built.naming(), module.contents(built).next()) {
        (true, Some(_), _) => (quote!($local[Named: bool = bool]), quote!(_values.Unresolved[Named], _values.Declaration)),
        (true, None, Some(_)) => (quote!($local[Contents]), quote!(_values.Unresolved[Contents], _values.Declaration)),
        (true, None, None) => (quote!($local), quote!(_values.Unresolved[Any], _values.Declaration)),
        (false, Some(_), _) => (quote!($local[Named: bool = bool]), quote!($request, _values.Marker[Named])),
        (false, None, _) => (quote!($local), request),
    };
    let selections = module.annotations.rows(built).map(|rows| {
        let handles = rows.definition.into_iter().flat_map(|name| module.catalog.handles(name)).map(|handle| quote!($(Spelling(module).named(handle)))).collect_vec();
        let (word, bound) = (rows.word, if handles.is_empty() { quote!($(Spelling(module).named("Setting"))[Any]) } else { union(handles.into_iter()) });
        quote! {
            $['\n']
            def $word[Row: $bound](self, $word: Row, /) -> Row:
                $(documentation(&rows.description()))
                return _values.select(self, $word)
        }
    });
    let children = module.annotations.child(built).into_iter().flat_map(|child| {
        let rows = &quote!(Mapping[str, $(Spelling(module).named(&child.handle()))]);
        [quote!(_children: $rows), property(child.field, rows, &child.listing(), &quote!(self._children))]
    });
    class(&head, &summary(module, built), &bases, children.chain(output_members(module, built.outputs.as_ref())).chain(selections).collect())
}

// --- [BUILDERS]

fn address(kind: &str, name: &str) -> String { format!("f\"{kind}:{{{name}}}\"") }

fn stated(module: Module<'_>, parameter: &Parameter) -> python::Tokens {
    let name = &identifier(parameter.name());
    match module.annotations.conversion(parameter) {
        Some(Conversion::Address(kind)) => quote!($(address(kind, name))),
        Some(Conversion::Copied { dropped, .. }) => quote!(_values.copied($name, ($(for key in dropped join ($[' ']) => $(quoted(key)),)))),
        Some(Conversion::Linked(tag)) => quote!(_values.linked($name, $(quoted(tag)))),
        Some(Conversion::Rows) => quote!(_values.owned($name)),
        Some(Conversion::Sole) => quote!(_values.sole($name)),
        Some(Conversion::Tree) => quote!(_values.Data($name)),
        None => quote!($name),
    }
}

fn builder_function(module: Module<'_>, built: &Builder) -> python::Tokens {
    let (spelling, function, local) = (Spelling(module), &identifier(&built.name()), &local(&built.handle));
    let parameters = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.is_required)).collect_vec();
    let accepted = |parameter: &Parameter| spelling.annotation(module.catalog.accepted(parameter));
    let variable = |parameter: &Parameter| parameter.name().to_upper_camel_case();
    let contents = module.contents(built).map(|(argument, _)| variable(argument)).collect_vec();
    let bounds = module.contents(built).map(|(argument, content)| match content {
        Content::Expression => quote!($(variable(argument)): $(spelling.named("Entry"))),
        Content::Tree | Content::Selection(_) => quote!($(variable(argument)): $(accepted(argument))),
    });
    let bounds = bounds.collect_vec();
    let bounds: Option<python::Tokens> = bounds.first().map(|_| quote!([$(for bound in &bounds join (, ) => $bound)]));
    let stating = |parameter: &Parameter, is_stated: bool| -> python::Tokens {
        let own = module.content(built, parameter).map_or_else(|| accepted(parameter), |_| quote!($(variable(parameter))));
        quote!($(identifier(parameter.name())): $own$(if module.takes_named(parameter) => [Literal[True]])$(if !is_stated => $[' ']| None = None))
    };
    let part = |part: &Parameter| spelling.annotation(module.part(part));
    let rest: Option<python::Tokens> = match built.parts.as_slice() {
        [] => built.options.first().map(|_| quote!(*)),
        parts => Some(quote!(*declarations: $(union(parts.iter().map(part))))),
    };
    let named = rest.into_iter().chain(parameters.iter().skip(built.arguments.len()).map(|option| stating(option, option.is_required))).collect_vec();
    let signature = |arguments: &[Parameter], is_stated: bool, returned: &str| {
        let arguments = arguments.iter().map(|argument| stating(argument, argument.is_required || is_stated)).chain(arguments.first().map(|_| quote!(/)));
        listed(&quote!(def $function$(bounds.as_ref())$("(")), &arguments.chain(named.iter().cloned()).collect_vec(), &format!(") -> {returned}:"))
    };
    let overloads = built.forms().into_iter().filter_map(|(arguments, is_named)| {
        let returned = format!("{local}[Literal[{}]]", is_named?.to_string().to_upper_camel_case());
        Some(quote!(@overload$['\r']$(signature(arguments, true, &returned)) ...$['\r']))
    });
    let returned = if contents.is_empty() { local.clone() } else { format!("{local}[{}]", contents.join(" | ")) };

    let kinds = |word: &str, is_list: bool| -> Option<python::Tokens> {
        let rows = built.parts.iter().filter(|own| own.is_list() == is_list).map(|own| quote!($(part(own)): $(quoted(&own.key)))).collect_vec();
        rows.first().map(|_| listed(&quote!($word=$("{")), &rows, "}"))
    };
    let fields = parameters.iter().map(|parameter| quote!($(quoted(&parameter.key)): $(stated(module, parameter))));
    let fields = fields.chain(built.constants.iter().map(|constant| quote!($(quoted(&constant.key)): $(quoted(module.version))))).collect_vec();
    let given = [
        Some(quote!($local)),
        Some(listed(&quote!($("{")), &fields, "}")),
        built.parts.first().map(|_| quote!(declarations)),
        kinds("one", false),
        kinds("many", true),
        built.tag.as_ref().map(|tag| quote!(tag=$(quoted(tag)))),
        built.shared().map(|(parameter, kind)| (identifier(parameter.name()), kind)).map(|(name, kind)| quote!(reference=None if $(&name) is None else $(address(kind, &name)))),
        built.identity().filter(|(_, kind)| kind.is_none()).map(|(parameter, _)| quote!(reference=$(identifier(parameter.name())))),
        module.annotations.child(built).map(|child| {
            let [field, kind, implied] = [child.field, child.kind, child.implied].map(quoted);
            quote!(children=_values.Children(field=$field, kind=$kind, implied=$implied, made=$(spelling.named(&child.handle()))))
        }),
    ];
    quote! {
        $(for overload in overloads => $overload)
        $(signature(&built.arguments, false, &returned))
            $(documentation(&documented(module, built, &parameters)))
            $(listed(&quote!(return _values.build$("(")), &given.into_iter().flatten().collect_vec(), ")"))
    }
}
