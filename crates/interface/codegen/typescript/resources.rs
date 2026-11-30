use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::AsLowerCamelCase;
use zirbana_document::{App, Category, Interface, Member, Property, given, interface, secret};

use crate::property::{PropertyType, SettingBinding, form, header, malformed, reads, record, request, settings, unread, unset};

// --- [CONSTANTS] -----------------------------------------------------------------------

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

// --- [MODELS] --------------------------------------------------------------------------

struct Field {
    name: String,
    typed: js::Tokens,
    read: js::Tokens,
    hidden: bool,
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

fn fields(category: Category, member: Member, variables: impl IntoIterator<Item = (Property, String)>) -> Vec<Field> {
    let literal = |name: &str, literal: &'static str| Field { name: name.to_owned(), typed: quote!($literal), read: quote!($literal), hidden: false };
    let addressed = match category {
        Category::ObjectStorage => vec![literal("forcePathStyle", "true"), literal("requestChecksumCalculation", r#""WHEN_REQUIRED""#)],
        Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy => Vec::new(),
    };
    let word = member.to_string();
    let read = variables.into_iter().map(|(property, variable)| {
        let (typed, read) = match PropertyType::from(property) {
            PropertyType::Text => (quote!(string), quote!(text($(quoted(variable))))),
            PropertyType::Port => (quote!(number), quote!(port($(quoted(variable))))),
            PropertyType::Word => (quote!($(quoted(&word))), quote!(word($(quoted(variable)), $(quoted(&word))))),
            PropertyType::Flag => (quote!(boolean), quote!(flag($(quoted(variable))))),
        };
        Field { name: AsLowerCamelCase(property.to_string()).to_string(), typed, read, hidden: secret(property) }
    });
    read.chain(addressed).collect()
}

fn body(source: Option<&str>, typed: &str, found: &js::Tokens, reads: &BTreeSet<PropertyType>, refused: &str) -> js::Tokens {
    fn helper(read: PropertyType) -> String {
        let refused = malformed("${name}", "${JSON.stringify(value)}", form(read).unwrap_or("${JSON.stringify(word)}")).replace('`', "\\`");
        match read {
            PropertyType::Text => r#"const text = (name: string): string => read(name) ?? "";"#.to_owned(),
            PropertyType::Port => format!(
                "const port = (name: string): number => {{
        const value = read(name);
        if (value !== undefined && !(/^[1-9][0-9]{{0,4}}$/u.test(value) && Number(value) <= 65535)) refused.push(`{refused}`);
        return Number(value);
    }};"
            ),
            PropertyType::Word => format!(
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

    let read = format!(
        "const refused: string[] = [];
    const read = (name: string): string | undefined => {{
        const value = values[name];
        if (value === undefined) refused.push(`{}`);
        return value;
    }};",
        unset("${name}")
    );
    let helpers = reads.iter().copied().map(helper);
    quote! {
        {
            $(if let Some(source) = source => $source$['\r'])
            $read
            $(for helper in helpers => $helper$['\r'])
            const found: $typed = $(found);
            if (refused.length > 0) $refused
            return found;
        }
    }
}

pub fn written(app: &App) -> Result<String, fmt::Error> {
    const SOURCE: &str = "const values = (globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process.env;";
    let given = given(app).collect::<Vec<_>>();
    let needs = given.iter().map(|(key, need)| {
        let held = fields(need.category, need.member, need.variables.iter().map(|(property, variable)| (*property, variable.to_string())));
        (key.as_ref(), record(need.category, need.client_type), held, request(need))
    });
    let needs = needs.collect::<Vec<_>>();
    let settings = settings(app).map(|SettingBinding { key, variable, hidden }| Field { name: key.to_string(), typed: quote!(string), read: quote!(text($(quoted(variable.to_string())))), hidden });
    let settings = settings.collect::<Vec<_>>();
    let hidden = needs.iter().flat_map(|(_, _, fields, _)| fields).chain(&settings).any(|field| field.hidden);
    let records = needs.iter().map(|(_, interface, fields, _)| (interface, fields)).collect::<BTreeMap<_, _>>();
    let typed = needs.iter().map(|(key, interface, _, _)| quote!(readonly $(*key): $interface;)).chain(settings.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);)));
    let found = needs.iter().map(|(key, _, fields, _)| (*key, literal(fields.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden)), false), false));
    let found = literal(found.chain(settings.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden))), true);
    let refused = format!("throw new Error(`{}`);", unread(app.id.name(), r#"${refused.join(", ")}"#).replace('`', "\\`"));
    let read = match (needs.is_empty(), settings.is_empty()) {
        (true, true) => quote!(({})),
        (false, _) | (_, false) => body(Some(SOURCE), "Resources", &found, &reads(app, &given), &refused),
    };
    let fixtures = needs.iter().map(|(key, _, _, printed)| quote!($(*key): $printed,));
    let tokens: js::Tokens = quote! {
        $(format!("// {}", header(app)))
        $(if hidden => $['\n']$SEALED)
        $(for (interface, fields) in records =>
            $['\n']
            export interface $interface $(block(fields.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);)))))
        $['\n']
        export interface Resources $(block(typed))
        $['\n']
        export const resources = (): Resources => $read;
        $['\n']
        export const fixtures = $(block(fixtures)) as const;
    };
    tokens.to_file_string()
}

pub(crate) fn category(category: Category) -> ([String; 2], js::Tokens) {
    let Interface { instance: (_, member), limit: _, dot: _, endings: _, routing: _, properties } = interface(category);
    let named = record(category, None);
    let reader = AsLowerCamelCase(&named).to_string();
    let held = fields(category, member, properties.iter().map(|property| (*property, property.to_string())));
    let found = literal(held.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden)), true);
    let refused = format!("throw new Error(`{category} values cannot be read: ${{refused.join(\", \")}}`);");
    let reads = properties.iter().copied().map(PropertyType::from).collect::<BTreeSet<_>>();
    let read = body(None, &named, &found, &reads, &refused);
    let tokens = quote! {
        $(if held.iter().any(|field| field.hidden) => $SEALED$['\n'])
        export interface $(&named) $(block(held.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);))))
        $['\n']
        export const $(&reader) = (values: { readonly [key: string]: string }): $(&named) => $read;
    };
    ([named, reader], tokens)
}
