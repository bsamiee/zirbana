use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use itertools::{Either, Itertools};

use super::{Site, accepted, builder, caller, comment, differs, kept, kernel, kernel_path, key, named, omitted, option, picked, record, returns, typed, worded};
use crate::declaration::schema::Shape;
use crate::declaration::{self, Builder, Made, ParameterKind, RecordField, Step, Tag};

// --- [BODIES]

fn named_call(site: Site<'_, '_>, built: &Builder<'_>, word: &str, part: &str) -> js::Tokens {
    quote!($(kernel(site.module, "named"))($(quoted(word)), $part, $(caller(site, built)), $(quoted(part))))
}

fn accepts(site: Site<'_, '_>, step: &Step<'_>) -> js::Tokens {
    let Step { kinds, rows, builders, words, tags, .. } = step;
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
        if distinct { quote!($(kernel(site.module, "distinct"))($(quoted(word)))) } else { quote!($(quoted(word))) }
    }

    fn changed<'built>(built: &'built Builder<'_>) -> Vec<&'built str> {
        let options = built.options().collect::<Vec<_>>();
        let touched = |field: &str| built.keyed.iter().any(|keyed| keyed.field == field) || built.attached.iter().any(|attach| attach.field == field);
        options.iter().filter(|entry| entry.step.is_some() || entry.project || touched(entry.key)).map(|entry| entry.key).collect()
    }

    fn entry(site: Site<'_, '_>, built: &Builder<'_>, entry: &RecordField<'_>, value: &js::Tokens) -> js::Tokens {
        let (field, placed) = (entry.key, &entry.field);
        let projected = entry.project.then(|| quote!($(kernel(site.module, "project"))($value)));
        let selected = projected.as_ref().unwrap_or(value);
        let stepped = entry.step.as_ref().map(|step| {
            let accepted = accepts(site, step);
            let printed = typed(site, &placed.node, false, &BTreeSet::new());
            quote!($(kernel(site.module, "refer"))<$printed>($selected, $accepted, $(caller(site, built)), $(quoted(field))))
        });

        let given = |by: &str| match declaration::placing(&built.made).iter().find(|candidate| candidate.key == by).map(|candidate| candidate.kind) {
            Some(ParameterKind::Argument) => quote!($by),
            Some(ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Kernel(_)) | None => option(by),
        };
        let runs = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => null }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let through =
            keyed.fold(stepped.or(projected), |printed, keyed| Some(quote!($(kernel(site.module, "keyed"))($(printed.unwrap_or_else(|| value.clone())), $(given(keyed.by)), $(runs(&keyed.paths))))));
        let held = match built.attached.iter().find(|attach| attach.field == field) {
            Some(attach) => {
                let own = declaration::naming(&built.made).map(|naming| named_call(site, built, naming.word, naming.part));
                let reference = quote!({ $(key(attach.identity)): $own, $(key(attach.name)): key });
                let attached = through.unwrap_or_else(|| value.clone());
                Some(quote!($(kernel(site.module, "attach"))($attached, (key): $(named(site, attach.shape)) => ($reference), $(caller(site, built)), $(quoted(field)))))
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
                ParameterKind::Kernel(fill) => Some(quote!($(key(held.key)): $(kernel(site.module, &fill.to_string())))),
            });
            let record = quote!({ $(for held in iter::chain(options.first().map(|_| quote!(...$rest)), entries) join (, ) => $held) });
            let written = |object: &js::Tokens| quote!($(kernel(site.module, "written"))($object));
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
            ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => entry.key,
        };
        let lines = declaration::lines(&entry.field.node);
        (!lines.is_empty()).then(|| format!("@param {parameter} {}", lines.join("\n")))
    });
    let parameters = parameters.collect::<Vec<_>>();
    let summary = built.doc.iter().flat_map(|text| text.lines());
    comment(summary.chain(built.doc.and_then(|_| parameters.first()).map(|_| "")).chain(parameters.iter().flat_map(|parameter| parameter.lines())))
}

fn options_shape(site: Site<'_, '_>, built: &Builder<'_>, options: &[&RecordField<'_>], narrowed: &[&str]) -> Option<(js::Tokens, bool)> {
    fn field_entry<'field>(site: Site<'_, '_>, entry: &'field RecordField<'field>, narrowed: &[&str]) -> (&'field str, Vec<Cow<'field, str>>, bool, js::Tokens) {
        let required = entry.field.required;
        (entry.key, declaration::lines(&entry.field.node), required, accepted(site, entry, narrowed))
    }

    options.first()?;
    let all_optional = options.iter().all(|entry| !entry.field.required);
    let built_shape = built.owner.filter(|owner| !site.named.contains(owner)).and_then(|owner| {
        let inherited = options.iter().filter(|entry| !narrowed.contains(&entry.key) && !differs(site.read, &entry.field.node)).map(|entry| entry.key).collect::<BTreeSet<_>>();
        inherited.first()?;
        let dropped = declaration::placing(&built.made).iter().map(|entry| entry.key).filter(|field| !inherited.contains(field)).collect::<Vec<_>>();
        let overrides = options.iter().filter(|entry| !inherited.contains(entry.key)).map(|entry| field_entry(site, entry, narrowed)).collect::<Vec<_>>();
        let base = if dropped.is_empty() { named(site, owner) } else { omitted(&named(site, owner), dropped) };
        Some(if overrides.is_empty() { base } else { quote!($base & $(record(overrides))) })
    });
    let ty = built_shape.unwrap_or_else(|| record(options.iter().map(|entry| field_entry(site, entry, narrowed))));
    let constraints = match built.owner.and_then(|owner| site.read.shapes.get(owner)) {
        Some((_, shape)) => {
            let names = options.iter().map(|entry| entry.key).collect::<BTreeSet<_>>();
            let forbidden = shape.exclusive.iter().filter(|fields| fields.is_subset(&names)).map(|fields| {
                let alternatives = fields.iter().map(|field| quote!({ readonly $(key(field))?: never }));
                quote!($[' ']& ($(for alternative in alternatives join ($[' ']|$[' ']) => $alternative)))
            });
            let dependencies = shape.dependencies.iter().filter(|(field, others)| names.contains(*field) && others.iter().all(|name| names.contains(name)));
            let required = dependencies.map(|(field, dependencies)| {
                let dependencies = dependencies.iter().map(|dependency| quote!(readonly $(key(dependency)): NonNullable<($(&ty))[$(quoted(*dependency))]>;));
                quote!($[' ']& ({ readonly $(key(field))?: never } | { $(for declaration in dependencies => $declaration) }))
            });
            forbidden.chain(required).collect::<Vec<_>>()
        }
        None => Vec::new(),
    };
    Some((quote!($ty$(for constraint in constraints => $constraint)), all_optional))
}

pub(super) fn options_argument<'description>(arguments: &[&RecordField<'description>], options: &[&RecordField<'description>]) -> Option<&'description str> {
    let (last, before) = arguments.split_last()?;
    (!options.is_empty() && !last.field.required && matches!(last.field.node.shape, Shape::String) && before.iter().all(|earlier| earlier.field.required)).then_some(last.key)
}

pub(super) fn function(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    fn worded_unit(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>, unit: (&str, Option<&str>), entry: &RecordField<'_>) -> js::Tokens {
        let (argument, placed) = (entry.key, &entry.field);
        let (name, (tag, said)) = (built.name, unit);
        let exported = if site.module.vendor().is_none() { "export " } else { "" };
        let options = built.options().collect::<Vec<_>>();
        let (returns, documented, value, tagged) = (returns(site, built), documented(built), body(site, built), worded(site, tag));
        let ty = accepted(site, entry, &[]);
        let shape = options_shape(site, built, &options, &[]).map(|(taken, _)| taken);
        let declared = shape.as_ref().zip(alias).map(|(taken, alias_name)| quote!(type $alias_name = $taken;));
        let taken = alias.filter(|_| shape.is_some()).map_or_else(|| shape.clone(), |alias_name| Some(quote!($alias_name)));
        let named_options = taken.as_ref().map(|options_ty| match declaration::exclusive(site.read, built, argument) {
            Some(field) => quote!($options_ty & { readonly $(key(field))?: never }),
            None => quote!($options_ty),
        });
        let (dependent, independent): (Vec<_>, Vec<_>) =
            options.iter().map(|setting| setting.key).partition_map(|field| if declaration::requires_argument(site.read, built, field, argument) { Either::Left(field) } else { Either::Right(field) });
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
        let inner = built.form.iter().find_map(|node| match &node.shape {
            Shape::Record(entries) => entries.get(tag),
            Shape::Null
            | Shape::String
            | Shape::Integer
            | Shape::Number
            | Shape::Boolean
            | Shape::Word(_)
            | Shape::List { item: _, non_empty: _ }
            | Shape::Map(_)
            | Shape::Union(_)
            | Shape::Named { name: _, required: _ } => None,
        });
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
                    ParameterKind::Argument | ParameterKind::Option | ParameterKind::Kernel(_) => {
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
                    let rows = quote!(import($(quoted(kernel_path(site.module)))).Attached<$(&parameter), $(named(site, attach.shape))>);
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
    match (declaration::said(&built.made), arguments.first()) {
        (Some(unit), Some(argument)) => worded_unit(site, built, alias, unit, argument),
        (Some(_) | None, _) => structured(site, built, alias),
    }
}
