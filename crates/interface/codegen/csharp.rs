use core::fmt;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use zirbana_document::application::{App, Need};
use zirbana_document::catalog::{Member, Property};
use zirbana_document::category::Category;

use crate::property::{Access, PropertyType, RESOURCES_HEADING, SettingBinding, fixture, form, malformed, record, records, unread, unset, valued};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn printed(shown: &[&str]) -> csharp::Tokens {
    match shown {
        [] => quote!(private bool PrintMembers(StringBuilder builder) => false;),
        shown => {
            let line = format!("builder.Append($\"{}\");", shown.iter().map(|name| format!("{name} = {{{name}}}")).collect::<Vec<_>>().join(", "));
            quote! {
                private bool PrintMembers(StringBuilder builder)
                {
                    $line
                    return true;
                }
            }
        }
    }
}

#[must_use]
pub fn csharp(project: &Path) -> Option<(PathBuf, String)> {
    let stem = project.file_stem().and_then(OsStr::to_str).filter(|_| project.extension().is_some_and(|extension| extension == "csproj"))?;
    Some((project.with_file_name("zirbana/Zirbana.g.cs"), namespace(stem)))
}

#[must_use]
pub fn namespace(stem: &str) -> String {
    let trimmed = stem.trim();
    let (leading, name) = trimmed.strip_prefix('.').map_or(("", trimmed), |name| ("_", name));
    let (name, trailing) = name.strip_suffix('.').map_or((name, ""), |name| (name, "_"));
    let name = format!("{leading}{name}{trailing}");
    let segments = name.split('.').map(|segment| {
        let segment = segment.strip_prefix('@').unwrap_or(segment);
        let safe = segment.chars().map(|character| match character {
            kept if kept == '_' || kept.is_alphanumeric() => kept,
            _ => '_',
        }).collect::<String>();
        let prefix = if safe.chars().next().is_none_or(char::is_numeric) { "@_" } else { "@" };
        format!("{prefix}{safe}")
    });
    (!trimmed.is_empty()).then(|| segments.collect::<Vec<_>>().join(".")).unwrap_or_default()
}

pub(crate) fn written(app: &App, access: Access<'_>, namespace: &str) -> Result<String, fmt::Error> {
    fn helper(read: PropertyType) -> String {
        let refused = malformed("{name}", r#"\"{value}\""#, form(read).unwrap_or(r#"\"{word}\""#));
        match read {
            PropertyType::Text => r#"string Text(string name) => Read(name) ?? "";"#.to_owned(),
            PropertyType::Port => format!(
                r#"int Port(string name)
        {{
            string? value = Read(name);
            if (int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out int port)
                && port is > 0 and <= {maximum} && port.ToString(CultureInfo.InvariantCulture) == value) return port;
            if (value is not null) refused.Add($"{refused}");
            return 0;
        }}"#, maximum = u16::MAX
            ),
            PropertyType::Word(()) => format!(
                r#"string Word(string name, string word)
        {{
            string? value = Read(name);
            if (value is not null && value != word) refused.Add($"{refused}");
            return word;
        }}"#
            ),
            PropertyType::Flag => format!(
                r#"bool Flag(string name)
        {{
            string? value = Read(name);
            if (value is "true") return true;
            if (value is not null and not "false") refused.Add($"{refused}");
            return false;
        }}"#
            ),
        }
    }

    fn called(read: PropertyType<Member>, variable: &str) -> csharp::Tokens {
        match read {
            PropertyType::Text => quote!(Text($(quoted(variable)))),
            PropertyType::Port => quote!(Port($(quoted(variable)))),
            PropertyType::Word(member) => quote!(Word($(quoted(variable)), $(quoted(member.to_string())))),
            PropertyType::Flag => quote!(Flag($(quoted(variable)))),
        }
    }
    fn nested(name: &str, need: &Need<'_>) -> (csharp::Tokens, bool) {
        const fn typed(read: PropertyType<Member>) -> &'static str {
            match read {
                PropertyType::Text | PropertyType::Word(_) => "string",
                PropertyType::Port => "int",
                PropertyType::Flag => "bool",
            }
        }

        let values = format!("{name}Values");
        let has = |properties: &[Property]| properties.iter().all(|wanted| need.variables.iter().any(|(property, _)| property == wanted));
        let keywords = has(&[Property::Url, Property::Tls]);
        let connection = || keywords.then_some("public string ConnectionString => Connection.Keywords(Url, Tls);".to_owned());
        let (members, computed, keyed) = match need.category {
            Category::RelationalDatabase => (
                [
                    connection(),
                    has(&[Property::PoolUrl, Property::Tls]).then(|| r#"public string PoolConnectionString => $"{Connection.Keywords(PoolUrl, Tls)};No Reset On Close=true";"#.to_owned()),
                    has(&[Property::ReadUrl, Property::Tls]).then(|| "public string ReadConnectionString => Connection.Keywords(ReadUrl, Tls);".to_owned()),
                ].into_iter().flatten().collect(),
                None,
                keywords || has(&[Property::PoolUrl, Property::Tls]) || has(&[Property::ReadUrl, Property::Tls]),
            ),
            Category::Queue => {
                let role = need.request.queue_role().map(|role| format!(r#"public string Role => "{role}";"#));
                let computes = role.as_ref().map(|_| "Role");
                (connection().into_iter().chain(role).collect(), computes, keywords)
            }
            Category::Stream | Category::Mail => {
                let tuple = has(&[Property::Store, Property::Url, Property::Name]).then(|| {
                    format!("public static implicit operator (string Store, string Url, string Name)({values} values) => (values.Store, values.Url, values.Name);")
                });
                (connection().into_iter().chain(tuple).collect(), None, keywords)
            }
            Category::Cache | Category::KeyValue => (
                has(&[Property::Host, Property::Port, Property::User, Property::Password, Property::Tls])
                    .then(|| r#"public string Configuration => $"{Host}:{Port},user={User},password={Password},ssl={Tls}";"#.to_owned())
                    .into_iter()
                    .collect(),
                None,
                false,
            ),
            Category::ObjectStorage => (vec!["public bool ForcePathStyle => true;".to_owned()], Some("ForcePathStyle"), false),
            Category::Identity | Category::ReverseProxy | Category::Process => (Vec::new(), None, false),
        };
        let fields = valued(need).map(|valued| (AsUpperCamelCase(valued.property.to_string()).to_string(), typed(valued.read), valued.hidden)).collect::<Vec<_>>();
        let positional = fields.iter().map(|(field, typed, _)| format!("{typed} {field}")).collect::<Vec<_>>().join(", ");
        let hidden = fields.iter().any(|(_, _, hidden)| *hidden);
        let shown = fields.iter().filter(|(_, _, secret)| !secret).map(|(field, _, _)| field.as_str()).chain(computed).collect::<Vec<_>>();
        let head = format!("public sealed record {values}({positional})");
        let declared = match (members.as_slice(), hidden) {
            ([], false) => quote!($head;),
            (members, hidden) => quote! {
                $head
                {
                    $(for member in members join ($['\n']) => $member)
                    $(if hidden => $(if !members.is_empty() => $['\n'])$(printed(&shown)))
                }
            },
        };
        (declared, keyed)
    }
    const KEYWORDS: &str = r#"file static class Connection
{
    internal static string Keywords(string url, bool tls)
    {
        Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        DbConnectionStringBuilder keywords = new()
        {
            ["Host"] = uri.Host,
            ["Port"] = uri.Port,
            ["Username"] = Uri.UnescapeDataString(user[0]),
        };
        if (user is [_, string password]) keywords["Password"] = Uri.UnescapeDataString(password);
        keywords["Database"] = Uri.UnescapeDataString(uri.AbsolutePath[1..]);
        keywords["SSL Mode"] = tls ? "VerifyFull" : "Disable";
        if (HttpUtility.ParseQueryString(uri.Query)["options"] is string options) keywords["Options"] = options;
        return keywords.ConnectionString;
    }
}"#;
    let needs = access.needs.iter().map(|(key, need)| (AsUpperCamelCase(key.as_ref()).to_string(), need)).collect::<Vec<_>>();
    let settings = access.settings.into_iter().map(|SettingBinding { key, variable, hidden }| (AsUpperCamelCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let parameters = needs.iter().map(|(field, need)| format!("\n    Resources.{}Values {field}", record(need)));
    let parameters = parameters.chain(settings.iter().map(|(field, _, _)| format!("\n    string {field}"))).collect::<Vec<_>>().join(",");
    let found = needs.iter().map(|(_, need)| {
        let calls = valued(need).map(|valued| called(valued.read, valued.variable.as_ref()));
        quote!(new $(format!("{}Values", record(need)))($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, variable, _)| quote!(Text($(quoted(variable.to_string())))))).collect::<Vec<_>>();
    let helpers = access.readers.into_iter().map(helper);
    let read = format!(
        r#"List<string> refused = [];
        string? Read(string name)
        {{
            string? value = read(name);
            if (value is null) refused.Add($"{}");
            return value;
        }}"#,
        unset("{name}")
    );
    let message = unread(app.id.name(), r#"{string.Join(", ", refused)}"#);
    let refused = format!(r#"if (refused.Count > 0) throw new InvalidOperationException($"{message}");"#);
    let load = match &found {
        [] => quote!(public static Resources Load(Func<string, string?> read) => new();),
        found => quote! {
            public static Resources Load(Func<string, string?> read)
            {
                $read
                $(for helper in helpers => $helper$['\r'])
                Resources found = new(
                    $(for line in found join (,$['\r']) => $line));
                $refused
                return found;
            }
        },
    };
    let open = needs.iter().map(|(field, _)| field.as_str()).chain(settings.iter().filter(|(_, _, hidden)| !hidden).map(|(field, _, _)| field.as_str())).collect::<Vec<_>>();
    let secret = settings.iter().any(|(_, _, hidden)| *hidden);
    let declared = records(&access.needs).into_iter().map(|(name, need)| nested(&name, need)).collect::<Vec<_>>();
    let keyed = declared.iter().any(|(_, keyed)| *keyed);
    let fixtures = needs.iter().filter_map(|(field, need)| {
        let (request, variable) = (quoted(fixture(need)?), quoted(need.variable.to_string()));
        Some(quote!(public static readonly (string Request, string Variable) $field = ($request, $variable);))
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {RESOURCES_HEADING}"))
        $("#nullable enable")
        $(if !namespace.is_empty() => global using $namespace;$['\r'])
        using System;
        using System.Collections.Generic;
        using System.Globalization;
        using System.Text;
        $(if keyed =>
            using System.Data.Common;
            using System.Web;
        )


        $(if !namespace.is_empty() => namespace $namespace;$['\n'])

        public sealed record Resources($parameters)
        {
            public static Resources Load() => Load(System.Environment.GetEnvironmentVariable);

            $load
            $(if secret => $['\n']$(printed(&open)))
            $(for (nested, _) in declared => $['\n']$nested)
        }

        $(match &fixtures {
            [] => public static class Fixtures;,
            fixtures => {
                public static class Fixtures
                {
                    $(for fixture in fixtures => $fixture$['\r'])
                }
            },
        })
        $(if keyed => $['\n']$KEYWORDS)
    };
    tokens.to_file_string()
}
