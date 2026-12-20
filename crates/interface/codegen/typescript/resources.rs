use core::fmt;
use std::collections::BTreeMap;

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::AsLowerCamelCase;
use zirbana_document::application::App;
use zirbana_document::application::source::Source;
use zirbana_document::category::Category;

use crate::property::{Access, PropertyType, RESOURCES_HEADING, SettingBinding, fixture, form, malformed, record, unread, unset, valued};

// --- [MODELS] --------------------------------------------------------------------------

struct Field {
    name: String,
    typed: js::Tokens,
    read: js::Tokens,
    hidden: bool,
}

struct Resource<'app> {
    name: &'app str,
    interface: String,
    fields: Vec<Field>,
    fixture: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn block(lines: impl IntoIterator<Item = js::Tokens>) -> js::Tokens {
    match &lines.into_iter().collect::<Vec<_>>() {
        [] => quote!({}),
        lines => quote! {
            {
                $(for line in lines => $line$['\r'])
            }
        },
    }
}

fn literal<'name>(entries: impl IntoIterator<Item = (&'name str, js::Tokens, bool)>, lined: bool) -> js::Tokens {
    let listed = entries.into_iter().collect::<Vec<_>>();
    let object = match &listed {
        [] => quote!({}),
        listed if lined => block(listed.iter().map(|(name, read, _)| quote!($(*name): $read,))),
        listed => quote!({ $(for (name, read, _) in listed join (, ) => $(*name): $read) }),
    };
    let hidden = listed.iter().filter(|(_, _, hidden)| *hidden).map(|(name, _, _)| *name).collect::<Vec<_>>();
    match &hidden {
        [] => object,
        hidden => quote!(sealed($object, [$(for name in hidden join (, ) => $(quoted(*name)))])),
    }
}

pub(crate) fn written(app: &App, access: Access<'_>) -> Result<String, fmt::Error> {
    fn helper(read: PropertyType) -> String {
        let refused = malformed("${name}", "${JSON.stringify(value)}", form(read).unwrap_or("${JSON.stringify(word)}")).replace('`', "\\`");
        match read {
            PropertyType::Text => r#"const text = (name: string): string => read(name) ?? "";"#.to_owned(),
            PropertyType::Port => format!(
                "const port = (name: string): number => {{
        const value = read(name);
        const port = Number(value);
        if (value !== undefined && (!Number.isInteger(port) || port < 1 || port > {maximum} || String(port) !== value)) refused.push(`{refused}`);
        return port;
    }};", maximum = u16::MAX
            ),
            PropertyType::Word(()) => format!(
                "const word = <Word extends string>(name: string, word: Word): Word => {{
        const value = read(name);
        if (value !== undefined && value !== word) refused.push(`{refused}`);
        return word;
    }};"
            ),
            PropertyType::Flag => format!(
                r#"const flag = (name: string): boolean => {{
        const value = read(name);
        if (value !== undefined && value !== "true" && value !== "false") refused.push(`{refused}`);
        return value === "true";
    }};"#
            ),
        }
    }
    const SEALED: &str = r#"const hiding = Object.defineProperty({}, "toJSON", {
    value(this: object): object {
        return Object.fromEntries(Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [key, field.get === undefined ? field.value : "<hidden>"]));
    },
});

const sealed = <const Fields extends object>(fields: Fields, secret: readonly (keyof Fields)[]): Fields => {
    Reflect.setPrototypeOf(Object.defineProperties(fields, Object.fromEntries(secret.map((key) => {
        const value = fields[key];
        return [key, { get: () => value, enumerable: true }];
    }))), hiding);
    return fields;
};"#;
    let browser = matches!(app.source, Source::Files(_));
    let environment = quote!(Readonly<Record<string, string | undefined>>);
    let needs = access.needs.iter().map(|(key, need)| {
        let constant = |name: &str, literal: js::Tokens| Field { name: name.to_owned(), typed: literal.clone(), read: literal, hidden: false };
        let addressed = match need.category {
            Category::ObjectStorage => [constant("forcePathStyle", quote!(true)), constant("requestChecksumCalculation", quote!($(quoted("WHEN_REQUIRED"))))].into_iter().collect(),
            Category::RelationalDatabase
            | Category::Cache
            | Category::KeyValue
            | Category::Queue
            | Category::Stream
            | Category::Identity
            | Category::Mail
            | Category::ReverseProxy
            | Category::Process => Vec::new(),
        };
        let role = need.request.queue_role().map(|role| constant("role", quote!($(quoted(role.to_string())))));
        let read = valued(need).map(|binding| {
            let crate::property::PropertyBinding { property, variable, read, hidden } = binding;
            let variable = variable.to_string();
            let (typed, read) = match read {
                PropertyType::Text => (quote!(string), quote!(text($(quoted(variable))))),
                PropertyType::Port => (quote!(number), quote!(port($(quoted(variable))))),
                PropertyType::Word(member) => {
                    let word = member.to_string();
                    (quote!($(quoted(&word))), quote!(word($(quoted(variable)), $(quoted(&word)))))
                }
                PropertyType::Flag => (quote!(boolean), quote!(flag($(quoted(variable))))),
            };
            Field { name: AsLowerCamelCase(property.to_string()).to_string(), typed, read, hidden }
        });
        let held = read.chain(addressed).chain(role).collect::<Vec<_>>();
        Resource { name: key.as_ref(), interface: record(need), fields: held, fixture: fixture(need) }
    });
    let needs = needs.collect::<Vec<_>>();
    let settings = access.settings.into_iter().map(|SettingBinding { key, variable, hidden }| Field { name: key.to_string(), typed: quote!(string), read: quote!(text($(quoted(variable.to_string())))), hidden });
    let settings = settings.collect::<Vec<_>>();
    let empty = needs.is_empty() && settings.is_empty();
    let hidden = needs.iter().flat_map(|resource| &resource.fields).chain(&settings).any(|field| field.hidden);
    let records = needs.iter().map(|resource| (&resource.interface, &resource.fields)).collect::<BTreeMap<_, _>>();
    let typed = needs.iter().map(|resource| quote!(readonly $(resource.name): $(&resource.interface);)).chain(settings.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);)));
    let found = needs.iter().map(|resource| (resource.name, literal(resource.fields.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden)), false), false));
    let found = literal(found.chain(settings.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden))), true);
    let refused = format!("throw new Error(`{}`);", unread(app.id.name(), r#"${refused.join(", ")}"#).replace('`', "\\`"));
    let read = if empty {
        quote!(({}))
    } else {
        let read = format!(
            "const refused: string[] = [];
    const read = (name: string): string | undefined => {{
        const value = values[name];
        if (value === undefined) refused.push(`{}`);
        return value;
    }};",
            unset("${name}")
        );
        let helpers = access.readers.into_iter().map(helper);
        quote! {
            {
                $read
                $(for helper in helpers => $helper$['\r'])
                const found: Resources = $found;
                if (refused.length > 0) $refused
                return found;
            }
        }
    };
    let fixtures = needs.iter().filter_map(|resource| {
        let request = resource.fixture.as_ref()?;
        Some(quote!($(resource.name): $request,))
    });
    let tokens: js::Tokens = quote! {
        $(format!("// {RESOURCES_HEADING}"))
        $(if !(browser || empty) => $['\n']declare const process: { readonly env: $(&environment) };)
        $(if hidden => $['\n']$SEALED)
        $(for (interface, fields) in records =>
            $['\n']
            export interface $interface $(block(fields.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);)))))
        $['\n']
        export interface Resources $(block(typed))
        $['\n']
        export const resources = (
            $(if empty { _values } else { values }): $environment$(if !browser { $(if empty { $[' ']= {} } else { $[' ']= process.env }) })
        ): Resources => $read;
        $['\n']
        export const fixtures = $(block(fixtures)) as const;
    };
    tokens.to_file_string()
}
