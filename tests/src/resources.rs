//! Each app's file (decision 344): the golden of each case written byte for byte from its app's record in each language, the folder the
//! TypeScript file takes in its app, read from every `tsconfig*.json` of that app's folder through each relative `extends`, with each refusal by its
//! config, the namespace of the C# file, with each key it refuses, the package the Python file takes in its app, read from its `pyproject.toml`,
//! with each refusal by that file, and the Rust module compiled into this crate as an app compiles it, read from a fixture's lookup and printed
//! with no secret, with each key no Rust field spells.

use core::assert_matches;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_catalog::{Category, Member, Property, interface};
use zirbana_codegen::typescript::resources::{path, written};
use zirbana_codegen::{App, CodegenError, Need, Needed, Setting, csharp, python};
use zirbana_types::{Key, Name, Refusal};

/// A setting under `key`, read from `variable`.
fn setting(key: &str, variable: &str, secret: bool) -> Result<(Key, Setting), Refusal> { Ok((Key::try_new(key)?, Setting { variable: variable.to_owned(), secret })) }

/// App `portfolio`, needing every category with a request of each form, and two plain settings and a secret one.
fn portfolio() -> Result<App, Refusal> {
    // A key sharing a part of `category` on `member`, its request as the document states it, each property its variable after `shouted`.
    let share = |key: &str, shouted: &str, category: Category, member: Member, request: Value| -> Result<(Key, Need), Refusal> {
        let variables = interface(category).properties.iter().map(|property| (*property, format!("ZIRBANA_{shouted}_{property}"))).collect();
        Ok((Key::try_new(key)?, Need { needed: Needed::Share { category, member, request }, variables }))
    };
    Ok(App {
        name: Name::try_new("portfolio")?,
        needs: BTreeMap::from_iter([
            share("cache", "CACHE", Category::Cache, Member::Valkey, json!("cache"))?,
            share("db", "DB", Category::RelationalDatabase, Member::Postgres, json!({ "postgres": { "extensions": ["vector"], "structure": { "folder": "./sql", "allow": ["<hazard>"] } } }))?,
            share("events", "EVENTS", Category::Stream, Member::Valkey, json!({ "stream": { "retention": "3d" } }))?,
            share("files", "FILES", Category::ObjectStorage, Member::Seaweedfs, json!({ "bucket": {} }))?,
            share("jobs", "JOBS", Category::Queue, Member::Postgres, json!("queue"))?,
            share(
                "media",
                "MEDIA",
                Category::ObjectStorage,
                Member::Seaweedfs,
                json!({ "bucket": { "public": true, "cors": ["https://example.com", "http://localhost:3000"], "expire": "30d", "versions": true } }),
            )?,
            share("sessions", "SESSIONS", Category::KeyValue, Member::Valkey, json!("kv"))?,
            share("uploads", "UPLOADS", Category::Queue, Member::Postgres, json!({ "receive": { "queue": { "queue": { "name": "uploads" } } } }))?,
        ]),
        settings: BTreeMap::from_iter([setting("apiUrl", "ZIRBANA_API_URL", false)?, setting("logLevel", "ZIRBANA_LOG_LEVEL", false)?, setting("stripeKey", "ZIRBANA_STRIPE_KEY", true)?]),
    })
}

/// App `web`, needing another app's process under `api`, with one plain setting.
fn web() -> Result<App, Refusal> {
    let api = Need { needed: Needed::Process, variables: vec![(Property::Host, "ZIRBANA_API_HOST".to_owned()), (Property::Port, "ZIRBANA_API_PORT".to_owned())] };
    Ok(App { name: Name::try_new("web")?, needs: BTreeMap::from([(Key::try_new("api")?, api)]), settings: BTreeMap::from_iter([setting("logLevel", "ZIRBANA_LOG_LEVEL", false)?]) })
}

/// App `billing`, reading one secret setting alone.
fn billing() -> Result<App, Refusal> { Ok(App { name: Name::try_new("billing")?, needs: BTreeMap::new(), settings: BTreeMap::from_iter([setting("stripeKey", "ZIRBANA_STRIPE_KEY", true)?]) }) }

/// App `portfolio` with no need and no setting.
fn bare() -> Result<App, Refusal> { Ok(App { name: Name::try_new("portfolio")?, needs: BTreeMap::new(), settings: BTreeMap::new() }) }

#[test]
fn portfolio_file_types_each_need_and_setting_and_hides_each_secret() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(written(&portfolio()?)?, include_str!("../fixtures/portfolio/resources.ts"), "decisions [293], [297], [376], [496], [500] to [502], every category and both settings");
    Ok(())
}

#[test]
fn process_of_another_app_gives_its_host_and_port_and_no_fixture() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(written(&web()?)?, include_str!("../fixtures/resources-process.ts"), "decision [533], with no secret to hide");
    Ok(())
}

#[test]
fn secret_setting_alone_is_sealed_over_no_open_field_with_no_port_or_word_read() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(written(&billing()?)?, include_str!("../fixtures/resources-secret.ts"), "decisions [496] and [500]: no helper the record reads none of");
    Ok(())
}

#[test]
fn app_without_needs_or_settings_reads_no_variable() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(written(&bare()?)?, include_str!("../fixtures/app/resources.ts"), "the identity and source alone");
    Ok(())
}

/// What Node prints of a golden file's `resources()` under these variables and no other of the engine's: its record as `JSON.stringify` writes it beside
/// one read of it, which may call `inspect` of `node:util` or `resources()` again, or the message it fails with.
fn ran(golden: &str, variables: &[(&str, &str)], read: &str) -> io::Result<String> {
    const RUN: &str = r#"
const [file, read] = process.argv.slice(1);
const [{ resources }, { inspect }] = await Promise.all([import(file), import("node:util")]);
try {
    const found = resources();
    process.stdout.write(`${JSON.stringify(found)} ${new Function("found", "inspect", "resources", `return ${read}`)(found, inspect, resources)}`);
} catch (error) {
    process.stdout.write(error.message);
}
"#;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(golden);
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let output = Command::new("node").env_clear().envs(inherited).envs(variables.iter().copied()).args(["--input-type=module", "--eval", RUN]).arg(file).arg(read).output()?;
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[rstest]
#[case::one_unset(&[("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", "3000")], "ZIRBANA_LOG_LEVEL is not set")]
#[case::each_unset_or_malformed(
    &[("ZIRBANA_API_PORT", "03000")],
    "ZIRBANA_API_HOST is not set, ZIRBANA_API_PORT holds \"03000\", not a port from 1 to 65535, ZIRBANA_LOG_LEVEL is not set"
)]
#[case::port_past_its_range(&[("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", "65536"), ("ZIRBANA_LOG_LEVEL", "info")], "ZIRBANA_API_PORT holds \"65536\", not a port from 1 to 65535")]
fn file_fails_once_naming_every_variable_unset_or_malformed(#[case] variables: &[(&str, &str)], #[case] refused: &str) -> io::Result<()> {
    let want = format!("app web cannot read its resources: {refused}: start it with `zirbana exec web -- <command>`");
    assert_eq!(ran("resources-process.ts", variables, "found.api.port")?, want, "decision [297]: a port is a whole number from 1 to 65535, written as one");
    Ok(())
}

#[test]
fn file_reads_a_port_as_a_number_at_each_call_and_hides_no_value_without_a_secret() -> io::Result<()> {
    let replaced = r#"(process.env = { ZIRBANA_API_HOST: "10.0.0.2", ZIRBANA_API_PORT: "1", ZIRBANA_LOG_LEVEL: "debug" }, `${typeof found.api.port} ${JSON.stringify(resources())}`)"#;
    let found = ran("resources-process.ts", &[("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", "65535"), ("ZIRBANA_LOG_LEVEL", "info")], replaced)?;
    let want = r#"{"api":{"host":"127.0.0.1","port":65535},"logLevel":"info"} number {"api":{"host":"10.0.0.2","port":1},"logLevel":"debug"}"#;
    assert_eq!(found, want, "decisions [297] and [533]: a process gives its host and port alone, read from the variables as they stand at each call");
    Ok(())
}

/// Every variable of app `portfolio`'s golden file, each secret holding `hush`, which no printed form of a record may show.
const PORTFOLIO: [(&str, &str); 42] = [
    ("ZIRBANA_API_URL", "https://api.example.com"),
    ("ZIRBANA_CACHE_HOST", "127.0.0.1"),
    ("ZIRBANA_CACHE_PASSWORD", "hush-cache"),
    ("ZIRBANA_CACHE_PORT", "6380"),
    ("ZIRBANA_CACHE_PREFIX", "portfolio.cache:"),
    ("ZIRBANA_CACHE_URL", "redis://portfolio.cache:hush-cache@127.0.0.1:6380"),
    ("ZIRBANA_CACHE_USER", "portfolio.cache"),
    ("ZIRBANA_DB_DATABASE", "portfolio_db"),
    ("ZIRBANA_DB_HOST", "127.0.0.1"),
    ("ZIRBANA_DB_PASSWORD", "hush-db"),
    ("ZIRBANA_DB_POOL_URL", "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db"),
    ("ZIRBANA_DB_PORT", "5432"),
    ("ZIRBANA_DB_URL", "postgresql://portfolio_db:hush-db@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_DB_USER", "portfolio_db"),
    ("ZIRBANA_EVENTS_NAME", "portfolio.events"),
    ("ZIRBANA_EVENTS_RETENTION", "3d"),
    ("ZIRBANA_EVENTS_STORE", "valkey"),
    ("ZIRBANA_EVENTS_URL", "redis://e:hush-events@127.0.0.1:6381"),
    ("ZIRBANA_FILES_ACCESS_KEY_ID", "fk"),
    ("ZIRBANA_FILES_BUCKET", "portfolio-files"),
    ("ZIRBANA_FILES_ENDPOINT", "http://127.0.0.1:8333"),
    ("ZIRBANA_FILES_REGION", "us-east-1"),
    ("ZIRBANA_FILES_SECRET_ACCESS_KEY", "hush-files"),
    ("ZIRBANA_JOBS_NAME", "portfolio_jobs"),
    ("ZIRBANA_JOBS_STORE", "postgres"),
    ("ZIRBANA_JOBS_URL", "postgresql://j:hush-jobs@127.0.0.1:5432/queue"),
    ("ZIRBANA_LOG_LEVEL", "warn"),
    ("ZIRBANA_MEDIA_ACCESS_KEY_ID", "mk"),
    ("ZIRBANA_MEDIA_BUCKET", "portfolio-media"),
    ("ZIRBANA_MEDIA_ENDPOINT", "http://127.0.0.1:8333"),
    ("ZIRBANA_MEDIA_REGION", "us-east-1"),
    ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", "hush-media"),
    ("ZIRBANA_SESSIONS_HOST", "127.0.0.1"),
    ("ZIRBANA_SESSIONS_PASSWORD", "hush-sessions"),
    ("ZIRBANA_SESSIONS_PORT", "6382"),
    ("ZIRBANA_SESSIONS_PREFIX", "portfolio.sessions:"),
    ("ZIRBANA_SESSIONS_URL", "redis://s:hush-sessions@127.0.0.1:6382"),
    ("ZIRBANA_SESSIONS_USER", "portfolio.sessions"),
    ("ZIRBANA_STRIPE_KEY", "sk_test_hush"),
    ("ZIRBANA_UPLOADS_NAME", "uploads"),
    ("ZIRBANA_UPLOADS_STORE", "postgres"),
    ("ZIRBANA_UPLOADS_URL", "postgresql://u:hush-uploads@127.0.0.1:5432/queue"),
];

#[test]
fn printed_record_hides_each_secret_that_app_code_reads_as_plain_text() -> io::Result<()> {
    let found = ran("portfolio/resources.ts", &PORTFOLIO, "[found.db.poolUrl, found.files.secretAccessKey, found.stripeKey].join(' ')")?;
    let want = [
        r#"{"cache":{"host":"127.0.0.1","port":6380,"user":"portfolio.cache","prefix":"portfolio.cache:","password":"<hidden>","url":"<hidden>"},"#,
        r#""db":{"host":"127.0.0.1","port":5432,"user":"portfolio_db","database":"portfolio_db","password":"<hidden>","url":"<hidden>","poolUrl":"<hidden>"},"#,
        r#""events":{"store":"valkey","name":"portfolio.events","retention":"3d","url":"<hidden>"},"#,
        r#""files":{"endpoint":"http://127.0.0.1:8333","region":"us-east-1","bucket":"portfolio-files","accessKeyId":"fk","forcePathStyle":true,"#,
        r#""requestChecksumCalculation":"WHEN_REQUIRED","secretAccessKey":"<hidden>"},"jobs":{"store":"postgres","name":"portfolio_jobs","url":"<hidden>"},"#,
        r#""media":{"endpoint":"http://127.0.0.1:8333","region":"us-east-1","bucket":"portfolio-media","accessKeyId":"mk","forcePathStyle":true,"#,
        r#""requestChecksumCalculation":"WHEN_REQUIRED","secretAccessKey":"<hidden>"},"#,
        r#""sessions":{"host":"127.0.0.1","port":6382,"user":"portfolio.sessions","prefix":"portfolio.sessions:","password":"<hidden>","url":"<hidden>"},"#,
        r#""uploads":{"store":"postgres","name":"uploads","url":"<hidden>"},"apiUrl":"https://api.example.com","logLevel":"warn","stripeKey":"<hidden>"} "#,
        "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db hush-files sk_test_hush",
    ];
    assert_eq!(found, want.concat(), "decision [500]: each password, URL, secret key, and secret setting, and no other value");
    Ok(())
}

#[test]
fn record_printed_by_inspect_shows_each_secret_as_a_getter() -> io::Result<()> {
    let printed = ran("portfolio/resources.ts", &PORTFOLIO, "inspect(found, { depth: null })")?;
    assert!(!printed.contains("hush"), "decision [500]: Node's default text form of a record shows no secret: {printed}");
    assert!(printed.contains("password: [Getter]") && printed.contains("bucket: 'portfolio-files'"), "the record printed whole: {printed}");
    Ok(())
}

#[test]
fn queue_whose_store_is_another_member_is_refused() -> io::Result<()> {
    let variables = PORTFOLIO.map(|(name, value)| (name, if name == "ZIRBANA_JOBS_STORE" { "valkey" } else { value }));
    let want = r#"app portfolio cannot read its resources: ZIRBANA_JOBS_STORE holds "valkey", not "postgres": start it with `zirbana exec portfolio -- <command>`"#;
    assert_eq!(ran("portfolio/resources.ts", &variables, "found")?, want, "decision [376]: the member its request resolved to, alone");
    Ok(())
}

/// The folder of app `portfolio` at `/repo/apps/portfolio`.
const FOLDER: &str = "/repo/apps/portfolio";

/// Where the app's file goes in a tree of these files, each a path and its text, the app's folder listing every file directly in it in the order given,
/// as a directory's listing comes in no order.
fn placed(files: &[(&str, &str)]) -> Result<PathBuf, CodegenError> {
    let names = files.iter().map(|(file, _)| Path::new(file)).filter(|file| file.parent() == Some(Path::new(FOLDER))).filter_map(|file| file.file_name()?.to_str());
    path(Path::new(FOLDER), names, |file| files.iter().find(|(path, _)| Path::new(path) == file).map(|(_, text)| (*text).to_owned()).ok_or_else(|| io::ErrorKind::NotFound.into()))
}

#[rstest]
#[case::no_config(&[("/repo/apps/portfolio/package.json", r#"{ "type": "module" }"#)], "/repo/apps/portfolio")]
#[case::config_without_root(&[("/repo/apps/portfolio/tsconfig.json", r#"{ "compilerOptions": { "strict": true } }"#)], "/repo/apps/portfolio")]
#[case::own_root_in_comments_and_trailing_commas(
    &[("/repo/apps/portfolio/tsconfig.json", "{\n  // built by tsc\n  \"compilerOptions\": { \"rootDir\": \"./src/\", },\n}")],
    "/repo/apps/portfolio/src"
)]
#[case::extended_root_at_the_base_folder(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "/repo/apps/portfolio/src"
)]
#[case::extended_without_its_extension(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "./base" }"#), ("/repo/apps/portfolio/base.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#)],
    "/repo/apps/portfolio/lib"
)]
#[case::own_root_over_the_extended(
    &[
        ("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "./base.json", "compilerOptions": { "rootDir": "." } }"#),
        ("/repo/apps/portfolio/base.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#),
    ],
    "/repo/apps/portfolio"
)]
#[case::last_extended_over_the_first(
    &[
        ("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": ["./lib.json", "./src.json"] }"#),
        ("/repo/apps/portfolio/lib.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#),
        ("/repo/apps/portfolio/src.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#),
    ],
    "/repo/apps/portfolio/src"
)]
#[case::build_config_inside_the_app_config(
    &[("/repo/apps/portfolio/tsconfig.json", "{}"), ("/repo/apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    "/repo/apps/portfolio/src"
)]
#[case::root_above_the_app(&[("/repo/apps/portfolio/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "../.." } }"#)], "/repo/apps/portfolio")]
#[case::empty_config(&[("/repo/apps/portfolio/tsconfig.json", "")], "/repo/apps/portfolio")]
#[case::config_of_a_comment_alone(&[("/repo/apps/portfolio/tsconfig.json", "// built by tsc\n")], "/repo/apps/portfolio")]
#[case::options_of_null(&[("/repo/apps/portfolio/tsconfig.json", r#"{ "compilerOptions": null }"#)], "/repo/apps/portfolio")]
#[case::root_of_null_over_the_extended(
    &[
        ("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "./base.json", "compilerOptions": { "rootDir": null } }"#),
        ("/repo/apps/portfolio/base.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#),
    ],
    "/repo/apps/portfolio"
)]
#[case::extended_by_an_absolute_path(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "/repo/tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "/repo/apps/portfolio/src"
)]
#[case::extended_from_the_folder_of_the_config_extending_it(
    &[
        ("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "../../config/app.json" }"#),
        ("/repo/config/app.json", r#"{ "extends": "./base.json" }"#),
        ("/repo/config/base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#),
    ],
    "/repo/apps/portfolio/src"
)]
#[case::extended_by_a_dotted_name_without_its_extension(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "./tsconfig.base" }"#), ("/repo/apps/portfolio/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#)],
    "/repo/apps/portfolio/lib"
)]
#[case::paths_written_with_backslashes(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": ".\\base" }"#), ("/repo/apps/portfolio/base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}\\src\\app" } }"#)],
    "/repo/apps/portfolio/src/app"
)]
#[case::build_info_beside_the_configs(&[("/repo/apps/portfolio/tsconfig.tsbuildinfo", "{ \"root\": [")], "/repo/apps/portfolio")]
#[case::configs_sharing_a_base_that_states_no_root(
    &[
        ("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": ["./src.json", "./a.json", "./b.json"] }"#),
        ("/repo/apps/portfolio/src.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#),
        ("/repo/apps/portfolio/a.json", r#"{ "extends": "./base.json" }"#),
        ("/repo/apps/portfolio/b.json", r#"{ "extends": "./base.json" }"#),
        ("/repo/apps/portfolio/base.json", r#"{ "compilerOptions": { "strict": true } }"#),
    ],
    "/repo/apps/portfolio/src"
)]
fn file_sits_in_the_deepest_root_of_every_config(#[case] files: &[(&str, &str)], #[case] folder: &str) -> Result<(), CodegenError> {
    assert_eq!(placed(files)?, Path::new(folder).join("zirbana/resources.ts"), "decision [344], open row [119], each folder as `tsc --showConfig` of TypeScript 7.1 gives it");
    Ok(())
}

#[test]
fn folder_written_through_another_is_read_as_its_normal_form() -> Result<(), CodegenError> {
    let config = Path::new("/repo/apps/portfolio/tsconfig.json");
    let placed = path(Path::new("/repo/x/../apps/portfolio"), ["tsconfig.json"], |file| {
        (file == config).then(|| r#"{ "compilerOptions": { "rootDir": "./src" } }"#.to_owned()).ok_or_else(|| io::ErrorKind::NotFound.into())
    })?;
    assert_eq!(placed, Path::new("/repo/apps/portfolio/src/zirbana/resources.ts"), "decision [344]: a folder holds a root by its components, as `tsc` resolves each path");
    Ok(())
}

/// Two configs listed either way: the file sits in the first config's root, by name, so the second's is refused.
const SPLIT: [(&str, &str); 2] =
    [("/repo/apps/portfolio/tsconfig.lib.json", r#"{ "compilerOptions": { "rootDir": "lib" } }"#), ("/repo/apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)];

#[rstest]
#[case::roots_where_neither_holds_the_other(&SPLIT, "/repo/apps/portfolio/tsconfig.lib.json", "/repo/apps/portfolio/lib", "/repo/apps/portfolio/src")]
#[case::the_same_listed_the_other_way(&[SPLIT[1], SPLIT[0]], "/repo/apps/portfolio/tsconfig.lib.json", "/repo/apps/portfolio/lib", "/repo/apps/portfolio/src")]
#[case::root_a_base_states_from_its_own_folder_outside_the_app(
    &[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    "/repo/apps/portfolio/tsconfig.json",
    "/repo/src",
    FOLDER
)]
fn root_that_holds_no_folder_the_file_sits_in_is_refused_by_config(#[case] files: &[(&str, &str)], #[case] by: &str, #[case] stated: &str, #[case] sits: &str) {
    assert_matches!(placed(files), Err(CodegenError::Roots { config, root, place }) if config == Path::new(by) && root == Path::new(stated) && place == Path::new(sits));
}

#[test]
fn root_rising_above_the_root_of_the_tree_is_refused_at_its_config() {
    let refused = placed(&[("/repo/apps/portfolio/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "../../../../out" } }"#)]);
    assert_matches!(refused, Err(CodegenError::Above { config, path, source: _ }) if config == Path::new("/repo/apps/portfolio/tsconfig.json") && path == Path::new("/repo/apps/portfolio/../../../../out"));
}

#[rstest]
#[case::scoped_package("@tsconfig/node24/tsconfig.json")]
#[case::bare_file_name("tsconfig.base.json")]
fn extends_into_a_package_is_refused_by_name(#[case] extends: &str) {
    let refused = placed(&[("/repo/apps/portfolio/tsconfig.json", &format!(r#"{{ "extends": "{extends}" }}"#))]);
    assert_matches!(refused, Err(CodegenError::Package { config, extends: named }) if config == Path::new("/repo/apps/portfolio/tsconfig.json") && named == extends);
}

#[rstest]
#[case::without_its_extension(r#"{ "extends": "./absent" }"#)]
#[case::with_its_extension(r#"{ "extends": "./absent.json" }"#)]
#[case::beside_a_root_of_its_own(r#"{ "extends": "./absent", "compilerOptions": { "rootDir": "src" } }"#)]
fn extends_naming_no_file_is_refused_at_the_path_it_tried_last(#[case] text: &str) {
    let refused = placed(&[("/repo/apps/portfolio/tsconfig.json", text)]);
    let tried = Path::new("/repo/apps/portfolio/absent.json");
    assert_matches!(refused, Err(CodegenError::Unread { config, source }) if config == tried && source.kind() == io::ErrorKind::NotFound, "TS5083 of `tsc -p`, own root or none");
}

/// Each text `tsc -p` of TypeScript 7.1 refuses: TS5024, TS1005, TS1327, and TS5092.
#[rstest]
#[case::root_of_a_number(r#"{ "compilerOptions": { "rootDir": 3 } }"#)]
#[case::options_as_a_list(r#"{ "compilerOptions": ["src"] }"#)]
#[case::comma_left_out(r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)]
#[case::single_quotes("{ 'compilerOptions': { 'rootDir': 'src' } }")]
#[case::names_without_quotes(r#"{ compilerOptions: { rootDir: "src" } }"#)]
#[case::config_as_a_list(r#"["src"]"#)]
fn config_that_is_no_object_of_options_is_refused_at_its_path(#[case] text: &str) {
    let refused = placed(&[("/repo/apps/portfolio/tsconfig.json", text)]);
    assert_matches!(refused, Err(CodegenError::Config { config, source: _ }) if config == Path::new("/repo/apps/portfolio/tsconfig.json"));
}

#[test]
fn configs_extending_each_other_are_refused_at_the_first_read_twice() {
    let refused = placed(&[("/repo/apps/portfolio/tsconfig.json", r#"{ "extends": "./a.json" }"#), ("/repo/apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)]);
    assert_matches!(refused, Err(CodegenError::Circular { config }) if config == Path::new("/repo/apps/portfolio/tsconfig.json"));
}

// --- [CSHARP]

#[rstest]
#[case::every_category_and_setting(portfolio(), "apps/portfolio/Portfolio.csproj", include_str!("../fixtures/portfolio/Zirbana.g.cs"))]
#[case::process_of_another_app(web(), "apps/web/Web.csproj", include_str!("../fixtures/resources-process.g.cs"))]
#[case::secret_setting_alone(billing(), "Billing.csproj", include_str!("../fixtures/resources-secret.g.cs"))]
#[case::no_need_or_setting(bare(), "apps/portfolio/Portfolio.csproj", include_str!("../fixtures/app/Zirbana.g.cs"))]
fn csharp_file_of_each_app_is_its_golden(#[case] app: Result<App, Refusal>, #[case] project: &str, #[case] golden: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(csharp::written(&app?, Path::new(project))?, golden, "decisions [295], [297], [376], [498], and [500] to [502], under project `{project}`");
    Ok(())
}

/// The namespace of each project file as `dotnet new classlib -n <name>` of SDK 11.0.100 writes it, which a test project made the same way nests in.
#[rstest]
#[case::plain("Api", "Api")]
#[case::dotted("Shop.Api", "Shop.Api")]
#[case::hyphen("my-api", "my_api")]
#[case::space("Big App", "Big_App")]
#[case::leading_digit("3d.Api", "_3d.Api")]
#[case::digit_after_a_dot("Api.2.Web", "Api._2.Web")]
#[case::trailing_dot("x.", "x_")]
#[case::letter_outside_ascii("é-api", "é_api")]
fn csharp_namespace_is_the_one_dotnet_new_writes_for_its_project(#[case] name: &str, #[case] namespace: &str) -> Result<(), Box<dyn core::error::Error>> {
    let file = csharp::written(&bare()?, &Path::new("apps").join(format!("{name}.csproj")))?;
    let opening = file.lines().filter(|line| line.starts_with("global using ") || line.starts_with("namespace ")).collect::<Vec<_>>();
    assert_eq!(opening, [format!("global using global::{namespace};"), format!("namespace {namespace};")], "decision [295], project `{name}.csproj`");
    Ok(())
}

/// Each name a key takes in C# that the file, a record, or every object declares already, which SDK 11.0.100 refused with CS0102, CS0108, CS0542,
/// CS8859, or CS8866, beside the needs of every category.
#[rstest]
#[case::method_of_the_file("load", "Load")]
#[case::member_of_every_object("toString", "ToString")]
#[case::member_of_every_record("equalityContract", "EqualityContract")]
#[case::name_no_record_holds("clone", "Clone")]
#[case::type_holding_it("resources", "Resources")]
#[case::type_holding_each_fixture("fixtures", "Fixtures")]
#[case::record_of_a_category("cacheValues", "CacheValues")]
fn csharp_setting_named_as_a_member_the_file_declares_is_refused(#[case] key: &str, #[case] name: &str) -> Result<(), Refusal> {
    let app = App { settings: BTreeMap::from_iter([setting(key, "ZIRBANA_SETTING", false)?]), ..portfolio()? };
    assert_matches!(csharp::written(&app, Path::new("Api.csproj")), Err(CodegenError::Reserved { key: refused, name: named }) if refused.as_ref() == key && named == name);
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::parent_folder("apps/..")]
fn csharp_project_that_names_no_file_is_refused(#[case] project: &str) -> Result<(), Refusal> {
    assert_matches!(csharp::written(&bare()?, Path::new(project)), Err(CodegenError::Unnamed { project: named }) if named == Path::new(project));
    Ok(())
}

#[test]
fn csharp_need_named_as_a_member_of_every_record_is_refused() -> Result<(), Refusal> {
    let app = App { needs: BTreeMap::from([(Key::try_new("deconstruct")?, Need { needed: Needed::Process, variables: Vec::new() })]), ..web()? };
    assert_matches!(csharp::written(&app, Path::new("Web.csproj")), Err(CodegenError::Reserved { key, name }) if key.as_ref() == "deconstruct" && name == "Deconstruct");
    Ok(())
}

// --- [PYTHON]

/// App `tools`, whose keys spell a keyword, the class `Resources`, and the two names a field of `Resources` would shadow for the fields after it.
fn tools() -> Result<App, Refusal> {
    // Each property of `category` with its variable after `key`.
    let shouted = |key: &str, category| interface(category).properties.iter().map(|property| (*property, format!("ZIRBANA_{key}_{property}"))).collect();
    let class = Need { needed: Needed::Share { category: Category::Queue, member: Member::Postgres, request: json!("queue") }, variables: shouted("CLASS", Category::Queue) };
    let resources = Need { needed: Needed::Share { category: Category::Cache, member: Member::Valkey, request: json!("cache") }, variables: shouted("RESOURCES", Category::Cache) };
    Ok(App {
        name: Name::try_new("tools")?,
        needs: BTreeMap::from([(Key::try_new("class")?, class), (Key::try_new("resources")?, resources)]),
        settings: BTreeMap::from_iter([setting("field", "ZIRBANA_FIELD", true)?, setting("str", "ZIRBANA_STR", true)?]),
    })
}

#[rstest]
#[case::every_category_and_setting(portfolio(), include_str!("../fixtures/portfolio/resources.py"))]
#[case::process_of_another_app(web(), include_str!("../fixtures/resources-process.py"))]
#[case::secret_setting_alone(billing(), include_str!("../fixtures/resources-secret.py"))]
#[case::no_need_or_setting(bare(), include_str!("../fixtures/app/resources.py"))]
#[case::keys_spelled_as_names_python_or_the_file_holds(tools(), include_str!("../fixtures/resources-reserved.py"))]
fn python_file_of_each_app_is_its_golden(#[case] app: Result<App, Refusal>, #[case] golden: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(python::resources::written(&app?)?, golden, "decisions [297], [376], [497], [500] to [503], and [533]");
    Ok(())
}

/// What Python prints of `read`, an expression over the golden file loaded as module `file` beside `os`, `json`, and `dataclasses`, under these
/// variables and no other of the engine's, or the message a `LookupError` of it holds, writing no bytecode beside the golden.
fn evaluated(golden: &str, variables: &[(&str, &str)], read: &str) -> io::Result<String> {
    const RUN: &str = r#"
import dataclasses, importlib.util, json, os, sys
golden, read = sys.argv[1:]
spec = importlib.util.spec_from_file_location("resources", golden)
file = sys.modules["resources"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(file)
try:
    sys.stdout.write(str(eval(read, {"file": file, "os": os, "json": json, "dataclasses": dataclasses})))
except LookupError as error:
    sys.stdout.write(str(error))
"#;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let mut command = Command::new(root.join("../.venv/bin/python"));
    command.env_clear().envs(inherited).envs(variables.iter().copied()).args(["-I", "-B", "-c", RUN]).arg(root.join("fixtures").join(golden)).arg(read);
    let output = command.output()?;
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[rstest]
#[case::one_unset(&[("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", "3000")], "ZIRBANA_LOG_LEVEL is not set")]
#[case::each_unset_or_malformed(
    &[("ZIRBANA_API_PORT", "03000")],
    "ZIRBANA_API_HOST is not set, ZIRBANA_API_PORT holds '03000', not a port from 1 to 65535, ZIRBANA_LOG_LEVEL is not set"
)]
fn python_file_fails_once_naming_every_variable_unset_or_malformed(#[case] variables: &[(&str, &str)], #[case] refused: &str) -> io::Result<()> {
    let want = format!("app web cannot read its resources: {refused}: start it with `zirbana exec web -- <command>`");
    assert_eq!(evaluated("resources-process.py", variables, "file.resources()")?, want, "decision [297]: every variable unset or malformed, in one failure");
    Ok(())
}

/// Each text that is no whole number from 1 to 65535 written as one, those Python's `int` reads among them.
#[rstest]
#[case::past_its_range("65536")]
#[case::zero("0")]
#[case::with_a_sign_int_reads("+3000")]
#[case::with_an_underscore_int_reads("3_000")]
#[case::in_digits_outside_ascii_int_reads("\u{663}\u{660}\u{660}\u{660}")]
#[case::set_empty("")]
fn python_port_written_as_no_whole_number_from_1_to_65535_is_refused(#[case] port: &str) -> io::Result<()> {
    let variables = [("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", port), ("ZIRBANA_LOG_LEVEL", "info")];
    let want = format!("app web cannot read its resources: ZIRBANA_API_PORT holds '{port}', not a port from 1 to 65535: start it with `zirbana exec web -- <command>`");
    assert_eq!(evaluated("resources-process.py", &variables, "file.resources()")?, want, "decision [297]: a port is a whole number from 1 to 65535, written as one");
    Ok(())
}

#[test]
fn python_file_reads_a_port_as_an_int_at_each_call_and_hides_no_value_without_a_secret() -> io::Result<()> {
    let replaced = concat!(
        "' '.join((repr(file.resources()), type(file.resources().api.port).__name__, ",
        "repr((os.environ.update(ZIRBANA_API_HOST='10.0.0.2', ZIRBANA_API_PORT='1', ZIRBANA_LOG_LEVEL='debug'), file.resources())[1])))",
    );
    let found = evaluated("resources-process.py", &[("ZIRBANA_API_HOST", "127.0.0.1"), ("ZIRBANA_API_PORT", "65535"), ("ZIRBANA_LOG_LEVEL", "info")], replaced)?;
    let want = "Resources(api=Api(host='127.0.0.1', port=65535), log_level='info') int Resources(api=Api(host='10.0.0.2', port=1), log_level='debug')";
    assert_eq!(found, want, "decisions [297] and [533]: a process gives its host and port alone, read from the variables as they stand at each call");
    Ok(())
}

#[test]
fn python_printed_record_hides_each_secret_that_app_code_reads_as_plain_text() -> io::Result<()> {
    let found = evaluated("portfolio/resources.py", &PORTFOLIO, "(lambda found: ' '.join((str(found), found.db.pool_url, found.files.secret_access_key, found.stripe_key)))(file.resources())")?;
    let want = [
        "Resources(cache=Cache(host='127.0.0.1', port=6380, user='portfolio.cache', prefix='portfolio.cache:'), ",
        "db=Db(host='127.0.0.1', port=5432, user='portfolio_db', database='portfolio_db'), events=Events(store='valkey', name='portfolio.events', retention='3d'), ",
        "files=Files(endpoint='http://127.0.0.1:8333', region='us-east-1', bucket='portfolio-files', access_key_id='fk'), jobs=Jobs(store='postgres', name='portfolio_jobs'), ",
        "media=Media(endpoint='http://127.0.0.1:8333', region='us-east-1', bucket='portfolio-media', access_key_id='mk'), ",
        "sessions=Sessions(host='127.0.0.1', port=6382, user='portfolio.sessions', prefix='portfolio.sessions:'), uploads=Uploads(store='postgres', name='uploads'), ",
        "api_url='https://api.example.com', log_level='warn') ",
        "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db hush-files sk_test_hush",
    ];
    assert_eq!(found, want.concat(), "decision [500]: each password, URL, secret key, and secret setting, and no other value, left out of `repr`");
    Ok(())
}

#[test]
fn python_queue_whose_store_is_another_member_is_refused() -> io::Result<()> {
    let variables = PORTFOLIO.map(|(name, value)| (name, if name == "ZIRBANA_JOBS_STORE" { "valkey" } else { value }));
    let want = "app portfolio cannot read its resources: ZIRBANA_JOBS_STORE holds 'valkey', not 'postgres': start it with `zirbana exec portfolio -- <command>`";
    assert_eq!(evaluated("portfolio/resources.py", &variables, "file.resources()")?, want, "decision [376]: the member its request resolved to, alone");
    Ok(())
}

#[rstest]
#[case::each_share_of_every_category("portfolio/resources.py", json!({
    "cache": ["cache", "Cache"],
    "db": [{ "postgres": { "extensions": ["vector"], "structure": { "folder": "./sql", "allow": ["<hazard>"] } } }, "Db"],
    "events": [{ "stream": { "retention": "3d" } }, "Events"],
    "files": [{ "bucket": {} }, "Files"],
    "jobs": ["queue", "Jobs"],
    "media": [{ "bucket": { "public": true, "cors": ["https://example.com", "http://localhost:3000"], "expire": "30d", "versions": true } }, "Media"],
    "sessions": ["kv", "Sessions"],
    "uploads": [{ "receive": { "queue": { "queue": { "name": "uploads" } } } }, "Uploads"],
}))]
#[case::no_process_of_another_app("resources-process.py", json!({}))]
#[case::keys_spelled_as_names_python_or_the_file_holds("resources-reserved.py", json!({ "class_": ["queue", "Class"], "resources": ["cache", "Resources_"] }))]
fn python_fixture_holds_each_share_request_and_the_record_class_it_builds(#[case] golden: &str, #[case] want: Value) -> Result<(), Box<dyn core::error::Error>> {
    let read = "json.dumps({entry.name: [json.loads(getattr(file.fixtures, entry.name).request), getattr(file.fixtures, entry.name).record.__name__] for entry in dataclasses.fields(file.fixtures)})";
    let found: Value = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&evaluated(golden, &[], read)?))?;
    assert_eq!(found, want, "decisions [497] and [503]: each share's request in its document form, beside the class of its own record");
    Ok(())
}

#[test]
fn python_keys_spelled_as_names_python_or_the_file_holds_read_each_value() -> io::Result<()> {
    let variables = [
        ("ZIRBANA_CLASS_NAME", "tools_class"),
        ("ZIRBANA_CLASS_STORE", "postgres"),
        ("ZIRBANA_CLASS_URL", "postgresql://q:hush-class@127.0.0.1:5432/queue"),
        ("ZIRBANA_FIELD", "hush-field"),
        ("ZIRBANA_RESOURCES_HOST", "127.0.0.1"),
        ("ZIRBANA_RESOURCES_PASSWORD", "hush-resources"),
        ("ZIRBANA_RESOURCES_PORT", "6380"),
        ("ZIRBANA_RESOURCES_PREFIX", "tools.resources:"),
        ("ZIRBANA_RESOURCES_URL", "redis://r:hush-resources@127.0.0.1:6380"),
        ("ZIRBANA_RESOURCES_USER", "tools.resources"),
        ("ZIRBANA_STR", "hush-str"),
    ];
    let found = evaluated("resources-reserved.py", &variables, "(lambda found: ' '.join((str(found), found.field_, found.str_)))(file.resources())")?;
    let want =
        "Resources(class_=Class(store='postgres', name='tools_class'), resources=Resources_(host='127.0.0.1', port=6380, user='tools.resources', prefix='tools.resources:')) hush-field hush-str";
    assert_eq!(found, want, "PEP 8: a trailing underscore keeps a key clear of a keyword and of each name the file defines or reads where it stands");
    Ok(())
}

/// The folder of app `api` at `/repo/apps/api`.
const API: &str = "/repo/apps/api";

/// Where the Python app's file goes under these files, each a path and its text, and these folders, as `held` finds them.
fn packaged(files: &[(&str, &str)], folders: &[&str]) -> Result<PathBuf, CodegenError> {
    let read = |file: &Path| files.iter().find(|(path, _)| Path::new(path) == file).map(|(_, text)| (*text).to_owned()).ok_or_else(|| io::ErrorKind::NotFound.into());
    python::resources::path(Path::new(API), read, |folder| Ok(folders.iter().any(|held| Path::new(held) == folder)))
}

/// Each layout `uv init` 0.13.10 writes, and the module `uv_build` builds from it.
#[rstest]
#[case::package_under_src(r#"[project]
name = "api""#, &["/repo/apps/api/src/api"], "/repo/apps/api/src/api")]
#[case::app_with_no_package(r#"[project]
name = "api""#, &[], "/repo/apps/api/api")]
#[case::name_in_capitals_dots_and_runs_of_separators(r#"[project]
name = "My.App--Name""#, &["/repo/apps/api/src/my_app_name"], "/repo/apps/api/src/my_app_name")]
#[case::module_uv_init_names_for_a_name_that_spells_none(r#"[project]
name = "3d-tool"

[tool.uv.build-backend]
module-name = "_3d_tool""#, &["/repo/apps/api/src/_3d_tool"], "/repo/apps/api/src/_3d_tool")]
#[case::module_of_a_namespace_package(r#"[project]
name = "acme-api"

[tool.uv.build-backend]
module-name = "acme.api""#, &["/repo/apps/api/src/acme/api"], "/repo/apps/api/src/acme/api")]
#[case::package_at_the_root_beside_other_tools(r#"[project]
name = "api"

[tool.ruff]
line-length = 100

[tool.uv]
package = false"#, &["/repo/apps/api/src/other"], "/repo/apps/api/api")]
fn python_file_sits_inside_the_package_its_project_names(#[case] pyproject: &str, #[case] folders: &[&str], #[case] package: &str) -> Result<(), CodegenError> {
    assert_eq!(packaged(&[("/repo/apps/api/pyproject.toml", pyproject)], folders)?, Path::new(package).join("zirbana/__init__.py"), "decision [344], open row [94]");
    Ok(())
}

#[test]
fn python_app_with_no_project_file_is_refused_at_its_path() {
    let refused = packaged(&[], &[]);
    assert_matches!(refused, Err(CodegenError::Unread { config, source }) if config == Path::new("/repo/apps/api/pyproject.toml") && source.kind() == io::ErrorKind::NotFound);
}

#[rstest]
#[case::no_project_table("[tool.uv]\npackage = false")]
#[case::project_with_no_name("[project]\nversion = \"0.1.0\"")]
#[case::modules_listed(
    r#"[project]
name = "api"

[tool.uv.build-backend]
module-name = ["api", "worker"]"#
)]
#[case::no_toml("[project\nname = \"api\"")]
fn python_project_file_that_names_no_one_package_is_refused_at_its_path(#[case] pyproject: &str) {
    let refused = packaged(&[("/repo/apps/api/pyproject.toml", pyproject)], &[]);
    assert_matches!(refused, Err(CodegenError::Project { config, source: _ }) if config == Path::new("/repo/apps/api/pyproject.toml"));
}

#[test]
fn python_package_folder_that_cannot_be_read_is_refused_at_its_path() {
    let refused = python::resources::path(Path::new(API), |_| Ok("[project]\nname = \"api\"".to_owned()), |_| Err(io::ErrorKind::PermissionDenied.into()));
    assert_matches!(refused, Err(CodegenError::Unread { config, source }) if config == Path::new("/repo/apps/api/src/api") && source.kind() == io::ErrorKind::PermissionDenied);
}

// --- [RUST]

#[rstest]
#[case::every_category_and_setting(portfolio(), include_str!("../fixtures/portfolio/backend/mod.rs"))]
#[case::process_of_another_app(web(), include_str!("../fixtures/resources-process.rs"))]
#[case::no_need_or_setting(bare(), include_str!("../fixtures/app/backend/mod.rs"))]
fn rust_file_of_each_app_is_its_golden(#[case] app: Result<App, Refusal>, #[case] golden: &str) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(zirbana_codegen::rust::written(&app?)?, golden, "decisions [296], [297], [376], [495], [499] to [503], and [533]");
    Ok(())
}

#[test]
fn rust_key_spelled_as_a_keyword_takes_its_raw_identifier() -> Result<(), Box<dyn core::error::Error>> {
    let app = App { settings: BTreeMap::from_iter([setting("type", "ZIRBANA_TYPE", false)?]), ..bare()? };
    let file = zirbana_codegen::rust::written(&app)?;
    let spelled = file.lines().filter(|line| line.contains("type")).collect::<Vec<_>>();
    let want = ["    /// Setting `type`, read from `ZIRBANA_TYPE`.", "    pub r#type: String,", "        r#type: read.text(\"\", \"ZIRBANA_TYPE\"),"];
    assert_eq!(spelled, want, "The Rust Reference, Keywords: a strict keyword is a field only as a raw identifier");
    Ok(())
}

/// Each keyword no raw identifier spells (The Rust Reference, Identifiers), as a key of `needs` and as a setting.
#[rstest]
fn rust_key_that_no_identifier_spells_is_refused(#[values("crate", "self", "super")] key: &str, #[values(true, false)] needed: bool) -> Result<(), Refusal> {
    let app = if needed {
        App { needs: BTreeMap::from([(Key::try_new(key)?, Need { needed: Needed::Process, variables: vec![(Property::Host, "ZIRBANA_X_HOST".to_owned())] })]), ..bare()? }
    } else {
        App { settings: BTreeMap::from_iter([setting(key, "ZIRBANA_X", false)?]), ..bare()? }
    };
    assert_matches!(zirbana_codegen::rust::written(&app), Err(CodegenError::Unspelled { key: refused, source: _ }) if refused.as_ref() == key);
    Ok(())
}

/// App `portfolio`'s golden as a module of this crate, compiled as an app compiles it, under `#[rustfmt::skip]` (decision 499); each lint it expects is
/// one of this repository's that an app's own lints leave out.
#[rustfmt::skip]
#[expect(clippy::disallowed_methods, clippy::inline_trait_bounds, clippy::std_instead_of_core, unreachable_pub, reason = "Lints of this repository alone, which an app does not run")]
#[cfg_attr(
    dylint_lib = "rasm_lints",
    expect(discarded_error, empty_string_default, manual_error_impl, parameterizable_body, stringified_error, reason = "Rasm's lints, which an app's `std` alone does not meet")
)]
#[path = "../fixtures/portfolio/backend/mod.rs"]
mod backend;

/// A lookup answering each value of `values` by its property's name, as a fixture of crate `zirbana` answers (decision 503).
fn lookup<'values>(values: &'values [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'values { |name| values.iter().find(|(property, _)| *property == name).map(|(_, value)| (*value).to_owned()) }

/// Every value app `portfolio`'s records read, by property name, each secret holding `hush`, a queue's store `postgres`, and one variable of the
/// engine's beside them, which no lookup by property reads.
const VALUES: [(&str, &str); 17] = [
    ("ACCESS_KEY_ID", "fk"),
    ("BUCKET", "portfolio-files"),
    ("DATABASE", "portfolio"),
    ("ENDPOINT", "http://127.0.0.1:8333"),
    ("HOST", "127.0.0.1"),
    ("NAME", "portfolio_jobs"),
    ("PASSWORD", "hush-db"),
    ("POOL_URL", "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db"),
    ("PORT", "5432"),
    ("PREFIX", "portfolio.cache:"),
    ("REGION", "us-east-1"),
    ("RETENTION", "3d"),
    ("SECRET_ACCESS_KEY", "hush-files"),
    ("STORE", "postgres"),
    ("URL", "postgresql://portfolio_db:hush-db@127.0.0.1:5432/portfolio_db"),
    ("USER", "portfolio_db"),
    ("ZIRBANA_DB_HOST", "10.0.0.9"),
];

#[test]
fn rust_record_read_from_a_lookup_holds_each_value_by_its_property() -> Result<(), backend::Unset> {
    let db = backend::RelationalDatabase::read(lookup(&VALUES))?;
    let read = (db.host.as_str(), db.port.get(), db.user.as_str(), db.password.as_str(), db.database.as_str(), db.url.as_str(), db.pool_url.as_str());
    let want =
        ("127.0.0.1", 5432, "portfolio_db", "hush-db", "portfolio", "postgresql://portfolio_db:hush-db@127.0.0.1:5432/portfolio_db", "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db");
    assert_eq!(read, want, "decision [503]: each value by its property's name, each secret as the plain text it is (decision [500])");
    let files = backend::ObjectStorage::read(lookup(&VALUES))?;
    assert!(files.force_path_style, "decision [502]: path-style addressing, a literal of the file");
    Ok(())
}

#[test]
fn rust_record_printed_by_debug_shows_no_password_url_key_or_secret() -> Result<(), backend::Unset> {
    let stream = [("STORE", "valkey"), ("URL", "redis://e:hush-events@127.0.0.1:6381"), ("NAME", "portfolio.events"), ("RETENTION", "3d")];
    let resources = backend::Resources {
        cache: backend::Cache::read(lookup(&VALUES))?,
        db: backend::RelationalDatabase::read(lookup(&VALUES))?,
        events: backend::Stream::read(lookup(&stream))?,
        files: backend::ObjectStorage::read(lookup(&VALUES))?,
        jobs: backend::Queue::read(lookup(&VALUES))?,
        media: backend::ObjectStorage::read(lookup(&VALUES))?,
        sessions: backend::KeyValue::read(lookup(&VALUES))?,
        uploads: backend::Queue::read(lookup(&VALUES))?,
        api_url: "https://api.example.com".to_owned(),
        log_level: "warn".to_owned(),
        stripe_key: "sk_test_hush".to_owned(),
    };
    let want = [
        r#"Resources { cache: Cache { host: "127.0.0.1", port: 5432, user: "portfolio_db", prefix: "portfolio.cache:", .. }, "#,
        r#"db: RelationalDatabase { host: "127.0.0.1", port: 5432, user: "portfolio_db", database: "portfolio", .. }, "#,
        r#"events: Stream { store: Valkey, name: "portfolio.events", retention: "3d", .. }, "#,
        r#"files: ObjectStorage { endpoint: "http://127.0.0.1:8333", region: "us-east-1", bucket: "portfolio-files", access_key_id: "fk", force_path_style: true, .. }, "#,
        r#"jobs: Queue { store: Postgres, name: "portfolio_jobs", .. }, "#,
        r#"media: ObjectStorage { endpoint: "http://127.0.0.1:8333", region: "us-east-1", bucket: "portfolio-files", access_key_id: "fk", force_path_style: true, .. }, "#,
        r#"sessions: KeyValue { host: "127.0.0.1", port: 5432, user: "portfolio_db", prefix: "portfolio.cache:", .. }, "#,
        r#"uploads: Queue { store: Postgres, name: "portfolio_jobs", .. }, api_url: "https://api.example.com", log_level: "warn", .. }"#,
    ];
    assert_eq!(format!("{resources:?}"), want.concat(), "decision [500]: each record's own `Debug`, ending in `..` where it hides a field");
    Ok(())
}

/// Each port value a record refuses, and none it takes: a whole number from 1 to 65535, written as one (decision 297), as the TypeScript file reads it.
#[rstest]
#[case::missing(None, "PORT is not set")]
#[case::zero(Some("0"), r#"PORT holds "0", not a port from 1 to 65535"#)]
#[case::past_its_range(Some("65536"), r#"PORT holds "65536", not a port from 1 to 65535"#)]
#[case::leading_zero(Some("05432"), r#"PORT holds "05432", not a port from 1 to 65535"#)]
#[case::signed(Some("+5432"), r#"PORT holds "+5432", not a port from 1 to 65535"#)]
#[case::empty(Some(""), r#"PORT holds "", not a port from 1 to 65535"#)]
#[case::not_a_number(Some("http"), r#"PORT holds "http", not a port from 1 to 65535"#)]
fn rust_record_read_refuses_a_port_unset_or_malformed(#[case] port: Option<&str>, #[case] fault: &str) {
    let values = [("HOST", "127.0.0.1"), ("USER", "u"), ("PASSWORD", "p"), ("PREFIX", "c:"), ("URL", "redis://u:p@127.0.0.1:6380")];
    let values = core::iter::chain(values, port.map(|port| ("PORT", port))).collect::<Vec<_>>();
    let want = format!("app portfolio cannot read its resources: {fault}: start it with `zirbana exec portfolio -- <command>`");
    assert_matches!(backend::Cache::read(lookup(&values)), Err(unset) if unset.to_string() == want, "decision [297], `PORT` {port:?}");
}

#[rstest]
#[case::lowest("1", 1)]
#[case::highest("65535", 65535)]
fn rust_record_read_takes_a_port_at_each_end_of_its_range(#[case] port: &str, #[case] want: u16) -> Result<(), backend::Unset> {
    let values = [("HOST", "127.0.0.1"), ("PORT", port), ("USER", "u"), ("PASSWORD", "p"), ("PREFIX", "c:"), ("URL", "redis://u:p@127.0.0.1:6380")];
    assert_eq!(backend::KeyValue::read(lookup(&values))?.port.get(), want, "decision [297]: 1 to 65535 inclusive");
    Ok(())
}

#[test]
fn rust_queue_whose_store_is_another_member_is_refused_with_each_value_unset() {
    let read = backend::Queue::<backend::Postgres>::read(lookup(&[("STORE", "valkey")]));
    let want = r#"app portfolio cannot read its resources: STORE holds "valkey", not "postgres", URL is not set, NAME is not set: start it with `zirbana exec portfolio -- <command>`"#;
    assert_matches!(read, Err(unset) if format!("{unset:?}") == want, "decisions [297] and [376], printed by `Debug` as `main` prints it (decision [499])");
}

#[test]
fn rust_resources_with_no_variable_set_name_every_one_in_one_failure() {
    let named = [
        "ZIRBANA_CACHE_HOST",
        "ZIRBANA_CACHE_PORT",
        "ZIRBANA_CACHE_USER",
        "ZIRBANA_CACHE_PASSWORD",
        "ZIRBANA_CACHE_PREFIX",
        "ZIRBANA_CACHE_URL",
        "ZIRBANA_DB_HOST",
        "ZIRBANA_DB_PORT",
        "ZIRBANA_DB_USER",
        "ZIRBANA_DB_PASSWORD",
        "ZIRBANA_DB_DATABASE",
        "ZIRBANA_DB_URL",
        "ZIRBANA_DB_POOL_URL",
        "ZIRBANA_EVENTS_STORE",
        "ZIRBANA_EVENTS_URL",
        "ZIRBANA_EVENTS_NAME",
        "ZIRBANA_EVENTS_RETENTION",
        "ZIRBANA_FILES_ENDPOINT",
        "ZIRBANA_FILES_REGION",
        "ZIRBANA_FILES_BUCKET",
        "ZIRBANA_FILES_ACCESS_KEY_ID",
        "ZIRBANA_FILES_SECRET_ACCESS_KEY",
        "ZIRBANA_JOBS_STORE",
        "ZIRBANA_JOBS_URL",
        "ZIRBANA_JOBS_NAME",
        "ZIRBANA_MEDIA_ENDPOINT",
        "ZIRBANA_MEDIA_REGION",
        "ZIRBANA_MEDIA_BUCKET",
        "ZIRBANA_MEDIA_ACCESS_KEY_ID",
        "ZIRBANA_MEDIA_SECRET_ACCESS_KEY",
        "ZIRBANA_SESSIONS_HOST",
        "ZIRBANA_SESSIONS_PORT",
        "ZIRBANA_SESSIONS_USER",
        "ZIRBANA_SESSIONS_PASSWORD",
        "ZIRBANA_SESSIONS_PREFIX",
        "ZIRBANA_SESSIONS_URL",
        "ZIRBANA_UPLOADS_STORE",
        "ZIRBANA_UPLOADS_URL",
        "ZIRBANA_UPLOADS_NAME",
        "ZIRBANA_API_URL",
        "ZIRBANA_LOG_LEVEL",
        "ZIRBANA_STRIPE_KEY",
    ];
    let want = format!("app portfolio cannot read its resources: {} is not set: start it with `zirbana exec portfolio -- <command>`", named.join(" is not set, "));
    assert_matches!(backend::resources(), Err(unset) if unset.to_string() == want, "decision [297]: every variable of the app, read at the call, in one failure");
}
