use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::resource::connection::Interface;

use crate::messages::{Body, Definition, Type};
use crate::variables::{Entry, Scalar, Typed, Variables, WHOLE, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn camel(name: &impl ToString) -> String { AsLowerCamelCase(name.to_string()).to_string() }

fn form(typed: Typed) -> js::Tokens {
    match typed {
        Typed::Value(encoding) => quote!($(quoted(camel(&encoding)))),
        Typed::Record(interface) => quote!($(camel(&interface))Fields),
    }
}

fn held(entry: &Entry<'_>) -> String {
    match (entry.typed, &entry.message) {
        (Typed::Record(interface), Some(message)) => {
            let carried: &[_] = match interface {
                Interface::Queue => &["QueueProducer", "QueueReceiver"],
                Interface::QueueSender => &["QueueProducer"],
                Interface::QueueReceiver => &["QueueReceiver"],
                _ => &["Stream"],
            };
            let message = annotated(message);
            format!("{interface} & {}", carried.iter().format_with(" & ", |name, write| write(&format_args!("jobs.{name}<{message}>"))))
        }
        (typed, _) => typed.name(|scalar| scalar.node),
    }
}

fn annotated(typed: &Type<'_>) -> String {
    match typed {
        Type::Scalar(encoding) => Scalar::from(*encoding).node.to_owned(),
        Type::Number => "number".to_owned(),
        Type::Null => "null".to_owned(),
        Type::Constant(values) => values.iter().map(|value| json!(value)).join(" | "),
        Type::List(item) => format!("ReadonlyArray<{}>", annotated(item)),
        Type::Union(members) => members.iter().map(annotated).join(" | "),
        Type::Record(name) | Type::Alias { name, .. } => name.clone(),
    }
}

fn definition(Definition { name, description, body }: &Definition<'_>) -> js::Tokens {
    let comment = |text: &Option<String>| text.as_ref().map(|text| format!("/** {} */", text.replace("*/", r"*\/")));
    let target: js::Tokens = match body {
        Body::Alias(target) => quote!($(annotated(target))),
        Body::Record(fields) => quote!({
            $(for field in fields =>
                $(comment(&field.description))
                readonly $(if field.is_identifier() { $(field.key) } else { $(Value::from(field.key).to_string()) })$(if !field.is_required { ? }): $(annotated(&field.typed));
                $['\r']
            )
        }),
    };
    quote! {
        $(comment(description))
        export type $name = $target;
    }
}

pub(crate) fn render(app: &App, typed: bool, queries: Option<js::Tokens>) -> String {
    let variables = &Variables::new(app, str::to_owned);
    let Variables { browser, entries, records, definitions, .. } = variables;
    let constant = if typed { " as const" } else { "" };
    let of = |annotation: &str| typed.then(|| format!(": {annotation}"));
    let values = &quote!(values$(of("Values"))$(if !browser { $[' ']= process.env }));
    let reading = include_str!("typescript/reading.ts").trim_end();
    let untyped = reading.split_once(": Decode = ").filter(|_| !typed).map(|(_, code)| format!("const decode = {}", code.replace(": Read", "")));
    let tokens: js::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        $(static_literal("/* eslint-disable */"))$['\n']
        $(if typed && queries.is_some() => import type postgres from "postgres";$['\n'])
        $(if typed && !definitions.is_empty() => import type * as jobs from "zirbana/jobs";$['\n'])
        $(for record in records =>
            $(format!("/** {} */", record.interface.description()))
            $(if typed => export type $(record.interface.to_string()) = Parsed<typeof $(form(Typed::Record(record.interface)))>;$['\n'])
            const $(form(Typed::Record(record.interface))) = {
                $(for (property, encoding, doc) in record.fields() =>
                    $(doc.map(|doc| format!("/** {doc} */")))
                    $(camel(&property)): [$(quoted(property.to_string())), $(form(Typed::Value(encoding)))],
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() => role: $(quoted(role)),)
            }$constant;$['\n']
        )
        $(for message in definitions.iter().filter(|_| typed) => $(definition(message))$['\n'])
        $(if typed =>
            $(format!("/** {} */", variables.description()))
            export type Resources = {
                $(for entry in entries => readonly $(&entry.name): $(held(entry));$['\r'])
            };$['\n']
        )
        const entries = {
            $(for entry in entries => $(&entry.name): [$(quoted(entry.variable.as_ref())), $(form(entry.typed))],$['\r'])
        }$constant;$['\n']
        $(format!("/** {WHOLE} */"))
        export const resources = ($values)$(of("Resources")) => read($(quoted(variables.app)), values, ["", entries]);$['\n']
        $(if *browser =>
            export const loadResources = async (url$(of("string")) = "/zirbana.json", init$(if typed { ?: RequestInit }))$(of("Promise<Resources>")) => {
                const response = await fetch(url, init);
                if (!response.ok) throw new Error("Could not load " + url + ": " + response.status);
                const values$(of("unknown")) = await response.json();
                if (!(values instanceof Object && Object.values(values).every((value) => typeof value === "string"))) {
                    throw new TypeError("Expected a resource object with string values from " + url);
                }
                return resources(values$(if typed { $[' ']as Values }));
            };$['\n']
        )
        $(for entry in entries =>
            export const get$(AsUpperCamelCase(&entry.name).to_string()) = ($values)$(of(&held(entry))) => read($(quoted(variables.app)), values, entries.$(&entry.name));$['\n']
        )
        $(if variables.fixtures().next().is_some() =>
            $(static_literal("/** Databases a test starts with `fixture` of the Zirbana SDK. */"))
            export const fixtures = {
                $(for (entry, request) in variables.fixtures() =>
                    $(&entry.name): {
                        request: $(for line in request.lines() join ($['\r']) => $line),
                        read: (values$(of("Values")))$(of(&entry.typed.name(|scalar| scalar.node))) => read($(quoted(variables.app)), values, ["", $(form(entry.typed))]),
                    },
                    $['\r']
                )
            }$constant;$['\n']
        )
        $queries$['\n']
        $(untyped.as_deref().unwrap_or(reading))
    };
    formatted(&tokens)
}
