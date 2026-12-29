use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use genco::{lang::python, quote, tokens::quoted};
use heck::ToUpperCamelCase;
use itertools::{Either, Itertools};
use zirbana::{names::python_identifier, schema::Annotation};

use crate::bindings::{Bindings, Builder, Conversion, Language, Parameter, ProgramInput, RenderContext, formatted, is_identifier, split_qualified};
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

// --- [FILES]

fn files(context: RenderContext<'_, '_>) -> Vec<(PathBuf, String)> {
    let apart = RenderContext { module: Some("_records"), ..context };
    let defined = definitions(context.bindings).into_iter().filter(|(name, _)| split_qualified(name).0 == context.module);
    let (records, types): (Vec<_>, Vec<_>) = defined.partition_map(|(name, node)| {
        let is_apart = context.module.is_none() && node.name.as_ref() == Some(&name);
        if is_apart { Either::Left(definition(apart, &name, &node)) } else { Either::Right(definition(context, &name, &node)) }
    });
    let handles = context.children().map(|child| class(context, &child.handle, &format!("One of the {} of `{}()`, for builders that take one.", child.field, python_identifier(&child.builder)), None));
    let builders = context.builders().flat_map(|built| {
        [class(context, &declaration_class_name(context, built), &summary(context.bindings, built), Some(built)), (python_identifier(&built.name), builder_function(context, built))]
    });
    let declared = types.into_iter().chain(handles).chain(builders).collect::<Vec<_>>();
    iter::once(module(context, &declared, &records)).chain((!records.is_empty()).then(|| module(apart, &records, &[]))).collect()
}

fn module(context: RenderContext<'_, '_>, declared: &[(String, python::Tokens)], records: &[(String, python::Tokens)]) -> (PathBuf, String) {
    let blank: python::Tokens = quote!($['\n']$("\n"));
    let body: python::Tokens = quote!($(for (_, item) in declared join ($(&blank)) => $item));
    let text = body.to_string().unwrap_or_default();
    let subscripted = |names: &[&'static str]| names.iter().copied().filter(|name| text.contains(&format!("{name}["))).collect::<Vec<_>>();
    let providers = context.bindings.modules().into_iter().flatten().filter(|_| context.module.is_none()).collect();
    let records = records.iter().map(|(name, _)| name.as_str()).collect();
    let deferred =
        [(context.package, "", providers), (context.package, "._records", records), ("typing", "", subscripted(&["Literal", "NotRequired"])), (context.package, "._lists", subscripted(&["ListOf"]))];
    let deferred = deferred.into_iter().filter(|(.., names)| !names.is_empty()).collect::<Vec<_>>();
    let passed = deferred.iter().filter(|(source, ..)| context.module.is_none() && *source != "typing").flat_map(|(.., names)| names).copied();
    let exports = declared.iter().map(|(name, _)| name.as_str()).chain(passed).collect::<BTreeSet<_>>().into_iter().map(|name| quote!($(quoted(name)))).collect::<Vec<python::Tokens>>();
    let source: python::Tokens = quote! {
        $(for (source, module, names) in &deferred join ($['\r']) => lazy from $(*source)$(*module) import $(for name in names join (, ) => $(*name)))

        $(listed(0, &quote!($("__all__ = [")), &exports, "]"))
        $blank
        $body
    };
    (PathBuf::from("python").join(context.package).join(context.module.unwrap_or("__init__")).with_extension("py"), formatted(&source))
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

fn declaration_class_name(context: RenderContext<'_, '_>, built: &Builder<'_>) -> String {
    let local = built.name.to_upper_camel_case();
    let name = built.qualified(&local);
    let is_reserved = ["False", "None", "True"].contains(&local.as_str()) || !local.starts_with(char::is_alphabetic);
    let is_taken = is_reserved || context.bindings.definitions.get(name.as_str()).is_some_and(|node| node.schema_type.record().is_none());
    built.node.name.as_ref().filter(|_| is_taken).map_or(name, |variant| built.qualified(split_qualified(variant).1))
}

fn named(context: RenderContext<'_, '_>, name: &str) -> python::Tokens {
    match split_qualified(name) {
        (module, local) if module == context.module => quote!($local),
        (Some(module), local) => quote!($module.$local),
        (None, local) => quote!($(python::import(context.package, local).qualified())),
    }
}

fn value(context: RenderContext<'_, '_>, item: &str) -> python::Import { python::import(format!("{}._values", context.package), item) }

// --- [ANNOTATIONS]

fn annotated(context: RenderContext<'_, '_>, typed: &SchemaNode<'_>) -> python::Tokens {
    match &typed.schema_type {
        _ if let Some(built) = context.bindings.builder_for_return_type(typed) => named(context, &declaration_class_name(context, built)),
        SchemaType::String | SchemaType::Identifier(_) => quote!(str),
        SchemaType::Integer => quote!(int),
        SchemaType::Number => quote!(float),
        SchemaType::Boolean => quote!(bool),
        SchemaType::Literal(word) => quote!(Literal[$(quoted(*word))]),
        SchemaType::Reference(name) => named(context, name),
        SchemaType::Handle(name) => named(context, name),
        SchemaType::Record(_) => quote!($(typed.name.as_ref().map(|name| named(context, name)))),
        SchemaType::List { item, .. } => quote!(ListOf[$(annotated(context, item))]),
        SchemaType::Map(item) => quote!($(python::import("collections.abc", "Mapping"))[str, $(annotated(context, item))]),
        SchemaType::Union(members) => {
            let (words, rest): (Vec<_>, Vec<_>) =
                members.iter().partition_map(|member| if let SchemaType::Literal(word) = member.schema_type { Either::Left(word) } else { Either::Right(annotated(context, member)) });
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

fn translate_docstring(bindings: &Bindings<'_>, doc: &str) -> String {
    let is_name = |word: &str| bindings.builders.iter().any(|built| built.name == word || built.qualified(&built.name) == word || built.fields.contains(&word));
    let translated = |word: &str| match word {
        "true" | "false" => word.to_upper_camel_case(),
        _ if is_name(word) => word.split('.').map(python_identifier).join("."),
        _ => word.to_owned(),
    };
    doc.split('`').zip([false, true].into_iter().cycle()).map(|(part, is_code)| if is_code { translated(part) } else { part.to_owned() }).join("`")
}

fn summary(bindings: &Bindings<'_>, built: &Builder<'_>) -> String {
    built.node.description.map_or_else(|| format!("Declaration that `{}()` makes.", built.qualified(&python_identifier(&built.name))), |doc| translate_docstring(bindings, doc))
}

fn documented(bindings: &Bindings<'_>, built: &Builder<'_>, parameters: &[&Parameter<'_>]) -> String {
    let described = parameters.iter().filter_map(|parameter| {
        let text = translate_docstring(bindings, parameter.node.description?).lines().join("\n        ");
        Some(format!("    {}: {text}", python_identifier(parameter.argument)))
    });
    let described = described.collect::<Vec<_>>();
    iter::once(summary(bindings, built)).chain((!described.is_empty()).then(|| format!("Args:\n{}", described.join("\n")))).join("\n\n")
}

// --- [TYPE_DECLARATIONS]

fn definitions<'description>(bindings: &Bindings<'description>) -> BTreeMap<String, SchemaNode<'description>> {
    let mut pending = bindings.builders.iter().flat_map(|built| built.parameters().map(|parameter| bindings.bind_parameter(built, parameter).0)).collect::<Vec<_>>();
    let mut declared = BTreeMap::new();
    while let Some(node) = pending.pop() {
        if bindings.builder_for_return_type(&node).is_none() {
            let whole = node.schema_type.reference().and_then(|name| bindings.resolve_definition(name)).unwrap_or_else(|| node.clone());
            let is_new = node.schema_type.reference().map(str::to_owned).or(node.name).is_none_or(|name| declared.insert(name, whole.clone()).is_none());
            if is_new && bindings.builder_for_return_type(&whole).is_none() {
                pending.extend(whole.children().chain(whole.schema_type.reference().map(|_| &whole)).cloned());
            }
        }
    }
    declared
}

fn definition(context: RenderContext<'_, '_>, name: &str, node: &SchemaNode<'_>) -> (String, python::Tokens) {
    let local = split_qualified(name).1;
    let text = |doc: Option<&str>| docstring(&translate_docstring(context.bindings, doc.unwrap_or_default()));
    let declared = if let Some(fields) = node.schema_type.record().filter(|_| node.name.as_deref() == Some(name)) {
        let (summary, typed_dict) = (text(node.description), python::import("typing", "TypedDict"));
        let stated = |field: &SchemaNode<'_>| -> python::Tokens { quote!($(if field.required { $(annotated(context, field)) } else { NotRequired[$(annotated(context, field))] })) };
        if !fields.is_empty() && fields.keys().all(|key| is_identifier(key) && !python_identifier(key).ends_with('_')) {
            quote! {
                class $local($typed_dict):
                    $(&summary)
                    $(if !summary.is_empty() { $['\n'] })
                    $(for (key, field) in fields join ($['\r']) =>
                        $(*key): $(stated(field))
                        $(text(field.description))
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
        let program = context.bindings.program(name).is_some();
        let body = if program {
            let members = node.union_members().iter().map(|member| -> python::Tokens {
                let scoped = context.bindings.builder_for_return_type(member).and_then(|built| built.program_input);
                quote!($(annotated(context, member))$(if scoped.is_some() { [Owner] }))
            });
            quote!($(for member in members join ($[' ']|$[' ']) => $member))
        } else {
            annotated(context, node)
        };
        quote! {
            type $local$(if program { [Owner: App | None = App | None] }) = $body
            $(text(context.bindings.definitions.get(name).and_then(|shape| shape.description)))
        }
    };
    (local.to_owned(), declared)
}

// --- [BUILDERS]

fn class(context: RenderContext<'_, '_>, name: &str, summary: &str, builder: Option<&Builder<'_>>) -> (String, python::Tokens) {
    let local = split_qualified(name).1;
    let scope = builder.and_then(|built| built.program_input);
    let children = builder.and_then(Builder::child).map(|child| -> python::Tokens {
        let rows: python::Tokens = quote!($(python::import("collections.abc", "Mapping"))[str, $(named(context, &child.handle))]);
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
        class $local$(if scope.is_some() { [Owner: App | None = App | None] })($(value(context, "Declaration"))):
            $(docstring(summary))
            $['\n']
            __slots__ = ()
            $children
    };
    (local.to_owned(), declared)
}

fn builder_function<'description>(context: RenderContext<'_, 'description>, built: &Builder<'description>) -> python::Tokens {
    let bindings = context.bindings;
    let children = built.child();
    let parameters = built.arguments.iter().chain(built.options.iter().sorted_by_key(|parameter| !parameter.node.required)).collect::<Vec<_>>();
    let helper = |item: &str| {
        let import = value(context, item);
        if parameters.iter().any(|parameter| python_identifier(parameter.argument) == item) { import.qualified() } else { import }
    };
    let address = |kind: &str, name: &str| -> python::Tokens { quote!(f$(quoted(format!("{kind}:{{{name}}}")))) };
    let (annotations, fields): (Vec<_>, Vec<_>) = parameters
        .iter()
        .map(|parameter| -> (python::Tokens, python::Tokens) {
            let (name, (accepted, conversion)) = (&python_identifier(parameter.argument), bindings.bind_parameter(built, parameter));
            let given: python::Tokens = match (&parameter.node.annotation, conversion) {
                (Some(Annotation::Kind { word, .. }), _) => address(word, name),
                (_, Some(Conversion::Sole(_))) => quote!($(helper("sole"))($name)),
                (_, Some(Conversion::Linked { tag, child, .. })) => quote!($(helper("linked"))($name, $(quoted(tag)), $(named(context, &child.handle)))),
                (_, Some(Conversion::Copied { dropped, .. })) => {
                    quote!($(helper("copied"))($name, ($(for key in &dropped join (, ) => $(quoted(*key)))$(if dropped.len() == 1 { , }))))
                }
                (_, Some(Conversion::Children(_)) | None) => quote!($name),
            };
            let annotation = match bindings.environment(&accepted) {
                Some(program) if children.is_none() => quote!($(python::import("collections.abc", "Mapping"))[str, $program[App]]),
                _ => annotated(context, &accepted),
            };
            (quote!($name: $annotation$(if !parameter.node.required { $[' ']| None = None })), quote!($(quoted(parameter.key)): $given))
        })
        .unzip();
    let fields = fields.into_iter().chain(built.constants.iter().map(|parameter| quote!($(quoted(parameter.key)): $(quoted(context.version))))).collect::<Vec<_>>();
    let members = built.declarations.iter().map(|&(field, shape, single)| (annotated(context, &SchemaNode::new(SchemaType::Reference(shape))), field, single)).collect::<Vec<_>>();
    let rest = match members.as_slice() {
        [] => built.options.first().map(|_| quote!(*)),
        members => Some(quote!(*declarations: $(for (member, ..) in members join ($[' ']|$[' ']) => $member))),
    };
    let (arguments, options) = annotations.split_at(built.arguments.len());
    let slash = arguments.first().map(|_| quote!(/));
    let signature = arguments.iter().cloned().chain(slash).chain(rest).chain(options.iter().cloned()).collect::<Vec<_>>();
    let kinds = |word: &str, wanted: bool| {
        let rows = members.iter().filter(|(.., single)| *single == wanted).map(|(member, field, _)| quote!($member: $(quoted(*field)))).collect::<Vec<python::Tokens>>();
        (!rows.is_empty()).then(|| listed(8, &quote!($word=$("{")), &rows, "}"))
    };
    let class_name = declaration_class_name(context, built);
    let result = split_qualified(&class_name).1;
    let given = [
        Some(quote!($result)),
        Some(listed(8, &quote!($("{")), &fields, "}")),
        members.first().map(|_| quote!(declarations)),
        kinds("one", true),
        kinds("many", false),
        built.tag.map(|tag| quote!(tag=$(quoted(tag)))),
        built.reference_name().map(|(key, kind)| quote!(reference=None if $(python_identifier(key)) is None else $(address(kind, &python_identifier(key))))),
        children.map(|child| quote!(children=$(helper("Children"))(field=$(quoted(child.field)), kind=$(quoted(child.kind)), implied=$(quoted(child.implied)), made=$(named(context, &child.handle))))),
    ];
    let given = given.into_iter().flatten().collect::<Vec<python::Tokens>>();
    let function = python_identifier(&built.name);
    let declaration = listed(0, &quote!(def $(&function)$("(")), &signature, &format!(") -> {result}:"));
    let overloads = built.program_input.map(|input| -> python::Tokens {
        let overload = python::import("typing", "overload");
        let supplied: python::Tokens = match input {
            ProgramInput::Parts(key) => quote!($(python_identifier(key)): ListOf[$(built.definition)[App]], /),
            ProgramInput::Owner(key) => quote!($(for argument in arguments => $argument, ) /, *, $(python_identifier(key)): App),
        };
        quote! {
            @$(&overload)
            def $function($supplied) -> $result[App]: ...
            @$overload
            $(&declaration) ...
        }
    });
    quote! {
        $(if let Some(overloads) = overloads => $overloads$['\r'])
        $declaration
            $(docstring(&documented(bindings, built, &parameters)))
            $(listed(4, &quote!(return $(helper("build"))$("(")), &given, ")"))
    }
}
