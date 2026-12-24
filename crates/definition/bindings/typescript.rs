use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::Itertools;

use crate::builders::{Bindings, Builder, Child, Form, Language, Module, Parameter, ParameterKind, Site, formatted, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "// --- [DECLARATIONS] --------------------------------------------------------------------\n\n", file };

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn file<'read, 'description>(site: Site<'read, 'description>, builders: &'read [Builder<'description>]) -> (PathBuf, String) {
    let Site { read, module, .. } = site;
    let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).map(|(name, (_, node))| (name, node));
    let handles = read.children().filter(|child| read.home(child.row) == Some(module));
    let tokens: js::Tokens = quote! {
        $(for (name, node) in shapes join ($['\n']) =>
            $(comment(lines(node.doc)))
            export type $(*name) = $(annotated(site, &read.typed(node, name, name)));
        )
        $(for child in handles => $['\n']export type $(handle(child.row)) = $(child.row) & import("#/values").Referenced;)
        $['\n']
        $(for built in builders join ($['\n']) => $(function(site, built)))
        $(if let Some(provider) = module.provider() =>
            $['\n']
            export const $provider: { $(for built in builders join (; ) => readonly $(built.name): typeof $(built.name)) } = { $(for built in builders join (, ) => $(built.name)) };
        )
    };
    (PathBuf::from(stem(module)).with_extension("ts"), formatted(&tokens))
}

// --- [NAMES]

fn stem(module: &Module<'_>) -> String {
    match module.segments.as_slice() {
        [] => "definition".to_owned(),
        segments => format!("providers/{}", segments.join("/")),
    }
}

fn named(site: Site<'_, '_>, home: &str, name: &str) -> js::Tokens {
    match site.read.home(home) {
        Some(home) if home != site.module => quote!(import($(quoted(format!("#/{}", stem(home))))).$name),
        Some(_) | None => quote!($name),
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
        SchemaType::Named(name) => named(site, name, name),
        SchemaType::Handle(row) => named(site, row, &handle(row)),
        SchemaType::List { item, non_empty: false } => quote!(ReadonlyArray<$(annotated(site, item))>),
        SchemaType::List { item, non_empty: true } => quote!(readonly [$(annotated(site, item)), ...ReadonlyArray<$(annotated(site, item))>]),
        SchemaType::Map(item) => quote!({ readonly [key: string]: $(annotated(site, item)) }),
        SchemaType::Record(fields) if fields.is_empty() => quote!(Record<string, never>),
        SchemaType::Record(fields) => record(site, fields),
        SchemaType::Union(members) => quote!($(for member in members join ($[' ']|$[' ']) => $(annotated(site, member)))),
    }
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

fn options<'description>(site: Site<'_, 'description>, built: &Builder<'description>, form: &Form<'description>, replaced: &[&str]) -> Option<js::Tokens> {
    form.options().next()?;
    let dropped = form.parameters.iter().filter(|parameter| !matches!(parameter.kind, ParameterKind::Option) || replaced.contains(&parameter.key)).map(|parameter| parameter.key).collect::<Vec<_>>();
    let field = |parameter: &Parameter<'description>| Field { required: parameter.required, node: SchemaNode { doc: parameter.node.doc, ..site.read.accepted(built, form, parameter) } };
    Some(match (form.owner, dropped.as_slice()) {
        (None, _) => record(site, &form.options().map(|parameter| (parameter.key, field(parameter))).collect()),
        (Some(owner), []) => named(site, owner, owner),
        (Some(owner), dropped) => quote!(Omit<$(named(site, owner, owner)), $(for key in dropped join ($[' ']|$[' ']) => $(quoted(*key)))>),
    })
}

// --- [SIGNATURES]

fn documented(built: &Builder<'_>, form: &Form<'_>) -> js::Tokens {
    let doc = if built.forms.iter().map(|held| held.owner).all_equal() { built.doc } else { form.doc.or(built.doc) };
    let described = form.arguments().filter_map(|parameter| {
        let name = if let ParameterKind::Name { part, .. } = parameter.kind { part } else { parameter.key };
        parameter.node.doc.map(|text| format!("@param {name} {text}"))
    });
    let described = described.collect::<Vec<_>>();
    comment(lines(doc).into_iter().chain(doc.and_then(|_| described.first()).map(|_| Cow::Borrowed(""))).chain(described.iter().flat_map(|text| text.lines()).map(Cow::Borrowed)))
}

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> js::Tokens {
    let (read, name, first) = (site.read, built.name, built.forms.first());
    let exported = if site.module.provider().is_none() { "export " } else { "" };
    let children = read.children().filter(|child| child.builder == name).collect::<Vec<_>>();
    let alias = first.declarations().next().map(|_| format!("{}Options", AsUpperCamelCase(name)));
    let generic = |child: &Child<'_>| AsUpperCamelCase(child.field).to_string();
    let replaced = children.iter().map(|child| child.field).collect::<Vec<_>>();
    let signatures = built.forms.iter().map(|form| {
        let arguments = form.arguments().map(|parameter| match parameter.kind {
            ParameterKind::Name { part, .. } => quote!($part: string),
            _ => quote!($(parameter.key)$(if !parameter.required { ? }): $(annotated(site, &read.accepted(built, form, parameter)))),
        });
        let stated = options(site, built, form, &replaced).map(|stated| match (&alias, children.as_slice()) {
            (Some(alias), _) => quote!($alias),
            (None, []) => stated,
            (None, children) => quote!($stated & { $(for child in children join ($[' ']) => readonly $(child.field)?: $(generic(child));) }),
        });
        let optional = form.options().all(|parameter| !parameter.required);
        let rest = match (form.declarations().map(|(_, _, shape, _)| named(site, shape, shape)).collect::<Vec<_>>(), stated) {
            (members, stated) if members.is_empty() => stated.map(|stated| quote!(options$(if optional { ? }): $stated)),
            (members, stated) => {
                let items = quote!(($(for member in members join ($[' ']|$[' ']) => $member))[]);
                Some(quote!(...declarations: $(&items)$(if let Some(stated) = stated => $[' ']| [...$items, options: $stated])))
            }
        };
        let row = |child: &Child<'_>| named(site, child.row, child.row);
        let result = annotated(site, &read.returned(built, form));
        quote! {
            $(documented(built, form))
            $(exported)function $name$(if !children.is_empty() {
                <$(for child in &children join (, ) => const $(generic(child)) extends { readonly [key: string]: $(row(child)) } = Record<never, never>)>
            })($(for parameter in arguments.chain(rest) join (, ) => $parameter)): $(if children.is_empty() { $result } else {
                Omit<$(&result), $(for field in &replaced join ($[' ']|$[' ']) => $(quoted(*field)))> & { $(for child in &children join ($[' ']) =>
                    readonly $(child.field): { readonly [Key in keyof $(generic(child))]: $(named(site, child.row, &handle(child.row))) };) }
            });
        }
    });
    quote! {
        $(if let Some((alias, stated)) = alias.as_ref().zip(options(site, built, first, &[])) => export type $alias = $stated;$['\n'])
        $(for signature in signatures => $signature$['\r'])
        $(exported)function $name(...stated: unknown[]): unknown {
            return $(js::import("#/values", "build"))($(Bindings::call(site, built)), stated);
        }
    }
}
