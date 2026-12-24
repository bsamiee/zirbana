use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use zirbana::names::PYTHON_KEYWORDS;
use zirbana::schema::Annotation;

use crate::builders::{Accepted, Artifact, Bindings, Builder, Language, Made, Module, Naming, Parameter, ParameterKind, Tag, formatted, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "# --- [DECLARATIONS] ---------------------------------------------------------------------\n\n", modules };

// --- [TYPES] ---------------------------------------------------------------------------

struct Scope<'read, 'description> {
    version: &'read str,
    read: &'read Bindings<'description>,
    module: &'read Module<'description>,
    built: &'read Builder<'description>,
    called: String,
    qualified: String,
    owner: Option<&'read Module<'description>>,
    context: String,
}

struct Argument<'read, 'description> {
    field: &'description str,
    spelled: String,
    lines: Vec<Cow<'read, str>>,
    required: bool,
    nullable: bool,
    ty: python::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCOPE]

fn value_import(module: &Module<'_>, item: &str) -> python::Import { python::import(format!("{}._values", module.package), item).qualified() }

fn accepted(scope: &Scope<'_, '_>, node: &SchemaNode<'_>, referred: bool, field: &str) -> python::Tokens {
    typed(scope.read, scope.module, scope.owner, node, referred, &child(&scope.context, false, field))
}

// --- [BODIES]

fn accepting(scope: &Scope<'_, '_>, step: &Accepted<'_, '_>) -> python::Tokens {
    fn tuple(items: &[python::Tokens]) -> python::Tokens {
        match items {
            [] => quote!(()),
            [one] => quote!(($one,)),
            many => quote!(($(for item in many join (, ) => $item))),
        }
    }

    let Accepted { kinds, rows, builders, words, tags, .. } = step;
    let listing = |held: &[&str]| tuple(&held.iter().unique().map(|&word| quote!($(quoted(word)))).collect::<Vec<_>>());
    let uncalled = builders
        .iter()
        .unique_by(|uncalled| (uncalled.word, uncalled.module, uncalled.builder.name))
        .map(|uncalled| quote!(($(named(scope.module, Some(uncalled.module), spelled(uncalled.builder.name))), $(quoted(uncalled.word)))));
    let parts = [
        (!kinds.is_empty()).then(|| quote!(kinds=$(listing(&kinds.iter().copied().collect::<Vec<_>>())))),
        rows.then(|| quote!($("rows=True"))),
        (!builders.is_empty()).then(|| quote!(builders=$(tuple(&uncalled.collect::<Vec<_>>())))),
        (!words.is_empty()).then(|| quote!(words=$(listing(words)))),
        (!tags.is_empty()).then(|| quote!(tags=$(listing(tags)))),
        step.nested.as_deref().map(|each| quote!(each=$(accepting(scope, each)))),
    ];
    quote!($(value_import(scope.module, "Accepted"))($(for part in parts.into_iter().flatten() join (, ) => $part)))
}

fn named_call(scope: &Scope<'_, '_>, naming: Naming<'_, '_>) -> python::Tokens {
    let Naming { entry, word, part } = naming;
    let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(part))));
    quote!($(accepted(scope, &entry.field.node, false, entry.key))($(value_import(scope.module, "named"))($(quoted(word)), $(spelled(part)), $at)))
}

fn value(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>]) -> python::Tokens {
    fn printed(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>], entry: &Parameter<'_>, parameter: &str) -> python::Tokens {
        let (field, placed) = (entry.key, &entry.field);
        let original = quote!($parameter);
        let projected = match placed.node.role {
            Some(Annotation::Shared { tag, omit }) => Some(quote!($(value_import(scope.module, "shared"))($parameter, $(quoted(tag)), $(quoted(omit))))),
            _ => (!scope.read.projected_map(&placed.node).is_empty()).then(|| quote!($(value_import(scope.module, "project"))($parameter))),
        };
        let selected = projected.as_ref().unwrap_or(&original);
        let cast_shadows = iter::chain(positional, options).any(|param| param.spelled == "cast");
        let cast = || {
            let import = python::import("typing", "cast");
            if cast_shadows { import.qualified() } else { import }
        };
        let stepped = scope.read.accepted(&placed.node).map(|step| {
            let accepts = accepting(scope, &step);
            let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(field))));
            let typed = accepted(scope, &placed.node, false, field);
            quote!($(cast())($typed, $(value_import(scope.module, "refer"))($selected, $accepts, $at)))
        });

        let built = scope.built;
        let paths = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => None }))])]);
        let transforms = stepped.is_some() || projected.is_some() || built.keyed_by(field).next().is_some() || built.attach(field).is_some();
        let initial = stepped.or(projected).unwrap_or(original);
        let through = built.keyed_by(field).fold(initial, |printed, (held, runs)| {
            let by = spelled(held);
            let optional_nullable = iter::chain(positional, options).any(|param| param.field == held && !param.required && param.nullable);
            let keys = if optional_nullable { quote!(None if $(omitted(&by, true)) else $by) } else { quote!($by) };
            quote!($(value_import(scope.module, "keyed"))($printed, $keys, $(paths(runs))))
        });
        let converted = match built.attach(field) {
            None => through,
            Some(attach) => {
                let own_naming = built.naming();
                let item = if own_naming.is_some_and(|naming| spelled(naming.part) == "key") { "_key" } else { "key" };
                let own = own_naming.map(|naming| named_call(scope, naming));
                let reference = quote!(lambda $item: {$(quoted(attach.identity)): $own, $(quoted(attach.name)): $item});
                let attached = quote!($(value_import(scope.module, "attach"))($through, $reference, $(quoted(&scope.qualified)), $(quoted(spelled(field)))));
                quote!($(cast())($(accepted(scope, &placed.node, false, field)), $attached))
            }
        };
        if placed.nullable && transforms { quote!(None if $parameter is None else $converted) } else { converted }
    }

    match &scope.built.made {
        Made::Word(word) => quote!($(quoted(*word))),
        Made::Record { tag, fields } => {
            let declarations = scope.built.declarations().collect::<Vec<_>>();
            let grouped = (!declarations.is_empty()).then(|| {
                let groups = quote!({$(for (key, word, _) in declarations join (, ) => $(quoted(word)): $(quoted(key)))});
                quote!(**$(value_import(scope.module, "compose"))(declarations, $groups, $(quoted(&scope.qualified))))
            });
            let entries = fields.iter().filter_map(|entry| {
                Some(match entry.kind {
                    ParameterKind::Declarations { .. } => return None,
                    ParameterKind::Name { word, part } => quote!($(quoted(entry.key)): $(named_call(scope, Naming { entry, word, part }))),
                    ParameterKind::Argument | ParameterKind::Option => {
                        let parameter = spelled(entry.key);
                        let field = quote!($(quoted(entry.key)): $(printed(scope, positional, options, entry, &parameter)));
                        match &entry.field {
                            Field { required: true, .. } => field,
                            Field { required: false, nullable, .. } => quote!(**({$field} if not ($(omitted(&parameter, *nullable))) else {})),
                        }
                    }
                    ParameterKind::Version => quote!($(quoted(entry.key)): $(quoted(scope.version))),
                })
            });
            let record = quote!({$(for entry in iter::chain(grouped, entries) join (, ) => $entry)});
            let tagged = match (tag, positional.first()) {
                (Some(Tag { key: tag, said: Some(_) }), Some(first)) => {
                    let needs_argument = fields.iter().any(|field| field.key == first.field && field.field.required);
                    let absent = iter::chain(positional, options.iter().filter(|_| !needs_argument)).map(|parameter| omitted(&parameter.spelled, parameter.nullable));
                    quote!($(quoted(*tag)) if $(for test in absent join ($[' ']and$[' ']) => $test) else {$(quoted(*tag)): $record})
                }
                (Some(Tag { key: tag, .. }), _) => quote!({$(quoted(*tag)): $record}),
                (None, _) => record,
            };
            let reference = scope.built.attached.first().map(|attach| {
                let id = scope.built.naming().map(|naming| named_call(scope, naming));
                quote!(, target=($(quoted(attach.field)), {$(quoted(attach.identity)): $id, $(quoted(attach.name)): $(quoted(attach.implied))}))
            });
            let declaration = scope.read.singletons.contains(scope.built.shape).then(|| quote!(, declaration=$(quoted(scope.built.name))));
            quote!($(value_import(scope.module, "written"))($tagged$(if scope.built.root { , $(value_import(scope.module, "Declared")) })$reference$declaration))
        }
    }
}

// --- [SIGNATURES]

fn omitted(parameter: &str, nullable: bool) -> python::Tokens { if nullable { quote!(isinstance($parameter, $(python::import("types", "EllipsisType")))) } else { quote!($parameter is None) } }

fn stated(parameter: &Argument<'_, '_>, present: bool) -> python::Tokens {
    let Argument { spelled, required, nullable, ty, .. } = parameter;
    match (*required || present, *nullable) {
        (true, false) => quote!($spelled: $ty),
        (true, true) => quote!($spelled: $ty | None),
        (false, false) => quote!($spelled: $ty | None = None),
        (false, true) => quote!($spelled: $ty | None | $(python::import("types", "EllipsisType")) = ...),
    }
}

fn signature(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>], present: &[String]) -> Vec<python::Tokens> {
    let last = positional.iter().rposition(|parameter| present.contains(&parameter.spelled));
    let fixed = positional.iter().enumerate().map(|(index, parameter)| stated(parameter, last.is_some_and(|last| index <= last)));
    let keywords = options.iter().map(|parameter| stated(parameter, present.contains(&parameter.spelled)));
    let members = scope.built.declarations().map(|(_, _, shape)| named(scope.module, scope.read.home(shape), shape.to_owned())).collect::<Vec<_>>();
    let rest = match members.as_slice() {
        [] => options.first().map(|_| quote!(*)),
        _ => Some(quote!(*declarations: $(for ty in members join ($[' ']|$[' ']) => $ty))),
    };
    fixed.chain(positional.first().map(|_| quote!(/))).chain(rest).chain(keywords).collect()
}

fn docs<'text>(scope: &'text Scope<'_, '_>, every: &'text [&Argument<'_, '_>]) -> Vec<Cow<'text, str>> {
    let arguments = every.iter().flat_map(|parameter| {
        let indented = parameter.lines.iter().enumerate().map(|(index, line)| match (index, line.is_empty()) {
            (0, _) => format!("    {}: {line}", parameter.spelled),
            (_, true) => String::new(),
            (_, false) => format!("        {line}"),
        });
        indented.map(Cow::Owned)
    });
    let arguments = arguments.collect::<Vec<_>>();
    let entries = arguments.first().map(|_| iter::chain([Cow::Borrowed(""), Cow::Borrowed("Args:")], arguments.iter().cloned()));
    let summary = scope.built.doc.filter(|text| !text.is_empty());
    summary.into_iter().flat_map(|summary| iter::chain(summary.lines().map(Cow::Borrowed), entries.clone().into_iter().flatten())).collect()
}

fn function(read: &Bindings<'_>, module: &Module<'_>, built: &Builder<'_>, version: &str) -> (Vec<String>, python::Tokens) {
    fn overloaded(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>]) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, owner, context, .. } = scope;
        let overload = python::import("typing", "overload");
        let returns = returned(read, module, built);
        let fields = built.parameters();
        let optional = built.attached.iter().filter_map(|attach| fields.iter().find(|entry| entry.key == attach.field && !entry.field.required));
        let optional = optional.collect::<Vec<_>>();
        let all = (optional.len() > 1).then_some(optional.as_slice());
        let overloads = iter::chain(all, optional.iter().map(slice::from_ref)).map(|given| {
            let class = narrowed(context, given.iter().map(|entry| entry.key));
            let present = given.iter().map(|entry| spelled(entry.key)).collect::<Vec<_>>();
            let stored = |entry: &Parameter<'_>| typed(read, module, *owner, &entry.field.node, false, &child(context, false, entry.key));
            let declared = quote! {
                class $(&class)($(named(module, *owner, context.clone()))):
                    $(for entry in given join ($['\r']) => $(entry.key): $(python::import("typing", "ReadOnly"))[$(nullable(&entry.field, stored(entry)))])
                $['\n']
                @$(&overload)
                def $called($(for parameter in signature(scope, positional, options, &present) join (, ) => $parameter)) -> $(&class):
                    ...
            };
            (class, declared)
        });
        let (classes, overloads): (Vec<_>, Vec<_>) = overloads.unzip();
        let fallback = overloads.first().map(|_| {
            quote! {
                @$(&overload)
                def $called($(for parameter in signature(scope, positional, options, &[]) join (, ) => $parameter)) -> $(&returns):
                    ...
            }
        });
        let every = iter::chain(positional, options).collect::<Vec<_>>();
        let declared = quote! {
            $(for declared in overloads => $declared$['\r'])
            $fallback
            def $called($(for parameter in signature(scope, positional, options, &[]) join (, ) => $parameter)) -> $returns:
                $(docstring(docs(scope, &every)))
                return $(value(scope, positional, options))
        };
        (declared, classes)
    }

    fn worded_unit(scope: &Scope<'_, '_>, unit: (&str, Option<&str>), positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>], first: &Argument<'_, '_>) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, owner, context, .. } = scope;
        let (key, said) = unit;
        let overload = python::import("typing", "overload");
        let body = |lines: Vec<Cow<'_, str>>| if lines.is_empty() { quote!(...) } else { docstring(lines) };
        let returns = returned(read, module, built);
        let literal = quote!($(python::import("typing", "Literal"))[$(quoted(key))]);
        let needs_argument = built.parameters().iter().any(|entry| entry.key == first.field && entry.field.required);
        let narrows = spoken(key) && read.narrowed.get(context.as_str()).is_some_and(|sets| sets.contains(&BTreeSet::from([first.field])));
        let narrowing = built.form.as_ref().filter(|_| narrows).map(|member| {
            let base = variant(built.shape, member);
            let class = narrowed(&base, [first.field]);
            let declared = quote! {
                class $(&class)($(named(module, read.home(built.shape), base))):
                    $key: $(python::import("typing", "ReadOnly"))[$(named(module, *owner, narrowed(context, [first.field])))]
                $['\n']
            };
            (class, declared)
        });
        let taking = narrowing.as_ref().map_or_else(|| returns.clone(), |(class, _)| quote!($class));
        let excluded = read.exclusive(built, first.field);
        let named_options = options.iter().filter(|parameter| Some(parameter.field) != excluded).map(|parameter| stated(parameter, false)).collect::<Vec<_>>();
        let independent = options.iter().filter(|parameter| !read.requires_argument(built, parameter.field, first.field)).collect::<Vec<_>>();
        let keywords = |take: Option<&str>| iter::once(quote!(*)).chain(independent.iter().map(move |parameter| stated(parameter, take == Some(parameter.field)))).collect::<Vec<_>>();
        let alone = independent.iter().filter(|_| !needs_argument).map(|option| {
            let given = keywords(Some(option.field));
            quote! {
                @$(&overload)
                def $called($(for keyword in given join (, ) => $keyword)) -> $(&returns):
                    ...
            }
        });
        let widened = independent.first().filter(|_| !needs_argument).map(|_| {
            let keywords = keywords(None);
            quote! {
                @$(&overload)
                def $called($(for keyword in &keywords join (, ) => $keyword)) -> $(&literal) | $(&returns):
                    ...
            }
        });
        let every = iter::chain(positional, options).collect::<Vec<_>>();
        let head = quote! {
            $(narrowing.as_ref().map(|(_, declared)| declared))
            @$(&overload)
            def $called() -> $(&literal):
                $(body(said.iter().flat_map(|text| text.lines()).map(Cow::Borrowed).collect()))
            @$(&overload)
            def $called($(stated(first, true)), /$(if !named_options.is_empty() => , *$(for option in named_options => , $option))) -> $(&taking):
                ...
            $(for declared in alone => $declared$['\r'])
            $widened
            def $called($(for parameter in signature(scope, positional, options, &[]) join (, ) => $parameter)) -> $literal | $(&returns):
                $(docstring(docs(scope, &every)))
                return $(value(scope, positional, options))
        };
        (head, narrowing.into_iter().map(|(class, _)| class).collect())
    }

    fn parameters<'read, 'description>(scope: &Scope<'read, 'description>) -> [Vec<Argument<'read, 'description>>; 2] {
        let unit = scope.built.said();
        [scope.built.arguments().collect::<Vec<_>>(), scope.built.options().collect::<Vec<_>>()].map(|passed| {
            let taken = passed.into_iter().map(|entry| {
                let (spelled, required, ty) = match entry.kind {
                    ParameterKind::Name { part, .. } => (spelled(part), true, quote!(str)),
                    _ => (spelled(entry.key), entry.field.required && unit.is_none(), accepted(scope, &entry.field.node, true, entry.key)),
                };
                Argument { field: entry.key, spelled, lines: lines(&entry.field.node), required, nullable: entry.field.nullable, ty }
            });
            taken.collect()
        })
    }

    fn scoped<'read, 'description>(read: &'read Bindings<'description>, module: &'read Module<'description>, built: &'read Builder<'description>, version: &'read str) -> Scope<'read, 'description> {
        let Builder { name, shape, .. } = *built;
        let called = spelled(name);
        let qualified = module.provider().map_or_else(|| called.clone(), |provider| format!("{provider}.{called}"));
        let (owner, context) = match (&built.made, built.form.as_ref().map(|member| (member, member.shape.record()))) {
            (Made::Record { tag: Some(Tag { key: tag, .. }), .. }, Some((member, Some(keys)))) => match keys.get(tag).and_then(|field| field.node.shape.named()) {
                Some(target) => (read.home(target), target.to_owned()),
                None => (read.home(shape), child(&variant(shape, member), true, tag)),
            },
            (Made::Record { tag: None, .. }, Some((member, Some(_)))) => (read.home(shape), variant(shape, member)),
            _ => (read.home(shape), shape.to_owned()),
        };
        Scope { version, read, module, built, called, qualified, owner, context }
    }

    let scope = scoped(read, module, built, version);
    let [positional, options] = parameters(&scope);
    let (declared, classes) = match (built.said(), positional.first()) {
        (Some(unit), Some(first)) => worded_unit(&scope, unit, &positional, &options, first),
        (Some(_) | None, _) => overloaded(&scope, &positional, &options),
    };
    (iter::once(scope.called).chain(classes).collect(), declared)
}

// --- [MODULES]

fn modules(read: &Bindings<'_>, version: &str) -> Vec<Artifact> { read.modules.iter().map(|(module, builders)| file(read, module, builders, version)).collect() }

fn file(read: &Bindings<'_>, module: &Module<'_>, builders: &[Builder<'_>], version: &str) -> Artifact {
    let identities = read.identities.values().filter(|kind| read.home(kind.shape) == Some(module)).map(|kind| {
        let name = identity(kind.word);
        let declared = quote!($(&name) = $(python::import("typing", "NewType"))($(quoted(&name)), str));
        (vec![name], declared)
    });
    let declared = identities.chain(shapes(read, module)).chain(builders.iter().map(|builder| function(read, module, builder, version))).collect::<Vec<_>>();
    let submodules = read.modules.keys().filter(|provider| provider.package == module.package && provider.segments.split_last().is_some_and(|(_, within)| within == module.segments));
    let providers = submodules.filter_map(dotted).map(|(path, last)| (last, quote!($(python::import(path, last)))));
    let exported = declared.iter().flat_map(|(names, _)| names).map(|name| (name.as_str(), quote!($name))).chain(providers).collect::<BTreeMap<_, _>>();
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
    Artifact { path, source: [LANGUAGE.header, summary, &formatted(&declarations)].concat() }
}

// --- [NAMES]

fn keyword(word: &str) -> bool { PYTHON_KEYWORDS.binary_search(&word).is_ok() }

fn spoken(key: &str) -> bool { !keyword(key) && !key.contains('$') && identifier(key) && (!key.starts_with("__") || key.ends_with("__")) }

fn spelled(word: &str) -> String {
    let snake = AsSnakeCase(word).to_string();
    if keyword(&snake) { format!("{snake}_") } else { snake }
}

fn identity(word: &str) -> String { format!("{}Id", AsUpperCamelCase(word)) }

fn child(name: &str, tagged: bool, key: &str) -> String { if tagged { format!("{name}Fields") } else { format!("{name}{}", AsUpperCamelCase(key)) } }

fn narrowed<'field>(name: &str, fields: impl IntoIterator<Item = &'field str>) -> String {
    iter::once(name.to_owned()).chain(fields.into_iter().map(|field| AsUpperCamelCase(field).to_string())).collect()
}

fn variant(name: &str, member: &SchemaNode<'_>) -> String { member.shape.record().map_or_else(|| name.to_owned(), |fields| narrowed(name, fields.keys().copied())) }

// --- [REFERENCES]

fn dotted<'description>(module: &Module<'description>) -> Option<(String, &'description str)> {
    let (last, within) = module.segments.split_last()?;
    Some((iter::chain([module.package], within.iter().copied()).join("."), *last))
}

fn named(module: &Module<'_>, home: Option<&Module<'_>>, name: String) -> python::Tokens {
    match home.filter(|&other| other != module) {
        Some(other) => match dotted(other) {
            Some((path, last)) => quote!($(python::import(path, last)).$name),
            None => quote!($(python::import(other.package, name).qualified())),
        },
        None => quote!($name),
    }
}

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens {
    let import = python::import("typing", "Literal");
    quote!($import[$(for word in words join (, ) => $(quoted(word)))])
}

fn nullable(field: &Field<'_>, annotation: python::Tokens) -> python::Tokens { if field.nullable { quote!($annotation | None) } else { annotation } }

fn typed(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &SchemaNode<'_>, referred: bool, name: &str) -> python::Tokens {
    annotation(read, module, owner, node, referred, name, true)
}

fn is_text<'read, 'description>(read: &'read Bindings<'description>, mut node: &'read SchemaNode<'description>) -> bool {
    let mut read_shapes = BTreeSet::new();
    while let SchemaType::Named { name, .. } = node.shape {
        let Some((_, shape)) = read.shapes.get(name).filter(|_| !read.identities.contains_key(name) && read_shapes.insert(name)) else { return false };
        node = shape;
    }
    node.shape == SchemaType::String
}

fn annotation(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &SchemaNode<'_>, referred: bool, name: &str, role: bool) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    let row = |reference: &str| quote!($(value_import(module, "Row"))[$(named(module, read.home(reference), reference.to_owned()))]);
    match &node.shape {
        _ if role
            && referred
            && let Some(builders) = read.uncalled(node) =>
        {
            let callable = python::import("collections.abc", "Callable");
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, uncalled.builder))]))
        }
        shape
            if !matches!(shape, SchemaType::Map(_))
                && role
                && let Some(builder) = read.keyed_builder(node) =>
        {
            let narrowed = returned(read, module, builder);
            quote!($(annotation(read, module, owner, node, false, name, false)) | $narrowed)
        }
        SchemaType::Map(_)
            if role
                && !referred
                && let Some(Annotation::Attach { reference, .. }) = node.role =>
            quote!($(python::import("collections.abc", "Mapping"))[str, $(row(reference))]),
        SchemaType::Map(item) => {
            let extra = role.then(|| read.keyed_builder(node)).flatten().map(|builder| returned(read, module, builder));
            let values = iter::chain((extra.is_none() || !referred).then(|| inner(item, false, "Value")), extra);
            let projected = referred.then(|| read.projected_map(node)).into_iter().flatten().filter_map(|reference| {
                let parent = read.attached.get(reference)?.parent;
                Some(quote!($(row(reference)) | $(named(module, read.home(parent), parent.to_owned()))))
            });
            quote!($(python::import("collections.abc", "Mapping"))[str, $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $[' ']| $arm)])
        }
        SchemaType::Null => quote!(None),
        SchemaType::String => quote!(str),
        SchemaType::Integer => quote!(int),
        SchemaType::Number => quote!(float),
        SchemaType::Boolean => quote!(bool),
        SchemaType::Word(word) => literal([*word]),
        SchemaType::List { item, .. } => {
            let annotation = inner(item, referred, "Item");
            if is_text(read, item) {
                quote!($(python::import("collections.abc", "MutableSequence"))[$(&annotation)] | tuple[$annotation, ...])
            } else {
                quote!($(python::import("collections.abc", "Sequence"))[$annotation])
            }
        }
        SchemaType::Record(_) => named(module, owner, name.to_owned()),
        SchemaType::Union(members) => {
            let said = members
                .iter()
                .map(|member| match &member.shape {
                    SchemaType::Word(word) if (!referred || read.uncalled(member).is_none()) && read.keyed_builder(member).is_none() => Some(*word),
                    _ => None,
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
        SchemaType::Named { name: shape, required } => match (read.attached.get(*shape), read.identities.get(*shape)) {
            (Some(attach), _) if referred => quote!($(row(shape)) | $(named(module, read.home(attach.parent), attach.parent.to_owned()))),
            (_, Some(kind)) if referred => named(module, read.home(kind.shape), kind.shape.to_owned()),
            (_, Some(kind)) => named(module, read.home(kind.shape), identity(kind.word)),
            (_, None) => named(module, read.home(shape), narrowed(shape, required.iter().copied())),
        },
    }
}

fn returned(read: &Bindings<'_>, module: &Module<'_>, builder: &Builder<'_>) -> python::Tokens {
    match (&builder.made, &builder.form) {
        (Made::Word(word), _) => literal([*word]),
        (Made::Record { .. }, Some(member)) => named(module, read.home(builder.shape), variant(builder.shape, member)),
        (Made::Record { .. }, None) => named(module, read.home(builder.shape), builder.shape.to_owned()),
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

// --- [SHAPES]

fn shapes<'read>(read: &'read Bindings<'_>, module: &'read Module<'_>) -> impl Iterator<Item = (Vec<String>, python::Tokens)> + 'read {
    fn classes(read: &Bindings<'_>, module: &Module<'_>, node: &SchemaNode<'_>, name: &str, form: bool) -> Vec<(Vec<String>, python::Tokens)> {
        match &node.shape {
            SchemaType::Record(fields) => {
                let placed = fields.iter().map(|(&key, field)| (key, field, child(name, form && fields.len() == 1 && matches!(field.node.shape, SchemaType::Record(_)), key))).collect::<Vec<_>>();
                let narrowed = read.narrowed.get(name);
                let frozen = |key: &str, field: &Field<'_>| {
                    let listed = narrowed.into_iter().flatten().any(|set| set.contains(key));
                    let narrows = matches!(&field.node.shape, SchemaType::Named { name: target, .. } if read.narrowed.contains_key(target));
                    listed || narrows || matches!(field.node.role, Some(Annotation::Attach { .. }))
                };
                let stated = |key: &str, field: &Field<'_>, annotation| {
                    let ty = nullable(field, annotation);
                    let annotated = if frozen(key, field) { quote!($(python::import("typing", "ReadOnly"))[$ty]) } else { ty };
                    if field.required { annotated } else { quote!($(python::import("typing", "NotRequired"))[$annotated]) }
                };
                let summary = lines(node);
                let class = if fields.keys().all(|key| spoken(key)) {
                    quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(&summary))
                            $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(lines(&field.node)))
                            )
                            $(if summary.is_empty() && fields.is_empty() { pass })
                    }
                } else {
                    let declarations = placed
                        .iter()
                        .map(|(key, field, held)| {
                            let value = typed(read, module, Some(module), &field.node, false, held);
                            let alias = match (&field.node.shape, &field.node.role) {
                                (SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Null, None) => None,
                                _ => Some(format!("_{held}")),
                            };
                            let annotation = alias.as_ref().map_or_else(|| value.clone(), |label| quote!($label));
                            let entry = quote!($(quoted(*key)): $(stated(key, field, annotation)));
                            (alias, value, entry)
                        })
                        .collect::<Vec<_>>();
                    quote! {
                        $(for (alias, value, _) in &declarations =>
                            $(if let Some(alias) = alias => type $alias = $value$['\r'])
                        )
                        $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {$(for (_, _, entry) in &declarations join (, ) => $entry)})
                        $(docstring(&summary))
                    }
                };
                iter::once((vec![name.to_owned()], class)).chain(placed.iter().flat_map(|(_, field, held)| classes(read, module, &field.node, held, false))).collect()
            }
            SchemaType::Union(members) => members.iter().flat_map(|member| classes(read, module, member, &variant(name, member), true)).collect(),
            SchemaType::List { item, .. } => classes(read, module, item, &format!("{name}Item"), false),
            SchemaType::Map(item) => classes(read, module, item, &format!("{name}Value"), false),
            _ => Vec::new(),
        }
    }

    let held = read.shapes.iter().filter(move |(_, (home, _))| home == module);
    held.flat_map(move |(&name, (_, node))| {
        let fields = node.shape.record();
        let alias = fields.is_none().then(|| {
            let declared = quote! {
                type $name = $(typed(read, module, Some(module), node, false, name))
                $(docstring(lines(node)))
            };
            (vec![name.to_owned()], declared)
        });
        let record = fields.zip(read.narrowed.get(name));
        let narrowings = record.into_iter().flat_map(|(members, listed)| listed.iter().map(move |set| (members, set))).map(move |(members, set)| {
            let class = narrowed(name, set.iter().copied());
            let kept = set.iter().filter_map(|key| members.get_key_value(key));
            let declared = quote! {
                class $(&class)($name):
                    $(for (key, field) in kept join ($['\r']) =>
                        $(*key): $(python::import("typing", "ReadOnly"))[$(nullable(field, typed(read, module, Some(module), &field.node, false, &child(name, false, key))))]
                    )
            };
            (vec![class], declared)
        });
        iter::chain(alias, classes(read, module, node, name, false)).chain(narrowings)
    })
}
