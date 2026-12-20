use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use zirbana_document::contract::Role;
use zirbana_document::names::PYTHON_KEYWORDS;

use crate::declaration::{self, Builder, Bindings, KERNEL, Made, Module};
use crate::declaration::schema::{Node, Shape};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn keyword(word: &str) -> bool { PYTHON_KEYWORDS.binary_search(&word).is_ok() }

pub(crate) fn spoken(key: &str) -> bool { !keyword(key) && !key.contains('$') && declaration::identifier(key) && (!key.starts_with("__") || key.ends_with("__")) }

pub(super) fn spelled(word: &str) -> String {
    let snake = AsSnakeCase(word).to_string();
    if keyword(&snake) { format!("{snake}_") } else { snake }
}

pub(super) fn identity(word: &str) -> String { format!("{}Id", AsUpperCamelCase(word)) }

pub(super) fn child(name: &str, tagged: bool, key: &str) -> String { if tagged { format!("{name}Fields") } else { format!("{name}{}", AsUpperCamelCase(key)) } }

pub(super) fn narrowed<'field>(name: &str, fields: impl IntoIterator<Item = &'field str>) -> String {
    iter::once(name.to_owned()).chain(fields.into_iter().map(|field| AsUpperCamelCase(field).to_string())).collect()
}

pub(super) fn variant(name: &str, member: &Node<'_>) -> String { member.shape.record().map_or_else(|| name.to_owned(), |fields| narrowed(name, fields.keys().copied())) }

// --- [REFERENCES]

pub(super) fn home<'read, 'description>(read: &'read Bindings<'description>, name: &str) -> Option<&'read Module<'description>> {
    let (home, _) = read.shapes.get(name)?;
    Some(home)
}

pub(super) fn dotted<'description>(module: &Module<'description>) -> (String, &'description str) {
    match &module.segments {
        [] => (module.package.to_owned(), "_generated"),
        [within @ .., last] => (iter::chain([module.package, "_generated"], within.iter().copied()).collect::<Vec<_>>().join("."), *last),
    }
}

pub(super) fn named(module: &Module<'_>, home: Option<&Module<'_>>, name: String) -> python::Tokens {
    match home.filter(|&other| other != module).map(dotted) {
        Some((path, last)) => quote!($(python::import(path, last)).$name),
        None => quote!($name),
    }
}

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens {
    let import = python::import("typing", "Literal");
    quote!($import[$(for word in words join (, ) => $(quoted(word)))])
}

pub(super) fn typed(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &Node<'_>, referred: bool, name: &str) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    let row = |reference: &str| quote!($(python::import(module.package, KERNEL)).Row[$(named(module, home(read, reference), reference.to_owned()))]);
    match (&node.shape, declaration::valued(read, node)) {
        _ if referred && let Some(builders) = declaration::uncalled(read, node) => {
            let callable = python::import("collections.abc", "Callable");
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, uncalled.builder))]))
        }
        _ if let Some(builder) = declaration::keyed_builder(read, node) => {
            let narrowed = returned(read, module, builder);
            if referred { narrowed } else { quote!($(typed(read, module, owner, &Node { role: None, ..node.clone() }, false, name)) | $narrowed) }
        }
        (Shape::Map(_), _) if !referred && let Some(Role::Attach(reference)) = node.role => quote!($(python::import("collections.abc", "Mapping"))[str, $(row(reference))]),
        (Shape::Map(item), passed) => {
            let values = declaration::alternatives(item, passed, referred).map(|value| inner(value, false, "Value"));
            let projected = referred.then(|| declaration::projected_map(read, node)).into_iter().flatten().map(|reference| row(reference));
            quote!($(python::import("collections.abc", "Mapping"))[str, $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $[' ']| $arm)])
        }
        (
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Record(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ },
            Some(passed),
        ) if referred => inner(passed, false, ""),
        (
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Record(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ },
            Some(passed),
        ) => quote!($(typed(read, module, owner, &Node { role: None, ..node.clone() }, false, name)) | $(inner(passed, false, ""))),
        (Shape::Null, None) => quote!(None),
        (Shape::String, None) => quote!(str),
        (Shape::Integer, None) => quote!(int),
        (Shape::Boolean, None) => quote!(bool),
        (Shape::Word(word), None) => literal([*word]),
        (Shape::List { item, non_empty: _ }, None) => quote!($(python::import("collections.abc", "Sequence"))[$(inner(item, referred, "Item"))]),
        (Shape::Record(_), None) => named(module, owner, name.to_owned()),
        (Shape::Union(members), None) => {
            let said = members
                .iter()
                .map(|member| match &member.shape {
                    Shape::Word(word) if !referred || declaration::uncalled(read, member).is_none() => Some(*word),
                    Shape::Null
                    | Shape::String
                    | Shape::Integer
                    | Shape::Boolean
                    | Shape::Word(_)
                    | Shape::List { item: _, non_empty: _ }
                    | Shape::Map(_)
                    | Shape::Record(_)
                    | Shape::Union(_)
                    | Shape::Named { name: _, required: _ } => None,
                })
                .collect::<Vec<_>>();
            let first = said.iter().position(Option::is_some);
            let printed = iter::zip(members, &said).enumerate().filter_map(|(index, (member, word))| match word {
                Some(_) if first == Some(index) => Some(literal(said.iter().flatten().copied())),
                Some(_) => None,
                None => Some(typed(read, module, owner, member, referred, &variant(name, member))),
            });
            quote!($(for member in printed join ($[' ']|$[' ']) => $member))
        }
        (Shape::Named { name: shape, required }, None) => match (read.attached.get(*shape), read.identities.get(*shape)) {
            (Some(_), _) if referred => row(shape),
            (_, Some(kind)) if referred => named(module, home(read, kind.shape), kind.shape.to_owned()),
            (_, Some(kind)) => named(module, home(read, kind.shape), identity(kind.word)),
            (_, None) => named(module, home(read, shape), narrowed(shape, required.iter().copied())),
        },
    }
}

pub(super) fn returned(read: &Bindings<'_>, module: &Module<'_>, builder: &Builder<'_>) -> python::Tokens {
    match (&builder.made, &builder.form) {
        (Made::Word(word), _) => literal([*word]),
        (Made::Record { tag: _, fields: _ }, Some(member)) => named(module, home(read, builder.shape), variant(builder.shape, member)),
        (Made::Record { tag: _, fields: _ }, None) => named(module, home(read, builder.shape), builder.shape.to_owned()),
    }
}

// --- [DOCSTRINGS]

pub(super) fn docstring<Line>(lines: impl IntoIterator<Item = Line>) -> python::Tokens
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
