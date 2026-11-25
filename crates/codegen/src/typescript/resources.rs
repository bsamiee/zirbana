//! The file an app on the `node` base reads its resources through, `zirbana/resources.ts` (decision 344), and the folder it sits in.
//!
//! It exports one `interface` per category its app requests, `Resources` over them, `resources()`, which reads every variable at its call and fails
//! once naming each one missing or malformed (decision 297), and `fixtures`, each share's request in its document form (decision 352). It imports
//! nothing (decision 496), reads variables through `globalThis` (decision 293), and builds each record holding a password, a URL, a key, or a secret
//! with that field an enumerable getter over a prototype whose `toJSON` writes `<hidden>` (decision 500).

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use heck::{AsLowerCamelCase, AsUpperCamelCase};
use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_json::Value;
use serde_with::{OneOrMany, serde_as};
use zirbana_catalog::{Category, Property, secret};

use crate::{App, CodegenError, Need, Needed};

/// What a field of a record holds: a variable read as text, as a port, or as the word of its member (decision 376), or a literal of the file.
enum Held<'app> {
    Text(&'app str),
    Port(&'app str),
    Word(&'app str, String),
    Literal(&'static str),
}

/// A field of a record: its name, what it holds, and whether a printed record hides it.
struct Field<'app> {
    name: String,
    held: Held<'app>,
    hidden: bool,
}

impl Field<'_> {
    /// The field's type in its interface, a word of its member being the interface's parameter `Store`.
    const fn typed(&self) -> &'static str {
        match self.held {
            Held::Text(_) => "string",
            Held::Port(_) => "number",
            Held::Word(_, _) => "Store",
            Held::Literal(literal) => literal,
        }
    }

    /// The expression `resources()` builds the field by.
    fn read(&self) -> String {
        match &self.held {
            Held::Text(variable) => format!("text({variable:?})"),
            Held::Port(variable) => format!("port({variable:?})"),
            Held::Word(variable, word) => format!("word({variable:?}, {word:?})"),
            Held::Literal(literal) => (*literal).to_owned(),
        }
    }
}

/// A key's record: the interface it takes, its category's or a process's (decision 496), that interface as `Resources` types the key, with its
/// member's word as `Store` where a field holds one, each field, and the request a fixture takes, which a process holds none of.
struct Record<'app> {
    key: String,
    interface: String,
    typed: String,
    fields: Vec<Field<'app>>,
    request: Option<&'app Value>,
}

/// Each field by its property in the case a client's option names it (`accessKeyId`), then a bucket's path-style addressing and the checksum
/// setting of a presigned upload as literals (decision 502).
impl<'app> From<&'app Need> for Record<'app> {
    fn from(value: &'app Need) -> Self {
        const ADDRESSED: [(&str, &str); 2] = [("forcePathStyle", "true"), ("requestChecksumCalculation", r#""WHEN_REQUIRED""#)];
        let (category, worded, request, addressed) = match &value.needed {
            Needed::Share { category: category @ Category::ObjectStorage, member, request } => (Some(*category), Some(member.to_string()), Some(request), ADDRESSED.as_slice()),
            Needed::Share {
                category: category @ (Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::ReverseProxy),
                member,
                request,
            } => (Some(*category), Some(member.to_string()), Some(request), [].as_slice()),
            Needed::Process => (None, None, None, [].as_slice()),
        };
        let read = value.variables.iter().map(|(property, variable)| {
            let held = match (property, &worded) {
                (Property::Port, _) => Held::Port(variable),
                (Property::Store, Some(word)) => Held::Word(variable, word.clone()),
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
                    | Property::Name,
                    _,
                ) => Held::Text(variable),
            };
            Field { name: AsLowerCamelCase(property.to_string()).to_string(), held, hidden: secret(*property) }
        });
        let fields = read.chain(addressed.iter().map(|(name, literal)| Field { name: (*name).to_owned(), held: Held::Literal(literal), hidden: false })).collect::<Vec<_>>();
        let interface = category.map_or_else(|| "Process".to_owned(), |category| AsUpperCamelCase(category.to_string()).to_string());
        let stored = worded.filter(|_| value.variables.iter().any(|(property, _)| *property == Property::Store));
        let typed = stored.map_or_else(|| interface.clone(), |stored| format!("{interface}<{stored:?}>"));
        Self { key: value.key.to_string(), interface, typed, fields, request }
    }
}

/// The file of `app`, byte for byte: its header, each helper a field reads, each interface, `Resources`, `resources()`, and `fixtures`.
#[must_use]
pub fn written(app: &App) -> String {
    // Variables at their one source, which Node, Bun, and Deno each expose, read with no type of `@types/node` (decision 293).
    const ENV: &str = "const env = (globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process.env;";
    // A record whose secret fields are enumerable getters over a prototype whose `toJSON` hides them, which Node, Bun, and Deno print as `[Getter]`
    // and serialize as `<hidden>` (`research/accessors-typescript.md` section 10, row 10).
    const SEALED: &str = r#"const hiding = {
    toJSON(this: object): object {
        return Object.fromEntries(Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [key, field.get === undefined ? field.value : "<hidden>"]));
    },
};

const sealed = <const Open extends object, const Secret extends object>(open: Open, secret: Secret): Open & Secret =>
    Object.setPrototypeOf(Object.defineProperties(open, Object.fromEntries(Object.entries(secret).map(([key, value]) => [key, { get: () => value, enumerable: true }]))), hiding);"#;
    /// The body of an interface of these members, each a name and its type, one to a line, or `{}` for none.
    fn members(members: impl IntoIterator<Item = (String, String)>) -> String {
        match &members.into_iter().map(|(name, typed)| format!("readonly {name}: {typed};")).collect::<Vec<_>>() {
            [] => "{}".to_owned(),
            lines => format!("{{\n    {}\n}}", lines.join("\n    ")),
        }
    }
    /// `resources()`: each helper a field reads, written where one does, since a consumer's `noUnusedLocals` refuses an unread one, the record of
    /// every key and setting, and the one failure naming each variable it refused.
    fn body(app: &App, records: &[Record<'_>], settings: &[Field<'_>], every: &[&Field<'_>]) -> String {
        const READ: &str = "    const refused: string[] = [];
    const read = (name: string): string | undefined => {
        const value = env[name];
        if (value === undefined) refused.push(`${name} is not set`);
        return value;
    };";
        const TEXT: &str = r#"    const text = (name: string): string => read(name) ?? "";"#;
        const PORT: &str = "    const port = (name: string): number => {
        const value = read(name);
        if (value !== undefined && !(/^[1-9][0-9]{0,4}$/.test(value) && Number(value) <= 65535)) refused.push(`${name} holds ${JSON.stringify(value)}, not a port from 1 to 65535`);
        return Number(value);
    };";
        const WORD: &str = "    const word = <Word extends string>(name: string, word: Word): Word => {
        const value = read(name);
        if (value !== undefined && value !== word) refused.push(`${name} holds ${JSON.stringify(value)}, not ${JSON.stringify(word)}`);
        return word;
    };";
        /// A record of these fields, each a name, its expression, and whether it is hidden: an object, or `sealed` over its open fields and its
        /// hidden ones, each open field after `before` and the last before `after`, the hidden ones on one line.
        fn record(fields: impl IntoIterator<Item = (String, String, bool)>, before: &str, after: &str) -> String {
            let object = |listed: &[(String, String, bool)], opening: &str, closing: &str| match listed {
                [] => "{}".to_owned(),
                listed => format!("{{{}{closing}}}", listed.iter().map(|(name, read, _)| format!("{opening}{name}: {read}")).collect::<Vec<_>>().join(",")),
            };
            let (hidden, open) = fields.into_iter().partition::<Vec<_>, _>(|(_, _, hidden)| *hidden);
            match &hidden {
                [] => object(&open, before, after),
                hidden => format!("sealed({}, {})", object(&open, before, after), object(hidden, " ", " ")),
            }
        }
        if every.is_empty() {
            return "(): Resources => ({});".to_owned();
        }
        let reads = |form: fn(&Held<'_>) -> bool| every.iter().any(|field| form(&field.held));
        let forms = [(TEXT, reads(|held| matches!(held, Held::Text(_)))), (PORT, reads(|held| matches!(held, Held::Port(_)))), (WORD, reads(|held| matches!(held, Held::Word(_, _))))];
        let forms = forms.into_iter().filter_map(|(form, read)| read.then_some(form)).collect::<Vec<_>>();
        let found = records.iter().map(|need| (need.key.clone(), record(need.fields.iter().map(|field| (field.name.clone(), field.read(), field.hidden)), " ", " "), false));
        let found = record(found.chain(settings.iter().map(|field| (field.name.clone(), field.read(), field.hidden))), "\n        ", ",\n    ");
        let name = &app.name;
        let refused = format!("throw new Error(`app {name} cannot read its resources: ${{refused.join(\", \")}}: start it with \\`zirbana exec {name} -- <command>\\``);");
        format!("(): Resources => {{\n{READ}\n{}\n    const found: Resources = {found};\n    if (refused.length > 0) {refused}\n    return found;\n}};", forms.join("\n"))
    }
    let records = app.needs.iter().map(Record::from).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|setting| Field { name: setting.key.to_string(), held: Held::Text(&setting.variable), hidden: setting.secret }).collect::<Vec<_>>();
    let every = records.iter().flat_map(|record| &record.fields).chain(&settings).collect::<Vec<_>>();
    let header = format!("// Generated by zirbana from the declaration of app `{}` at each command that starts from the definition: change the declaration, never this file.", app.name);
    let reading = (!every.is_empty()).then_some(ENV.to_owned());
    let sealing = every.iter().any(|field| field.hidden).then_some(SEALED.to_owned());
    // One interface per category the keys request, by name, a field holding a member's word typed by its parameter `Store`.
    let named = records.iter().map(|record| (&record.interface, &record.fields)).collect::<BTreeMap<_, _>>();
    let interfaces = named.into_iter().map(|(name, fields)| {
        let parameter = if fields.iter().any(|field| matches!(field.held, Held::Word(_, _))) { "<Store extends string>" } else { "" };
        format!("export interface {name}{parameter} {}", members(fields.iter().map(|field| (field.name.clone(), field.typed().to_owned()))))
    });
    let typed = records.iter().map(|record| (record.key.clone(), record.typed.clone())).chain(settings.iter().map(|field| (field.name.clone(), "string".to_owned())));
    let fixtures = records.iter().filter_map(|record| record.request.map(|request| format!("{}: {request},", record.key))).collect::<Vec<_>>();
    let fixtures = match &fixtures {
        [] => "export const fixtures = {} as const;".to_owned(),
        lines => format!("export const fixtures = {{\n    {}\n}} as const;", lines.join("\n    ")),
    };
    let closing = [format!("export interface Resources {}", members(typed)), format!("export const resources = {}", body(app, &records, &settings, &every)), fixtures];
    let blocks = iter::once(header).chain(reading).chain(sealing).chain(interfaces).chain(closing);
    format!("{}\n", blocks.collect::<Vec<_>>().join("\n\n"))
}

/// The compiler options of a `tsconfig.json` that place the app's file, and each config it extends, in order, later over earlier.
#[serde_as]
#[derive(Deserialize)]
struct Config {
    #[serde_as(as = "OneOrMany<_>")]
    #[serde(default)]
    extends: Vec<String>,
    #[serde(default, rename = "compilerOptions")]
    options: Options,
}

#[derive(Default, Deserialize)]
struct Options {
    #[serde(rename = "rootDir")]
    root: Option<String>,
}

/// Where the file of an app in `folder` sits: `zirbana/resources.ts` inside the deepest `rootDir` of its configs (decision 344, open row 119).
///
/// Its configs are every `tsconfig*.json` among `names`, the files of that folder, each read through `read` with each relative `extends`, and
/// `${configDir}` naming `folder`. A config stating no `rootDir` keeps its own folder, as TypeScript 6 and later do, so the file sits in the app's
/// folder where no config states a root inside it, and every root and the app's folder hold the folder it sits in.
///
/// # Errors
/// A config `read` fails on, or that holds no object of options, an `extends` into a package, which only Node's resolution finds, a config extending
/// itself, a path rising above its root, and a root that holds no folder the app's folder or another config keeps the file in.
pub fn path(folder: &Path, names: impl IntoIterator<Item: AsRef<str>>, mut read: impl FnMut(&Path) -> io::Result<String>) -> Result<PathBuf, CodegenError> {
    /// The `rootDir` `config`, holding `text`, states, or else the last config it extends states, from the folder of the config stating it, with
    /// `${configDir}` naming `folder`, an `extends` naming no file taking `.json` after it as TypeScript's does.
    fn rooted(folder: &Path, config: &Path, text: &str, read: &mut impl FnMut(&Path) -> io::Result<String>, seen: &mut Vec<PathBuf>) -> Result<Option<PathBuf>, CodegenError> {
        let stated = jsonc_parser::parse_to_serde_value::<Config>(text, &ParseOptions::default()).map_err(|source| CodegenError::Config { config: config.to_owned(), source })?;
        let within = config.parent().unwrap_or(folder);
        let normal = |path: PathBuf| path.normalize_lexically().map_err(|source| CodegenError::Above { config: config.to_owned(), path, source });
        if let Some(root) = stated.options.root {
            return normal(root.strip_prefix("${configDir}").map_or_else(|| within.join(&root), |rest| folder.join(rest.trim_start_matches(['/', '\\'])))).map(Some);
        }
        stated.extends.iter().rev().try_fold(None, |found, extends| {
            if found.is_some() {
                return Ok(found);
            }
            if !(Path::new(extends).is_absolute() || extends.starts_with("./") || extends.starts_with("../")) {
                return Err(CodegenError::Package { config: config.to_owned(), extends: extends.clone() });
            }
            let named = normal(within.join(extends))?;
            let (base, extended) = match read(&named) {
                Ok(extended) => (named, extended),
                Err(missing) if missing.kind() == io::ErrorKind::NotFound && Path::new(extends).extension().is_none_or(|extension| extension != "json") => {
                    let base = named.with_added_extension("json");
                    let extended = read(&base).map_err(|source| CodegenError::Unread { config: base.clone(), source })?;
                    (base, extended)
                }
                Err(source) => return Err(CodegenError::Unread { config: named, source }),
            };
            if seen.contains(&base) {
                return Err(CodegenError::Circular { config: base });
            }
            seen.push(base.clone());
            rooted(folder, &base, &extended, read, seen)
        })
    }
    let configs = names
        .into_iter()
        .filter(|name| name.as_ref().starts_with("tsconfig") && Path::new(name.as_ref()).extension().is_some_and(|extension| extension == "json"))
        .map(|name| folder.join(name.as_ref()));
    let roots = configs.collect::<BTreeSet<_>>().into_iter().map(|config| {
        let text = read(&config).map_err(|source| CodegenError::Unread { config: config.clone(), source })?;
        Ok((rooted(folder, &config, &text, &mut read, &mut vec![config.clone()])?.unwrap_or_else(|| folder.to_owned()), config))
    });
    let roots = roots.collect::<Result<Vec<_>, CodegenError>>()?;
    let depth = |root: &Path| root.components().count();
    // The first of the deepest roots no shallower than the app's folder, so a tie between two names the later one's config.
    let placed = roots.iter().rev().filter(|(root, _)| root != folder && depth(root) >= depth(folder)).max_by_key(|(root, _)| depth(root));
    if let Some((root, config)) = placed
        && !root.starts_with(folder)
    {
        return Err(CodegenError::Roots { config: config.clone(), root: root.clone(), place: folder.to_owned() });
    }
    let place = placed.map_or(folder, |(root, _)| root.as_path());
    match roots.iter().find(|(root, _)| !place.starts_with(root)) {
        Some((root, config)) => Err(CodegenError::Roots { config: config.clone(), root: root.clone(), place: place.to_owned() }),
        None => Ok(place.join("zirbana/resources.ts")),
    }
}
