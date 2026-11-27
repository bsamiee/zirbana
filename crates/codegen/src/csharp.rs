use core::fmt;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use zirbana_types::Category;

use crate::{App, Need, Read, header, record, records, valued};

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn spelled(read: Read) -> (&'static str, &'static str) {
    match read {
        Read::Text => ("string", r#"string Text(string name) => Read(name) ?? "";"#),
        Read::Port => (
            "int",
            r#"int Port(string name)
        {
            string? value = Read(name);
            if (value is [>= '1' and <= '9', ..] && int.TryParse(value, global::System.Globalization.NumberStyles.None, null, out int port) && port <= 65535) return port;
            if (value is not null) refused.Add($"{name} holds \"{value}\", not a port from 1 to 65535");
            return 0;
        }"#,
        ),
        Read::Word(_) => (
            "string",
            r#"string Word(string name, string word)
        {
            string? value = Read(name);
            if (value is not null && value != word) refused.Add($"{name} holds \"{value}\", not \"{word}\"");
            return word;
        }"#,
        ),
        Read::Flag => (
            "bool",
            r#"bool Flag(string name)
        {
            string? value = Read(name);
            if (value is "true") return true;
            if (value is not null and not "false") refused.Add($"{name} holds \"{value}\", not true or false");
            return false;
        }"#,
        ),
    }
}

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
    let stem = project.file_stem().and_then(OsStr::to_str).filter(|_| project.extension().is_some_and(|extension| extension == "csproj"))?.trim();
    let last = stem.chars().count().saturating_sub(1);
    let safe = stem.chars().enumerate().map(|(index, character)| match character {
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
    Some((project.with_file_name("zirbana/Zirbana.g.cs"), segments.collect::<Vec<_>>().join(".")))
}

pub fn written(app: &App, namespace: &str) -> Result<String, fmt::Error> {
    fn called(read: Read, variable: &str) -> csharp::Tokens {
        match read {
            Read::Text => quote!(Text($(quoted(variable)))),
            Read::Port => quote!(Port($(quoted(variable)))),
            Read::Word(member) => quote!(Word($(quoted(variable)), $(quoted(member.to_string())))),
            Read::Flag => quote!(Flag($(quoted(variable)))),
        }
    }
    fn nested(name: &str, need: &Need) -> (csharp::Tokens, bool) {
        let values = format!("{name}Values");
        let connection = "public string ConnectionString => Keywords(Url, Tls);".to_owned();
        let (members, computed, keyed) = match need.category {
            Category::RelationalDatabase => (
                vec![
                    connection,
                    r#"public string PoolConnectionString => $"{Keywords(PoolUrl, Tls)};No Reset On Close=true";"#.to_owned(),
                    "public string ReadConnectionString => Keywords(ReadUrl, Tls);".to_owned(),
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
        let fields = valued(need).map(|valued| (AsUpperCamelCase(valued.property.to_string()).to_string(), spelled(valued.read).0, valued.hidden)).collect::<Vec<_>>();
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
    const READ: &str = r#"global::System.Collections.Generic.List<string> refused = [];
        string? Read(string name)
        {
            string? value = read(name);
            if (value is null) refused.Add($"{name} is not set");
            return value;
        }"#;
    const KEYWORDS: &str = r#"private static string Keywords(string url, bool tls)
    {
        global::System.Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        global::System.Data.Common.DbConnectionStringBuilder keywords = new()
        {
            ["Host"] = uri.Host,
            ["Port"] = uri.Port,
            ["Username"] = global::System.Uri.UnescapeDataString(user[0]),
            ["Password"] = global::System.Uri.UnescapeDataString(user[1]),
            ["Database"] = global::System.Uri.UnescapeDataString(uri.AbsolutePath[1..]),
            ["SSL Mode"] = tls ? "VerifyFull" : "Disable",
        };
        if (global::System.Web.HttpUtility.ParseQueryString(uri.Query)["options"] is string options) keywords["Options"] = options;
        return keywords.ConnectionString;
    }"#;
    let needs = app.needs.iter().map(|(key, need)| (AsUpperCamelCase(key.as_ref()).to_string(), need)).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| (AsUpperCamelCase(key.as_ref()).to_string(), setting)).collect::<Vec<_>>();
    let parameters = needs.iter().map(|(field, need)| format!("\n    Resources.{}Values {field}", record(need)));
    let parameters = parameters.chain(settings.iter().map(|(field, _)| format!("\n    string {field}"))).collect::<Vec<_>>().join(",");
    let found = needs.iter().map(|(_, need)| {
        let calls = valued(need).map(|valued| called(valued.read, valued.variable)).collect::<Vec<_>>();
        quote!(new($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, setting)| called(Read::Text, &setting.variable))).collect::<Vec<_>>();
    let reads = app.needs.values().flat_map(valued).map(|valued| valued.read).chain(app.settings.values().map(|_| Read::Text));
    let helpers = reads.map(|read| spelled(read).1).collect::<BTreeSet<_>>();
    let refused = format!(
        concat!(
            "if (refused.Count > 0) throw new global::System.InvalidOperationException(",
            "$\"app {name} cannot read its resources: {{string.Join(\", \", refused)}}: start it with `zirbana exec {name} -- <command>`\");"
        ),
        name = app.name
    );
    let load = match &found {
        [] => quote!(private static Resources Load(global::System.Func<string, string?> read) => new();),
        found => quote! {
            private static Resources Load(global::System.Func<string, string?> read)
            {
                $READ
                $(for helper in helpers => $helper$['\r'])
                Resources found = new(
                    $(for line in found join (,$['\r']) => $line));
                $refused
                return found;
            }
        },
    };
    let open = needs.iter().map(|(field, _)| field.as_str()).chain(settings.iter().filter(|(_, setting)| !setting.secret).map(|(field, _)| field.as_str())).collect::<Vec<_>>();
    let secret = settings.iter().any(|(_, setting)| setting.secret);
    let declared = records(app).into_iter().map(|(name, need)| nested(&name, need)).collect::<Vec<_>>();
    let keyed = declared.iter().any(|(_, keyed)| *keyed);
    let fixtures = needs.iter().map(|(field, need)| {
        let (request, variable) = (quoted(need.request.to_string()), quoted(need.variable.as_str()));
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
            $(if keyed => $['\n']$KEYWORDS)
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
    };
    tokens.to_file_string()
}
