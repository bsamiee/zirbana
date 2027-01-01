use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use tempfile::TempDir;
use zirbana::Document;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Inputs, Language, Library, ProjectError, Reader, RenderError, SourceTree, WriteError};
use zirbana_declarations::{App, Backend, app, dotnet, node, python, rust};
use zirbana_project_tests::document;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`{}` ended {status}: {printed}", program.display())]
    Ended { program: PathBuf, status: ExitStatus, printed: String },
    #[error(transparent)]
    Placed(#[from] ProjectError),
    #[error(transparent)]
    Unwritten(#[from] WriteError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{_0:?}")]
    Refused(Vec<RenderError>),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

pub(crate) struct Project {
    checkout: TempDir,
    language: Language,
}

impl Project {
    const TYPESCRIPT: [(&str, &str); 2] = [
        ("shop/package.json", r#"{ "type": "module" }"#),
        (
            "shop/tsconfig.json",
            concat!(
                r#"{ "extends": ""#,
                env!("CARGO_MANIFEST_DIR"),
                r#"/../../../tests/fixtures/tsconfig.json", "compilerOptions": { "allowJs": true, "checkJs": true, "skipLibCheck": true, "types": ["node"] } }"#
            ),
        ),
    ];

    const RUST: [(&str, &str); 2] = [
        ("shop/Cargo.lock", include_str!("../../../../Cargo.lock")),
        (
            "shop/Cargo.toml",
            concat!(
                r#"[workspace]

[package]
name = "shop"
edition = "2024"

[[bin]]
name = "shop"
path = "main.rs"

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
zirbana-resources.path = ""#,
                env!("CARGO_MANIFEST_DIR"),
                "/../resources\"\n"
            ),
        ),
    ];

    const CSHARP: [(&str, &str); 1] = [(
        "shop/Shop.csproj",
        concat!(
            r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType>
<ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><NuGetAudit>false</NuGetAudit></PropertyGroup><ItemGroup><ProjectReference Include=""#,
            env!("CARGO_MANIFEST_DIR"),
            r#"/../../../sdks/dotnet/Zirbana/Zirbana.csproj" /></ItemGroup></Project>"#
        ),
    )];

    pub(crate) fn new<'file>(language: Language, files: impl IntoIterator<Item = (&'file str, &'file str)>) -> io::Result<Self> {
        let project = Self { checkout: TempDir::new()?, language };
        ["node_modules", ".venv"].into_iter().try_for_each(|packages| fs_err::os::unix::fs::symlink(Path::new(ROOT).join(packages), project.path(packages)))?;
        let defaults: &[_] = match language {
            Language::TypeScript | Language::JavaScript => &Self::TYPESCRIPT,
            Language::Python => &[],
            Language::Rust => &Self::RUST,
            Language::CSharp => &Self::CSHARP,
        };
        project.write(defaults.iter().copied())?;
        project.write(files)?;
        Ok(project)
    }

    pub(crate) fn path(&self, inside: &str) -> PathBuf { self.checkout.path().join(inside) }
    pub(crate) fn tree(&self) -> SourceTree<'_> { SourceTree { root: self.checkout.path(), .. } }
    pub(crate) fn write(&self, files: impl IntoIterator<Item = (impl AsRef<Path>, impl AsRef<[u8]>)>) -> io::Result<()> { write(self.checkout.path(), files) }

    pub(crate) async fn generate(&self, reader: &Reader, backend: &Backend, queries: &[Query<'_>]) -> Result<(), Failure> {
        let (document, tree) = (document(backend)?, self.tree());
        let shop = consumer(&document)?;
        let interfaces = tree.interfaces(&document.apps).await.into_iter().map(|(process, interface)| Ok((process, interface?))).collect::<Result<Vec<_>, Failure>>()?;
        let stubs = tree.stubs(&[(shop, reader)], &interfaces, |_, _| None).await.into_iter().map(|(_, process, files)| Ok((process, files?))).collect::<Result<Vec<_>, Failure>>()?;
        let files = reader.render(&document, shop, Inputs { queries, interfaces: &interfaces, stubs: &stubs }).map_err(|refusals| Failure::Refused(refusals.into()))?;
        Ok(self.write(files)?)
    }

    pub(crate) fn build(&self) -> Result<Command, Failure> {
        let (root, folder) = (Path::new(ROOT), self.path("shop"));
        let mut program = match self.language {
            Language::TypeScript | Language::JavaScript => {
                run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(&folder))?;
                let mut node = Command::new("node");
                node.arg("main.ts");
                node
            }
            Language::Python => {
                let packages = root.join("sdks/python/zirbana/python");
                run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(packages).arg("--extra-search-path").arg(&folder).arg(&folder))?;
                let mut python = Command::new(root.join(".venv/bin/python"));
                python.args(["-B", "main.py"]);
                python
            }
            Language::Rust => {
                let mut cargo = Command::new("cargo");
                cargo.args(["run", "--quiet"]).envs([("CARGO_NET_OFFLINE", "true"), ("RUSTC_WORKSPACE_WRAPPER", "clippy-driver")]).env_remove("CLIPPY_CONF_DIR");
                cargo
            }
            Language::CSharp => build_dotnet(&folder.join("Shop.csproj"))?,
        };
        program.current_dir(folder);
        Ok(program)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn run_command(command: &mut Command) -> Result<String, Failure> {
    let output = command.output()?;
    let [printed, warned] = [output.stdout, output.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    if output.status.success() { Ok(printed) } else { Err(Failure::Ended { program: command.get_program().into(), status: output.status, printed: [printed, warned].concat() }) }
}

pub(crate) fn write(folder: &Path, files: impl IntoIterator<Item = (impl AsRef<Path>, impl AsRef<[u8]>)>) -> io::Result<()> {
    files.into_iter().try_for_each(|(path, text)| {
        let file = folder.join(path);
        fs_err::create_dir_all(file.with_file_name(""))?;
        fs_err::write(file, text)
    })
}

pub(crate) fn build_dotnet(project: &Path) -> Result<Command, Failure> {
    let (folder, stem) = (project.with_file_name(""), project.file_stem().unwrap_or_default());
    let artifacts = folder.join("built");
    let environment = [("DOTNET_CLI_HOME", folder.clone()), ("NUGET_PACKAGES", folder.join(".nuget/packages")), ("NUGET_HTTP_CACHE_PATH", folder.join(".nuget/http"))];
    let mut build = Command::new("dotnet");
    build.args(["build", "--disable-build-servers", "--nologo", "-warnaserror", "--artifacts-path"]).arg(&artifacts).arg(project).envs(environment);
    run_command(build.env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1"))?;
    let mut program = Command::new("dotnet");
    program.arg(artifacts.join("bin").join(stem).join("debug").join(stem).with_added_extension("dll"));
    Ok(program)
}

pub(crate) fn reader(language: Language, library: Library, features: &[&str]) -> Reader {
    let path = match language {
        Language::TypeScript | Language::JavaScript => "shop/zirbana/resources.ts",
        Language::Python => "shop/app_resources/__init__.py",
        Language::Rust => "shop/resources/mod.rs",
        Language::CSharp => "shop/zirbana/Zirbana.g.cs",
    };
    Reader { path: path.into(), language, library, features: features.iter().map(|&feature| feature.to_owned()).collect(), .. }
}

pub(crate) fn consumer(document: &Document) -> Result<&zirbana::App, Failure> {
    document.apps.iter().find(|app| app.id.name().as_ref() == "shop").ok_or_else(|| Failure::Unplaced { project: "shop".into() })
}

pub(crate) fn shop(language: Language) -> App {
    match language {
        Language::TypeScript | Language::JavaScript => app("shop", node("shop")),
        Language::Python => app("shop", python("shop")),
        Language::Rust => app("shop", rust("shop")),
        Language::CSharp => app("shop", dotnet("shop/Shop.csproj")),
    }
}
