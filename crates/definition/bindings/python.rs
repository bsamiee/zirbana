use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use zirbana::names::python_identifier;
use zirbana::schema::Annotation;

use crate::builders::{Bindings, Builder, Child, Conversion, Language, Parameter, Site, formatted, homed, is_identifier};
use crate::schema::{SchemaNode, SchemaType};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Language {
    pub const PYTHON: Self = Self {
        header: r#""""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

"#,
        name: "Python",
        identifier: python_identifier,
        options: None,
        files,
    };
}

// --- [MODULES]

fn files(site: Site<'_, '_>) -> Vec<(PathBuf, String)> {
    let apart = Site { module: Some("_records"), ..site };
    let defined = definitions(site.read).into_iter().filter(|(name, _)| homed(name).0 == site.module);
    let (records, types): (Vec<_>, Vec<_>) = defined.partition_map(|(name, node)| {
        let is_apart = site.module.is_none() && node.name.as_ref() == Some(&name);
        if is_apart { Either::Left(definition(apart, &name, &node)) } else { Either::Right(definition(site, &name, &node)) }
    });
    let handles = site.children().map(|child| class(site, &child.handle, &format!("One of the {} of `{}()`, for builders that take one.", child.field, python_identifier(&child.builder)), None));
    let builders = site.builders().flat_map(|built| [class(site, &made(site, built), &summary(site.read, built), built.child()), (python_identifier(&built.name), function(site, built))]);
    let declared = types.into_iter().chain(handles).chain(builders).collect::<Vec<_>>();
    iter::once(module(site, &declared, &records)).chain((!records.is_empty()).then(|| module(apart, &records, &[]))).collect()
}

fn module(site: Site<'_, '_>, declared: &[(String, python::Tokens)], records: &[(String, python::Tokens)]) -> (PathBuf, String) {
    let blank: python::Tokens = quote!($['\n']$("\n"));
    let body: python::Tokens = quote!($(for (_, item) in declared join ($(&blank)) => $item));
    let text = body.to_string().unwrap_or_default();
    let subscripted = |names: &[&'static str]| names.iter().copied().filter(|name| text.contains(&format!("{name}["))).collect::<Vec<_>>();
    let providers = site.read.modules().into_iter().flatten().filter(|_| site.module.is_none()).collect();
    let records = records.iter().map(|(name, _)| name.as_str()).collect();
    let deferred = [(site.package, "", providers), (site.package, "._records", records), ("typing", "", subscripted(&["Literal", "NotRequired"])), (site.package, "._lists", subscripted(&["ListOf"]))];
    let deferred = deferred.into_iter().filter(|(.., names)| !names.is_empty()).collect::<Vec<_>>();
    let passed = deferred.iter().filter(|(source, ..)| site.module.is_none() && *source != "typing").flat_map(|(.., names)| names).copied();
    let exports = declared.iter().map(|(name, _)| name.as_str()).chain(passed).collect::<BTreeSet<_>>().into_iter().map(|name| quote!($(quoted(name)))).collect::<Vec<python::Tokens>>();
    let source: python::Tokens = quote! {
        $(for (source, module, names) in &deferred join ($['\r']) => lazy from $(*source)$(*module) import $(for name in names join (, ) => $(*name)))

        $(listed(0, &quote!($("__all__ = [")), &exports, "]"))
        $blank
        $body
    };
    (PathBuf::from("python").join(site.package).join(site.module.unwrap_or("__init__")).with_extension("py"), formatted(&source))
}

fn listed(column: usize, open: &python::Tokens, items: &[python::Tokens], close: &str) -> python::Tokens {
    let line: python::Tokens = quote!($open$(for item in items join (, ) => $item)$close);
    if line.to_string().is_ok_and(|text| column + text.len() < 120) {
        line
    } else {
        quote! {
            $open
                $(for item in items join ($['\r']) => $item,)
            $close
        }
    }
}

// --- [NAMES]

fn made<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> String {
    let local = built.name.to_upper_camel_case();
    let name = built.qualified(&local);
    let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
    let is_taken = is_reserved || site.read.shapes.get(name.as_str()).is_some_and(|node| node.shape.record().is_none());
    built.node.name.as_ref().filter(|_| is_taken).map_or(name, |variant| built.qualified(homed(variant).1))
}

fn named(site: Site<'_, '_>, name: &str) -> python::Tokens {
    match homed(name) {
        (module, local) if module == site.module => quote!($local),
        (Some(module), local) => quote!($module.$local),
        (None, local) => quote!($(python::import(site.package, local).qualified())),
    }
}

fn value(site: Site<'_, '_>, item: &str) -> python::Import { python::import(format!("{}._values", site.package), item) }

// --- [ANNOTATIONS]

fn annotated(site: Site<'_, '_>, typed: &SchemaNode<'_>) -> python::Tokens {
    match &typed.shape {
        _ if let Some(built) = site.read.maker(typed) => named(site, &made(site, built)),
        SchemaType::String | SchemaType::Identifier(_) => quote!(str),
        SchemaType::Integer => quote!(int),
        SchemaType::Number => quote!(float),
        SchemaType::Boolean => quote!(bool),
        SchemaType::Word(word) => quote!(Literal[$(quoted(*word))]),
        SchemaType::Named(name) => named(site, name),
        SchemaType::Handle(name) => named(site, name),
        SchemaType::Record(_) => quote!($(typed.name.as_ref().map(|name| named(site, name)))),
        SchemaType::List { item, .. } => quote!(ListOf[$(annotated(site, item))]),
        SchemaType::Map(item) => quote!($(python::import("collections.abc", "Mapping"))[str, $(annotated(site, item))]),
        SchemaType::Union(members) => {
            let (words, rest): (Vec<_>, Vec<_>) =
                members.iter().partition_map(|member| if let SchemaType::Word(word) = member.shape { Either::Left(word) } else { Either::Right(annotated(site, member)) });
            let words = (!words.is_empty()).then(|| -> python::Tokens { quote!(Literal[$(for word in words join (, ) => $(quoted(word)))]) });
            quote!($(for member in words.into_iter().chain(rest) join ($[' ']|$[' ']) => $member))
        }
    }
}

// --- [DOCSTRINGS]

fn docstring(text: &str) -> python::Tokens {
    match &*text.lines().map(|line| line.trim_end().replace('\\', "\\\\").replace('"', "\\\"")).collect::<Vec<_>>() {
        [] => python::Tokens::new(),
        [line] => quote!($("\"\"\"")$line$("\"\"\"")),
        [first, rest @ ..] => quote! {
            $("\"\"\"")$first$(for line in rest => $(if line.is_empty() { $['\n'] } else { $['\r']$line }))
            $("\"\"\"")
        },
    }
}

fn prose(read: &Bindings<'_>, doc: &str) -> String {
    let is_name = |word: &str| read.builders.iter().any(|built| built.name == word || built.qualified(&built.name) == word || built.fields.contains(&word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(read: &Bindings<'_>, built: &Builder<'_>) -> String {
    built.node.doc.map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&python_identifier(&built.name))), |doc| prose(read, doc))
}

fn documented(read: &Bindings<'_>, built: &Builder<'_>, parameters: &[&Parameter<'_>]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = prose(read, parameter.node.doc?).lines().join("\n        ");
        Some(format!("    {}: {text}", python_identifier(parameter.argument)))
    });
    let described = described.collect::<Vec<_>>();
    iter::once(summary(read, built)).chain((!described.is_empty()).then(|| format!("Args:\n{}", described.join("\n")))).join("\n\n")
}

// --- [TYPES]

fn definitions<'description>(read: &Bindings<'description>) -> BTreeMap<String, SchemaNode<'description>> {
    let mut pending = read.builders.iter().flat_map(|built| built.parameters().map(|parameter| read.accepted(built, parameter).0)).collect::<Vec<_>>();
    let mut declared = BTreeMap::new();
    while let Some(node) = pending.pop() {
        if read.maker(&node).is_none() {
            let whole = node.shape.named().and_then(|name| read.expanded(name)).unwrap_or_else(|| node.clone());
            let is_new = node.shape.named().map(str::to_owned).or(node.name).is_none_or(|name| declared.insert(name, whole.clone()).is_none());
            let within = whole.children().into_iter().chain(whole.shape.named().map(|_| &whole));
            pending.extend(within.filter(|_| is_new && read.maker(&whole).is_none()).cloned());
        }
    }
    declared
}

fn definition(site: Site<'_, '_>, name: &str, node: &SchemaNode<'_>) -> (String, python::Tokens) {
    let local = homed(name).1;
    let text = |doc: Option<&str>| docstring(&prose(site.read, doc.unwrap_or_default()));
    let declared = if let Some(fields) = node.shape.record().filter(|_| node.name.as_deref() == Some(name)) {
        let (summary, typed_dict) = (text(node.doc), python::import("typing", "TypedDict"));
        let stated = |field: &SchemaNode<'_>| -> python::Tokens { quote!($(if field.required { $(annotated(site, field)) } else { NotRequired[$(annotated(site, field))] })) };
        if !fields.is_empty() && fields.keys().all(|key| is_identifier(key) && !python_identifier(key).ends_with('_')) {
            quote! {
                class $local($typed_dict):
                    $(&summary)
                    $(if !summary.is_empty() { $['\n'] })
                    $(for (key, field) in fields join ($['\r']) =>
                        $(*key): $(stated(field))
                        $(text(field.doc))
                    )
            }
        } else {
            quote! {
                $local = $typed_dict($(quoted(local)), {
                    $(for (key, field) in fields => $(quoted(*key)): $("\"\"\"")$(stated(field))$("\"\"\""),$['\r'])
                })
                $summary
            }
        }
    } else {
        quote! {
            type $local = $(annotated(site, node))
            $(text(site.read.shapes.get(name).and_then(|shape| shape.doc)))
        }
    };
    (local.to_owned(), declared)
}

// --- [BUILDERS]

fn class(site: Site<'_, '_>, name: &str, summary: &str, child: Option<Child<'_>>) -> (String, python::Tokens) {
    let local = homed(name).1;
    let children = child.map(|child| -> python::Tokens {
        let rows: python::Tokens = quote!($(python::import("collections.abc", "Mapping"))[str, $(named(site, &child.handle))]);
        quote! {
            _children: $(&rows)
            $['\n']
            @property
            def $(python_identifier(child.field))(self) -> $rows:
                $(docstring(&format!("The {} by name. Without any stated, the only one is `{}`.", child.field, child.implied)))
                return self._children
        }
    });
    let declared = quote! {
        class $local($(value(site, "Declaration"))):
            $(docstring(summary))
            $['\n']
            __slots__ = ()
            $children
    };
    (local.to_owned(), declared)
}

fn function<'description>(site: Site<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    let read = site.read;
    let every = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.node.required)).collect::<Vec<_>>();
    let helper = |item: &str| {
        let import = value(site, item);
        if every.iter().any(|parameter| python_identifier(parameter.argument) == item) { import.qualified() } else { import }
    };
    let address = |kind: &str, name: &str| -> python::Tokens { quote!(f$(quoted(format!("{kind}:{{{name}}}")))) };
    let (stated, fields): (Vec<_>, Vec<_>) = every
        .iter()
        .map(|parameter| -> (python::Tokens, python::Tokens) {
            let (name, (accepted, conversion)) = (&python_identifier(parameter.argument), read.accepted(built, parameter));
            let given: python::Tokens = match (&parameter.node.role, conversion) {
                (Some(Annotation::Kind { word, .. }), _) => address(word, name),
                (_, Some(Conversion::Sole(_))) => quote!($(helper("sole"))($name)),
                (_, Some(Conversion::Linked { tag, child, .. })) => quote!($(helper("linked"))($name, $(quoted(tag)), $(named(site, &child.handle)))),
                (_, Some(Conversion::Copied { dropped, .. })) => {
                    quote!($(helper("copied"))($name, ($(for key in &dropped join (, ) => $(quoted(*key)))$(if dropped.len() == 1 { , }))))
                }
                (_, Some(Conversion::Children(_)) | None) => quote!($name),
            };
            (quote!($name: $(annotated(site, &accepted))$(if !parameter.node.required { $[' ']| None = None })), quote!($(quoted(parameter.key)): $given))
        })
        .unzip();
    let fields = fields.into_iter().chain(built.constants.iter().map(|parameter| quote!($(quoted(parameter.key)): $(quoted(site.version))))).collect::<Vec<_>>();
    let members = built.declarations.iter().map(|&(field, shape, single)| (annotated(site, &SchemaNode::bare(SchemaType::Named(shape))), field, single)).collect::<Vec<_>>();
    let rest = match members.as_slice() {
        [] => built.options.first().map(|_| quote!(*)),
        members => Some(quote!(*declarations: $(for (member, ..) in members join ($[' ']|$[' ']) => $member))),
    };
    let (arguments, options) = stated.split_at(built.arguments.len());
    let slash = arguments.first().map(|_| quote!(/));
    let parameters = arguments.iter().cloned().chain(slash).chain(rest).chain(options.iter().cloned()).collect::<Vec<_>>();
    let kinds = |word: &str, wanted: bool| {
        let rows = members.iter().filter(|(.., single)| *single == wanted).map(|(member, field, _)| quote!($member: $(quoted(*field)))).collect::<Vec<python::Tokens>>();
        (!rows.is_empty()).then(|| listed(8, &quote!($word=$("{")), &rows, "}"))
    };
    let made = made(site, built);
    let result = homed(&made).1;
    let given = [
        Some(quote!($result)),
        Some(listed(8, &quote!($("{")), &fields, "}")),
        members.first().map(|_| quote!(declarations)),
        kinds("one", true),
        kinds("many", false),
        built.tag.map(|tag| quote!(tag=$(quoted(tag)))),
        built.shared().map(|(key, kind)| quote!(reference=None if $(python_identifier(key)) is None else $(address(kind, &python_identifier(key))))),
        built
            .child()
            .map(|child| quote!(children=$(helper("Children"))(field=$(quoted(child.field)), kind=$(quoted(child.kind)), implied=$(quoted(child.implied)), made=$(named(site, &child.handle))))),
    ];
    let given = given.into_iter().flatten().collect::<Vec<python::Tokens>>();
    quote! {
        $(listed(0, &quote!(def $(python_identifier(&built.name))$("(")), &parameters, &format!(") -> {result}:")))
            $(docstring(&documented(read, built, &every)))
            $(listed(4, &quote!(return $(helper("build"))$("(")), &given, ")"))
    }
}
