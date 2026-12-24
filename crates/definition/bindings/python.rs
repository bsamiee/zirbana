use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsSnakeCase, AsUpperCamelCase};
use itertools::Itertools;
use zirbana::names::PYTHON_KEYWORDS;
use zirbana::schema::Annotation;

use crate::builders::{Artifact, Bindings, Builder, Child, Conversion, Form, Language, Module, Parameter, ParameterKind, Target, formatted, identifier, lines};
use crate::schema::{Field, SchemaNode, SchemaType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const LANGUAGE: Language = Language { header: "# --- [DECLARATIONS] ---------------------------------------------------------------------\n\n", modules };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Site<'read, 'description> {
    read: &'read Bindings<'description>,
    module: &'read Module<'description>,
    version: &'read str,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODULES]

fn modules(read: &Bindings<'_>, version: &str) -> Vec<Artifact> { read.modules.iter().map(|(module, builders)| file(Site { read, module, version }, builders)).collect() }

fn file(site: Site<'_, '_>, builders: &[Builder<'_>]) -> Artifact {
    let Site { read, module, .. } = site;
    let shapes = read.shapes.iter().filter(|(_, (home, _))| home == module).flat_map(|(name, (_, node))| shape(site, name, node));
    let handles = read.children().filter(|child| read.home(child.row) == Some(module)).map(|child| {
        let declared = quote! {
            class $(handle(child.row))($(value("Written"))):
                $(docstring([format!("{} {}() returned under a name, for builders that reference one.", child.row, child.builder)]))
        };
        (handle(child.row), declared)
    });
    let functions = builders.iter().map(|built| (spelled(built.name), function(site, built)));
    let declared = shapes.chain(handles).chain(functions).collect::<Vec<_>>();
    let submodules = read.modules.keys().filter(|provider| provider.package == module.package && provider.segments.split_last().is_some_and(|(_, within)| within == module.segments));
    let providers = submodules.filter_map(dotted).map(|(path, last)| (last, quote!($(python::import(path, last)))));
    let exported = declared.iter().map(|(name, _)| (name.as_str(), quote!($name))).chain(providers).collect::<BTreeMap<_, _>>();
    let declarations: python::Tokens = quote! {
        __all__ = [$(for name in exported.values() join (, ) => $(quoted(name)))]
        $['\n']
        $(for (_, item) in &declared join ($['\n']) => $item)
    };
    let folder = iter::chain(["python", module.package], module.segments.iter().copied()).collect::<PathBuf>();
    let (path, summary) = match module.segments.as_slice() {
        [] => (folder.join("__init__.py"), "\"\"\"Builders of a definition, and the shapes they return.\"\"\"\n\n"),
        _ => (folder.with_extension("py"), ""),
    };
    Artifact { path, source: [LANGUAGE.header, summary, &formatted(&declarations)].concat() }
}

// --- [NAMES]

fn is_keyword(word: &str) -> bool { PYTHON_KEYWORDS.binary_search(&word).is_ok() }

fn is_attribute(key: &str) -> bool { identifier(key) && !key.contains('$') && !is_keyword(key) }

fn spelled(word: &str) -> String {
    let snake = AsSnakeCase(word).to_string();
    if is_keyword(&snake) { format!("{snake}_") } else { snake }
}

fn handle(row: &str) -> String { format!("{row}Handle") }

fn suffixed(name: &str, words: impl IntoIterator<Item: AsRef<str>>) -> String { iter::once(name.to_owned()).chain(words.into_iter().map(|word| AsUpperCamelCase(word).to_string())).collect() }

fn variant(name: &str, member: &SchemaNode<'_>, members: &[SchemaNode<'_>]) -> String {
    let Some(fields) = member.shape.record() else { return name.to_owned() };
    let twin = |(tag, payload): (&str, &SchemaNode<'_>)| {
        let shared = members.iter().filter_map(SchemaNode::tagged).filter(|(held, _)| *held == tag).count() > 1;
        payload.shape.named().filter(|_| shared).map(|payload| format!("{name}{payload}"))
    };
    member.tagged().and_then(twin).unwrap_or_else(|| suffixed(name, fields.iter().filter(|(_, field)| field.required).map(|(key, _)| key)))
}

fn child(name: &str, key: &str, payload: bool) -> String { if payload { format!("{name}Fields") } else { suffixed(name, [key]) } }

fn dotted<'description>(module: &Module<'description>) -> Option<(String, &'description str)> {
    let (last, within) = module.segments.split_last()?;
    Some((iter::chain([module.package], within.iter().copied()).join("."), *last))
}

fn named(site: Site<'_, '_>, home: &str, name: String) -> python::Tokens {
    match site.read.home(home).filter(|&home| home != site.module) {
        Some(home) => match dotted(home) {
            Some((path, last)) => quote!($(python::import(path, last)).$name),
            None => quote!($(python::import(home.package, name).qualified())),
        },
        None => quote!($name),
    }
}

fn value(item: &str) -> python::Import { python::import("zirbana._values", item).qualified() }

// --- [ANNOTATIONS]

fn literal<'word>(words: impl IntoIterator<Item = &'word str>) -> python::Tokens { quote!($(python::import("typing", "Literal"))[$(for word in words join (, ) => $(quoted(word)))]) }

fn is_text(read: &Bindings<'_>, node: &SchemaNode<'_>) -> bool {
    match &node.shape {
        SchemaType::String => node.role.is_none(),
        SchemaType::Named(name) => read.shapes.get(name).is_some_and(|(_, shape)| is_text(read, shape)),
        SchemaType::Union(members) => members.iter().any(|member| is_text(read, member)),
        _ => false,
    }
}

fn annotated(site: Site<'_, '_>, node: &SchemaNode<'_>, name: &str) -> python::Tokens {
    let read = site.read;
    let union = |members: Vec<python::Tokens>| quote!($(for member in members join ($[' ']|$[' ']) => $member));
    let referred = |targets: Vec<Target<'_>>| union(targets.into_iter().unique().map(|target| self::target(site, target)).collect());
    let mapping = |item: python::Tokens| quote!($(python::import("collections.abc", "Mapping"))[str, $item]);
    let sequence = |item: python::Tokens| quote!($(python::import("collections.abc", "Sequence"))[$item]);
    match (&node.role, &node.shape) {
        (Some(Annotation::Reference(kinds)), shape) => {
            let targets = referred(kinds.iter().flat_map(|kind| read.targets(kind)).collect());
            if matches!(shape, SchemaType::List { .. }) { sequence(targets) } else { targets }
        }
        (Some(Annotation::Key(tag)), _) => union(iter::once(quote!(str)).chain(read.tagged(tag).map(|built| returned(site, built, built.forms.first()))).collect()),
        (Some(Annotation::Children { .. }), SchemaType::Map(item)) if let Some(row) = item.shape.named() => mapping(named(site, row, handle(row))),
        (role, SchemaType::Named(shape)) => match read.identified(shape).map(|kind| if *role == Some(Annotation::Identity) { Vec::new() } else { read.targets(kind) }) {
            None => named(site, shape, (*shape).to_owned()),
            Some(targets) if targets.is_empty() => quote!(str),
            Some(targets) => referred(targets),
        },
        (_, SchemaType::String) => quote!(str),
        (_, SchemaType::Integer) => quote!(int),
        (_, SchemaType::Number) => quote!(float),
        (_, SchemaType::Boolean) => quote!(bool),
        (_, SchemaType::Word(word)) => literal([*word]),
        (_, SchemaType::List { item, .. }) => {
            let held = annotated(site, item, &format!("{name}Item"));
            if is_text(read, item) { quote!($(python::import("collections.abc", "MutableSequence"))[$(&held)] | tuple[$held, ...]) } else { sequence(held) }
        }
        (_, SchemaType::Map(item)) => {
            let linked = if let Some(Conversion::Linked { child, .. }) = read.conversion(node) { Some(referred(read.targets(child.kind))) } else { None };
            mapping(union(iter::once(annotated(site, item, &format!("{name}Value"))).chain(linked).collect()))
        }
        (_, SchemaType::Record(_)) => quote!($name),
        (_, SchemaType::Union(members)) => {
            let words = members.iter().filter_map(|member| if let SchemaType::Word(word) = member.shape { Some(word) } else { None }).collect::<Vec<_>>();
            let rest = members.iter().filter(|member| !matches!(member.shape, SchemaType::Word(_))).map(|member| annotated(site, member, &variant(name, member, members)));
            union(iter::chain((!words.is_empty()).then(|| literal(words)), rest).collect())
        }
    }
}

fn target(site: Site<'_, '_>, target: Target<'_>) -> python::Tokens {
    match target {
        Target::Shape(name) => named(site, name, name.to_owned()),
        Target::Child(row) => named(site, row, handle(row)),
        Target::Built { builder, form } => quote!($(site.read.builders().find(|(_, built)| built.name == builder).and_then(|(_, built)| Some(returned(site, built, built.forms.get(form)?))))),
    }
}

fn returned(site: Site<'_, '_>, built: &Builder<'_>, form: &Form<'_>) -> python::Tokens {
    let members = site.read.shapes.get(built.shape).map_or(&[][..], |(_, node)| node.members());
    named(site, built.shape, form.member.as_ref().map_or_else(|| built.shape.to_owned(), |member| variant(built.shape, member, members)))
}

fn accepted(site: Site<'_, '_>, built: &Builder<'_>, form: &Form<'_>, parameter: &Parameter<'_>) -> python::Tokens {
    match (&parameter.node.role, &parameter.node.shape) {
        (Some(Annotation::Copied(tag)), _) if let Some(source) = site.read.tagged(tag) => returned(site, source, source.forms.first()),
        (Some(Annotation::Children { .. }), SchemaType::Map(item)) => quote!($(python::import("collections.abc", "Mapping"))[str, $(annotated(site, item, built.shape))]),
        _ => {
            let members = site.read.shapes.get(built.shape).map_or(&[][..], |(_, node)| node.members());
            let owner = form.owner.map_or_else(|| form.member.as_ref().map_or_else(|| built.shape.to_owned(), |member| child(&variant(built.shape, member, members), "", true)), str::to_owned);
            annotated(site, &parameter.node, &child(&owner, parameter.key, false))
        }
    }
}

// --- [DOCSTRINGS]

fn docstring<Line>(lines: impl IntoIterator<Item = Line>) -> python::Tokens
where Line: AsRef<str> {
    const QUOTES: &str = "\"\"\"";
    match &lines.into_iter().map(|line| line.as_ref().replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>() {
        [] => python::Tokens::new(),
        [line] => quote!($(static_literal(QUOTES))$line$(static_literal(QUOTES))),
        [first, rest @ ..] => quote! {
            $(static_literal(QUOTES))$first$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))
            $(static_literal(QUOTES))
        },
    }
}

fn documented<'text>(built: &'text Builder<'_>, parameters: &[&'text Parameter<'_>]) -> Vec<Cow<'text, str>> {
    let described = parameters.iter().filter_map(|parameter| Some(format!("    {}: {}", argument(parameter), parameter.node.doc?.lines().join("\n        ")))).collect::<Vec<_>>();
    let listed = described.iter().flat_map(|text| text.lines()).map(|line| Cow::Owned(line.to_owned()));
    let listed = (!described.is_empty()).then(|| iter::chain([Cow::Borrowed(""), Cow::Borrowed("Args:")], listed));
    built.doc.into_iter().flat_map(|summary| iter::chain(summary.lines().map(Cow::Borrowed), listed.clone().into_iter().flatten())).collect()
}

// --- [SHAPES]

fn shape(site: Site<'_, '_>, name: &str, node: &SchemaNode<'_>) -> Vec<(String, python::Tokens)> {
    let alias = node.shape.record().is_none().then(|| {
        let declared = quote! {
            type $name = $(annotated(site, node, name))
            $(docstring(lines(node.doc)))
        };
        (name.to_owned(), declared)
    });
    alias.into_iter().chain(classes(site, node, name)).collect()
}

fn classes(site: Site<'_, '_>, node: &SchemaNode<'_>, name: &str) -> Vec<(String, python::Tokens)> {
    match &node.shape {
        SchemaType::Record(fields) => {
            let payload = node.tagged().is_some_and(|(_, payload)| payload.shape.record().is_some());
            let placed = fields.iter().map(|(&key, field)| (key, field, child(name, key, payload))).collect::<Vec<_>>();
            let inner = placed.iter().flat_map(|(_, field, held)| classes(site, &field.node, held));
            iter::once((name.to_owned(), class(site, node, name, &placed))).chain(inner).collect()
        }
        SchemaType::Union(members) => members.iter().flat_map(|member| classes(site, member, &variant(name, member, members))).collect(),
        SchemaType::List { item, .. } => classes(site, item, &format!("{name}Item")),
        SchemaType::Map(item) => classes(site, item, &format!("{name}Value")),
        _ => Vec::new(),
    }
}

fn class(site: Site<'_, '_>, node: &SchemaNode<'_>, name: &str, placed: &[(&str, &Field<'_>, String)]) -> python::Tokens {
    let stated = |field: &Field<'_>, annotation: python::Tokens| if field.required { annotation } else { quote!($(python::import("typing", "NotRequired"))[$annotation]) };
    let typed_dict = python::import("typing", "TypedDict");
    let summary = lines(node.doc);
    if placed.iter().all(|(key, ..)| is_attribute(key)) {
        return quote! {
            class $name($typed_dict):
                $(docstring(&summary))
                $(if !summary.is_empty() && !placed.is_empty() { $['\n'] })
                $(for (key, field, held) in placed join ($['\r']) =>
                    $(*key): $(stated(field, annotated(site, &field.node, held)))
                    $(docstring(lines(field.node.doc)))
                )
                $(if summary.is_empty() && placed.is_empty() { pass })
        };
    }
    quote! {
        $(for (_, field, held) in placed => type _$held = $(annotated(site, &field.node, held))$['\r'])
        $name = $typed_dict($(quoted(name)), {$(for (key, field, held) in placed join (, ) => $(quoted(*key)): $(stated(field, quote!($(format!("_{held}"))))))})
        $(docstring(&summary))
    }
}

// --- [BUILDERS]

fn argument(parameter: &Parameter<'_>) -> String { spelled(if let ParameterKind::Name { part, .. } = parameter.kind { part } else { parameter.key }) }

fn parent(child: Child<'_>) -> python::Tokens { quote!($(quoted(child.builder)), $(quoted(child.field)), $(quoted(format!("{}:{}", child.kind, child.implied)))) }

fn converted(site: Site<'_, '_>, parameter: &Parameter<'_>) -> python::Tokens {
    let given = argument(parameter);
    match site.read.conversion(&parameter.node) {
        None => quote!($given),
        Some(Conversion::Children(child)) => quote!($(value("children"))(identity, $(quoted(child.kind)), $(named(site, child.row, handle(child.row))), $(quoted(child.row)), $given)),
        Some(Conversion::Linked { tag, shape, child }) => quote!($(value("linked"))($given, $(quoted(tag)), $(quoted(shape)), $(quoted(child.row)), ($(parent(child))))),
        Some(Conversion::Sole(child)) => quote!($(value("sole"))($given, $(parent(child)))),
        Some(Conversion::Copied { tag, dropped }) => quote!($(value("without"))($given[$(quoted(tag))], $(quoted(dropped)))),
    }
}

fn body(site: Site<'_, '_>, built: &Builder<'_>, parameters: &[&Parameter<'_>], result: &python::Tokens) -> python::Tokens {
    let form = built.forms.first();
    let groups = |single: bool| quote!({$(for (field, builder, _, _) in form.declarations().filter(|&(.., held)| held == single) join (, ) => $(quoted(builder)): $(quoted(field)))});
    let called = site.module.provider().into_iter().map(str::to_owned).chain([spelled(built.name)]).join(".");
    let composed = form.declarations().next().map(|_| quote!(**$(value("compose"))($(quoted(called)), declarations, $(groups(false)), $(groups(true)))));
    let entries = parameters.iter().map(|parameter| match parameter.kind {
        ParameterKind::Name { .. } => quote!($(quoted(parameter.key)): identity),
        _ => quote!($(quoted(parameter.key)): $(converted(site, parameter))),
    });
    let version = form.parameters.iter().filter(|parameter| matches!(parameter.kind, ParameterKind::Version)).map(|parameter| quote!($(quoted(parameter.key)): $(quoted(site.version))));
    let record = quote!({$(for entry in composed.into_iter().chain(entries).chain(version) join (, ) => $entry)});
    let collections = site.read.collections(form).collect::<Vec<_>>();
    let naming = form.naming().map(|(_, kind, part)| format!("identity = f\"{kind}:{{{}}}\"", spelled(part)));
    let shared = form.shared().map(|(field, kind)| format!("reference=None if {field} is None else f\"{kind}:{{{field}}}\""));
    let stated = [
        built.tag.map(|tag| quote!(tag=$(quoted(tag)))),
        naming.as_ref().filter(|_| form.member.is_none()).map(|_| quote!(reference = identity)).or_else(|| shared.map(|shared| quote!($shared))),
        (!collections.is_empty()).then(|| quote!(collections=($(for field in &collections join ($[' ']) => $(quoted(*field)),)))),
    ];
    quote! {
        $(if let Some(naming) = naming => $naming$['\r'])
        return $(python::import("typing", "cast"))($result, $(value("written"))($(quoted(built.kind())), $record$(for part in stated.into_iter().flatten() => , $part)))
    }
}

fn function(site: Site<'_, '_>, built: &Builder<'_>) -> python::Tokens {
    let called = spelled(built.name);
    let signature = |form: &Form<'_>, parameters: &[&Parameter<'_>], omits: bool| {
        let stated = |parameter: &&Parameter<'_>| match parameter.kind {
            ParameterKind::Name { .. } => quote!($(argument(parameter)): str),
            _ if parameter.required && !omits => quote!($(argument(parameter)): $(accepted(site, built, form, parameter))),
            _ => quote!($(argument(parameter)): $(accepted(site, built, form, parameter)) | None = None),
        };
        let (positional, keywords): (Vec<_>, Vec<_>) = parameters.iter().partition(|parameter| !matches!(parameter.kind, ParameterKind::Option));
        let members = form.declarations().map(|(_, _, shape, _)| named(site, shape, shape.to_owned())).collect::<Vec<_>>();
        let rest = match members.as_slice() {
            [] => keywords.first().map(|_| quote!(*)),
            members => Some(quote!(*declarations: $(for member in members join ($[' ']|$[' ']) => $member))),
        };
        let slash = positional.first().map(|_| quote!(/));
        positional.iter().map(stated).chain(slash).chain(rest).chain(keywords.iter().map(stated)).collect::<Vec<_>>()
    };
    let every = built.forms.iter().flat_map(|form| form.arguments().chain(form.options())).unique_by(|parameter| parameter.key).collect::<Vec<_>>();
    let results = built.forms.iter().map(|form| returned(site, built, form)).unique_by(|tokens| tokens.to_string().unwrap_or_default());
    let result: python::Tokens = quote!($(for result in results join ($[' ']|$[' ']) => $result));
    let overloads = built.forms.iter().filter(|_| built.leading().is_some()).map(|form| {
        let parameters = form.arguments().chain(form.options()).collect::<Vec<_>>();
        quote! {
            @$(python::import("typing", "overload"))
            def $(&called)($(for parameter in signature(form, &parameters, false) join (, ) => $parameter)) -> $(returned(site, built, form)): ...
        }
    });
    quote! {
        $(for overload in overloads => $overload$['\r'])
        def $(&called)($(for parameter in signature(built.forms.first(), &every, built.leading().is_some()) join (, ) => $parameter)) -> $(&result):
            $(docstring(documented(built, &every)))
            $(body(site, built, &every, &result))
    }
}
