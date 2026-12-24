use core::iter;
use std::borrow::Cow;
use std::path::PathBuf;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::schema::Annotation;

use crate::builders::{Artifact, Bindings, Builder, Child, Conversion, Form, Language, Module, Parameter, ParameterKind, Target, formatted, identifier, lines};
use crate::schema::{SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

const VALUES: &str = "#/values";
pub(crate) const LANGUAGE: Language = Language { header: "// --- [DECLARATIONS] --------------------------------------------------------------------\n\n", modules };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Site<'read, 'description> {
    read: &'read Bindings<'description>,
    module: &'read Module<'description>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn modules(read: &Bindings<'_>, _: &str) -> Vec<Artifact> { read.modules.iter().map(|(module, builders)| file(Site { read, module }, builders)).collect() }

fn file(site: Site<'_, '_>, builders: &[Builder<'_>]) -> Artifact {
    let Site { read, module } = site;
    let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).map(|(name, (_, node))| (name, node));
    let handles = read.children().filter(|child| read.home(child.row) == Some(module));
    let tokens: js::Tokens = quote! {
        $(for (name, node) in shapes join ($['\n']) =>
            $(comment(lines(node.doc)))
            export type $(*name) = $(typed(site, node));
        )
        $(for child in handles => $['\n']export type $(handle(child.row)) = $(child.row) & import($(quoted(VALUES))).Referenced;)
        $['\n']
        $(for built in builders join ($['\n']) => $(function(site, built)))
        $(if let Some(provider) = module.provider() =>
            $['\n']
            export const $provider: { $(for built in builders join (; ) => readonly $(built.name): typeof $(built.name)) } = { $(for built in builders join (, ) => $(built.name)) };
        )
    };
    Artifact { path: PathBuf::from(stem(module)).with_extension("ts"), source: [LANGUAGE.header, &formatted(&tokens)].concat() }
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

fn address(kind: &str, name: &str) -> String { format!("`{kind}:${{{name}}}`") }

fn key(name: &str) -> js::Tokens { if identifier(name) { quote!($name) } else { quote!($(quoted(name))) } }

fn called(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens { quote!($(quoted(site.module.provider().into_iter().chain([built.name]).join(".")))) }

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

fn typed(site: Site<'_, '_>, node: &SchemaNode<'_>) -> js::Tokens {
    let read = site.read;
    let referred = |targets: Vec<Target<'_>>| targets.into_iter().unique().map(|target| self::target(site, target)).collect::<Vec<_>>();
    let union = |members: Vec<js::Tokens>| quote!($(for member in members join ($[' ']|$[' ']) => $member));
    let list = |item: js::Tokens, non_empty: bool| if non_empty { quote!(readonly [$(&item), ...ReadonlyArray<$item>]) } else { quote!(ReadonlyArray<$item>) };
    match (&node.role, &node.shape) {
        (Some(Annotation::Reference(kinds)), shape) => {
            let targets = union(referred(kinds.iter().flat_map(|kind| read.targets(kind)).collect()));
            if let SchemaType::List { non_empty, .. } = shape { list(targets, *non_empty) } else { targets }
        }
        (Some(Annotation::Key(tag)), _) => union(iter::once(quote!(string)).chain(read.tagged(tag).map(|built| returned(site, built, built.forms.first()))).collect()),
        (Some(Annotation::Children { .. }), SchemaType::Map(item)) if let Some(row) = item.shape.named() => quote!({ readonly [key: string]: $(named(site, row, &handle(row))) }),
        (role, SchemaType::Named(name)) => match read.identified(name).map(|kind| (kind, if *role == Some(Annotation::Identity) { Vec::new() } else { read.targets(kind) })) {
            None => named(site, name, name),
            Some((kind, targets)) if targets.is_empty() => quote!($(address(kind, "string"))),
            Some((_, targets)) => union(referred(targets)),
        },
        (_, SchemaType::String) => quote!(string),
        (_, SchemaType::Integer | SchemaType::Number) => quote!(number),
        (_, SchemaType::Boolean) => quote!(boolean),
        (_, SchemaType::Word(word)) => quote!($(quoted(*word))),
        (_, SchemaType::List { item, non_empty }) => list(typed(site, item), *non_empty),
        (_, SchemaType::Map(item)) =>
            quote!({ readonly [key: string]: $(typed(site, item))$(if let Some(Conversion::Linked { child, .. }) = read.conversion(node) => $[' ']| $(union(referred(read.targets(child.kind))))) }),
        (_, SchemaType::Record(fields)) if fields.is_empty() => quote!(Record<string, never>),
        (_, SchemaType::Record(fields)) => record(fields.iter().map(|(&name, field)| (name, lines(field.node.doc), field.required, typed(site, &field.node)))),
        (_, SchemaType::Union(members)) => union(members.iter().map(|member| typed(site, member)).collect()),
    }
}

fn accepted(site: Site<'_, '_>, parameter: &Parameter<'_>) -> js::Tokens {
    match parameter.node.role {
        Some(Annotation::Copied(tag)) if let Some(built) = site.read.tagged(tag) => returned(site, built, built.forms.first()),
        _ => typed(site, &parameter.node),
    }
}

fn target(site: Site<'_, '_>, target: Target<'_>) -> js::Tokens {
    match target {
        Target::Shape(name) => named(site, name, name),
        Target::Child(row) => named(site, row, &handle(row)),
        Target::Built { builder, form } => quote!($(site.read.builders().find(|(_, built)| built.name == builder).and_then(|(_, built)| Some(returned(site, built, built.forms.get(form)?))))),
    }
}

fn returned(site: Site<'_, '_>, built: &Builder<'_>, form: &Form<'_>) -> js::Tokens { form.member.as_ref().map_or_else(|| named(site, built.shape, built.shape), |member| typed(site, member)) }

fn record<'field>(fields: impl IntoIterator<Item = (&'field str, Vec<Cow<'field, str>>, bool, js::Tokens)>) -> js::Tokens {
    quote! {
        {
            $(for (name, lines, required, ty) in fields =>
                $(comment(lines))
                readonly $(key(name))$(if !required { ? }): $ty;$['\r']
            )
        }
    }
}

fn options(site: Site<'_, '_>, form: &Form<'_>, replaced: &[&str]) -> Option<js::Tokens> {
    form.options().next()?;
    let dropped = form.parameters.iter().filter(|parameter| !matches!(parameter.kind, ParameterKind::Option) || replaced.contains(&parameter.key)).map(|parameter| parameter.key).collect::<Vec<_>>();
    Some(match (form.owner, dropped.as_slice()) {
        (None, _) => record(form.options().map(|parameter| (parameter.key, lines(parameter.node.doc), parameter.required, typed(site, &parameter.node)))),
        (Some(owner), []) => named(site, owner, owner),
        (Some(owner), dropped) => quote!(Omit<$(named(site, owner, owner)), $(for field in dropped join ($[' ']|$[' ']) => $(quoted(*field)))>),
    })
}

// --- [BODIES]

fn parent(child: Child<'_>) -> js::Tokens { quote!({ kind: $(quoted(child.builder)), field: $(quoted(child.field)), implied: $(quoted(format!("{}:{}", child.kind, child.implied))) }) }

fn converted(site: Site<'_, '_>, parameter: &Parameter<'_>, value: js::Tokens) -> js::Tokens {
    let import = |item: &'static str| js::import(VALUES, item);
    match site.read.conversion(&parameter.node) {
        None => value,
        Some(Conversion::Children(child)) => quote!($(import("children"))(id, $(quoted(child.kind)), $(quoted(child.row)), $value)),
        Some(Conversion::Linked { tag, shape, child }) => quote!($(import("linked"))<$(named(site, shape, shape))>($value, $(quoted(tag)), $(quoted(shape)), $(quoted(child.row)), $(parent(child)))),
        Some(Conversion::Sole(child)) => quote!($(import("sole"))<$(typed(site, &parameter.node))>($value, $(parent(child)))),
        Some(Conversion::Copied { tag, dropped }) => quote!($(import("without"))($value.$tag, $(quoted(dropped)))),
    }
}

fn body(site: Site<'_, '_>, built: &Builder<'_>, alias: Option<&str>) -> js::Tokens {
    let import = |item: &'static str| js::import(VALUES, item);
    let form = built.forms.first();
    let write = |record: js::Tokens, stated: Option<js::Tokens>| {
        let record = built.tag.map_or_else(|| record.clone(), |tag| quote!({ $(key(tag)): $(&record) }));
        let printed = form.options().any(|parameter| matches!(parameter.node.role, Some(Annotation::Children { .. }))).then(|| returned(site, built, form));
        quote!(return $(import("written"))($(quoted(built.kind())), $record$(if let Some(stated) = stated => , $stated))$(if let Some(printed) = printed => $[' ']as $printed);)
    };
    if let Some(field) = built.leading() {
        let owners = built.forms.iter().filter_map(|held| held.owner).unique().map(|owner| named(site, owner, owner));
        let shared = form.shared().map(|(key, kind)| quote!($(quoted(key)) in given ? { reference: $(address(kind, &format!("given.{key}"))) } : undefined));
        return quote! {
            const given = $(import("leading"))<$(for owner in owners join ($[' ']|$[' ']) => $owner)>($(quoted(field)), stated);
            $(write(quote!(given), shared))
        };
    }
    let naming = form.naming();
    let groups = |single: bool| quote!({ $(for (field, builder, _, _) in form.declarations().filter(|&(.., held)| held == single) join (, ) => $(key(builder)): $(quoted(field))) });
    let spread = match form.declarations().next() {
        Some(_) => Some(quote!(...$(import("compose"))<$alias>($(called(site, built)), declarations, $(groups(false)), $(groups(true))))),
        None => form.options().next().map(|_| quote!(...options)),
    };
    let entries = form.parameters.iter().filter_map(|parameter| {
        let field = parameter.key;
        let changes = site.read.conversion(&parameter.node).is_some();
        match parameter.kind {
            ParameterKind::Version => Some(quote!($(key(field)): $(import("version")))),
            ParameterKind::Name { .. } if field == "id" => Some(quote!(id)),
            ParameterKind::Name { .. } => Some(quote!($(key(field)): id)),
            ParameterKind::Argument if !parameter.required => Some(quote!(...($field !== undefined && { $field }))),
            ParameterKind::Argument if !changes => Some(quote!($field)),
            ParameterKind::Argument => Some(quote!($(key(field)): $(converted(site, parameter, quote!($field))))),
            ParameterKind::Option if changes => Some(quote!(...(options.$field !== undefined && { $field: $(converted(site, parameter, quote!(options.$field))) }))),
            ParameterKind::Declarations { .. } | ParameterKind::Option => None,
        }
    });
    let record = match (spread, entries.collect::<Vec<_>>()) {
        (None, entries) if entries.is_empty() => quote!({}),
        (spread, entries) => quote!({ $(for entry in spread.into_iter().chain(entries) join (, ) => $entry) }),
    };
    let collections = site.read.collections(form).collect::<Vec<_>>();
    let stated =
        [naming.filter(|_| form.member.is_none()).map(|_| quote!(reference: id)), (!collections.is_empty()).then(|| quote!(collections: [$(for field in collections join (, ) => $(quoted(field)))]))];
    let stated = stated.into_iter().flatten().collect::<Vec<_>>();
    quote! {
        $(if let Some((_, kind, part)) = naming => const id = $(address(kind, part)) as const;$['\r'])
        $(write(record, (!stated.is_empty()).then(|| quote!({ $(for part in stated join (, ) => $part) }))))
    }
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

fn function(site: Site<'_, '_>, built: &Builder<'_>) -> js::Tokens {
    let (name, first) = (built.name, built.forms.first());
    let exported = if site.module.provider().is_none() { "export " } else { "" };
    let children = first.options().filter_map(|parameter| if let Some(Conversion::Children(child)) = site.read.conversion(&parameter.node) { Some(child) } else { None }).collect::<Vec<_>>();
    let alias = first.declarations().next().map(|_| format!("{}Options", AsUpperCamelCase(name)));
    let parameters = |form: &Form<'_>, taken: Option<js::Tokens>, defaulted: bool| {
        let arguments = form.arguments().map(|parameter| match parameter.kind {
            ParameterKind::Name { part, .. } => quote!($part: string),
            _ => quote!($(parameter.key)$(if !parameter.required { ? }): $(accepted(site, parameter))),
        });
        let optional = form.options().all(|parameter| !parameter.required);
        let members = form.declarations().map(|(_, _, shape, _)| named(site, shape, shape)).collect::<Vec<_>>();
        let rest = match (members.as_slice(), taken) {
            ([], None) => None,
            ([], Some(taken)) if optional && defaulted => Some(quote!(options: $taken = {})),
            ([], Some(taken)) => Some(quote!(options$(if optional { ? }): $taken)),
            (members, taken) => {
                let items = quote!(($(for member in members join ($[' ']|$[' ']) => $member))[]);
                Some(quote!(...declarations: $(&items)$(if let Some(taken) = taken => $[' ']| [...$items, options: $taken])))
            }
        };
        arguments.chain(rest).collect::<Vec<_>>()
    };
    let aliased = |form: &Form<'_>| options(site, form, &[]).map(|stated| alias.as_ref().map_or(stated, |alias| quote!($alias)));
    let signatures = built.forms.iter().map(|form| {
        quote! {
            $(documented(built, form))
            $(exported)function $name($(for parameter in parameters(form, aliased(form), false) join (, ) => $parameter)): $(returned(site, built, form));
        }
    });
    let fields = children.iter().map(|child| child.field).collect::<Vec<_>>();
    let rows = |typed: &dyn Fn(&Child<'_>) -> js::Tokens| quote!($(options(site, first, &fields)) & { $(for child in &children join ($[' ']) => readonly $(child.field)?: $(typed(child));) });
    let row = |child: &Child<'_>| quote!({ readonly [key: string]: $(named(site, child.row, child.row)) });
    let attached = children.first().map(|_| {
        let generic = |child: &Child<'_>| quote!($(AsUpperCamelCase(child.field).to_string()));
        let printed = |child: &Child<'_>| quote!({ readonly [Key in keyof $(generic(child))]: $(named(site, child.row, &handle(child.row))) });
        let generics = quote!($(for child in &children join (, ) => const $(generic(child)) extends $(row(child)) = Record<never, never>));
        let replaced = quote!($(for field in &fields join ($[' ']|$[' ']) => $(quoted(*field))));
        let result = quote!(Omit<$(returned(site, built, first)), $replaced> & { $(for child in &children join ($[' ']) => readonly $(child.field): $(printed(child));) });
        quote! {
            $(documented(built, first))
            $(exported)function $name<$generics>($(for parameter in parameters(first, Some(rows(&generic)), false) join (, ) => $parameter)): $result;
        }
    });
    let implemented = |taken: Vec<js::Tokens>, result: js::Tokens| {
        quote! {
            $(exported)function $name($(for parameter in taken join (, ) => $parameter)): $result {
                $(body(site, built, alias.as_deref()))
            }
        }
    };
    let every = || {
        let results = built.forms.iter().map(|form| returned(site, built, form)).unique_by(|tokens| tokens.to_string().unwrap_or_default());
        quote!($(for result in results join ($[' ']|$[' ']) => $result))
    };
    let declared = alias.as_ref().zip(options(site, first, &[])).map(|(alias, stated)| quote!(export type $alias = $stated;));
    quote! {
        $(if let Some(declared) = declared => $declared$['\n'])
        $(match (built.leading(), attached) {
            (Some(_), _) => {
                $(for signature in signatures => $signature$['\r'])
                $(implemented(vec![quote!(...stated: unknown[])], every()))
            }
            (None, Some(attached)) => {
                $attached
                $(implemented(parameters(first, Some(rows(&row)), true), returned(site, built, first)))
            }
            (None, None) => {
                $(documented(built, first))
                $(implemented(parameters(first, aliased(first), true), returned(site, built, first)))
            }
        })
    }
}
