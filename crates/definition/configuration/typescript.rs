use core::iter;
use std::collections::BTreeSet;

use genco::lang::js;
use genco::quote;
use genco::tokens::{quoted, static_literal};
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use itertools::Itertools;
use serde_json::{Value, json};
use strum::VariantArray;
use zirbana::resource::connection::{Capability, Encoding, Interface};
use zirbana::values::SettingValue;

use crate::discovery::Library;
use crate::messages::is_identifier;
use crate::variables::{Entry, LIBRARY, Record, VariableType, Variables, WHOLE, format_source, interfaces};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod messages;
#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONNECTIONS]

#[must_use]
pub fn library() -> String {
    let words = Interface::VARIANTS.iter().filter_map(|&interface| Some((interface.request_word()?, form(VariableType::Record(Record { interface, public_only: false }).leased()))));
    let words = &words.collect_vec();
    let connections = quote! {
        $(connections(&Record::shared().collect(), true, true))
        $(for capability in Capability::VARIANTS =>
            export type $(capability.to_string())<Message = Payload> = $(for interface in interfaces(*capability) join ($[' ']|$[' ']) => $(interface.to_string())<Message>);$['\n']
        )
        $(static_literal("/** Fields of the connection that each word of a request gives, such as `postgres`. */"))
        export const connectionFields: {
            $(for (word, fields) in words => readonly $word: typeof $fields;$['\r'])
        } = {
            $(for (word, fields) in words => $word: $fields,$['\r'])
        };$['\n']
        export { read };
    };
    format!("// {LIBRARY}\n\n{}\n{}", template(include_str!("typescript/reading.ts"), true), format_source::<js::JavaScript>(&connections))
}

fn template(source: &str, typed: bool) -> String {
    let sections = source.split("\n\n").filter(|item| !item.starts_with("// ---"));
    let bindings = source.split("\n\n").skip_while(|item| !item.starts_with("// --- [OPERATIONS]")).skip(1);
    let untyped = bindings.filter_map(|binding| Some(format!("{} = {}", binding.split_once(": ")?.0, binding.split_once(" = ")?.1)));
    if typed { sections.collect_vec().join("\n\n") } else { untyped.collect_vec().join("\n\n") }
}

fn connections(records: &BTreeSet<Record>, typed: bool, is_shared: bool) -> js::Tokens {
    let carries_messages = typed && records.iter().any(|record| !record.capabilities().is_empty());
    quote! {
        $(if carries_messages => declare const carried: unique symbol;$['\n'])
        $(for record in records => $(connection(*record, typed, is_shared))$['\n'])
    }
}

fn connection(record: Record, typed: bool, is_shared: bool) -> js::Tokens {
    let (name, fields) = (&record.interface.to_string(), &form(VariableType::Record(record)));
    let documentation = &format!("/** {} */", record.interface.description());
    let is_sender = record.capabilities().contains(&Capability::Sender);
    let is_receiver = record.capabilities().iter().any(|capability| matches!(capability, Capability::Receiver | Capability::Subscriber));
    let variance = iter::chain(is_sender.then_some("in"), is_receiver.then_some("out")).join(" ");
    quote! {
        $(if is_shared => $(format!("/** Fields of `{name}`, as `read` takes them. */")))
        $(if is_shared { export$[' '] })const $fields = {
            $(for field in record.fields() =>
                $(field.description.map(|text| format!("/** {text} */")))
                $(camel(&field.property)): [$(quoted(field.property.to_string())), $(quoted(form_name(field.encoding)))$(if field.property.is_nullable() { , null })],
                $['\r']
            )
            $(if let Some(role) = record.interface.role() => role: $(quoted(role)),)
        }$(if typed { $[' ']as const });$['\n']
        $(if typed && variance.is_empty() =>
            $documentation
            export type $name = Reading<typeof $fields>;$['\n']
        )
        $(if typed && !variance.is_empty() =>
            $documentation
            export interface $name<$(&variance) Message = Payload> extends Reading<typeof $fields> {
                $(static_literal("/** JSON Schema of its messages. Absent where the definition declares none. */"))
                readonly message?: MessageSchema<Message>;
                $(static_literal("/** Type of its messages alone, never a value. */"))
                readonly [carried]?: ($(if is_sender { message: Message })) => $(if is_receiver { Message } else { void });
            }$['\n']
        )
    }
}

// --- [RESOURCES]

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text | Encoding::Secret => "string",
        Encoding::Port | Encoding::Integer => "number",
        Encoding::Flag => "boolean",
    }
}

fn camel(name: &impl ToString) -> String { AsLowerCamelCase(name.to_string()).to_string() }

const fn form_name(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "text",
        Encoding::Secret => "secret",
        Encoding::Port => "port",
        Encoding::Flag => "flag",
        Encoding::Integer => "integer",
    }
}

fn form(typed: VariableType) -> js::Tokens {
    match typed {
        VariableType::Value(encoding) => quote!($(quoted(form_name(encoding)))),
        VariableType::Record(record) => quote!($(camel(&record.interface))Fields),
    }
}

fn entry_form(entry: &Entry<'_>) -> js::Tokens {
    let form = form(entry.value_type);
    match &entry.message {
        Some(message) => quote!({ ...$form, message: $(schema_literal(&message.schema)) }),
        None => form,
    }
}

fn literal(value: &SettingValue) -> String {
    match value {
        SettingValue::Integer(number) if number.unsigned_abs() >= 1 << f64::MANTISSA_DIGITS => format!("{number}n"),
        SettingValue::Integer(_) | SettingValue::Text(_) | SettingValue::Boolean(_) => json!(value).to_string(),
    }
}

fn leased_form(entry: &Entry<'_>) -> js::Tokens {
    let (own, leased) = (quote!(entries.$(entry.key.as_ref())[1]), entry.value_type.leased());
    if leased == entry.value_type { own } else { quote!({ ...$own, ...$(form(leased)) }) }
}

fn literal_key(key: &str) -> String {
    match key {
        "__proto__" => format!("[{}]", Value::from(key)),
        _ if is_identifier(key) => key.to_owned(),
        _ => Value::from(key).to_string(),
    }
}

fn schema_literal(schema: &Value) -> String {
    match schema {
        Value::Object(fields) => format!("{{ {} }}", fields.iter().map(|(key, value)| format!("{}: {}", literal_key(key), schema_literal(value))).join(", ")),
        Value::Array(items) => format!("[{}]", items.iter().map(schema_literal).join(", ")),
        Value::Number(number) => number.as_i64().map_or_else(|| number.to_string(), |integer| literal(&integer.into())),
        Value::Null | Value::Bool(_) | Value::String(_) => schema.to_string(),
    }
}

fn entry_type(entry: &Entry<'_>, value_type: VariableType, [connections, messages]: [&str; 2]) -> String {
    match (value_type, &entry.message) {
        (VariableType::Value(encoding), _) => scalar(encoding).to_owned(),
        (VariableType::Record(record), None) => format!("{connections}{}", record.interface),
        (VariableType::Record(record), Some(message)) => format!("{connections}{}<{messages}{}>", record.interface, message.name),
    }
}

pub(crate) fn render(variables: &Variables<'_>, typed: bool) -> String {
    let Variables { app, browser, entries, records, processes, local, .. } = variables;
    let is_embedded = variables.library == Library::Embedded;
    let app = &quote!($(quoted(app.as_ref())));
    let of = |annotation: &str| typed.then(|| format!(": {annotation}"));
    let values = &quote!(values$(if typed { $(if !browser { ? }): Values }));
    let own_type = |entry: &Entry<'_>| entry_type(entry, entry.value_type, ["", ""]);
    let documented = |entry: &Entry<'_>| {
        let annotation = entry_type(entry, entry.value_type, [r#"import("zirbana/connections")."#, r#"import("./messages.js")."#]);
        (!typed && !is_embedded).then(|| format!(r#"/** @type {{(values?: import("zirbana/connections").Values) => {annotation}}} */"#))
    };
    let shared = records.iter().filter(|_| !is_embedded).flat_map(|record| {
        let fields = format!("{}Fields", camel(&record.interface));
        iter::chain([(fields.clone(), fields)], typed.then(|| (record.interface.to_string(), format!("type {}", record.interface))))
    });
    let common = [("read", true), ("Fixture", typed), ("Values", typed)].into_iter().filter(|(_, is_used)| !is_embedded && *is_used);
    let common = common.map(|(name, _)| (name.to_owned(), if name == "read" { name.to_owned() } else { format!("type {name}") }));
    let imports = shared.chain(common).sorted().map(|(_, import)| import).join(", ");
    let messages = entries.iter().filter(|_| typed).filter_map(|entry| Some(entry.message.as_ref()?.name.as_str())).sorted().dedup().join(", ");
    let leases = &entries.iter().filter_map(|entry| Some((entry, entry.request.as_ref()?))).collect_vec();
    let process = |record: Option<Record>| record.map_or("object", |_| "Endpoint");
    let tokens: js::Tokens = quote! {
        $(format!("// {}", variables.heading("Resources")))
        $(if !typed => $(static_literal("// @ts-nocheck")))
        $(static_literal("/* eslint-disable */"))$['\n']
        $(if !imports.is_empty() => import { $(&imports) } from "zirbana/connections";$['\r'])
        $(if !messages.is_empty() => import type { $(&messages) } from "./messages.js";$['\r'])
        $['\n']
        $(is_embedded.then(|| connections(records, typed, false)))
        $(if typed =>
            $(format!("/** {} */", variables.description()))
            export interface Resources {
                $(for entry in entries => readonly $(entry.key.as_ref()): $(own_type(entry));$['\r'])
            }$['\n']
        )
        const entries = {
            $(for entry in entries => $(entry.key.as_ref()): [$(quoted(entry.variable.as_ref())), $(entry_form(entry))],$['\r'])
        }$(if typed { $[' ']as const });$['\n']
        $(format!("/** {WHOLE} */"))
        export const resources = ($values)$(of("Resources")) => read($app, ["", entries], values);$['\n']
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
            $(documented(entry))
            export const get$(AsUpperCamelCase(entry.key.as_ref()).to_string()) = ($values)$(of(&own_type(entry))) => read($app, entries.$(entry.key.as_ref()), values);$['\n']
        )
        $(if !browser =>
            $(if typed =>
                interface Leases {
                    $(for (entry, _) in leases => readonly $(entry.key.as_ref()): Fixture<$(entry_type(entry, entry.value_type.leased(), ["", ""]))>;$['\r'])
                }$['\n']
                interface Processes {
                    $(for (name, record) in processes => readonly $(quoted(name.as_ref())): Pick<Fixture<$(process(*record))>, "key" | "read">;$['\r'])
                }$['\n']
                export interface Fixtures extends Omit<Leases, "app"> {
                    readonly app: { readonly app: string; readonly resources: Leases; readonly processes: Processes };
                }$['\n']
            )
            $(if !leases.is_empty() => const local = $local;$['\n'])
            const leases$(of("Leases")) = {
                $(for (entry, request) in leases =>
                    $(entry.key.as_ref()): {
                        key: $(quoted(entry.key.as_ref())),
                        request: $(for line in request.lines() join ($['\r']) => $line),
                        read: (values) => read($app, ["", $(leased_form(entry))], values),
                        local,
                    },
                    $['\r']
                )
            };$['\n']
            $(static_literal("/** What a test leases with `fixture` of the Zirbana SDK: a resource, several together, or `app` with its processes. */"))
            export const fixtures$(of("Fixtures")) = {
                ...leases,
                app: {
                    app: $app,
                    resources: leases,
                    processes: {
                        $(for (name, record) in processes =>
                            $(quoted(name.as_ref())): { key: $(quoted(name.as_ref())), read: $(if record.is_some() { (values) => read($app, ["", endpointFields], values) } else { () => ({}) }) },
                            $['\r']
                        )
                    },
                },
            };$['\n']
        )
        $(is_embedded.then(|| template(include_str!("typescript/reading.ts"), typed)))
    };
    format_source(&tokens)
}
