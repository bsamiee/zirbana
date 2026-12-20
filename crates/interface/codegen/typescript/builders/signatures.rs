use std::borrow::Cow;
use std::collections::BTreeSet;

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use itertools::{Either, Itertools};

use super::body::body;
use super::{Site, accepted, comment, differs, kept, kernel_path, key, named, omitted, picked, record, returns, typed, worded};
use crate::declaration::{self, Builder, ParameterKind, RecordField};
use crate::declaration::schema::{Field, Shape};

// --- [SIGNATURES]

fn documented(built: &Builder<'_>) -> js::Tokens {
    let [arguments, _] = built.parameters();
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
        (entry.key, declaration::lines(&entry.field.node), required, accepted(site, entry.key, &entry.field, narrowed))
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
    Some((ty, all_optional))
}

pub(super) fn options_argument<'description>(arguments: &[&RecordField<'description>], options: &[&RecordField<'description>]) -> Option<&'description str> {
    let (last, before) = arguments.split_last()?;
    (!options.is_empty() && !last.field.required && matches!(last.field.node.shape, Shape::String) && before.iter().all(|earlier| earlier.field.required)).then_some(last.key)
}

pub(super) fn function(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    fn worded_unit(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>, unit: (&str, Option<&str>), argument: &str, placed: &Field<'_>) -> js::Tokens {
        let (name, (tag, said)) = (built.name, unit);
        let exported = if site.module.vendor().is_none() { "export " } else { "" };
        let [_, options] = built.parameters();
        let (returns, documented, value, tagged) = (returns(site, built), documented(built), body(site, built), worded(site, tag));
        let ty = accepted(site, argument, placed, &[]);
        let shape = options_shape(site, built, &options, &[]).map(|(taken, _)| taken);
        let declared = shape.as_ref().zip(alias).map(|(taken, alias_name)| quote!(type $alias_name = $taken;));
        let taken = alias.filter(|_| shape.is_some()).map_or_else(|| shape.clone(), |alias_name| Some(quote!($alias_name)));
        let named_options = taken.as_ref().map(|options_ty| match declaration::exclusive(site.read, built, argument) {
            Some(field) => quote!($options_ty & { readonly $(key(field))?: never }),
            None => quote!($options_ty),
        });
        let (dependent, independent): (Vec<_>, Vec<_>) = options.iter().map(|entry| entry.key).partition_map(|field| {
            match declaration::requires_argument(site.read, built, field, argument) {
                true => Either::Left(field),
                false => Either::Right(field),
            }
        });
        let options_only = taken.as_ref().filter(|_| !placed.required).map(|ty| match dependent.as_slice() {
            [] => ty.clone(),
            fields => quote!($ty & { $(for &field in fields => readonly $(key(field))?: never;) }),
        });
        let alone = options_only.as_ref().filter(|_| !independent.is_empty()).map(|options_ty| {
            let clauses = independent.iter().map(|&field| quote!(Required<Pick<$options_ty, $(quoted(field))>>));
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
        let [arguments, options] = built.parameters();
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
                        let ty = accepted(site, entry.key, &entry.field, narrowed);
                        let alternate = record.filter(|_| widen && rebound == Some(entry.key)).map(|(options_type, _)| quote!($[' ']| $options_type));
                        quote!($(entry.key)$(if !entry.field.required { ? }): $ty$alternate)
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

    let [arguments, _] = built.parameters();
    match (declaration::said(&built.made), arguments.first()) {
        (Some(unit), Some(argument)) => worded_unit(site, built, alias, unit, argument.key, &argument.field),
        (Some(_) | None, _) => structured(site, built, alias),
    }
}
