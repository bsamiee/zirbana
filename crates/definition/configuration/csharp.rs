use genco::lang::{Csharp, csharp};
use genco::{quote, tokens::quoted};
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::connection::{Encoding, Interface, Property};
use zirbana::values::SettingValue;

use crate::discovery::Library;
use crate::messages::{Body, Messages, Syntax, unique_name};
use crate::variables::{LIBRARY, Record, VariableType, Variables, WHOLE, format_source, template};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Syntax for Csharp {
    const NUMBER: &'static str = "double";
    const INTEGER: &'static str = "long";
    const NULL: &'static str = "JsonElement?";

    fn scalar(encoding: Encoding) -> &'static str {
        match encoding {
            Encoding::Text => "string",
            Encoding::Secret => "Secret",
            Encoding::Port => "int",
            Encoding::Flag => "bool",
            Encoding::Integer => Self::INTEGER,
        }
    }

    fn constant(values: &[SettingValue]) -> csharp::Tokens {
        let encoding = |value: &SettingValue| match value {
            SettingValue::Text(_) => Encoding::Text,
            SettingValue::Integer(_) => Encoding::Integer,
            SettingValue::Boolean(_) => Encoding::Flag,
        };
        quote!($(values.iter().map(encoding).all_equal_value().map_or("JsonElement", Self::scalar)))
    }

    fn list(item: csharp::Tokens) -> csharp::Tokens { quote!(IReadOnlyList<$item>) }

    fn union(members: Vec<csharp::Tokens>, is_nullable: bool) -> csharp::Tokens {
        let held = members.into_iter().all_equal_value().unwrap_or_else(|_| quote!(JsonElement));
        if is_nullable { optional(held) } else { held }
    }

    fn definition(name: &str, description: Option<String>, body: Body<'_, Self>) -> Option<csharp::Tokens> {
        const MEMBERS: [&str; 10] = ["Clone", "EqualityContract", "Equals", "Finalize", "GetHashCode", "GetType", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ToString"];
        let Body::Record(fields) = body else { return None };
        let summary = |text: Option<String>| text.map(|text| format!("/// <summary>{}</summary>", text.replace('&', "&amp;").replace('<', "&lt;")));
        let mut taken = MEMBERS.into_iter().chain([name]).map(ToOwned::to_owned).collect();
        let properties = fields.into_iter().map(|field| {
            let property = AsUpperCamelCase(field.key).to_string();
            let property = if property.starts_with(char::is_alphabetic) { property } else { format!("_{property}") };
            (unique_name(&mut taken, &property), field)
        });
        Some(quote! {
            $(summary(description))
            public sealed record $name
            {
                $(for (property, field) in properties join ($['\n']) =>
                    $(summary(field.description))
                    [JsonPropertyName($(Value::from(field.key).to_string()))$(if !field.is_required { , JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull) })]
                    public $(if field.is_required { required $(field.annotation) } else { $(optional(field.annotation)) }) $property { get; init; }
                )
            }
        })
    }
}

fn optional(typed: csharp::Tokens) -> csharp::Tokens { if typed.to_string().is_ok_and(|text| text.ends_with('?')) { typed } else { quote!($typed?) } }

fn declaration(record: Record) -> csharp::Tokens {
    let Record { interface, public_only } = record;
    let name = &format!("{interface}Connection");
    let roles = match interface {
        _ if public_only => "",
        Interface::Queue => " : IJobSender, IJobReceiver",
        Interface::QueueSender | Interface::Stream => " : IJobSender",
        Interface::QueueReceiver => " : IJobReceiver",
        _ => "",
    };
    let fields = &record.fields().map(|field| (AsUpperCamelCase(field.property.to_string()).to_string(), field)).collect_vec();
    let is_postgres = interface.properties().contains(&Property::PoolUrl);
    let urls = fields.iter().filter(|_| is_postgres).filter_map(|(property, field)| Some((property, property.strip_suffix("Url")?, field.property == Property::PoolUrl)));
    quote! {
        $(format!("/// <summary>{}</summary>", interface.description()))
        $(for (property, field) in fields => $(field.description.map(|doc| format!(r#"/// <param name="{property}">{doc}</param>"#)))$['\r'])
        public sealed record $name(
            $(for (property, field) in fields join (,$['\r']) => $(Csharp::scalar(field.encoding)) $property))$roles
        {
            $(for (property, route, is_pooled) in urls =>
                public Secret $(route)ConnectionString => PostgresKeywords.$(if is_pooled { Pooled } else { Direct })($property, Tls);
                $['\n']
            )
            public static $name Read(Variables variables, string name) => new(
                $(for (_, field) in fields join (,$['\r']) => variables.$(field.encoding.to_string())($$$(quoted(format!("{{name}}_{}", field.property))))));
        }
    }
}

fn file(heading: &str, body: csharp::Tokens) -> String {
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {heading}"))
        $("#nullable enable")
        $("#pragma warning disable CS1573, CS1591")
        $['\n']
        $body
    };
    format_source(&tokens)
}

#[must_use]
pub fn library() -> String {
    let body = quote! {
        namespace Zirbana;
        $['\n']
        $(for record in Record::shared() join ($['\n']) => $(declaration(record)))
    };
    file(LIBRARY, body)
}

pub(crate) fn render(variables: &Variables<'_>, library: Library) -> String {
    let app = &quote!($(quoted(variables.app.as_ref())));
    let (_, records) = variables.referenced_and_embedded(library);
    let (imports, reading): (Vec<_>, Vec<_>) = match library {
        Library::Referenced if variables.entries.iter().all(|entry| entry.message.is_none()) => (vec!["using System;"], Vec::new()),
        Library::Referenced => (vec!["using System;", "using System.Collections.Generic;", "using System.Text.Json;", "using System.Text.Json.Serialization;"], Vec::new()),
        Library::Embedded => include_str!("csharp/Reading.cs").lines().filter(|line| !line.starts_with("namespace ")).partition(|line| line.starts_with("using ")),
    };
    let mut messages = Messages::default();
    let entries = variables.entries.iter().map(|entry| {
        let (typed, read): (csharp::Tokens, csharp::Tokens) = match (entry.value_type, entry.message.as_ref().filter(|_| library == Library::Referenced)) {
            (VariableType::Value(encoding), _) => (quote!($(Csharp::scalar(encoding))), quote!(static (variables, name) => variables.$(encoding.to_string())(name))),
            (VariableType::Record(Record { interface, .. }), None) => (quote!($(interface.to_string())Connection), quote!($(interface.to_string())Connection.Read)),
            (VariableType::Record(Record { interface, .. }), Some(message)) => (
                quote!(MessageConnection<$(interface.to_string())Connection, $(messages.reference(message))>),
                quote!(static (variables, name) => new($(interface.to_string())Connection.Read(variables, name))),
            ),
        };
        let fixture = entry.fixture.as_ref().filter(|_| library == Library::Referenced).map(|request| format!("\"\"\"\n{request}\n\"\"\""));
        (AsUpperCamelCase(entry.key.as_ref()).to_string(), typed, entry.variable.as_ref(), read, fixture)
    });
    let entries = &entries.collect_vec();
    let body: csharp::Tokens = quote! {
        namespace Zirbana.$(AsUpperCamelCase(variables.app.as_ref()).to_string())App;
        $['\n']
        $(template(imports))
        $['\n']
        $(for record in records => $(declaration(record))$['\n'])
        $(for definition in messages.definitions => $definition$['\n'])
        $(format!("/// <summary>{}</summary>", variables.description()))
        public sealed record ResourceValues(
            $(for (key, typed, ..) in entries join (,$['\r']) => $typed $key));
        $['\n']
        public static class Resources
        {
            $(for (key, typed, variable, read, fixture) in entries =>
                public static readonly Resource<$typed> $key =
                    new($app, $(quoted(*variable)), $read$(if let Some(request) = fixture => ,
                        $(for line in request.lines() join ($['\r']) => $line)));
                $['\n']
            )
            $(format!("/// <summary>{WHOLE}</summary>"))
            public static ResourceValues Load(Func<string, string?>? source = null)
            {
                Resource<ResourceValues> values = new($app, "ZIRBANA", static (variables, _) => new(
                    $(for (key, ..) in entries join (,$['\r']) => $key.Find(variables))));
                return source is null ? values.Read() : values.Read(source);
            }
        }
        $['\n']
        $(template(reading))
    };
    file(&variables.heading(), body)
}
