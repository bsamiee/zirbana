use core::{fmt, iter};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use zirbana_catalog::Category;

use crate::{App, Read, header, records, valued};

#[must_use]
pub fn placed(project: &Path) -> Option<(PathBuf, String)> {
    let stem = project.file_stem().and_then(OsStr::to_str).filter(|_| project.extension().is_some_and(|extension| extension == "csproj"))?.trim();
    let last = stem.chars().count();
    let previous = iter::once(None).chain(stem.chars().map(Some));
    let spelled = stem.chars().zip(previous).enumerate().map(|(index, (character, previous))| match (character, previous) {
        ('.', None) => (None, '_'),
        ('.', Some(_)) if index + 1 == last => (None, '_'),
        ('.', Some(_)) => (None, '.'),
        (digit, None | Some('.')) if digit.is_numeric() => (Some('_'), digit),
        (kept, _) if kept.is_alphanumeric() || kept == '_' => (None, kept),
        (_, _) => (None, '_'),
    });
    Some((project.with_file_name("zirbana/Zirbana.g.cs"), spelled.flat_map(|(prefix, character)| iter::chain(prefix, [character])).collect()))
}

impl Read {
    const fn helper(self) -> &'static str {
        match self {
            Self::Text => r#"string Text(string name) => Read(name) ?? "";"#,
            Self::Port =>
                r#"int Port(string name)
        {
            string? value = Read(name);
            if (value is [>= '1' and <= '9', ..] && int.TryParse(value, global::System.Globalization.NumberStyles.None, null, out int port) && port <= 65535) return port;
            if (value is not null) refused.Add($"{name} holds \"{value}\", not a port from 1 to 65535");
            return 0;
        }"#,
            Self::Word(_) =>
                r#"string Word(string name, string word)
        {
            string? value = Read(name);
            if (value is not null && value != word) refused.Add($"{name} holds \"{value}\", not \"{word}\"");
            return word;
        }"#,
            Self::Flag =>
                r#"bool Flag(string name)
        {
            string? value = Read(name);
            if (value is "true") return true;
            if (value is not null and not "false") refused.Add($"{name} holds \"{value}\", not true or false");
            return false;
        }"#,
        }
    }

    const fn typed(self) -> &'static str {
        match self {
            Self::Text | Self::Word(_) => "string",
            Self::Port => "int",
            Self::Flag => "bool",
        }
    }

    fn called(self, variable: &str) -> csharp::Tokens {
        match self {
            Self::Text => quote!(Text($(quoted(variable)))),
            Self::Port => quote!(Port($(quoted(variable)))),
            Self::Word(member) => quote!(Word($(quoted(variable)), $(quoted(member.to_string())))),
            Self::Flag => quote!(Flag($(quoted(variable)))),
        }
    }
}

struct Computed {
    text: &'static str,
    shown: Option<&'static str>,
}

pub fn written(app: &App, namespace: &str) -> Result<String, fmt::Error> {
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
    const fn computed(category: Category) -> (&'static [Computed], bool) {
        const KEYED: Computed = Computed { text: "public string ConnectionString => Keywords(Url, Tls);", shown: None };
        const DATABASE: &[Computed] = &[
            KEYED,
            Computed { text: r#"public string PoolConnectionString => $"{Keywords(PoolUrl, Tls)};No Reset On Close=true";"#, shown: None },
            Computed { text: "public string ReadConnectionString => Keywords(ReadUrl, Tls);", shown: None },
        ];
        const CACHE: &[Computed] = &[Computed { text: r#"public string Configuration => $"{Host}:{Port},user={User},password={Password},ssl={Tls}";"#, shown: None }];
        const BUCKET: &[Computed] = &[Computed { text: "public bool ForcePathStyle => true;", shown: Some("ForcePathStyle") }];
        const QUEUE: &[Computed] =
            &[KEYED, Computed { text: "public static implicit operator (string Store, string Url, string Name)(QueueValues queue) => (queue.Store, queue.Url, queue.Name);", shown: None }];
        const STREAM: &[Computed] =
            &[KEYED, Computed { text: "public static implicit operator (string Store, string Url, string Name)(StreamValues stream) => (stream.Store, stream.Url, stream.Name);", shown: None }];
        const MAIL: &[Computed] =
            &[KEYED, Computed { text: "public static implicit operator (string Store, string Url, string Name)(MailValues mail) => (mail.Store, mail.Url, mail.Name);", shown: None }];
        match category {
            Category::RelationalDatabase => (DATABASE, true),
            Category::Queue => (QUEUE, true),
            Category::Stream => (STREAM, true),
            Category::Mail => (MAIL, true),
            Category::Cache | Category::KeyValue => (CACHE, false),
            Category::ObjectStorage => (BUCKET, false),
            Category::Identity | Category::ReverseProxy => (&[], false),
        }
    }
    fn printed(shown: &[String]) -> csharp::Tokens {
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
    let needs = app.needs.iter().map(|(key, need)| (AsUpperCamelCase(key.as_ref()).to_string(), format!("{}Values", AsUpperCamelCase(need.category.to_string())), need)).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| (AsUpperCamelCase(key.as_ref()).to_string(), setting)).collect::<Vec<_>>();
    let types = records(app).into_iter().map(|(category, need)| (format!("{category}Values"), computed(need.category), need)).collect::<Vec<_>>();
    let keyed = types.iter().any(|(_, (_, keyed), _)| *keyed);
    let parameters = needs.iter().map(|(name, values, _)| format!("Resources.{values} {name}")).chain(settings.iter().map(|(name, _)| format!("string {name}")));
    let listed = parameters.map(|parameter| format!("\n    {parameter}")).collect::<Vec<_>>().join(",");
    let found = needs.iter().map(|(_, _, need)| {
        let calls = valued(need).map(|valued| valued.read.called(valued.variable)).collect::<Vec<_>>();
        quote!(new($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, setting)| Read::Text.called(&setting.variable))).collect::<Vec<_>>();
    let reads = needs.iter().flat_map(|(_, _, need)| valued(need)).map(|valued| valued.read).chain(settings.first().map(|_| Read::Text));
    let mut helpers = reads.collect::<BTreeSet<_>>().into_iter().map(Read::helper).collect::<Vec<_>>();
    helpers.dedup();
    let refused = format!(
        concat!(
            "if (refused.Count > 0) throw new global::System.InvalidOperationException(",
            "$\"app {name} cannot read its resources: {{string.Join(\", \", refused)}}: start it with `zirbana exec {name} -- <command>`\");"
        ),
        name = app.name
    );
    let body = if found.is_empty() {
        quote!(private static Resources Load(global::System.Func<string, string?> read) => new();)
    } else {
        quote! {
            private static Resources Load(global::System.Func<string, string?> read)
            {
                $READ
                $(for helper in helpers => $helper$['\r'])
                Resources found = new(
                    $(for line in &found join (,$['\r']) => $line));
                $refused
                return found;
            }
        }
    };
    let open = needs.iter().map(|(name, _, _)| name.clone()).chain(settings.iter().filter(|(_, setting)| !setting.secret).map(|(name, _)| name.clone()));
    let open = open.collect::<Vec<_>>();
    let nested = types.iter().map(|(values, (members, _), need)| {
        let fields = valued(need).map(|valued| (AsUpperCamelCase(valued.property.to_string()).to_string(), valued)).collect::<Vec<_>>();
        let positional = fields.iter().map(|(name, valued)| format!("{} {name}", valued.read.typed())).collect::<Vec<_>>().join(", ");
        let shown = fields.iter().filter(|(_, valued)| !valued.hidden).map(|(name, _)| name.clone());
        let shown = shown.chain(members.iter().filter_map(|member| member.shown).map(str::to_owned)).collect::<Vec<_>>();
        let hidden = fields.iter().any(|(_, valued)| valued.hidden);
        let head = format!("public sealed record {values}({positional})");
        match (members, hidden) {
            ([], false) => quote!($head;),
            (members, hidden) => quote! {
                $head
                {
                    $(for member in *members join ($['\n']) => $(member.text))
                    $(if hidden => $(if !members.is_empty() => $['\n'])$(printed(&shown)))
                }
            },
        }
    });
    let fixtures = needs.iter().map(|(name, _, need)| quote!(public const string $name = $(quoted(need.request.to_string()));)).collect::<Vec<_>>();
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {}", header(app)))
        $("#nullable enable")
        global using global::$namespace;

        namespace $namespace;

        public sealed record Resources($listed)
        {
            public static Resources Load() => Load(global::System.Environment.GetEnvironmentVariable);

            public static Resources Load(global::Microsoft.Extensions.Configuration.IConfiguration configuration) => Load(name => configuration[name]);

            $body
            $(if keyed => $['\n']$KEYWORDS)
            $(if settings.iter().any(|(_, setting)| setting.secret) => $['\n']$(printed(&open)))
            $(for record in nested => $['\n']$record)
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
