//! Python: the names and types each generated module states, which its builders and its classes read.

use core::fmt;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};

use crate::description::{self, Builder, Description, Made};
use crate::schema::{Node, Role, Shape};

/// Whether `word` is a keyword of Python 3.15, as `keyword.kwlist` lists them, which no class field or parameter can be named.
pub(super) fn keyword(word: &str) -> bool {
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

/// Whether `key` names a field in a class body as written: an ASCII identifier, no keyword, and no name Python renames there.
pub(super) fn spoken(key: &str) -> bool { !keyword(key) && !key.contains('$') && description::identifier(key) && (!key.starts_with("__") || key.ends_with("__")) }

/// The module that exports a named shape.
pub(super) fn home<'description>(read: &Description<'description>, name: &str) -> Option<&'description str> { read.shapes.get(name).map(|(home, _)| *home) }

/// A word of the description as Python spells a name: in snake case, and with an underscore after a keyword.
pub(super) fn spelled(word: &str) -> String {
    let mut snake = AsSnakeCase(word).to_string();
    if keyword(&snake) {
        snake.push('_');
    }
    snake
}

/// The `NewType` an identity of the kind `word` is.
pub(super) fn identity(word: &str) -> String { format!("{}Id", AsUpperCamelCase(word)) }

/// A docstring of these lines, each quote and backslash escaped so no text ends it: none for no line, one line for one, else its lines and the closing quotes on their own.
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

/// The name of a record no name holds at `key` of the record `name`: where that record is a form of a union tagged by that key, the record it holds is
/// named for that form, else for both.
pub(super) fn child(name: &str, tagged: bool, key: &str) -> String { if tagged { format!("{name}Fields") } else { format!("{name}{}", AsUpperCamelCase(key)) } }

/// The name of a member of the union `name`: a record by its union and its keys, else the union's.
pub(super) fn variant(name: &str, member: &Node<'_>) -> String {
    match &member.shape {
        Shape::Record(fields) => format!("{name}{}", fmt::from_fn(|out| fields.keys().try_for_each(|key| write!(out, "{}", AsUpperCamelCase(key))))),
        Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Union(_) | Shape::Named(_) => name.to_owned(),
    }
}

/// The Python module a module of the description is, and the last of its names, which a module that reads it binds it under.
pub(super) fn dotted(module: &str) -> (String, &str) {
    let path = match module.split_once('/') {
        Some((package, rest)) => format!("{package}._generated.{}", rest.replace('/', ".")),
        None => format!("{module}._generated"),
    };
    (path, module.rsplit_once('/').map_or("_generated", |(_, last)| last))
}

/// A name `module` reads, read off `home`, the module that exports it, where that is another: Python reads a name off a module where it uses it,
/// by then every module has run, so modules that read each other each import while the other still runs.
pub(super) fn named(module: &str, home: Option<&str>, name: String) -> python::Tokens {
    let Some((path, alias)) = home.filter(|home| *home != module).map(dotted) else { return quote!($name) };
    quote!($(python::import(path, name).with_module_alias(alias)))
}

/// The type of the values `node` admits, as a document holds them, or as a writer passes them where `referred`: there an identity, alone, as the item of a list,
/// or as a member of a union, takes the value of the thing it names. A record no name holds takes `name`, which `owner` defines, and the item of a
/// list or a map takes it with `Item` or `Value` after it. A list of at least one is a sequence as every other list, whose emptiness the engine refuses.
pub(super) fn typed<'description>(read: &Description<'_>, module: &str, owner: Option<&str>, node: &Node<'description>, referred: bool, name: &str) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    // A value a key role marks outside a map: the value of the field that role names where a writer passes it, beside its own where a document holds it.
    if let Some(passed) = description::valued(read, node).filter(|_| !matches!(node.shape, Shape::Map(_))) {
        let own = typed(read, module, owner, &Node { role: None, ..node.clone() }, false, name);
        return if referred { inner(passed, false, "") } else { quote!($own | $(inner(passed, false, ""))) };
    }
    match &node.shape {
        Shape::Null => quote!(None),
        Shape::String => quote!(str),
        Shape::Integer => quote!(int),
        Shape::Boolean => quote!(bool),
        Shape::Word(word) => quote!($(python::import("typing", "Literal"))[$(quoted(*word))]),
        Shape::List { item, non_empty: _ } => quote!($(python::import("collections.abc", "Sequence"))[$(inner(item, referred, "Item"))]),
        Shape::Map(item) => {
            let values = match (description::valued(read, node), referred) {
                (Some(passed), true) => inner(passed, false, "Value"),
                (Some(passed), false) => quote!($(inner(item, false, "Value")) | $(inner(passed, false, "Value"))),
                (None, _) => inner(item, false, "Value"),
            };
            quote!($(python::import("collections.abc", "Mapping"))[str, $values])
        }
        Shape::Record(_) => named(module, owner, name.to_owned()),
        Shape::Union(members) => {
            let spoken = |member: &Node<'description>| match &member.shape {
                Shape::Word(word) => Some(*word),
                Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named(_) => None,
            };
            // Runs of words join, and every other member stands alone, one a builder takes uncalled where `referred` as a callable of each of them.
            let members = members.chunk_by(|left, right| spoken(left).is_some() && spoken(right).is_some()).map(|chunk| match chunk {
                [member] if referred && matches!(member.role, Some(Role::Uncalled(_))) => {
                    let callable = python::import("collections.abc", "Callable");
                    let builders = description::uncalled(read, member).unwrap_or_default();
                    quote!($(for (_, _, other) in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, other))]))
                }
                [member] if spoken(member).is_none() => typed(read, module, owner, member, referred, &variant(name, member)),
                words => quote!($(python::import("typing", "Literal"))[$(for word in words.iter().filter_map(spoken) join (, ) => $(quoted(word)))]),
            });
            quote!($(for member in members join ($[' ']|$[' ']) => $member))
        }
        Shape::Named(shape) => match (read.attached.get(*shape), read.identities.get(*shape)) {
            (Some(row), _) if referred => named(module, home(read, row), (*row).to_owned()),
            (_, Some(kind)) if referred => named(module, home(read, kind.shape), kind.shape.to_owned()),
            (_, Some(kind)) => named(module, home(read, kind.shape), identity(kind.word)),
            (_, None) => named(module, home(read, shape), (*shape).to_owned()),
        },
    }
}

/// The type of what a builder returns: the word it makes, the form of a union it makes, or its named shape.
pub(super) fn returned(read: &Description<'_>, module: &str, builder: &Builder<'_>) -> python::Tokens {
    match (&builder.made, &builder.form) {
        (Made::Word(word), _) => quote!($(python::import("typing", "Literal"))[$(quoted(*word))]),
        (Made::Record { tag: _, fields: _ }, Some(member)) => named(module, home(read, builder.shape), variant(builder.shape, member)),
        (Made::Record { tag: _, fields: _ }, None) => named(module, home(read, builder.shape), builder.shape.to_owned()),
    }
}
