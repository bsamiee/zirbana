use core::{assert_matches, error::Error};
use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use itertools::Itertools;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rstest::rstest;
use zirbana::decoding::read;
use zirbana::errors::InvalidValue;
use zirbana::reference::Address;
use zirbana_configuration::{Inputs, Language, Library, Reader, RenderError, RenderErrors, SourceTree};
use zirbana_declarations::{App, Backend, Process, Unnamed, app, backend, dotnet, grpc, node, openapi, secret};
use zirbana_project_tests::document;

use crate::programs::{Failure, Project, ROOT, application, consumer, manifest, reader, run_command};

// --- [VALUES] --------------------------------------------------------------------------

const APIS: [(&str, &str); 5] = [
    ("api/frameworks.yaml", include_str!("clients/frameworks.yaml")),
    ("api/orders.yaml", include_str!("clients/orders.yaml")),
    ("api/schemas/line.yaml", "type: object\nproperties: { article: { type: string } }\n$defs: { Problem: { type: object, properties: { title: { type: string } } } }\n"),
    ("api/proto/stock/v1/item.proto", "syntax = \"proto3\";\npackage stock.v1;\nmessage Item {\n  string id = 1;\n  int64 count = 2;\n}\n"),
    (
        "api/proto/stock/v1/stock.proto",
        r#"syntax = "proto3";
package stock.v1;
import "stock/v1/item.proto";
service Stock {
  rpc Get(Item) returns (Item);
  rpc Watch(Item) returns (stream Item);
}
"#,
    ),
];

const CONNECT: [&str; 4] = ["@bufbuild/protobuf", "@connectrpc/connect", "@connectrpc/connect-node", "allowImportingTsExtensions"];

const TYPESCRIPT: [(&str, &str); 4] = [
    ("shop/main.ts", "for (const program of ['orders', 'statuses', 'stock']) await import(`./${program}.ts`);\nprocess.exit();\n"),
    ("shop/orders.ts", include_str!("clients/orders.ts")),
    ("shop/statuses.ts", include_str!("clients/statuses.ts")),
    ("shop/stock.ts", include_str!("clients/stock.ts")),
];

const PYTHON: [(&str, &str); 8] = [
    ("api/proto/2-fa/class/foo_pb.proto", "syntax = \"proto3\";\npackage two.fa;\nmessage Item { string id = 1; }\nservice Depot { rpc Get(Item) returns (Item); }\n"),
    (
        "api/proto/pb_y/a.b.proto",
        "syntax = \"proto3\";\npackage y;\nimport \"2-fa/class/foo_pb.proto\";\nservice Depot { rpc Get(two.fa.Item) returns (two.fa.Item); }\nservice class {}\nservice pb_Odd {}\n",
    ),
    ("shop/main.py", "import frameworks\nimport names\nimport orders\nimport stock\n"),
    ("shop/frameworks.py", include_str!("clients/frameworks.py")),
    ("shop/gateway.py", include_str!("clients/gateway.py")),
    ("shop/names.py", include_str!("clients/names.py")),
    ("shop/orders.py", include_str!("clients/orders.py")),
    ("shop/stock.py", include_str!("clients/stock.py")),
];

const CSHARP: [(&str, &str); 7] = [
    (
        "shop/Directory.Build.props",
        r#"<Project><PropertyGroup><IsAotCompatible>true</IsAotCompatible><JsonSerializerIsReflectionEnabledByDefault>false</JsonSerializerIsReflectionEnabledByDefault>
<RestoreAdditionalProjectSources>https://pkgs.dev.azure.com/dnceng/public/_packaging/dotnet12/nuget/v3/index.json</RestoreAdditionalProjectSources></PropertyGroup>
    <ItemGroup><PackageReference Include="Google.Protobuf" Version="3.37.1" /><PackageReference Include="Grpc.Net.Client" Version="2.85.0" />
    <PackageReference Include="Grpc.Tools" Version="2.86.0" PrivateAssets="all" /></ItemGroup></Project>"#,
    ),
    ("shop/Program.cs", "await OrderCalls.RunAsync();\nawait NameCalls.RunAsync();\nawait StatusCalls.RunAsync();\nawait StockCalls.RunAsync();\n"),
    ("shop/Gateway.cs", include_str!("clients/Gateway.cs")),
    ("shop/Names.cs", include_str!("clients/Names.cs")),
    ("shop/Orders.cs", include_str!("clients/Orders.cs")),
    ("shop/Statuses.cs", include_str!("clients/Statuses.cs")),
    ("shop/Stock.cs", include_str!("clients/Stock.cs")),
];

// --- [TYPES] ---------------------------------------------------------------------------

struct Servers {
    processes: Vec<Child>,
    environment: Vec<(String, String)>,
}

impl Servers {
    fn start(folder: &Path) -> Result<Self, Box<dyn Error>> {
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_owned()])?;
        let [authority, key] = ["authority.pem", "server.key"].map(|file| folder.join(file));
        fs_err::write(&authority, cert.pem())?;
        fs_err::write(&key, signing_key.serialize_pem())?;
        let mut servers = Self { processes: Vec::new(), environment: vec![("AUTHORITY".to_owned(), authority.display().to_string())] };
        for (name, program) in [("ORDERS", "server.js"), ("STOCK", "stock.js")] {
            let program = Path::new(ROOT).join("tests/crates/definition/configuration/clients").join(program);
            let mut process = Command::new("node").arg(program).args([&authority, &key]).stdout(Stdio::piped()).spawn()?;
            let output = process.stdout.take();
            servers.processes.push(process);
            let mut ports = String::new();
            BufReader::new(output.ok_or("no output")?).read_line(&mut ports)?;
            let [plain, secure] = read::<[u16; 2]>(ports.as_bytes())?;
            servers.environment.extend([
                (format!("ZIRBANA_{name}_HOST"), "localhost".to_owned()),
                (format!("ZIRBANA_{name}_PORT"), plain.to_string()),
                (format!("ZIRBANA_{name}_TLS"), "false".to_owned()),
                (format!("ZIRBANA_{name}_URL"), format!("http://localhost:{plain}")),
                (format!("{name}_SECURE_URL"), format!("https://localhost:{secure}")),
            ]);
        }
        Ok(servers)
    }
}

impl Drop for Servers {
    fn drop(&mut self) { self.processes.iter_mut().for_each(|process| drop(process.kill().and_then(|()| process.wait()))); }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn calling(shop: App) -> Backend {
    let api = app("api", node("api"))
        .processes("frameworks", Process::new().port(8000).api(openapi("frameworks.yaml")))
        .processes("orders", Process::new().port(8000).api(openapi("orders.yaml")))
        .processes("stock", Process::new().port(8000).api(grpc("proto")));
    let shop = shop.resources("frameworks", api.select("frameworks")).resources("orders", api.select("orders")).resources("stock", api.select("stock"));
    backend("readers").apps([api, shop])
}

async fn csharp_refusals(backend: &Backend, files: &[(&str, &str)]) -> Result<(Project, Vec<(Address, RenderError)>), Box<dyn Error>> {
    let (project, document) = (Project::new(Language::CSharp, APIS.into_iter().chain(files.iter().copied()))?, document(backend)?);
    let mut scripts = files.iter().filter(|(_, text)| text.starts_with("#!"));
    scripts.try_for_each(|(path, _)| fs_err::set_permissions(project.path(path), Permissions::from_mode(0o700)))?;
    let folder = project.path("shop");
    let tree = SourceTree { path: Some(folder.as_os_str()), secret: Some(&|_, _| Some("amber".to_owned())), ..project.tree(&document) };
    let rendered = tree.render([(consumer(&document)?, Ok(reader(Language::CSharp, Library::Embedded, &[])))], Inputs { .. }).await;
    let refused = rendered.err().map_or_else(Vec::new, |RenderErrors(refusals)| refusals.into());
    Ok((project, refused))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CALLS]

#[rstest]
#[case::typescript(Language::TypeScript, Library::Embedded, &TYPESCRIPT, &CONNECT)]
#[case::typescript_with_the_sdk(Language::TypeScript, Library::Referenced, &TYPESCRIPT, &CONNECT)]
#[case::javascript(Language::JavaScript, Library::Embedded, &TYPESCRIPT, &CONNECT)]
#[case::python(Language::Python, Library::Embedded, &PYTHON, &["connectrpc", "httpx2"])]
#[case::python_with_the_sdk(Language::Python, Library::Referenced, &PYTHON, &["connectrpc", "httpx2"])]
#[case::csharp_without_reflection(Language::CSharp, Library::Referenced, &CSHARP, &[])]
#[tokio::test]
async fn a_program_calls_each_process_it_requests_with_the_types_of_each_answer(
    #[case] language: Language,
    #[case] library: Library,
    #[case] files: &[(&str, &str)],
    #[case] features: &[&str],
) -> Result<(), Box<dyn Error>> {
    let package = if library == Library::Embedded { "app_resources" } else { "zirbana" };
    let files = files.iter().map(|(path, text)| (*path, text.replace("from app_resources.clients import", &format!("from {package}.clients import")))).collect_vec();
    let project = Project::new(language, APIS.into_iter().chain(files.iter().map(|(path, text)| (*path, text.as_str()))))?;
    project.generate(&reader(language, library, features), &calling(application("shop", language)), &[]).await?;
    let servers = Servers::start(&project.path("."))?;
    run_command(project.build()?.envs(servers.environment.clone()))?;
    Ok(())
}

#[tokio::test]
async fn a_rust_program_under_the_lints_of_its_team_calls_each_process_with_its_own_types_and_with_those_of_the_sdk() -> Result<(), Box<dyn Error>> {
    const RUST: [(&str, &str); 5] = [
        (
            "shop/Cargo.toml",
            manifest!(
                r#"futures-util = { version = "0.3", default-features = false, features = ["std"] }
prost = "0.14"
reqwest = { version = "0.13", default-features = false, features = ["multipart", "rustls"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["io-util", "macros", "net", "rt", "time"] }
tonic = { version = "0.14", default-features = false, features = ["channel", "codegen", "tls-aws-lc", "tls-native-roots"] }
tonic-prost = "0.14"
zirbana-resources = { path = ""#,
                env!("CARGO_MANIFEST_DIR"),
                r#"/../resources", features = ["clients"] }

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
"#
            ),
        ),
        (
            "shop/main.rs",
            r#"#![doc = "Shop that calls its orders and its stock."]

mod answers;
mod embedded;
mod orders;
mod resources;
mod stock;

const _: fn(resources::clients::CallError) -> zirbana_resources::clients::CallError = |error| error;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    answers::run().await?;
    orders::run().await?;
    stock::run().await
}
"#,
        ),
        ("shop/answers.rs", include_str!("clients/answers.rs")),
        ("shop/orders.rs", include_str!("clients/orders.rs")),
        ("shop/stock.rs", include_str!("clients/stock.rs")),
    ];
    let project = Project::new(Language::Rust, APIS.into_iter().chain(RUST))?;
    let backend = calling(application("shop", Language::Rust));
    let document = document(&backend)?;
    let located = project.tree(&document).locate([consumer(&document)?]).await?.pop().ok_or("the app has no reader")?.1?;
    for reader in [&located, &Reader { path: "shop/embedded/mod.rs".into(), library: Library::Embedded, ..located.clone() }] {
        project.generate(reader, &backend, &[]).await?;
    }
    let servers = Servers::start(&project.path("."))?;
    run_command(project.build()?.envs(servers.environment.clone()))?;
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::typescript(Language::TypeScript, &["@connectrpc/connect"], &[("stock", "`@bufbuild/protobuf`"), ("stock", "`@connectrpc/connect-node`")])]
#[case::python(Language::Python, &[], &[("frameworks", "`httpx2`"), ("orders", "`httpx2`"), ("stock", "`connectrpc`")])]
#[case::rust(
    Language::Rust,
    &["prost", "prost/derive", "reqwest", "reqwest/json", "serde", "serde/default", "serde_json", "futures-util", "futures-util/std", "tonic", "tonic/default"],
    &[
        ("frameworks", "`reqwest` 0.13 with its feature `rustls`"),
        ("frameworks", "`serde` with its feature `derive`"),
        ("orders", "`reqwest` 0.13 with its feature `rustls`"),
        ("orders", "`serde` with its feature `derive`"),
        ("orders", "`reqwest` 0.13 with its feature `multipart`"),
        ("stock", "`tonic` 0.14 with its feature `tls-ring`"),
        ("stock", "`tonic` 0.14 with its feature `tls-native-roots`"),
        ("stock", "`tonic-prost` 0.14"),
    ]
)]
#[tokio::test]
async fn a_client_names_each_package_and_feature_the_app_lacks(#[case] language: Language, #[case] features: &[&str], #[case] lacking: &[(&str, &str)]) -> Result<(), Box<dyn Error>> {
    let refused = Project::new(language, APIS)?.generate(&reader(language, Library::Embedded, features), &calling(application("shop", language)), &[]).await;
    let missing = lacking.iter().map(|(process, dependency)| {
        Ok(("app:shop".parse::<Address>()?, RenderError::MissingDependency { process: format!("app:api/process:{process}").parse()?, dependency: (*dependency).to_owned() }))
    });
    let missing = missing.collect::<Result<Vec<_>, InvalidValue>>()?;
    assert_matches!(refused, Err(Failure::Refused(RenderErrors(refusals))) if refusals.iter().eq(&missing));
    Ok(())
}

#[rstest]
#[case::feed_that_refuses("exit 1", "MSBuild")]
#[case::project_without_the_packages(r#"echo '{"Properties":{"TargetFramework":"net12.0","TargetFrameworks":""}}'"#, "`Google.Protobuf` and `Grpc.Net.Client` and `Grpc.Tools`")]
#[tokio::test]
async fn packages_of_a_csharp_grpc_client_are_restored_with_the_build_secrets_of_its_app(#[case] answer: &str, #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let shop = app("shop", dotnet("shop/Shop.csproj").secrets("FEED_TOKEN", secret(Unnamed)));
    let restoring = format!("#!/bin/sh\necho \"$FEED_TOKEN\" > restored\n{answer}\n");
    let (project, refused) = csharp_refusals(&calling(shop), &[("shop/dotnet", &restoring)]).await?;
    assert_matches!(refused.as_slice(), [(_, RenderError::Project(refused))] if refused.path == *"shop/Shop.csproj" && refused.reason.contains(reason));
    assert_eq!(fs_err::read_to_string(project.path("shop/restored"))?, "amber\n");
    Ok(())
}

#[tokio::test]
async fn two_processes_that_define_one_csharp_file_in_two_ways_are_refused_by_their_names() -> Result<(), Box<dyn Error>> {
    const MSBUILD: &str = r#"#!/bin/sh
case "$*" in
*target:Restore*) echo "{\"Properties\":{\"TargetFramework\":\"net12.0\",\"TargetFrameworks\":\"\",\"ProjectAssetsFile\":\"$PWD/assets.json\"}}" ;;
*) echo "{\"Properties\":{\"Protobuf_ProtocFullPath\":\"$PWD/protoc\",\"gRPC_PluginFullPath\":\"\"}}" ;;
esac
"#;
    let files = [
        ("api/depot/depot.proto", "syntax = \"proto3\";\npackage depot;\nmessage Item {}\nservice Depot { rpc Get(Item) returns (Item); }\n"),
        ("shop/assets.json", r#"{ "targets": { "net12.0": { "Google.Protobuf/3.37.1": {}, "Grpc.Net.Client/2.85.0": {}, "Grpc.Tools/2.86.0": {} } } }"#),
        ("shop/dotnet", MSBUILD),
        ("shop/protoc", "#!/bin/sh\nwhile read -r _; do :; done\necho \"// $*\" > Item.g.cs\n"),
    ];
    let api = ["depot", "proto"].into_iter().fold(app("api", node("api")), |api, folder| api.processes(folder, Process::new().port(8000).api(grpc(folder))));
    let shop = application("shop", Language::CSharp).resources("depot", api.select("depot")).resources("stock", api.select("proto"));
    let (_project, refused) = csharp_refusals(&backend("readers").apps([api, shop]), &files).await?;
    assert_matches!(
        refused.as_slice(),
        [(_, RenderError::Redefined { file, process, other })]
            if file == Path::new("Item.g.cs") && [process, other].map(ToString::to_string).iter().sorted().eq(["app:api/process:depot", "app:api/process:proto"])
    );
    Ok(())
}
