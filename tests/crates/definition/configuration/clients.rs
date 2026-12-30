use core::{assert_matches, error::Error};
use std::fs::Permissions;
use std::io::{self, BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use itertools::Itertools;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana::app::App;
use zirbana::decoding::read;
use zirbana::reference::ProcessReference;
use zirbana_configuration::{Inputs, InterfaceError, Language, Library, ProjectError, Reader, RenderError, SourceTree, Toolchain};

use crate::{ROOT, SHARED_CSHARP, build_dotnet, document, run_command, type_checker, write_csproj, write_files};

// --- [VALUES] --------------------------------------------------------------------------

const STOCK: &str = r#"syntax = "proto3";
package stock.v1;
import "stock/v1/item.proto";
service Stock {
  rpc Get(Item) returns (Item);
  rpc Watch(Item) returns (stream Item);
}
"#;

const ITEM: &str = "syntax = \"proto3\";\npackage stock.v1;\nmessage Item {\n  string id = 1;\n  int64 count = 2;\n}\n";

const MANIFEST: &str = r#"[workspace]

[package]
name = "shop"
edition = "2024"

[[bin]]
name = "shop"
path = "main.rs"

[dependencies]
futures-core = "0.3"
prost = "0.14"
reqwest = { version = "0.13", default-features = false, features = ["multipart", "rustls"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["io-util", "macros", "net", "rt", "time"] }
tonic = { version = "0.14", default-features = false, features = ["channel", "codegen", "tls-aws-lc", "tls-native-roots"] }
tonic-prost = "0.14"
zirbana-resources = { path = "<root>/crates/definition/resources", features = ["clients"] }

[lints.clippy]
all = { level = "deny", priority = -1 }

[lints.rust]
elided_lifetimes_in_paths = "deny"
missing_debug_implementations = "deny"
missing_docs = "deny"
single_use_lifetimes = "deny"
unreachable_pub = "deny"
unsafe_code = "forbid"
unused_lifetimes = "deny"
unused_qualifications = "deny"
unused_results = "deny"
warnings = "deny"
"#;

const SHOP: &str = r#"#![doc = "Shop that calls its orders and its stock."]

mod answers;
mod names;
mod orders;
mod resources;
mod shared;
mod statuses;
mod stock;
mod warehouse;

const _: fn(shared::clients::CallError) -> zirbana_resources::clients::CallError = |error| error;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("answers") => answers::run().await,
        Some("stock") => stock::run().await,
        _ => orders::run().await,
    }
}
"#;

const CSHARP: &str = r#"<PropertyGroup><IsAotCompatible>true</IsAotCompatible><JsonSerializerIsReflectionEnabledByDefault>false</JsonSerializerIsReflectionEnabledByDefault></PropertyGroup>
    <ItemGroup><PackageReference Include="Google.Protobuf" Version="3.37.1" /><PackageReference Include="Grpc.Net.Client" Version="2.85.0" />
    <PackageReference Include="Grpc.Tools" Version="2.86.0" PrivateAssets="all" /></ItemGroup>"#;

const CONNECT: [&str; 4] = ["@bufbuild/protobuf", "@connectrpc/connect", "@connectrpc/connect-node", "allowImportingTsExtensions"];

// --- [FIXTURES] ------------------------------------------------------------------------

struct Orders {
    server: Child,
    environment: [(&'static str, String); 6],
}

impl Orders {
    fn start(folder: &Path, program: &str) -> Result<Self, Box<dyn Error>> {
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned()])?;
        let [authority, key] = ["authority.pem", "server.key"].map(|file| folder.join(file));
        fs_err::write(&authority, cert.pem())?;
        fs_err::write(&key, signing_key.serialize_pem())?;
        let program = Path::new(ROOT).join("tests/crates/definition/configuration/clients").join(program);
        let mut server = Command::new("node").arg(program).args([&authority, &key]).stdout(Stdio::piped()).spawn()?;
        let mut ports = String::new();
        BufReader::new(server.stdout.take().ok_or("no output")?).read_line(&mut ports)?;
        let [plain, secure] = read::<[u16; 2]>(ports.as_bytes())?;
        let environment = [
            ("ZIRBANA_ORDERS_HOST", "localhost".to_owned()),
            ("ZIRBANA_ORDERS_PORT", plain.to_string()),
            ("ZIRBANA_ORDERS_TLS", "false".to_owned()),
            ("ZIRBANA_ORDERS_URL", format!("http://localhost:{plain}")),
            ("SECURE_URL", format!("https://localhost:{secure}")),
            ("AUTHORITY", authority.display().to_string()),
        ];
        Ok(Self { server, environment })
    }
}

impl Drop for Orders {
    fn drop(&mut self) { drop(self.server.kill().and_then(|()| self.server.wait())); }
}

fn apps(language: Language, api: &Value) -> Result<[App; 2], serde_path_to_error::Error<serde_json::Error>> {
    let source = match language {
        Language::CSharp => json!({ "dotnet": { "path": "shop/Shop.csproj" } }),
        Language::Rust => json!({ "rust": { "path": "shop" } }),
        Language::TypeScript | Language::JavaScript | Language::Python => json!({ "node": { "path": "shop" } }),
    };
    let called = json!({ "id": "app:api", "source": { "node": { "path": "api" } }, "processes": { "web": { "port": 8000, "api": api } } });
    let caller = json!({ "id": "app:shop", "source": source, "resources": { "orders": { "process": "app:api/process:web" } } });
    Ok([serde_path_to_error::deserialize(called)?, serde_path_to_error::deserialize(caller)?])
}

async fn write_caller(root: &Path, reader: &Reader, api: &Value) -> Result<Result<(), Vec<RenderError>>, Box<dyn Error>> { write_clients(root, reader, &apps(reader.language, api)?).await }

async fn write_clients(root: &Path, reader: &Reader, apps: &[App; 2]) -> Result<Result<(), Vec<RenderError>>, Box<dyn Error>> {
    let ([called, caller], tree) = (apps, SourceTree { root, .. });
    let interfaces = tree.interfaces([called]).await.into_iter().map(|(process, interface)| Ok((process, interface?))).collect::<Result<Vec<_>, InterfaceError>>()?;
    let stubs = tree.stubs(&[(caller, reader)], &interfaces, |_, _| None).await.into_iter().map(|(_, process, files)| files.map(|files| (process, files))).collect::<Result<Vec<_>, _>>()?;
    let rendered = reader.render(&document(apps), caller, Inputs { interfaces: &interfaces, stubs: &stubs, .. });
    Ok(match rendered {
        Ok(files) => Ok(write_files(root, files)?),
        Err(refusals) => Err(refusals.into()),
    })
}

fn project(files: &[(&str, &str)]) -> io::Result<TempDir> {
    let project = TempDir::new()?;
    write_files(project.path(), files.iter().map(|&(path, text)| (path.into(), text.to_owned())).collect())?;
    fs_err::os::unix::fs::symlink(format!("{ROOT}/node_modules"), project.path().join("node_modules"))?;
    Ok(project)
}

fn check_types(root: &Path) -> Result<(), Box<dyn Error>> {
    let config = json!({ "extends": format!("{ROOT}/tests/fixtures/tsconfig.json"), "compilerOptions": { "types": ["node"], "skipLibCheck": true } });
    let files = [("shop/tsconfig.json", config), ("shop/package.json", json!({ "type": "module" }))];
    write_files(root, files.map(|(path, value)| (path.into(), value.to_string())).into())?;
    run_command(Command::new(format!("{ROOT}/node_modules/.bin/tsc")).arg("-p").arg(root.join("shop")))?;
    Ok(())
}

fn report_lints(folder: &Path) -> io::Result<()> {
    WalkDir::new(folder).into_iter().filter_ok(|entry| entry.file_type().is_file()).try_for_each(|entry| {
        let file = entry?.into_path();
        fs_err::write(&file, fs_err::read_to_string(&file)?.replace("clippy::all, ", ""))
    })
}

fn reader(language: Language, features: &[&str]) -> Reader {
    let extension = if language == Language::TypeScript { "ts" } else { "js" };
    Reader { path: Path::new("shop/zirbana/resources").with_extension(extension), language, features: features.iter().map(|&feature| feature.to_owned()).collect(), .. }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HTTP]

#[rstest]
#[case::typescript(Language::TypeScript, "ts'")]
#[case::javascript(Language::JavaScript, "js'")]
#[tokio::test]
async fn a_program_calls_a_described_process_with_the_types_of_each_answer(
    #[case] language: Language,
    #[case] import: &str,
    #[values(Library::Embedded, Library::Referenced)] library: Library,
) -> Result<(), Box<dyn Error>> {
    let program = include_str!("clients/orders.ts").replace(".ts'", &format!(".{import}"));
    let project = project(&[("api/openapi.json", include_str!("clients/openapi.json")), ("shop/main.ts", &program)])?;
    let reader = Reader { library, ..reader(language, &["allowImportingTsExtensions"]) };
    assert_eq!(write_caller(project.path(), &reader, &json!({ "openapi": { "document": "openapi.json" } })).await?, Ok(()));
    check_types(project.path())?;
    let orders = Orders::start(project.path(), "server.js")?;
    run_command(Command::new("node").arg(project.path().join("shop/main.ts")).envs(orders.environment.clone()))?;
    Ok(())
}

#[tokio::test]
async fn a_failure_narrows_by_its_status_beside_a_range_and_a_default() -> Result<(), Box<dyn Error>> {
    let project = project(&[("api/openapi.json", include_str!("clients/statuses.json")), ("shop/main.ts", include_str!("clients/statuses.ts"))])?;
    assert_eq!(write_caller(project.path(), &reader(Language::TypeScript, &["allowImportingTsExtensions"]), &json!({ "openapi": { "document": "openapi.json" } })).await?, Ok(()));
    check_types(project.path())?;
    run_command(Command::new("node").arg(project.path().join("shop/main.ts")))?;
    Ok(())
}

// --- [GRPC]

#[rstest]
#[case::typescript(Language::TypeScript, "ts'")]
#[case::javascript(Language::JavaScript, "js'")]
#[tokio::test]
async fn a_program_calls_a_grpc_service_through_the_official_client(#[case] language: Language, #[case] import: &str) -> Result<(), Box<dyn Error>> {
    let program = include_str!("clients/stock.ts").replace(".ts'", &format!(".{import}"));
    let project = project(&[("api/proto/stock/v1/stock.proto", STOCK), ("api/proto/stock/v1/item.proto", ITEM), ("shop/main.ts", &program)])?;
    assert_eq!(write_caller(project.path(), &reader(language, &CONNECT), &json!({ "grpc": { "protos": "proto" } })).await?, Ok(()));
    check_types(project.path())?;
    run_command(Command::new("node").arg(project.path().join("shop/main.ts")))?;
    Ok(())
}

#[tokio::test]
async fn a_grpc_client_names_each_package_the_app_lacks() -> Result<(), Box<dyn Error>> {
    let project = project(&[("api/proto/stock/v1/stock.proto", STOCK), ("api/proto/stock/v1/item.proto", ITEM)])?;
    let written = write_caller(project.path(), &reader(Language::TypeScript, &["@connectrpc/connect"]), &json!({ "grpc": { "protos": "proto" } })).await?;
    let missing = |package: &str| Ok::<_, Box<dyn Error>>(RenderError::MissingDependency { process: "app:api/process:web".parse()?, dependency: format!("`{package}`") });
    assert_eq!(written, Err(vec![missing("@bufbuild/protobuf")?, missing("@connectrpc/connect-node")?]));
    Ok(())
}

// --- [PYTHON]

#[rstest]
#[case::http("httpx2", json!({ "openapi": { "document": "openapi.json" } }), include_str!("clients/orders.py"), "server.js")]
#[case::names_forms_and_events("httpx2", json!({ "openapi": { "document": "names.json" } }), include_str!("clients/names.py"), "server.js")]
#[case::grpc("connectrpc", json!({ "grpc": { "protos": "proto" } }), include_str!("clients/stock.py"), "stock.js")]
#[tokio::test]
async fn a_python_program_calls_a_process_blocking_and_awaited(
    #[case] distribution: &str,
    #[case] api: Value,
    #[case] program: &str,
    #[case] server: &str,
    #[values(Library::Embedded, Library::Referenced)] library: Library,
) -> Result<(), Box<dyn Error>> {
    let types = if library == Library::Embedded { "app_resources" } else { "zirbana" };
    let program = program.replace("from app_resources.clients import", &format!("from {types}.clients import"));
    let sources = [
        ("api/openapi.json", include_str!("clients/openapi.json")),
        ("api/names.json", include_str!("clients/names.json")),
        ("api/proto/stock/v1/stock.proto", STOCK),
        ("api/proto/stock/v1/item.proto", ITEM),
        ("shop/main.py", &program),
    ];
    let project = project(&sources)?;
    fs_err::os::unix::fs::symlink(format!("{ROOT}/.venv"), project.path().join(".venv"))?;
    let reader = Reader { path: "shop/app_resources/__init__.py".into(), language: Language::Python, library, features: [distribution.to_owned()].into() };
    assert_eq!(write_caller(project.path(), &reader, &api).await?, Ok(()));
    run_command(&mut type_checker(&project.path().join("shop")))?;
    let orders = Orders::start(project.path(), server)?;
    run_command(Command::new(format!("{ROOT}/.venv/bin/python")).arg("-B").arg(project.path().join("shop/main.py")).envs(orders.environment.clone()))?;
    Ok(())
}

#[tokio::test]
async fn a_python_grpc_client_finds_the_module_of_its_service_whatever_the_file_is_called() -> Result<(), Box<dyn Error>> {
    const KEYS: &str = "syntax = \"proto3\";\npackage two.fa;\nmessage Item { string id = 1; }\nservice Stock { rpc Get(Item) returns (Item); }\n";
    const CLASSES: &str = "syntax = \"proto3\";\npackage y;\nimport \"2-fa/class/foo_pb.proto\";\nservice Stock { rpc Get(two.fa.Item) returns (two.fa.Item); }\nservice class {}\nservice pb_Odd {}\n";
    let project = project(&[("api/proto/2-fa/class/foo_pb.proto", KEYS), ("api/proto/pb_y/a.b.proto", CLASSES), ("shop/main.py", "")])?;
    fs_err::os::unix::fs::symlink(format!("{ROOT}/.venv"), project.path().join(".venv"))?;
    let reader = Reader { path: "shop/app_resources/__init__.py".into(), language: Language::Python, features: ["connectrpc".to_owned()].into(), .. };
    assert_eq!(write_caller(project.path(), &reader, &json!({ "grpc": { "protos": "proto" } })).await?, Ok(()));
    run_command(&mut type_checker(&project.path().join("shop")))?;
    Ok(())
}

#[tokio::test]
async fn a_python_client_names_the_package_the_app_lacks() -> Result<(), Box<dyn Error>> {
    let project = project(&[("api/openapi.json", include_str!("clients/openapi.json"))])?;
    let reader = Reader { path: "shop/app_resources/__init__.py".into(), language: Language::Python, .. };
    let missing = RenderError::MissingDependency { process: "app:api/process:web".parse()?, dependency: "`httpx2`".to_owned() };
    assert_eq!(write_caller(project.path(), &reader, &json!({ "openapi": { "document": "openapi.json" } })).await?, Err(vec![missing]));
    Ok(())
}

// --- [RUST]

#[tokio::test]
async fn a_rust_program_that_clippy_accepts_calls_each_kind_of_process() -> Result<(), Box<dyn Error>> {
    let sources = [
        ("api/names.json", include_str!("clients/names.json")),
        ("api/openapi.json", include_str!("clients/openapi.json")),
        ("api/statuses.json", include_str!("clients/statuses.json")),
        ("api/proto/stock/v1/stock.proto", STOCK),
        ("api/proto/stock/v1/item.proto", ITEM),
        ("shop/Cargo.toml", &MANIFEST.replace("<root>", ROOT)),
        ("shop/main.rs", SHOP),
        ("shop/answers.rs", include_str!("clients/answers.rs")),
        ("shop/orders.rs", include_str!("clients/orders.rs")),
        ("shop/stock.rs", include_str!("clients/stock.rs")),
    ];
    let project = project(&sources)?;
    let [http, names, statuses] = ["openapi.json", "names.json", "statuses.json"].map(|document| json!({ "openapi": { "document": document } }));
    let grpc = json!({ "grpc": { "protos": "proto" } });
    let [_, shop] = &apps(Language::Rust, &http)?;
    let located = SourceTree { root: project.path(), .. }.locate([shop], |_, _| None).await?.pop().ok_or("the app has no reader")?.1?;
    let readers = [
        ("resources", Library::Embedded, &http),
        ("shared", Library::Referenced, &http),
        ("names", Library::Referenced, &names),
        ("statuses", Library::Embedded, &statuses),
        ("warehouse", Library::Embedded, &grpc),
    ];
    for (folder, library, api) in readers {
        let reader = Reader { path: Path::new("shop").join(folder).join("mod.rs"), library, ..located.clone() };
        assert_eq!(write_caller(project.path(), &reader, api).await?, Ok(()), "{folder}");
    }
    ["resources", "shared", "names", "statuses"].into_iter().try_for_each(|folder| report_lints(&project.path().join("shop").join(folder)))?;
    fs_err::copy(format!("{ROOT}/Cargo.lock"), project.path().join("shop/Cargo.lock"))?;
    for (program, server) in [("orders", "server.js"), ("answers", "server.js"), ("stock", "stock.js")] {
        let server = Orders::start(project.path(), server)?;
        let mut cargo = Command::new("cargo");
        cargo.args(["run", "--quiet", "--offline", "--", program]).current_dir(project.path().join("shop")).env("RUSTC_WORKSPACE_WRAPPER", "clippy-driver").env_remove("CLIPPY_CONF_DIR");
        run_command(cargo.envs(server.environment.clone()))?;
    }
    Ok(())
}

#[rstest]
#[case::http(
    &["reqwest", "reqwest/json", "serde", "serde/default"],
    json!({ "openapi": { "document": "openapi.json" } }),
    &["`reqwest` 0.13 with its feature `rustls`", "`serde` with its feature `derive`", "`serde_json`", "`futures-core`", "`reqwest` 0.13 with its feature `multipart`"]
)]
#[case::grpc(
    &["prost", "prost/derive", "tonic", "tonic/default"],
    json!({ "grpc": { "protos": "proto" } }),
    &["`tonic` 0.14 with its feature `tls-ring`", "`tonic` 0.14 with its feature `tls-native-roots`", "`tonic-prost` 0.14"]
)]
#[tokio::test]
async fn a_rust_client_names_each_dependency_the_app_lacks(#[case] features: &[&str], #[case] api: Value, #[case] dependencies: &[&str]) -> Result<(), Box<dyn Error>> {
    let project = project(&[("api/openapi.json", include_str!("clients/openapi.json")), ("api/proto/stock/v1/stock.proto", STOCK), ("api/proto/stock/v1/item.proto", ITEM)])?;
    let reader = Reader { path: "shop/resources/mod.rs".into(), language: Language::Rust, features: features.iter().map(|&feature| feature.to_owned()).collect(), .. };
    let process = "app:api/process:web".parse::<ProcessReference>()?;
    let missing = dependencies.iter().map(|&dependency| RenderError::MissingDependency { process: process.clone(), dependency: dependency.to_owned() }).collect();
    assert_eq!(write_caller(project.path(), &reader, &api).await?, Err(missing));
    Ok(())
}

// --- [CSHARP]

#[tokio::test]
async fn a_csharp_program_without_reflection_calls_each_process_it_requests() -> Result<(), Box<dyn Error>> {
    const PROGRAM: &str = r#"await (args switch { ["stock"] => StockCalls.RunAsync(), ["names"] => NameCalls.RunAsync(), ["statuses"] => StatusCalls.RunAsync(), _ => OrderCalls.RunAsync() });"#;
    let sources = [
        ("api/openapi.json", include_str!("clients/openapi.json")),
        ("api/names.json", include_str!("clients/names.json")),
        ("api/statuses.json", include_str!("clients/statuses.json")),
        ("api/proto/stock/v1/stock.proto", STOCK),
        ("api/proto/stock/v1/item.proto", ITEM),
        ("shop/Program.cs", PROGRAM),
        ("shop/Gateway.cs", include_str!("clients/Gateway.cs")),
        ("shop/Names.cs", include_str!("clients/Names.cs")),
        ("shop/Orders.cs", include_str!("clients/Orders.cs")),
        ("shop/Statuses.cs", include_str!("clients/Statuses.cs")),
        ("shop/Stock.cs", include_str!("clients/Stock.cs")),
    ];
    let project = project(&sources)?;
    let shop = project.path().join("shop/Shop.csproj");
    write_csproj(&shop, "Exe", &format!("{CSHARP}{SHARED_CSHARP}"))?;

    let apis = [("orders", "openapi.json"), ("names", "names.json"), ("statuses", "statuses.json")].map(|(key, document)| (key, json!({ "openapi": { "document": document } })));
    let apis = apis.into_iter().chain([("stock", json!({ "grpc": { "protos": "proto" } }))]);
    let processes = apis.map(|(key, api)| (key.to_owned(), json!({ "port": 8000, "api": api }))).collect::<Map<_, _>>();
    let resources = processes.keys().map(|key| (key.clone(), json!({ "process": format!("app:api/process:{key}") }))).collect::<Map<_, _>>();
    let apps = [
        serde_path_to_error::deserialize(json!({ "id": "app:api", "source": { "node": { "path": "api" } }, "processes": processes }))?,
        serde_path_to_error::deserialize(json!({ "id": "app:shop", "source": { "dotnet": { "path": "shop/Shop.csproj" } }, "resources": resources }))?,
    ];
    let reader = Reader { path: "shop/zirbana/Zirbana.g.cs".into(), language: Language::CSharp, library: Library::Referenced, .. };
    assert_eq!(write_clients(project.path(), &reader, &apps).await?, Ok(()));

    let program = build_dotnet(&shop)?;
    let run = |argument: &str, environment: &[(&'static str, String)]| run_command(Command::new(program.get_program()).args(program.get_args()).arg(argument).envs(environment.iter().cloned()));
    ["names", "statuses"].into_iter().try_for_each(|argument| run(argument, &[]).map(drop))?;
    for (argument, server) in [("orders", "server.js"), ("stock", "stock.js")] {
        run(argument, &Orders::start(project.path(), server)?.environment)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_csharp_project_is_told_which_packages_a_grpc_client_needs() -> Result<(), Box<dyn Error>> {
    let project = project(&[("api/proto/stock/v1/stock.proto", STOCK), ("api/proto/stock/v1/item.proto", ITEM), ("shop/Program.cs", "")])?;
    write_csproj(&project.path().join("shop/Shop.csproj"), "Exe", r#"<ItemGroup><PackageReference Include="Grpc.Net.Client" Version="2.85.0" /></ItemGroup>"#)?;
    let reader = Reader { path: "shop/zirbana/Zirbana.g.cs".into(), language: Language::CSharp, .. };
    let refused = write_caller(project.path(), &reader, &json!({ "grpc": { "protos": "proto" } })).await.err().ok_or("the generator ran")?.downcast::<ProjectError>()?;
    assert_matches!(*refused, ProjectError::Refused { project, reason } if project == *"shop/Shop.csproj" && reason.contains("`Google.Protobuf` and `Grpc.Tools`"));
    Ok(())
}

#[tokio::test]
async fn packages_of_a_csharp_grpc_client_are_restored_with_the_build_secrets_of_its_app() -> Result<(), Box<dyn Error>> {
    const DOTNET: &str = "#!/bin/sh\necho \"$FEED_TOKEN\" > restored\nexit 1\n";
    let project = project(&[("api/proto/stock/v1/stock.proto", STOCK), ("api/proto/stock/v1/item.proto", ITEM), ("shop/dotnet", DOTNET)])?;
    let shop = project.path().join("shop");
    fs_err::set_permissions(shop.join("dotnet"), Permissions::from_mode(0o700))?;
    let [called, _] = apps(Language::CSharp, &json!({ "grpc": { "protos": "proto" } }))?;
    let source = json!({ "dotnet": { "path": "shop/Shop.csproj", "secrets": { "FEED_TOKEN": { "secret": {} } } } });
    let caller = serde_path_to_error::deserialize::<_, App>(json!({ "id": "app:shop", "source": source, "resources": { "orders": { "process": "app:api/process:web" } } }))?;
    let tree = SourceTree { root: project.path(), toolchain: Toolchain { path: Some(shop.as_os_str()), .. }, .. };
    let interfaces = tree.interfaces([&called]).await.into_iter().map(|(process, interface)| Ok((process, interface?))).collect::<Result<Vec<_>, InterfaceError>>()?;
    let reader = Reader { path: "shop/zirbana/Zirbana.g.cs".into(), language: Language::CSharp, .. };
    let generated = tree.stubs(&[(&caller, &reader)], &interfaces, |_, _| Some("amber")).await;
    assert_matches!(generated.as_slice(), [(_, _, Err(ProjectError::Refused { project, .. }))] if *project == *"shop/Shop.csproj");
    assert_eq!(fs_err::read_to_string(shop.join("restored"))?, "amber\n");
    Ok(())
}
