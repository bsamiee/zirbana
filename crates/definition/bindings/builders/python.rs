use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use genco::{lang::python, quote, tokens::quoted};
use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use serde_json::json;
use strum::VariantArray;
use zirbana::names::python_identifier;
use zirbana::resource::connection::Interface;
use zirbana::schema::Outputs;

use super::resolution::{Builder, Child, Conversion, Parameter, Record, Type};
use super::{Builders, Module, Named, Syntax, formatted, is_identifier, split_qualified};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Python;

impl Syntax for Python {
    fn header(&self) -> &'static str {
        r#""""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

"#
    }

    fn parameters(&self, builder: &Builder<'_>) -> Vec<String> {
        builder.parameters().map(|parameter| python_identifier(parameter.argument)).chain(builder.parts.first().map(|_| "declarations".to_owned())).collect()
    }

    fn files(&self, module: Module<'_, '_>) -> Vec<(PathBuf, String)> {
        let apart = Module { name: Some("_records"), ..module };
        let named = module.types().collect::<Vec<_>>();
        let values = named.iter().any(|(_, named)| named.is_expression).then_some(["Field", "Setting", "setting"]);
        let (records, types): (Vec<_>, Vec<_>) = named.into_iter().partition_map(|(name, named)| {
            let is_apart = module.name.is_none() && own_record(name, named).is_some();
            if is_apart { Either::Left(definition(apart, name, named)) } else { Either::Right(definition(module, name, named)) }
        });
        let children = module.children().map(|(child, outputs)| {
            let summary = format!("One of the {} of `{}()`, for builders that take one.", child.field, python_identifier(&child.builder));
            class(&child.handle(), &summary, &quote!($(value(module, "Declaration"))), &output_members(module, outputs))
        });
        let builders = module.builders().flat_map(|built| [handle(module, built), (python_identifier(&built.name), builder_function(module, built))]);
        let declared = types.into_iter().chain(children).chain(builders).collect::<Vec<_>>();
        iter::once(file(module, &declared, &records, values.as_slice().as_flattened())).chain((!records.is_empty()).then(|| file(apart, &records, &[], &[]))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn file(module: Module<'_, '_>, declared: &[(String, python::Tokens)], records: &[(String, python::Tokens)], values: &[&'static str]) -> (PathBuf, String) {
    let blank: python::Tokens = quote!($['\n']$("\n"));
    let body: python::Tokens = quote!($(for (_, item) in declared join ($(&blank)) => $item));
    let text = body.to_string().unwrap_or_default();
    let used = |names: &[(&'static str, &str)]| names.iter().filter(|(_, use_site)| text.contains(use_site)).map(|(name, _)| *name).collect::<Vec<_>>();
    let providers = module.schema.modules().into_iter().flatten().filter(|_| module.name.is_none());
    let records = records.iter().map(|(name, _)| name.as_str()).collect();
    let deferred = [
        (module.package, "", iter::chain(providers, used(&[("connections", "\"connections.")])).collect()),
        (module.package, "._records", records),
        (module.package, "._values", values.to_vec()),
        ("typing", "", used(&[("Any", "[Any]"), ("Literal", "Literal["), ("NotRequired", "NotRequired[")])),
        ("string.templatelib", "", used(&[("Template", "| Template")])),
        (module.package, "._lists", used(&[("ListOf", "ListOf[")])),
    ];
    let deferred = deferred.into_iter().filter(|(.., names)| !names.is_empty()).collect::<Vec<_>>();
    let passed = deferred.iter().filter(|(source, ..)| module.name.is_none() && *source == module.package).flat_map(|(.., names)| names).copied();
    let exports = declared.iter().map(|(name, _)| name.as_str()).chain(passed).collect::<BTreeSet<_>>().into_iter().map(|name| quote!($(quoted(name)))).collect::<Vec<python::Tokens>>();
    let source: python::Tokens = quote! {
        $(for (source, path, names) in &deferred join ($['\r']) => lazy from $(*source)$(*path) import $(for name in names join (, ) => $(*name)))

        $(listed(0, &quote!($("__all__ = [")), &exports, "]"))
        $blank
        $body
    };
    (PathBuf::from("python").join(module.package).join(module.name.unwrap_or("__init__")).with_extension("py"), formatted(&source))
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

fn named(module: Module<'_, '_>, name: &str) -> python::Tokens {
    match split_qualified(name) {
        (own, local) if own == module.name => quote!($local),
        (Some(own), local) => quote!($own.$local),
        (None, local) => quote!($(python::import(module.package, local).qualified())),
    }
}

fn value(module: Module<'_, '_>, item: &str) -> python::Import { python::import(format!("{}._values", module.package), item) }

fn own_record<'builders, 'schema>(name: &str, named: Named<'builders, 'schema>) -> Option<&'builders Record<'schema>> { named.value.record().filter(|record| record.name == name) }

// --- [ANNOTATIONS]

fn annotated(module: Module<'_, '_>, value: &Type<'_>) -> python::Tokens {
    match value {
        Type::String | Type::Identifier(_) => quote!(str),
        Type::Integer => quote!(int),
        Type::Number => quote!(float),
        Type::Boolean => quote!(bool),
        Type::Null => quote!(None),
        Type::Literal(word) => quote!(Literal[$(quoted(word))]),
        Type::Definition(name) | Type::Expression { name, .. } => named(module, name),
        Type::Handle(name) => named(module, name),
        Type::Record(record) => named(module, &record.name),
        Type::List { item, .. } => quote!(ListOf[$(annotated(module, item))]),
        Type::Map(item) => quote!($(python::import("collections.abc", "Mapping"))[str, $(annotated(module, item))]),
        Type::Tree { name, value } => {
            let own = &named(module, name);
            quote!($(annotated(module, value)) | float | None | $(python::import("collections.abc", "Mapping"))[str, $own] | ListOf[$own])
        }
        Type::Union(members) => {
            let (words, rest): (Vec<_>, Vec<_>) = members.iter().partition_map(|member| if let Type::Literal(word) = member { Either::Left(word) } else { Either::Right(annotated(module, member)) });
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

fn translate_docstring(schema: &Builders<'_>, doc: &str) -> String {
    let is_name = |word: &str| schema.functions.iter().any(|built| built.name == word || built.qualified(&built.name) == word || built.fields().any(|field| field == word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(schema: &Builders<'_>, built: &Builder<'_>) -> String {
    built.description.map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&python_identifier(&built.name))), |doc| translate_docstring(schema, doc))
}

fn documented(schema: &Builders<'_>, built: &Builder<'_>, parameters: &[&Parameter<'_>]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = translate_docstring(schema, parameter.description?).lines().join("\n        ");
        Some(format!("    {}: {text}", python_identifier(parameter.argument)))
    });
    let described = described.collect::<Vec<_>>();
    iter::once(summary(schema, built)).chain((!described.is_empty()).then(|| format!("Args:\n{}", described.join("\n")))).join("\n\n")
}

// --- [TYPE_DECLARATIONS]

fn definition(module: Module<'_, '_>, name: &str, named: Named<'_, '_>) -> (String, python::Tokens) {
    let local = split_qualified(name).1;
    let text = |doc: Option<&str>| docstring(&translate_docstring(module.schema, doc.unwrap_or_default()));
    let summary = text(named.description);
    let Some(record) = own_record(name, named) else {
        let expression = named.is_expression.then_some(" | Field[Any] | Setting[Any] | Template");
        let alias = quote! {
            type $local = $(annotated(module, named.value))$expression
            $summary
        };
        return (local.to_owned(), alias);
    };
    let typed_dict = python::import("typing", "TypedDict");
    let fields = record.fields.iter().map(|(&key, field)| {
        let annotation = annotated(module, &field.value);
        (key, field, if field.required { annotation } else { quote!(NotRequired[$annotation]) })
    });
    let declared = if !record.fields.is_empty() && record.fields.keys().all(|key| is_identifier(key) && !python_identifier(key).ends_with('_')) {
        quote! {
            class $local($typed_dict):
                $(&summary)
                $(if !summary.is_empty() { $['\n'] })
                $(for (key, field, annotation) in fields join ($['\r']) =>
                    $key: $annotation
                    $(text(field.description))
                )
        }
    } else {
        quote! {
            $local = $typed_dict($(quoted(local)), {
                $(for (key, _, annotation) in fields => $(quoted(key)): $("\"\"\"")$annotation$("\"\"\""),$['\r'])
            })
            $summary
        }
    };
    (local.to_owned(), declared)
}

// --- [HANDLES]

fn class(name: &str, summary: &str, bases: &python::Tokens, members: &python::Tokens) -> (String, python::Tokens) {
    let local = split_qualified(name).1;
    let declared = quote! {
        class $local($bases):
            $(docstring(summary))
            $['\n']
            __slots__ = ()
            $members
    };
    (local.to_owned(), declared)
}

fn output_members(module: Module<'_, '_>, outputs: Option<&Outputs>) -> python::Tokens {
    let field = named(module, "Field");
    quote! {
        $(if let Some(Outputs { segment, fields }) = outputs =>
            _segment = $(quoted(segment))
            $(for (name, encoding) in fields =>
                $['\n']
                @property
                def $(python_identifier(name))(self) -> $(&field)[Literal[$(json!(encoding).to_string())]]:
                    return $(&field)(self, $(quoted(name)))
            )
        )
    }
}

fn child_members(module: Module<'_, '_>, child: &Child<'_>) -> python::Tokens {
    let rows: python::Tokens = quote!($(python::import("collections.abc", "Mapping"))[str, $(named(module, &child.handle()))]);
    quote! {
        _children: $(&rows)
        $['\n']
        @property
        def $(python_identifier(child.field))(self) -> $rows:
            $(docstring(&format!("The {} by name. Without any stated, the only one is `{}`.", child.field, child.implied)))
            return self._children
    }
}

fn handle(module: Module<'_, '_>, built: &Builder<'_>) -> (String, python::Tokens) {
    let declaration = value(module, "Declaration");
    let connection = built.outputs.as_ref().and(built.tag).and_then(|word| Interface::VARIANTS.iter().find(|interface| interface.request_word().as_deref() == Some(word)));
    let bases: python::Tokens = match connection {
        Some(interface) => quote!($(value(module, "ServiceRequest"))[$(quoted(format!("connections.{}", interface.leased())))]),
        None if built.is_expression => quote!($(value(module, "Unresolved")), $declaration),
        None => quote!($declaration),
    };
    let selections = built.rows().map(|(_, rows)| -> python::Tokens {
        quote! {
            $['\n']
            def $(rows.word)[Row: $(value(module, "Declaration"))](self, $(rows.word): Row, /) -> Row:
                $(docstring(&format!("Select a {} by its declaration, to read its outputs elsewhere.", rows.word)))
                return $(value(module, "select"))(self, $(rows.word))
        }
    });
    let members = quote! {
        $(if let Some((child, _)) = built.child() => $(child_members(module, child)))
        $(output_members(module, built.outputs.as_ref()))
        $(for selection in selections => $selection$['\r'])
    };
    class(&built.handle, &summary(module.schema, built), &bases, &members)
}

// --- [BUILDERS]

fn builder_function(module: Module<'_, '_>, built: &Builder<'_>) -> python::Tokens {
    let parameters = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.required)).collect::<Vec<_>>();
    let helper = |item: &str| {
        let import = value(module, item);
        if parameters.iter().any(|parameter| python_identifier(parameter.argument) == item) { import.qualified() } else { import }
    };
    let address = |kind: &str, name: &str| -> python::Tokens { quote!(f$(quoted(format!("{kind}:{{{name}}}")))) };
    let (annotations, fields): (Vec<_>, Vec<_>) = parameters
        .iter()
        .map(|parameter| -> (python::Tokens, python::Tokens) {
            let name = &python_identifier(parameter.argument);
            let given: python::Tokens = match &parameter.conversion {
                Some(Conversion::Address(kind)) => address(kind, name),
                Some(Conversion::Sole(_)) => quote!($(helper("sole"))($name)),
                Some(Conversion::Linked { tag, child, .. }) => quote!($(helper("linked"))($name, $(quoted(*tag)), $(named(module, &child.handle())))),
                Some(Conversion::Copied { dropped, .. }) => quote!($(helper("copied"))($name, ($(for key in dropped join (, ) => $(quoted(*key)))$(if dropped.len() == 1 { , })))),
                Some(Conversion::Tree(_)) => quote!($(helper("Data"))($name)),
                None if parameter.rows.is_some() => quote!($(helper("owned"))($name)),
                Some(Conversion::Children { .. }) | None => quote!($name),
            };
            (quote!($name: $(annotated(module, &parameter.accepted))$(if !parameter.required { $[' ']| None = None })), quote!($(quoted(parameter.key)): $given))
        })
        .unzip();
    let fields = fields.into_iter().chain(built.constants.iter().map(|&key| quote!($(quoted(key)): $(quoted(module.version))))).collect::<Vec<_>>();
    let rest = match built.parts.as_slice() {
        [] => built.options.first().map(|_| quote!(*)),
        parts => Some(quote!(*declarations: $(for part in parts join ($[' ']|$[' ']) => $(annotated(module, &part.handle))))),
    };
    let (arguments, options) = annotations.split_at(built.arguments.len());
    let slash = arguments.first().map(|_| quote!(/));
    let signature = arguments.iter().cloned().chain(slash).chain(rest).chain(options.iter().cloned()).collect::<Vec<_>>();
    let (one, many): (Vec<_>, Vec<_>) = built.parts.iter().partition_map(|part| {
        let row: python::Tokens = quote!($(annotated(module, &part.handle)): $(quoted(part.field)));
        if part.is_single { Either::Left(row) } else { Either::Right(row) }
    });
    let kinds = |word: &str, rows: &[python::Tokens]| rows.first().map(|_| listed(8, &quote!($word=$("{")), rows, "}"));
    let handle = split_qualified(&built.handle).1;
    let given = [
        Some(quote!($handle)),
        Some(listed(8, &quote!($("{")), &fields, "}")),
        built.parts.first().map(|_| quote!(declarations)),
        kinds("one", &one),
        kinds("many", &many),
        built.tag.map(|tag| quote!(tag=$(quoted(tag)))),
        built.shared.map(|(key, kind)| quote!(reference=None if $(python_identifier(key)) is None else $(address(kind, &python_identifier(key))))),
        built.child().map(
            |(child, _)| quote!(children=$(helper("Children"))(field=$(quoted(child.field)), kind=$(quoted(child.kind)), implied=$(quoted(child.implied)), made=$(named(module, &child.handle())))),
        ),
    ];
    let given = given.into_iter().flatten().collect::<Vec<python::Tokens>>();
    quote! {
        $(listed(0, &quote!(def $(python_identifier(&built.name))$("(")), &signature, &format!(") -> {handle}:")))
            $(docstring(&documented(module.schema, built, &parameters)))
            $(listed(4, &quote!(return $(helper("build"))$("(")), &given, ")"))
    }
}
