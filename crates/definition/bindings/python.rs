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

use crate::builders::{Bindings, Builder, Language, Parameter, ParameterKind, Site, formatted, homed, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "# --- [DECLARATIONS] ---------------------------------------------------------------------\n\n", file };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file(site: Site<'_, '_>) -> (PathBuf, String) {
    let shapes = site.shapes().flat_map(|(name, node)| shape(site, name, node));
    let handles = site.children().map(|child| {
        let name = handle(homed(child.row).1);
        let declared = quote! {
            class $(&name)($(value(site, "Written"))):
                $(docstring([format!("{} {}() returned under a name, for builders that reference one.", child.row, child.builder)]))
        };
        (name, declared)
    });
    let functions = site.builders().map(|built| (spelled(&built.name), function(site, built)));
    let declared = shapes.chain(handles).chain(functions).collect::<Vec<_>>();
    let providers = site.read.modules().into_iter().flatten().filter(|_| site.module.is_none()).map(|provider| (provider, quote!($(python::import(site.package, provider)))));
    let exported = declared.iter().map(|(name, _)| (name.as_str(), quote!($name))).chain(providers).collect::<BTreeMap<_, _>>();
    let declarations: python::Tokens = quote! {
        __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
        $['\n']
        $(for (_, item) in &declared join ($['\n']) => $item)
    };
    let folder = PathBuf::from("python").join(site.package);
    let (path, summary) = match site.module {
        None => (folder.join("__init__.py"), "\"\"\"Builders of a definition, and the shapes they return.\"\"\"\n\n"),
        Some(provider) => (folder.join(provider).with_extension("py"), ""),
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

fn named(site: Site<'_, '_>, name: &str) -> python::Tokens {
    match homed(name) {
        (module, local) if module == site.module => quote!($local),
        (Some(module), local) => quote!($(python::import(site.package, module)).$local),
        (None, local) => quote!($(python::import(site.package, local).qualified())),
    }
}

fn value(site: Site<'_, '_>, item: &str) -> python::Import { python::import(format!("{}._values", site.package), item).qualified() }

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(for word in words join (, ) => $(quoted(word)))]) }

fn is_text(read: &Bindings<'_>, typed: &SchemaNode<'_>) -> bool {
    match &typed.shape {
        SchemaType::String => typed.role.is_none(),
        SchemaType::Named(name) => read.shape(name).is_some_and(|node| is_text(read, node)),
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
        SchemaType::Named(name) => named(site, name),
        SchemaType::Handle(row) => named(site, &handle(row)),
        SchemaType::Record(_) => quote!($(typed.name.as_ref().map(|(_, name)| named(site, name)))),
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
    let described = parameters.iter().filter_map(|parameter| Some(format!("    {}: {}", spelled(parameter.argument()), parameter.node.doc?.lines().join("\n        ")))).collect::<Vec<_>>();
    let listed = described.iter().flat_map(|text| text.lines()).map(|line| Cow::Owned(line.to_owned()));
    let listed = (!described.is_empty()).then(|| iter::chain([Cow::Borrowed(""), Cow::Borrowed("Args:")], listed));
    built.doc.into_iter().flat_map(|summary| iter::chain(summary.lines().map(Cow::Borrowed), listed.clone().into_iter().flatten())).collect()
}

// --- [SHAPES]

fn shape<'description>(site: Site<'_, 'description>, name: &'description str, node: &SchemaNode<'description>) -> Vec<(String, python::Tokens)> {
    let typed = site.read.typed(node, name, name);
    let local = homed(name).1;
    let records =
        typed.nested().filter_map(|inner| inner.name.as_ref().filter(|(home, _)| *home == name).map(|(_, held)| (homed(held).1.to_owned(), class(site, homed(held).1, inner)))).collect::<Vec<_>>();
    let alias = records.iter().all(|(held, _)| held != local).then(|| {
        let declared = quote! {
            type $local = $(annotated(site, &typed))
            $(docstring(lines(node.doc)))
        };
        (local.to_owned(), declared)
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

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    let read = site.read;
    let stated = |parameter: &&Parameter<'description>| match parameter.kind {
        ParameterKind::Name { .. } => quote!($(spelled(parameter.argument())): str),
        _ => quote!($(spelled(parameter.argument())): $(annotated(site, &read.accepted(built, parameter)))$(if !parameter.required { $[' ']| None = None })),
    };
    let (positional, keywords) = (built.arguments().collect::<Vec<_>>(), built.options().collect::<Vec<_>>());
    let every = positional.iter().chain(&keywords).copied().collect::<Vec<_>>();
    let members = built.declarations().map(|(_, shape, _)| named(site, shape)).collect::<Vec<_>>();
    let rest = match members.as_slice() {
        [] => keywords.first().map(|_| quote!(*)),
        members => Some(quote!(*declarations: $(for member in members join ($[' ']|$[' ']) => $member))),
    };
    let slash = positional.first().map(|_| quote!(/));
    let parameters = positional.iter().map(stated).chain(slash).chain(rest).chain(keywords.iter().map(stated));
    let result = &annotated(site, &read.returned(built));
    let given = quote!({$(for parameter in &every join (, ) => $(quoted(parameter.key)): $(spelled(parameter.argument())))});
    let declarations = members.first().map(|_| quote!(, declarations));
    quote! {
        def $(spelled(&built.name))($(for parameter in parameters join (, ) => $parameter)) -> $result:
            $(docstring(documented(built, &every)))
            return $(python::import("typing", "cast"))($result, $(value(site, "build"))($(Bindings::call(site, built)), $given$declarations))
    }
}
