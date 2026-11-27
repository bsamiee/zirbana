use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use zirbana_types::Role;

use super::types::{child, docstring, dotted, home, identity, named, narrowed, returned, spelled, spoken, typed, variant};
use crate::description::{self, Builder, Count, Description, Held, Kind, Made, ParameterKind, Plain, Stand, Step, Tag};
use crate::error::{CodegenError, Fault, Named, Unbuilt};
use crate::schema::{Field, Node, Shape};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn function<'description>(read: &Description<'description>, module: &str, built: &Builder<'description>) -> Result<(Vec<String>, python::Tokens), CodegenError> {
    let Builder { name, doc, shape, form, made, keyed, attached: attaching } = built;
    let called = spelled(name);
    if !spoken(&called) {
        return Err(CodegenError::Builder { builder: (*name).to_owned(), fault: Unbuilt::Unspelled });
    }
    let refused = |field: &str, fault| CodegenError::Field { builder: (*name).to_owned(), field: field.to_owned(), fault };
    let fields = description::placing(made);
    let qualified = module.rsplit_once('/').map_or_else(|| called.clone(), |(_, vendor)| format!("{vendor}.{called}"));
    let truth = |value: bool| if value { "True" } else { "False" };
    let tuple = |items: Vec<python::Tokens>| match &items {
        [] => quote!(()),
        [one] => quote!(($one,)),
        many => quote!(($(for item in many join (, ) => $item))),
    };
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
    let accepted = |node: &Node<'description>, referred, field: &str| typed(read, module, owner, node, referred, &child(&context, false, field));
    let kernel = |item: &str| quote!($(python::import(module.split_once('/').map_or(module, |(package, _)| package), "_kernel")).$item);
    let cast = python::import("typing", "cast");
    let stepped = |field: &str, placed: &Field<'description>, parameter: &str| {
        let at = quote!($(quoted(&qualified)), $(quoted(spelled(field))));
        let (each, suffix) = match &placed.node.shape {
            Shape::List { item, non_empty: _ } => (&**item, "Item"),
            Shape::Null | Shape::String | Shape::Integer | Shape::Boolean | Shape::Word(_) | Shape::Map(_) | Shape::Record(_) | Shape::Union(_) | Shape::Named { name: _, required: _ } =>
                (&placed.node, ""),
        };
        let printed = typed(read, module, owner, each, false, &format!("{}{suffix}", child(&context, false, field)));
        let kind = |kind: &Kind<'_>| quote!(($(quoted(kind.word)), $(quoted(kind.field)), $(tuple(kind.tags.iter().map(|tag| quote!($(quoted(*tag)))).collect()))));
        let words =
            |builders: &[description::Uncalled<'_, '_>]| tuple(builders.iter().map(|(word, home, other)| quote!(($(named(module, Some(home), spelled(other.name))), $(quoted(*word))))).collect());
        let (item, count) = match description::step(read, &placed.node)? {
            Step::Uncalled(builders) => (quote!($(&cast)($printed, $(kernel("word"))($parameter, $(words(&builders)), $at))), Count::One),
            Step::Refer(held, count) => {
                let item = match count {
                    Count::One => parameter,
                    Count::List | Count::NonEmpty => "value",
                };
                let picked = match &held {
                    Held::Alone(Stand::Thing(thing)) => quote!($printed($(kernel("thing"))($item, $(kind(thing)), $at))),
                    Held::Alone(Stand::Row) => quote!($(&cast)($printed, $(kernel("row"))($item, $at))),
                    Held::Among(stands, uncalled, taken) => {
                        let rows = truth(stands.iter().any(|stand| matches!(stand, Stand::Row)));
                        let kinds = stands.iter().filter_map(|stand| match stand {
                            Stand::Thing(thing) => Some(kind(thing)),
                            Stand::Row => None,
                        });
                        let said = taken.iter().filter_map(|plain| match plain {
                            Plain::Word(word) => Some(quote!($(quoted(*word)))),
                            Plain::Tag(_) => None,
                        });
                        let tags = taken.iter().filter_map(|plain| match plain {
                            Plain::Tag(tag) => Some(quote!($(quoted(*tag)))),
                            Plain::Word(_) => None,
                        });
                        let list = |member: &Node<'_>| matches!(member.shape, Shape::List { item: _, non_empty: _ });
                        let listed = truth(matches!(&each.shape, Shape::Union(members) if members.iter().any(list)));
                        let plain = quote!($(tuple(said.collect())), $(tuple(tags.collect())), $listed);
                        quote!($(&cast)($printed, $(kernel("among"))($item, $(tuple(kinds.collect())), $rows, $(words(uncalled)), $plain, $at)))
                    }
                };
                (picked, count)
            }
        };
        let stepped = match count {
            Count::One => item,
            Count::List | Count::NonEmpty => quote!([$item for value in $parameter]),
        };
        Some(if placed.required { stepped } else { quote!(None if $parameter is None else $stepped) })
    };
    let own = description::naming(made)
        .map(|(field, placed, word, part)| quote!($(accepted(&placed.node, false, field))($(kernel("named"))($(quoted(word)), $(spelled(part)), $(quoted(&qualified)), $(quoted(spelled(part)))))));
    let printed = |field: &str, placed: &Field<'description>, parameter: &str| {
        let through = keyed.iter().filter(|(above, _, _)| *above == field).fold(stepped(field, placed, parameter), |printed, (_, by, paths)| {
            let paths = quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => None }))])]);
            Some(quote!($(kernel("keyed"))($(printed.unwrap_or_else(|| quote!($parameter))), $(spelled(by)), $paths)))
        });
        let Some((_, attach)) = attaching.iter().find(|(attached, _)| *attached == field) else { return through };
        let reference = quote!({$(quoted(attach.identity)): $(own.clone()), $(quoted(attach.name)): key});
        let row = named(module, home(read, attach.row), attach.row.to_owned());
        let rows = quote!({key: $(&cast)($row, $(kernel("Row"))(row, $reference)) for key, row in $(through.unwrap_or_else(|| quote!($parameter))).items()});
        Some(if placed.required { rows } else { quote!(None if $parameter is None else $rows) })
    };
    let unit = description::said(made);
    let taken = |(field, placed, place): &&(&'description str, Field<'description>, ParameterKind<'description>)| {
        let (parameter, required, ty) = match place {
            ParameterKind::Name { word: _, part } => (spelled(part), true, quote!(str)),
            ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => (spelled(field), placed.required && unit.is_none(), accepted(&placed.node, true, field)),
        };
        (*field, parameter, placed.node.doc, required, ty)
    };
    let [positional, options] = description::passed(made).map(|passed| passed.iter().map(taken).collect::<Vec<_>>());
    let every = iter::chain(&positional, &options);
    if let Some((field, _, _, _, _)) = every.clone().find(|(_, parameter, _, _, _)| !spoken(parameter)) {
        return Err(refused(field, Fault::Unspelled));
    }
    if let Some(field) = description::repeated(every.clone().map(|(field, parameter, _, _, _)| (*field, parameter.clone()))) {
        return Err(refused(field, Fault::Collides));
    }
    let optional = attaching.iter().filter_map(|(field, _)| fields.iter().find(|(placed, held, _)| placed == field && !held.required)).collect::<Vec<_>>();
    if let Some((field, _, _)) = optional.iter().find(|(field, _, _)| !spoken(field)) {
        return Err(refused(field, Fault::Unattached));
    }
    let stated = |(_, parameter, _, required, ty): &(&str, String, Option<&str>, bool, python::Tokens), present: bool| {
        if *required || present { quote!($parameter: $ty) } else { quote!($parameter: $ty | None = None) }
    };
    let parameters = |present: &[String]| {
        let last = positional.iter().rposition(|(_, parameter, _, _, _)| present.contains(parameter));
        let fixed = positional.iter().enumerate().map(|(index, parameter)| stated(parameter, last.is_some_and(|last| index <= last)));
        let keywords = options.iter().map(|parameter| stated(parameter, present.contains(&parameter.1)));
        fixed.chain(positional.first().map(|_| quote!(/))).chain(options.first().map(|_| quote!(*))).chain(keywords).collect::<Vec<_>>()
    };
    let arguments = every
        .filter_map(|(_, parameter, meaning, _, _)| meaning.map(|text| (parameter, text)))
        .flat_map(|(parameter, text)| text.lines().enumerate().map(move |(index, line)| if index == 0 { format!("    {parameter}: {line}") } else { format!("        {line}") }))
        .collect::<Vec<_>>();
    let doc = doc.filter(|text| !text.is_empty());
    let docs = || {
        let entries = arguments.first().map(|_| iter::chain(["", "Args:"], arguments.iter().map(String::as_str)));
        doc.into_iter().flat_map(move |summary| iter::chain(summary.lines(), entries.clone().into_iter().flatten()))
    };
    let value = match made {
        Made::Word(word) => quote!($(kernel("written"))($(quoted(*word)))),
        Made::Record { tag, fields: _ } => {
            let entries = fields.iter().map(|(field, placed, place)| {
                let value = match place {
                    ParameterKind::Name { word: _, part: _ } => own.clone().unwrap_or_default(),
                    ParameterKind::Argument | ParameterKind::Option => {
                        let parameter = spelled(field);
                        printed(field, placed, &parameter).unwrap_or_else(|| quote!($parameter))
                    }
                    ParameterKind::Kernel(fill) => kernel(&fill.to_string()),
                };
                quote!($(quoted(*field)): $value)
            });
            let record = quote!({$(for entry in entries join (, ) => $entry)});
            let tagged = match (tag, positional.first()) {
                (Some(Tag { key: tag, word: Some(_) }), Some(_)) => {
                    let absent = iter::chain(&positional, &options).map(|(_, parameter, _, _, _)| quote!($parameter is None));
                    quote!($(quoted(*tag)) if $(for test in absent join ($[' ']and$[' ']) => $test) else {$(quoted(*tag)): $record})
                }
                (Some(Tag { key: tag, word: _ }), _) => quote!({$(quoted(*tag)): $record}),
                (None, _) => record,
            };
            quote!($(kernel("written"))($tagged$(if built.shape == read.root { , $(kernel("Declared")) })))
        }
    };
    let returns = returned(read, module, built);
    let overload = python::import("typing", "overload");
    let body = |lines: Vec<&str>| if lines.is_empty() { quote!(...) } else { docstring(lines) };
    let (head, bare, classes) = if let (Some((key, said)), Some((field, parameter, _, _, ty))) = (unit, positional.first()) {
        let literal = quote!($(python::import("typing", "Literal"))[$(quoted(key))]);
        let narrows = read.narrowed.get(context.as_str()).is_some_and(|sets| sets.contains(&BTreeSet::from([*field])));
        let narrowing = form.as_ref().filter(|_| narrows).map(|member| {
            let base = variant(shape, member);
            let class = narrowed(&base, [*field]);
            let declared = quote! {
                class $(&class)($(named(module, home(read, shape), base))):
                    $key: $(python::import("typing", "ReadOnly"))[$(named(module, owner, narrowed(&context, [*field])))]
                $['\n']
            };
            (class, declared)
        });
        let taking = narrowing.as_ref().map_or_else(|| returns.clone(), |(class, _)| quote!($class));
        let keywords = parameters(&[]).into_iter().skip(2).collect::<Vec<_>>();
        let alone = options.iter().map(|(_, option, _, _, _)| {
            let given = parameters(core::slice::from_ref(option)).into_iter().skip(2);
            quote! {
                @$(&overload)
                def $(&called)($(for keyword in given join (, ) => $keyword)) -> $(&returns):
                    ...
            }
        });
        let widened = options.first().map(|_| {
            quote! {
                @$(&overload)
                def $(&called)($(for keyword in &keywords join (, ) => $keyword)) -> $(&literal) | $(&returns):
                    ...
            }
        });
        let head = quote! {
            $(narrowing.as_ref().map(|(_, declared)| declared))
            @$(&overload)
            def $(&called)() -> $(&literal):
                $(body(said.iter().flat_map(|text| text.lines()).collect()))
            @$(&overload)
            def $(&called)($parameter: $ty, /$(for keyword in &keywords => , $keyword)) -> $(&taking):
                $(body(docs().collect()))
            $(for declared in alone => $declared$['\r'])
            $widened
        };
        (head, Some(quote!($literal |$[' '])), narrowing.into_iter().map(|(class, _)| class).collect())
    } else {
        let chosen = |set: usize| optional.iter().enumerate().filter(move |(index, _)| set & (1 << index) != 0).map(|(_, field)| *field);
        let subsets = (1..1_usize << optional.len()).rev().map(|set| chosen(set).collect::<Vec<_>>());
        let overloads = subsets.map(|given| {
            let class = narrowed(&context, given.iter().map(|(field, _, _)| *field));
            let present = given.iter().map(|(field, _, _)| spelled(field)).collect::<Vec<_>>();
            let declared = quote! {
                class $(&class)($(named(module, owner, context.clone()))):
                    $(for (field, placed, _) in &given join ($['\r']) =>
                        $(*field): $(python::import("typing", "ReadOnly"))[$(typed(read, module, owner, &placed.node, false, &child(&context, false, field)))]
                    )
                $['\n']
                @$(&overload)
                def $(&called)($(for parameter in parameters(&present) join (, ) => $parameter)) -> $(&class):
                    ...
            };
            (class, declared)
        });
        let (classes, overloads): (Vec<_>, Vec<_>) = overloads.unzip();
        let fallback = overloads.first().map(|_| {
            quote! {
                @$(&overload)
                def $(&called)($(for parameter in parameters(&[]) join (, ) => $parameter)) -> $(&returns):
                    ...
            }
        });
        (quote!($(for declared in overloads => $declared$['\r'])$fallback), None, classes)
    };
    let declared = quote! {
        $head
        def $(&called)($(for parameter in parameters(&[]) join (, ) => $parameter)) -> $bare$returns:
            $(docstring(docs()))
            return $value
    };
    Ok((iter::once(called).chain(classes).collect(), declared))
}

pub fn modules(read: &Description<'_>) -> Result<Vec<(PathBuf, String)>, CodegenError> {
    const HEADER: &str = "# Generated by `cargo xtask write` from `zirbana.schema.json`: change the Rust types, never this file.\n\n";
    fn classes(read: &Description<'_>, module: &str, node: &Node<'_>, name: &str, form: bool) -> Vec<(Vec<String>, Vec<String>, python::Tokens)> {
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
                let documented = node.doc.is_some_and(|doc| !doc.is_empty());
                let (aliases, class) = if fields.keys().all(|key| spoken(key)) {
                    let class = quote! {
                        class $name($(python::import("typing", "TypedDict"))):
                            $(docstring(node.doc.into_iter().flat_map(str::lines)))
                            $(if documented && !fields.is_empty() { $['\n'] })
                            $(for (key, field, held) in &placed join ($['\r']) =>
                                $(*key): $(stated(key, field, typed(read, module, Some(module), &field.node, false, held)))
                                $(docstring(field.node.doc.into_iter().flat_map(str::lines)))
                            )
                            $(if !documented && fields.is_empty() { pass })
                    };
                    (Vec::new(), class)
                } else {
                    let aliases = placed.iter().map(|(_, _, held)| format!("_{held}")).collect::<Vec<_>>();
                    let entries = iter::zip(&placed, &aliases).map(|((key, field, _), alias)| quote!($(quoted(*key)): $(stated(key, field, quote!($alias)))));
                    let class = quote! {
                        $(for ((_, field, held), alias) in iter::zip(&placed, &aliases) join ($['\r']) => type $alias = $(typed(read, module, Some(module), &field.node, false, held)))
                        $name = $(python::import("typing", "TypedDict"))($(quoted(name)), {$(for entry in entries join (, ) => $entry)})
                        $(docstring(node.doc.into_iter().flat_map(str::lines)))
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
    read.modules
        .iter()
        .map(|(module, builders)| {
            let identities = read.identities.values().filter(|kind| home(read, kind.shape) == Some(module)).map(|kind| {
                let name = identity(kind.word);
                let declared = quote!($(&name) = $(python::import("typing", "NewType"))($(quoted(&name)), str));
                Ok((vec![name], Vec::new(), declared))
            });
            let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).flat_map(|(name, (_, node))| {
                let (alias, record) = match &node.shape {
                    Shape::Record(fields) => (None, Some(fields)),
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
                            $(docstring(node.doc.into_iter().flat_map(str::lines)))
                        };
                        (Some((vec![(*name).to_owned()], Vec::new(), declared)), None)
                    }
                };
                let pairs = record.zip(read.narrowed.get(*name)).into_iter().flat_map(|(fields, listed)| listed.iter().map(move |set| (fields, set)));
                let narrowings = pairs.map(move |(fields, set)| {
                    let class = narrowed(name, set.iter().copied());
                    let held = set.iter().filter_map(|key| fields.get_key_value(key));
                    let declared = quote! {
                        class $(&class)($(*name)):
                            $(for (key, field) in held join ($['\r']) =>
                                $(*key): $(python::import("typing", "ReadOnly"))[$(typed(read, module, Some(module), &field.node, false, &child(name, false, key)))]
                            )
                    };
                    (vec![class], Vec::new(), declared)
                });
                iter::chain(alias, classes(read, module, node, name, false)).chain(narrowings).map(Ok)
            });
            let functions = builders.iter().map(|builder| function(read, module, builder).map(|(names, declared)| (names, Vec::new(), declared)));
            let declared = identities.chain(shapes).chain(functions).collect::<Result<Vec<_>, CodegenError>>()?;
            let vendors = read.modules.keys().filter(|vendor| vendor.rsplit_once('/').is_some_and(|(parent, _)| parent == *module)).map(|vendor| {
                let (path, last) = dotted(vendor);
                (last.to_owned(), quote!($(python::import(path, last))))
            });
            let exported = declared.iter().flat_map(|(names, _, _)| names.iter().map(|name| (name.clone(), quote!($name)))).chain(vendors).collect::<Vec<_>>();
            let private = declared.iter().flat_map(|(_, aliases, _)| aliases);
            if let Some(name) = description::repeated(iter::chain(exported.iter().map(|(name, _)| name), private).map(|name| (name, name.clone()))) {
                return Err(CodegenError::Name { name: name.clone(), fault: Named::Twice });
            }
            let exported = exported.into_iter().collect::<BTreeMap<_, _>>();
            let file = match module.split_once('/') {
                Some((package, rest)) => Path::new("python").join(package).join("_generated").join(rest).with_extension("py"),
                None => Path::new("python").join(module).join("_generated/__init__.py"),
            };
            let tokens: python::Tokens = quote! {
                __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
                $['\n']
                $(for (_, _, item) in &declared join ($['\n']) => $item)
            };
            let source = tokens.to_file_string().map_err(|fmt::Error| CodegenError::Format { file: file.clone() })?;
            Ok((file, [HEADER, &source].concat()))
        })
        .collect()
}
