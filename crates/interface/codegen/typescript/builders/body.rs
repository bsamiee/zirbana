use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;

use super::{Site, builder, caller, kernel, key, named, option, typed};
use crate::declaration::{self, Builder, Made, ParameterKind, Step, Tag};
use crate::declaration::schema::Field;

// --- [BODIES]

fn named_call(site: Site<'_, '_>, built: &Builder<'_>, word: &str, part: &str) -> js::Tokens {
    quote!($(kernel(site.module, "named"))($(quoted(word)), $part, $(caller(site, built)), $(quoted(part))))
}

fn accepts(site: Site<'_, '_>, step: &Step<'_, '_>) -> js::Tokens {
    let Step { kinds, rows, builders, words, tags, .. } = step;
    let listing = |held: &[&str]| quote!([$(for word in held join (, ) => $(quoted(*word)))]);
    let uncalled = builders.iter().map(|uncalled| quote!([$(builder(site.module, uncalled.module, uncalled.builder.name)), $(quoted(uncalled.word))]));
    let each = step.nested(site.read);
    let parts = [
        (!kinds.is_empty()).then(|| quote!(kinds: $(listing(&kinds.iter().copied().collect::<Vec<_>>())))),
        rows.then(|| quote!(rows: true)),
        (!builders.is_empty()).then(|| quote!(builders: [$(for pair in uncalled join (, ) => $pair)])),
        (!words.is_empty()).then(|| quote!(words: $(listing(words)))),
        (!tags.is_empty()).then(|| quote!(tags: $(listing(tags)))),
        each.map(|each| quote!(each: $(accepts(site, &each)))),
    ];
    quote!({ $(for part in parts.into_iter().flatten() join (, ) => $part) })
}

pub(super) fn body(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    fn spoken(site: Site<'_, '_>, word: &str) -> js::Tokens {
        let distinct = site.distinct.contains(word);
        if distinct { quote!($(kernel(site.module, "distinct"))($(quoted(word)))) } else { quote!($(quoted(word))) }
    }

    fn changed<'built>(site: Site<'_, '_>, built: &'built Builder<'_>) -> Vec<&'built str> {
        let [_, options] = built.parameters();
        let touched = |field: &str| built.keyed.iter().any(|keyed| keyed.field == field) || built.attached.iter().any(|attach| attach.field == field);
        options
            .iter()
            .filter(|entry| declaration::step(site.read, &entry.field.node).is_some() || !declaration::projected_map(site.read, &entry.field.node).is_empty() || touched(entry.key))
            .map(|entry| entry.key)
            .collect()
    }

    fn entry(site: Site<'_, '_>, built: &Builder<'_>, field: &str, placed: &Field<'_>, value: &js::Tokens) -> js::Tokens {
        fn stepped(site: Site<'_, '_>, built: &Builder<'_>, field: &str, placed: &Field<'_>, value: &js::Tokens) -> Option<js::Tokens> {
            let step = declaration::step(site.read, &placed.node)?;
            let accepted = match step.list {
                false => accepts(site, &step),
                true => quote!({ each: $(accepts(site, &step)) }),
            };
            let printed = typed(site, &placed.node, false, &BTreeSet::new());
            Some(quote!($(kernel(site.module, "refer"))<$printed>($value, $accepted, $(caller(site, built)), $(quoted(field)))))
        }

        let given = |by: &str| match declaration::placing(&built.made).iter().find(|entry| entry.key == by).map(|entry| entry.kind) {
            Some(ParameterKind::Argument) => quote!($by),
            Some(ParameterKind::Name { word: _, part: _ } | ParameterKind::Option | ParameterKind::Kernel(_)) | None => option(by),
        };
        let runs = |paths: &[Vec<Option<&str>>]| quote!([$(for path in paths join (, ) => [$(for step in path join (, ) => $(match step { Some(step) => $(quoted(*step)), None => null }))])]);
        let keyed = built.keyed.iter().filter(|keyed| keyed.field == field);
        let projected = (!declaration::projected_map(site.read, &placed.node).is_empty()).then(|| quote!($(kernel(site.module, "project"))($value)));
        let through = keyed.fold(projected.or_else(|| stepped(site, built, field, placed, value)), |printed, keyed| {
            Some(quote!($(kernel(site.module, "keyed"))($(printed.unwrap_or_else(|| value.clone())), $(given(keyed.by)), $(runs(&keyed.paths)))))
        });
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
            let [arguments, options] = built.parameters();
            let changed = changed(site, built);
            let rest = if changed.is_empty() { "options" } else { "_options" };
            let positions = changed.iter().copied().zip(0..).collect::<BTreeMap<_, _>>();
            let entries = fields.iter().filter_map(|held| match held.kind {
                ParameterKind::Name { word, part } => Some(quote!($(key(held.key)): $(named_call(site, built, word, part)))),
                ParameterKind::Argument => Some(entry(site, built, held.key, &held.field, &quote!($(held.key)))),
                ParameterKind::Option => {
                    let index = positions.get(held.key)?;
                    Some(entry(site, built, held.key, &held.field, &quote!($(format!("_{index}")))))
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
