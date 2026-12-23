use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::names::PYTHON_KEYWORDS;
use zirbana::schema::Annotation;

use crate::builders;
use crate::builders::{Accepted, Bindings, Builder, Language, Made, Module, Naming, Parameter, ParameterKind, Tag, formatted};
use crate::errors::{BuilderFault, DeclarationError, FieldFault, NameFault};
use crate::schema::{Field, SchemaNode, SchemaType};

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

fn value_import(module: &Module<'_>, item: &str) -> python::Import { python::import(format!("{}.values", module.package), item).qualified() }

fn accepted(scope: &Scope<'_, '_>, node: &SchemaNode<'_>, referred: bool, field: &str) -> python::Tokens {
    typed(scope.read, scope.module, scope.owner, node, referred, &child(&scope.context, false, field))
}

// --- [BODIES]

fn accepting(scope: &Scope<'_, '_>, step: &Accepted<'_>) -> python::Tokens {
    fn tuple(items: &[python::Tokens]) -> python::Tokens {
        match items {
            [] => quote!(()),
            [one] => quote!(($one,)),
            many => quote!(($(for item in many join (, ) => $item))),
        }
    }

    let Accepted { kinds, rows, builders, words, tags, .. } = step;
    let listing = |held: &[&str]| tuple(&held.iter().map(|&word| quote!($(quoted(word)))).collect::<Vec<_>>());
    let uncalled = builders.iter().map(|uncalled| quote!(($(named(scope.module, Some(&uncalled.module), spelled(uncalled.name))), $(quoted(uncalled.word)))));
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
        let projected = entry.project.then(|| quote!($(value_import(scope.module, "project"))($parameter)));
        let selected = projected.as_ref().unwrap_or(&original);
        let cast_shadows = iter::chain(positional, options).any(|param| param.spelled == "cast");
        let cast = || {
            let import = python::import("typing", "cast");
            if cast_shadows { import.qualified() } else { import }
        };
        let stepped = entry.step.as_ref().map(|step| {
            let accepts = accepting(scope, step);
            let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(field))));
            let typed = accepted(scope, &placed.node, false, field);
            quote!($(cast())($typed, $(value_import(scope.module, "refer"))($selected, $accepts, $at)))
        });

        let built = scope.built;
        let paths = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => None }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let initial = stepped.or(projected).unwrap_or(original);
        let through = keyed.fold(initial, |printed, keyed| {
            let by = spelled(keyed.by);
            let optional_nullable = iter::chain(positional, options).any(|param| param.field == keyed.by && !param.required && param.nullable);
            let keys = if optional_nullable { quote!(None if $(omitted(&by, true)) else $by) } else { quote!($by) };
            quote!($(value_import(scope.module, "keyed"))($printed, $keys, $(paths(&keyed.paths))))
        });
        let converted = match built.attached.iter().find(|attach| attach.field == field) {
            None => through,
            Some(attach) => {
                let own_naming = builders::naming(&built.made);
                let item = if own_naming.is_some_and(|naming| spelled(naming.part) == "key") { "_key" } else { "key" };
                let own = own_naming.map(|naming| named_call(scope, naming));
                let reference = quote!(lambda $item: {$(quoted(attach.identity)): $own, $(quoted(attach.name)): $item});
                let attached = quote!($(value_import(scope.module, "attach"))($through, $reference, $(quoted(&scope.qualified)), $(quoted(spelled(field)))));
                quote!($(cast())($(accepted(scope, &placed.node, false, field)), $attached))
            }
        };
        let transforms = entry.step.is_some() || entry.project || built.keyed.iter().any(|rewrite| rewrite.field == field) || built.attached.iter().any(|attach| attach.field == field);
        if placed.nullable && transforms { quote!(None if $parameter is None else $converted) } else { converted }
    }

    match &scope.built.made {
        Made::Word(word) => quote!($(value_import(scope.module, "written"))($(quoted(*word)))),
        Made::Record { tag, fields } => {
            let entries = fields.iter().map(|entry| match entry.kind {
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
            });
            let record = quote!({$(for entry in entries join (, ) => $entry)});
            let tagged = match (tag, positional.first()) {
                (Some(Tag { key: tag, word: Some(_) }), Some(first)) => {
                    let needs_argument = fields.iter().any(|field| field.key == first.field && field.field.required);
                    let absent = iter::chain(positional, options.iter().filter(|_| !needs_argument)).map(|parameter| omitted(&parameter.spelled, parameter.nullable));
                    quote!($(quoted(*tag)) if $(for test in absent join ($[' ']and$[' ']) => $test) else {$(quoted(*tag)): $record})
                }
                (Some(Tag { key: tag, word: _ }), _) => quote!({$(quoted(*tag)): $record}),
                (None, _) => record,
            };
            quote!($(value_import(scope.module, "written"))($tagged$(if scope.built.root { , $(value_import(scope.module, "Declared")) })))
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

fn signature(positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>], present: &[String]) -> Vec<python::Tokens> {
    let last = positional.iter().rposition(|parameter| present.contains(&parameter.spelled));
    let fixed = positional.iter().enumerate().map(|(index, parameter)| stated(parameter, last.is_some_and(|last| index <= last)));
    let keywords = options.iter().map(|parameter| stated(parameter, present.contains(&parameter.spelled)));
    fixed.chain(positional.first().map(|_| quote!(/))).chain(options.first().map(|_| quote!(*))).chain(keywords).collect()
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

fn function(read: &Bindings<'_>, module: &Module<'_>, built: &Builder<'_>, version: &str) -> Result<(Vec<String>, python::Tokens), NEVec<DeclarationError>> {
    fn overloaded(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>]) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, owner, context, .. } = scope;
        let overload = python::import("typing", "overload");
        let returns = returned(read, module, built);
        let fields = builders::parameters(&built.made);
        let optional = built.attached.iter().filter_map(|attach| fields.iter().find(|entry| entry.key == attach.field && !entry.field.required));
        let optional = optional.collect::<Vec<_>>();
        let all = (optional.len() > 1).then_some(optional.as_slice());
        let overloads = iter::chain(all, optional.iter().map(slice::from_ref)).map(|given| {
            let class = narrowed(context, given.iter().map(|entry| entry.key));
            let present = given.iter().map(|entry| spelled(entry.key)).collect::<Vec<_>>();
            let declared = quote! {
                class $(&class)($(named(module, *owner, context.clone()))):
                    $(for entry in given join ($['\r']) =>
                        $(entry.key): $(python::import("typing", "ReadOnly"))[$(typed(read, module, *owner, &entry.field.node, false, &child(context, false, entry.key)))$(if entry.field.nullable => $[' ']| None)]
                    )
                $['\n']
                @$(&overload)
                def $called($(for parameter in signature(positional, options, &present) join (, ) => $parameter)) -> $(&class):
                    ...
            };
            (class, declared)
        });
        let (classes, overloads): (Vec<_>, Vec<_>) = overloads.unzip();
        let fallback = overloads.first().map(|_| {
            quote! {
                @$(&overload)
                def $called($(for parameter in signature(positional, options, &[]) join (, ) => $parameter)) -> $(&returns):
                    ...
            }
        });
        let every = iter::chain(positional, options).collect::<Vec<_>>();
        let declared = quote! {
            $(for declared in overloads => $declared$['\r'])
            $fallback
            def $called($(for parameter in signature(positional, options, &[]) join (, ) => $parameter)) -> $returns:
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
        let needs_argument = builders::parameters(&built.made).iter().any(|entry| entry.key == first.field && entry.field.required);
        let narrows = spoken(key) && read.narrowed.get(context.as_str()).is_some_and(|sets| sets.contains(&BTreeSet::from([first.field])));
        let narrowing = built.form.as_ref().filter(|_| narrows).map(|member| {
            let base = variant(built.shape, member);
            let class = narrowed(&base, [first.field]);
            let declared = quote! {
                class $(&class)($(named(module, home(read, built.shape), base))):
                    $key: $(python::import("typing", "ReadOnly"))[$(named(module, *owner, narrowed(context, [first.field])))]
                $['\n']
            };
            (class, declared)
        });
        let taking = narrowing.as_ref().map_or_else(|| returns.clone(), |(class, _)| quote!($class));
        let excluded = builders::exclusive(read, built, first.field);
        let named_options = options.iter().filter(|parameter| Some(parameter.field) != excluded).map(|parameter| stated(parameter, false)).collect::<Vec<_>>();
        let independent = options.iter().filter(|parameter| !builders::requires_argument(read, built, parameter.field, first.field)).collect::<Vec<_>>();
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
            def $called($(for parameter in signature(positional, options, &[]) join (, ) => $parameter)) -> $literal | $(&returns):
                $(docstring(docs(scope, &every)))
                return $(value(scope, positional, options))
        };
        (head, narrowing.into_iter().map(|(class, _)| class).collect())
    }

    fn refused(scope: &Scope<'_, '_>, positional: &[Argument<'_, '_>], options: &[Argument<'_, '_>]) -> Result<(), NEVec<DeclarationError>> {
        let Builder { name, doc: _, shape: _, owner: _, root: _, form: _, made, attached, .. } = scope.built;
        let refusal = |field: &str, fault| DeclarationError::Field { builder: (*name).to_owned(), field: field.to_owned(), fault };
        let every = iter::chain(positional, options);
        let builder = (!spoken(&scope.called)).then(|| DeclarationError::Builder { builder: (*name).to_owned(), fault: BuilderFault::Unspelled });
        let unspelled = every.clone().filter(|parameter| !spoken(&parameter.spelled)).map(|parameter| refusal(parameter.field, FieldFault::Unspelled));
        let bound = every.clone().filter(|parameter| parameter.spelled == scope.module.package).map(|parameter| refusal(parameter.field, FieldFault::Collides));
        let collided = every.map(|parameter| (parameter.field, parameter.spelled.as_str())).duplicates_by(|(_, spelled)| *spelled).map(|(repeated, _)| refusal(repeated, FieldFault::Collides));
        let left = |field: &str| builders::parameters(made).iter().any(|entry| entry.key == field && !entry.field.required);
        let optional = attached.iter().map(|attach| attach.field).filter(|field| left(field));
        let unattached = optional.filter(|field| !spoken(field)).map(|field| refusal(field, FieldFault::Unattached));
        let refusals = iter::chain(builder, unspelled).chain(bound).chain(collided).chain(unattached).collect();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)
    }

    fn parameters<'read, 'description>(scope: &Scope<'read, 'description>) -> [Vec<Argument<'read, 'description>>; 2] {
        let unit = builders::said(&scope.built.made);
        [scope.built.arguments().collect::<Vec<_>>(), scope.built.options().collect::<Vec<_>>()].map(|passed| {
            let taken = passed.into_iter().map(|entry| {
                let (spelled, required, ty) = match entry.kind {
                    ParameterKind::Name { word: _, part } => (spelled(part), true, quote!(str)),
                    ParameterKind::Argument | ParameterKind::Option | ParameterKind::Version =>
                        (spelled(entry.key), entry.field.required && unit.is_none(), accepted(scope, &entry.field.node, true, entry.key)),
                };
                Argument { field: entry.key, spelled, lines: builders::lines(&entry.field.node), required, nullable: entry.field.nullable, ty }
            });
            taken.collect()
        })
    }

    fn scoped<'read, 'description>(read: &'read Bindings<'description>, module: &'read Module<'description>, built: &'read Builder<'description>, version: &'read str) -> Scope<'read, 'description> {
        let Builder { name, doc: _, shape, owner: _, root: _, form, made, .. } = built;
        let called = spelled(name);
        let qualified = module.vendor().map_or_else(|| called.clone(), |vendor| format!("{vendor}.{called}"));
        let (owner, context) = match (made, form.as_ref().map(|member| (member, &member.shape))) {
            (Made::Record { tag: Some(Tag { key: tag, word: _ }), fields: _ }, Some((member, SchemaType::Record(keys)))) => match keys.get(tag).map(|field| &field.node.shape) {
                Some(SchemaType::Named { name: target, required: _ }) => (home(read, target), (*target).to_owned()),
                Some(
                    SchemaType::Null
                    | SchemaType::String
                    | SchemaType::Integer
                    | SchemaType::Number
                    | SchemaType::Boolean
                    | SchemaType::Word(_)
                    | SchemaType::List { item: _, non_empty: _ }
                    | SchemaType::Map(_)
                    | SchemaType::Record(_)
                    | SchemaType::Union(_),
                )
                | None => (home(read, shape), child(&variant(shape, member), true, tag)),
            },
            (Made::Record { tag: None, fields: _ }, Some((member, SchemaType::Record(_)))) => (home(read, shape), variant(shape, member)),
            (
                Made::Word(_) | Made::Record { tag: _, fields: _ },
                Some((
                    _,
                    SchemaType::Null
                    | SchemaType::String
                    | SchemaType::Integer
                    | SchemaType::Number
                    | SchemaType::Boolean
                    | SchemaType::Word(_)
                    | SchemaType::List { item: _, non_empty: _ }
                    | SchemaType::Map(_)
                    | SchemaType::Record(_)
                    | SchemaType::Union(_)
                    | SchemaType::Named { name: _, required: _ },
                ))
                | None,
            ) => (home(read, shape), (*shape).to_owned()),
        };
        Scope { version, read, module, built, called, qualified, owner, context }
    }

    let scope = scoped(read, module, built, version);
    let [positional, options] = parameters(&scope);
    refused(&scope, &positional, &options)?;
    let (declared, classes) = match (builders::said(&built.made), positional.first()) {
        (Some(unit), Some(first)) => worded_unit(&scope, unit, &positional, &options, first),
        (Some(_) | None, _) => overloaded(&scope, &positional, &options),
    };
    Ok((iter::once(scope.called).chain(classes).collect(), declared))
}

// --- [MODULES]

pub(crate) fn modules(read: &Bindings<'_>, version: &str) -> Result<Vec<(PathBuf, String)>, NEVec<DeclarationError>> {
    fn file(read: &Bindings<'_>, module: &Module<'_>, builders: &[Builder<'_>], version: &str) -> Result<Vec<(PathBuf, String)>, NEVec<DeclarationError>> {
        let identity_names = || read.identities.values().filter(|kind| home(read, kind.shape) == Some(module)).map(|kind| identity(kind.word));
        let identities = identity_names().map(|name| {
            let declared = quote!($(&name) = $(python::import("typing", "NewType"))($(quoted(&name)), str));
            (vec![name], Vec::new(), declared)
        });
        let functions = builders.iter().map(|builder| match function(read, module, builder, version) {
            Ok((names, declared)) => Validated::Good((names, Vec::new(), declared)),
            Err(refused) => Validated::Fail(refused),
        });
        let functions = functions.collect::<Validated<Vec<_>, _>>().ok()?;
        let declared = identities.chain(shapes(read, module)).chain(functions).collect::<Vec<_>>();
        let submodules = || read.modules.keys().filter(|vendor| vendor.package == module.package && vendor.segments.split_last().is_some_and(|(_, within)| within == module.segments));
        let vendors = submodules().map(|vendor| {
            let (path, last) = dotted(vendor);
            (last.to_owned(), quote!($(python::import(path, last))))
        });
        let exported = declared.iter().flat_map(|(names, _, _)| names.iter().map(|name| (name.clone(), quote!($name)))).chain(vendors).collect::<Vec<_>>();
        let private = declared.iter().flat_map(|(_, aliases, _)| aliases);
        let bound = iter::chain(exported.iter().map(|(name, _)| name), private).collect::<Vec<_>>();
        let twice = bound.iter().copied().duplicates().map(|name| DeclarationError::Name { name: name.clone(), fault: NameFault::Twice });
        let shadowed = bound.iter().find(|name| name.as_str() == module.package).map(|name| DeclarationError::Name { name: (*name).clone(), fault: NameFault::Values });
        let unspelled = iter::chain([module.package], module.segments.iter().copied())
            .chain(bound.iter().map(|name| name.as_str()))
            .filter(|name| !spoken(name))
            .map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Unspelled });
        NEVec::try_from_vec(twice.chain(shadowed).chain(unspelled).collect()).map_or(Ok(()), Err)?;
        let exported = exported.into_iter().collect::<BTreeMap<_, _>>();
        let generated_path = match &module.segments {
            [] => Path::new("python").join(module.package).join("definition.py"),
            segments => iter::chain(["python", module.package], segments.iter().copied()).collect::<PathBuf>().with_extension("py"),
        };
        let declarations: python::Tokens = quote! {
            $(if !module.segments.is_empty() =>
                __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
                $['\n']
            )
            $(for (_, _, item) in &declared join ($['\n']) => $item)
        };
        let public = module.segments.is_empty().then(|| {
            let path = Path::new("python").join(module.package).join("__init__.py");
            let shapes = read.shapes.iter().filter_map(|(&name, (owner, _))| (owner == module).then_some(name.to_owned()));
            let builder_names = builders.iter().map(|builder| spelled(builder.name));
            let modules = submodules().map(|vendor| dotted(vendor).1.to_owned()).sorted().collect::<Vec<_>>();
            let imported = shapes.chain(identity_names()).chain(builder_names).sorted_by_cached_key(|name| name.to_lowercase()).collect::<Vec<_>>();
            let names = iter::chain(&imported, &modules).sorted().collect::<Vec<_>>();
            let exports = quote! {
                $(docstring(["Builders of a definition, and the shapes they return."]))
                $['\n']
                from $(module.package).definition import (
                    $(for name in &imported => $name,$['\r'])
                )
                $(if !modules.is_empty() => from $(module.package) import $(for name in &modules join (, ) => $name))
                $['\n']
                __all__ = [
                    $(for name in names => $(quoted(name)),$['\r'])
                ]
            };
            (path, exports)
        });
        iter::once((generated_path, declarations)).chain(public).map(|(file, tokens)| Ok((file, [Language::Python.header(), &formatted(&tokens)].concat()))).collect()
    }

    let files = read.modules.iter().map(|(module, builders)| match file(read, module, builders, version) {
        Ok(written) => Validated::Good(written),
        Err(refused) => Validated::Fail(refused),
    });
    files.collect::<Validated<Vec<_>, _>>().ok().map(|files| files.into_iter().flatten().collect())
}

// --- [NAMES]

fn keyword(word: &str) -> bool { PYTHON_KEYWORDS.binary_search(&word).is_ok() }

fn spoken(key: &str) -> bool { !keyword(key) && !key.contains('$') && builders::identifier(key) && (!key.starts_with("__") || key.ends_with("__")) }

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

fn home<'read, 'description>(read: &'read Bindings<'description>, name: &str) -> Option<&'read Module<'description>> {
    let (home, _) = read.shapes.get(name)?;
    Some(home)
}

fn dotted<'description>(module: &Module<'description>) -> (String, &'description str) {
    match &module.segments {
        [] => (module.package.to_owned(), "definition"),
        [within @ .., last] => (iter::chain([module.package], within.iter().copied()).collect::<Vec<_>>().join("."), *last),
    }
}

fn named(module: &Module<'_>, home: Option<&Module<'_>>, name: String) -> python::Tokens {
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

fn typed(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &SchemaNode<'_>, referred: bool, name: &str) -> python::Tokens {
    annotation(read, module, owner, node, referred, name, true)
}

fn annotation(read: &Bindings<'_>, module: &Module<'_>, owner: Option<&Module<'_>>, node: &SchemaNode<'_>, referred: bool, name: &str, role: bool) -> python::Tokens {
    let inner = |item, referring, suffix| typed(read, module, owner, item, referring, &format!("{name}{suffix}"));
    let row = |reference: &str| quote!($(value_import(module, "Row"))[$(named(module, home(read, reference), reference.to_owned()))]);
    let passed = role.then(|| builders::valued(read, node)).flatten();
    match (&node.shape, passed) {
        _ if role
            && referred
            && let Some(builders) = builders::uncalled(read, node) =>
        {
            let callable = python::import("collections.abc", "Callable");
            quote!($(for uncalled in builders join ($[' ']|$[' ']) => $(&callable)[..., $(returned(read, module, uncalled.builder))]))
        }
        (shape, _)
            if !matches!(shape, SchemaType::Map(_))
                && role
                && let Some(builder) = builders::keyed_builder(read, node) =>
        {
            let narrowed = returned(read, module, builder);
            if referred { narrowed } else { quote!($(annotation(read, module, owner, node, false, name, false)) | $narrowed) }
        }
        (SchemaType::Map(_), _)
            if role
                && !referred
                && let Some(Annotation::Attach(reference)) = node.role =>
            quote!($(python::import("collections.abc", "Mapping"))[str, $(row(reference))]),
        (SchemaType::Map(item), passed) => {
            let extra = role.then(|| builders::keyed_builder(read, node)).flatten().map(|builder| returned(read, module, builder)).or_else(|| passed.map(|value| inner(value, false, "Value")));
            let values = iter::chain((extra.is_none() || !referred).then(|| inner(item, false, "Value")), extra);
            let projected = referred.then(|| builders::projected_map(read, node)).into_iter().flatten().map(row);
            quote!($(python::import("collections.abc", "Mapping"))[str, $(for value in values join ($[' ']|$[' ']) => $value)$(for arm in projected => $[' ']| $arm)])
        }
        (_, Some(passed)) => {
            let narrowed = inner(passed, false, "");
            if referred { narrowed } else { quote!($(annotation(read, module, owner, node, false, name, false)) | $narrowed) }
        }
        (SchemaType::Null, None) => quote!(None),
        (SchemaType::String, None) => quote!(str),
        (SchemaType::Integer, None) => quote!(int),
        (SchemaType::Number, None) => quote!(float),
        (SchemaType::Boolean, None) => quote!(bool),
        (SchemaType::Word(word), None) => literal([*word]),
        (SchemaType::List { item, non_empty: _ }, None) => quote!($(python::import("collections.abc", "Sequence"))[$(inner(item, referred, "Item"))]),
        (SchemaType::Record(_), None) => named(module, owner, name.to_owned()),
        (SchemaType::Union(members), None) => {
            let said = members
                .iter()
                .map(|member| match &member.shape {
                    SchemaType::Word(word)
                        if (!referred || builders::uncalled(read, member).is_none()) && builders::valued(read, member).is_none() && builders::keyed_builder(read, member).is_none() =>
                        Some(*word),
                    SchemaType::Null
                    | SchemaType::String
                    | SchemaType::Integer
                    | SchemaType::Number
                    | SchemaType::Boolean
                    | SchemaType::Word(_)
                    | SchemaType::List { item: _, non_empty: _ }
                    | SchemaType::Map(_)
                    | SchemaType::Record(_)
                    | SchemaType::Union(_)
                    | SchemaType::Named { name: _, required: _ } => None,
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
        (SchemaType::Named { name: shape, required }, None) => match (read.attached.get(*shape), read.identities.get(*shape)) {
            (Some(_), _) if referred => row(shape),
            (_, Some(kind)) if referred => named(module, home(read, kind.shape), kind.shape.to_owned()),
            (_, Some(kind)) => named(module, home(read, kind.shape), identity(kind.word)),
            (_, None) => named(module, home(read, shape), narrowed(shape, required.iter().copied())),
        },
    }
}

fn returned(read: &Bindings<'_>, module: &Module<'_>, builder: &Builder<'_>) -> python::Tokens {
    match (&builder.made, &builder.form) {
        (Made::Word(word), _) => literal([*word]),
        (Made::Record { tag: _, fields: _ }, Some(member)) => named(module, home(read, builder.shape), variant(builder.shape, member)),
        (Made::Record { tag: _, fields: _ }, None) => named(module, home(read, builder.shape), builder.shape.to_owned()),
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

fn shapes<'read>(read: &'read Bindings<'_>, module: &'read Module<'_>) -> impl Iterator<Item = (Vec<String>, Vec<String>, python::Tokens)> + 'read {
    fn value(field: &Field<'_>, annotation: python::Tokens) -> python::Tokens { if field.nullable { quote!($annotation | None) } else { annotation } }

    fn classes(read: &Bindings<'_>, module: &Module<'_>, node: &SchemaNode<'_>, name: &str, form: bool) -> Vec<(Vec<String>, Vec<String>, python::Tokens)> {
        match &node.shape {
            SchemaType::Record(fields) => {
                let placed = fields.iter().map(|(&key, field)| (key, field, child(name, form && fields.len() == 1 && matches!(field.node.shape, SchemaType::Record(_)), key))).collect::<Vec<_>>();
                let narrowed = read.narrowed.get(name);
                let frozen = |key: &str, field: &Field<'_>| {
                    let listed = narrowed.into_iter().flatten().any(|set| set.contains(key));
                    let narrows = matches!(&field.node.shape, SchemaType::Named { name: target, required: _ } if read.narrowed.contains_key(target));
                    listed || narrows || matches!(field.node.role, Some(Annotation::Attach(_)))
                };
                let stated = |key: &str, field: &Field<'_>, annotation| {
                    let ty = value(field, annotation);
                    let annotated = if frozen(key, field) { quote!($(python::import("typing", "ReadOnly"))[$ty]) } else { ty };
                    if field.required { annotated } else { quote!($(python::import("typing", "NotRequired"))[$annotated]) }
                };
                let summary = builders::lines(node);
                let (aliases, class) = if fields.keys().all(|key| spoken(key)) {
                    let class = quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(&summary))
                            $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(builders::lines(&field.node)))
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
                                (SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Null, None) => None,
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
            SchemaType::Union(members) => members.iter().flat_map(|member| classes(read, module, member, &variant(name, member), true)).collect(),
            SchemaType::List { item, non_empty: _ } => classes(read, module, item, &format!("{name}Item"), false),
            SchemaType::Map(item) => classes(read, module, item, &format!("{name}Value"), false),
            SchemaType::Null | SchemaType::String | SchemaType::Integer | SchemaType::Number | SchemaType::Boolean | SchemaType::Word(_) | SchemaType::Named { name: _, required: _ } => Vec::new(),
        }
    }

    let held = read.shapes.iter().filter(move |(_, (home, _))| home == module);
    held.flat_map(move |(&name, (_, node))| {
        let fields = node.shape.record();
        let alias = fields.is_none().then(|| {
            let declared = quote! {
                type $name = $(typed(read, module, Some(module), node, false, name))
                $(docstring(builders::lines(node)))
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
