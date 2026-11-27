use core::{fmt, iter};
use std::collections::BTreeSet;

use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use zirbana_types::Category;

use crate::{App, Need, Read, Valued, header, record, records, valued};

// --- [MODELS] --------------------------------------------------------------------------

struct Field {
    doc: String,
    name: String,
    typed: rust::Tokens,
    built: rust::Tokens,
    hidden: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn structure(doc: &str, name: &str, fields: &[Field]) -> rust::Tokens {
    let hidden = fields.iter().any(|field| field.hidden);
    let shown = fields.iter().filter(|field| !field.hidden);
    quote! {
        $doc
        #[derive($(if !hidden => Debug,$[' '])Clone, PartialEq, Eq)]
        pub struct $name $(if fields.is_empty() { {} } else {
            {
                $(for field in fields => $(&field.doc)$['\r']pub $(&field.name): $(&field.typed),$['\r'])
            }
        })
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

#[expect(clippy::literal_string_with_formatting_args, reason = "Each such literal is a `format!` call of the module this writes, which genco prints as its tokens")]
pub fn written(app: &App) -> Result<String, fmt::Error> {
    fn declared(name: &str, need: &Need) -> rust::Tokens {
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
        quote! {
            $(structure(&format!("/// What a key of `needs` requesting a share of `{}` gives.", need.category), name, &fields))

            impl $name {
                $("/// Builds the record from `lookup`, which answers each value by its property's name, the last words of its variable (`POOL_URL` of `ZIRBANA_DB_POOL_URL`), as a fixture does.")
                $("///")
                $("/// # Errors")
                $("///")
                $("/// [`Unset`] names every property `lookup` lacks or holds malformed.")
                pub fn read(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, Unset> {
                    let mut read = Read { lookup: &|name: &str| lookup(name).ok_or(env::VarError::NotPresent), faults: Vec::new() };
                    let found = Self::of(&mut read, "");
                    read.done(found)
                }

                fn of(read: &mut Read<'_>, prefix: &str) -> Self {
                    Self {
                        $(for field in &fields => $(&field.name): $(&field.built),$['\r'])
                    }
                }
            }
        }
    }
    let name = &app.name;
    let (needs, fixtures): (Vec<_>, Vec<_>) = app
        .needs
        .iter()
        .map(|(key, need)| {
            let typed = record(need);
            let built = quote!($(&typed)::of(&mut read, $(quoted(format!("{}_", need.variable)))));
            let doc = format!("/// Key `{key}` of `needs`.");
            let (constant, request) = (AsShoutySnakeCase(key.as_ref()).to_string(), quoted(need.request.to_string()));
            let fixture = quote! {
                $(&doc)
                pub const $constant: super::Fixture<super::$(&typed)> = ($request, super::$(&typed)::read);
            };
            let field = Field { doc, name: AsSnakeCase(key.as_ref()).to_string(), typed: quote!($typed), built, hidden: false };
            (field, fixture)
        })
        .unzip();
    let settings = app.settings.iter().map(|(key, setting)| Field {
        doc: format!("/// Setting `{key}`, read from `{}`.", setting.variable),
        name: AsSnakeCase(key.as_ref()).to_string(),
        typed: quote!(String),
        built: quote!(read.text("", $(quoted(&setting.variable)))),
        hidden: setting.secret,
    });
    let entries = iter::chain(needs, settings).collect::<Vec<_>>();
    let words = app.needs.values().flat_map(valued).filter_map(|Valued { property: _, variable: _, read, hidden: _ }| match read {
        Read::Word(member) => Some((AsUpperCamelCase(member.to_string()).to_string(), member)),
        Read::Text | Read::Port | Read::Flag => None,
    });
    let words = words.collect::<BTreeSet<_>>();
    let tokens: rust::Tokens = quote! {
        $(format!("// {}", header(app)))
        $(format!("//! What app `{name}` requested in its declaration, read from the variables the engine sets."))
        #![allow(dead_code, reason = "an app reads the part of its requests it uses")]

        use std::{env, error, fmt, num::NonZero};
        $(for (typed, word) in &words =>
            $['\n']
            $(format!("/// The word `{word}`, of the member a queue or a stream sits on."))
            #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
            pub struct $typed;

            impl fmt::Display for $typed {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str($(quoted(word.to_string())))
                }
            }
        )
        $(for (typed, need) in records(app) => $['\n']$(declared(&typed, need)))

        $(structure(&format!("/// What app `{name}` requested, one field per key of its `needs` and per setting."), "Resources", &entries))

        $(format!("/// Reads every variable of app `{name}` as it stands at this call."))
        $("///")
        $("/// # Errors")
        $("///")
        $("/// [`Unset`] names every variable missing or malformed.")
        pub fn resources() -> Result<Resources, Unset> {
            let $(if !entries.is_empty() => mut$[' '])read = Read { lookup: &|name: &str| env::var(name), faults: Vec::new() };
            let found = Resources $(if entries.is_empty() { {} } else {
                {
                    $(for entry in &entries => $(&entry.name): $(&entry.built),$['\r'])
                }
            });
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
        impl fmt::Debug for Unset {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }

        impl error::Error for Unset {}

        $("/// A key's request in its document form, which a fixture of crate `zirbana` starts, and its record's `read`.")
        pub type Fixture<R> = (&'static str, fn(&dyn Fn(&str) -> Option<String>) -> Result<R, Unset>);

        $("/// A lookup of each value by its name, and each value it lacks or holds malformed.")
        struct Read<'lookup> {
            lookup: &'lookup dyn Fn(&str) -> Result<String, env::VarError>,
            faults: Vec<String>,
        }

        impl Read<'_> {
            fn held(&mut self, prefix: &str, name: &str) -> (String, Option<String>) {
                let name = format!("{prefix}{name}");
                let fault = match (self.lookup)(&name) {
                    Ok(held) => return (name, Some(held)),
                    Err(env::VarError::NotPresent) => format!("{name} is not set"),
                    Err(env::VarError::NotUnicode(held)) => format!("{name} holds \"{}\", not UTF-8 text", held.display()),
                };
                self.faults.push(fault);
                (name, None)
            }

            fn text(&mut self, prefix: &str, name: &str) -> String {
                self.held(prefix, name).1.unwrap_or_default()
            }

            fn port(&mut self, prefix: &str, name: &str) -> NonZero<u16> {
                let (name, held) = self.held(prefix, name);
                let port = held.as_deref().filter(|text| !text.starts_with(['0', '+'])).and_then(|text| text.parse().ok());
                if let (Some(text), None) = (&held, port) {
                    self.faults.push(format!("{name} holds {text:?}, not a port from 1 to 65535"));
                }
                port.unwrap_or(NonZero::<u16>::MIN)
            }

            fn word<Word: Default + fmt::Display>(&mut self, prefix: &str, name: &str) -> Word {
                let (name, held) = self.held(prefix, name);
                let word = Word::default();
                if let Some(text) = held.filter(|text| *text != word.to_string()) {
                    self.faults.push(format!("{name} holds {text:?}, not \"{word}\""));
                }
                word
            }

            fn flag(&mut self, prefix: &str, name: &str) -> bool {
                let (name, held) = self.held(prefix, name);
                if let Some(text) = held.as_ref().filter(|text| *text != "true" && *text != "false") {
                    self.faults.push(format!("{name} holds {text:?}, not true or false"));
                }
                held.is_some_and(|text| text == "true")
            }

            fn done<T>(self, found: T) -> Result<T, Unset> {
                if self.faults.is_empty() { Ok(found) } else { Err(Unset(self.faults)) }
            }
        }

        $("/// One `Fixture` per key of `needs`.")
        pub mod fixtures $(if fixtures.is_empty() { {} } else {
            {
                $(for fixture in fixtures => $fixture$['\r'])
            }
        })
    };
    tokens.to_file_string()
}
