//! C#: the file an app on the `dotnet` base compiles its resources from, `zirbana/Zirbana.g.cs` beside its project file (decisions 295 and 346).
//!
//! It declares the namespace of its project file, which its own `global using` brings into every file of the app (decision 295), and holds
//! `Resources`, a record of one record per category its app requests and of each setting, read by `Load()` from the process environment or by
//! `Load(IConfiguration)` from any configuration source, failing once naming each variable missing or malformed (decisions 297 and 498), and
//! `Fixtures`, each share's request in its document form (decision 352). It names no package (decision 495), gives the connection strings `Npgsql`
//! and both Valkey clients read (decision 498), prints no secret (decision 500), and holds a bucket's path-style addressing (decision 502).

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use zirbana_catalog::{Category, Member, Property, secret};

use crate::{App, CodegenError, Needed};

/// Where the file of an app sits: `zirbana/Zirbana.g.cs` in the folder of its project file, which the SDK's default glob compiles (decision 346).
#[must_use]
pub fn path(project: &Path) -> PathBuf { project.with_file_name("zirbana/Zirbana.g.cs") }

/// How `Load` reads a variable, in the order its helpers are written: as text, as a port, or as the word of its member (decision 376).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Read {
    Text,
    Port,
    Word(Member),
}

impl Read {
    /// The local function of `Load` that reads it, indented as its body sits beneath `Read`, which reads the variable and names it where unset.
    const fn helper(self) -> &'static str {
        match self {
            Self::Text => r#"string Text(string name) => Read(name) ?? "";"#,
            Self::Port =>
                r#"int Port(string name)
        {
            string? value = Read(name);
            if (value is [>= '1' and <= '9', ..] && int.TryParse(value, System.Globalization.NumberStyles.None, null, out int port) && port <= 65535) return port;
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
        }
    }

    /// The type of the record's member it fills.
    const fn typed(self) -> &'static str {
        match self {
            Self::Text | Self::Word(_) => "string",
            Self::Port => "int",
        }
    }

    /// The call of its helper over `variable`.
    fn called(self, variable: &str) -> csharp::Tokens {
        match self {
            Self::Text => quote!(Text($(quoted(variable)))),
            Self::Port => quote!(Port($(quoted(variable)))),
            Self::Word(member) => quote!(Word($(quoted(variable)), $(quoted(member.to_string())))),
        }
    }
}

/// A member a category's record computes beyond its properties, and the name a printed record shows it by, where it shows it.
struct Computed {
    text: &'static str,
    shown: Option<&'static str>,
}

/// The namespace of `project`, its file name less its extension as `dotnet new` spells one (`my-api` is `my_api`, `3d.Api` is `_3d.Api`), so a
/// test project made by `dotnet new` beside it nests in it (decision 295), or none where it names no file.
fn namespace(project: &Path) -> Option<String> {
    let stem = project.file_stem().and_then(OsStr::to_str)?.trim();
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
    Some(spelled.flat_map(|(prefix, character)| iter::chain(prefix, [character])).collect())
}

/// The file of `app`, byte for byte, in the namespace of `project`.
///
/// # Errors
/// A project that names no file, a key whose name in C# the file, every record, or every object declares already (CS0102, CS0108, CS0542,
/// CS8859, CS8866), and `genco`'s, where it refuses the tokens as a stream it cannot format.
pub fn written(app: &App, project: &Path) -> Result<String, CodegenError> {
    /// Every name a member of `Resources` or `Fixtures` takes that every record or object declares, or the file itself, which SDK 11.0.100 refused
    /// with CS0102, CS0108, CS0542, CS8859, or CS8866.
    const DECLARED: [&str; 13] =
        ["Clone", "Deconstruct", "EqualityContract", "Equals", "Fixtures", "GetHashCode", "GetType", "Load", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "Resources", "ToString"];
    /// The opening of `Load`'s body, indented as it sits: the refusals it gathers, and `Read` beneath every helper.
    const READ: &str = r#"System.Collections.Generic.List<string> refused = [];
        string? Read(string name)
        {
            string? value = read(name);
            if (value is null) refused.Add($"{name} is not set");
            return value;
        }"#;
    const KEYWORDS: &str = r#"private static string Keywords(string url)
    {
        System.Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        return new System.Data.Common.DbConnectionStringBuilder
        {
            ["Host"] = uri.Host,
            ["Port"] = uri.Port,
            ["Username"] = System.Uri.UnescapeDataString(user[0]),
            ["Password"] = System.Uri.UnescapeDataString(user[1]),
            ["Database"] = System.Uri.UnescapeDataString(uri.AbsolutePath[1..]),
        }.ConnectionString;
    }"#;
    /// Each member the record of `category` computes, a process's being `None`, and whether one reads `Keywords`: the keyword strings `Npgsql`
    /// reads of a database's and a queue's URLs, with a pool's reset left to `PgBouncer`, a cache's configuration both Valkey clients parse, a
    /// bucket's path-style addressing, and a queue's tuple the worker binding takes (decisions 498 and 502, `research/accessors-csharp.md` section 09).
    const fn computed(category: Option<Category>) -> (&'static [Computed], bool) {
        const DATABASE: &[Computed] = &[
            Computed { text: "public string ConnectionString => Keywords(Url);", shown: None },
            Computed { text: r#"public string PoolConnectionString => $"{Keywords(PoolUrl)};No Reset On Close=true";"#, shown: None },
        ];
        const CACHE: &[Computed] = &[Computed { text: r#"public string Configuration => $"{Host}:{Port},user={User},password={Password}";"#, shown: None }];
        const BUCKET: &[Computed] = &[Computed { text: "public bool ForcePathStyle => true;", shown: Some("ForcePathStyle") }];
        const QUEUE: &[Computed] = &[
            Computed { text: "public string ConnectionString => Keywords(Url);", shown: None },
            Computed { text: "public static implicit operator (string Store, string Url, string Name)(QueueValues queue) => (queue.Store, queue.Url, queue.Name);", shown: None },
        ];
        match category {
            Some(Category::RelationalDatabase) => (DATABASE, true),
            Some(Category::Queue) => (QUEUE, true),
            Some(Category::Cache | Category::KeyValue) => (CACHE, false),
            Some(Category::ObjectStorage) => (BUCKET, false),
            Some(Category::Stream | Category::ReverseProxy) | None => (&[], false),
        }
    }
    /// `PrintMembers` of a record that writes each of `shown` alone, as its generated one writes every member (decision 500).
    fn printed(shown: &[String]) -> csharp::Tokens {
        match shown {
            [] => quote!(private bool PrintMembers(System.Text.StringBuilder builder) => false;),
            shown => {
                let line = format!("builder.Append($\"{}\");", shown.iter().map(|name| format!("{name} = {{{name}}}")).collect::<Vec<_>>().join(", "));
                quote! {
                    private bool PrintMembers(System.Text.StringBuilder builder)
                    {
                        $line
                        return true;
                    }
                }
            }
        }
    }
    let namespace = namespace(project).ok_or_else(|| CodegenError::Unnamed { project: project.to_owned() })?;
    // Each need by its key and its member's name, with the category and member its share sits on, a process's none, its record type, and how
    // `Load` reads each property.
    let records = app.needs.iter().map(|(key, need)| {
        let shared = match &need.needed {
            Needed::Share { category, member, request: _ } => Some((*category, *member)),
            Needed::Process => None,
        };
        let values = format!("{}Values", shared.map_or_else(|| "Process".to_owned(), |(category, _)| AsUpperCamelCase(category.to_string()).to_string()));
        let fields = need.variables.iter().map(|(property, variable)| {
            let read = match (property, shared) {
                (Property::Port, _) => Read::Port,
                (Property::Store, Some((_, member))) => Read::Word(member),
                (
                    Property::Store
                    | Property::Host
                    | Property::User
                    | Property::Password
                    | Property::Database
                    | Property::Url
                    | Property::PoolUrl
                    | Property::Endpoint
                    | Property::Region
                    | Property::Bucket
                    | Property::AccessKeyId
                    | Property::SecretAccessKey
                    | Property::Prefix
                    | Property::Name
                    | Property::Retention,
                    _,
                ) => Read::Text,
            };
            (AsUpperCamelCase(property.to_string()).to_string(), *property, variable.as_str(), read)
        });
        (key, AsUpperCamelCase(key.as_ref()).to_string(), shared, values, fields.collect::<Vec<_>>(), need)
    });
    let records = records.collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| (key, AsUpperCamelCase(key.as_ref()).to_string(), setting)).collect::<Vec<_>>();
    // One record type per category the needs request, by name, with what it computes.
    let types = records.iter().map(|(_, _, shared, values, fields, _)| (values.as_str(), (computed(shared.map(|(category, _)| category)), fields))).collect::<BTreeMap<_, _>>();
    let keyed = types.values().any(|((_, keyed), _)| *keyed);
    let declared = iter::chain(DECLARED, keyed.then_some("Keywords")).chain(types.keys().copied()).collect::<BTreeSet<_>>();
    let keys = records.iter().map(|(key, name, _, _, _, _)| (*key, name)).chain(settings.iter().map(|(key, name, _)| (*key, name)));
    if let Some((key, name)) = keys.into_iter().find(|(_, name)| declared.contains(name.as_str())) {
        return Err(CodegenError::Reserved { key: key.clone(), name: name.clone() });
    }
    // One to a line beneath the record's name, as `dotnet format` leaves a list too long for one.
    let parameters = records.iter().map(|(_, name, _, values, _, _)| format!("Resources.{values} {name}")).chain(settings.iter().map(|(_, name, _)| format!("string {name}")));
    let listed = parameters.map(|parameter| format!("\n    {parameter}")).collect::<Vec<_>>().join(",");
    let found = records.iter().map(|(_, _, _, _, fields, _)| {
        let calls = fields.iter().map(|(_, _, variable, read)| read.called(variable)).collect::<Vec<_>>();
        quote!(new($(for call in calls join (, ) => $call)))
    });
    let found = found.chain(settings.iter().map(|(_, _, setting)| Read::Text.called(&setting.variable))).collect::<Vec<_>>();
    // Each helper a field reads, once, since an unread local function is CS8321.
    let reads = records.iter().flat_map(|(_, _, _, _, fields, _)| fields.iter().map(|(_, _, _, read)| *read)).chain(settings.first().map(|_| Read::Text));
    let mut helpers = reads.collect::<BTreeSet<_>>().into_iter().map(Read::helper).collect::<Vec<_>>();
    helpers.dedup();
    let refused = format!(
        concat!(
            "if (refused.Count > 0) throw new System.InvalidOperationException(",
            "$\"app {name} cannot read its resources: {{string.Join(\", \", refused)}}: start it with `zirbana exec {name} -- <command>`\");"
        ),
        name = app.name
    );
    let body = if found.is_empty() {
        quote!(private static Resources Load(System.Func<string, string?> read) => new();)
    } else {
        quote! {
            private static Resources Load(System.Func<string, string?> read)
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
    let open = records.iter().map(|(_, name, _, _, _, _)| name.clone()).chain(settings.iter().filter(|(_, _, setting)| !setting.secret).map(|(_, name, _)| name.clone()));
    let open = open.collect::<Vec<_>>();
    let nested = types.iter().map(|(values, ((members, _), fields))| {
        let positional = fields.iter().map(|(name, _, _, read)| format!("{} {name}", read.typed())).collect::<Vec<_>>().join(", ");
        let shown = fields.iter().filter(|(_, property, _, _)| !secret(*property)).map(|(name, _, _, _)| name.clone());
        let shown = shown.chain(members.iter().filter_map(|member| member.shown).map(str::to_owned)).collect::<Vec<_>>();
        let hidden = fields.iter().any(|(_, property, _, _)| secret(*property));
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
    let fixtures = records.iter().filter_map(|(_, name, _, _, _, need)| match &need.needed {
        Needed::Share { category: _, member: _, request } => Some(quote!(public const string $name = $(quoted(request.to_string()));)),
        Needed::Process => None,
    });
    let fixtures = fixtures.collect::<Vec<_>>();
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// Generated by zirbana from the declaration of app `{}` at each command that starts from the definition: change the declaration, never this file.", app.name))
        $("#nullable enable")
        global using global::$(namespace.as_str());

        namespace $(namespace.as_str());

        public sealed record Resources($listed)
        {
            public static Resources Load() => Load(System.Environment.GetEnvironmentVariable);

            public static Resources Load(Microsoft.Extensions.Configuration.IConfiguration configuration) => Load(name => configuration[name]);

            $body
            $(if keyed => $['\n']$KEYWORDS)
            $(if settings.iter().any(|(_, _, setting)| setting.secret) => $['\n']$(printed(&open)))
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
    tokens.to_file_string().map_err(|core::fmt::Error| CodegenError::Format { module: namespace })
}
