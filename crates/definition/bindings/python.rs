use core::iter;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::{Either, Itertools};
use zirbana::names::python_identifier;

use crate::builders::{Bindings, Builder, Child, Conversion, Language, Parameter, ParameterKind, Site, formatted, homed, identifier};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language {
    header: r#""""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

"#,
    file,
};

const WIDTH: usize = 120;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file(site: Site<'_, '_>) -> (PathBuf, String) {
    let types = definitions(site.read).into_iter().filter(|(name, _)| homed(name).0 == site.module).map(|(name, node)| (homed(&name).1.to_owned(), definition(site, &name, &node)));
    let handles = site.children().map(|child| {
        let name = handle(homed(child.row).1);
        let declared = quote! {
            class $(&name)($(value(site, "Declaration"))):
                $(docstring([format!("One of the {} of `{}()`, for builders that take one.", child.field, python_identifier(&child.builder))]))
                $['\n']
                __slots__ = ()
        };
        (name, declared)
    });
    let builders = site.builders().flat_map(|built| [(homed(&made(site, built)).1.to_owned(), class(site, built)), (python_identifier(&built.name), function(site, built))]);
    let declared = types.chain(handles).chain(builders).collect::<Vec<_>>();
    let providers = site.read.modules().into_iter().flatten().filter(|_| site.module.is_none()).collect::<Vec<_>>();
    let shared = site.module.is_none().then(|| value(site, "ListOf"));
    let names =
        declared.iter().map(|(name, _)| (name.as_str(), quote!($name))).chain(providers.iter().map(|provider| (*provider, quote!($(*provider))))).chain(shared.map(|name| ("ListOf", quote!($name))));
    let names = names.collect::<BTreeMap<&str, python::Tokens>>().into_values().map(|name| quote!($(quoted(name)))).collect::<Vec<python::Tokens>>();
    let exports: python::Tokens = quote! {
        $(if !providers.is_empty() { lazy from $(site.package) import $(for provider in &providers join (, ) => $(*provider)) })

        $(listed(0, &quote!(__all__ =$[' ']), ["[", "]"], &names, &python::Tokens::new()))
    };
    let items = iter::once(&exports).chain(declared.iter().map(|(_, item)| item));
    let source: python::Tokens = quote!($(for item in items join ($['\n']$(static_literal("\n"))) => $item));
    (PathBuf::from("python").join(site.package).join(site.module.unwrap_or("__init__")).with_extension("py"), formatted(&source))
}

fn listed(column: usize, head: &python::Tokens, [open, close]: [&'static str; 2], items: &[python::Tokens], tail: &python::Tokens) -> python::Tokens {
    let line: python::Tokens = quote!($head$(static_literal(open))$(for item in items join (, ) => $item)$(static_literal(close))$tail);
    if line.to_string().is_ok_and(|text| column + text.len() < WIDTH) {
        line
    } else {
        quote! {
            $head$(static_literal(open))
                $(for item in items join ($['\r']) => $item,)
            $(static_literal(close))$tail
        }
    }
}

// --- [NAMES]

fn is_attribute(key: &str) -> bool { identifier(key) && !key.contains('$') && !python_identifier(key).ends_with('_') }

fn qualified(module: Option<&str>, name: &str) -> String { module.into_iter().chain([name]).join(".") }

fn handle(row: &str) -> String { format!("{row}Handle") }

fn made<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> String {
    let name = qualified(built.module, &AsUpperCamelCase(&built.name).to_string());
    let is_taken = site.read.shape(&name).is_some_and(|node| node.shape.record().is_none());
    match site.read.returned(built).name {
        Some((_, variant)) if is_taken => qualified(built.module, homed(&variant).1),
        _ => name,
    }
}

fn named(site: Site<'_, '_>, name: &str) -> python::Tokens {
    match homed(name) {
        (module, local) if module == site.module => quote!($local),
        (Some(module), local) => quote!($module.$local),
        (None, local) => quote!($(python::import(site.package, local).qualified())),
    }
}

fn value(site: Site<'_, '_>, item: &str) -> python::Import { python::import(format!("{}._values", site.package), item) }

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(for word in words join (, ) => $(quoted(word)))]) }

fn annotated(site: Site<'_, '_>, typed: &SchemaNode<'_>) -> python::Tokens {
    match &typed.shape {
        _ if let Some(built) = site.read.maker(typed) => named(site, &made(site, built)),
        SchemaType::String | SchemaType::Identifier(_) => quote!(str),
        SchemaType::Integer => quote!(int),
        SchemaType::Number => quote!(float),
        SchemaType::Boolean => quote!(bool),
        SchemaType::Word(word) => literal([*word]),
        SchemaType::Named(name) => named(site, name),
        SchemaType::Handle(row) => named(site, &handle(row)),
        SchemaType::Record(_) => quote!($(typed.name.as_ref().map(|(_, name)| named(site, name)))),
        SchemaType::List { item, .. } => quote!($(value(site, "ListOf"))[$(annotated(site, item))]),
        SchemaType::Map(item) => quote!($(python::import("collections.abc", "Mapping"))[str, $(annotated(site, item))]),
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
    match &lines.into_iter().map(|line| line.as_ref().trim_end().replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>() {
        [] => python::Tokens::new(),
        [line] => quote!($(static_literal(QUOTES))$line$(static_literal(QUOTES))),
        [first, rest @ ..] => quote! {
            $(static_literal(QUOTES))$first$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))
            $(static_literal(QUOTES))
        },
    }
}

fn prose(read: &Bindings<'_>, keys: &[&str], doc: Option<&str>) -> Vec<String> {
    let is_name = |word: &str| {
        let is_parameter = |built: &Builder<'_>| iter::chain(built.arguments(), built.options()).any(|parameter| parameter.key == word);
        read.builders().any(|built| built.name == word || qualified(built.module, &built.name) == word || is_parameter(built))
    };
    let translated = |word: &str| match word {
        "true" | "false" => AsUpperCamelCase(word).to_string(),
        _ if !keys.contains(&word) && is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    let text = doc.map(|text| text.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`"));
    text.iter().flat_map(|held| held.lines()).map(str::to_owned).collect()
}

fn summary(read: &Bindings<'_>, built: &Builder<'_>) -> Vec<String> {
    match prose(read, &[], built.doc) {
        lines if lines.is_empty() => vec![format!("Declaration that `{}()` makes.", qualified(built.module, &python_identifier(&built.name)))],
        lines => lines,
    }
}

fn documented(read: &Bindings<'_>, built: &Builder<'_>, parameters: &[&Parameter<'_>]) -> Vec<String> {
    let described = parameters.iter().filter_map(|parameter| {
        let text = prose(read, &[], parameter.node.doc).join("\n        ");
        (!text.is_empty()).then(|| format!("    {}: {text}", python_identifier(parameter.argument())))
    });
    let described = described.collect::<Vec<_>>();
    let heading = (!described.is_empty()).then_some(["", "Args:"]).into_iter().flatten();
    summary(read, built).into_iter().chain(heading.chain(described.iter().flat_map(|text| text.lines())).map(str::to_owned)).collect()
}

// --- [TYPES]

fn definitions<'description>(read: &Bindings<'description>) -> BTreeMap<String, SchemaNode<'description>> {
    let within = |node: &SchemaNode<'description>| match node.shape.named() {
        _ if read.maker(node).is_some() => Vec::new(),
        Some(name) => read.shape(name).map(|shape| read.typed(shape, name, name)).into_iter().collect(),
        None => node.children().into_iter().cloned().collect(),
    };
    let mut pending = read.builders().flat_map(|built| iter::chain(built.arguments(), built.options()).map(move |parameter| read.accepted(built, parameter))).collect::<Vec<_>>();
    let mut reached = HashSet::new();
    while let Some(node) = pending.pop() {
        if reached.insert(node.clone()) {
            pending.extend(within(&node));
        }
    }
    let declared = reached.iter().filter(|node| read.maker(node).is_none()).filter_map(|node| match (node.shape.named(), &node.name) {
        (Some(name), _) => Some((name.to_owned(), within(node).pop()?)),
        (None, held) => held.as_ref().map(|(_, name)| (name.clone(), node.clone())),
    });
    declared.collect()
}

fn definition(site: Site<'_, '_>, name: &str, node: &SchemaNode<'_>) -> python::Tokens {
    let local = homed(name).1;
    match &node.name {
        Some((_, held)) if held == name => dictionary(site, local, node),
        _ => quote! {
            type $local = $(annotated(site, node))
            $(docstring(prose(site.read, &[], site.read.shape(name).and_then(|shape| shape.doc))))
        },
    }
}

fn dictionary(site: Site<'_, '_>, local: &str, node: &SchemaNode<'_>) -> python::Tokens {
    let fields = node.shape.record().into_iter().flatten().collect::<Vec<_>>();
    let keys = fields.iter().map(|(key, _)| **key).collect::<Vec<_>>();
    let summary = prose(site.read, &keys, node.doc);
    let stated = |field: &Field<'_>, annotation: python::Tokens| if field.required { annotation } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) };
    let typed_dict = python::import("typing", "TypedDict");
    if keys.iter().all(|key| is_attribute(key)) {
        quote! {
            class $local($typed_dict):
                $(docstring(&summary))
                $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                $(for (key, field) in &fields join ($['\r']) =>
                    $(**key): $(stated(field, annotated(site, &field.node)))
                    $(docstring(prose(site.read, &keys, field.node.doc)))
                )
                $(if summary.is_empty() && fields.is_empty() { pass })
        }
    } else {
        let rows = fields.iter().map(|(key, field)| quote!($(quoted(**key)): $(stated(field, quote!($(quoted(annotated(site, &field.node)))))))).collect::<Vec<python::Tokens>>();
        quote! {
            $local = $typed_dict($(quoted(local)), $(listed(0, &python::Tokens::new(), ["{", "}"], &rows, &python::Tokens::new())))
            $(docstring(&summary))
        }
    }
}

// --- [BUILDERS]

fn children<'description>(read: &Bindings<'description>, built: &Builder<'description>) -> impl Iterator<Item = Child<'description>> {
    read.children().filter(move |child| child.parent == built.shape && child.builder == built.name)
}

fn class<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    quote! {
        class $(homed(&made(site, built)).1)($(value(site, "Declaration"))):
            $(docstring(summary(site.read, built)))
            $['\n']
            __slots__ = ()
            $(for child in children(site.read, built) => _children: $(python::import("collections.abc", "Mapping"))[str, $(named(site, &handle(child.row)))])
            $(for child in children(site.read, built) {
                $['\n']
                @property
                def $(python_identifier(child.field))(self) -> $(python::import("collections.abc", "Mapping"))[str, $(named(site, &handle(child.row)))]:
                    $(docstring([format!("The {} by name. Without any stated, the only one is `{}`.", child.field, child.implied)]))
                    return self._children
            })
    }
}

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    let read = site.read;
    let arguments = built.arguments().collect::<Vec<_>>();
    let options = built.options().sorted_by_key(|parameter| !parameter.required).collect::<Vec<_>>();
    let every = iter::chain(&arguments, &options).copied().collect::<Vec<_>>();
    let helper = |item: &str| {
        let import = value(site, item);
        if every.iter().any(|parameter| python_identifier(parameter.argument()) == item) { import.qualified() } else { import }
    };
    let address = |kind: &str, name: &str| -> python::Tokens { quote!(f$(quoted(format!("{kind}:{{{name}}}")))) };
    let stated = |parameter: &&Parameter<'description>| -> python::Tokens {
        match parameter.kind {
            ParameterKind::Name { .. } => quote!($(python_identifier(parameter.argument())): str),
            _ => quote!($(python_identifier(parameter.argument())): $(annotated(site, &read.accepted(built, parameter)))$(if !parameter.required { $[' ']| None = None })),
        }
    };
    let entry = |parameter: &&Parameter<'description>| -> python::Tokens {
        let name = python_identifier(parameter.argument());
        let given: python::Tokens = match (parameter.kind, read.conversion(&parameter.node, &built.parameters)) {
            (ParameterKind::Name { kind, .. }, _) => address(kind, &name),
            (_, Some(Conversion::Sole(_))) => quote!($(helper("sole"))($name)),
            (_, Some(Conversion::Linked { tag, child, .. })) => quote!($(helper("linked"))($name, $(quoted(tag)), $(named(site, &handle(child.row))))),
            (_, Some(Conversion::Copied { dropped, .. })) => {
                quote!($(helper("copied"))($name, ($(for key in &dropped join (, ) => $(quoted(*key)))$(if dropped.len() == 1 { , }))))
            }
            (_, Some(Conversion::Children(_)) | None) => quote!($name),
        };
        quote!($(quoted(parameter.key)): $given)
    };
    let members = built.declarations().map(|(field, shape, single)| (annotated(site, &SchemaNode::bare(SchemaType::Named(shape))), field, single)).collect::<Vec<_>>();
    let rest = match members.as_slice() {
        [] => options.first().map(|_| quote!(*)),
        members => Some(quote!(*declarations: $(for (member, ..) in members join ($[' ']|$[' ']) => $member))),
    };
    let slash = arguments.first().map(|_| quote!(/));
    let parameters = arguments.iter().map(stated).chain(slash).chain(rest).chain(options.iter().map(stated)).collect::<Vec<python::Tokens>>();
    let constants = built.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Version)).map(|parameter| quote!($(quoted(parameter.key)): $(quoted(site.version))));
    let fields = every.iter().map(entry).chain(constants).collect::<Vec<python::Tokens>>();
    let kinds = |word: &str, wanted: bool| {
        let rows = members.iter().filter(|(.., single)| *single == wanted).map(|(member, field, _)| quote!($member: $(quoted(*field)))).collect::<Vec<python::Tokens>>();
        (!rows.is_empty()).then(|| listed(8, &quote!($word=), ["{", "}"], &rows, &python::Tokens::new()))
    };
    let made = made(site, built);
    let result = homed(&made).1;
    let given = [
        Some(quote!($result)),
        Some(listed(8, &python::Tokens::new(), ["{", "}"], &fields, &python::Tokens::new())),
        members.first().map(|_| quote!(declarations)),
        kinds("one", true),
        kinds("many", false),
        built.tag.map(|tag| quote!(tag=$(quoted(tag)))),
        built.shared().map(|(key, kind)| quote!(reference=None if $(python_identifier(key)) is None else $(address(kind, &python_identifier(key))))),
        children(read, built)
            .next()
            .map(|child| quote!(children=$(helper("Children"))(field=$(quoted(child.field)), kind=$(quoted(child.kind)), implied=$(quoted(child.implied)), made=$(named(site, &handle(child.row)))))),
    ];
    let given = given.into_iter().flatten().collect::<Vec<python::Tokens>>();
    quote! {
        $(listed(0, &quote!(def $(python_identifier(&built.name))), ["(", ")"], &parameters, &quote!($[' ']-> $result:)))
            $(docstring(documented(read, built, &every)))
            $(listed(4, &quote!(return $(helper("build"))), ["(", ")"], &given, &python::Tokens::new()))
    }
}
