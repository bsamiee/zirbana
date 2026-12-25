use std::collections::HashSet;

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::resource::connection::{Encoding, Interface, Property};
use zirbana::resource::postgres::Setting;

use crate::location::Library;
use crate::messages::{Body, Definition, Type, distinct};
use crate::variables::{LIBRARY, Record, Typed, Variables, WHOLE, formatted, passage};

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn scalar(encoding: Encoding) -> &'static str {
    match encoding {
        Encoding::Text => "string",
        Encoding::Secret => "Secret",
        Encoding::Port => "int",
        Encoding::Flag => "bool",
        Encoding::Integer => "long",
    }
}

fn declaration(record: Record) -> csharp::Tokens {
    let Record { interface, is_public } = record;
    let name = &format!("{interface}Connection");
    let roles = match interface {
        _ if is_public => "",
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
        $(for (property, field) in fields => $(field.doc.map(|doc| format!(r#"/// <param name="{property}">{doc}</param>"#)))$['\r'])
        public sealed record $name(
            $(for (property, field) in fields join (,$['\r']) => $(scalar(field.encoding)) $property))$roles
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

fn annotated(typed: &Type<'_>) -> String {
    let sole = |names: Vec<String>| names.into_iter().unique().exactly_one().unwrap_or_else(|_| "JsonElement".to_owned());
    match typed {
        Type::String => "string".to_owned(),
        Type::Number => "double".to_owned(),
        Type::Integer => "long".to_owned(),
        Type::Boolean => "bool".to_owned(),
        Type::Null => "JsonElement?".to_owned(),
        Type::Constant(values) => {
            let kinds = values.iter().map(|value| match value {
                Setting::Text(_) => "string".to_owned(),
                Setting::Integer(_) => "long".to_owned(),
                Setting::Boolean(_) => "bool".to_owned(),
            });
            sole(kinds.collect())
        }
        Type::List(item) => format!("IReadOnlyList<{}>", annotated(item)),
        Type::Union(members) => {
            let (nulls, stated): (Vec<_>, Vec<_>) = members.iter().partition(|member| matches!(member, Type::Null));
            let held = sole(stated.into_iter().map(annotated).collect());
            if nulls.is_empty() { held } else { optional(held) }
        }
        Type::Record(name) => name.clone(),
        Type::Alias { target, .. } => annotated(target),
    }
}

fn optional(typed: String) -> String { if typed.ends_with('?') { typed } else { format!("{typed}?") } }

fn definition(Definition { name, description, body }: &Definition<'_>) -> Option<csharp::Tokens> {
    const MEMBERS: [&str; 10] = ["Clone", "EqualityContract", "Equals", "Finalize", "GetHashCode", "GetType", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ToString"];
    let Body::Record(fields) = body else { return None };
    let summary = |text: &Option<String>| text.as_ref().map(|text| format!("/// <summary>{}</summary>", text.replace('&', "&amp;").replace('<', "&lt;")));
    let mut taken = MEMBERS.into_iter().chain([name.as_str()]).map(ToOwned::to_owned).collect::<HashSet<_>>();
    let properties = fields.iter().map(|field| {
        let property = AsUpperCamelCase(field.key).to_string();
        let property = if property.starts_with(char::is_alphabetic) { property } else { format!("_{property}") };
        (distinct(&mut taken, &property), field)
    });
    let properties = &properties.collect_vec();
    Some(quote! {
        $(summary(description))
        public sealed record $name
        {
            $(for (property, field) in properties join ($['\n']) =>
                $(summary(&field.description))
                [JsonPropertyName($(Value::from(field.key).to_string()))$(if !field.is_required { , JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull) })]
                public $(if field.is_required { required $(annotated(&field.typed)) } else { $(optional(annotated(&field.typed))) }) $property { get; init; }
            )
        }
    })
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
    formatted(&tokens)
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
    let (_, records) = variables.shared_and_own(library);
    let (imports, reading): (Vec<_>, Vec<_>) = match library {
        Library::Referenced if variables.definitions.is_empty() => (vec!["using System;"], Vec::new()),
        Library::Referenced => (vec!["using System;", "using System.Collections.Generic;", "using System.Text.Json;", "using System.Text.Json.Serialization;"], Vec::new()),
        Library::Embedded => include_str!("csharp/Reading.cs").lines().filter(|line| !line.starts_with("namespace ")).partition(|line| line.starts_with("using ")),
    };
    let entries = variables.entries.iter().map(|entry| {
        let (typed, read) = match entry.typed {
            Typed::Value(encoding) => (scalar(encoding).to_owned(), format!("static (variables, name) => variables.{encoding}(name)")),
            Typed::Record(Record { interface, .. }) => {
                let message = entry.message.as_ref().filter(|_| library == Library::Referenced).map(|message| format!("<{}>", annotated(message)));
                let connection = format!("{interface}Connection{}", message.unwrap_or_default());
                (connection.clone(), format!("{connection}.Read"))
            }
        };
        let fixture = entry.fixture.as_ref().filter(|_| library == Library::Referenced).map(|request| format!("\"\"\"\n{request}\n\"\"\""));
        (AsUpperCamelCase(entry.key.as_ref()).to_string(), typed, entry.variable.as_ref(), read, fixture)
    });
    let entries = &entries.collect_vec();
    let messages = variables.definitions.iter().filter(|_| library == Library::Referenced).filter_map(definition);
    let body: csharp::Tokens = quote! {
        namespace Zirbana.$(AsUpperCamelCase(variables.app.as_ref()).to_string())App;
        $['\n']
        $(passage(imports))
        $['\n']
        $(for record in records => $(declaration(record))$['\n'])
        $(for message in messages => $message$['\n'])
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
        $(passage(reading))
    };
    file(&variables.heading(), body)
}
