use core::fmt;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use zirbana_document::{App, Category, Need, given};

use crate::property::{PropertyType, form, header, malformed, reads, record, records, request, settings, unread, unset, valued};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn printed(shown: &[&str]) -> csharp::Tokens {
    match shown {
        [] => quote!(private bool PrintMembers(global::System.Text.StringBuilder builder) => false;),
        shown => {
            let line = format!("builder.Append($\"{}\");", shown.iter().map(|name| format!("{name} = {{{name}}}")).collect::<Vec<_>>().join(", "));
            quote! {
                private bool PrintMembers(global::System.Text.StringBuilder builder)
                {
                    $line
                    return true;
                }
            }
        }
    }
}

#[must_use]
pub fn placed(project: &Path) -> Option<(PathBuf, String)> {
    let stem = project.file_stem().and_then(OsStr::to_str).filter(|_| project.extension().is_some_and(|extension| extension == "csproj"))?;
    Some((project.with_file_name("zirbana/Zirbana.g.cs"), namespace(stem)))
}

#[must_use]
pub fn namespace(stem: &str) -> String {
    let trimmed = stem.trim();
    let last = trimmed.chars().count().saturating_sub(1);
    let safe = trimmed.chars().enumerate().map(|(index, character)| match character {
        '.' if index == 0 || index == last => '_',
        '.' | '_' => character,
        kept if kept.is_alphanumeric() => kept,
        _ => '_',
    });
    let safe = safe.collect::<String>();
    let segments = safe.split('.').map(|segment| match segment.chars().next() {
        Some(first) if first.is_numeric() => format!("@_{segment}"),
        Some(_) => format!("@{segment}"),
        None => "@_".to_owned(),
    });
    segments.collect::<Vec<_>>().join(".")
}

pub fn written(app: &App, namespace: &str) -> Result<String, fmt::Error> {
    fn helper(read: PropertyType) -> String {
        let refused = malformed("{name}", r#"\"{value}\""#, form(read).unwrap_or(r#"\"{word}\""#));
        match read {
            PropertyType::Text => r#"string Text(string name) => PropertyType(name) ?? "";"#.to_owned(),
            PropertyType::Port => format!(
                r#"int Port(string name)
        {{
            string? value = PropertyType(name);
            if (value is [>= '1' and <= '9', ..] && int.TryParse(value, global::System.Globalization.NumberStyles.None, null, out int port) && port <= 65535) return port;
            if (value is not null) refused.Add($"{refused}");
            return 0;
        }}"#
            ),
            PropertyType::Word => format!(
                r#"string Word(string name, string word)
        {{
            string? value = PropertyType(name);
            if (value is not null && value != word) refused.Add($"{refused}");
            return word;
        }}"#
            ),
            PropertyType::Flag => format!(
                r#"bool Flag(string name)
        {{
            string? value = PropertyType(name);
            if (value is "true") return true;
            if (value is not null and not "false") refused.Add($"{refused}");
            return false;
        }}"#
            ),
        }
    }

    fn called(need: &Need<'_>, read: PropertyType, variable: &str) -> csharp::Tokens {
        match read {
            PropertyType::Text => quote!(Text($(quoted(variable)))),
            PropertyType::Port => quote!(Port($(quoted(variable)))),
            PropertyType::Word => quote!(Word($(quoted(variable)), $(quoted(need.member.to_string())))),
            PropertyType::Flag => quote!(Flag($(quoted(variable)))),
        }
    }
    fn nested(name: &str, need: &Need<'_>, namespace: &str) -> (csharp::Tokens, bool) {
        const fn typed(read: PropertyType) -> &'static str {
            match read {
                PropertyType::Text | PropertyType::Word => "string",
                PropertyType::Port => "int",
                PropertyType::Flag => "bool",
            }
        }

        let values = format!("{name}Values");
        let connection = format!("public string ConnectionString => global::{namespace}.Connection.Keywords(Url, Tls);");
        let (members, computed, keyed) = match need.category {
            Category::RelationalDatabase => (
                vec![
                    connection,
                    format!(r#"public string PoolConnectionString => $"{{(global::{namespace}.Connection.Keywords(PoolUrl, Tls))}};No Reset On Close=true";"#),
                    format!("public string ReadConnectionString => global::{namespace}.Connection.Keywords(ReadUrl, Tls);"),
                ],
                None,
                true,
            ),
            Category::Queue | Category::Stream | Category::Mail => {
                let tuple = format!("public static implicit operator (string Store, string Url, string Name)({values} values) => (values.Store, values.Url, values.Name);");
                (vec![connection, tuple], None, true)
            }
            Category::Cache | Category::KeyValue => (vec![r#"public string Configuration => $"{Host}:{Port},user={User},password={Password},ssl={Tls}";"#.to_owned()], None, false),
            Category::ObjectStorage => (vec!["public bool ForcePathStyle => true;".to_owned()], Some("ForcePathStyle"), false),
            Category::Identity | Category::ReverseProxy => (Vec::new(), None, false),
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
        global::System.Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        global::System.Data.Common.DbConnectionStringBuilder keywords = new()
        {
            ["Host"] = uri.Host,
            ["Port"] = uri.Port,
            ["Username"] = global::System.Uri.UnescapeDataString(user[0]),
        };
        if (user is [_, string password]) keywords["Password"] = global::System.Uri.UnescapeDataString(password);
        keywords["Database"] = global::System.Uri.UnescapeDataString(uri.AbsolutePath[1..]);
        keywords["SSL Mode"] = tls ? "VerifyFull" : "Disable";
        if (global::System.Web.HttpUtility.ParseQueryString(uri.Query)["options"] is string options) keywords["Options"] = options;
        return keywords.ConnectionString;
    }
}"#;
    let given = given(app).collect::<Vec<_>>();
    let needs = given.iter().map(|(key, need)| (AsUpperCamelCase(key.as_ref()).to_string(), need)).collect::<Vec<_>>();
    let settings = settings(app).map(|(key, variable, hidden)| (AsUpperCamelCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let parameters = needs.iter().map(|(field, need)| format!("\n    Resources.{}Values {field}", record(need.category, need.widening)));
    let parameters = parameters.chain(settings.iter().map(|(field, _, _)| format!("\n    string {field}"))).collect::<Vec<_>>().join(",");
    let found = needs.iter().map(|(_, need)| {
        let calls = valued(need).map(|valued| called(need, valued.read, valued.variable.as_ref())).collect::<Vec<_>>();
        quote!(new $(format!("{}Values", record(need.category, need.widening)))($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, variable, _)| quote!(Text($(quoted(variable.to_string())))))).collect::<Vec<_>>();
    let helpers = reads(app, &given).into_iter().map(helper);
    let read = format!(
        r#"global::System.Collections.Generic.List<string> refused = [];
        string? PropertyType(string name)
        {{
            string? value = read(name);
            if (value is null) refused.Add($"{}");
            return value;
        }}"#,
        unset("{name}")
    );
    let message = unread(app.id.name(), r#"{string.Join(", ", refused)}"#);
    let refused = format!(r#"if (refused.Count > 0) throw new global::System.InvalidOperationException($"{message}");"#);
    let load = match &found {
        [] => quote!(private static Resources Load(global::System.Func<string, string?> read) => new();),
        found => quote! {
            private static Resources Load(global::System.Func<string, string?> read)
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
    let declared = records(&given).into_iter().map(|(name, need)| nested(&name, need, namespace)).collect::<Vec<_>>();
    let keyed = declared.iter().any(|(_, keyed)| *keyed);
    let fixtures = needs.iter().map(|(field, need)| {
        let (request, variable) = (quoted(request(need)), quoted(need.variable.to_string()));
        quote!(public static readonly (string Request, string Variable) $field = ($request, $variable);)
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {}", header(app)))
        $("#nullable enable")
        global using global::$namespace;

        namespace $namespace;

        public sealed record Resources($parameters)
        {
            public static Resources Load() => Load(global::System.Environment.GetEnvironmentVariable);

            public static Resources Load(global::Microsoft.Extensions.Configuration.IConfiguration configuration) => Load(name => configuration[name]);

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
