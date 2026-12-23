use std::collections::BTreeMap;

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::AsLowerCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::resource::connection::{Connection, Encoding};

use crate::variables::{RESOURCES_HEADING, Variables, fixture, form, formatted, record, unread};

// --- [TYPES] ---------------------------------------------------------------------------

struct Field {
    name: String,
    typed: String,
    reader: Option<&'static str>,
    read: js::Tokens,
    fixture: js::Tokens,
    hidden: bool,
}

struct Resource<'app> {
    name: &'app str,
    interface: String,
    fields: Vec<Field>,
    request: Option<Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn reader(encoding: Encoding) -> (&'static str, &'static str) {
    match encoding {
        Encoding::Text | Encoding::Store => ("text", "string"),
        Encoding::Port => ("port", "number"),
        Encoding::Flag => ("flag", "boolean"),
    }
}

fn resource_fields(need: &Connection<'_>) -> Vec<Field> {
    let fields = need.fields.iter().map(|binding| {
        let (read, typed) = reader(binding.encoding);
        let property = binding.property.to_string();
        Field {
            name: AsLowerCamelCase(&property).to_string(),
            typed: typed.to_owned(),
            reader: Some(read),
            read: quote!($read($(quoted(binding.variable.as_ref())))),
            fixture: quote!($read($(quoted(&property)))),
            hidden: binding.confidential,
        }
    });
    let role = need.request.queue_role().map(|role| role.to_string());
    fields
        .chain(role.map(|role| {
            let value = quote!($(quoted(&role)));
            Field { name: "role".to_owned(), typed: format!("{role:?}"), reader: None, read: value.clone(), fixture: value, hidden: false }
        }))
        .collect()
}

fn object<'name>(fields: impl IntoIterator<Item = (&'name str, js::Tokens, bool)>) -> js::Tokens {
    let fields = fields.into_iter().collect::<Vec<_>>();
    let properties = quote!({ $(for (name, value, _) in &fields join (, ) => $(*name): $value) });
    let secrets = fields.iter().filter_map(|(name, _, hidden)| hidden.then_some(*name)).collect::<Vec<_>>();
    match &secrets {
        [] => properties,
        secrets => quote!(sealed($properties, [$(for secret in secrets join (, ) => $(quoted(*secret)))])),
    }
}

fn json_type(value: &Value) -> js::Tokens {
    match value {
        Value::Null => quote!(null),
        Value::Bool(flag) => quote!($(flag.to_string())),
        Value::Number(number) => quote!($(number.to_string())),
        Value::String(text) => quote!($(quoted(text.as_str()))),
        Value::Array(items) => quote!(readonly [$(for item in items join (, ) => $(json_type(item)))]),
        Value::Object(entries) => quote!({ $(for (key, item) in entries join (; ) => readonly $(quoted(key.as_str())): $(json_type(item))) }),
    }
}

pub(crate) fn render(app: &App, variables: &Variables<'_>, typed: bool) -> String {
    let browser = matches!(app.source, Source::Files(_));
    let environment = quote!(Readonly<Record<string, string | undefined>>);
    let needs = variables.needs.iter().map(|(key, need)| Resource { name: key.as_ref(), interface: record(need), fields: resource_fields(need), request: fixture(app, need) }).collect::<Vec<_>>();
    let settings = variables.settings.iter().map(|setting| (setting.key.as_ref(), quote!(text($(quoted(setting.variable.as_ref())))), setting.hidden));
    let results = needs.iter().map(|resource| (resource.name, object(resource.fields.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden))), false));
    let results = object(results.chain(settings));
    let hidden = needs.iter().flat_map(|resource| &resource.fields).any(|field| field.hidden) || variables.settings.iter().any(|setting| setting.hidden);
    let records = needs.iter().map(|resource| (resource.interface.as_str(), &resource.fields)).collect::<BTreeMap<_, _>>();
    let public_fields = needs.iter().map(|resource| (resource.name, resource.interface.as_str())).chain(variables.settings.iter().map(|setting| (setting.key.as_ref(), "string"))).collect::<Vec<_>>();
    let methods = variables.readers.iter().map(|read| reader(*read).0).collect::<Vec<_>>();
    let maximum = u16::MAX.to_string();
    let decoder = |read| {
        let (name, ty) = reader(read);
        let formed = form(read).unwrap_or_default();
        let signature = quote!(const $name = (name$(if typed { : string }))$(if typed { : $ty }) =>);
        match read {
            Encoding::Text | Encoding::Store => quote!($signature read(name) ?? "";),
            Encoding::Port => quote! {
                $signature {
                    const value = read(name);
                    const port = Number(value);
                    if (value !== undefined && (!Number.isInteger(port) || port < 1 || port > $(maximum.as_str()) || String(port) !== value)) malformed(name, value, $(quoted(formed)));
                    return port;
                };
            },
            Encoding::Flag => quote! {
                $signature {
                    const value = read(name);
                    if (value !== undefined && value !== "true" && value !== "false") malformed(name, value, $(quoted(formed)));
                    return value === "true";
                };
            },
        }
    };
    let fault = unread(app.id.name(), "{}");
    let (prefix, suffix) = fault.split_once("{}").unwrap_or((fault.as_str(), ""));
    let fixture_records = needs.iter().filter(|resource| resource.request.is_some()).map(|resource| (resource.interface.as_str(), &resource.fields)).collect::<BTreeMap<_, _>>();
    let fixtures = needs.iter().filter_map(|resource| Some((resource.name, resource.interface.as_str(), resource.request.as_ref()?))).collect::<Vec<_>>();
    let has_values = !public_fields.is_empty();
    let has_fixture = !fixture_records.is_empty();
    let lookup = !methods.is_empty();
    let tokens: js::Tokens = quote! {
        $(format!("// {RESOURCES_HEADING}"))
        $(if typed && !browser && has_values => $['\n']declare const process: { readonly env: $(&environment) };)
        $(if hidden =>
            $['\n']
            const sealed = $(if typed { <const Fields extends object> })(
                fields$(if typed { : Fields }), secret$(if typed { : readonly (keyof Fields)[] })
            ) => {
                const confidential = new Set$(if typed { <PropertyKey> })(secret);
                const redacted = (value$(if typed { : object })) =>
                    Object.fromEntries(Object.entries(value).map(([key, field]) => [key, confidential.has(key) ? "<hidden>" : field]));
                return Object.freeze(Object.defineProperties(fields, {
                    toJSON: { value() { return redacted(fields); } },
                    [Symbol.for("nodejs.util.inspect.custom")]: { value() { return redacted(fields); } },
                }));
            };
        )
        $(if has_values || has_fixture =>
            $['\n']
            const reading = ($(if lookup { values } else { _values })$(if typed { : $(&environment) })) => {
                const refused$(if typed { : string[] }) = [];
                $(if lookup =>
                    const read = (name$(if typed { : string })) => {
                        const value = Object.hasOwn(values, name) ? values[name] : undefined;
                        if (value === undefined) refused.push(name + " is not set");
                        return value;
                    };
                )
                $(if variables.readers.iter().any(|read| form(*read).is_some()) =>
                    const malformed = (name$(if typed { : string }), value$(if typed { : string }), form$(if typed { : string })) => {
                        refused.push(name + " holds " + JSON.stringify(value) + ", not " + form);
                    };
                )
                $(for read in &variables.readers => $(decoder(*read))$['\r'])
                const done = $(if typed { <Value> })(found$(if typed { : Value })) => {
                    if (refused.length > 0) throw new Error($(quoted(prefix)) + refused.join(", ") + $(quoted(suffix)));
                    return found;
                };
                return { done$(for &method in &methods => , $method) };
            };
        )
        $(if typed =>
            $(for (name, fields) in records =>
                $['\n']
                export type $name = $(if fields.is_empty() { Record<never, never> } else {
                    { $(for field in fields => readonly $(&field.name): $(&field.typed);) }
                });
            )
            $['\n']
            export type Resources = $(if public_fields.is_empty() { Record<never, never> } else {
                { $(for (name, ty) in &public_fields => readonly $(*name): $(*ty);) }
            });
        )
        $['\n']
        export const resources = (
            $(if has_values { values } else { _values })$(if typed { : $(&environment) })$(if !browser { $[' ']= $(if has_values { process.env } else { {} }) })
        )$(if typed { : Resources }) => $(if has_values {
            {
                const { done$(for &method in &methods => , $method) } = reading(values);
                return done$(if typed { <Resources> })($results);
            }
        } else { ({}) });
        $(if browser =>
            $['\n']
            export const loadResources = async (url = "/zirbana.json", init$(if typed { ?: RequestInit }))$(if typed { : Promise<Resources> }) => {
                const response = await fetch(url, init);
                if (!response.ok) throw new Error("Could not load " + url + ": " + response.status);
                const values$(if typed { : unknown }) = await response.json();
                if (values === null || typeof values !== "object" || Array.isArray(values) || Object.values(values).some(value => typeof value !== "string")) {
                    throw new TypeError("Expected a resource object with string values from " + url);
                }
                return resources(values$(if typed { $[' ']as $(&environment) }));
            };
        )
        $(for (interface, fields) in fixture_records =>
            $['\n']
            const $(format!("read{interface}")) = (values$(if typed { : $(&environment) }))$(if typed { : $interface }) => {
                const { done$(for method in fields.iter().filter_map(|field| field.reader).sorted_unstable().dedup() => , $method) } = reading(values);
                return done$(if typed { <$interface> })($(object(fields.iter().map(|field| (field.name.as_str(), field.fixture.clone(), field.hidden)))));
            };
        )
        $['\n']
        export const fixtures$(if typed {
            : { $(for (name, interface, request) in &fixtures =>
                readonly $(*name): { readonly request: $(json_type(request)); readonly read: (values: $(&environment)) => $(*interface); };
            ) }
        }) = {
            $(for (name, interface, request) in &fixtures join (, ) =>
                $(*name): {
                    request: $(request.to_string()),
                    read: $(format!("read{interface}"))
                }
            )
        };
    };
    formatted(&tokens)
}
