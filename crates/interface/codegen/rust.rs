use core::fmt;
use std::collections::BTreeSet;

use genco::lang::rust;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsShoutySnakeCase, AsSnakeCase, AsUpperCamelCase};
use zirbana_document::application::{App, Need};
use zirbana_document::category::Category;

use crate::property::{Access, PropertyBinding, PropertyType, RESOURCES_HEADING, SettingBinding, fixture, form, malformed, record, records, unread, unset, valued};

// --- [MODELS] --------------------------------------------------------------------------

struct Field {
    doc: String,
    name: String,
    typed: rust::Tokens,
    built: rust::Tokens,
    hidden: bool,
}

struct Reading {
    name: String,
    read: rust::Tokens,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn found(readings: &[Reading], fields: &[Field]) -> rust::Tokens {
    let names = readings.iter().map(|reading| reading.name.as_str()).collect::<Vec<_>>();
    let single = readings.len() == 1;
    quote! {
        $(if !readings.is_empty() =>
            let ($(for name in &names join (, ) => $(*name))$(if single => ,)) = (
                $(for reading in readings => $(&reading.read),$['\r'])
            );$['\r'])
        Some(Self $(if fields.is_empty() { {} } else {
            {
                $(for field in fields => $(&field.name): $(&field.built),$['\r'])
            }
        }))
    }
}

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
pub(crate) fn written(app: &App, access: Access<'_>) -> Result<String, fmt::Error> {
    fn declared(name: &str, need: &Need<'_>) -> rust::Tokens {
        let read = valued(need).map(|PropertyBinding { property, variable: _, read, hidden }| {
            let field = AsSnakeCase(property.to_string()).to_string();
            let (typed, reading) = match read {
                PropertyType::Text => (quote!(String), quote!(read.text($(&field)))),
                PropertyType::Port => (quote!(NonZero<u16>), quote!(read.port($(&field)))),
                PropertyType::Word(member) => (quote!($(AsUpperCamelCase(member.to_string()).to_string())), quote!(read.word($(&field)))),
                PropertyType::Flag => (quote!(bool), quote!(read.flag($(&field)))),
            };
            let held = Field { doc: format!("/// Property `{property}`."), name: field.clone(), typed, built: quote!($(&field)?), hidden };
            (held, Reading { name: field, read: reading })
        });
        let (mut fields, readings): (Vec<_>, Vec<_>) = read.unzip();
        let addressed = matches!(need.category, Category::ObjectStorage).then(|| Field {
            doc: "/// Path-style addressing, which an S3 client takes at any host name.".to_owned(),
            name: "force_path_style".to_owned(),
            typed: quote!(bool),
            built: quote!(true),
            hidden: false,
        });
        fields.extend(addressed);
        let names = valued(need).map(|valued| quoted(valued.property.to_string()));
        let count = readings.len().to_string();
        let role = need.request.queue_role().map(|role| quoted(role.to_string()));
        quote! {
            $(structure(&format!("/// What a key of `needs` requesting a share of `{}` gives.", need.category), name, &fields))

            impl $name {
                $(if let Some(role) = role =>
                    pub const fn role(&self) -> &'static str {
                        $role
                    }
                    $['\n']
                )
                $("/// Builds the record from `lookup`, which answers each value by its property's name, the last words of its variable (`POOL_URL` of `ZIRBANA_DB_POOL_URL`), as a fixture does.")
                $("///")
                $("/// # Errors")
                $("///")
                $("/// [`Unset`] names every property `lookup` lacks or holds malformed.")
                pub fn read(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self, Unset> {
                    let mut read = Read { lookup: &|name: &str| lookup(name).ok_or(env::VarError::NotPresent), faults: Vec::new() };
                    let found = Self::of(&mut read, [$(for property in names join (, ) => $property)]);
                    read.done(found)
                }

                fn of(read: &mut Read<'_>, [$(for reading in &readings join (, ) => $(&reading.name))]: [&str; $count]) -> Option<Self> {
                    $(found(&readings, &fields))
                }
            }
        }
    }
    let name = app.id.name();
    let ((mut entries, mut readings), fixtures): ((Vec<_>, Vec<_>), Vec<_>) = access.needs
        .iter()
        .map(|(key, need)| {
            let typed = record(need);
            let field = AsSnakeCase(key.as_ref()).to_string();
            let read = quote!($(&typed)::of(read, [$(for valued in valued(need) join (, ) => $(quoted(valued.variable.to_string())))]));
            let doc = format!("/// Key `{key}` of `needs`.");
            let fixture = fixture(need).map(|request| {
                let constant = AsShoutySnakeCase(key.as_ref()).to_string();
                quote! {
                    $(&doc)
                    pub const $constant: super::Fixture<super::$(&typed)> = ($(quoted(request)), super::$(&typed)::read);
                }
            });
            let held = Field { doc, name: field.clone(), typed: quote!($typed), built: quote!($(&field)?), hidden: false };
            ((held, Reading { name: field, read }), fixture)
        })
        .unzip();
    let fixtures = fixtures.into_iter().flatten().collect::<Vec<_>>();
    let settings = access.settings;
    let used = access.readers;
    let set = settings.into_iter().map(|SettingBinding { key, variable, hidden }| {
        let field = AsSnakeCase(key.as_ref()).to_string();
        let held = Field { doc: format!("/// Setting `{key}`, read from `{variable}`."), name: field.clone(), typed: quote!(String), built: quote!($(&field)?), hidden };
        (held, Reading { name: field, read: quote!(read.text($(quoted(variable.to_string())))) })
    });
    let (fields, values): (Vec<_>, Vec<_>) = set.unzip();
    entries.extend(fields);
    readings.extend(values);
    let words = access.needs.iter().flat_map(|(_, need)| valued(need)).filter_map(|valued| match valued.read {
        PropertyType::Word(member) => Some((AsUpperCamelCase(member.to_string()).to_string(), member)),
        PropertyType::Text | PropertyType::Port | PropertyType::Flag => None,
    });
    let words = words.collect::<BTreeSet<_>>();
    let shown = |read: PropertyType| malformed("{name}", "{text:?}", form(read).unwrap_or("\"{word}\""));
    let tokens: rust::Tokens = quote! {
        $(format!("// {RESOURCES_HEADING}"))
        $(format!("//! What app `{name}` requested in its declaration, read from the variables the engine sets."))
        #![allow(dead_code, reason = "an app reads the part of its requests it uses")]

        use std::{env, error, fmt};
        $(if used.contains(&PropertyType::Port) => use core::num::NonZero;)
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
        $(for (typed, need) in records(&access.needs) => $['\n']$(declared(&typed, need)))

        $(structure(&format!("/// What app `{name}` requested, one field per key of its `needs` and per setting."), "Resources", &entries))

        impl Resources {
            $("/// Reads the same named values from a caller-supplied source.")
            pub fn read(lookup: &dyn Fn(&str) -> Result<String, env::VarError>) -> Result<Self, Unset> {
                let mut read = Read { lookup, faults: Vec::new() };
                let found = Self::of(&mut read);
                read.done(found)
            }

            fn of($(if readings.is_empty() { _read } else { read }): &mut Read<'_>) -> Option<Self> {
                $(found(&readings, &entries))
            }
        }

        $(format!("/// Reads every variable of app `{name}` as it stands at this call."))
        $("///")
        $("/// # Errors")
        $("///")
        $("/// [`Unset`] names every variable missing or malformed.")
        pub fn resources() -> Result<Resources, Unset> {
            Resources::read(&|name: &str| env::var(name))
        }

        $(format!("/// Each variable of app `{name}` missing or malformed, or each property a lookup lacks or holds malformed, printed as one sentence."))
        pub struct Unset(Vec<String>);

        impl fmt::Display for Unset {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, $(quoted(unread(name, "{}"))), self.0.join(", "))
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

        $("/// A lookup of each value by its name, and each value it lacks or holds malformed, each read yielding its value or, with its fault kept, none.")
        struct Read<'lookup> {
            lookup: &'lookup dyn Fn(&str) -> Result<String, env::VarError>,
            faults: Vec<String>,
        }

        impl Read<'_> {
            $(if !used.is_empty() => fn text(&mut self, name: &str) -> Option<String> {
                let fault = match (self.lookup)(name) {
                    Ok(text) => return Some(text),
                    Err(env::VarError::NotPresent) => format!($(quoted(unset("{name}")))),
                    Err(env::VarError::NotUnicode(held)) => format!($(quoted(malformed("{name}", "\"{}\"", "UTF-8 text"))), held.display()),
                };
                self.faults.push(fault);
                None
            })

            $(if used.contains(&PropertyType::Port) => fn port(&mut self, name: &str) -> Option<NonZero<u16>> {
                let text = self.text(name)?;
                let port = Some(&text).filter(|text| !text.starts_with(['0', '+'])).and_then(|text| text.parse().ok());
                port.or_else(|| {
                    self.faults.push(format!($(quoted(shown(PropertyType::Port)))));
                    None
                })
            })

            $(if used.contains(&PropertyType::Word(())) => fn word<Word: Default + fmt::Display>(&mut self, name: &str) -> Option<Word> {
                let (text, word) = (self.text(name)?, Word::default());
                if text == word.to_string() {
                    return Some(word);
                }
                self.faults.push(format!($(quoted(shown(PropertyType::Word(()))))));
                None
            })

            $(if used.contains(&PropertyType::Flag) => fn flag(&mut self, name: &str) -> Option<bool> {
                let text = self.text(name)?;
                match text.as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => {
                        self.faults.push(format!($(quoted(shown(PropertyType::Flag)))));
                        None
                    }
                }
            })

            fn done<T>(self, found: Option<T>) -> Result<T, Unset> {
                found.ok_or(Unset(self.faults))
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
