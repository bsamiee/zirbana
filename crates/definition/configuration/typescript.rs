use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use serde_json::json;
use zirbana::resource::connection::Encoding;

use crate::variables::{RESOURCES_HEADING, Typed, Variables, formatted};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [VALUES] --------------------------------------------------------------------------

const READER: &str = include_str!("typescript/reader.ts");
const ROOT: &str = "ZIRBANA_";

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn reader(encoding: Encoding) -> (&'static str, &'static str) {
    match encoding {
        Encoding::Text | Encoding::Store => ("string", "text"),
        Encoding::Port => ("number", "port"),
        Encoding::Flag => ("boolean", "flag"),
        Encoding::Integer => ("number", "integer"),
    }
}

fn fields(record: &str) -> String { format!("{}Fields", AsLowerCamelCase(record)) }

pub(crate) fn render(variables: &Variables<'_>, typed: bool, queries: Option<js::Tokens>) -> String {
    let Variables { app, browser, entries, records } = variables;
    let app = &quote!($(quoted(app.as_ref())));
    let of = |annotation: &str| typed.then(|| quote!(: $annotation));
    let values = &quote!(values$(of("Values"))$(if !browser { $[' ']= process.env }));
    let entries = entries.iter().map(|entry| {
        let (returned, form, suffix, hidden) = match &entry.typed {
            Typed::Plain(encoding) => (reader(*encoding).0, quote!($(quoted(reader(*encoding).1))), "", false),
            Typed::Secret => ("string", quote!("text"), "", true),
            Typed::Connection { record, .. } => (record.as_str(), quote!($(fields(record))), "_", false),
        };
        (entry, returned, form, format!("{}{suffix}", entry.variable), hidden)
    });
    let entries = entries.collect::<Vec<_>>();
    let fixtures = entries.iter().filter_map(|(entry, returned, form, ..)| Some((entry.key, *returned, form, json!(entry.fixture.as_ref()?).to_string()))).collect::<Vec<_>>();
    let tokens: js::Tokens = quote! {
        $(if let Some(statements) = queries => $statements$['\n'])
        $(if typed && !browser => declare const process: { readonly env: Values };$['\n'])
        $(for (record, need) in records =>
            $(if typed =>
                export type $record = {
                    $(for field in &need.fields => readonly $(AsLowerCamelCase(field.property.to_string()).to_string()): $(reader(field.encoding).0);$['\r'])
                    $(if let Some(role) = need.request.queue_role() => readonly role: $(quoted(role.to_string()));)
                };
                $['\n']
            )
            const $(fields(record))$(of("Fields")) = {
                $(for field in &need.fields =>
                    $(AsLowerCamelCase(field.property.to_string()).to_string()): [$(quoted(field.property.to_string())), $(quoted(reader(field.encoding).1))$(if field.confidential { , true })],$['\r'])
                $(if let Some(role) = need.request.queue_role() => role: $(quoted(role.to_string())),)
            };
            $['\n']
        )
        $(if typed =>
            export type Resources = {
                $(for (entry, returned, ..) in &entries => readonly $(entry.key.as_ref()): $(*returned);$['\r'])
            };
            $['\n']
        )
        $(for (entry, returned, form, variable, _) in &entries =>
            export const $(format!("get{}", AsUpperCamelCase(entry.key.as_ref()))) = ($values)$(of(returned)) => reader.read($app, values, $(quoted(variable.as_str())), $form);
            $['\n']
        )
        export const resources = ($values)$(of("Resources")) => reader.read($app, values, $(quoted(ROOT)), {
            $(for (entry, _, form, variable, hidden) in &entries =>
                $(entry.key.as_ref()): [$(quoted(variable.strip_prefix(ROOT).unwrap_or(variable))), $form$(if *hidden { , true })],$['\r'])
        });
        $(if *browser =>
            $['\n']
            export const loadResources = async (url$(of("string")) = "/zirbana.json", init$(if typed { ?: RequestInit }))$(of("Promise<Resources>")) => {
                const response = await fetch(url, init);
                if (!response.ok) throw new Error("Could not load " + url + ": " + response.status);
                const values$(of("unknown")) = await response.json();
                if (values === null || typeof values !== "object" || Array.isArray(values) || Object.values(values).some(value => typeof value !== "string")) {
                    throw new TypeError("Expected a resource object with string values from " + url);
                }
                return resources(values$(if typed { $[' ']as Values }));
            };
        )
        $(if !fixtures.is_empty() =>
            $['\n']
            export const fixtures = {
                $(for (key, returned, form, request) in &fixtures =>
                    $(key.as_ref()): { request: $request, read: (values$(of("Values")))$(of(returned)) => reader.read($app, values, "", $(*form)) },$['\r'])
            }$(if typed { $[' ']as const });
        )
    };
    let declared = READER.split_once(": Reader = ").filter(|_| !typed).map_or_else(|| READER.to_owned(), |(_, implementation)| format!("const reader = {implementation}"));
    [&format!("// {RESOURCES_HEADING}\n\n"), &declared, "\n", &formatted(&tokens)].concat()
}
