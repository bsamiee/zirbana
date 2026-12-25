use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use serde_json::{Value, json};
use zirbana::resource::connection::Encoding;

use crate::variables::{Record, Typed, Variables, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn scalar(encoding: Encoding) -> (&'static str, &'static str) {
    match encoding {
        Encoding::Text => ("text", "string"),
        Encoding::Secret => ("secret", "string"),
        Encoding::Port => ("port", "number"),
        Encoding::Flag => ("flag", "boolean"),
        Encoding::Integer => ("integer", "number"),
    }
}

fn camel(name: &impl ToString) -> String { AsLowerCamelCase(name.to_string()).to_string() }

fn property(name: &str) -> String {
    match name.as_bytes() {
        [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') => name.to_owned(),
        _ => Value::from(name).to_string(),
    }
}

fn literal(value: &Value) -> js::Tokens {
    match value {
        Value::Object(fields) if !fields.is_empty() => quote! {
            {
                $(for (name, held) in fields => $(property(name)): $(literal(held)),$['\r'])
            }
        },
        Value::Array(items) => quote!([$(for item in items join (, ) => $(literal(item)))]),
        _ => quote!($(value.to_string())),
    }
}

pub(crate) fn render(variables: &Variables<'_>, typed: bool, queries: Option<js::Tokens>) -> String {
    let Variables { app, browser, entries, records } = variables;
    let (open, close) = if typed { ("", " as const") } else { ("/** @type {const} */ (", ")") };
    let of = |annotation: &str| typed.then(|| quote!(: $annotation));
    let returns = |held: &str| (!typed).then(|| format!("/** @returns {{{held}}} */"));
    let described = |description: &str, name: &str, table: &str| {
        if typed { format!("/** {description} */") } else { format!("/**\n * {description}\n *\n * @typedef {{Parsed<typeof {table}>}} {name}\n */") }
    };
    let values = &quote!(values$(of("Values"))$(if !browser { $[' ']= process.env }));
    let entries = entries.iter().map(|entry| {
        let (form, held, suffix): (js::Tokens, _, _) = match entry.typed {
            Typed::Value(encoding) => (quote!($(quoted(scalar(encoding).0))), scalar(encoding).1.to_owned(), ""),
            Typed::Record(Record { interface, .. }) => (quote!($(camel(&interface))Fields), interface.to_string(), "_"),
        };
        (entry, form, held, format!("{}{suffix}", entry.variable))
    });
    let entries = &entries.collect::<Vec<_>>();
    let fixtures = entries.iter().filter_map(|(entry, form, held, _)| Some((entry.key, form, held, literal(&json!(entry.fixture.as_ref()?))))).collect::<Vec<_>>();
    let tokens: js::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        $(if !typed => $(static_literal("// @ts-nocheck")))
        $['\n']
        $(if typed && queries.is_some() => import type postgres from "postgres";$['\n'])
        $(for record in records =>
            $(let name = &record.interface.to_string())
            $(let table = &format!("{}Fields", camel(name)))
            $(described(record.interface.description(), name, table))
            $(if typed => export type $name = Parsed<typeof $table>;$['\n'])
            const $table = $open{
                $(for field in record.fields() =>
                    $(field.doc.map(|doc| format!("/** {doc} */")))
                    $(camel(&field.property)): [$(quoted(field.property.to_string())), $(quoted(scalar(field.encoding).0))],
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() => role: $(quoted(role)),)
            }$close;
            $['\n']
        )
        $(described(&format!("Resources and settings of app `{app}`."), "Resources", "entries"))
        $(if typed =>
            export type Resources = {
                $(for (entry, _, held, _) in entries => readonly $(entry.key.as_ref()): $held;$['\r'])
            };
            $['\n']
        )
        const entries = $open{
            $(for (entry, form, _, variable) in entries => $(entry.key.as_ref()): [$(quoted(variable)), $form],$['\r'])
        }$close;
        $['\n']
        $(returns("Resources"))
        export const resources = ($values)$(of("Resources")) => reader.read(values, ["", entries]);
        $['\n']
        $(if *browser =>
            $(returns("Promise<Resources>"))
            export const loadResources = async (url$(of("string")) = "/zirbana.json", init$(if typed { ?: RequestInit }))$(of("Promise<Resources>")) => {
                const response = await fetch(url, init);
                if (!response.ok) throw new Error("Could not load " + url + ": " + response.status);
                const values$(of("unknown")) = await response.json();
                if (
                    typeof values !== "object" ||
                    values === null ||
                    Array.isArray(values) ||
                    Object.values(values).some((value) => typeof value !== "string")
                ) {
                    throw new TypeError("Expected a resource object with string values from " + url);
                }
                return resources(values$(if typed { $[' ']as Values }));
            };
            $['\n']
        )
        $(for (entry, _, held, _) in entries =>
            $(returns(held))
            export const get$(AsUpperCamelCase(entry.key.as_ref()).to_string()) = ($values)$(of(held)) =>
                reader.read(values, entries.$(entry.key.as_ref()));
            $['\n']
        )
        $(if !fixtures.is_empty() =>
            export const fixtures = $open{
                $(for (key, form, held, request) in &fixtures =>
                    $(key.as_ref()): {
                        request: $request,
                        $(returns(held))
                        read: (values$(of("Values")))$(of(held)) => reader.read(values, ["", $(*form)]),
                    },
                    $['\r']
                )
            }$close;
            $['\n']
        )
        $queries
        $['\n']
        $(static_literal(if typed { include_str!("typescript/types.ts") } else { include_str!("typescript/types.js") }.trim_end()))
        $['\n']
        $(if typed && !browser => declare const process: { readonly env: Values };$['\n'])
        const app = $(quoted(app.as_ref()));
        $['\n']
        const reader$(of("Reader")) = $(static_literal(include_str!("typescript/reading.js").trim_end().trim_start_matches("export default ")))
    };
    formatted(&tokens)
}
