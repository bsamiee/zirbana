use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use zirbana_document::contract::Role;
use zirbana_document::names::PYTHON_KEYWORDS;

use crate::declaration::schema::{Field, Node, Shape};
use crate::declaration::{self, Bindings, Builder, KERNEL, Made, Module};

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
    annotation(read, module, owner, node, referred, name, true)
}

fn annotation(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &Node<'_>, referred: bool, name: &str, role: bool) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    let row = |reference: &str| quote!($(python::import(module.package, KERNEL)).Row[$(named(module, home(read, reference), reference.to_owned()))]);
    let passed = role.then(|| declaration::valued(read, node)).flatten();
    match (&node.shape, passed) {
        _ if role
            && referred
            && let Some(builders) = declaration::uncalled(read, node) =>
        {
            let callable = python::import("collections.abc", "Callable");
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, uncalled.builder))]))
        }
        _ if role && let Some(builder) = declaration::keyed_builder(read, node) => {
            let narrowed = returned(read, module, builder);
            if referred { narrowed } else { quote!($(annotation(read, module, owner, node, false, name, false)) | $narrowed) }
        }
        (Shape::Map(_), _)
            if role
                && !referred
                && let Some(Role::Attach(reference)) = node.role =>
            quote!($(python::import("collections.abc", "Mapping"))[str, $(row(reference))]),
        (Shape::Map(item), passed) => {
            let values = declaration::alternatives(item, passed, referred).map(|value| inner(value, false, "Value"));
            let projected = referred.then(|| declaration::projected_map(read, node)).into_iter().flatten().map(row);
            quote!($(python::import("collections.abc", "Mapping"))[str, $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $[' ']| $arm)])
        }
        (
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Number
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
            | Shape::Number
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Record(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ },
            Some(passed),
        ) => quote!($(annotation(read, module, owner, node, false, name, false)) | $(inner(passed, false, ""))),
        (Shape::Null, None) => quote!(None),
        (Shape::String, None) => quote!(str),
        (Shape::Integer, None) => quote!(int),
        (Shape::Number, None) => quote!(float),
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
                    | Shape::Number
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

// --- [SHAPES] --------------------------------------------------------------------------

pub(super) fn shapes<'read>(read: &'read Bindings<'_>, module: &'read Module<'_>) -> impl Iterator<Item = (Vec<String>, Vec<String>, python::Tokens)> + 'read {
    fn value(field: &Field<'_>, annotation: python::Tokens) -> python::Tokens { if field.nullable { quote!($annotation | None) } else { annotation } }

    fn classes(read: &Bindings<'_>, module: &Module<'_>, node: &Node<'_>, name: &str, form: bool) -> Vec<(Vec<String>, Vec<String>, python::Tokens)> {
        match &node.shape {
            Shape::Record(fields) => {
                let placed = fields.iter().map(|(&key, field)| (key, field, child(name, form && fields.len() == 1 && matches!(field.node.shape, Shape::Record(_)), key))).collect::<Vec<_>>();
                let narrowed = read.narrowed.get(name);
                let frozen = |key: &str, field: &Field<'_>| {
                    let listed = narrowed.into_iter().flatten().any(|set| set.contains(key));
                    let narrows = matches!(&field.node.shape, Shape::Named { name: target, required: _ } if read.narrowed.contains_key(target));
                    listed || narrows || matches!(field.node.role, Some(Role::Attach(_)))
                };
                let stated = |key: &str, field: &Field<'_>, annotation| {
                    let ty = value(field, annotation);
                    let annotated = if frozen(key, field) { quote!($(python::import("typing", "ReadOnly"))[$ty]) } else { ty };
                    if field.required { annotated } else { quote!($(python::import("typing", "NotRequired"))[$annotated]) }
                };
                let summary = declaration::lines(node);
                let (aliases, class) = if fields.keys().all(|key| spoken(key)) {
                    let class = quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(&summary))
                            $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(declaration::lines(&field.node)))
                            )
                            $(if summary.is_empty() && fields.is_empty() { pass })
                    };
                    (Vec::new(), class)
                } else {
                    let declarations = placed
                        .iter()
                        .map(|(key, field, held)| {
                            let value = typed(read, module, Some(module), &field.node, false, held);
                            let alias = match (&field.node.shape, &field.node.role) {
                                (Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Null, None) => None,
                                _ => Some(format!("_{held}")),
                            };
                            let annotation = alias.as_ref().map_or_else(|| value.clone(), |label| quote!($label));
                            let entry = quote!($(quoted(*key)): $(stated(key, field, annotation)));
                            (alias, value, entry)
                        })
                        .collect::<Vec<_>>();
                    let aliases = declarations.iter().filter_map(|(alias, _, _)| alias.clone()).collect();
                    let class = quote! {
                        $(for (alias, value, _) in &declarations =>
                            $(if let Some(alias) = alias => type $alias = $value$['\r'])
                        )
                        $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {$(for (_, _, entry) in &declarations join (, ) => $entry)})
                        $(docstring(&summary))
                    };
                    (aliases, class)
                };
                iter::once((vec![name.to_owned()], aliases, class)).chain(placed.iter().flat_map(|(_, field, held)| classes(read, module, &field.node, held, false))).collect()
            }
            Shape::Union(members) => members.iter().flat_map(|member| classes(read, module, member, &variant(name, member), true)).collect(),
            Shape::List { item, non_empty: _ } => classes(read, module, item, &format!("{name}Item"), false),
            Shape::Map(item) => classes(read, module, item, &format!("{name}Value"), false),
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
        }
    }

    let held = read.shapes.iter().filter(move |(_, (home, _))| home == module);
    held.flat_map(move |(&name, (_, node))| {
        let fields = node.shape.record();
        let alias = fields.is_none().then(|| {
            let declared = quote! {
                type $name = $(typed(read, module, Some(module), node, false, name))
                $(docstring(declaration::lines(node)))
            };
            (vec![name.to_owned()], Vec::new(), declared)
        });
        let record = fields.zip(read.narrowed.get(name));
        let narrowings = record.into_iter().flat_map(|(members, listed)| listed.iter().map(move |set| (members, set))).map(move |(members, set)| {
            let class = narrowed(name, set.iter().copied());
            let kept = set.iter().filter_map(|key| members.get_key_value(key));
            let declared = quote! {
                class $(&class)($name):
                    $(for (key, field) in kept join ($['\r']) =>
                        $(*key): $(python::import("typing", "ReadOnly"))[$(value(field, typed(read, module, Some(module), &field.node, false, &child(name, false, key))))]
                    )
            };
            (vec![class], Vec::new(), declared)
        });
        iter::chain(alias, classes(read, module, node, name, false)).chain(narrowings)
    })
}
