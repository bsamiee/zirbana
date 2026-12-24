use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::{Either, Itertools};
use zirbana::names::PYTHON_KEYWORDS;

use crate::builders::{Bindings, Builder, Form, Language, Module, Parameter, ParameterKind, Site, formatted, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "# --- [DECLARATIONS] ---------------------------------------------------------------------\n\n", file };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file<'read, 'description>(site: Site<'read, 'description>, builders: &'read [Builder<'description>]) -> (PathBuf, String) {
    let Site { read, module, .. } = site;
    let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).flat_map(|(name, (_, node))| shape(site, name, node));
    let handles = read.children().filter(|child| read.home(child.row) == Some(module)).map(|child| {
        let declared = quote! {
            class $(handle(child.row))($(value("Written"))):
                $(docstring([format!("{} {}() returned under a name, for builders that reference one.", child.row, child.builder)]))
        };
        (handle(child.row), declared)
    });
    let functions = builders.iter().map(|built| (spelled(built.name), function(site, built)));
    let declared = shapes.chain(handles).chain(functions).collect::<Vec<_>>();
    let submodules = read.modules.keys().filter(|provider| provider.package == module.package && provider.segments.split_last().is_some_and(|(_, within)| within == module.segments));
    let providers = submodules.filter_map(dotted).map(|(path, last)| (last, quote!($(python::import(path, last)))));
    let exported = declared.iter().map(|(name, _)| (name.as_str(), quote!($name))).chain(providers).collect::<BTreeMap<_, _>>();
    let declarations: python::Tokens = quote! {
        __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
        $['\n']
        $(for (_, item) in &declared join ($['\n']) => $item)
    };
    let folder = iter::chain(["python", module.package], module.segments.iter().copied()).collect::<PathBuf>();
    let (path, summary) = match module.segments.as_slice() {
        [] => (folder.join("__init__.py"), "\"\"\"Builders of a definition, and the shapes they return.\"\"\"\n\n"),
        _ => (folder.with_extension("py"), ""),
    };
    (path, [summary, &formatted(&declarations)].concat())
}

// --- [NAMES]

fn is_keyword(word: &str) -> bool { PYTHON_KEYWORDS.binary_search(&word).is_ok() }

fn is_attribute(key: &str) -> bool { identifier(key) && !key.contains('$') && !is_keyword(key) }

fn spelled(word: &str) -> String {
    let snake = AsSnakeCase(word).to_string();
    if is_keyword(&snake) { format!("{snake}_") } else { snake }
}

fn handle(row: &str) -> String { format!("{row}Handle") }

fn dotted<'description>(module: &Module<'description>) -> Option<(String, &'description str)> {
    let (last, within) = module.segments.split_last()?;
    Some((iter::chain([module.package], within.iter().copied()).join("."), *last))
}

fn named(site: Site<'_, '_>, home: &str, name: String) -> python::Tokens {
    match site.read.home(home).filter(|&home| home != site.module) {
        Some(home) => match dotted(home) {
            Some((path, last)) => quote!($(python::import(path, last)).$name),
            None => quote!($(python::import(home.package, name).qualified())),
        },
        None => quote!($name),
    }
}

fn value(item: &str) -> python::Import { python::import("zirbana._values", item).qualified() }

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(for word in words join (, ) => $(quoted(word)))]) }

fn is_text(read: &Bindings<'_>, typed: &SchemaNode<'_>) -> bool {
    match &typed.shape {
        SchemaType::String => typed.role.is_none(),
        SchemaType::Named(name) => read.shapes.get(name).is_some_and(|(_, node)| is_text(read, node)),
        SchemaType::Union(members) => members.iter().any(|member| is_text(read, member)),
        _ => false,
    }
}

fn annotated(site: Site<'_, '_>, typed: &SchemaNode<'_>) -> python::Tokens {
    let generic = |name: &str| python::import("collections.abc", name);
    match &typed.shape {
        SchemaType::String | SchemaType::Identifier(_) => quote!(str),
        SchemaType::Integer => quote!(int),
        SchemaType::Number => quote!(float),
        SchemaType::Boolean => quote!(bool),
        SchemaType::Word(word) => literal([*word]),
        SchemaType::Named(name) => named(site, name, (*name).to_owned()),
        SchemaType::Handle(row) => named(site, row, handle(row)),
        SchemaType::Record(_) => quote!($(typed.name.as_ref().map(|(home, name)| named(site, home, name.clone())))),
        SchemaType::List { item, .. } if is_text(site.read, item) => quote!($(generic("MutableSequence"))[$(annotated(site, item))] | tuple[$(annotated(site, item)), ...]),
        SchemaType::List { item, .. } => quote!($(generic("Sequence"))[$(annotated(site, item))]),
        SchemaType::Map(item) => quote!($(generic("Mapping"))[str, $(annotated(site, item))]),
        SchemaType::Union(members) => {
            let (words, rest): (Vec<_>, Vec<_>) =
                members.iter().partition_map(|member| if let SchemaType::Word(word) = member.shape { Either::Left(word) } else { Either::Right(annotated(site, member)) });
            quote!($(for member in (!words.is_empty()).then(|| literal(words)).into_iter().chain(rest) join ($[' ']|$[' ']) => $member))
        }
    }
}

// --- [DOCSTRINGS]

fn docstring<Line>(lines: impl IntoIterator<Item = Line>) -> python::Tokens
where Line: AsRef<str> {
    const QUOTES: &str = "\"\"\"";
    match &lines.into_iter().map(|line| line.as_ref().replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>() {
        [] => python::Tokens::new(),
        [line] => quote!($(static_literal(QUOTES))$line$(static_literal(QUOTES))),
        [first, rest @ ..] => quote! {
            $(static_literal(QUOTES))$first$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))
            $(static_literal(QUOTES))
        },
    }
}

fn documented<'text>(built: &'text Builder<'_>, parameters: &[&'text Parameter<'_>]) -> Vec<Cow<'text, str>> {
    let described = parameters.iter().filter_map(|parameter| Some(format!("    {}: {}", argument(parameter), parameter.node.doc?.lines().join("\n        ")))).collect::<Vec<_>>();
    let listed = described.iter().flat_map(|text| text.lines()).map(|line| Cow::Owned(line.to_owned()));
    let listed = (!described.is_empty()).then(|| iter::chain([Cow::Borrowed(""), Cow::Borrowed("Args:")], listed));
    built.doc.into_iter().flat_map(|summary| iter::chain(summary.lines().map(Cow::Borrowed), listed.clone().into_iter().flatten())).collect()
}

// --- [SHAPES]

fn shape<'description>(site: Site<'_, 'description>, name: &'description str, node: &SchemaNode<'description>) -> Vec<(String, python::Tokens)> {
    let typed = site.read.typed(node, name, name);
    let records = typed.nested().filter_map(|inner| inner.name.as_ref().filter(|(home, _)| *home == name).map(|(_, held)| (held.clone(), class(site, held, inner)))).collect::<Vec<_>>();
    let alias = records.iter().all(|(held, _)| held != name).then(|| {
        let declared = quote! {
            type $name = $(annotated(site, &typed))
            $(docstring(lines(node.doc)))
        };
        (name.to_owned(), declared)
    });
    alias.into_iter().chain(records).collect()
}

fn class(site: Site<'_, '_>, name: &str, node: &SchemaNode<'_>) -> python::Tokens {
    let fields = node.shape.record().into_iter().flatten().collect::<Vec<_>>();
    let stated = |field: &Field<'_>, annotation: python::Tokens| if field.required { annotation } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) };
    let typed_dict = python::import("typing", "TypedDict");
    let summary = lines(node.doc);
    if fields.iter().all(|(key, _)| is_attribute(key)) {
        return quote! {
            class $name($typed_dict):
                $(docstring(&summary))
                $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                $(for (key, field) in &fields join ($['\r']) =>
                    $(**key): $(stated(field, annotated(site, &field.node)))
                    $(docstring(lines(field.node.doc)))
                )
                $(if summary.is_empty() && fields.is_empty() { pass })
        };
    }
    let alias = |key: &str| format!("_{name}{}", AsUpperCamelCase(key));
    quote! {
        $(for (key, field) in &fields => type $(alias(key)) = $(annotated(site, &field.node))$['\r'])
        $name = $typed_dict($(quoted(name)), {$(for (key, field) in &fields join (, ) => $(quoted(**key)): $(stated(field, quote!($(alias(key))))))})
        $(docstring(&summary))
    }
}

// --- [BUILDERS]

fn argument(parameter: &Parameter<'_>) -> String { spelled(if let ParameterKind::Name { part, .. } = parameter.kind { part } else { parameter.key }) }

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    let read = site.read;
    let called = spelled(built.name);
    let signature = |form: &Form<'description>, parameters: &[&Parameter<'description>], omits: bool| {
        let stated = |parameter: &&Parameter<'description>| match parameter.kind {
            ParameterKind::Name { .. } => quote!($(argument(parameter)): str),
            _ if parameter.required && !omits => quote!($(argument(parameter)): $(annotated(site, &read.accepted(built, form, parameter)))),
            _ => quote!($(argument(parameter)): $(annotated(site, &read.accepted(built, form, parameter))) | None = None),
        };
        let (positional, keywords): (Vec<_>, Vec<_>) = parameters.iter().partition(|parameter| !matches!(parameter.kind, ParameterKind::Option));
        let members = form.declarations().map(|(_, _, shape, _)| named(site, shape, shape.to_owned())).collect::<Vec<_>>();
        let rest = match members.as_slice() {
            [] => keywords.first().map(|_| quote!(*)),
            members => Some(quote!(*declarations: $(for member in members join ($[' ']|$[' ']) => $member))),
        };
        let slash = positional.first().map(|_| quote!(/));
        positional.iter().map(stated).chain(slash).chain(rest).chain(keywords.iter().map(stated)).collect::<Vec<_>>()
    };
    let every = built.forms.iter().flat_map(|form| form.arguments().chain(form.options())).unique_by(|parameter| parameter.key).collect::<Vec<_>>();
    let result = &annotated(site, &SchemaNode::union(built.forms.iter().map(|form| read.returned(built, form))));
    let overloads = built.forms.iter().filter(|_| built.leading().is_some()).map(|form| {
        let parameters = form.arguments().chain(form.options()).collect::<Vec<_>>();
        quote! {
            @$(python::import("typing", "overload"))
            def $(&called)($(for parameter in signature(form, &parameters, false) join (, ) => $parameter)) -> $(annotated(site, &read.returned(built, form))): ...
        }
    });
    let given = quote!({$(for parameter in &every join (, ) => $(quoted(parameter.key)): $(argument(parameter)))});
    let declarations = built.forms.first().declarations().next().map(|_| quote!(, declarations));
    quote! {
        $(for overload in overloads => $overload$['\r'])
        def $(&called)($(for parameter in signature(built.forms.first(), &every, built.leading().is_some()) join (, ) => $parameter)) -> $result:
            $(docstring(documented(built, &every)))
            return $(python::import("typing", "cast"))($result, $(value("build"))($(Bindings::call(site, built)), $given$declarations))
    }
}
