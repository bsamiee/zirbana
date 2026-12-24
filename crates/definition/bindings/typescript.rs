use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::{Either, Itertools};
use zirbana::schema::Annotation;

use crate::builders::{Accepted, Artifact, Bindings, Builder, Language, Made, Module, Parameter, ParameterKind, Tag, Uncalled, formatted, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

const VALUES: &str = "#/values";
pub(crate) const LANGUAGE: Language = Language { header: "// --- [DECLARATIONS] -------------------------------------------------------------------\n\n", modules };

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

fn modules(read: &Bindings<'_>, _: &str) -> Vec<Artifact> {
    let distinct = read.keys.values().flat_map(|(values, tag)| read.words(values).into_iter().filter(move |word| tag.is_none_or(|tag| tag == *word))).collect::<BTreeSet<_>>();
    let maps = read.modules.values().flatten().flat_map(|built| built.parameters().iter().filter(|entry| built.keyed.keys().any(|&(_, by)| by == entry.key)));
    let named = maps.filter_map(|map| map.field.node.shape.map_value()?.shape.named()).collect::<BTreeSet<_>>();
    read.modules.iter().map(|(module, builders)| file(Site { read, module, distinct: &distinct, named: &named }, builders)).collect()
}

fn file(site: Site<'_, '_>, builders: &[Builder<'_>]) -> Artifact {
    fn reached<'read, 'description>(read: &'read Bindings<'description>, node: &SchemaNode<'description>) -> Vec<Uncalled<'read, 'description>> {
        read.uncalled(node).unwrap_or_else(|| match &node.shape {
            SchemaType::List { item, .. } => reached(read, item),
            _ => node.members().iter().flat_map(|member| reached(read, member)).collect(),
        })
    }

    let Site { read, module, distinct, named } = site;
    let provider = module.provider();
    let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).collect::<Vec<_>>();
    let imported = builders.iter().flat_map(Builder::parameters).flat_map(|entry| reached(read, &entry.field.node)).filter(|uncalled| uncalled.module != module);
    let imported = imported.map(|uncalled| uncalled.module.provider().unwrap_or(uncalled.builder.name));
    let reserved = builders.iter().map(|built| built.name).chain(provider).chain(imported).chain(shapes.iter().map(|(name, _)| **name)).collect::<BTreeSet<_>>();
    let aliases = builders.iter().filter(|built| built.options().next().is_some() && (built.said().is_some() || built.declarations().next().is_some() || options_argument(built).is_some()));
    let aliases = aliases.map(|built| (built.name, format!("{}Options", AsUpperCamelCase(built.name)))).filter(|(_, alias)| !reserved.contains(alias.as_str())).collect::<BTreeMap<_, _>>();
    let unkeyed = BTreeSet::new();
    let tokens: js::Tokens = quote! {
        $(for (name, (_, node)) in shapes join ($['\n']) =>
            $(comment(lines(node)))
            export type $(*name) = $(typed(site, node, false, if named.contains(*name) { distinct } else { &unkeyed }));
        )
        $['\n']
        $(for built in builders join ($['\n']) => $(function(site, built, aliases.get(built.name).map(String::as_str))))
        $(if let Some(provider) = provider =>
            $['\n']
            export const $provider: { $(for built in builders join (; ) => readonly $(built.name): typeof $(built.name)) } = { $(for built in builders join (, ) => $(built.name)) };
        )
    };
    Artifact { path: PathBuf::from(stem(module)).with_extension("ts"), source: [LANGUAGE.header, &formatted(&tokens)].concat() }
}

// --- [NAMES]

fn stem(module: &Module<'_>) -> String {
    match module.segments.as_slice() {
        [] => "definition".to_owned(),
        segments => format!("providers/{}", segments.join("/")),
    }
}

fn specifier(module: &Module<'_>) -> String { format!("#/{}", stem(module)) }

fn builder(module: &Module<'_>, home: &Module<'_>, exported: &str) -> js::Tokens {
    match home.provider() {
        _ if home == module => quote!($exported),
        Some(provider) => quote!($(js::import(specifier(home), provider)).$exported),
        None => quote!($(js::import(specifier(home), exported))),
    }
}

fn named(site: Site<'_, '_>, name: &str) -> js::Tokens {
    match site.read.shapes.get(name) {
        Some((home, _)) if home != site.module => quote!(import($(quoted(specifier(home)))).$name),
        Some(_) | None => quote!($name),
    }
}

fn key(name: &str) -> js::Tokens { if identifier(name) { quote!($name) } else { quote!($(quoted(name))) } }

fn option(field: &str) -> js::Tokens { if identifier(field) { quote!(options.$field) } else { quote!(options[$(quoted(field))]) } }

fn kept(field: &str) -> String { format!("_{}", AsUpperCamelCase(field)) }

fn worded(site: Site<'_, '_>, word: &str) -> js::Tokens {
    let distinct = site.distinct.contains(word);
    if distinct { quote!(import($(quoted(VALUES))).Distinct<$(quoted(word))>) } else { quote!($(quoted(word))) }
}

fn caller(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    let called = site.module.provider().map_or_else(|| built.name.to_owned(), |provider| format!("{provider}.{}", built.name));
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
    read.valued(node).is_some()
        || read.uncalled(node).is_some()
        || !read.projected_map(node).is_empty()
        || match &node.shape {
            SchemaType::Named { name, .. } => read.attached.contains_key(name) || read.identities.contains_key(name),
            SchemaType::List { item, .. } | SchemaType::Map(item) => differs(read, item),
            SchemaType::Union(members) => members.iter().any(|member| differs(read, member)),
            SchemaType::Record(fields) => fields.values().any(|field| differs(read, &field.node)),
            _ => false,
        }
}

fn typed(site: Site<'_, '_>, node: &SchemaNode<'_>, referred: bool, words: &BTreeSet<&str>) -> js::Tokens { annotation(site, node, referred, words, true) }

fn annotation(site: Site<'_, '_>, node: &SchemaNode<'_>, referred: bool, words: &BTreeSet<&str>, role: bool) -> js::Tokens {
    fn known(read: &Bindings<'_>, node: &SchemaNode<'_>) -> bool {
        match &node.shape {
            SchemaType::Word(_) => true,
            SchemaType::Union(members) => members.iter().all(|member| known(read, member)),
            SchemaType::Named { name, .. } => read.shapes.get(name).is_some_and(|(_, named)| known(read, named)),
            _ => false,
        }
    }
    fn primitive<'read, 'description>(read: &'read Bindings<'description>, node: &'read SchemaNode<'description>) -> Option<&'read SchemaNode<'description>> {
        match &node.shape {
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean => node.role.is_none().then_some(node),
            SchemaType::Named { name, .. } => read.shapes.get(name).and_then(|(_, named)| primitive(read, named)),
            _ => None,
        }
    }
    let read = site.read;
    let passed = role.then(|| read.valued(node)).flatten();
    match &node.shape {
        _ if role
            && referred
            && let Some(builders) = read.uncalled(node) =>
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => typeof $(builder(site.module, uncalled.module, uncalled.builder.name)))),
        shape
            if !matches!(shape, SchemaType::Map(_))
                && role
                && let Some(target) = read.keyed_builder(node) =>
        {
            let printed = returns(site, target);
            quote!($(annotation(site, node, false, words, false)) | $printed)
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
        SchemaType::Word(word) if words.contains(word) => quote!(import($(quoted(VALUES))).Distinct<$(quoted(*word))>),
        SchemaType::Word(word) => quote!($(quoted(*word))),
        SchemaType::List { item, non_empty } => match (typed(site, item, referred, &BTreeSet::new()), non_empty) {
            (item, false) => quote!(ReadonlyArray<$item>),
            (item, true) => quote!(readonly [$(&item), ...ReadonlyArray<$item>]),
        },
        SchemaType::Map(item) => {
            let unkeyed = BTreeSet::new();
            let values = iter::chain((passed.is_none() || !referred).then_some(&**item), passed)
                .map(|value| typed(site, value, false, if passed.is_some_and(|held| core::ptr::eq(held, value)) { words } else { &unkeyed }));
            let projected = referred.then(|| read.projected_map(node)).into_iter().flatten().map(|reference| {
                let row = read.attached.get(reference).map(|attach| quote!(($(named(site, attach.row)) | $(named(site, attach.parent)))));
                let marker = js::import(VALUES, "reference");
                quote!($[' ']| ($row & { readonly [$marker]: $(named(site, reference)) }))
            });
            quote!({ readonly [key: string]: $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $arm) })
        }
        SchemaType::Record(fields) => {
            let unkeyed = BTreeSet::new();
            record(fields.iter().map(|(&name, field)| {
                let value = typed(site, &field.node, false, &unkeyed);
                (name, lines(&field.node), field.required, nullable(field, value))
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
                if open && matches!(member.shape, SchemaType::String) && read.valued(member).is_none() && read.keyed_builder(member).is_none() {
                    quote!((string & {}))
                } else {
                    typed(site, member, referred, words)
                }
            });
            quote!($(for member in members join ($[' ']|$[' ']) => $member))
        }
        SchemaType::Named { name, required } => match (read.attached.get(name), read.identities.get(name)) {
            (Some(attach), _) if referred => quote!(($(named(site, attach.row)) | $(named(site, attach.parent))) & { readonly [$(js::import(VALUES, "reference"))]: $(named(site, name)) }),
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
        (Made::Record { .. }, Some(form)) => typed(site, form, false, &BTreeSet::new()),
        (Made::Record { .. }, None) => named(site, built.shape),
    }
}

fn accepted(site: Site<'_, '_>, entry: &Parameter<'_>, narrowed: &[&str]) -> js::Tokens {
    let (field, placed) = (entry.key, &entry.field);
    let value = if narrowed.contains(&field) { quote!($(kept(field))) } else { typed(site, &placed.node, true, &BTreeSet::new()) };
    nullable(placed, value)
}

fn nullable(field: &Field<'_>, value: js::Tokens) -> js::Tokens { if field.nullable { quote!($value | null) } else { value } }

// --- [BODIES]

fn named_call(site: Site<'_, '_>, built: &Builder<'_>, word: &str, part: &str) -> js::Tokens { quote!($(js::import(VALUES, "named"))($(quoted(word)), $part, $(caller(site, built)), $(quoted(part)))) }

fn accepts(site: Site<'_, '_>, step: &Accepted<'_, '_>) -> js::Tokens {
    let Accepted { kinds, rows, builders, words, tags, .. } = step;
    let listing = |held: &[&str]| quote!([$(for word in held.iter().unique() join (, ) => $(quoted(*word)))]);
    let uncalled = builders
        .iter()
        .unique_by(|uncalled| (uncalled.word, uncalled.module, uncalled.builder.name))
        .map(|uncalled| quote!([$(builder(site.module, uncalled.module, uncalled.builder.name)), $(quoted(uncalled.word))]));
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

fn body(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    fn spoken(site: Site<'_, '_>, word: &str) -> js::Tokens {
        let distinct = site.distinct.contains(word);
        if distinct { quote!($(js::import(VALUES, "distinct"))($(quoted(word)))) } else { quote!($(quoted(word))) }
    }

    fn changed<'built>(site: Site<'_, '_>, built: &'built Builder<'_>) -> Vec<&'built str> {
        built
            .options()
            .filter(|entry| {
                let node = &entry.field.node;
                matches!(node.role, Some(Annotation::Shared { .. }))
                    || site.read.accepted(node).is_some()
                    || !site.read.projected_map(node).is_empty()
                    || built.keyed_by(entry.key).next().is_some()
                    || built.attach(entry.key).is_some()
            })
            .map(|entry| entry.key)
            .collect()
    }

    fn entry(site: Site<'_, '_>, built: &Builder<'_>, entry: &Parameter<'_>, value: &js::Tokens) -> js::Tokens {
        let (field, placed) = (entry.key, &entry.field);
        let projected = match placed.node.role {
            Some(Annotation::Shared { tag, omit }) => Some(quote!($(js::import(VALUES, "shared"))($value, $(quoted(tag)), $(quoted(omit))))),
            _ => (!site.read.projected_map(&placed.node).is_empty()).then(|| quote!($(js::import(VALUES, "project"))($value))),
        };
        let selected = projected.as_ref().unwrap_or(value);
        let stepped = site.read.accepted(&placed.node).map(|step| {
            let accepted = accepts(site, &step);
            let printed = typed(site, &placed.node, false, &BTreeSet::new());
            quote!($(js::import(VALUES, "refer"))<$printed>($selected, $accepted, $(caller(site, built)), $(quoted(field))))
        });

        let given = |by: &str| match built.parameters().iter().find(|candidate| candidate.key == by).map(|candidate| candidate.kind) {
            Some(ParameterKind::Argument) => quote!($by),
            _ => option(by),
        };
        let runs = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => null }))])]);
        let keyed = built.keyed_by(field);
        let through = keyed.fold(stepped.or(projected), |printed, (by, paths)| Some(quote!($(js::import(VALUES, "keyed"))($(printed.unwrap_or_else(|| value.clone())), $(given(by)), $(runs(paths))))));
        let held = match built.attach(field) {
            Some(attach) => {
                let own_naming = built.naming();
                let item = if own_naming.is_some_and(|naming| naming.part == "key") { "_key" } else { "key" };
                let own = own_naming.map(|naming| named_call(site, built, naming.word, naming.part));
                let reference = quote!({ $(key(attach.identity)): $own, $(key(attach.name)): $item });
                let attached = through.unwrap_or_else(|| value.clone());
                Some(quote!($(js::import(VALUES, "attach"))($attached, ($item): $(named(site, attach.shape)) => ($reference), $(caller(site, built)), $(quoted(field)))))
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
            let changed = changed(site, built);
            let rest = if changed.is_empty() { "options" } else { "_options" };
            let positions = changed.iter().copied().zip(0..).collect::<BTreeMap<_, _>>();
            let declarations = built.declarations().collect::<Vec<_>>();
            let groups = quote!({ $(for (field, word, _) in &declarations join (, ) => $(key(word)): $(quoted(*field))) });
            let entries = fields.iter().filter_map(|held| match held.kind {
                ParameterKind::Declarations { .. } => None,
                ParameterKind::Name { word, part } => Some(quote!($(key(held.key)): $(named_call(site, built, word, part)))),
                ParameterKind::Argument => Some(entry(site, built, held, &quote!($(held.key)))),
                ParameterKind::Option => {
                    let index = positions.get(held.key)?;
                    Some(entry(site, built, held, &quote!($(format!("_{index}")))))
                }
                ParameterKind::Version => Some(quote!($(key(held.key)): $(js::import(VALUES, "version")))),
            });
            let record = quote!({ $(for held in iter::chain(options.first().map(|_| quote!(...$rest)), entries) join (, ) => $held) });
            let reference = built.attached.first().map(|attach| {
                let id = built.naming().map(|naming| named_call(site, built, naming.word, naming.part));
                quote!(, { field: $(quoted(attach.field)), implied: { $(key(attach.identity)): $id, $(key(attach.name)): $(quoted(attach.implied)) } })
            });
            let declaration = site.read.singletons.contains(built.shape).then(|| quote!(, $(quoted(built.name))));
            let written = |object: &js::Tokens| quote!($(js::import(VALUES, "written"))($object$reference$declaration));
            let tagged = match (tag, arguments.first()) {
                (Some(Tag { key: tag, said: Some(_) }), Some(argument)) => {
                    let absent = iter::once(quote!($(argument.key))).chain(options.iter().filter(|_| !argument.field.required).map(|entry| option(entry.key)));
                    quote!($(for value in absent join ($[' ']&&$[' ']) => $value === undefined) ? $(spoken(site, tag)) : $(written(&quote!({ $(key(tag)): $record }))))
                }
                (Some(Tag { key: tag, .. }), _) => written(&quote!({ $(key(tag)): $record })),
                (None, _) => written(&record),
            };
            quote! {
                $(if !declarations.is_empty() {
                    const options = $(js::import(VALUES, "compose"))<$alias>(declarations, $groups, $(caller(site, built)));
                })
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
            ParameterKind::Name { part, .. } => part,
            _ => entry.key,
        };
        let lines = lines(&entry.field.node);
        (!lines.is_empty()).then(|| format!("@param {parameter} {}", lines.join("\n")))
    });
    let parameters = parameters.collect::<Vec<_>>();
    let summary = built.doc.iter().flat_map(|text| text.lines());
    comment(summary.chain(built.doc.and_then(|_| parameters.first()).map(|_| "")).chain(parameters.iter().flat_map(|parameter| parameter.lines())))
}

fn options_shape(site: Site<'_, '_>, built: &Builder<'_>, options: &[&Parameter<'_>], narrowed: &[&str]) -> Option<(js::Tokens, bool)> {
    fn field_entry<'field>(site: Site<'_, '_>, entry: &'field Parameter<'field>, narrowed: &[&str]) -> (&'field str, Vec<Cow<'field, str>>, bool, js::Tokens) {
        let required = entry.field.required;
        (entry.key, lines(&entry.field.node), required, accepted(site, entry, narrowed))
    }

    options.first()?;
    let all_optional = options.iter().all(|entry| !entry.field.required);
    let built_shape = built.owner.filter(|owner| !site.named.contains(owner)).and_then(|owner| {
        let inherited = options.iter().filter(|entry| !narrowed.contains(&entry.key) && !differs(site.read, &entry.field.node)).map(|entry| entry.key).collect::<BTreeSet<_>>();
        inherited.first()?;
        let dropped = built.parameters().iter().map(|entry| entry.key).filter(|field| !inherited.contains(field)).collect::<Vec<_>>();
        let overrides = options.iter().filter(|entry| !inherited.contains(entry.key)).map(|entry| field_entry(site, entry, narrowed)).collect::<Vec<_>>();
        let base = if dropped.is_empty() { named(site, owner) } else { omitted(&named(site, owner), dropped) };
        Some(if overrides.is_empty() { base } else { quote!($base & $(record(overrides))) })
    });
    let ty = built_shape.unwrap_or_else(|| record(options.iter().map(|entry| field_entry(site, entry, narrowed))));
    let names = options.iter().map(|entry| entry.key).collect::<BTreeSet<_>>();
    let mut exclusive = BTreeSet::new();
    let mut dependencies = BTreeMap::<_, BTreeSet<_>>::new();
    for node in site.read.constraints(built) {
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

fn options_argument<'description>(built: &Builder<'description>) -> Option<&'description str> {
    let last = built.arguments().last()?;
    let ordered = built.arguments().all(|earlier| earlier.field.required || earlier.key == last.key);
    (built.options().next().is_some() && !last.field.required && matches!(last.field.node.shape, SchemaType::String) && ordered).then_some(last.key)
}

fn function(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    fn worded_unit(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>, unit: (&str, Option<&str>), entry: &Parameter<'_>) -> js::Tokens {
        let (argument, placed) = (entry.key, &entry.field);
        let (name, (tag, said)) = (built.name, unit);
        let exported = if site.module.provider().is_none() { "export " } else { "" };
        let options = built.options().collect::<Vec<_>>();
        let (returns, documented, value, tagged) = (returns(site, built), documented(built), body(site, built, alias), worded(site, tag));
        let ty = accepted(site, entry, &[]);
        let shape = options_shape(site, built, &options, &[]).map(|(taken, _)| taken);
        let declared = shape.as_ref().zip(alias).map(|(taken, alias_name)| quote!(type $alias_name = $taken;));
        let taken = alias.filter(|_| shape.is_some()).map_or_else(|| shape.clone(), |alias_name| Some(quote!($alias_name)));
        let named_options = taken.as_ref().map(|options_ty| match site.read.exclusive(built, argument) {
            Some(field) => quote!($options_ty & { readonly $(key(field))?: never }),
            None => quote!($options_ty),
        });
        let (dependent, independent): (Vec<_>, Vec<_>) =
            options.iter().map(|setting| setting.key).partition_map(|field| if site.read.requires_argument(built, field, argument) { Either::Left(field) } else { Either::Right(field) });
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
        let exported = if site.module.provider().is_none() { "export " } else { "" };
        let documented = documented(built);
        let value = body(site, built, alias);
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
        let rebound = options_argument(built);
        let declarations = built.declarations().map(|(_, _, shape)| named(site, shape)).collect::<Vec<_>>();
        let declared = alias.and_then(|option_name| base_options.as_ref().map(|(ty, _)| quote!(type $option_name = $ty;)));
        let base = base_options.map(|(ty, optional)| (alias.map_or(ty, |option_name| quote!($option_name)), optional));
        let parameters = |narrowed: &[&str], skip: Option<&str>, widen: bool| {
            let record = if narrowed.is_empty() { base.as_ref() } else { narrowed_options.as_ref() };
            arguments
                .iter()
                .filter(|entry| skip != Some(entry.key))
                .map(|entry| match entry.kind {
                    ParameterKind::Name { part, .. } => quote!($part: string),
                    _ => {
                        let ty = accepted(site, entry, narrowed);
                        let alternate = record.filter(|_| widen && rebound == Some(entry.key)).map(|(options_type, _)| quote!($[' ']| $options_type));
                        match (entry.field.required, record.is_some_and(|(_, optional)| !optional), widen) {
                            (false, true, _) => quote!($(entry.key): $ty$alternate | undefined),
                            _ => quote!($(entry.key)$(if !entry.field.required { ? }): $ty$alternate),
                        }
                    }
                })
                .chain(record.map(|(ty, optional)| match (*optional, widen, skip) {
                    _ if !declarations.is_empty() => {
                        let members = quote!(($(for declaration in &declarations join ($[' ']|$[' ']) => $declaration))[]);
                        quote!(...declarations: $(&members) | [...$members, options: $ty])
                    }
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
                    let rows = quote!(import($(quoted(VALUES))).Attached<$(&parameter), $(named(site, attach.shape))>);
                    let taken = quote!({ readonly $(key(attach.field)): $rows });
                    if *required { taken } else { quote!(($parameter extends Readonly<Record<string, object>> ? $taken : Pick<$(&returns), $field>)) }
                });
                let target = attached.first().map(|(attach, _)| named(site, attach.shape));
                quote!($original$(for attachment in fields => $[' ']& $attachment) & { readonly [$(js::import(VALUES, "reference"))]: $target })
            }
        };
        let declaration = (!attached.is_empty()).then(|| format!("{}Declaration", built.shape));
        let result = match &declaration {
            Some(declaration) => quote!($declaration<$(for field in &attached_fields join (, ) => $(kept(field)))>),
            None => precise.clone(),
        };
        let narrowed_parameters = parameters(&attached_fields, None, false);
        let rebound_signature = rebound.map(|rebound| {
            let parameters = parameters(&attached_fields, Some(rebound), false);
            quote!($(exported)function $name$(&generic)($(for parameter in parameters join (, ) => $parameter)): $(&precise);)
        });
        let signature = (!attached.is_empty() || rebound.is_some()).then(|| {
            quote!(
                $(exported)function $name$(&generic)($(for parameter in narrowed_parameters join (, ) => $parameter)): $result;
            )
        });
        let taken = parameters(&[], None, true);
        let rebinding = rebound.map(|argument| {
            let nullable = arguments.last().is_some_and(|entry| entry.field.nullable);
            quote!(if (typeof $argument === "object"$(if nullable => $[' ']&& $argument !== null)) [$argument, options] = [undefined, $argument];)
        });
        quote! {
            $(if let Some(declared) = declared => $declared$['\n'])
            $(if let Some(declaration) = declaration => export type $declaration$generic = $precise;$['\n'])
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
    match (built.said(), arguments.first()) {
        (Some(unit), Some(argument)) => worded_unit(site, built, alias, unit, argument),
        (Some(_) | None, _) => structured(site, built, alias),
    }
}
