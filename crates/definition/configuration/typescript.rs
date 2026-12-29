use genco::lang::{JavaScript, js};
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use serde_json::{Value, json};
use zirbana::resource::connection::{Encoding, Interface};
use zirbana::values::SettingValue;

use crate::messages::{Body, Messages, Syntax};
use crate::variables::{Entry, Record, VariableType, Variables, WHOLE, format_source};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Syntax for JavaScript {
    const NUMBER: &'static str = "number | bigint";
    const NULL: &'static str = "null";

    fn scalar(encoding: Encoding) -> &'static str {
        match encoding {
            Encoding::Text | Encoding::Secret => "string",
            Encoding::Port | Encoding::Integer => "number",
            Encoding::Flag => "boolean",
        }
    }

    fn constant(values: &[SettingValue]) -> js::Tokens {
        let literals = values.iter().map(|value| match value {
            SettingValue::Integer(number) if number.unsigned_abs() >= 1 << f64::MANTISSA_DIGITS => format!("{number}n"),
            _ => json!(value).to_string(),
        });
        quote!($(for literal in literals join ($[' ']|$[' ']) => $literal))
    }

    fn list(item: js::Tokens) -> js::Tokens { quote!(ReadonlyArray<$item>) }

    fn definition(name: &str, description: Option<String>, body: Body<'_, Self>) -> Option<js::Tokens> {
        let comment = |text: Option<String>| text.map(|text| format!("/** {} */", text.replace("*/", r"*\/")));
        let target = match body {
            Body::Alias(target) => target,
            Body::Record(fields) => quote!({
                $(for field in fields =>
                    $(let key = if field.is_identifier() { field.key.to_owned() } else { Value::from(field.key).to_string() })
                    $(comment(field.description))
                    readonly $key$(if !field.is_required { ? }): $(field.annotation);
                    $['\r']
                )
            }),
        };
        Some(quote! {
            $(comment(description))
            export type $name = $target;
        })
    }
}

fn camel(name: &impl ToString) -> String { AsLowerCamelCase(name.to_string()).to_string() }

fn form(typed: VariableType) -> js::Tokens {
    match typed {
        VariableType::Value(encoding) => quote!($(quoted(camel(&encoding)))),
        VariableType::Record(record) => quote!($(camel(&record.interface))Fields),
    }
}

fn held<'app>(entry: &'app Entry<'_>, messages: &mut Messages<'app, JavaScript>) -> js::Tokens {
    let message = entry.message.as_ref().map(|message| messages.reference(message));
    let carried: &[_] = match entry.value_type {
        VariableType::Record(Record { interface: Interface::Queue, .. }) => &["QueueProducer", "QueueReceiver"],
        VariableType::Record(Record { interface: Interface::QueueSender, .. }) => &["QueueProducer"],
        VariableType::Record(Record { interface: Interface::QueueReceiver, .. }) => &["QueueReceiver"],
        _ => &["Stream"],
    };
    quote!($(entry.value_type.name(JavaScript::scalar))$(if let Some(message) = &message => $(for name in carried => $[' ']& jobs.$(*name)<$message>)))
}

pub(crate) fn render(variables: &Variables<'_>, typed: bool, queries: Option<js::Tokens>) -> String {
    let Variables { app, browser, entries, records } = variables;
    let app = &quote!($(quoted(app.as_ref())));
    let constant = if typed { " as const" } else { "" };
    let of = |annotation: &str| typed.then(|| format!(": {annotation}"));
    let values = &quote!(values$(of("Values"))$(if !browser { $[' ']= process.env }));
    let fixtures = entries.iter().filter_map(|entry| Some((entry, entry.fixture.as_ref()?))).collect::<Vec<_>>();
    let mut messages = Messages::default();
    let entries = &entries.iter().map(|entry| (entry, typed.then(|| held(entry, &mut messages)))).collect::<Vec<_>>();
    let reading = include_str!("typescript/reading.ts").trim_end();
    let untyped = reading.split_once(": Decode = ").filter(|_| !typed).map(|(_, code)| format!("const decode = {}", code.replace(": Read", "")));
    let tokens: js::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        $(static_literal("/* eslint-disable */"))$['\n']
        $(if typed && queries.is_some() => import type postgres from "postgres";$['\n'])
        $(if !messages.definitions.is_empty() => import type * as jobs from "zirbana/jobs";$['\n'])
        $(for record in records =>
            $(format!("/** {} */", record.interface.description()))
            $(if typed => export type $(record.interface.to_string()) = Parsed<typeof $(form(VariableType::Record(*record)))>;$['\n'])
            const $(form(VariableType::Record(*record))) = {
                $(for field in record.fields() =>
                    $(field.description.map(|doc| format!("/** {doc} */")))
                    $(camel(&field.property)): [$(quoted(field.property.to_string())), $(form(VariableType::Value(field.encoding)))],
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() => role: $(quoted(role)),)
            }$constant;$['\n']
        )
        $(for definition in messages.definitions => $definition$['\n'])
        $(if typed =>
            $(format!("/** {} */", variables.description()))
            export type Resources = {
                $(for (entry, held) in entries => readonly $(entry.key.as_ref()): $(held.as_ref());$['\r'])
            };$['\n']
        )
        const entries = {
            $(for (entry, _) in entries => $(entry.key.as_ref()): [$(quoted(entry.variable.as_ref())), $(form(entry.value_type))],$['\r'])
        }$constant;$['\n']
        $(format!("/** {WHOLE} */"))
        export const resources = ($values)$(of("Resources")) => read($app, values, ["", entries]);$['\n']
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
        $(for (entry, held) in entries =>
            export const get$(AsUpperCamelCase(entry.key.as_ref()).to_string()) = ($values)$(if let Some(held) = held { : $held }) => read($app, values, entries.$(entry.key.as_ref()));$['\n']
        )
        $(if !fixtures.is_empty() =>
            $(static_literal("/** Databases a test starts with `fixture` of the Zirbana SDK. */"))
            export const fixtures = {
                $(for (entry, request) in fixtures =>
                    $(entry.key.as_ref()): {
                        request: $(for line in request.lines() join ($['\r']) => $line),
                        read: (values$(of("Values")))$(of(&entry.value_type.name(JavaScript::scalar))) => read($app, values, ["", $(form(entry.value_type))]),
                    },
                    $['\r']
                )
            }$constant;$['\n']
        )
        $queries$['\n']
        $(untyped.as_deref().unwrap_or(reading))
    };
    format_source(&tokens)
}
