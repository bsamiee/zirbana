use core::{fmt, iter, slice};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_document::Role;

use super::types::{child, docstring, dotted, home, identity, named, narrowed, returned, spelled, spoken, typed, variant};
use crate::description::{self, Builder, Count, Description, KERNEL, Made, Module, Naming, ParameterKind, Step, Tag, Taken};
use crate::schema::{Field, Node, Shape};
use crate::{BuilderFault, CodegenError, FieldFault, NameFault};

// --- [MODELS] --------------------------------------------------------------------------

struct Scope<'read, 'description> {
    read: &'read Description<'description>,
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
    ty: python::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SCOPE]

fn kernel(scope: &Scope<'_, '_>, item: &str) -> python::Tokens { quote!($(python::import(scope.module.package, KERNEL)).$item) }

fn accepted(scope: &Scope<'_, '_>, node: &Node<'_>, referred: bool, field: &str) -> python::Tokens {
    typed(scope.read, scope.module, scope.owner, node, referred, &child(&scope.context, false, field))
}

// --- [BODIES]

fn accepting(scope: &Scope<'_, '_>, step: &Step<'_, '_>) -> python::Tokens {
    fn tuple(items: &[python::Tokens]) -> python::Tokens {
        match items {
            [] => quote!(()),
            [one] => quote!(($one,)),
            many => quote!(($(for item in many join (, ) => $item))),
        }
    }

    let Step { item, count: _, taken: _, kinds, rows, builders, words, tags, listed } = step;
    let listing = |held: &[&str]| tuple(&held.iter().map(|word| quote!($(quoted(*word)))).collect::<Vec<_>>());
    let uncalled = builders.iter().map(|uncalled| quote!(($(named(scope.module, Some(uncalled.module), spelled(uncalled.builder.name))), $(quoted(uncalled.word)))));
    let members = match &item.shape {
        Shape::Union(members) if *listed => members.as_slice(),
        Shape::Null
        | Shape::String
        | Shape::Integer
        | Shape::Boolean
        | Shape::Word(_)
        | Shape::List { item: _, non_empty: _ }
        | Shape::Map(_)
        | Shape::Record(_)
        | Shape::Union(_)
        | Shape::Named { name: _, required: _ } => &[],
    };
    let each = members.iter().find_map(|member| {
        let Shape::List { item: inner, non_empty: _ } = &member.shape else { return None };
        description::step(scope.read, inner)
    });
    let parts = [
        (!kinds.is_empty()).then(|| quote!(kinds=$(listing(&kinds.keys().copied().collect::<Vec<_>>())))),
        rows.then(|| quote!($("rows=True"))),
        (!builders.is_empty()).then(|| quote!(builders=$(tuple(&uncalled.collect::<Vec<_>>())))),
        (!words.is_empty()).then(|| quote!(words=$(listing(words)))),
        (!tags.is_empty()).then(|| quote!(tags=$(listing(tags)))),
        each.map(|each| quote!(each=$(accepting(scope, &each)))),
    ];
    quote!($(kernel(scope, "Accepted"))($(for part in parts.into_iter().flatten() join (, ) => $part)))
}

fn named_call(scope: &Scope<'_, '_>, naming: Naming<'_, '_>) -> python::Tokens {
    let Naming { entry, word, part } = naming;
    let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(part))));
    quote!($(accepted(scope, &entry.field.node, false, entry.key))($(kernel(scope, "named"))($(quoted(word)), $(spelled(part)), $at)))
}

fn value(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> python::Tokens {
    fn printed(scope: &Scope<'_, '_>, field: &str, placed: &Field<'_>, parameter: &str) -> Option<python::Tokens> {
        fn stepped(scope: &Scope<'_, '_>, field: &str, placed: &Field<'_>, parameter: &str) -> Option<python::Tokens> {
            let step = description::step(scope.read, &placed.node)?;
            let accepts = match (step.taken, step.count) {
                (Taken::Uncalled, Count::One | Count::List) | (Taken::Thing | Taken::Row | Taken::Among, Count::One) => accepting(scope, &step),
                (Taken::Thing | Taken::Row | Taken::Among, Count::List) => quote!($(kernel(scope, "Accepted"))(each=$(accepting(scope, &step)))),
            };
            let at = quote!($(quoted(&scope.qualified)), $(quoted(spelled(field))));
            let (cast, typed) = (python::import("typing", "cast"), accepted(scope, &placed.node, false, field));
            let referred = quote!($cast($typed, $(kernel(scope, "refer"))($parameter, $accepts, $at)));
            Some(if placed.required { referred } else { quote!(None if $parameter is None else $referred) })
        }

        let built = scope.built;
        let paths = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => None }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let through = keyed.fold(stepped(scope, field, placed, parameter), |printed, keyed| {
            Some(quote!($(kernel(scope, "keyed"))($(printed.unwrap_or_else(|| quote!($parameter))), $(spelled(keyed.by)), $(paths(&keyed.paths)))))
        });
        let Some(attach) = built.attached.iter().find(|attach| attach.field == field) else { return through };
        let own = description::naming(&built.made).map(|naming| named_call(scope, naming));
        let reference = quote!(lambda key: {$(quoted(attach.identity)): $own, $(quoted(attach.name)): key});
        let rows = through.unwrap_or_else(|| quote!($parameter));
        let attached = quote!($(kernel(scope, "attach"))($rows, $reference, $(quoted(&scope.qualified)), $(quoted(spelled(field)))));
        let attached = quote!($(python::import("typing", "cast"))($(accepted(scope, &placed.node, false, field)), $attached));
        Some(if placed.required { attached } else { quote!(None if $parameter is None else $attached) })
    }

    let tag = match &scope.built.made {
        Made::Word(word) => return quote!($(kernel(scope, "written"))($(quoted(*word)))),
        Made::Record { tag, fields: _ } => tag,
    };
    let entries = description::placing(&scope.built.made).iter().map(|entry| {
        let value = match entry.kind {
            ParameterKind::Name { word, part } => named_call(scope, Naming { entry, word, part }),
            ParameterKind::Argument | ParameterKind::Option => {
                let parameter = spelled(entry.key);
                printed(scope, entry.key, &entry.field, &parameter).unwrap_or_else(|| quote!($parameter))
            }
            ParameterKind::Kernel(fill) => quote!($(python::import(format!("{}._generated", scope.module.package), "_version")).$(fill.to_string())),
        };
        quote!($(quoted(entry.key)): $value)
    });
    let record = quote!({$(for entry in entries join (, ) => $entry)});
    let tagged = match (tag, positional.first()) {
        (Some(Tag { key: tag, word: Some(_) }), Some(_)) => {
            let absent = iter::chain(positional, options).map(|parameter| quote!($(&parameter.spelled) is None));
            quote!($(quoted(*tag)) if $(for test in absent join ($[' ']and$[' ']) => $test) else {$(quoted(*tag)): $record})
        }
        (Some(Tag { key: tag, word: _ }), _) => quote!({$(quoted(*tag)): $record}),
        (None, _) => record,
    };
    quote!($(kernel(scope, "written"))($tagged$(if scope.built.root { , $(kernel(scope, "Declared")) })))
}

// --- [SIGNATURES]

fn signature(positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>], present: &[String]) -> Vec<python::Tokens> {
    fn stated(parameter: &Parameter<'_, '_>, present: bool) -> python::Tokens {
        let Parameter { field: _, spelled, lines: _, required, ty } = parameter;
        if *required || present { quote!($spelled: $ty) } else { quote!($spelled: $ty | None = None) }
    }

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

fn function(read: &Description<'_>, module: &Module<'_>, built: &Builder<'_>) -> Result<(Vec<String>, python::Tokens), NEVec<CodegenError>> {
    fn overloaded(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> (python::Tokens, Vec<String>) {
        let Scope { read, module, built, called, qualified: _, owner, context } = scope;
        let overload = python::import("typing", "overload");
        let returns = returned(read, module, built);
        let fields = description::placing(&built.made);
        let optional = built.attached.iter().filter_map(|attach| fields.iter().find(|entry| entry.key == attach.field && !entry.field.required));
        let optional = optional.collect::<Vec<_>>();
        let chosen = |set: usize| optional.iter().enumerate().filter(move |(index, _)| set & (1 << index) != 0).map(|(_, field)| *field);
        let subsets = (1..1_usize << optional.len()).rev().map(|set| chosen(set).collect::<Vec<_>>());
        let overloads = subsets.map(|given| {
            let class = narrowed(context, given.iter().map(|entry| entry.key));
            let present = given.iter().map(|entry| spelled(entry.key)).collect::<Vec<_>>();
            let declared = quote! {
                class $(&class)($(named(module, *owner, context.clone()))):
                    $(for entry in &given join ($['\r']) =>
                        $(entry.key): $(python::import("typing", "ReadOnly"))[$(typed(read, module, *owner, &entry.field.node, false, &child(context, false, entry.key)))]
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
        let narrows = read.narrowed.get(context.as_str()).is_some_and(|sets| sets.contains(&BTreeSet::from([first.field])));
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
        let keywords = signature(positional, options, &[]).into_iter().skip(2).collect::<Vec<_>>();
        let alone = options.iter().map(|option| {
            let given = signature(positional, options, slice::from_ref(&option.spelled)).into_iter().skip(2);
            quote! {
                @$(&overload)
                def $called($(for keyword in given join (, ) => $keyword)) -> $(&returns):
                    ...
            }
        });
        let widened = options.first().map(|_| {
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
            def $called($(&first.spelled): $(&first.ty), /$(for keyword in &keywords => , $keyword)) -> $(&taking):
                $(body(docs(scope, &every)))
            $(for declared in alone => $declared$['\r'])
            $widened
            def $called($(for parameter in signature(positional, options, &[]) join (, ) => $parameter)) -> $literal | $(&returns):
                $(docstring(docs(scope, &every)))
                return $(value(scope, positional, options))
        };
        (head, narrowing.into_iter().map(|(class, _)| class).collect())
    }

    fn refused(scope: &Scope<'_, '_>, positional: &[Parameter<'_, '_>], options: &[Parameter<'_, '_>]) -> Result<(), NEVec<CodegenError>> {
        let Builder { name, doc: _, shape: _, root: _, form: _, made, keyed: _, attached } = scope.built;
        let refusal = |field: &str, fault| CodegenError::Field { builder: (*name).to_owned(), field: field.to_owned(), fault };
        let every = iter::chain(positional, options);
        let builder = (!spoken(&scope.called)).then(|| CodegenError::Builder { builder: (*name).to_owned(), fault: BuilderFault::Unspelled });
        let unspelled = every.clone().filter(|parameter| !spoken(&parameter.spelled)).map(|parameter| refusal(parameter.field, FieldFault::Unspelled));
        let bound = every.clone().filter(|parameter| parameter.spelled == KERNEL).map(|parameter| refusal(parameter.field, FieldFault::Collides));
        let collided = every.map(|parameter| (parameter.field, parameter.spelled.as_str())).duplicates_by(|(_, spelled)| *spelled).next();
        let collided = collided.map(|(repeated, _)| refusal(repeated, FieldFault::Collides));
        let left = |field: &str| description::placing(made).iter().any(|entry| entry.key == field && !entry.field.required);
        let optional = attached.iter().map(|attach| attach.field).filter(|field| left(field));
        let unattached = optional.filter(|field| !spoken(field)).map(|field| refusal(field, FieldFault::Unattached));
        let refusals = iter::chain(builder, unspelled).chain(bound).chain(collided).chain(unattached).collect();
        NEVec::try_from_vec(refusals).map_or(Ok(()), Err)
    }

    fn parameters<'read, 'description>(scope: &Scope<'read, 'description>) -> [Vec<Parameter<'read, 'description>>; 2] {
        let unit = description::said(&scope.built.made);
        description::passed(&scope.built.made).map(|passed| {
            let taken = passed.into_iter().map(|entry| {
                let (spelled, required, ty) = match entry.kind {
                    ParameterKind::Name { word: _, part } => (spelled(part), true, quote!(str)),
                    ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) =>
                        (spelled(entry.key), entry.field.required && unit.is_none(), accepted(scope, &entry.field.node, true, entry.key)),
                };
                Parameter { field: entry.key, spelled, lines: description::lines(&entry.field.node), required, ty }
            });
            taken.collect()
        })
    }

    fn scoped<'read, 'description>(read: &'read Description<'description>, module: &'read Module<'description>, built: &'read Builder<'description>) -> Scope<'read, 'description> {
        let Builder { name, doc: _, shape, root: _, form, made, keyed: _, attached: _ } = built;
        let called = spelled(name);
        let qualified = module.vendor().map_or_else(|| called.clone(), |vendor| format!("{vendor}.{called}"));
        let (owner, context) = match (made, form.as_ref().map(|member| (member, &member.shape))) {
            (Made::Record { tag: Some(Tag { key: tag, word: _ }), fields: _ }, Some((member, Shape::Record(keys)))) => match keys.get(tag).map(|field| &field.node.shape) {
                Some(Shape::Named { name: target, required: _ }) => (home(read, target), (*target).to_owned()),
                Some(Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::List { item: _, non_empty: _ } | Shape::Map(_) | Shape::Record(_) | Shape::Union(_))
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
    let (declared, classes) = match (description::said(&built.made), positional.first()) {
        (Some(unit), Some(first)) => worded_unit(&scope, unit, &positional, &options, first),
        (Some(_) | None, _) => overloaded(&scope, &positional, &options),
    };
    Ok((iter::once(scope.called).chain(classes).collect(), declared))
}

// --- [MODULES]

fn shapes<'read>(read: &'read Description<'_>, module: &'read Module<'_>) -> impl Iterator<Item = (Vec<String>, Vec<String>, python::Tokens)> + 'read {
    fn classes(read: &Description<'_>, module: &Module<'_>, node: &Node<'_>, name: &str, form: bool) -> Vec<(Vec<String>, Vec<String>, python::Tokens)> {
        match &node.shape {
            Shape::Record(fields) => {
                let placed = fields.iter().map(|(key, field)| (*key, field, child(name, form && fields.len() == 1 && matches!(field.node.shape, Shape::Record(_)), key))).collect::<Vec<_>>();
                let frozen = |key: &str, field: &Field<'_>| {
                    let listed = read.narrowed.get(name).is_some_and(|sets| sets.iter().any(|set| set.contains(key)));
                    let narrows = matches!(&field.node.shape, Shape::Named { name: target, required: _ } if read.narrowed.contains_key(target));
                    listed || narrows || matches!(field.node.role, Some(Role::Attach(_)))
                };
                let stated = |key: &str, field: &Field<'_>, ty| match (field.required, frozen(key, field)) {
                    (true, false) => ty,
                    (true, true) => quote!($(python::import("typing", "ReadOnly"))[$ty]),
                    (false, false) => quote!($(python::import("typing", "NotRequired"))[$ty | None]),
                    (false, true) => quote!($(python::import("typing", "NotRequired"))[$(python::import("typing", "ReadOnly"))[$ty | None]]),
                };
                let summary = description::lines(node);
                let (aliases, class) = if fields.keys().all(|key| spoken(key)) {
                    let class = quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(&summary))
                            $(if !summary.is_empty() && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(description::lines(&field.node)))
                            )
                            $(if summary.is_empty() && fields.is_empty() { pass })
                    };
                    (Vec::new(), class)
                } else {
                    let aliases = placed.iter().map(|(_, _, held)| format!("_{held}")).collect::<Vec<_>>();
                    let entries = iter::zip(&placed, &aliases).map(|((key, field, _), alias)| quote!($(quoted(*key)): $(stated(key, field, quote!($alias)))));
                    let class = quote! {
                        $(for ((_, field, held), alias) in iter::zip(&placed, &aliases) join ($['\r']) => type $alias = $(typed(read, module, Some(module), &field.node, false, held)))
                        $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {$(for entry in entries join (, ) => $entry)})
                        $(docstring(&summary))
                    };
                    (aliases, class)
                };
                iter::once((vec![name.to_owned()], aliases, class)).chain(placed.iter().flat_map(|(_, field, held)| classes(read, module, &field.node, held, false))).collect()
            }
            Shape::Union(members) => members.iter().flat_map(|member| classes(read, module, member, &variant(name, member), true)).collect(),
            Shape::List { item, non_empty: _ } => classes(read, module, item, &format!("{name}Item"), false),
            Shape::Map(item) => classes(read, module, item, &format!("{name}Value"), false),
            Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Named { name: _, required: _ } => Vec::new(),
        }
    }

    let held = read.shapes.iter().filter(move |(_, (home, _))| home == module);
    held.flat_map(move |(name, (_, node))| {
        let (alias, record) = match &node.shape {
            Shape::Record(fields) => (None, read.narrowed.get(*name).map(|listed| (fields, listed))),
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Map(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ } => {
                let declared = quote! {
                    type $(*name) = $(typed(read, module, Some(module), node, false, name))
                    $(docstring(description::lines(node)))
                };
                (Some((vec![(*name).to_owned()], Vec::new(), declared)), None)
            }
        };
        let narrowings = record.into_iter().flat_map(|(fields, listed)| listed.iter().map(move |set| (fields, set))).map(move |(fields, set)| {
            let class = narrowed(name, set.iter().copied());
            let kept = set.iter().filter_map(|key| fields.get_key_value(key));
            let declared = quote! {
                class $(&class)($(*name)):
                    $(for (key, field) in kept join ($['\r']) =>
                        $(*key): $(python::import("typing", "ReadOnly"))[$(typed(read, module, Some(module), &field.node, false, &child(name, false, key)))]
                    )
            };
            (vec![class], Vec::new(), declared)
        });
        iter::chain(alias, classes(read, module, node, name, false)).chain(narrowings)
    })
}

pub fn modules(read: &Description<'_>) -> Result<Vec<(PathBuf, String)>, NEVec<CodegenError>> {
    fn file(read: &Description<'_>, module: &Module<'_>, builders: &[Builder<'_>]) -> Result<(PathBuf, String), NEVec<CodegenError>> {
        const HEADER: &str = "# Generated by `cargo xtask write` from `zirbana.schema.json`: change the Rust types, never this file.\n\n";
        let identities = read.identities.values().filter(|kind| home(read, kind.shape) == Some(module)).map(|kind| {
            let name = identity(kind.word);
            let declared = quote!($(&name) = $(python::import("typing", "NewType"))($(quoted(&name)), str));
            (vec![name], Vec::new(), declared)
        });
        let functions = builders.iter().map(|builder| match function(read, module, builder) {
            Ok((names, declared)) => Validated::Good((names, Vec::new(), declared)),
            Err(refused) => Validated::Fail(refused),
        });
        let functions = functions.collect::<Validated<Vec<_>, _>>().ok()?;
        let declared = identities.chain(shapes(read, module)).chain(functions).collect::<Vec<_>>();
        let nested = |vendor: &&Module<'_>| vendor.package == module.package && vendor.segments.split_last().is_some_and(|(_, within)| within == module.segments);
        let vendors = read.modules.keys().filter(nested).map(|vendor| {
            let (path, last) = dotted(vendor);
            (last.to_owned(), quote!($(python::import(path, last))))
        });
        let exported = declared.iter().flat_map(|(names, _, _)| names.iter().map(|name| (name.clone(), quote!($name)))).chain(vendors).collect::<Vec<_>>();
        let private = declared.iter().flat_map(|(_, aliases, _)| aliases);
        let bound = iter::chain(exported.iter().map(|(name, _)| name), private).collect::<Vec<_>>();
        let twice = bound.iter().copied().duplicates().next();
        let twice = twice.map(|name| CodegenError::Name { name: name.clone(), fault: NameFault::Twice });
        let kernel = bound.iter().find(|name| **name == KERNEL).map(|name| CodegenError::Name { name: (*name).clone(), fault: NameFault::Kernel });
        if let Some(refusals) = NEVec::try_from_vec(iter::chain(twice, kernel).collect()) {
            return Err(refusals);
        }
        let exported = exported.into_iter().collect::<BTreeMap<_, _>>();
        let file = match &module.segments {
            [] => Path::new("python").join(module.package).join("_generated/__init__.py"),
            segments => iter::chain(["python", module.package, "_generated"], segments.iter().copied()).collect::<PathBuf>().with_extension("py"),
        };
        let tokens: python::Tokens = quote! {
            __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
            $['\n']
            $(for (_, _, item) in &declared join ($['\n']) => $item)
        };
        let source = tokens.to_file_string().map_err(|fmt::Error| NEVec::new(CodegenError::Format { file: file.clone() }))?;
        Ok((file, [HEADER, &source].concat()))
    }

    let files = read.modules.iter().map(|(module, builders)| match file(read, module, builders) {
        Ok(written) => Validated::Good(written),
        Err(refused) => Validated::Fail(refused),
    });
    files.collect::<Validated<Vec<_>, _>>().ok()
}
