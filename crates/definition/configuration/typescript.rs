use genco::lang::{JavaScript, js};
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use serde_json::Value;
use zirbana::resource::connection::Encoding;

use crate::variables::{FIXTURES, Record, Typed, Variables, WHOLE, formatted, literal};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text | Encoding::Secret => "string",
        Encoding::Port | Encoding::Integer => "number",
        Encoding::Flag => "boolean",
    }
}

fn camel(name: &impl ToString) -> String { AsLowerCamelCase(name.to_string()).to_string() }

fn property(name: &str) -> String {
    match name.as_bytes() {
        [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') => name.to_owned(),
        _ => Value::from(name).to_string(),
    }
}

pub(crate) fn render(variables: &Variables<'_>, typed: bool, queries: Option<js::Tokens>) -> String {
    let Variables { app, browser, entries, records } = variables;
    let (open, close) = if typed { ("", " as const") } else { ("/** @type {const} */ (", ")") };
    let of = |annotation: &str| typed.then(|| quote!(: $annotation));
    let returns = |held: &str| (!typed).then(|| format!("/** @returns {{{held}}} */"));
    let documented = |text: &str, tag: &str| if typed { format!("/** {text} */") } else { format!("/**\n * {text}\n *\n * {tag}\n */") };
    let scalar_form = |encoding: Encoding| quoted(camel(&encoding));
    let table = |record: Record| format!("{}Fields", camel(&record.interface));
    let values = &quote!(values$(of("Values"))$(if !browser { $[' ']= process.env }));
    let entries = entries.iter().map(|entry| {
        let (form, suffix): (js::Tokens, _) = match entry.typed {
            Typed::Value(encoding) => (quote!($(scalar_form(encoding))), ""),
            Typed::Record(record) => (quote!($(table(record))), "_"),
        };
        (entry, form, entry.typed.name(scalar), format!("{}{suffix}", entry.variable))
    });
    let entries = &entries.collect::<Vec<_>>();
    let fixtures = entries.iter().filter_map(|(entry, form, held, _)| Some((entry.key, form, held, literal::<JavaScript>(entry.fixture.as_ref()?, property, Value::to_string))));
    let fixtures = &fixtures.collect::<Vec<_>>();
    let tokens: js::Tokens = quote! {
        $(format!("// {}", variables.heading()))
        $(static_literal("/* eslint-disable */"))
        $(if !typed => $(static_literal("// @ts-nocheck")))
        $['\n']
        $(if typed && queries.is_some() => import type postgres from "postgres";$['\n'])
        $(for record in records =>
            $(let name = &record.interface.to_string())
            $(let table = &table(*record))
            $(documented(record.interface.description(), &format!("@typedef {{Parsed<typeof {table}>}} {name}")))
            $(if typed => export type $name = Parsed<typeof $table>;$['\n'])
            const $table = $open{
                $(for field in record.fields() =>
                    $(field.doc.map(|doc| format!("/** {doc} */")))
                    $(camel(&field.property)): [$(quoted(field.property.to_string())), $(scalar_form(field.encoding))],
                    $['\r']
                )
                $(if let Some(role) = record.interface.role() => role: $(quoted(role)),)
            }$close;
            $['\n']
        )
        $(documented(&variables.description(), "@typedef {Parsed<typeof entries>} Resources"))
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
        $(documented(WHOLE, "@returns {Resources}"))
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
            $(format!("/** {FIXTURES} */"))
            export const fixtures = $open{
                $(for (key, form, held, request) in fixtures =>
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
        const app = $(quoted(app.as_ref()));
        $['\n']
        const reader$(of("Reader")) = $(static_literal(include_str!("typescript/reading.js").trim_end().trim_start_matches("export default ")))
    };
    formatted(&tokens)
}
