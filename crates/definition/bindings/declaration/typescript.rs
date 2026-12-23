use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;

use self::builders::{function, options_argument};
use crate::DeclarationError;
use crate::declaration::schema::{Field, Node, Shape};
use crate::declaration::{self, Bindings, Builder, Language, Made, Module, ParameterKind, Uncalled, identifier};
use crate::errors::{BuilderFault, FieldFault, NameFault};

mod builders;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Site<'read, 'description> {
    read: &'read Bindings<'description>,
    module: &'read Module<'description>,
    distinct: &'read BTreeSet<&'description str>,
    named: &'read BTreeSet<&'description str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

pub(crate) fn modules(read: &Bindings<'_>) -> Result<Vec<(PathBuf, String)>, NEVec<DeclarationError>> {
    fn file(site: Site<'_, '_>, builders: &[Builder<'_>]) -> Result<(PathBuf, String), NEVec<DeclarationError>> {
        fn reached<'read, 'description>(read: &'read Bindings<'description>, node: &Node<'description>) -> Vec<Uncalled<'read, 'description>> {
            declaration::uncalled(read, node).unwrap_or_else(|| match &node.shape {
                Shape::List { item, non_empty: _ } => reached(read, item),
                Shape::Union(members) => members.iter().flat_map(|member| reached(read, member)).collect(),
                Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Named { name: _, required: _ } => Vec::new(),
            })
        }

        fn faults(built: &Builder<'_>) -> impl Iterator<Item = DeclarationError> {
            let spelling = (!strict(built.name)).then(|| DeclarationError::Builder { builder: built.name.to_owned(), fault: BuilderFault::Unspelled });
            let spelled = built.arguments().map(|entry| match entry.kind {
                ParameterKind::Name { word: _, part } => (entry.key, part),
                _ => (entry.key, entry.key),
            });
            let names = iter::chain(built.options().next().map(|entry| (entry.key, "options")), spelled).collect::<Vec<_>>();
            let faults = names
                .iter()
                .filter_map(|(field, name)| match (strict(name), name.starts_with('_')) {
                    (false, _) => Some((*field, FieldFault::Unspelled)),
                    (true, true) => Some((*field, FieldFault::Collides)),
                    _ => None,
                })
                .chain(names.iter().copied().duplicates_by(|&(_, name)| name).map(|(field, _)| (field, FieldFault::Collides)))
                .map(|(field, fault)| DeclarationError::Field { builder: built.name.to_owned(), field: field.to_owned(), fault });
            iter::chain(spelling, faults).collect::<Vec<_>>().into_iter()
        }

        let Site { read, module, distinct, named } = site;
        let vendor = module.vendor();
        let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).collect::<Vec<_>>();
        let imported = builders.iter().flat_map(|built| declaration::placing(&built.made)).flat_map(|entry| reached(read, &entry.field.node));
        let imported = imported.filter(|uncalled| uncalled.module != module).map(|uncalled| (uncalled.module, uncalled.module.vendor().unwrap_or(uncalled.builder.name)));
        let imported = imported.collect::<BTreeSet<_>>();
        let declared = shapes.iter().map(|(name, _)| **name);
        let bound = builders.iter().map(|built| built.name).chain(vendor).chain(imported.iter().map(|&(_, name)| name)).chain(declared).collect::<Vec<_>>();
        let twice = bound.iter().copied().duplicates().map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Twice });
        let unspelled = iter::chain([module.package], module.segments.iter().copied())
            .chain(shapes.iter().map(|(name, _)| **name))
            .filter(|name| !strict(name))
            .map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Unspelled });
        let refusals = twice.chain(unspelled).chain(builders.iter().flat_map(faults)).collect::<Vec<_>>();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)?;
        let reserved = bound.iter().copied().collect::<BTreeSet<_>>();
        let candidates = builders.iter().filter_map(|built| {
            let arguments = built.arguments().collect::<Vec<_>>();
            let options = built.options().collect::<Vec<_>>();
            let overloaded = declaration::said(&built.made).is_some() || options_argument(&arguments, &options).is_some();
            let alias = format!("{}Options", AsUpperCamelCase(built.name));
            (!options.is_empty() && overloaded && !reserved.contains(alias.as_str())).then_some((built.name, alias))
        });
        let candidates = candidates.collect::<Vec<_>>();
        let counts = candidates.iter().counts_by(|(_, alias)| alias.clone());
        let aliases = candidates.into_iter().filter(|(_, alias)| counts.get(alias).copied() == Some(1)).collect::<BTreeMap<_, _>>();
        let unkeyed = BTreeSet::new();
        let tokens: js::Tokens = quote! {
            $(for (name, (_, node)) in shapes join ($['\n']) =>
                $(comment(declaration::lines(node)))
                export type $(*name) = $(typed(site, node, false, if named.contains(*name) { distinct } else { &unkeyed }));
            )
            $['\n']
            $(for built in builders join ($['\n']) => $(function(site, built, aliases.get(built.name).map(String::as_str))))
            $(if let Some(vendor) = vendor =>
                $['\n']
                export const $vendor: { $(for built in builders join (; ) => readonly $(built.name): typeof $(built.name)) } = { $(for built in builders join (, ) => $(built.name)) };
            )
        };
        let file = Path::new("generated").join(spelled(module)).with_extension("ts");
        Ok((file, [Language::TypeScript.header(), &crate::formatted(&tokens)].concat()))
    }

    let keyed = read.modules.values().flatten().flat_map(|built| built.keyed.iter().map(move |keyed| (built, keyed.by)));
    let maps = keyed.filter_map(|(built, by)| declaration::placing(&built.made).iter().find(|entry| entry.key == by));
    let items = maps.filter_map(|map| map.field.node.shape.map_value());
    let items = items.collect::<Vec<_>>();
    let distinct = read.keys.values().flat_map(|(values, tag)| declaration::words(read, values).into_iter().filter(move |word| tag.is_none_or(|tag| tag == *word))).collect::<BTreeSet<_>>();
    let named = items.iter().filter_map(|item| item.shape.named()).map(|(name, _)| name);
    let named = named.collect::<BTreeSet<_>>();
    let files = read.modules.iter().map(|(module, builders)| {
        let site = Site { read, module, distinct: &distinct, named: &named };
        match file(site, builders) {
            Ok(written) => Validated::Good(written),
            Err(refused) => Validated::Fail(refused),
        }
    });
    files.collect::<Validated<Vec<_>, _>>().ok()
}

// --- [NAMES]

fn strict(word: &str) -> bool {
    identifier(word)
        && !matches!(
            word,
            "arguments"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "eval"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "function"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        )
}

fn spelled(module: &Module<'_>) -> PathBuf { iter::once(module.package).chain(module.segments.iter().copied()).collect() }

fn path(module: &Module<'_>, home: &Module<'_>) -> String {
    let above = match module.segments.len() {
        0 => "./".to_owned(),
        depth => "../".repeat(depth),
    };
    format!("{above}{}.ts", spelled(home).display())
}

fn kernel_path(module: &Module<'_>) -> String { format!("{}kernel.ts", "../".repeat(module.segments.len() + 1)) }

fn kernel(module: &Module<'_>, name: &str) -> js::Import { js::import(kernel_path(module), name) }

fn builder(module: &Module<'_>, home: &Module<'_>, exported: &str) -> js::Tokens {
    match home.vendor() {
        _ if home == module => quote!($exported),
        Some(vendor) => quote!($(js::import(path(module, home), vendor)).$exported),
        None => quote!($(js::import(path(module, home), exported))),
    }
}

fn named(site: Site<'_, '_>, name: &str) -> js::Tokens {
    match site.read.shapes.get(name) {
        Some((home, _)) if home != site.module => quote!(import($(quoted(path(site.module, home)))).$name),
        Some(_) | None => quote!($name),
    }
}

fn key(name: &str) -> js::Tokens { if identifier(name) { quote!($name) } else { quote!($(quoted(name))) } }

fn option(field: &str) -> js::Tokens { if identifier(field) { quote!(options.$field) } else { quote!(options[$(quoted(field))]) } }

fn kept(field: &str) -> String { format!("_{}", AsUpperCamelCase(field)) }

fn worded(site: Site<'_, '_>, word: &str) -> js::Tokens {
    let distinct = site.distinct.contains(word);
    if distinct { quote!(import($(quoted(kernel_path(site.module)))).Distinct<$(quoted(word))>) } else { quote!($(quoted(word))) }
}

fn caller(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    let called = site.module.vendor().map_or_else(|| built.name.to_owned(), |vendor| format!("{vendor}.{}", built.name));
    quote!($(quoted(called)))
}

// --- [TYPES]

fn comment<Line>(lines: impl IntoIterator<Item = Line>) -> js::Tokens
where Line: AsRef<str> {
    match &lines.into_iter().map(|line| line.as_ref().replace("*/", "*\\/")).collect::<Vec<_>>() {
        [] => js::Tokens::new(),
        [line] => quote!($(static_literal("/**")) $line $(static_literal("*/"))),
        lines => quote! {
            $(static_literal("/**"))
            $(for line in lines join ($['\r']) => $[' ']*$(if !line.is_empty() { $[' ']$line }))
            $[' ']$(static_literal("*/"))
        },
    }
}

fn differs(read: &Bindings<'_>, node: &Node<'_>) -> bool {
    declaration::valued(read, node).is_some()
        || declaration::uncalled(read, node).is_some()
        || !declaration::projected_map(read, node).is_empty()
        || match &node.shape {
            Shape::Named { name, required: _ } => read.attached.contains_key(name) || read.identities.contains_key(name),
            Shape::List { item, non_empty: _ } | Shape::Map(item) => differs(read, item),
            Shape::Union(members) => members.iter().any(|member| differs(read, member)),
            Shape::Record(fields) => fields.values().any(|field| differs(read, &field.node)),
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::Word(_) => false,
        }
}

fn typed(site: Site<'_, '_>, node: &Node<'_>, referred: bool, words: &BTreeSet<&str>) -> js::Tokens { annotation(site, node, referred, words, true) }

fn annotation(site: Site<'_, '_>, node: &Node<'_>, referred: bool, words: &BTreeSet<&str>, role: bool) -> js::Tokens {
    fn known(read: &Bindings<'_>, node: &Node<'_>) -> bool {
        match &node.shape {
            Shape::Word(_) => true,
            Shape::Union(members) => members.iter().all(|member| known(read, member)),
            Shape::Named { name, required: _ } => read.shapes.get(name).is_some_and(|(_, named)| known(read, named)),
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) => false,
        }
    }
    fn primitive<'read, 'description>(read: &'read Bindings<'description>, node: &'read Node<'description>) -> Option<&'read Node<'description>> {
        match &node.shape {
            Shape::Null | Shape::String | Shape::Integer | Shape::Number | Shape::Boolean => node.role.is_none().then_some(node),
            Shape::Named { name, required: _ } => read.shapes.get(name).and_then(|(_, named)| primitive(read, named)),
            Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) => None,
        }
    }
    let read = site.read;
    let passed = role.then(|| declaration::valued(read, node)).flatten();
    match &node.shape {
        _ if role
            && referred
            && let Some(builders) = declaration::uncalled(read, node) =>
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => typeof $(builder(site.module, uncalled.module, uncalled.builder.name)))),
        shape
            if !matches!(shape, Shape::Map(_))
                && role
                && let Some(target) = declaration::keyed_builder(read, node) =>
        {
            let printed = returns(site, target);
            if referred { printed } else { quote!($(annotation(site, node, false, words, false)) | $printed) }
        }
        shape
            if !matches!(shape, Shape::Map(_))
                && let Some(other) = passed =>
        {
            let printed = typed(site, other, false, words);
            if referred { printed } else { quote!($(annotation(site, node, false, words, false)) | $printed) }
        }
        Shape::Null => quote!(null),
        Shape::String => quote!(string),
        Shape::Integer | Shape::Number => quote!(number),
        Shape::Boolean => quote!(boolean),
        Shape::Word(word) if words.contains(word) => quote!(import($(quoted(kernel_path(site.module)))).Distinct<$(quoted(*word))>),
        Shape::Word(word) => quote!($(quoted(*word))),
        Shape::List { item, non_empty } => match (typed(site, item, referred, &BTreeSet::new()), non_empty) {
            (item, false) => quote!(ReadonlyArray<$item>),
            (item, true) => quote!(readonly [$(&item), ...ReadonlyArray<$item>]),
        },
        Shape::Map(item) => {
            let unkeyed = BTreeSet::new();
            let values = declaration::alternatives(item, passed, referred).map(|value| typed(site, value, false, if passed.is_some_and(|held| core::ptr::eq(held, value)) { words } else { &unkeyed }));
            let projected = referred.then(|| declaration::projected_map(read, node)).into_iter().flatten().map(|reference| {
                let row = read.attached.get(reference).map(|row| named(site, row));
                let marker = kernel(site.module, "reference");
                quote!($[' ']| ($row & { readonly [$marker]: $(named(site, reference)) }))
            });
            quote!({ readonly [key: string]: $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $arm) })
        }
        Shape::Record(fields) => {
            let unkeyed = BTreeSet::new();
            record(fields.iter().map(|(&name, field)| {
                let value = typed(site, &field.node, false, &unkeyed);
                (name, declaration::lines(&field.node), field.required, nullable(field, value))
            }))
        }
        Shape::Union(members)
            if let Some(primitives) = members.iter().map(|member| primitive(read, member)).collect::<Option<Vec<_>>>()
                && let [first, ..] = primitives.as_slice()
                && primitives.iter().map(|held| &held.shape).all_equal() =>
            typed(site, first, referred, words),
        Shape::Union(members) => {
            let open = members.iter().any(|member| known(read, member));
            let members = members.iter().map(|member| {
                if open && matches!(member.shape, Shape::String) && declaration::valued(read, member).is_none() && declaration::keyed_builder(read, member).is_none() {
                    quote!((string & {}))
                } else {
                    typed(site, member, referred, words)
                }
            });
            quote!($(for member in members join ($[' ']|$[' ']) => $member))
        }
        Shape::Named { name, required } => match (read.attached.get(name), read.identities.get(name)) {
            (Some(row), _) if referred => quote!($(named(site, row)) & { readonly [$(kernel(site.module, "reference"))]: $(named(site, name)) }),
            (_, Some(kind)) if referred => named(site, kind.shape),
            (_, Some(kind)) => quote!($[str]($[const](kind.word):$(string))),
            (_, None) if required.is_empty() => named(site, name),
            (_, None) => picked(&named(site, name), required.iter().copied()),
        },
    }
}

fn picked<'field>(ty: &js::Tokens, required: impl IntoIterator<Item = &'field str>) -> js::Tokens {
    quote!($ty & Required<Pick<$ty, $(for field in required join ($[' ']|$[' ']) => $(quoted(field)))>>)
}

fn omitted<'field>(ty: &js::Tokens, dropped: impl IntoIterator<Item = &'field str>) -> js::Tokens { quote!(Omit<$ty, $(for field in dropped join ($[' ']|$[' ']) => $(quoted(field)))>) }

fn record<'field>(fields: impl IntoIterator<Item = (&'field str, Vec<Cow<'field, str>>, bool, js::Tokens)>) -> js::Tokens {
    quote! {
        {
            $(for (name, lines, required, ty) in fields =>
                $(comment(lines))
                readonly $(key(name))$(if !required { ? }): $ty;$['\r']
            )
        }
    }
}

fn returns(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    match (&built.made, &built.form) {
        (Made::Word(word), _) => worded(site, word),
        (Made::Record { tag: _, fields: _ }, Some(form)) => typed(site, form, false, &BTreeSet::new()),
        (Made::Record { tag: _, fields: _ }, None) => named(site, built.shape),
    }
}

fn accepted(site: Site<'_, '_>, entry: &declaration::RecordField<'_>, narrowed: &[&str]) -> js::Tokens {
    let (field, placed) = (entry.key, &entry.field);
    let value = if narrowed.contains(&field) { quote!($(kept(field))) } else { typed(site, &placed.node, true, &BTreeSet::new()) };
    nullable(placed, value)
}

fn nullable(field: &Field<'_>, value: js::Tokens) -> js::Tokens { if field.nullable { quote!($value | null) } else { value } }
