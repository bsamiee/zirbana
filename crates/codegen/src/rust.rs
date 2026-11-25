//! The module an app on the `rust` base reads its resources through, `backend/mod.rs` (decisions 344, 472, and 499).
//!
//! It holds, from `std` alone, one record per category its app requests, a queue's and a stream's generic over the word of its member (decision
//! 376), `Resources` over them, `resources()`, which reads every variable at its call and fails once naming each one missing or malformed (decision
//! 297), each record's `read` over any lookup of a property's name, which a fixture answers (decision 503), and `fixtures`, each share's request in
//! its document form (decision 296). Each record holding a password, a URL, a key, or a secret writes its `Debug` by hand, leaving that field out
//! (decision 500).

use std::collections::{BTreeMap, BTreeSet};

use genco::lang::{Rust, rust};
use genco::tokens::{FormatInto, quoted};
use genco::{quote, quote_in};
use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use zirbana_catalog::{Category, Member, Property, secret};
use zirbana_types::Key;

use crate::{App, CodegenError, Need, Needed};

/// What a field of a record holds: a property's variable read as text, as a port, or as the word of its record's member, or `true`, a literal of
/// the file.
#[derive(Clone, Copy)]
enum Held {
    Text(Property),
    Port(Property),
    Word(Property),
    Literal,
}

/// A field of a record: its name, what it holds, and whether a printed record hides it.
struct Field {
    name: String,
    held: Held,
    hidden: bool,
}

/// A record of the file: its type's name and what it holds, its fields, and the member whose word it is generic over, where it holds one.
struct Record {
    name: String,
    gives: String,
    fields: Vec<Field>,
    word: Option<Member>,
}

/// A key of `needs` or a setting as `Resources` holds it: its doc comment, its field's name, the type it holds, how `resources()` builds it, and
/// whether `Debug` hides it.
struct Entry {
    doc: String,
    name: String,
    typed: rust::Tokens,
    read: rust::Tokens,
    hidden: bool,
}

/// The record a need's values fill: its category's, or a process's (decision 533), each field by its property in snake case, then a bucket's
/// path-style addressing as a literal (decision 502).
impl From<&Need> for Record {
    fn from(value: &Need) -> Self {
        let shared = match &value.needed {
            Needed::Share { category, member, request: _ } => Some((*category, *member)),
            Needed::Process => None,
        };
        let read = value.variables.iter().map(|(property, _)| {
            let held = match property {
                Property::Port => Held::Port(*property),
                Property::Store => Held::Word(*property),
                Property::Host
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
                | Property::Retention => Held::Text(*property),
            };
            Field { name: AsSnakeCase(property.to_string()).to_string(), held, hidden: secret(*property) }
        });
        let addressed = matches!(shared, Some((Category::ObjectStorage, _))).then(|| Field { name: "force_path_style".to_owned(), held: Held::Literal, hidden: false });
        let fields = read.chain(addressed).collect::<Vec<_>>();
        let word = shared.filter(|_| fields.iter().any(|field| matches!(field.held, Held::Word(_)))).map(|(_, member)| member);
        let (name, gives) = match (shared, word) {
            (Some((category, _)), Some(_)) => (category.to_string(), format!("requesting a share of `{category}` gives, `Store` being the word of the member its request resolved to")),
            (Some((category, _)), None) => (category.to_string(), format!("requesting a share of `{category}` gives")),
            (None, _) => ("process".to_owned(), "naming another app's process gives".to_owned()),
        };
        Self { name: AsUpperCamelCase(name).to_string(), gives, fields, word }
    }
}

/// The text of a record: its type, `read` and the builder `resources()` calls, and its `Debug`, written by hand where it hides a field.
impl FormatInto<Rust> for &Record {
    fn format_into(self, tokens: &mut rust::Tokens) {
        let Record { name, gives, fields, word } = self;
        let parameter = if word.is_some() { quote!(<Store>) } else { quote!() };
        let bounded = if word.is_some() { quote!(<Store: Default + fmt::Display>) } else { quote!() };
        let hidden = fields.iter().any(|field| field.hidden);
        let read = |held: Held| match held {
            Held::Text(property) | Held::Port(property) | Held::Word(property) => Some(property),
            Held::Literal => None,
        };
        let built = match fields.iter().find_map(|field| read(field.held)) {
            Some(property) => format!("/// Builds the record from `lookup`, which answers each value by its property's name (`{property}`), as a fixture does."),
            None => "/// Builds the record from `lookup`, which answers each value by its property's name, as a fixture does.".to_owned(),
        };
        let typed = |held: Held| match held {
            Held::Text(_) => quote!(String),
            Held::Port(_) => quote!(NonZero<u16>),
            Held::Word(_) => quote!(Store),
            Held::Literal => quote!(bool),
        };
        let of = |held: Held| match held {
            Held::Text(property) => quote!(read.text(prefix, $(quoted(property.to_string())))),
            Held::Port(property) => quote!(read.port(prefix, $(quoted(property.to_string())))),
            Held::Word(property) => quote!(read.word(prefix, $(quoted(property.to_string())))),
            Held::Literal => quote!(true),
        };
        let documented = |held: Held| read(held).map_or_else(|| "/// Path-style addressing, which an S3 client takes at any host name.".to_owned(), |property| format!("/// Property `{property}`."));
        let shown = fields.iter().filter(|field| !field.hidden);
        quote_in! { *tokens =>
            $(format!("/// What a key of `needs` {gives}."))
            #[derive($(if !hidden => Debug,$[' '])Clone, PartialEq, Eq)]
            pub struct $name$(parameter.clone()) {
                $(for field in fields => $(documented(field.held))$['\r']pub $(&field.name): $(typed(field.held)),$['\r'])
            }

            impl$(bounded) $name$(parameter.clone()) {
                $built
                $("///")
                $("/// # Errors")
                $("///")
                $("/// [`Unset`] names every property `lookup` lacks or holds malformed.")
                pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Unset> {
                    let mut read = Read { lookup, faults: Vec::new() };
                    let found = Self::of(&mut read, "");
                    read.done(found)
                }

                fn of(read: &mut Read<impl Fn(&str) -> Option<String>>, prefix: &str) -> Self {
                    Self {
                        $(for field in fields => $(&field.name): $(of(field.held)),$['\r'])
                    }
                }
            }
            $(if hidden =>
                $['\n']
                impl$(if word.is_some() => <Store: fmt::Debug>) fmt::Debug for $name$(parameter) {
                    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.debug_struct($(quoted(name)))$(for field in shown => .field($(quoted(&field.name)), &self.$(&field.name))).finish_non_exhaustive()
                    }
                }
            )
        }
    }
}

/// The module of `app`, byte for byte: its header, each word type a record reads, each record, `Resources`, `resources()`, `Unset`, the lookup
/// that keeps each fault, and `fixtures`.
///
/// # Errors
/// A key of `needs` or a setting no Rust field spells, and `genco`'s, where it refuses the tokens as a stream it cannot format.
pub fn written(app: &App) -> Result<String, CodegenError> {
    const UNSET: &str = "impl fmt::Debug for Unset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl error::Error for Unset {}

/// A lookup of each value by its name, and each value it lacks or holds malformed.
struct Read<L> {
    lookup: L,
    faults: Vec<String>,
}";
    // The lookup's helpers, each written where a field reads it, so the file holds no code it never runs.
    const HELD: &str = r#"fn held(&mut self, name: &str) -> Option<String> {
        let held = (self.lookup)(name);
        if held.is_none() {
            self.faults.push(format!("{name} is not set"));
        }
        held
    }"#;
    const TEXT: &str = r#"fn text(&mut self, prefix: &str, name: &str) -> String {
        self.held(&format!("{prefix}{name}")).unwrap_or_default()
    }"#;
    const PORT: &str = r#"fn port(&mut self, prefix: &str, name: &str) -> NonZero<u16> {
        let name = format!("{prefix}{name}");
        let held = self.held(&name);
        let port = held.as_deref().filter(|text| !text.starts_with(['0', '+'])).and_then(|text| text.parse().ok());
        if let (Some(text), None) = (&held, port) {
            self.faults.push(format!("{name} holds {text:?}, not a port from 1 to 65535"));
        }
        port.unwrap_or(NonZero::<u16>::MIN)
    }"#;
    const WORD: &str = r#"fn word<Word: Default + fmt::Display>(&mut self, prefix: &str, name: &str) -> Word {
        let name = format!("{prefix}{name}");
        let word = Word::default();
        if let Some(text) = self.held(&name).filter(|text| *text != word.to_string()) {
            self.faults.push(format!("{name} holds {text:?}, not \"{word}\""));
        }
        word
    }"#;
    const DONE: &str = "fn done<T>(self, found: T) -> Result<T, Unset> {
        if self.faults.is_empty() { Ok(found) } else { Err(Unset(self.faults)) }
    }";
    let name = &app.name;
    // A key's name as a field: its words in snake case, a raw identifier where Rust takes no plain one, and refused where it takes neither, as `syn`
    // parses an identifier.
    let spelled = |key: &Key| {
        let field = AsSnakeCase(key.as_ref()).to_string();
        let parsed = syn::parse_str::<syn::Ident>(&field).or_else(|_keyword| syn::parse_str::<syn::Ident>(&format!("r#{field}")));
        parsed.map(|ident| ident.to_string()).map_err(|source| CodegenError::Unspelled { key: key.clone(), source })
    };
    let records = app.needs.values().map(|need| (Record::from(need), need)).collect::<Vec<_>>();
    let words = records.iter().filter_map(|(record, _)| record.word).collect::<BTreeSet<_>>();
    let needs = app.needs.keys().zip(&records).map(|(key, (record, need))| {
        // Every variable of a need is its key's own followed by its property (decision 331), so the key's own reads off any of them.
        let prefix = need.variables.first().and_then(|(property, variable)| variable.strip_suffix(&property.to_string()));
        let typed = quote!($(&record.name)$(if let Some(word) = record.word => <$(AsUpperCamelCase(word.to_string()).to_string())>));
        let read = prefix.map_or_else(|| quote!($(&record.name)::of(&mut read, "")), |prefix| quote!($(&record.name)::of(&mut read, $(quoted(prefix)))));
        Ok(Entry { doc: format!("/// Key `{key}` of `needs`."), name: spelled(key)?, typed, read, hidden: false })
    });
    let settings = app.settings.iter().map(|(key, setting)| {
        let read = quote!(read.text("", $(quoted(&setting.variable))));
        let doc = format!("/// Setting `{key}`, read from `{}`.", setting.variable);
        Ok(Entry { doc, name: spelled(key)?, typed: quote!(String), read, hidden: setting.secret })
    });
    let entries = needs.chain(settings).collect::<Result<Vec<_>, CodegenError>>()?;
    let fields = records.iter().flat_map(|(record, _)| &record.fields).collect::<Vec<_>>();
    let reads = |form: fn(Held) -> bool| fields.iter().any(|field| form(field.held));
    let ported = reads(|held| matches!(held, Held::Port(_)));
    let helpers = [
        (HELD, !entries.is_empty()),
        (TEXT, reads(|held| matches!(held, Held::Text(_))) || !app.settings.is_empty()),
        (PORT, ported),
        (WORD, reads(|held| matches!(held, Held::Word(_)))),
        (DONE, true),
    ];
    let helpers = helpers.into_iter().filter_map(|(helper, read)| read.then_some(helper));
    let types = records.iter().map(|(record, _)| (record.name.as_str(), record)).collect::<BTreeMap<_, _>>();
    let hidden = entries.iter().any(|entry| entry.hidden);
    let shown = entries.iter().filter(|entry| !entry.hidden);
    let imports = if ported { "use std::{env, error, fmt, num::NonZero};" } else { "use std::{env, error, fmt};" };
    let fixtures = app.needs.iter().filter_map(|(key, need)| match &need.needed {
        Needed::Share { category: _, member: _, request } => {
            let text = request.to_string();
            // The fewest hashes of a raw string that holds the text, one past the longest run after a quote, as `clippy::needless_raw_string_hashes`
            // asks of an app.
            let hashes = "#".repeat(text.split('"').skip(1).map(|after| after.len() - after.trim_start_matches('#').len()).max().unwrap_or_default() + 1);
            Some(quote! {
                $(format!("/// Key `{key}` of `needs`."))
                pub const $(AsShoutySnakeCase(key.as_ref()).to_string()): &str = $(format!("r{hashes}\"{text}\"{hashes}"));
            })
        }
        Needed::Process => None,
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let tokens: rust::Tokens = quote! {
        $(format!("// Generated by zirbana from the declaration of app `{name}` at each command that starts from the definition: change the declaration, never this file."))
        $(format!("//! What app `{name}` requested in its declaration, read from the variables the engine sets."))
        #![allow(dead_code, reason = "an app reads the part of its requests it uses")]

        $imports
        $(for word in &words =>
            $['\n']
            $(format!("/// The word `{word}`, of the member a queue or a stream resolved to."))
            #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
            pub struct $(AsUpperCamelCase(word.to_string()).to_string());

            impl fmt::Display for $(AsUpperCamelCase(word.to_string()).to_string()) {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str($(quoted(word.to_string())))
                }
            }
        )
        $(for record in types.values() => $['\n']$(*record))

        $(format!("/// What app `{name}` requested, one field per key of its `needs` and per setting."))
        #[derive($(if !hidden => Debug,$[' '])Clone, PartialEq, Eq)]
        pub struct Resources $(if entries.is_empty() => {}) $(if !entries.is_empty() =>
            {
                $(for entry in &entries => $(&entry.doc)$['\r']pub $(&entry.name): $(&entry.typed),$['\r'])
            }
        )
        $(if hidden =>
            $['\n']
            impl fmt::Debug for Resources {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct("Resources")$(for entry in shown => .field($(quoted(entry.name.trim_start_matches("r#"))), &self.$(&entry.name))).finish_non_exhaustive()
                }
            }
        )

        $(format!("/// Reads every variable of app `{name}` as it stands at this call."))
        $("///")
        $("/// # Errors")
        $("///")
        $("/// [`Unset`] names every variable missing or malformed.")
        pub fn resources() -> Result<Resources, Unset> {
            let $(if !entries.is_empty() => mut$[' '])read = Read { lookup: |name: &str| env::var(name).ok(), faults: Vec::new() };
            let found = Resources $(if entries.is_empty() => {};) $(if !entries.is_empty() =>
                {
                    $(for entry in &entries => $(&entry.name): $(&entry.read),$['\r'])
                };
            )
            read.done(found)
        }

        $(format!("/// Each variable of app `{name}` missing or malformed, or each property a lookup lacks or holds malformed, printed as one sentence."))
        pub struct Unset(Vec<String>);

        impl fmt::Display for Unset {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, $(quoted(format!("app {name} cannot read its resources: {{}}: start it with `zirbana exec {name} -- <command>`"))), self.0.join(", "))
            }
        }

        $("/// Its sentence, which `main` returning it prints.")
        $UNSET

        impl<L: Fn(&str) -> Option<String>> Read<L> {
            $(for helper in helpers join ($['\n']) => $helper)
        }

        $("/// Each key's request in its document form, which a fixture of crate `zirbana` starts.")
        pub mod fixtures $(if fixtures.is_empty() => {}) $(if !fixtures.is_empty() =>
            {
                $(for fixture in fixtures => $fixture$['\r'])
            }
        )
    };
    Ok(tokens.to_file_string()?)
}
