use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use validated::Validated;

use crate::builders;
use crate::builders::{Accepted, Bindings, Builder, Language, Made, Module, Parameter, ParameterKind, Tag, Uncalled, formatted, identifier};
use crate::errors::{BuilderFault, DeclarationError, FieldFault, NameFault};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [TYPES] ---------------------------------------------------------------------------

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
        fn reached<'read, 'description>(read: &'read Bindings<'description>, node: &SchemaNode<'description>) -> Vec<Uncalled<'read, 'description>> {
            builders::uncalled(read, node).unwrap_or_else(|| match &node.shape {
                SchemaType::List { item, non_empty: _ } => reached(read, item),
                SchemaType::Union(members) => members.iter().flat_map(|member| reached(read, member)).collect(),
                SchemaType::Null
                | SchemaType::String
                | SchemaType::Integer
                | SchemaType::Number
                | SchemaType::Boolean
                | SchemaType::Word(_)
                | SchemaType::Map(_)
                | SchemaType::Record(_)
                | SchemaType::Named { name: _, required: _ } => Vec::new(),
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
        let imported = builders.iter().flat_map(|built| builders::parameters(&built.made)).flat_map(|entry| reached(read, &entry.field.node));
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
            let overloaded = builders::said(&built.made).is_some() || options_argument(&arguments, &options).is_some();
            let alias = format!("{}Options", AsUpperCamelCase(built.name));
            (!options.is_empty() && overloaded && !reserved.contains(alias.as_str())).then_some((built.name, alias))
        });
        let candidates = candidates.collect::<Vec<_>>();
        let counts = candidates.iter().counts_by(|(_, alias)| alias.clone());
        let aliases = candidates.into_iter().filter(|(_, alias)| counts.get(alias).copied() == Some(1)).collect::<BTreeMap<_, _>>();
        let unkeyed = BTreeSet::new();
        let tokens: js::Tokens = quote! {
            $(for (name, (_, node)) in shapes join ($['\n']) =>
                $(comment(builders::lines(node)))
                export type $(*name) = $(typed(site, node, false, if named.contains(*name) { distinct } else { &unkeyed }));
            )
            $['\n']
            $(for built in builders join ($['\n']) => $(function(site, built, aliases.get(built.name).map(String::as_str))))
            $(if let Some(vendor) = vendor =>
                $['\n']
                export const $vendor: { $(for built in builders join (; ) => readonly $(built.name): typeof $(built.name)) } = { $(for built in builders join (, ) => $(built.name)) };
            )
        };
        let path = file_of(module);
        Ok((path, [Language::TypeScript.header(), &formatted(&tokens)].concat()))
    }

    let keyed = read.modules.values().flatten().flat_map(|built| built.keyed.iter().map(move |keyed| (built, keyed.by)));
    let maps = keyed.filter_map(|(built, by)| builders::parameters(&built.made).iter().find(|entry| entry.key == by));
    let items = maps.filter_map(|map| map.field.node.shape.map_value());
    let items = items.collect::<Vec<_>>();
    let distinct = read.keys.values().flat_map(|(values, tag)| builders::words(read, values).into_iter().filter(move |word| tag.is_none_or(|tag| tag == *word))).collect::<BTreeSet<_>>();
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

fn file_of(module: &Module<'_>) -> PathBuf {
    match module.segments.as_slice() {
        [] => PathBuf::from("definition.ts"),
        segments => iter::chain(["providers"], segments.iter().copied()).collect::<PathBuf>().with_extension("ts"),
    }
}

fn relative(module: &Module<'_>, file: &Path) -> String {
    let above = if module.segments.is_empty() { "./".to_owned() } else { "../".repeat(module.segments.len()) };
    format!("{above}{}", file.display())
}

fn path(module: &Module<'_>, home: &Module<'_>) -> String { relative(module, &file_of(home)) }

fn values_path(module: &Module<'_>) -> String { relative(module, Path::new("values.ts")) }

fn value_import(module: &Module<'_>, name: &str) -> js::Import { js::import(values_path(module), name) }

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
    if distinct { quote!(import($(quoted(values_path(site.module)))).Distinct<$(quoted(word))>) } else { quote!($(quoted(word))) }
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

fn differs(read: &Bindings<'_>, node: &SchemaNode<'_>) -> bool {
    builders::valued(read, node).is_some()
        || builders::uncalled(read, node).is_some()
        || !builders::projected_map(read, node).is_empty()
        || match &node.shape {
            SchemaType::Named { name, required: _ } => read.attached.contains_key(name) || read.identities.contains_key(name),
            SchemaType::List { item, non_empty: _ } | SchemaType::Map(item) => differs(read, item),
            SchemaType::Union(members) => members.iter().any(|member| differs(read, member)),
            SchemaType::Record(fields) => fields.values().any(|field| differs(read, &field.node)),
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) => false,
        }
}

fn typed(site: Site<'_, '_>, node: &SchemaNode<'_>, referred: bool, words: &BTreeSet<&str>) -> js::Tokens { annotation(site, node, referred, words, true) }

fn annotation(site: Site<'_, '_>, node: &SchemaNode<'_>, referred: bool, words: &BTreeSet<&str>, role: bool) -> js::Tokens {
    fn known(read: &Bindings<'_>, node: &SchemaNode<'_>) -> bool {
        match &node.shape {
            SchemaType::Word(_) => true,
            SchemaType::Union(members) => members.iter().all(|member| known(read, member)),
            SchemaType::Named { name, required: _ } => read.shapes.get(name).is_some_and(|(_, named)| known(read, named)),
            SchemaType::Null
            | SchemaType::String
            | SchemaType::Integer
            | SchemaType::Number
            | SchemaType::Boolean
            | SchemaType::List { item: _, non_empty: _ }
            | SchemaType::Map(_)
            | SchemaType::Record(_) => false,
        }
    }
    fn primitive<'read, 'description>(read: &'read Bindings<'description>, node: &'read SchemaNode<'description>) -> Option<&'read SchemaNode<'description>> {
        match &node.shape {
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean => node.role.is_none().then_some(node),
            SchemaType::Named { name, required: _ } => read.shapes.get(name).and_then(|(_, named)| primitive(read, named)),
            SchemaType::Word(_) | SchemaType::List { item: _, non_empty: _ } | SchemaType::Map(_) | SchemaType::Record(_) | SchemaType::Union(_) => None,
        }
    }
    let read = site.read;
    let passed = role.then(|| builders::valued(read, node)).flatten();
    match &node.shape {
        _ if role
            && referred
            && let Some(builders) = builders::uncalled(read, node) =>
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => typeof $(builder(site.module, uncalled.module, uncalled.builder.name)))),
        shape
            if !matches!(shape, SchemaType::Map(_))
                && role
                && let Some(target) = builders::keyed_builder(read, node) =>
        {
            let printed = returns(site, target);
            if referred { printed } else { quote!($(annotation(site, node, false, words, false)) | $printed) }
        }
        shape
            if !matches!(shape, SchemaType::Map(_))
                && let Some(other) = passed =>
        {
            let printed = typed(site, other, false, words);
            if referred { printed } else { quote!($(annotation(site, node, false, words, false)) | $printed) }
        }
        SchemaType::Null => quote!(null),
        SchemaType::String => quote!(string),
        SchemaType::Integer | SchemaType::Number => quote!(number),
        SchemaType::Boolean => quote!(boolean),
        SchemaType::Word(word) if words.contains(word) => quote!(import($(quoted(values_path(site.module)))).Distinct<$(quoted(*word))>),
        SchemaType::Word(word) => quote!($(quoted(*word))),
        SchemaType::List { item, non_empty } => match (typed(site, item, referred, &BTreeSet::new()), non_empty) {
            (item, false) => quote!(ReadonlyArray<$item>),
            (item, true) => quote!(readonly [$(&item), ...ReadonlyArray<$item>]),
        },
        SchemaType::Map(item) => {
            let unkeyed = BTreeSet::new();
            let values = builders::alternatives(item, passed, referred).map(|value| typed(site, value, false, if passed.is_some_and(|held| core::ptr::eq(held, value)) { words } else { &unkeyed }));
            let projected = referred.then(|| builders::projected_map(read, node)).into_iter().flatten().map(|reference| {
                let row = read.attached.get(reference).map(|row| named(site, row));
                let marker = value_import(site.module, "reference");
                quote!($[' ']| ($row & { readonly [$marker]: $(named(site, reference)) }))
            });
            quote!({ readonly [key: string]: $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $arm) })
        }
        SchemaType::Record(fields) => {
            let unkeyed = BTreeSet::new();
            record(fields.iter().map(|(&name, field)| {
                let value = typed(site, &field.node, false, &unkeyed);
                (name, builders::lines(&field.node), field.required, nullable(field, value))
            }))
        }
        SchemaType::Union(members)
            if let Some(primitives) = members.iter().map(|member| primitive(read, member)).collect::<Option<Vec<_>>>()
                && let [first, ..] = primitives.as_slice()
                && primitives.iter().map(|held| &held.shape).all_equal() =>
            typed(site, first, referred, words),
        SchemaType::Union(members) => {
            let open = members.iter().any(|member| known(read, member));
            let members = members.iter().map(|member| {
                if open && matches!(member.shape, SchemaType::String) && builders::valued(read, member).is_none() && builders::keyed_builder(read, member).is_none() {
                    quote!((string & {}))
                } else {
                    typed(site, member, referred, words)
                }
            });
            quote!($(for member in members join ($[' ']|$[' ']) => $member))
        }
        SchemaType::Named { name, required } => match (read.attached.get(name), read.identities.get(name)) {
            (Some(row), _) if referred => quote!($(named(site, row)) & { readonly [$(value_import(site.module, "reference"))]: $(named(site, name)) }),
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

fn accepted(site: Site<'_, '_>, entry: &Parameter<'_>, narrowed: &[&str]) -> js::Tokens {
    let (field, placed) = (entry.key, &entry.field);
    let value = if narrowed.contains(&field) { quote!($(kept(field))) } else { typed(site, &placed.node, true, &BTreeSet::new()) };
    nullable(placed, value)
}

fn nullable(field: &Field<'_>, value: js::Tokens) -> js::Tokens { if field.nullable { quote!($value | null) } else { value } }

// --- [BODIES]

fn named_call(site: Site<'_, '_>, built: &Builder<'_>, word: &str, part: &str) -> js::Tokens {
    quote!($(value_import(site.module, "named"))($(quoted(word)), $part, $(caller(site, built)), $(quoted(part))))
}

fn accepts(site: Site<'_, '_>, step: &Accepted<'_>) -> js::Tokens {
    let Accepted { kinds, rows, builders, words, tags, .. } = step;
    let listing = |held: &[&str]| quote!([$(for word in held join (, ) => $(quoted(*word)))]);
    let uncalled = builders.iter().map(|uncalled| quote!([$(builder(site.module, &uncalled.module, uncalled.name)), $(quoted(uncalled.word))]));
    let parts = [
        (!kinds.is_empty()).then(|| quote!(kinds: $(listing(&kinds.iter().copied().collect::<Vec<_>>())))),
        rows.then(|| quote!(rows: true)),
        (!builders.is_empty()).then(|| quote!(builders: [$(for pair in uncalled join (, ) => $pair)])),
        (!words.is_empty()).then(|| quote!(words: $(listing(words)))),
        (!tags.is_empty()).then(|| quote!(tags: $(listing(tags)))),
        step.nested.as_deref().map(|each| quote!(each: $(accepts(site, each)))),
    ];
    quote!({ $(for part in parts.into_iter().flatten() join (, ) => $part) })
}

fn body(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    fn spoken(site: Site<'_, '_>, word: &str) -> js::Tokens {
        let distinct = site.distinct.contains(word);
        if distinct { quote!($(value_import(site.module, "distinct"))($(quoted(word)))) } else { quote!($(quoted(word))) }
    }

    fn changed<'built>(built: &'built Builder<'_>) -> Vec<&'built str> {
        let options = built.options().collect::<Vec<_>>();
        let touched = |field: &str| built.keyed.iter().any(|keyed| keyed.field == field) || built.attached.iter().any(|attach| attach.field == field);
        options.iter().filter(|entry| entry.step.is_some() || entry.project || touched(entry.key)).map(|entry| entry.key).collect()
    }

    fn entry(site: Site<'_, '_>, built: &Builder<'_>, entry: &Parameter<'_>, value: &js::Tokens) -> js::Tokens {
        let (field, placed) = (entry.key, &entry.field);
        let projected = entry.project.then(|| quote!($(value_import(site.module, "project"))($value)));
        let selected = projected.as_ref().unwrap_or(value);
        let stepped = entry.step.as_ref().map(|step| {
            let accepted = accepts(site, step);
            let printed = typed(site, &placed.node, false, &BTreeSet::new());
            quote!($(value_import(site.module, "refer"))<$printed>($selected, $accepted, $(caller(site, built)), $(quoted(field))))
        });

        let given = |by: &str| match builders::parameters(&built.made).iter().find(|candidate| candidate.key == by).map(|candidate| candidate.kind) {
            Some(ParameterKind::Argument) => quote!($by),
            Some(ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Version) | None => option(by),
        };
        let runs = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => null }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let through = keyed
            .fold(stepped.or(projected), |printed, keyed| Some(quote!($(value_import(site.module, "keyed"))($(printed.unwrap_or_else(|| value.clone())), $(given(keyed.by)), $(runs(&keyed.paths))))));
        let held = match built.attached.iter().find(|attach| attach.field == field) {
            Some(attach) => {
                let own_naming = builders::naming(&built.made);
                let item = if own_naming.is_some_and(|naming| naming.part == "key") { "_key" } else { "key" };
                let own = own_naming.map(|naming| named_call(site, built, naming.word, naming.part));
                let reference = quote!({ $(key(attach.identity)): $own, $(key(attach.name)): $item });
                let attached = through.unwrap_or_else(|| value.clone());
                Some(quote!($(value_import(site.module, "attach"))($attached, ($item): $(named(site, attach.shape)) => ($reference), $(caller(site, built)), $(quoted(field)))))
            }
            None => through,
        };
        let held = held.map_or_else(|| value.clone(), |printed| if placed.nullable { quote!($value === null ? null : $printed) } else { printed });
        if placed.required { quote!($(key(field)): $held) } else { quote!(...($value !== undefined && { $(key(field)): $held })) }
    }

    match &built.made {
        Made::Word(word) => quote!(return $(spoken(site, word));),
        Made::Record { tag, fields } => {
            let arguments = built.arguments().collect::<Vec<_>>();
            let options = built.options().collect::<Vec<_>>();
            let changed = changed(built);
            let rest = if changed.is_empty() { "options" } else { "_options" };
            let positions = changed.iter().copied().zip(0..).collect::<BTreeMap<_, _>>();
            let entries = fields.iter().filter_map(|held| match held.kind {
                ParameterKind::Name { word, part } => Some(quote!($(key(held.key)): $(named_call(site, built, word, part)))),
                ParameterKind::Argument => Some(entry(site, built, held, &quote!($(held.key)))),
                ParameterKind::Option => {
                    let index = positions.get(held.key)?;
                    Some(entry(site, built, held, &quote!($(format!("_{index}")))))
                }
                ParameterKind::Version => Some(quote!($(key(held.key)): $(value_import(site.module, "version")))),
            });
            let record = quote!({ $(for held in iter::chain(options.first().map(|_| quote!(...$rest)), entries) join (, ) => $held) });
            let written = |object: &js::Tokens| quote!($(value_import(site.module, "written"))($object));
            let tagged = match (tag, arguments.first()) {
                (Some(Tag { key: tag, word: Some(_) }), Some(argument)) => {
                    let absent = iter::once(quote!($(argument.key))).chain(options.iter().filter(|_| !argument.field.required).map(|entry| option(entry.key)));
                    quote!($(for value in absent join ($[' ']&&$[' ']) => $value === undefined) ? $(spoken(site, tag)) : $(written(&quote!({ $(key(tag)): $record }))))
                }
                (Some(Tag { key: tag, word: _ }), _) => written(&quote!({ $(key(tag)): $record })),
                (None, _) => written(&record),
            };
            quote! {
                $(if !changed.is_empty() {
                    const { $(for (index, field) in changed.iter().enumerate() join (, ) => $(key(field)): _$index), ..._options } = options;
                })
                return $tagged;
            }
        }
    }
}
// --- [SIGNATURES]

fn documented(built: &Builder<'_>) -> js::Tokens {
    let arguments = built.arguments().collect::<Vec<_>>();
    let parameters = arguments.iter().filter_map(|entry| {
        let parameter = match entry.kind {
            ParameterKind::Name { word: _, part } => part,
            ParameterKind::Argument | ParameterKind::Option | ParameterKind::Version => entry.key,
        };
        let lines = builders::lines(&entry.field.node);
        (!lines.is_empty()).then(|| format!("@param {parameter} {}", lines.join("\n")))
    });
    let parameters = parameters.collect::<Vec<_>>();
    let summary = built.doc.iter().flat_map(|text| text.lines());
    comment(summary.chain(built.doc.and_then(|_| parameters.first()).map(|_| "")).chain(parameters.iter().flat_map(|parameter| parameter.lines())))
}

fn options_shape(site: Site<'_, '_>, built: &Builder<'_>, options: &[&Parameter<'_>], narrowed: &[&str]) -> Option<(js::Tokens, bool)> {
    fn field_entry<'field>(site: Site<'_, '_>, entry: &'field Parameter<'field>, narrowed: &[&str]) -> (&'field str, Vec<Cow<'field, str>>, bool, js::Tokens) {
        let required = entry.field.required;
        (entry.key, builders::lines(&entry.field.node), required, accepted(site, entry, narrowed))
    }

    options.first()?;
    let all_optional = options.iter().all(|entry| !entry.field.required);
    let built_shape = built.owner.filter(|owner| !site.named.contains(owner)).and_then(|owner| {
        let inherited = options.iter().filter(|entry| !narrowed.contains(&entry.key) && !differs(site.read, &entry.field.node)).map(|entry| entry.key).collect::<BTreeSet<_>>();
        inherited.first()?;
        let dropped = builders::parameters(&built.made).iter().map(|entry| entry.key).filter(|field| !inherited.contains(field)).collect::<Vec<_>>();
        let overrides = options.iter().filter(|entry| !inherited.contains(entry.key)).map(|entry| field_entry(site, entry, narrowed)).collect::<Vec<_>>();
        let base = if dropped.is_empty() { named(site, owner) } else { omitted(&named(site, owner), dropped) };
        Some(if overrides.is_empty() { base } else { quote!($base & $(record(overrides))) })
    });
    let ty = built_shape.unwrap_or_else(|| record(options.iter().map(|entry| field_entry(site, entry, narrowed))));
    let names = options.iter().map(|entry| entry.key).collect::<BTreeSet<_>>();
    let mut exclusive = BTreeSet::new();
    let mut dependencies = BTreeMap::<_, BTreeSet<_>>::new();
    for node in builders::constraint_nodes(site.read, built) {
        exclusive.extend(node.exclusive.iter().filter(|fields| fields.is_subset(&names)));
        for (&field, others) in &node.dependencies {
            if names.contains(field) && !others.is_empty() && others.iter().all(|&name| names.contains(name)) {
                dependencies.entry(field).or_default().extend(others.iter().copied());
            }
        }
    }
    let forbidden = exclusive.into_iter().map(|fields| {
        let alternatives = fields.iter().map(|&field| quote!({ readonly $(key(field))?: never }));
        quote!($[' ']& ($(for alternative in alternatives join ($[' ']|$[' ']) => $alternative)))
    });
    let required = dependencies
        .into_iter()
        .map(|(field, required)| quote!($[' ']& ({ readonly $(key(field))?: never } | Required<Pick<$(&ty), $(for dependency in required join ($[' ']|$[' ']) => $(quoted(dependency)))>>)));
    let constraints = forbidden.chain(required).collect::<Vec<_>>();
    Some((quote!($ty$(for constraint in constraints => $constraint)), all_optional))
}

fn options_argument<'description>(arguments: &[&Parameter<'description>], options: &[&Parameter<'description>]) -> Option<&'description str> {
    let (last, before) = arguments.split_last()?;
    (!options.is_empty() && !last.field.required && matches!(last.field.node.shape, SchemaType::String) && before.iter().all(|earlier| earlier.field.required)).then_some(last.key)
}

fn function(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    fn worded_unit(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>, unit: (&str, Option<&str>), entry: &Parameter<'_>) -> js::Tokens {
        let (argument, placed) = (entry.key, &entry.field);
        let (name, (tag, said)) = (built.name, unit);
        let exported = if site.module.vendor().is_none() { "export " } else { "" };
        let options = built.options().collect::<Vec<_>>();
        let (returns, documented, value, tagged) = (returns(site, built), documented(built), body(site, built), worded(site, tag));
        let ty = accepted(site, entry, &[]);
        let shape = options_shape(site, built, &options, &[]).map(|(taken, _)| taken);
        let declared = shape.as_ref().zip(alias).map(|(taken, alias_name)| quote!(type $alias_name = $taken;));
        let taken = alias.filter(|_| shape.is_some()).map_or_else(|| shape.clone(), |alias_name| Some(quote!($alias_name)));
        let named_options = taken.as_ref().map(|options_ty| match builders::exclusive(site.read, built, argument) {
            Some(field) => quote!($options_ty & { readonly $(key(field))?: never }),
            None => quote!($options_ty),
        });
        let (dependent, independent): (Vec<_>, Vec<_>) =
            options.iter().map(|setting| setting.key).partition_map(|field| if builders::requires_argument(site.read, built, field, argument) { Either::Left(field) } else { Either::Right(field) });
        let options_only = taken.as_ref().filter(|_| !placed.required).map(|options_ty| match dependent.as_slice() {
            [] => options_ty.clone(),
            fields => quote!($options_ty & { $(for &field in fields => readonly $(key(field))?: never;) }),
        });
        let alone = options_only.as_ref().filter(|_| !independent.is_empty()).map(|options_ty| {
            let clauses = independent.iter().map(|&field| quote!(Required<Pick<$(taken.as_ref()), $(quoted(field))>>));
            let present = if independent.len() == 1 { quote!($(for clause in clauses => $clause)) } else { quote!(($(for clause in clauses join ($[' ']|$[' ']) => $clause))) };
            quote!($(exported)function $name(options: $options_ty & $present): $(&returns);)
        });
        let widened = options_only.as_ref().map(|options_ty| quote!($(exported)function $name(options: $options_ty): $(&tagged) | $(&returns);));
        let rebound = options_only.map(|_| quote!(if (typeof $argument === "object"$(if placed.nullable => $[' ']&& $argument !== null)) [$argument, options] = [undefined, $argument];));
        let inner = built.form.as_ref().and_then(|node| node.shape.record()).and_then(|entries| entries.get(tag));
        let narrow = inner.filter(|_| !placed.required).map(|field| typed(site, &field.node, false, &BTreeSet::new()));
        let filled = narrow.map_or_else(|| returns.clone(), |held| quote!({ readonly $(key(tag)): $(picked(&held, [argument])) }));
        quote! {
            $(if let Some(declared) = declared => $declared$['\n'])
            $(comment(said.iter().flat_map(|text| text.lines())))
            $(exported)function $name(): $(&tagged);
            $(&documented)
            $(exported)function $name($argument: $(&ty)$(if let Some(options_ty) = &named_options { , options?: $options_ty })): $filled;
            $alone
            $widened
            $(exported)function $name($argument?: $(&ty)$(if let Some(options_ty) = &taken { $(if !placed.required { $[' ']| $options_ty }), options: $options_ty = {} })): $(&tagged) | $(&returns) {
                $rebound
                $value
            }
        }
    }

    fn structured(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
        let arguments = built.arguments().collect::<Vec<_>>();
        let options = built.options().collect::<Vec<_>>();
        let name = built.name;
        let exported = if site.module.vendor().is_none() { "export " } else { "" };
        let documented = documented(built);
        let value = body(site, built);
        let returns = returns(site, built);
        let attached = built
            .attached
            .iter()
            .filter_map(|attach| {
                let field = arguments.iter().chain(&options).find(|entry| entry.key == attach.field)?;
                Some((attach, field.field.required))
            })
            .collect::<Vec<_>>();
        let attached_fields = attached.iter().map(|(attach, _)| attach.field).collect::<Vec<_>>();
        let generic = attached.iter().sorted_by_key(|(_, required)| !required).map(|(attach, required)| {
            let parameter = kept(attach.field);
            let constraint = quote!(Readonly<Record<string, $(named(site, attach.row))>>);
            quote!($parameter extends $constraint$(if !required => $[' ']| undefined = undefined))
        });
        let generic = quote!($(if !attached.is_empty() => <$(for parameter in generic join (, ) => $parameter)>));
        let narrowed_options = (!attached_fields.is_empty()).then(|| options_shape(site, built, &options, &attached_fields)).flatten();
        let base_options = options_shape(site, built, &options, &[]);
        let rebound = options_argument(&arguments, &options);
        let declared = alias.and_then(|option_name| base_options.as_ref().map(|(ty, _)| quote!(type $option_name = $ty;)));
        let base = base_options.map(|(ty, optional)| (alias.map_or(ty, |option_name| quote!($option_name)), optional));
        let parameters = |narrowed: &[&str], skip: Option<&str>, widen: bool| {
            let record = if narrowed.is_empty() { base.as_ref() } else { narrowed_options.as_ref() };
            arguments
                .iter()
                .filter(|entry| skip != Some(entry.key))
                .map(|entry| match entry.kind {
                    ParameterKind::Name { word: _, part } => quote!($part: string),
                    ParameterKind::Argument | ParameterKind::Option | ParameterKind::Version => {
                        let ty = accepted(site, entry, narrowed);
                        let alternate = record.filter(|_| widen && rebound == Some(entry.key)).map(|(options_type, _)| quote!($[' ']| $options_type));
                        match (entry.field.required, record.is_some_and(|(_, optional)| !optional), widen) {
                            (false, true, _) => quote!($(entry.key): $ty$alternate | undefined),
                            _ => quote!($(entry.key)$(if !entry.field.required { ? }): $ty$alternate),
                        }
                    }
                })
                .chain(record.map(|(ty, optional)| match (*optional, widen, skip) {
                    (true, true, _) => quote!(options: $ty = {}),
                    (true, false, None) => quote!(options?: $ty),
                    _ => quote!(options: $ty),
                }))
                .collect::<Vec<_>>()
        };
        let precise = match attached_fields.as_slice() {
            [] => returns.clone(),
            _ => {
                let original = omitted(&returns, attached_fields.iter().copied());
                let fields = attached.iter().map(|(attach, required)| {
                    let parameter = kept(attach.field);
                    let field = quoted(attach.field);
                    let rows = quote!(import($(quoted(values_path(site.module)))).Attached<$(&parameter), $(named(site, attach.shape))>);
                    let taken = quote!({ readonly $(key(attach.field)): $rows });
                    if *required { taken } else { quote!(($parameter extends Readonly<Record<string, object>> ? $taken : Pick<$(&returns), $field>)) }
                });
                quote!($original$(for attachment in fields => $[' ']& $attachment))
            }
        };
        let narrowed_parameters = parameters(&attached_fields, None, false);
        let rebound_signature = rebound.map(|rebound| {
            let parameters = parameters(&attached_fields, Some(rebound), false);
            quote!($(exported)function $name$(&generic)($(for parameter in parameters join (, ) => $parameter)): $(&precise);)
        });
        let signature = (!attached.is_empty() || rebound.is_some()).then(|| {
            quote!(
                $(exported)function $name$generic($(for parameter in narrowed_parameters join (, ) => $parameter)): $precise;
            )
        });
        let taken = parameters(&[], None, true);
        let rebinding = rebound.map(|argument| {
            let nullable = arguments.last().is_some_and(|entry| entry.field.nullable);
            quote!(if (typeof $argument === "object"$(if nullable => $[' ']&& $argument !== null)) [$argument, options] = [undefined, $argument];)
        });
        quote! {
            $(if let Some(declared) = declared => $declared$['\n'])
            $documented
            $signature
            $rebound_signature
            $(exported)function $name($(for parameter in taken join (, ) => $parameter)): $returns {
                $rebinding
                $value
            }
        }
    }

    let arguments = built.arguments().collect::<Vec<_>>();
    match (builders::said(&built.made), arguments.first()) {
        (Some(unit), Some(argument)) => worded_unit(site, built, alias, unit, argument),
        (Some(_) | None, _) => structured(site, built, alias),
    }
}
