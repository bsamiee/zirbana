use core::iter;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};

use crate::description::{self, Builder, Description, Made};
use crate::schema::{Node, Shape};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn keyword(word: &str) -> bool {
    matches!(
        word,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

pub(crate) fn spoken(key: &str) -> bool { !keyword(key) && !key.contains('$') && description::identifier(key) && (!key.starts_with("__") || key.ends_with("__")) }

pub(super) fn spelled(word: &str) -> String {
    let mut snake = AsSnakeCase(word).to_string();
    if keyword(&snake) {
        snake.push('_');
    }
    snake
}

pub(super) fn identity(word: &str) -> String { format!("{}Id", AsUpperCamelCase(word)) }

pub(super) fn child(name: &str, tagged: bool, key: &str) -> String { if tagged { format!("{name}Fields") } else { format!("{name}{}", AsUpperCamelCase(key)) } }

pub(super) fn narrowed<'field>(name: &str, fields: impl IntoIterator<Item = &'field str>) -> String {
    iter::once(name.to_owned()).chain(fields.into_iter().map(|field| AsUpperCamelCase(field).to_string())).collect()
}

pub(super) fn variant(name: &str, member: &Node<'_>) -> String {
    let Shape::Record(fields) = &member.shape else { return name.to_owned() };
    narrowed(name, fields.keys().copied())
}

// --- [REFERENCES]

pub(super) fn home<'description>(read: &Description<'description>, name: &str) -> Option<&'description str> { read.shapes.get(name).map(|(home, _)| *home) }

pub(super) fn dotted(module: &str) -> (String, &str) {
    match module.split_once('/') {
        None => (module.to_owned(), "_generated"),
        Some((package, rest)) => match rest.rsplit_once('/') {
            None => (format!("{package}._generated"), rest),
            Some((within, last)) => (format!("{package}._generated.{}", within.replace('/', ".")), last),
        },
    }
}

pub(super) fn named(module: &str, home: Option<&str>, name: String) -> python::Tokens {
    let Some((path, last)) = home.filter(|other| *other != module).map(dotted) else { return quote!($name) };
    quote!($(python::import(path, last)).$name)
}

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens {
    let import = python::import("typing", "Literal");
    quote!($import[$(for word in words join (, ) => $(quoted(word)))])
}

pub(super) fn typed(read: &Description<'_>, module: &str, owner: Option<&str>, node: &Node<'_>, referred: bool, name: &str) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    match (&node.shape, description::valued(read, node)) {
        _ if referred && let Some(builders) = description::uncalled(read, node) => {
            let callable = python::import("collections.abc", "Callable");
            quote!($(for (_, _, builder) in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, builder))]))
        }
        (Shape::Map(item), passed) => {
            let values = match (passed, referred) {
                (Some(passed), true) => inner(passed, false, "Value"),
                (Some(passed), false) => quote!($(inner(item, false, "Value")) | $(inner(passed, false, "Value"))),
                (None, _) => inner(item, false, "Value"),
            };
            quote!($(python::import("collections.abc", "Mapping"))[str, $values])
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
                .map(|member| {
                    let Shape::Word(word) = &member.shape else { return None };
                    (!referred || description::uncalled(read, member).is_none()).then_some(*word)
                })
                .collect::<Vec<_>>();
            let first = said.iter().position(Option::is_some);
            let printed = iter::zip(members, &said).enumerate().filter_map(|(index, (member, word))| match word {
                Some(_) => (first == Some(index)).then(|| literal(said.iter().flatten().copied())),
                None => Some(typed(read, module, owner, member, referred, &variant(name, member))),
            });
            quote!($(for member in printed join ($[' ']|$[' ']) => $member))
        }
        (Shape::Named { name: shape, required }, None) => match (read.attached.get(*shape), read.identities.get(*shape)) {
            (Some(row), _) if referred => named(module, home(read, row), (*row).to_owned()),
            (_, Some(kind)) if referred => named(module, home(read, kind.shape), kind.shape.to_owned()),
            (_, Some(kind)) => named(module, home(read, kind.shape), identity(kind.word)),
            (_, None) => named(module, home(read, shape), narrowed(shape, required.iter().copied())),
        },
    }
}

pub(super) fn returned(read: &Description<'_>, module: &str, builder: &Builder<'_>) -> python::Tokens {
    match (&builder.made, &builder.form) {
        (Made::Word(word), _) => literal([*word]),
        (Made::Record { tag: _, fields: _ }, Some(member)) => named(module, home(read, builder.shape), variant(builder.shape, member)),
        (Made::Record { tag: _, fields: _ }, None) => named(module, home(read, builder.shape), builder.shape.to_owned()),
    }
}

// --- [DOCSTRINGS]

pub(super) fn docstring<'line>(lines: impl IntoIterator<Item = &'line str>) -> python::Tokens {
    const QUOTES: &str = "\"\"\"";
    match &lines.into_iter().map(|line| line.replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>() {
        [] => python::Tokens::new(),
        [line] => quote!($(static_literal(QUOTES))$line$(static_literal(QUOTES))),
        [first, rest @ ..] => quote! {
            $(static_literal(QUOTES))$first$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))
            $(static_literal(QUOTES))
        },
    }
}
