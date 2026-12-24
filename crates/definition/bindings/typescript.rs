use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;

use crate::builders::{Bindings, Builder, Child, Language, Parameter, ParameterKind, Site, formatted, homed, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "// --- [DECLARATIONS] --------------------------------------------------------------------\n\n", file };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file(site: Site<'_, '_>) -> (PathBuf, String) {
    let builders = &site.builders().collect::<Vec<_>>();
    let tokens: js::Tokens = quote! {
        $(for (name, node) in site.shapes() join ($['\n']) =>
            $(comment(lines(node.doc)))
            export type $(homed(name).1) = $(annotated(site, &site.read.typed(node, name, name)));
        )
        $(for child in site.children() => $['\n']export type $(handle(homed(child.row).1)) = $(homed(child.row).1) & import("#/values").Referenced;)
        $['\n']
        $(for built in builders join ($['\n']) => $(function(site, built)))
        $(if let Some(provider) = site.module =>
            $['\n']
            export const $provider: { $(for built in builders join (; ) => readonly $(&built.name): typeof $(&built.name)) } = { $(for built in builders join (, ) => $(&built.name)) };
        )
    };
    (PathBuf::from(stem(site.module)).with_extension("ts"), formatted(&tokens))
}

// --- [NAMES]

fn stem(module: Option<&str>) -> String { module.map_or_else(|| "definition".to_owned(), |provider| format!("providers/{provider}")) }

fn named(site: Site<'_, '_>, name: &str) -> js::Tokens {
    match homed(name) {
        (module, local) if module == site.module => quote!($local),
        (module, local) => quote!(import($(quoted(format!("#/{}", stem(module))))).$local),
    }
}

fn handle(row: &str) -> String { format!("{row}Handle") }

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
        SchemaType::Record(fields) => record(site, fields),
        SchemaType::Union(members) => quote!($(for member in members join ($[' ']|$[' ']) => $(annotated(site, member)))),
    }
}

fn named_form(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    let result = annotated(site, &site.read.returned(built));
    match (built.leading(), built.tag) {
        (Some(name), Some(tag)) => quote!($result & { readonly $tag: { readonly $(name.key): string } }),
        _ => result,
    }
}

fn accepted<'description>(site: Site<'_, 'description>, built: &Builder<'description>, parameter: &Parameter<'description>) -> js::Tokens {
    site.read.copied(&parameter.node).map_or_else(|| annotated(site, &site.read.accepted(built, parameter)), |source| named_form(site, source))
}

fn record(site: Site<'_, '_>, fields: &BTreeMap<&str, Field<'_>>) -> js::Tokens {
    quote! {
        {
            $(for (key, Field { required, node }) in fields =>
                $(comment(lines(node.doc)))
                readonly $(if identifier(key) { $(*key) } else { $(quoted(*key)) })$(if !required { ? }): $(annotated(site, node));$['\r']
            )
        }
    }
}

fn options<'description>(site: Site<'_, 'description>, built: &Builder<'description>, replaced: &[&str]) -> Option<js::Tokens> {
    built.options().next()?;
    let dropped = built.parameters.iter().filter(|parameter| !matches!(parameter.kind, ParameterKind::Option) || replaced.contains(&parameter.key)).map(|parameter| parameter.key).collect::<Vec<_>>();
    let field = |parameter: &Parameter<'description>| Field { required: parameter.required, node: SchemaNode { doc: parameter.node.doc, ..site.read.accepted(built, parameter) } };
    Some(match (built.owner, dropped.as_slice()) {
        (None, _) => record(site, &built.options().map(|parameter| (parameter.key, field(parameter))).collect()),
        (Some(owner), []) => named(site, owner),
        (Some(owner), dropped) => quote!(Omit<$(named(site, owner)), $(for key in dropped join ($[' ']|$[' ']) => $(quoted(*key)))>),
    })
}

// --- [SIGNATURES]

fn documented(built: &Builder<'_>, arguments: &[&Parameter<'_>]) -> js::Tokens {
    let described = arguments.iter().filter_map(|parameter| parameter.node.doc.map(|text| format!("@param {} {text}", parameter.argument()))).collect::<Vec<_>>();
    let gap = built.doc.and(described.first()).map(|_| Cow::Borrowed(""));
    comment(lines(built.doc).into_iter().chain(gap).chain(described.iter().flat_map(|text| text.lines()).map(Cow::Borrowed)))
}

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> js::Tokens {
    let (read, name) = (site.read, &built.name);
    let exported = if site.module.is_none() { "export " } else { "" };
    let children = read.children().filter(|child| child.builder == *name).collect::<Vec<_>>();
    let members = built.declarations().map(|(_, shape, _)| named(site, shape)).collect::<Vec<_>>();
    let alias = members.first().map(|_| format!("{}Options", AsUpperCamelCase(name)));
    let generic = |child: &Child<'_>| AsUpperCamelCase(child.field).to_string();
    let replaced = children.iter().map(|child| child.field).collect::<Vec<_>>();
    let stated = options(site, built, &replaced).map(|stated| match (&alias, children.as_slice()) {
        (Some(alias), _) => quote!($alias),
        (None, []) => stated,
        (None, children) => quote!($stated & { $(for child in children join ($[' ']) => readonly $(child.field)?: $(generic(child));) }),
    });
    let optional = built.options().all(|parameter| !parameter.required);
    let rest = &match (members.as_slice(), stated) {
        ([], stated) => stated.map(|stated| quote!(options$(if optional { ? }): $stated)),
        (members, stated) => {
            let items = quote!(($(for member in members join ($[' ']|$[' ']) => $member))[]);
            Some(quote!(...declarations: $(&items)$(if let Some(stated) = stated => $[' ']| [...$items, options: $stated])))
        }
    };
    let row = |child: &Child<'_>| named(site, child.row);
    let result = &annotated(site, &read.returned(built));
    let arguments = built.arguments().collect::<Vec<_>>();
    let forms = match (built.leading(), arguments.as_slice()) {
        (Some(_), [before @ .., _]) => vec![(arguments.as_slice(), true), (before, false)],
        _ => vec![(arguments.as_slice(), false)],
    };
    let signatures = forms.into_iter().map(|(taken, is_named)| {
        let parameters = taken.iter().map(|parameter| match parameter.kind {
            ParameterKind::Name { .. } => quote!($(parameter.argument()): string),
            _ => quote!($(parameter.key)$(if !parameter.required && !is_named { ? }): $(accepted(site, built, parameter))),
        });
        let returned = if is_named { &named_form(site, built) } else { result };
        quote! {
            $(documented(built, taken))
            $(exported)function $name$(if !children.is_empty() {
                <$(for child in &children join (, ) => const $(generic(child)) extends { readonly [key: string]: $(row(child)) } = Record<never, never>)>
            })($(for parameter in parameters.chain(rest.clone()) join (, ) => $parameter)): $(if children.is_empty() { $returned } else {
                Omit<$returned, $(for field in &replaced join ($[' ']|$[' ']) => $(quoted(*field)))> & { $(for child in &children join ($[' ']) =>
                    readonly $(child.field): { readonly [Key in keyof $(generic(child))]: $(named(site, &handle(child.row))) };) }
            });
        }
    });
    quote! {
        $(if let Some((alias, whole)) = alias.as_ref().zip(options(site, built, &[])) => export type $alias = $whole;$['\n'])
        $(for signature in signatures => $signature$['\r'])
        $(exported)function $name(...stated: unknown[]): unknown {
            return $(js::import("#/values", "build"))($(Bindings::call(site, built)), stated);
        }
    }
}
