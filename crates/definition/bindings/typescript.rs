use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::schema::Annotation;

use crate::builders::{Bindings, Builder, Language, Parameter, ParameterKind, Site, formatted, homed, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "// --- [DECLARATIONS] --------------------------------------------------------------------\n\n", file };

const RUNTIME: &str = "#/values";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kept {
    Keys,
    Rows,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file(site: Site<'_, '_>) -> (PathBuf, String) {
    let builders = &site.builders().collect::<Vec<_>>();
    let handles = site.children().filter_map(|child| Some((handle(homed(child.row).1), child.row, site.read.shape(child.row)?, true)));
    let shapes = site.shapes().map(|(name, node)| (homed(name).1.to_owned(), name, node, is_declared(site, name)));
    let (declared, plain): (Vec<_>, Vec<_>) = shapes.chain(handles).partition(|(.., nominal)| *nominal);
    let exported = declared.iter().flat_map(|(local, name, ..)| iter::once(local.clone()).chain((!kept(site, name).is_empty()).then(|| narrow(local))));
    let tokens: js::Tokens = quote! {
        $(for (local, name, node, _) in &plain join ($['\n']) =>
            $(comment(lines(node.doc)))
            export type $local = $(annotated(site, &site.read.typed(node, name, name)));
        )
        $['\n']
        $(for (local, name, node, _) in &declared join ($['\n']) => $(class(site, local, name, node)))
        $['\n']
        $(if !declared.is_empty() => export type { $(for local in exported join (, ) => $local) };)
        $['\n']
        $(for built in builders join ($['\n']) => $(function(site, built)))
        $(if let Some(provider) = site.module =>
            $['\n']
            export const $provider = { $(for built in builders join (, ) => $(&built.name)) };
        )
    };
    (PathBuf::from(stem(site.module)).with_extension("ts"), formatted(&tokens))
}

// --- [NAMES]

fn stem(module: Option<&str>) -> String { module.map_or_else(|| "definition".to_owned(), |provider| format!("providers/{provider}")) }

fn named(site: Site<'_, '_>, name: &str) -> js::Tokens {
    match homed(name) {
        (module, local) if module == site.module => quote!($local),
        (module, local) => imported(&format!("#/{}", stem(module)), local),
    }
}

fn imported(module: &str, name: &str) -> js::Tokens { quote!(import($(quoted(module))).$name) }

fn handle(row: &str) -> String { format!("{row}Handle") }

fn narrow(shape: &str) -> String { format!("{shape}With") }

fn parameter(field: &str) -> String { AsUpperCamelCase(field).to_string() }

fn any_of(members: impl IntoIterator<Item = js::Tokens>) -> js::Tokens { quote!($(for member in members join ($[' ']|$[' ']) => $member)) }

// --- [DECLARED_SHAPES]

fn is_declared(site: Site<'_, '_>, shape: &str) -> bool { site.builders().flat_map(Builder::declarations).any(|(_, listed, _)| listed == shape) }

fn subject<'built, 'description>(site: Site<'_, 'description>, built: &'built Builder<'description>) -> Option<(&'built Parameter<'description>, &'description str)> {
    let referred = built.arguments().filter(|argument| matches!(argument.kind, ParameterKind::Argument));
    referred.filter_map(|argument| Some((argument, site.read.accepted(built, argument).shape.named()?))).find(|(_, shape)| is_declared(site, shape))
}

fn rows<'node, 'description>(node: &'node SchemaNode<'description>) -> Option<&'node SchemaNode<'description>> { if let SchemaType::Map(row) = &node.shape { Some(row) } else { None } }

fn kept<'description>(site: Site<'_, 'description>, shape: &str) -> BTreeMap<&'description str, Kept> {
    let fields = site.read.shape(shape).filter(|_| is_declared(site, shape)).and_then(|node| node.shape.record()).into_iter().flatten();
    fields
        .filter_map(|(&key, field)| {
            let row = rows(&field.node)?;
            let referring = site.builders().filter(|built| subject(site, built).is_some_and(|(_, held)| held == shape));
            let stated = referring.flat_map(Builder::options).filter(|option| option.key == key).find_map(|option| rows(&option.node));
            let holds = |narrower: &SchemaNode<'_>| row.shape.named().and_then(|name| site.read.shape(name)).is_some_and(|node| node.members().iter().any(|member| member.shape == narrower.shape));
            match (&field.node.role, stated) {
                (Some(Annotation::Children { .. }), _) => Some((key, Kept::Keys)),
                (_, Some(narrower)) => Some((key, if holds(narrower) { Kept::Rows } else { Kept::Keys })),
                _ => None,
            }
        })
        .collect()
}

fn class(site: Site<'_, '_>, local: &str, name: &str, shape: &SchemaNode<'_>) -> js::Tokens {
    let typed = site.read.typed(shape, homed(name).1, name);
    let fields = typed.shape.record().into_iter().flatten();
    let kept = kept(site, name);
    let narrowed = kept.iter().filter_map(|(&key, &form)| Some((key, form, typed.shape.record()?.get(key)?)));
    let narrowed = narrowed.map(|(key, form, Field { node, .. })| match form {
        Kept::Keys => (quote!($(parameter(key)) extends string), member(key, node.doc, true, &keyed(key, &rows(node).map_or_default(|row| annotated(site, row))))),
        Kept::Rows => (quote!($(parameter(key)) extends $(annotated(site, node))), member(key, node.doc, true, &quote!($(parameter(key))))),
    });
    let (parameters, members): (Vec<_>, Vec<_>) = narrowed.unzip();
    quote! {
        $(comment(lines(shape.doc)))
        declare class $local {
            private readonly [$(js::import(RUNTIME, "declaration"))]: true;
            $(for (&key, Field { required, node }) in fields => $(member(key, node.doc, *required, &annotated(site, node)))$['\r'])
        }
        $(if !members.is_empty() =>
            $['\n']
            $(comment(lines(shape.doc)))
            declare class $(narrow(local))<$(for parameter in parameters join (, ) => $parameter)> extends $local {
                $(for member in members => $member$['\r'])
            }
        )
    }
}

fn keyed(key: &str, row: &js::Tokens) -> js::Tokens { quote!({ readonly [Key in $(parameter(key))]: $row }) }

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

fn annotated(site: Site<'_, '_>, typed: &SchemaNode<'_>) -> js::Tokens {
    match &typed.shape {
        SchemaType::String => quote!(string),
        SchemaType::Integer | SchemaType::Number => quote!(number),
        SchemaType::Boolean => quote!(boolean),
        SchemaType::Word(word) => quote!($(quoted(*word))),
        SchemaType::Identifier(kind) => quote!($(format!("`{kind}:${{string}}`"))),
        SchemaType::Named(name) => named(site, name),
        SchemaType::Handle(row) => named(site, &handle(row)),
        SchemaType::List { item, non_empty: false } => quote!(ReadonlyArray<$(annotated(site, item))>),
        SchemaType::List { item, non_empty: true } => quote!(readonly [$(annotated(site, item)), ...ReadonlyArray<$(annotated(site, item))>]),
        SchemaType::Map(item) => quote!({ readonly [key: string]: $(annotated(site, item)) }),
        SchemaType::Record(fields) if fields.is_empty() => quote!(Record<string, never>),
        SchemaType::Record(fields) => record(fields.iter().map(|(&key, Field { required, node })| member(key, node.doc, *required, &annotated(site, node)))),
        SchemaType::Union(members) => any_of(members.iter().map(|member| annotated(site, member))),
    }
}

fn record(members: impl IntoIterator<Item = js::Tokens>) -> js::Tokens {
    quote! {
        {
            $(for member in members => $member$['\r'])
        }
    }
}

fn member(key: &str, doc: Option<&str>, required: bool, value: &js::Tokens) -> js::Tokens {
    quote! {
        $(comment(lines(doc)))
        readonly $(if identifier(key) { $key } else { $(quoted(key)) })$(if !required { ? }): $value;
    }
}

fn named_form(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    let result = annotated(site, &site.read.returned(built));
    match (built.leading(), built.tag) {
        (Some(name), Some(tag)) => quote!($result & { readonly $tag: { readonly $(name.key): string } }),
        _ => result,
    }
}

// --- [SIGNATURES]

fn options<'description>(site: Site<'_, 'description>, built: &Builder<'description>, keyed: &BTreeMap<&str, js::Tokens>) -> Option<js::Tokens> {
    built.options().next()?;
    let stated = |parameter: &Parameter<'description>| {
        let value = keyed.get(parameter.key).cloned().unwrap_or_else(|| annotated(site, &site.read.accepted(built, parameter)));
        member(parameter.key, parameter.node.doc, parameter.required, &value)
    };
    let dropped = built.parameters.iter().filter(|parameter| !matches!(parameter.kind, ParameterKind::Option) || keyed.contains_key(parameter.key)).map(|parameter| parameter.key).collect::<Vec<_>>();
    let restated = record(built.options().filter(|parameter| built.owner.is_none() || keyed.contains_key(parameter.key)).map(stated));
    Some(match (built.owner, dropped.as_slice()) {
        (None, _) => restated,
        (Some(owner), []) if !is_declared(site, owner) => named(site, owner),
        (Some(owner), dropped) => {
            let kept = if dropped.is_empty() { quote!(never) } else { any_of(dropped.iter().map(|key| quote!($(quoted(*key))))) };
            quote!(Omit<$(named(site, owner)), $kept>$(if !keyed.is_empty() { $[' ']& $restated }))
        }
    })
}

fn documented(built: &Builder<'_>, arguments: &[&Parameter<'_>], is_composed: bool) -> js::Tokens {
    const HELD: &str = "@param declarations What it holds, as the builders return it, and one object with its options.";
    let described = arguments.iter().filter_map(|parameter| parameter.node.doc.map(|text| format!("@param {} {text}", parameter.argument())));
    let described = described.chain(is_composed.then(|| HELD.to_owned())).collect::<Vec<_>>();
    let gap = built.doc.and(described.first()).map(|_| Cow::Borrowed(""));
    comment(lines(built.doc).into_iter().chain(gap).chain(described.iter().flat_map(|text| text.lines()).map(Cow::Borrowed)))
}

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> js::Tokens {
    let (read, name) = (site.read, &built.name);
    let exported = if site.module.is_none() { "export " } else { "" };
    let title = AsUpperCamelCase(name).to_string();
    let own = built.owner.map_or_default(|owner| kept(site, owner));
    let referred = subject(site, built).map(|(argument, shape)| (argument.key, shape, kept(site, shape)));
    let referred = referred.filter(|(.., held)| built.options().any(|option| held.contains_key(option.key)));
    let row = |option: &Parameter<'description>| rows(&read.accepted(built, option)).map_or_default(|row| annotated(site, row));
    let restated = built.options().filter_map(|option| match (own.get(option.key), &referred) {
        (Some(Kept::Rows), _) => Some((option.key, quote!($(parameter(option.key))))),
        (Some(Kept::Keys), _) => Some((option.key, keyed(option.key, &row(option)))),
        (None, Some((.., held))) if held.contains_key(option.key) => Some((option.key, quote!($(imported(RUNTIME, "Keyed"))<NonNullable<Declared[$(quoted(option.key))]>, $(row(option))>))),
        _ => None,
    });
    let restated = restated.collect::<BTreeMap<_, _>>();
    let generics = own.iter().map(|(&key, form)| match form {
        Kept::Keys => quote!($(parameter(key)) extends string = never),
        Kept::Rows => quote!($(parameter(key)) extends NonNullable<$(named(site, built.shape))[$(quoted(key))]> = Record<never, never>),
    });
    let generics = generics.chain(referred.iter().map(|(_, shape, _)| quote!(Declared extends $(named(site, shape))))).collect::<Vec<_>>();
    let result = annotated(site, &read.returned(built));
    let result = &if own.is_empty() { result } else { quote!($(narrow(homed(built.shape).1))<$(for key in own.keys() join (, ) => $(parameter(key)))>) };
    let members = built.declarations().map(|(_, shape, _)| named(site, shape)).collect::<Vec<_>>();
    let stated = options(site, built, &restated);
    let optional = built.options().all(|parameter| !parameter.required);
    let (rest, aliases) = if members.is_empty() {
        (stated.map(|stated| quote!(options$(if optional { ? }): $stated)), None)
    } else {
        let aliases = quote! {
            export type $(&title)Declaration = $(any_of(members));
            $(if let Some(stated) = &stated => $['\n']export type $(&title)Options = $stated & $(imported(RUNTIME, "Undeclared"));)
            $['\n']
        };
        (Some(quote!(...declarations: $(if stated.is_some() { ($(&title)Declaration | $(&title)Options)[] } else { $(&title)Declaration[] }))), Some(aliases))
    };
    let arguments = built.arguments().collect::<Vec<_>>();
    let forms = match (built.leading(), arguments.as_slice()) {
        (Some(_), [before @ .., _]) => vec![(arguments.as_slice(), true), (before, false)],
        _ => vec![(arguments.as_slice(), false)],
    };
    let signatures = forms.into_iter().map(|(taken, is_named)| {
        let parameters = taken.iter().map(|&argument| match (argument.kind, &referred) {
            (ParameterKind::Name { .. }, _) => quote!($(argument.argument()): string),
            (_, Some((key, ..))) if *key == argument.key => quote!($(argument.key): Declared),
            _ => {
                let accepted = read.copied(&argument.node).map_or_else(|| annotated(site, &read.accepted(built, argument)), |source| named_form(site, source));
                quote!($(argument.key)$(if !argument.required && !is_named { ? }): $accepted)
            }
        });
        let parameters = parameters.chain(rest.clone()).collect::<Vec<_>>();
        let returned = if is_named { &named_form(site, built) } else { result };
        quote! {
            $(documented(built, taken, aliases.is_some()))
            $(exported)function $name$(if !generics.is_empty() { <$(for generic in &generics join (, ) => $generic)> })($(for parameter in parameters join (, ) => $parameter)): $returned;
        }
    });
    let signatures = signatures.collect_vec();
    quote! {
        $aliases
        $(for signature in signatures => $signature$['\r'])
        $(exported)function $name(...stated: unknown[]): unknown {
            return $(js::import(RUNTIME, "build"))($(Bindings::call(site, built)), stated);
        }
    }
}
