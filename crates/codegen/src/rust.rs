use core::fmt;
use std::collections::BTreeSet;

use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use zirbana_catalog::Category;

use crate::{App, Need, Read, Valued, header, records, valued};

struct Field {
    doc: String,
    name: String,
    typed: rust::Tokens,
    built: rust::Tokens,
    hidden: bool,
}

fn record(name: &str, need: &Need) -> rust::Tokens {
    let read = valued(need).map(|Valued { property, variable: _, read, hidden }| {
        let named = quoted(property.to_string());
        let (typed, built) = match read {
            Read::Text => (quote!(String), quote!(read.text(prefix, $named))),
            Read::Port => (quote!(NonZero<u16>), quote!(read.port(prefix, $named))),
            Read::Word(member) => (quote!($(AsUpperCamelCase(member.to_string()).to_string())), quote!(read.word(prefix, $named))),
            Read::Flag => (quote!(bool), quote!(read.flag(prefix, $named))),
        };
        Field { doc: format!("/// Property `{property}`."), name: AsSnakeCase(property.to_string()).to_string(), typed, built, hidden }
    });
    let addressed = matches!(need.category, Category::ObjectStorage).then(|| Field {
        doc: "/// Path-style addressing, which an S3 client takes at any host name.".to_owned(),
        name: "force_path_style".to_owned(),
        typed: quote!(bool),
        built: quote!(true),
        hidden: false,
    });
    let fields = read.chain(addressed).collect::<Vec<_>>();
    let hidden = fields.iter().any(|field| field.hidden);
    let shown = fields.iter().filter(|field| !field.hidden);
    quote! {
        $(format!("/// What a key of `needs` requesting a share of `{}` gives.", need.category))
        #[derive($(if !hidden => Debug,$[' '])Clone, PartialEq, Eq)]
        pub struct $name {
            $(for field in &fields => $(&field.doc)$['\r']pub $(&field.name): $(&field.typed),$['\r'])
        }

        impl $name {
            $("/// Builds the record from `lookup`, which answers each value by its property's name, the last words of its variable (`POOL_URL` of `ZIRBANA_DB_POOL_URL`), as a fixture does.")
            $("///")
            $("/// # Errors")
            $("///")
            $("/// [`Unset`] names every property `lookup` lacks or holds malformed.")
            pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Unset> {
                let mut read = Read { lookup: |name: &str| lookup(name).ok_or(env::VarError::NotPresent), faults: Vec::new() };
                let found = Self::of(&mut read, "");
                read.done(found)
            }

            fn of(read: &mut Read<impl Fn(&str) -> Result<String, env::VarError>>, prefix: &str) -> Self {
                Self {
                    $(for field in &fields => $(&field.name): $(&field.built),$['\r'])
                }
            }
        }
        $(if hidden =>
            $['\n']
            impl fmt::Debug for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct($(quoted(name)))$(for field in shown => .field($(quoted(&field.name)), &self.$(&field.name))).finish_non_exhaustive()
                }
            }
        )
    }
}

pub fn written(app: &App) -> Result<String, fmt::Error> {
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
    const HELD: &str = r#"fn held(&mut self, name: &str) -> Option<String> {
        match (self.lookup)(name) {
            Ok(held) => Some(held),
            Err(env::VarError::NotPresent) => {
                self.faults.push(format!("{name} is not set"));
                None
            }
            Err(env::VarError::NotUnicode(held)) => {
                self.faults.push(format!("{name} holds \"{}\", not UTF-8 text", held.display()));
                None
            }
        }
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
    const FLAG: &str = r#"fn flag(&mut self, prefix: &str, name: &str) -> bool {
        let name = format!("{prefix}{name}");
        let held = self.held(&name);
        if let Some(text) = held.as_ref().filter(|text| *text != "true" && *text != "false") {
            self.faults.push(format!("{name} holds {text:?}, not true or false"));
        }
        held.is_some_and(|text| text == "true")
    }"#;
    const DONE: &str = "fn done<T>(self, found: T) -> Result<T, Unset> {
        if self.faults.is_empty() { Ok(found) } else { Err(Unset(self.faults)) }
    }";
    let name = &app.name;
    let needs = app.needs.iter().map(|(key, need)| {
        let typed = AsUpperCamelCase(need.category.to_string()).to_string();
        let prefix = need.variables.first().and_then(|(property, variable)| variable.strip_suffix(&property.to_string()));
        let built = prefix.map_or_else(|| quote!($(&typed)::of(&mut read, "")), |prefix| quote!($(&typed)::of(&mut read, $(quoted(prefix)))));
        Field { doc: format!("/// Key `{key}` of `needs`."), name: AsSnakeCase(key.as_ref()).to_string(), typed: quote!($typed), built, hidden: false }
    });
    let settings = app.settings.iter().map(|(key, setting)| Field {
        doc: format!("/// Setting `{key}`, read from `{}`.", setting.variable),
        name: AsSnakeCase(key.as_ref()).to_string(),
        typed: quote!(String),
        built: quote!(read.text("", $(quoted(&setting.variable)))),
        hidden: setting.secret,
    });
    let entries = needs.chain(settings).collect::<Vec<_>>();
    let reads = app.needs.values().flat_map(valued).map(|valued| valued.read).chain(app.settings.keys().map(|_| Read::Text)).collect::<Vec<_>>();
    let reading = |form: fn(&Read) -> bool| reads.iter().any(form);
    let ported = reading(|read| matches!(read, Read::Port));
    let helpers = [
        (HELD, !entries.is_empty()),
        (TEXT, reading(|read| matches!(read, Read::Text))),
        (PORT, ported),
        (WORD, reading(|read| matches!(read, Read::Word(_)))),
        (FLAG, reading(|read| matches!(read, Read::Flag))),
        (DONE, true),
    ];
    let helpers = helpers.into_iter().filter_map(|(helper, read)| read.then_some(helper));
    let words = reads.iter().filter_map(|read| match read {
        Read::Word(member) => Some(*member),
        Read::Text | Read::Port | Read::Flag => None,
    });
    let words = words.collect::<BTreeSet<_>>();
    let hidden = entries.iter().any(|entry| entry.hidden);
    let shown = entries.iter().filter(|entry| !entry.hidden);
    let imports = if ported { "use std::{env, error, fmt, num::NonZero};" } else { "use std::{env, error, fmt};" };
    let fixtures = app.needs.iter().map(|(key, need)| {
        let text = need.request.to_string();
        let hashes = "#".repeat(text.split('"').skip(1).map(|after| after.len() - after.trim_start_matches('#').len()).max().unwrap_or_default() + 1);
        quote! {
            $(format!("/// Key `{key}` of `needs`."))
            pub const $(AsShoutySnakeCase(key.as_ref()).to_string()): &str = $(format!("r{hashes}\"{text}\"{hashes}"));
        }
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let tokens: rust::Tokens = quote! {
        $(format!("// {}", header(app)))
        $(format!("//! What app `{name}` requested in its declaration, read from the variables the engine sets."))
        #![allow(dead_code, reason = "an app reads the part of its requests it uses")]

        $imports
        $(for word in &words =>
            $['\n']
            $(format!("/// The word `{word}`, of the member a queue or a stream sits on."))
            #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
            pub struct $(AsUpperCamelCase(word.to_string()).to_string());

            impl fmt::Display for $(AsUpperCamelCase(word.to_string()).to_string()) {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str($(quoted(word.to_string())))
                }
            }
        )
        $(for (typed, need) in records(app) => $['\n']$(record(&typed, need)))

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
                    f.debug_struct("Resources")$(for entry in shown => .field($(quoted(&entry.name)), &self.$(&entry.name))).finish_non_exhaustive()
                }
            }
        )

        $(format!("/// Reads every variable of app `{name}` as it stands at this call."))
        $("///")
        $("/// # Errors")
        $("///")
        $("/// [`Unset`] names every variable missing or malformed.")
        pub fn resources() -> Result<Resources, Unset> {
            let $(if !entries.is_empty() => mut$[' '])read = Read { lookup: |name: &str| env::var(name), faults: Vec::new() };
            let found = Resources $(if entries.is_empty() => {};) $(if !entries.is_empty() =>
                {
                    $(for entry in &entries => $(&entry.name): $(&entry.built),$['\r'])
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

        impl<L: Fn(&str) -> Result<String, env::VarError>> Read<L> {
            $(for helper in helpers join ($['\n']) => $helper)
        }

        $("/// Each key's request in its document form, which a fixture of crate `zirbana` starts.")
        pub mod fixtures $(if fixtures.is_empty() => {}) $(if !fixtures.is_empty() =>
            {
                $(for fixture in fixtures => $fixture$['\r'])
            }
        )
    };
    tokens.to_file_string()
}
