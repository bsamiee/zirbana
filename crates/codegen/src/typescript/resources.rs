//! The file an app on the `node` base reads its resources through, `zirbana/resources.ts` (decision 344), and the folder it sits in.
//!
//! It exports one `interface` per category its app requests, `Resources` over them, `resources()`, which reads every variable at its call and fails
//! once naming each one missing or malformed (decision 297), and `fixtures`, each share's request in its document form (decision 352). It imports
//! nothing (decision 496), reads variables through `globalThis` at each call (decision 293), and builds each record holding a password, a URL, a
//! key, or a secret with that field an enumerable getter over a prototype whose `toJSON`, which no key may shadow, writes `<hidden>` (decision 500).

use core::cmp::Reverse;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{io, slice};

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsLowerCamelCase, AsUpperCamelCase};
use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_with::de::DeserializeAsWrap;
use serde_with::{OneOrMany, serde_as};
use zirbana_catalog::{Category, Member, Property, secret};
use zirbana_types::{Key, Object};

use crate::{App, CodegenError, Need, Needed};

/// What a field of a record holds: a variable read as text, as a port, or as the word of its member (decision 376), or a literal of the file.
enum Held<'app> {
    Text(&'app str),
    Port(&'app str),
    Word(&'app str, Member),
    Literal(&'static str),
}

/// A field of a record: its name, what it holds, and whether a printed record hides it.
struct Field<'app> {
    name: Cow<'app, str>,
    held: Held<'app>,
    hidden: bool,
}

impl Field<'_> {
    /// The field's type in its interface, a word of its member being the interface's parameter `Store`.
    fn typed(&self) -> js::Tokens {
        match self.held {
            Held::Text(_) => quote!(string),
            Held::Port(_) => quote!(number),
            Held::Word(_, _) => quote!(Store),
            Held::Literal(literal) => quote!($literal),
        }
    }

    /// The expression `resources()` builds the field by.
    fn read(&self) -> js::Tokens {
        match self.held {
            Held::Text(variable) => quote!(text($(quoted(variable)))),
            Held::Port(variable) => quote!(port($(quoted(variable)))),
            Held::Word(variable, member) => quote!(word($(quoted(variable)), $(quoted(member.to_string())))),
            Held::Literal(literal) => quote!($literal),
        }
    }
}

/// A key's record: the interface it takes, its category's or a process's (decision 496), and each field.
struct Record<'app> {
    key: &'app str,
    interface: String,
    fields: Vec<Field<'app>>,
}

impl Record<'_> {
    /// The member whose word a field holds, which the interface takes as its parameter `Store` and `Resources` passes.
    fn word(&self) -> Option<Member> {
        self.fields.iter().find_map(|field| match field.held {
            Held::Word(_, member) => Some(member),
            Held::Text(_) | Held::Port(_) | Held::Literal(_) => None,
        })
    }
}

/// Each field by its property in the case a client's option names it (`accessKeyId`), then a bucket's path-style addressing and the checksum
/// setting of a presigned upload as literals (decision 502).
impl<'app> From<(&'app Key, &'app Need)> for Record<'app> {
    fn from((key, value): (&'app Key, &'app Need)) -> Self {
        const ADDRESSED: [(&str, &str); 2] = [("forcePathStyle", "true"), ("requestChecksumCalculation", r#""WHEN_REQUIRED""#)];
        let shared = match &value.needed {
            Needed::Share { category, member, request: _ } => Some((*category, *member)),
            Needed::Process => None,
        };
        let literals: &[_] = match shared {
            Some((Category::ObjectStorage, _)) => &ADDRESSED,
            Some((Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::ReverseProxy, _)) | None => &[],
        };
        let read = value.variables.iter().map(|(property, variable)| {
            let held = match (property, shared) {
                (Property::Port, _) => Held::Port(variable),
                (Property::Store, Some((_, member))) => Held::Word(variable, member),
                (
                    Property::Store
                    | Property::Host
                    | Property::User
                    | Property::Password
                    | Property::Database
                    | Property::Url
                    | Property::PoolUrl
                    | Property::Endpoint
                    | Property::Region
                    | Property::Bucket
                    | Property::AccessKeyId
                    | Property::SecretAccessKey
                    | Property::Prefix
                    | Property::Name
                    | Property::Retention,
                    _,
                ) => Held::Text(variable),
            };
            Field { name: AsLowerCamelCase(property.to_string()).to_string().into(), held, hidden: secret(*property) }
        });
        let fields = read.chain(literals.iter().map(|(name, literal)| Field { name: Cow::Borrowed(name), held: Held::Literal(literal), hidden: false })).collect();
        let interface = shared.map_or_else(|| "Process".to_owned(), |(category, _)| AsUpperCamelCase(category.to_string()).to_string());
        Self { key: key.as_ref(), interface, fields }
    }
}

/// The file of `app`, byte for byte: its header, each helper a field reads, each interface, `Resources`, `resources()`, and `fixtures`.
///
/// # Errors
/// `genco`'s, where it refuses the tokens as a stream it cannot format.
pub fn written(app: &App) -> Result<String, fmt::Error> {
    // A record whose secret fields are enumerable getters over a prototype whose `toJSON` hides them, which Node, Bun, and Deno print as `[Getter]`
    // and serialize as `<hidden>` (`research/accessors-typescript.md` section 10, row 10), that `toJSON` defined as no key a `for...in` reads.
    const SEALED: &str = r#"const hiding = Object.defineProperty({}, "toJSON", {
    value(this: object): object {
        return Object.fromEntries(Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [key, field.get === undefined ? field.value : "<hidden>"]));
    },
});

const sealed = <const Open extends object, const Secret extends object>(open: Open, secret: Secret): Open & Secret =>
    Object.setPrototypeOf(Object.defineProperties(open, Object.fromEntries(Object.entries(secret).map(([key, value]) => [key, { get: () => value, enumerable: true }]))), hiding);"#;
    // The helpers of `resources()`, each indented as its body sits: `read` beneath every other, over the variables as they stand at the call at
    // their one source, which Node, Bun, and Deno each expose, with no type of `@types/node` (decision 293), then each helper a field reads, written
    // where one does, since a consumer's `noUnusedLocals` refuses an unread one.
    const READ: &str = "const env = (globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process.env;
    const refused: string[] = [];
    const read = (name: string): string | undefined => {
        const value = env[name];
        if (value === undefined) refused.push(`${name} is not set`);
        return value;
    };";
    const TEXT: &str = r#"const text = (name: string): string => read(name) ?? "";"#;
    const PORT: &str = "const port = (name: string): number => {
        const value = read(name);
        if (value !== undefined && !(/^[1-9][0-9]{0,4}$/.test(value) && Number(value) <= 65535)) refused.push(`${name} holds ${JSON.stringify(value)}, not a port from 1 to 65535`);
        return Number(value);
    };";
    const WORD: &str = "const word = <Word extends string>(name: string, word: Word): Word => {
        const value = read(name);
        if (value !== undefined && value !== word) refused.push(`${name} holds ${JSON.stringify(value)}, not ${JSON.stringify(word)}`);
        return word;
    };";
    /// A block of these lines, one to a line, or `{}` for none.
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
    /// A record of these entries, each a name, its expression, and whether it is hidden: an object, or `sealed` over its open entries and its
    /// hidden ones, the open ones one to a line where `lined`.
    fn literal<'name>(entries: impl IntoIterator<Item = (&'name str, js::Tokens, bool)>, lined: bool) -> js::Tokens {
        let object = |listed: &[(&str, js::Tokens, bool)], apart: bool| match listed {
            [] => quote!({}),
            listed if apart => block(listed.iter().map(|(name, read, _)| quote!($(*name): $read,))),
            listed => quote!({ $(for (name, read, _) in listed join (, ) => $(*name): $read) }),
        };
        let (hidden, open) = entries.into_iter().partition::<Vec<_>, _>(|(_, _, hidden)| *hidden);
        let open = object(&open, lined);
        match &hidden {
            [] => open,
            hidden => quote!(sealed($open, $(object(hidden, false)))),
        }
    }
    let records = app.needs.iter().map(Record::from).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| Field { name: key.as_ref().into(), held: Held::Text(&setting.variable), hidden: setting.secret }).collect::<Vec<_>>();
    let every = records.iter().flat_map(|record| &record.fields).chain(&settings).collect::<Vec<_>>();
    let reads = |form: fn(&Held<'_>) -> bool| every.iter().any(|field| form(&field.held));
    let helpers = [(TEXT, reads(|held| matches!(held, Held::Text(_)))), (PORT, reads(|held| matches!(held, Held::Port(_)))), (WORD, reads(|held| matches!(held, Held::Word(_, _))))];
    let helpers = helpers.into_iter().filter_map(|(helper, read)| read.then_some(helper));
    // One interface per category the keys request, by name, a field holding a member's word typed by its parameter `Store`.
    let interfaces = records.iter().map(|record| (record.interface.as_str(), record)).collect::<BTreeMap<_, _>>();
    let typed = records.iter().map(|record| quote!(readonly $(record.key): $(&record.interface)$(if let Some(member) = record.word() => <$(quoted(member.to_string()))>);));
    let typed = typed.chain(settings.iter().map(|field| quote!(readonly $(field.name.as_ref()): string;)));
    let found = records.iter().map(|record| (record.key, literal(record.fields.iter().map(|field| (field.name.as_ref(), field.read(), field.hidden)), false), false));
    let found = literal(found.chain(settings.iter().map(|field| (field.name.as_ref(), field.read(), field.hidden))), true);
    let name = &app.name;
    let refused = format!("throw new Error(`app {name} cannot read its resources: ${{refused.join(\", \")}}: start it with \\`zirbana exec {name} -- <command>\\``);");
    let body = if every.is_empty() {
        quote!(({});)
    } else {
        quote! {
            {
                $READ
                $(for helper in helpers => $helper$['\r'])
                const found: Resources = $found;
                if (refused.length > 0) $refused
                return found;
            };
        }
    };
    let fixtures = app.needs.iter().filter_map(|(key, need)| match &need.needed {
        Needed::Share { category: _, member: _, request } => Some(quote!($(key.as_ref()): $(request.to_string()),)),
        Needed::Process => None,
    });
    let tokens: js::Tokens = quote! {
        $(format!("// Generated by zirbana from the declaration of app `{name}` at each command that starts from the definition: change the declaration, never this file."))
        $(if every.iter().any(|field| field.hidden) => $['\n']$SEALED)
        $(for (interface, record) in interfaces =>
            $['\n']
            export interface $interface$(if record.word().is_some() => <Store extends string>) $(block(record.fields.iter().map(|field| quote!(readonly $(field.name.as_ref()): $(field.typed());)))))
        $['\n']
        export interface Resources $(block(typed))
        $['\n']
        export const resources = (): Resources => $body
        $['\n']
        export const fixtures = $(block(fixtures)) as const;
    };
    tokens.to_file_string()
}

/// The compiler options of a `tsconfig.json` that place the app's file, and each config it extends, in order, later over earlier: an empty file
/// or one of comments alone, and `compilerOptions` of `null`, state none, and a list in place of either object is refused, as TypeScript reads them
/// (TS5092, TS5024).
#[serde_as]
#[derive(Default, Deserialize)]
struct Config {
    #[serde_as(as = "OneOrMany<_>")]
    #[serde(default)]
    extends: Vec<String>,
    #[serde_as(as = "Option<Object<Options>>")]
    #[serde(rename = "compilerOptions")]
    options: Option<Options>,
}

#[derive(Deserialize)]
struct Options {
    /// The `rootDir` stated, where `null` unsets the one an extended config states, as TypeScript reads it.
    #[expect(clippy::option_option, reason = "TypeScript reads a `rootDir` of `null` as one unset over each extended config, apart from one left out")]
    #[serde(default, rename = "rootDir", with = "serde_with::rust::double_option")]
    root: Option<Option<String>>,
}

/// Where the file of an app in `folder` sits: `zirbana/resources.ts` inside the deepest `rootDir` of its configs (decision 344, open row 119).
///
/// Its configs are every `tsconfig*.json` among `names`, the files of that folder, each read through `read` with each relative `extends`, and
/// `${configDir}` naming `folder`, each path read by its components with its backslashes as slashes, as `tsc` reads it. A config stating no `rootDir`,
/// or one of `null`, keeps the app's folder, as TypeScript 6 and later do, so the file sits in the deepest root inside the app's folder, the first
/// config's of two as deep, or in that folder where none is inside it, and every root holds the folder it sits in.
///
/// # Errors
/// A config `read` fails on, every one it extends included, or that holds no object of options, an `extends` into a package, which only Node's
/// resolution finds, a config extending itself, a path rising above its root, the app's folder among them, and a root that holds no folder the app's
/// folder or another config keeps the file in.
pub fn path(folder: &Path, names: impl IntoIterator<Item: AsRef<str>>, mut read: impl FnMut(&Path) -> io::Result<String>) -> Result<PathBuf, CodegenError> {
    /// The `rootDir` `config`, holding `text`, states, or else the last config it extends states, from the folder of the config stating it, with
    /// `${configDir}` and `null` naming `folder`, an `extends` naming no file taking `.json` after it as TypeScript's does, and `extending` each config
    /// that extends it, back to the app's: every config it extends is read, as `tsc` refuses one it cannot read under a root stated over it (TS5083).
    fn rooted(folder: &Path, config: &Path, text: &str, read: &mut impl FnMut(&Path) -> io::Result<String>, extending: &[PathBuf]) -> Result<Option<PathBuf>, CodegenError> {
        /// A config's text as `tsc` reads it: JSON with comments and trailing commas, every other form JSON5 allows refused (TS1005, TS1327).
        const JSONC: ParseOptions = ParseOptions {
            allow_comments: true,
            allow_trailing_commas: true,
            allow_loose_object_property_names: false,
            allow_missing_commas: false,
            allow_single_quoted_strings: false,
            allow_hexadecimal_numbers: false,
            allow_unary_plus_numbers: false,
            allow_bare_decimal_point_numbers: false,
            allow_non_finite_numbers: false,
            allow_extended_string_escapes: false,
        };
        let parsed = jsonc_parser::parse_to_serde_value::<DeserializeAsWrap<Option<Config>, Option<Object<Config>>>>(text, &JSONC);
        let Config { extends, options } = parsed.map_err(|source| CodegenError::Config { config: config.to_owned(), source })?.into_inner().unwrap_or_default();
        let within = config.parent().unwrap_or(folder);
        let normal = |path: PathBuf| path.normalize_lexically().map_err(|source| CodegenError::Above { config: config.to_owned(), path, source });
        let extended = extends.iter().map(|extends| {
            let slashed = extends.replace('\\', "/");
            if !(Path::new(&slashed).is_absolute() || slashed.starts_with("./") || slashed.starts_with("../")) {
                return Err(CodegenError::Package { config: config.to_owned(), extends: extends.clone() });
            }
            let named = normal(within.join(&slashed))?;
            let (base, extended) = match read(&named) {
                Ok(extended) => (named, extended),
                Err(missing) if missing.kind() == io::ErrorKind::NotFound && named.extension().is_none_or(|extension| extension != "json") => {
                    let base = named.with_added_extension("json");
                    let extended = read(&base).map_err(|source| CodegenError::Unread { config: base.clone(), source })?;
                    (base, extended)
                }
                Err(source) => return Err(CodegenError::Unread { config: named, source }),
            };
            if extending.contains(&base) {
                return Err(CodegenError::Circular { config: base });
            }
            rooted(folder, &base, &extended, read, &[extending, slice::from_ref(&base)].concat())
        });
        let extended = extended.collect::<Result<Vec<_>, _>>()?;
        match options.and_then(|options| options.root).map(|root| root.map(|root| root.replace('\\', "/"))) {
            Some(Some(root)) => normal(root.strip_prefix("${configDir}").map_or_else(|| within.join(&root), |rest| folder.join(rest.trim_start_matches('/')))).map(Some),
            Some(None) => Ok(Some(folder.to_owned())),
            None => Ok(extended.into_iter().flatten().last()),
        }
    }
    let folder = &folder.normalize_lexically().map_err(|source| CodegenError::Above { config: folder.to_owned(), path: folder.to_owned(), source })?;
    let configs = names
        .into_iter()
        .filter(|name| name.as_ref().starts_with("tsconfig") && Path::new(name.as_ref()).extension().is_some_and(|extension| extension == "json"))
        .map(|name| folder.join(name.as_ref()));
    let roots = configs.collect::<BTreeSet<_>>().into_iter().map(|config| {
        let text = read(&config).map_err(|source| CodegenError::Unread { config: config.clone(), source })?;
        Ok((rooted(folder, &config, &text, &mut read, slice::from_ref(&config))?.unwrap_or_else(|| folder.to_owned()), config))
    });
    let roots = roots.collect::<Result<Vec<_>, CodegenError>>()?;
    let place = roots.iter().map(|(root, _)| root).filter(|root| root.starts_with(folder)).min_by_key(|root| Reverse(root.components().count())).map_or(folder.as_path(), PathBuf::as_path);
    match roots.iter().find(|(root, _)| !place.starts_with(root)) {
        Some((root, config)) => Err(CodegenError::Roots { config: config.clone(), root: root.clone(), place: place.to_owned() }),
        None => Ok(place.join("zirbana/resources.ts")),
    }
}
