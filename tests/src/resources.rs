//! Each app's file (decision 344): the golden of each case written byte for byte from its app's record in TypeScript and C#, the folder the
//! TypeScript file takes in its app, read from every `tsconfig*.json` of that app's folder through each relative `extends`, with each refusal by its
//! config, and the namespace of the C# file, with each key it refuses.

use core::assert_matches;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_catalog::{Category, Member, Property, interface};
use zirbana_codegen::typescript::resources::{path, written};
use zirbana_codegen::{App, CodegenError, Need, Needed, Setting, csharp};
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
            share("uploads", "UPLOADS", Category::Queue, Member::Postgres, json!({ "queue": { "name": "uploads" } }))?,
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
