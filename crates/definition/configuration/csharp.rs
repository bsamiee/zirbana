use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::app::App;
use zirbana::resource::connection::{Connection, Encoding, Property};
use zirbana::service::ServiceKind;

use crate::variables::{RESOURCES_HEADING, SettingBinding, Variables, fixture, form, formatted, malformed, record, records, unread, unset};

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

pub(crate) fn namespace(root: &str) -> String {
    let segments = root.trim().split('.').map(|segment| {
        let named = segment.trim_start_matches('@').replace(|character: char| character != '_' && !character.is_alphanumeric(), "_");
        let leading = if named.starts_with(char::is_numeric) || named.is_empty() { "_" } else { "" };
        format!("@{leading}{named}")
    });
    segments.format(".").to_string()
}

pub(crate) fn render(app: &App, variables: Variables<'_>, root: &str) -> String {
    fn helper(read: Encoding) -> String {
        let refused = malformed("{name}", "{JsonSerializer.Serialize(value)}", form(read).unwrap_or_default());
        match read {
            Encoding::Text | Encoding::Store => r#"internal string Text(string name) => Read(name) ?? "";"#.to_owned(),
            Encoding::Port => format!(
                r#"internal int Port(string name)
        {{
            string? value = Read(name);
            if (int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out int port)
                && port is > 0 and <= {maximum} && port.ToString(CultureInfo.InvariantCulture) == value) return port;
            if (value is not null) refused.Add($"{refused}");
            return 0;
        }}"#,
                maximum = u16::MAX
            ),
            Encoding::Flag => format!(
                r#"internal bool Flag(string name)
        {{
            string? value = Read(name);
            if (value is "true") return true;
            if (value is not null and not "false") refused.Add($"{refused}");
            return false;
        }}"#
            ),
        }
    }

    fn called(read: Encoding, variable: &str) -> csharp::Tokens {
        match read {
            Encoding::Text | Encoding::Store => quote!(values.Text($(quoted(variable)))),
            Encoding::Port => quote!(values.Port($(quoted(variable)))),
            Encoding::Flag => quote!(values.Flag($(quoted(variable)))),
        }
    }
    fn nested(name: &str, need: &Connection<'_>) -> (csharp::Tokens, bool) {
        const fn typed(read: Encoding) -> &'static str {
            match read {
                Encoding::Text | Encoding::Store => "string",
                Encoding::Port => "int",
                Encoding::Flag => "bool",
            }
        }

        let values = &format!("{name}Values");
        let has = |properties: &[Property]| properties.iter().all(|wanted| need.fields.iter().any(|field| field.property == *wanted));
        let postgres = need.kind.server() == ServiceKind::RelationalDatabase && has(&[Property::Tls]);
        let keywords = [
            (Property::Url, "ConnectionString", matches!(need.kind, ServiceKind::Queue | ServiceKind::Stream)),
            (Property::PoolUrl, "PoolConnectionString", true),
            (Property::ReadUrl, "ReadConnectionString", false),
        ]
        .into_iter()
        .filter(move |(source, _, _)| postgres && has(&[*source]))
        .map(|(source, property, pooled)| format!("[JsonIgnore] public string {property} => __ZirbanaConnection.Keywords({}, Tls, {pooled});", AsUpperCamelCase(source.to_string())))
        .collect::<Vec<_>>();
        let keyed = !keywords.is_empty();
        let role = need.request.queue_role().map(|role| format!(r#"public string Role => "{role}";"#));
        let computed = role.as_ref().map(|_| "Role");
        let members = keywords.into_iter().chain(role).collect::<Vec<_>>();
        let fields = need.fields.iter().map(|field| (AsUpperCamelCase(field.property.to_string()).to_string(), typed(field.encoding), field.confidential)).collect::<Vec<_>>();
        let positional = fields
            .iter()
            .map(|(field, typed, hidden)| {
                let attribute = hidden.then_some("[property: JsonIgnore] ").unwrap_or_default();
                format!("{attribute}{typed} {field}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let hidden = fields.iter().any(|(_, _, hidden)| *hidden);
        let shown = fields.iter().filter(|(_, _, secret)| !secret).map(|(field, _, _)| field.as_str()).chain(computed).collect::<Vec<_>>();
        let calls = need.fields.iter().map(|field| called(field.encoding, &field.property.to_string()));
        let declared = quote! {
            public sealed record $values($positional)
            {
                $(for member in &members join ($['\n']) => $member)
                $(if !members.is_empty() => $['\n'])
                public static $values Load(IReadOnlyDictionary<string, string> entries)
                {
                    __ZirbanaReader values = new(name => entries.GetValueOrDefault(name));
                    return values.Done(new $values($(for call in calls join (, ) => $call)));
                }
                $(if hidden => $['\n']$(printed(&shown)))
            }
        };
        (declared, keyed)
    }
    const KEYWORDS: &str = r#"file static class __ZirbanaConnection
{
    internal static string Keywords(string url, bool tls, bool pooled)
    {
        Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        DbConnectionStringBuilder keywords = new();
        if (uri.DnsSafeHost.Length > 0) keywords["Host"] = uri.DnsSafeHost;
        if (user[0].Length > 0) keywords["Username"] = Uri.UnescapeDataString(user[0]);
        if (uri.Port > 0) keywords["Port"] = uri.Port;
        if (user is [_, string password] && password.Length > 0) keywords["Password"] = Uri.UnescapeDataString(password);
        string database = Uri.UnescapeDataString(uri.AbsolutePath.TrimStart('/'));
        if (database.Length > 0) keywords["Database"] = database;
        keywords["SSL Mode"] = tls ? "VerifyFull" : "Disable";
        foreach (string part in uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            if (part.Split('=', 2) is not [string key, string value]) continue;
            value = Uri.UnescapeDataString(value);
            switch (Uri.UnescapeDataString(key))
            {
                case "sslmode":
                    keywords["SSL Mode"] = value switch
                    {
                        "disable" => "Disable", "allow" => "Allow", "prefer" => "Prefer", "require" => "Require",
                        "verify-ca" => "VerifyCA", "verify-full" => "VerifyFull", _ => value,
                    };
                    break;
                case "options": keywords["Options"] = value; break;
                case "sslrootcert": keywords["Root Certificate"] = value; break;
                case "sslcert": keywords["SSL Certificate"] = value; break;
                case "sslkey": keywords["SSL Key"] = value; break;
                case "connect_timeout": keywords["Timeout"] = value; break;
                case "target_session_attrs": keywords["Target Session Attributes"] = value; break;
                case "channel_binding": keywords["Channel Binding"] = value; break;
                case "application_name": keywords["Application Name"] = value; break;
            }
        }
        if (pooled) keywords["No Reset On Close"] = true;
        return keywords.ConnectionString;
    }
}"#;
    let namespace = &if root.is_empty() { String::new() } else { namespace(root) };
    let needs = variables.needs.iter().map(|(key, need)| (AsUpperCamelCase(key.as_ref()).to_string(), need)).collect::<Vec<_>>();
    let settings = variables.settings.into_iter().map(|SettingBinding { key, variable, hidden }| (AsUpperCamelCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let parameters = needs.iter().map(|(field, need)| format!("\n    Resources.{}Values {field}", record(need)));
    let parameters = parameters
        .chain(settings.iter().map(|(field, _, hidden)| {
            let attribute = hidden.then_some("[property: JsonIgnore] ").unwrap_or_default();
            format!("\n    {attribute}string {field}")
        }))
        .collect::<Vec<_>>()
        .join(",");
    let found = needs.iter().map(|(_, need)| {
        let calls = need.fields.iter().map(|field| called(field.encoding, field.variable.as_ref()));
        quote!(new $(format!("{}Values", record(need)))($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, variable, _)| quote!(values.Text($(quoted(variable.to_string())))))).collect::<Vec<_>>();
    let helpers = variables.readers.iter().copied().map(helper);
    let read = format!(
        r#"private readonly List<string> refused = [];
        private string? Read(string name)
        {{
            string? value = read(name);
            if (value is null) refused.Add($"{}");
            return value;
        }}"#,
        unset("{name}")
    );
    let message = unread(app.id.name(), r#"{string.Join(", ", refused)}"#);
    let refused = format!(r#"if (refused.Count > 0) throw new InvalidOperationException($"{message}");"#);
    let reader = (!found.is_empty()).then(|| {
        quote! {
            file sealed class __ZirbanaReader(Func<string, string?> read)
            {
                $read
                $(for helper in helpers => $helper$['\r'])
                internal Value Done<Value>(Value found)
                {
                    $refused
                    return found;
                }
            }
        }
    });
    let load = match &found {
        [] => quote!(public static Resources Load(Func<string, string?> read) => new();),
        found => quote! {
            public static Resources Load(Func<string, string?> read)
            {
                __ZirbanaReader values = new(read);
                return values.Done(new Resources($(for line in found join (,$['\r']) => $line)));
            }
        },
    };
    let open = needs.iter().map(|(field, _)| field.as_str()).chain(settings.iter().filter(|(_, _, hidden)| !hidden).map(|(field, _, _)| field.as_str())).collect::<Vec<_>>();
    let secret = settings.iter().any(|(_, _, hidden)| *hidden);
    let declared = records(&variables.needs).into_iter().map(|(name, need)| nested(&name, need)).collect::<Vec<_>>();
    let keyed = declared.iter().any(|(_, keyed)| *keyed);
    let fixtures = needs.iter().filter_map(|(field, need)| {
        let (request, variable) = (quoted(fixture(app, need)?.to_string()), quoted(need.variable.to_string()));
        let typed = format!("{}Values", record(need));
        Some(quote!(public static readonly Fixture<Resources.$(&typed)> $field = new($request, $variable, Resources.$(&typed).Load);))
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let hidden = secret || variables.needs.iter().flat_map(|(_, need)| &need.fields).any(|field| field.confidential);
    let malformed_read = variables.readers.iter().any(|encoding| form(*encoding).is_some());
    let browser = matches!(app.source, zirbana::app::source::Source::Files(_));
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {RESOURCES_HEADING}"))
        $("#nullable enable")
        $(if !namespace.is_empty() => global using $namespace;$['\r'])
        using System;
        $(if !found.is_empty() => using System.Collections.Generic;)
        $(if variables.readers.contains(&Encoding::Port) => using System.Globalization;)
        $(if hidden => using System.Text;)
        $(if malformed_read => using System.Text.Json;)
        $(if hidden || keyed => using System.Text.Json.Serialization;)
        $(if keyed =>
            using System.Data.Common;
        )


        $(if !namespace.is_empty() => namespace $namespace;$['\n'])

        public sealed record Resources($parameters)
        {
            $(if !browser => public static Resources Load() => Load(__ZirbanaEnvironment.Read);)

            $load
            $(if secret => $['\n']$(printed(&open)))
            $(for (nested, _) in declared => $['\n']$nested)
        }

        $(if !browser =>
            file static class __ZirbanaEnvironment
            {
                internal static string? Read(string name) => Environment.GetEnvironmentVariable(name);
            }
            $['\n']
        )
        $(if !fixtures.is_empty() =>
            public readonly record struct Fixture<T>(string Request, string Variable, Func<IReadOnlyDictionary<string, string>, T> Read);
            $['\n']
        )
        $(match &fixtures {
            [] => public static class Fixtures {},
            fixtures => {
                public static class Fixtures
                {
                    $(for fixture in fixtures => $fixture$['\r'])
                }
            },
        })
        $(if keyed => $['\n']$KEYWORDS)
        $(if let Some(reader) = reader => $['\n']$reader)
    };
    formatted(&tokens)
}
