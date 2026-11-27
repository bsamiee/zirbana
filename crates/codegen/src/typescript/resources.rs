use core::cmp::Reverse;
use core::{fmt, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use genco::lang::js;
use genco::quote;
use genco::tokens::quoted;
use heck::AsLowerCamelCase;
use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_json::Value;
use serde_with::{OneOrMany, serde_as};
use zirbana_catalog::{Interface, interface};
use zirbana_types::{Category, Strict};

use crate::{App, ConfigError, Need, Read, Unplaced, Valued, header, record, records, valued};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Usage {
    Files,
    Exclude,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SEALED: &str = r#"const hiding = Object.defineProperty({}, "toJSON", {
    value(this: object): object {
        return Object.fromEntries(Object.entries(Object.getOwnPropertyDescriptors(this)).map(([key, field]) => [key, field.get === undefined ? field.value : "<hidden>"]));
    },
});

const sealed = <const Open extends object, const Secret extends object>(open: Open, secret: Secret): Open & Secret =>
    Object.setPrototypeOf(Object.defineProperties(open, Object.fromEntries(Object.entries(secret).map(([key, value]) => [key, { get: () => value, enumerable: true }]))), hiding);"#;

// --- [MODELS] --------------------------------------------------------------------------

struct Field {
    name: String,
    typed: js::Tokens,
    read: js::Tokens,
    hidden: bool,
}

#[derive(Debug, Deserialize)]
struct Options {
    #[expect(clippy::option_option, reason = "A `rootDir` of `null` unsets the one an extended config states, where one left out keeps it")]
    #[serde(default, rename = "rootDir", with = "serde_with::rust::double_option")]
    root: Option<Option<String>>,
}

#[serde_as]
#[derive(Default, Deserialize)]
struct Stated {
    #[serde_as(as = "Option<OneOrMany<_>>")]
    extends: Option<Vec<String>>,
    #[serde(rename = "compilerOptions")]
    options: Option<Options>,
    include: Option<Vec<String>>,
    files: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

#[derive(Debug)]
pub struct Config {
    at: PathBuf,
    extends: Vec<(String, Vec<PathBuf>)>,
    options: Option<Options>,
    include: Option<Vec<String>>,
    files: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
}

impl Config {
    pub fn projects(folder: &Path, names: impl IntoIterator<Item: AsRef<OsStr>>) -> impl Iterator<Item = PathBuf> {
        let project = |entry: &OsStr| entry.as_encoded_bytes().starts_with(b"tsconfig") && Path::new(entry).extension() == Some(OsStr::new("json"));
        names.into_iter().filter(move |entry| project(entry.as_ref())).map(move |entry| folder.join(entry.as_ref()))
    }

    pub fn read(at: PathBuf, text: &str) -> Result<Self, ConfigError> {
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
        let value = jsonc_parser::parse_to_serde_value::<Value>(text, &JSONC).map_err(|source| ConfigError::Text { config: at.clone(), source })?;
        let stated = serde_path_to_error::deserialize::<_, Option<Stated>>(Strict(value));
        let stated = stated.map_err(|source| ConfigError::Options { config: at.clone(), source })?;
        let Stated { extends, options, include, files, exclude } = stated.unwrap_or_default();
        let within = at.parent().unwrap_or_else(|| Path::new(""));
        let normal = |path: PathBuf| path.normalize_lexically().map_err(|source| ConfigError::Above { config: at.clone(), path, source });
        let json = |named: &Path| named.extension().is_some_and(|extension| extension == "json");
        let module = |named: PathBuf| {
            let file = match (named.file_name(), json(&named)) {
                (Some(_), true) => Some(named.clone()),
                (Some(_), false) => Some(named.with_added_extension("json")),
                (None, _) => None,
            };
            iter::chain(file, [named.join("tsconfig.json")])
        };
        let resolved = |spelled: String| -> Result<(String, Vec<PathBuf>), ConfigError> {
            let slashed = spelled.replace('\\', "/");
            let parts = Path::new(&slashed).components().take(2).collect::<Vec<_>>();
            let candidates = match &parts {
                [] => Vec::new(),
                [Component::Prefix(_) | Component::RootDir, ..] | [Component::CurDir | Component::ParentDir, _, ..] => {
                    let named = normal(within.join(&slashed))?;
                    let added = (!json(&named)).then_some(named.with_added_extension("json"));
                    iter::chain([named], added).collect()
                }
                [Component::CurDir | Component::ParentDir] => module(normal(within.join(&slashed))?).collect(),
                [Component::Normal(_), ..] => {
                    let named = Path::new(&slashed);
                    let packages = within.ancestors().filter(|ancestor| ancestor.file_name().is_none_or(|name| name != "node_modules"));
                    let packages = packages.map(move |ancestor| normal(ancestor.join("node_modules").join(named))).collect::<Result<Vec<_>, _>>()?;
                    packages.into_iter().flat_map(module).collect()
                }
            };
            Ok((spelled, candidates))
        };
        let extends = extends.into_iter().flatten().map(resolved).collect::<Result<Vec<_>, _>>()?;
        Ok(Self { at, extends, options, include, files, exclude })
    }

    pub fn extended(&self) -> impl Iterator<Item = &[PathBuf]> { self.extends.iter().map(|(_, candidates)| candidates.as_slice()) }
}

struct Project {
    include: Option<Vec<PathBuf>>,
    files: Option<Vec<PathBuf>>,
    exclude: Option<Vec<PathBuf>>,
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

fn fields(need: &Need) -> Vec<Field> {
    let literal = |name: &str, literal: &'static str| Field { name: name.to_owned(), typed: quote!($literal), read: quote!($literal), hidden: false };
    let addressed = match need.category {
        Category::ObjectStorage => vec![literal("forcePathStyle", "true"), literal("requestChecksumCalculation", r#""WHEN_REQUIRED""#)],
        Category::RelationalDatabase | Category::Cache | Category::KeyValue | Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy => Vec::new(),
    };
    let read = valued(need).map(|Valued { property, variable, read, hidden }| {
        let (typed, read) = match read {
            Read::Text => (quote!(string), quote!(text($(quoted(variable))))),
            Read::Port => (quote!(number), quote!(port($(quoted(variable))))),
            Read::Word(member) => (quote!($(quoted(member.to_string()))), quote!(word($(quoted(variable)), $(quoted(member.to_string()))))),
            Read::Flag => (quote!(boolean), quote!(flag($(quoted(variable))))),
        };
        Field { name: AsLowerCamelCase(property.to_string()).to_string(), typed, read, hidden }
    });
    read.chain(addressed).collect()
}

fn body(source: Option<&str>, typed: &str, found: &js::Tokens, reads: impl IntoIterator<Item = Read>, refused: &str) -> js::Tokens {
    const READ: &str = "const refused: string[] = [];
    const read = (name: string): string | undefined => {
        const value = values[name];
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
    const FLAG: &str = r#"const flag = (name: string): boolean => {
        const value = read(name);
        if (value !== undefined && value !== "true" && value !== "false") refused.push(`${name} holds ${JSON.stringify(value)}, not true or false`);
        return value === "true";
    };"#;
    let used = reads
        .into_iter()
        .map(|read| match read {
            Read::Text => TEXT,
            Read::Port => PORT,
            Read::Word(_) => WORD,
            Read::Flag => FLAG,
        })
        .collect::<BTreeSet<_>>();
    let helpers = [TEXT, PORT, WORD, FLAG].into_iter().filter(|helper| used.contains(helper));
    quote! {
        {
            $(if let Some(source) = source => $source$['\r'])
            $READ
            $(for helper in helpers => $helper$['\r'])
            const found: $typed = $(found);
            if (refused.length > 0) $refused
            return found;
        }
    }
}

pub fn written(app: &App) -> Result<String, fmt::Error> {
    const SOURCE: &str = "const values = (globalThis as unknown as { process: { env: Record<string, string | undefined> } }).process.env;";
    let needs = app.needs.iter().map(|(key, need)| (key.as_ref(), record(need), fields(need))).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| Field { name: key.to_string(), typed: quote!(string), read: quote!(text($(quoted(&setting.variable)))), hidden: setting.secret });
    let settings = settings.collect::<Vec<_>>();
    let reads = app.needs.values().flat_map(valued).map(|valued| valued.read).chain(settings.first().map(|_| Read::Text));
    let hidden = needs.iter().flat_map(|(_, _, held)| held).chain(&settings).any(|field| field.hidden);
    let typed = needs.iter().map(|(key, interface, _)| quote!(readonly $(*key): $interface;)).chain(settings.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);)));
    let found = needs.iter().map(|(key, _, held)| (*key, literal(held.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden)), false), false));
    let found = literal(found.chain(settings.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden))), true);
    let name = &app.name;
    let refused = format!("throw new Error(`app {name} cannot read its resources: ${{refused.join(\", \")}}: start it with \\`zirbana exec {name} -- <command>\\``);");
    let read = match (needs.is_empty(), settings.is_empty()) {
        (true, true) => quote!(({})),
        (false, _) | (_, false) => body(Some(SOURCE), "Resources", &found, reads, &refused),
    };
    let fixtures = app.needs.iter().map(|(key, need)| quote!($(key.as_ref()): $(need.request.to_string()),));
    let tokens: js::Tokens = quote! {
        $(format!("// {}", header(app)))
        $(if hidden => $['\n']$SEALED)
        $(for (interface, need) in records(app) =>
            $['\n']
            export interface $interface $(block(fields(need).into_iter().map(|field| quote!(readonly $(field.name): $(field.typed);)))))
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
    let Interface { instance: (_, member), limit: _, dot: _, endings: _, properties } = interface(category);
    let variables = properties.iter().map(|property| (*property, property.to_string())).collect();
    let need = Need { category, member, request: Value::Null, variable: String::new(), variables };
    let named = record(&need);
    let reader = AsLowerCamelCase(&named).to_string();
    let held = fields(&need);
    let found = literal(held.iter().map(|field| (field.name.as_str(), field.read.clone(), field.hidden)), true);
    let refused = format!("throw new Error(`{category} values cannot be read: ${{refused.join(\", \")}}`);");
    let read = body(None, &named, &found, valued(&need).map(|valued| valued.read), &refused);
    let tokens = quote! {
        $(if held.iter().any(|field| field.hidden) => $SEALED$['\n'])
        export interface $(&named) $(block(held.iter().map(|field| quote!(readonly $(&field.name): $(&field.typed);))))
        $['\n']
        export const $(&reader) = (values: { readonly [key: string]: string }): $(&named) => $read;
    };
    ([named, reader], tokens)
}

pub fn path(folder: &Path, configs: &BTreeMap<PathBuf, Config>) -> Result<PathBuf, ConfigError> {
    fn chained<'map>(config: &'map Config, configs: &'map BTreeMap<PathBuf, Config>, seen: &[&'map Path]) -> Result<Vec<&'map Config>, ConfigError> {
        let bases = config.extends.iter().map(|(extends, candidates)| {
            let unresolved = move || ConfigError::Unresolved { config: config.at.clone(), extends: extends.clone() };
            let (at, extended) = candidates.iter().find_map(move |candidate| configs.get_key_value(candidate)).ok_or_else(unresolved)?;
            if seen.contains(&at.as_path()) {
                return Err(ConfigError::Unplaced { config: at.clone(), fault: Unplaced::Circular });
            }
            chained(extended, configs, &[seen, slice::from_ref(&at.as_path())].concat())
        });
        let bases = bases.collect::<Result<Vec<_>, _>>()?;
        Ok(iter::chain(bases.into_iter().flatten(), [config]).collect())
    }
    fn matched(globs: &[&[u8]], file: &[&[u8]], mode: Usage) -> bool {
        const PACKAGES: [&[u8]; 3] = [b"node_modules", b"bower_components", b"jspm_packages"];
        let guarded = matches!(mode, Usage::Files);
        let package = |part: &[u8]| guarded && PACKAGES.iter().any(move |listed| part.eq_ignore_ascii_case(listed));
        let hidden = |part: &[u8]| guarded && part.first() == Some(&b'.');
        match (globs, file) {
            (_, []) => globs.iter().all(|glob| matches!(*glob, b"**")),
            ([], [_, ..]) => !guarded,
            ([b"**", rest @ ..], [part, tail @ ..]) => matched(rest, file, mode) || (!(hidden(part) || package(part)) && matched(globs, tail, mode)),
            ([glob, rest @ ..], [part, tail @ ..]) if !glob.iter().any(|byte| b"*?".contains(byte)) => glob == part && matched(rest, tail, mode),
            ([glob, rest @ ..], [part, tail @ ..]) => {
                let starred = matches!(glob.first(), Some(b'*' | b'?'));
                !(package(part) || (starred && hidden(part))) && fitted(glob, part) && matched(rest, tail, mode)
            }
        }
    }
    fn fitted(glob: &[u8], part: &[u8]) -> bool {
        match (glob, part) {
            ([], []) => true,
            ([b'*', rest @ ..], _) => fitted(rest, part) || matches!(part, [_, after @ ..] if fitted(glob, after)),
            ([b'?', rest @ ..], [_, after @ ..]) => {
                let continued = after.iter().take_while(|byte| **byte & 0b1100_0000 == 0b1000_0000).count();
                fitted(rest, after.get(continued..).unwrap_or_default())
            }
            ([wanted, rest @ ..], [found, after @ ..]) => wanted == found && fitted(rest, after),
            ([_, ..], []) | ([], [_, ..]) => false,
        }
    }
    fn parts(path: &Path) -> Vec<&[u8]> { path.components().map(|component| component.as_os_str().as_encoded_bytes()).collect() }
    let normal = folder.normalize_lexically().map_err(|source| ConfigError::Above { config: folder.to_owned(), path: folder.to_owned(), source })?;
    let file = |root: &Path| root.join("zirbana/resources.ts");
    let fits = |pattern: &Path, target: &Path, usage: Usage| {
        let components = parts(pattern);
        let implicit = components.last().is_some_and(|last| !last.iter().any(|byte| b".*?".contains(byte)));
        let spread: &[&[u8]] = if implicit { &[b"**", b"*"] } else { &[] };
        match (&components, usage) {
            ([.., b"**"], Usage::Files) => false,
            ([..], Usage::Files | Usage::Exclude) => matched(&[components.as_slice(), spread].concat(), &parts(target), usage),
        }
    };
    let everything = [normal.join("**/*")];
    let holds = |project: &Project, target: &Path| {
        let include: &[PathBuf] = match (&project.include, &project.files) {
            (Some(stated), _) => stated,
            (None, Some(_)) => &[],
            (None, None) => &everything,
        };
        let listed = project.files.iter().flatten().any(move |stated| stated == target);
        let included = include.iter().any(move |pattern| fits(pattern, target, Usage::Files));
        listed || (included && !project.exclude.iter().flatten().any(move |pattern| fits(pattern, target, Usage::Exclude)))
    };
    let names = configs.keys().filter(|config| config.parent() == Some(folder)).filter_map(|config| config.file_name());
    let projects = Config::projects(folder, names).filter_map(|config| configs.get_key_value(&config)).map(|(at, config)| {
        let chain = chained(config, configs, &[at.as_path()])?;
        let resolved = |declared: &Config, spelled: &String| {
            let spelled = spelled.replace('\\', "/");
            let within = declared.at.parent().unwrap_or(&normal);
            let configured = spelled.strip_prefix("${configDir}").map(|rest| normal.join(rest.trim_start_matches('/')));
            let path = configured.unwrap_or_else(move || within.join(&spelled));
            path.normalize_lexically().map_err(|source| ConfigError::Above { config: declared.at.clone(), path, source })
        };
        let last = |field: fn(&Config) -> Option<&Vec<String>>| {
            let stated = chain.iter().rev().find_map(|declared| field(declared).map(move |items| (declared, items)));
            stated.map(|(declared, items)| items.iter().map(move |spelled| resolved(declared, spelled)).collect::<Result<Vec<_>, _>>()).transpose()
        };
        let root = chain.iter().rev().find_map(|declared| Some((declared, declared.options.as_ref()?.root.as_ref()?)));
        let root = root.and_then(|(declared, stated)| stated.as_ref().map(move |spelled| resolved(declared, spelled))).transpose()?;
        let include = last(|stated| stated.include.as_ref())?;
        let files = last(|stated| stated.files.as_ref())?;
        let exclude = last(|stated| stated.exclude.as_ref())?;
        Ok((at, root.unwrap_or_else(|| normal.clone()), Project { include, files, exclude }))
    });
    let projects = projects.collect::<Result<Vec<_>, ConfigError>>()?;
    let entered = |project: &Project, root: &Path| {
        let single = |entry: &&PathBuf| {
            let wild = entry.as_os_str().as_encoded_bytes().iter().any(|byte| b"*?".contains(byte));
            entry.file_name().is_some_and(|name| name.as_encoded_bytes().contains(&b'.')) && !wild
        };
        iter::chain(project.files.iter().flatten(), project.include.iter().flatten().filter(single)).any(move |entry| entry.starts_with(root))
    };
    let counts = |root: &Path, project: &Project| root.starts_with(&normal) && (holds(project, &file(root)) || entered(project, root));
    let counted = projects.iter().filter(|(_, root, project)| counts(root, project)).map(|(_, root, _)| root);
    let place = counted.min_by_key(|root| Reverse(root.components().count())).unwrap_or(&normal);
    let refused = projects.iter().find(|(_, root, project)| (counts(root, project) || holds(project, &file(place))) && !place.starts_with(root));
    match refused {
        Some((config, root, _)) => Err(ConfigError::Roots { config: (*config).clone(), root: root.clone(), place: place.clone() }),
        None => Ok(file(place)),
    }
}
