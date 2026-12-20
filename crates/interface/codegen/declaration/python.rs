use core::{iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;

use self::types::{child, docstring, dotted, home, identity, named, narrowed, returned, shapes, spelled, spoken, typed, variant};
use crate::DeclarationError;
use crate::declaration::schema::{Field, Node, Shape};
use crate::declaration::{self, Bindings, Builder, KERNEL, Language, Made, Module, Naming, ParameterKind, RecordField, Step, Tag};
use crate::error::{BuilderFault, FieldFault, NameFault};

mod types;

// --- [MODELS] --------------------------------------------------------------------------

struct Scope<'read, 'description> {
    read: &'read Bindings<'description>,
    module: &'read Module<'description>,
    built: &'read Builder<'description>,
    called: String,
    qualified: String,
    owner: Option<&'read Module<'description>>,
    context: String,
}

struct Parameter<'read, 'description> {
    field: &'description str,
    spelled: String,
    lines: Vec<Cow<'read, str>>,
    required: bool,
    nullable: bool,
    ty: python::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCOPE]

fn kernel(scope: &Scope<'_, '_>, item: &str) -> python::Tokens { quote!($(python::import(scope.module.package, KERNEL)).$item) }

fn accepted(scope: &Scope<'_, '_>, node: &Node<'_>, referred: bool, field: &str) -> python::Tokens {
    typed(scope.read, scope.module, scope.owner, node, referred, &child(&scope.context, false, field))
}

// --- [BODIES]

fn accepting(scope: &Scope<'_, '_>, step: &Step<'_>) -> python::Tokens {
    fn tuple(items: &[python::Tokens]) -> python::Tokens {
        match items {
            [] => quote!(()),
            [one] => quote!(($one,)),
            many => quote!(($(for item in many join (, ) => $item))),
        }
    }

    let Step { kinds, rows, builders, words, tags, .. } = step;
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
    quote!($(kernel(scope, "Accepted"))($(for part in parts.into_iter().flatten() join (, ) => $part)))
}

fn named_call(scope: &Scope<'_, '_>, naming: Naming<'_, '_>) -> python::Tokens {
    let Naming { entry, word, part } = naming;
    let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(part))));
    quote!($(accepted(scope, &entry.field.node, false, entry.key))($(kernel(scope, "named"))($(quoted(word)), $(spelled(part)), $at)))
}

fn value(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> python::Tokens {
    fn printed(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>], entry: &RecordField<'_>, parameter: &str) -> python::Tokens {
        let (field, placed) = (entry.key, &entry.field);
        let original = quote!($parameter);
        let projected = entry.project.then(|| quote!($(kernel(scope, "project"))($parameter)));
        let selected = projected.as_ref().unwrap_or(&original);
        let cast_shadows = iter::chain(positional, options).any(|param| param.spelled == "cast");
        let cast = || {
            let import = python::import("typing", "cast");
            if cast_shadows { import.with_alias("_cast") } else { import }
        };
        let stepped = entry.step.as_ref().map(|step| {
            let accepts = accepting(scope, step);
            let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(field))));
            let typed = accepted(scope, &placed.node, false, field);
            quote!($(cast())($typed, $(kernel(scope, "refer"))($selected, $accepts, $at)))
        });

        let built = scope.built;
        let paths = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => None }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let initial = stepped.or(projected).unwrap_or(original);
        let through = keyed.fold(initial, |printed, keyed| {
            let by = spelled(keyed.by);
            let optional_nullable = iter::chain(positional, options).any(|param| param.field == keyed.by && !param.required && param.nullable);
            let keys = if optional_nullable { quote!(None if $(omitted(&by, true)) else $by) } else { quote!($by) };
            quote!($(kernel(scope, "keyed"))($printed, $keys, $(paths(&keyed.paths))))
        });
        let converted = match built.attached.iter().find(|attach| attach.field == field) {
            None => through,
            Some(attach) => {
                let own_naming = declaration::naming(&built.made);
                let item = if own_naming.is_some_and(|naming| spelled(naming.part) == "key") { "_key" } else { "key" };
                let own = own_naming.map(|naming| named_call(scope, naming));
                let reference = quote!(lambda $item: {$(quoted(attach.identity)): $own, $(quoted(attach.name)): $item});
                let attached = quote!($(kernel(scope, "attach"))($through, $reference, $(quoted(&scope.qualified)), $(quoted(spelled(field)))));
                quote!($(cast())($(accepted(scope, &placed.node, false, field)), $attached))
            }
        };
        let transforms = entry.step.is_some() || entry.project || built.keyed.iter().any(|rewrite| rewrite.field == field) || built.attached.iter().any(|attach| attach.field == field);
        if placed.nullable && transforms { quote!(None if $parameter is None else $converted) } else { converted }
    }

    match &scope.built.made {
        Made::Word(word) => quote!($(kernel(scope, "written"))($(quoted(*word)))),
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
                ParameterKind::Kernel(fill) => quote!($(quoted(entry.key)): $(python::import(format!("{}._generated", scope.module.package), "_version")).$(fill.to_string())),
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
            quote!($(kernel(scope, "written"))($tagged$(if scope.built.root { , $(kernel(scope, "Declared")) })))
        }
    }
}

// --- [SIGNATURES]

fn omitted(parameter: &str, nullable: bool) -> python::Tokens { if nullable { quote!(isinstance($parameter, $(python::import("types", "EllipsisType")))) } else { quote!($parameter is None) } }

fn stated(parameter: &Parameter<'_, '_>, present: bool) -> python::Tokens {
    let Parameter { spelled, required, nullable, ty, .. } = parameter;
    match (*required || present, *nullable) {
        (true, false) => quote!($spelled: $ty),
        (true, true) => quote!($spelled: $ty | None),
        (false, false) => quote!($spelled: $ty | None = None),
        (false, true) => quote!($spelled: $ty | None | $(python::import("types", "EllipsisType")) = ...),
    }
}

fn signature(positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>], present: &[String]) -> Vec<python::Tokens> {
    let last = positional.iter().rposition(|parameter| present.contains(&parameter.spelled));
    let fixed = positional.iter().enumerate().map(|(index, parameter)| stated(parameter, last.is_some_and(|last| index <= last)));
    let keywords = options.iter().map(|parameter| stated(parameter, present.contains(&parameter.spelled)));
    fixed.chain(positional.first().map(|_| quote!(/))).chain(options.first().map(|_| quote!(*))).chain(keywords).collect()
}

fn docs<'text>(scope: &'text Scope<'_, '_>, every: &'text [&Parameter<'_, '_>]) -> Vec<Cow<'text, str>> {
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

fn function(read: &Bindings<'_>, module: &Module<'_>, built: &Builder<'_>) -> Result<(Vec<String>, python::Tokens), NEVec<DeclarationError>> {
    fn overloaded(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, qualified: _, owner, context } = scope;
        let overload = python::import("typing", "overload");
        let returns = returned(read, module, built);
        let fields = declaration::placing(&built.made);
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

    fn worded_unit(scope: &Scope<'_, '_>, unit: (&str, Option<&str>), positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>], first: &Parameter<'_, '_>) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, qualified: _, owner, context } = scope;
        let (key, said) = unit;
        let overload = python::import("typing", "overload");
        let body = |lines: Vec<Cow<'_, str>>| if lines.is_empty() { quote!(...) } else { docstring(lines) };
        let returns = returned(read, module, built);
        let literal = quote!($(python::import("typing", "Literal"))[$(quoted(key))]);
        let needs_argument = declaration::placing(&built.made).iter().any(|entry| entry.key == first.field && entry.field.required);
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
        let excluded = declaration::exclusive(read, built, first.field);
        let named_options = options.iter().filter(|parameter| Some(parameter.field) != excluded).map(|parameter| stated(parameter, false)).collect::<Vec<_>>();
        let independent = options.iter().filter(|parameter| !declaration::requires_argument(read, built, parameter.field, first.field)).collect::<Vec<_>>();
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

    fn refused(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> Result<(), NEVec<DeclarationError>> {
        let Builder { name, doc: _, shape: _, owner: _, root: _, form: _, made, attached, .. } = scope.built;
        let refusal = |field: &str, fault| DeclarationError::Field { builder: (*name).to_owned(), field: field.to_owned(), fault };
        let every = iter::chain(positional, options);
        let builder = (!spoken(&scope.called)).then(|| DeclarationError::Builder { builder: (*name).to_owned(), fault: BuilderFault::Unspelled });
        let unspelled = every.clone().filter(|parameter| !spoken(&parameter.spelled)).map(|parameter| refusal(parameter.field, FieldFault::Unspelled));
        let bound = every.clone().filter(|parameter| parameter.spelled == KERNEL).map(|parameter| refusal(parameter.field, FieldFault::Collides));
        let collided = every.map(|parameter| (parameter.field, parameter.spelled.as_str())).duplicates_by(|(_, spelled)| *spelled).map(|(repeated, _)| refusal(repeated, FieldFault::Collides));
        let left = |field: &str| declaration::placing(made).iter().any(|entry| entry.key == field && !entry.field.required);
        let optional = attached.iter().map(|attach| attach.field).filter(|field| left(field));
        let unattached = optional.filter(|field| !spoken(field)).map(|field| refusal(field, FieldFault::Unattached));
        let refusals = iter::chain(builder, unspelled).chain(bound).chain(collided).chain(unattached).collect();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)
    }

    fn parameters<'read, 'description>(scope: &Scope<'read, 'description>) -> [Vec<Parameter<'read, 'description>>; 2] {
        let unit = declaration::said(&scope.built.made);
        [scope.built.arguments().collect::<Vec<_>>(), scope.built.options().collect::<Vec<_>>()].map(|passed| {
            let taken = passed.into_iter().map(|entry| {
                let (spelled, required, ty) = match entry.kind {
                    ParameterKind::Name { word: _, part } => (spelled(part), true, quote!(str)),
                    ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) =>
                        (spelled(entry.key), entry.field.required && unit.is_none(), accepted(scope, &entry.field.node, true, entry.key)),
                };
                Parameter { field: entry.key, spelled, lines: declaration::lines(&entry.field.node), required, nullable: entry.field.nullable, ty }
            });
            taken.collect()
        })
    }

    fn scoped<'read, 'description>(read: &'read Bindings<'description>, module: &'read Module<'description>, built: &'read Builder<'description>) -> Scope<'read, 'description> {
        let Builder { name, doc: _, shape, owner: _, root: _, form, made, .. } = built;
        let called = spelled(name);
        let qualified = module.vendor().map_or_else(|| called.clone(), |vendor| format!("{vendor}.{called}"));
        let (owner, context) = match (made, form.as_ref().map(|member| (member, &member.shape))) {
            (Made::Record { tag: Some(Tag { key: tag, word: _ }), fields: _ }, Some((member, Shape::Record(keys)))) => match keys.get(tag).map(|field| &field.node.shape) {
                Some(Shape::Named { name: target, required: _ }) => (home(read, target), (*target).to_owned()),
                Some(
                    Shape::Null
                    | Shape::String
                    | Shape::Integer
                    | Shape::Number
                    | Shape::Boolean
                    | Shape::Word(_)
                    | Shape::List { item: _, non_empty: _ }
                    | Shape::Map(_)
                    | Shape::Record(_)
                    | Shape::Union(_),
                )
                | None => (home(read, shape), child(&variant(shape, member), true, tag)),
            },
            (Made::Record { tag: None, fields: _ }, Some((member, Shape::Record(_)))) => (home(read, shape), variant(shape, member)),
            (
                Made::Word(_) | Made::Record { tag: _, fields: _ },
                Some((
                    _,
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
                    | Shape::Named { name: _, required: _ },
                ))
                | None,
            ) => (home(read, shape), (*shape).to_owned()),
        };
        Scope { read, module, built, called, qualified, owner, context }
    }

    let scope = scoped(read, module, built);
    let [positional, options] = parameters(&scope);
    refused(&scope, &positional, &options)?;
    let (declared, classes) = match (declaration::said(&built.made), positional.first()) {
        (Some(unit), Some(first)) => worded_unit(&scope, unit, &positional, &options, first),
        (Some(_) | None, _) => overloaded(&scope, &positional, &options),
    };
    Ok((iter::once(scope.called).chain(classes).collect(), declared))
}

// --- [MODULES]

pub(crate) fn modules(read: &Bindings<'_>, version: &str) -> Result<Vec<(PathBuf, String)>, NEVec<DeclarationError>> {
    fn file(read: &Bindings<'_>, module: &Module<'_>, builders: &[Builder<'_>]) -> Result<Vec<(PathBuf, String)>, NEVec<DeclarationError>> {
        let identity_names = || read.identities.values().filter(|kind| home(read, kind.shape) == Some(module)).map(|kind| identity(kind.word));
        let identities = identity_names().map(|name| {
            let declared = quote!($(&name) = $(python::import("typing", "NewType"))($(quoted(&name)), str));
            (vec![name], Vec::new(), declared)
        });
        let functions = builders.iter().map(|builder| match function(read, module, builder) {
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
        let kernel = bound.iter().find(|name| name.as_str() == KERNEL).map(|name| DeclarationError::Name { name: (*name).clone(), fault: NameFault::Kernel });
        let unspelled = iter::chain([module.package], module.segments.iter().copied())
            .chain(bound.iter().map(|name| name.as_str()))
            .filter(|name| !spoken(name))
            .map(|name| DeclarationError::Name { name: name.to_owned(), fault: NameFault::Unspelled });
        NEVec::try_from_vec(twice.chain(kernel).chain(unspelled).collect()).map_or(Ok(()), Err)?;
        let exported = exported.into_iter().collect::<BTreeMap<_, _>>();
        let generated_path = match &module.segments {
            [] => Path::new("python").join(module.package).join("_generated/__init__.py"),
            segments => iter::chain(["python", module.package, "_generated"], segments.iter().copied()).collect::<PathBuf>().with_extension("py"),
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
            let modules = submodules().map(|vendor| dotted(vendor).1.to_owned());
            let names = shapes.chain(identity_names()).chain(builder_names).chain(modules).sorted().collect::<Vec<_>>();
            let imported = names.iter().sorted_by_cached_key(|name| name.to_lowercase());
            let exports = quote! {
                $(docstring(["Builders of a definition, and the shapes they return."]))
                $['\n']
                from $(module.package)._generated import (
                    $(for name in imported => $name,$['\r'])
                )
                $['\n']
                __all__ = [
                    $(for name in &names => $(quoted(name)),$['\r'])
                ]
            };
            (path, exports)
        });
        iter::once((generated_path, declarations)).chain(public).map(|(file, tokens)| Ok((file, [Language::Python.header(), &crate::formatted(&tokens)].concat()))).collect()
    }

    let files = read.modules.iter().map(|(module, builders)| match file(read, module, builders) {
        Ok(written) => Validated::Good(written),
        Err(refused) => Validated::Fail(refused),
    });
    let versions = read
        .modules
        .iter()
        .filter(|(_, builders)| {
            builders.iter().any(|builder| declaration::placing(&builder.made).iter().any(|field| matches!(field.kind, ParameterKind::Kernel(zirbana_document::contract::Fill::Version))))
        })
        .map(|(module, _)| module.package)
        .unique()
        .map(|package| {
            let path = Path::new("python").join(package).join("_generated/_version.py");
            let tokens: python::Tokens = quote! {
                __all__ = ["version"]
                $['\n']
                version = $(quoted(version))
            };
            (path, [Language::Python.header(), &crate::formatted(&tokens)].concat())
        });
    files.collect::<Validated<Vec<_>, _>>().ok().map(|files| files.into_iter().flatten().chain(versions).collect())
}
