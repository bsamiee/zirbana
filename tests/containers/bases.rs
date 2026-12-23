use core::cell::RefCell;
use core::error::Error;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_metadata::MetadataCommand;
use futures::FutureExt;
use nodejs_semver::{Range, Version};
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Platform};
use rstest::rstest;
use tempfile::TempDir;
use zirbana::application::source::{Base, Crate, Dotnet, Package};
use zirbana::errors::Refusal;
use zirbana::names::{Folder, Key};
use zirbana_build::ImageError;
use zirbana_build::closure::dotnet::RollForward;
use zirbana_build::closure::{self, Closure, Evaluation, Images, Input, PackageManagerField, Tool};
use zirbana_build::recipe::{Build, Dockerfile};

// --- [CONSTANTS] -----------------------------------------------------------------------

const DEBIAN: &str = "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Read {
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("the reading ran `{command}`, which no answer of this case serves")]
    Ran { command: String },
    #[error("the reading waited, where each command here is answered at once")]
    Waited,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn snapshot<'text>(files: impl IntoIterator<Item = (&'text str, &'text str)>) -> BTreeMap<String, Vec<u8>> {
    files.into_iter().map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())).collect()
}

fn set(paths: &[&str]) -> BTreeSet<String> { paths.iter().map(|&path| path.to_owned()).collect() }

fn read(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, answer: fn(&[String]) -> Option<&'static str>) -> Result<(Closure, Vec<(String, BTreeSet<String>)>), Read> {
    let offered = RefCell::new(Vec::new());
    let run = async |Evaluation { image, files, workdir, command }: Evaluation<'_>| {
        let printed = answer(&command).ok_or_else(|| Read::Ran { command: format!("{command:?} in {image}") })?;
        offered.borrow_mut().push((workdir, files.keys().map(|&path| path.to_owned()).collect()));
        Ok::<_, Read>(printed.as_bytes().to_vec())
    };
    let closure = closure::read(base, snapshot, run).now_or_never().ok_or(Read::Waited)??;
    Ok((closure, offered.into_inner()))
}

fn ran(_: &[String]) -> Option<&'static str> { None }

fn uv(command: &[String]) -> Option<&'static str> {
    const MEMBERS: &str = "/repo/services\n/repo/services/apps/ingest\n/repo/services/apps/web\n/repo/services/packages/lib\n/repo/services/packages/other\n";
    match command.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["uv", "workspace", "list", "--paths"] => Some(MEMBERS),
        ["uv", "export", "--package", package, "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"] => match *package {
            "ingest" => Some(include_str!("../fixtures/bases/uv-ingest.pylock.toml")),
            "web" => Some(include_str!("../fixtures/bases/uv-web.pylock.toml")),
            _ => None,
        },
        _ => None,
    }
}

fn sdk(command: &[String]) -> Option<&'static str> {
    match command.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["sh", "-c", restore, "sh", "/repo/apps/api/Api.csproj"] if restore.contains("-target:GenerateRestoreGraphFile") => Some(include_str!("../fixtures/bases/dotnet-graph.json")),
        ["sh", "-c", preprocess, "sh", "/repo/apps/api/Api.csproj", "/repo/libs/Shared/Shared.csproj"] if preprocess.contains("-preprocess") =>
            Some(include_str!("../fixtures/bases/dotnet-preprocessed.xml")),
        _ => None,
    }
}

fn folder(path: &str) -> Result<Folder, Refusal> { Folder::try_from(PathBuf::from(path)) }

fn package(path: &str) -> Result<Package, Refusal> { Ok(Package { folder: folder(path)?, build: None, cache: Vec::new(), env: BTreeMap::new() }) }

fn node(path: &str) -> Result<Base, Refusal> { package(path).map(Base::Node) }

fn crate_(path: &str, bin: Option<&str>) -> Result<Base, Refusal> { Ok(Base::Rust(Crate { folder: folder(path)?, bin: bin.map(str::to_owned), build: None, cache: Vec::new(), env: BTreeMap::new() })) }

fn project(path: &str) -> Result<Base, Refusal> { Ok(Base::Dotnet(Dotnet { project: folder(path)?, build: None, cache: Vec::new(), env: BTreeMap::new() })) }

fn workspace() -> BTreeMap<String, Vec<u8>> {
    const PNPM: &str = "---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies: {}
    packageManagerDependencies:
      pnpm:
        specifier: 12.23.0
        version: 12.23.0

---
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .: {}

  apps/portfolio:
    dependencies:
      '@studio/ui':
        specifier: workspace:*
        version: link:../../packages/ui

  packages/tokens: {}

  packages/ui:
    devDependencies:
      '@studio/tokens':
        specifier: workspace:^
        version: link:../tokens

  packages/unrelated:
    dependencies:
      '@studio/ui':
        specifier: workspace:*
        version: link:../ui
";
    snapshot([
        ("package.json", r#"{ "name": "studio", "private": true, "packageManager": "pnpm@12.23.0" }"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", PNPM),
        ("apps/portfolio/package.json", r#"{ "name": "portfolio", "version": "1.0.0", "dependencies": { "@studio/ui": "workspace:*" } }"#),
        ("packages/ui/package.json", r#"{ "name": "@studio/ui", "version": "1.0.0", "devDependencies": { "@studio/tokens": "workspace:^" } }"#),
        ("packages/tokens/package.json", r#"{ "name": "@studio/tokens", "version": "1.0.0" }"#),
        ("packages/unrelated/package.json", r#"{ "name": "@studio/unrelated", "version": "1.0.0", "dependencies": { "@studio/ui": "workspace:*" } }"#),
    ])
}

fn stated(mut snapshot: BTreeMap<String, Vec<u8>>, files: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
    snapshot.extend(files.iter().map(|&(path, text)| (path.to_owned(), text.as_bytes().to_vec())));
    snapshot
}

fn without(snapshot: BTreeMap<String, Vec<u8>>, path: &str) -> BTreeMap<String, Vec<u8>> { snapshot.into_iter().filter(|(held, _)| held != path).collect() }

fn services() -> BTreeMap<String, Vec<u8>> {
    const DEPENDENCY: &str = "dependencies = [\"lib\"]\n\n[tool.uv.sources]\nlib = {workspace = true}\n";
    const PACKAGED: &str = "\n[build-system]\nrequires = [\"uv_build>=0.14,<0.15\"]\nbuild-backend = \"uv_build\"\n";
    const VIRTUAL: &str = "\n[tool.uv]\npackage = false\n";
    let projects = [
        ("pyproject.toml", "studio", "", concat!("\n[tool.uv.workspace]\nmembers = [\"apps/*\", \"packages/*\"]\n", "\n[tool.uv]\npackage = false\n")),
        ("apps/ingest/pyproject.toml", "ingest", DEPENDENCY, PACKAGED),
        ("apps/web/pyproject.toml", "web", DEPENDENCY, VIRTUAL),
        ("packages/lib/pyproject.toml", "lib", "", PACKAGED),
        ("packages/other/pyproject.toml", "other", "", PACKAGED),
    ];
    let files = snapshot([
        ("services/.python-version", "3.14\n"),
        ("services/uv.lock", include_str!("../fixtures/bases/uv-services.lock")),
        ("services/apps/ingest/src/ingest/__init__.py", "def main(): pass\n"),
        ("services/README.md", "Not a manifest\n"),
        ("pyproject.toml", "[project]\nname = \"outside\"\n"),
    ]);
    let manifests = projects
        .map(|(path, name, depends, tail)| (format!("services/{path}"), format!("[project]\nname = \"{name}\"\nversion = \"0.1.0\"\nrequires-python = \">=3.14\"\n{depends}{tail}").into_bytes()));
    files.into_iter().chain(manifests).collect()
}

fn solution(global: Option<&str>) -> BTreeMap<String, Vec<u8>> {
    let files = [
        ("Directory.Build.props", "<Project />\n"),
        (
            "apps/api/Api.csproj",
            concat!(
                "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework>",
                "<FixturePath>\n/repo/build/unrelated.targets\n</FixturePath></PropertyGroup>",
                "<ItemGroup><ProjectReference Include=\"../../libs/Shared/Shared.csproj\" /></ItemGroup></Project>\n"
            ),
        ),
        ("apps/api/Program.cs", "return;\n"),
        (
            "libs/Shared/Shared.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup><Import Project=\"../../build/common.targets\" /></Project>\n",
        ),
        (
            "libs/Other/Other.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup><Import Project=\"../../build/unrelated.targets\" /></Project>\n",
        ),
        ("build/common.targets", "<Project />\n"),
        ("build/unrelated.targets", "<Project />\n"),
        ("notes.txt", "Not read\n"),
    ];
    snapshot(iter::chain(files, global.map(|text| ("global.json", text))))
}

fn crates() -> BTreeMap<String, Vec<u8>> {
    const TILER: &str = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"tiler\"\nversion = \"0.1.0\"\n";
    snapshot([
        ("Cargo.toml", "[workspace]\nmembers = [\"apps/*\"]\nresolver = \"3\"\n"),
        ("Cargo.lock", TILER),
        ("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        ("crates/legacy/Cargo.toml", "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"),
    ])
}

fn closure_of(root: &str, [files, manifests, sources, stubs]: [&[&str]; 4], images: Images) -> Closure {
    Closure { root: root.to_owned(), files: set(files), manifests: set(manifests), sources: set(sources), stubs: set(stubs), installed: true, images }
}

fn node27() -> Images {
    const NODE: &str = "public.ecr.aws/docker/library/node:27.0.0-alpha.0.4.0-trixie-slim@sha256:be9f3ede0863c9984ebb6cd059913b5309e7fd2a8d5f72888ce5537d3ca3b45f";
    Images { build: NODE, run: NODE, manager: Some(Version::from((12, 23, 0))) }
}

fn uv_pin() -> Images { Images { build: "ghcr.io/astral-sh/uv:0.14.0-trixie-slim@sha256:0b87012c8205662b20c0bd21ac93d06455e7b1d44a2c9a07ff41c02c397ce7c8", run: DEBIAN, manager: None } }

fn rust_pin() -> Images {
    Images { build: "public.ecr.aws/docker/library/rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819", run: DEBIAN, manager: None }
}

fn portfolio() -> Closure {
    let manifests = ["apps/portfolio/package.json", "packages/ui/package.json", "packages/unrelated/package.json"];
    closure_of("", [&["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], &manifests, &["apps/portfolio", "packages/ui"], &[]], node27())
}

fn evaluation(image: &'static str, (path, text): (&'static str, &'static str), workdir: &str, command: &[&str]) -> Evaluation<'static> {
    Evaluation { image, files: BTreeMap::from([(path, text.as_bytes())]), workdir: workdir.to_owned(), command: command.iter().map(|&word| word.to_owned()).collect() }
}

fn injected() -> BTreeMap<String, Vec<u8>> {
    const LOCK: &str = "lockfileVersion: '9.0'

importers:

  .: {}

  apps/web:
    dependencies:
      '@s/ui':
        specifier: workspace:*
        version: file:packages/ui
      bar:
        specifier: file:../../vendor/bar-1.0.0.tgz
        version: file:vendor/bar-1.0.0.tgz
      foo:
        specifier: file:../../vendor/foo
        version: file:vendor/foo
      left-pad:
        specifier: 1.3.0
        version: 1.3.0
      renamed:
        specifier: workspace:@s/tokens@*
        version: link:../../packages/tokens

  packages/tokens: {}

  packages/ui:
    dependencies:
      '@s/tokens':
        specifier: workspace:*
        version: link:../tokens

  packages/unused: {}

packages:

  '@s/ui@file:packages/ui':
    resolution: {directory: packages/ui, type: directory}

  bar@file:vendor/bar-1.0.0.tgz:
    resolution: {integrity: sha512-AAAA, tarball: file:vendor/bar-1.0.0.tgz}
    version: 1.0.0

  foo@file:vendor/foo:
    resolution: {directory: vendor/foo, type: directory}

  left-pad@1.3.0:
    resolution: {integrity: sha512-AAAA}

snapshots:

  '@s/ui@file:packages/ui':
    dependencies:
      '@s/tokens': link:packages/tokens

  bar@file:vendor/bar-1.0.0.tgz: {}

  foo@file:vendor/foo:
    dependencies:
      '@s/tokens': link:packages/tokens

  left-pad@1.3.0: {}
";
    snapshot([
        ("package.json", r#"{ "name": "studio", "private": true, "packageManager": "pnpm@12.24.0" }"#),
        ("pnpm-workspace.yaml", "packages:\n  - apps/*\n  - packages/*\n"),
        ("pnpm-lock.yaml", LOCK),
        ("apps/web/package.json", r#"{ "name": "web", "version": "1.0.0" }"#),
        ("packages/ui/package.json", r#"{ "name": "@s/ui", "version": "1.0.0" }"#),
        ("packages/tokens/package.json", r#"{ "name": "@s/tokens", "version": "1.0.0" }"#),
        ("packages/unused/package.json", r#"{ "name": "@s/unused", "version": "1.0.0" }"#),
        ("vendor/foo/package.json", r#"{ "name": "foo", "version": "1.0.0" }"#),
        ("vendor/bar-1.0.0.tgz", "tarball"),
    ])
}

fn named(text: &str, builder: bool) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("FROM "))
        .filter_map(|from| {
            let mut words = from.split_whitespace();
            let (image, platform) = match words.next()? {
                "--platform=$BUILDPLATFORM" => (words.next()?, true),
                image => (image, false),
            };
            (platform == builder && image != "scratch").then(|| image.to_owned())
        })
        .collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::node(
    node("./apps/portfolio"),
    portfolio(),
    ("apps/portfolio/zirbana/resources.ts", "export const resources = (): string => \"portfolio\";\n"),
    None,
    &[
        r#"COPY --from=src ["apps/portfolio/package.json", "/repo/apps/portfolio/package.json"]"#,
        "RUN --mount=type=cache,target=/store pnpm install --prefer-offline --frozen-lockfile --store-dir /store",
        r#"COPY --from=src ["packages/ui", "/repo/packages/ui"]"#,
        "RUN pnpm --filter ./apps/portfolio run --if-present build",
        "RUN --mount=type=cache,target=/store pnpm --filter ./apps/portfolio --prod deploy /out --prefer-offline --store-dir /store",
    ]
)]
#[case::standalone_node(
    node("./"),
    closure_of("", [&["package.json", "pnpm-lock.yaml"], &[], &[""], &[]], node27()),
    ("zirbana/resources.ts", "export const resources = (): string => \"solo\";\n"),
    None,
    &["RUN --mount=type=cache,target=/store pnpm prune --prod --prefer-offline --store-dir /store", r#"COPY --from=build ["/repo", "."]"#]
)]
#[case::node_with_a_stated_build(
    Key::try_new("assets").and_then(|assets| Ok(Base::Node(Package {
        folder: folder("./apps/portfolio")?,
        build: Some(nev!["pnpm".to_owned(), "run".to_owned(), "bundle".to_owned()]),
        cache: vec![folder(".cache")?, folder("./apps/portfolio/.next/cache")?],
        env: BTreeMap::from([("ASSET_HOST".parse()?, assets), ("API_URL".parse()?, Key::try_new("apiUrl")?)]),
    }))),
    portfolio(),
    ("apps/portfolio/zirbana/resources.ts", "// A line the delimiter would end:\nZIRBANA\n"),
    None,
    &[
        r#"COPY --from=src [".", "/repo"]"#,
        "RUN install -D -m 0644 /dev/stdin /repo/apps/portfolio/zirbana/resources.ts <<'ZIRBANA_'",
        "ZIRBANA",
        "ZIRBANA_",
        r#"RUN --mount=type=cache,target=/repo/.cache --mount=type=cache,target=/repo/apps/portfolio/.next/cache ["pnpm","run","bundle"]"#,
    ]
)]
#[case::node_output_served_as_files(
    node("./apps/docs"),
    closure_of("", [&["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"], &["apps/docs/package.json"], &["apps/docs"], &[]], node27()),
    ("apps/docs/zirbana/resources.ts", "export const resources = (): string => \"docs\";\n"),
    Some("dist"),
    &[
        "RUN pnpm --filter ./apps/docs run --if-present build",
        r#"COPY --from=build ["/repo/apps/docs/dist", "/public"]"#,
    ]
)]
#[case::python_below_the_repository_root(
    package("./services/apps/ingest").map(Base::Python),
    closure_of(
        "services",
        [
            &["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
            &["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"],
            &["services/apps/ingest", "services/packages/lib"],
            &[],
        ],
        uv_pin()
    ),
    ("services/apps/ingest/src/ingest/zirbana/__init__.py", "proof = 1\n"),
    None,
    &[
        "WORKDIR /repo/services",
        "RUN --mount=type=cache,target=/root/.cache/uv uv sync --project apps/ingest --frozen --no-install-local",
        r#"COPY --from=src ["services/packages/lib", "/repo/services/packages/lib"]"#,
        "RUN --mount=type=cache,target=/root/.cache/uv uv sync --project apps/ingest --locked --no-editable --no-dev",
        r#"COPY --from=build ["/repo/services/.venv", "/repo/services/.venv"]"#,
        r#"ENV PATH="/repo/services/.venv/bin:$PATH""#,
    ]
)]
#[case::python_in_folders_holding_a_space(
    package("./my services/apps/my ingest").map(Base::Python),
    closure_of(
        "my services",
        [
            &["my services/.python-version", "my services/pyproject.toml", "my services/uv.lock"],
            &["my services/apps/my ingest/pyproject.toml"],
            &["my services/apps/my ingest"],
            &[],
        ],
        uv_pin()
    ),
    ("my services/apps/my ingest/src/ingest/zirbana/__init__.py", "proof = 1\n"),
    None,
    &[
        "RUN --mount=type=cache,target=/root/.cache/uv uv sync --project 'apps/my ingest' --locked --no-editable --no-dev",
        r#"COPY --from=build ["/repo/my services/.venv", "/repo/my services/.venv"]"#,
    ]
)]
#[case::python_virtual_project(
    package("./services/apps/web").map(Base::Python),
    Closure {
        installed: false,
        ..closure_of(
            "services",
            [
                &["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
                &["services/apps/ingest/pyproject.toml", "services/apps/web/pyproject.toml"],
                &["services/apps/web", "services/packages/lib"],
                &[],
            ],
            uv_pin()
        )
    },
    ("services/apps/web/zirbana/__init__.py", "proof = 1\n"),
    None,
    &[r#"COPY --from=src ["services/packages/lib", "/repo/services/packages/lib"]"#, r#"COPY --from=build ["/repo/services/apps/web", "."]"#]
)]
#[case::dotnet(
    project("./apps/api/Api.csproj"),
    closure_of("", [&["Directory.Build.props"], &["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], &["apps/api", "libs/Shared"], &[]], Images {
        build: "mcr.microsoft.com/dotnet/sdk:11.0.100@sha256:2794448a07118a6eaf00f29ab5d2bf44928517ce5ff86505a63a69230374f599",
        run: "mcr.microsoft.com/dotnet/runtime-deps:11.0.0@sha256:b392cb6e185b0c02cd8066b8b3b2e78d58f7cc15ba5d52ea3e2bfe8f3c0060f9",
        manager: None,
    }),
    ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana; public static class Proof { public const int Value = 1; }\n"),
    None,
    &[
        r#"COPY --from=src ["libs/Shared/Shared.csproj", "/repo/libs/Shared/Shared.csproj"]"#,
        r#"COPY --from=src ["libs/Shared", "/repo/libs/Shared"]"#,
        "RUN --mount=type=cache,target=/root/.nuget/packages dotnet publish apps/api/Api.csproj -a $TARGETARCH --self-contained -o /out",
        r#"COPY --from=build ["/out", "."]"#,
    ]
)]
#[case::rust_with_a_member_outside_its_closure(
    crate_("./apps/tiler", Some("tiler")),
    closure_of(
        "",
        [&["Cargo.lock", "Cargo.toml"], &["apps/tiler/Cargo.toml", "crates/geo/Cargo.toml", "crates/other/Cargo.toml"], &["apps/tiler", "crates/geo"], &["crates/other/src/lib.rs"]],
        rust_pin()
    ),
    ("apps/tiler/src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"),
    None,
    &[
        r#"COPY --from=src ["crates/other/Cargo.toml", "/repo/crates/other/Cargo.toml"]"#,
        "RUN install -D -m 0644 /dev/stdin /repo/crates/other/src/lib.rs <<'ZIRBANA'",
        r#"COPY --from=src ["crates/geo", "/repo/crates/geo"]"#,
        concat!(
            "RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git ",
            "--mount=type=cache,target=/target find /repo -type f -exec touch -- {} + && ",
            "cargo install --locked --no-track --path apps/tiler --root /out --target-dir /out/target --bin tiler",
        ),
        r#"COPY --from=build ["/out/bin/", "/usr/local/bin/"]"#,
    ]
)]
#[case::rust_root_package_with_no_bin(
    crate_("./", None),
    closure_of("", [&["Cargo.lock", "Cargo.toml"], &[], &[""], &[]], rust_pin()),
    ("src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"),
    None,
    &[
        concat!(
            "RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git ",
            "--mount=type=cache,target=/target find /repo -type f -exec touch -- {} + && ",
            "cargo install --locked --no-track --path . --root /out --target-dir /out/target",
        ),
        r#"COPY --from=build ["/out/bin/", "/usr/local/bin/"]"#,
    ]
)]
#[case::rust_with_a_stated_build(
    folder("./apps/viewer").and_then(|viewer| Ok(Base::Rust(Crate {
        folder: viewer,
        bin: None,
        build: Some(nev!["trunk".to_owned(), "build".to_owned(), "--release".to_owned()]),
        cache: vec![folder("apps/viewer/dist")?],
        env: BTreeMap::new(),
    }))),
    closure_of("", [&["Cargo.lock", "Cargo.toml"], &["apps/viewer/Cargo.toml"], &["apps/viewer"], &[]], rust_pin()),
    ("apps/viewer/src/backend/mod.rs", "pub const PROOF: u8 = 7;\n"),
    None,
    &[
        concat!(
            "RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/usr/local/cargo/git ",
            "--mount=type=cache,target=/target --mount=type=cache,target=/repo/apps/viewer/dist ",
            r#"["sh","-c","find /repo -type f -exec touch -- {} + && exec \"$@\"","sh","trunk","build","--release"]"#,
        ),
        r#"COPY --from=build ["/repo/apps/viewer", "."]"#,
    ]
)]
fn each_base_generates_its_dockerfile_and_pulls_each_image_it_names(
    #[case] base: Result<Base, Refusal>,
    #[case] read: Closure,
    #[case] file: (&str, &str),
    #[case] served: Option<&str>,
    #[case] recipe: &[&str],
) -> Result<(), Box<dyn Error>> {
    let base = base?;
    let build = Build::Base { base: &base, closure: &read, file: Some(file), served: served.map(Path::new) };
    let generated = Dockerfile::try_from(&build)?;
    let mut instructions = generated.text.lines();
    recipe.iter().for_each(|&line| assert!(instructions.any(|actual| actual == line), "`{line}` in order within {}", generated.text));
    let servers = || generated.target_images.iter().find(|image| image.repository() == "static-web-server/static-web-server");
    let runtime = match served {
        None => read.images.run.to_owned(),
        Some(_) => servers().filter(|image| image.digest().is_some()).ok_or("an immutable static file server image")?.whole(),
    };
    let builder = read.images.build.to_owned();
    let expected = match base {
        Base::Dotnet(_) => [BTreeSet::from([builder]), BTreeSet::from([runtime])],
        Base::Node(_) | Base::Python(_) | Base::Rust(_) => [BTreeSet::new(), BTreeSet::from([builder, runtime])],
    };
    let acquisitions = [&generated.builder_images, &generated.target_images].map(|images| images.iter().map(Reference::whole).collect::<BTreeSet<_>>());
    assert_eq!(acquisitions, expected, "native .NET builds pull on the builder platform and the final image pulls on the target");
    assert_eq!([true, false].map(|on_builder| named(&generated.text, on_builder)), expected, "BuildKit FROM instructions must agree with platform acquisitions");
    Ok(())
}

#[test]
fn a_folder_of_files_is_copied_onto_the_file_server() -> Result<(), ImageError> {
    let build = Build::Files { folder: Path::new("./apps/docs/public"), file: None };
    let generated = Dockerfile::try_from(&build)?;
    assert_eq!(build.inputs(), BTreeSet::from([PathBuf::from("apps/docs/public")]));
    assert!(generated.text.lines().any(|line| line == r#"COPY --from=src ["apps/docs/public", "/public"]"#));
    let images = generated.target_images.iter().map(Reference::whole).collect::<BTreeSet<_>>();
    assert_matches!(&*generated.target_images, [image] if image.registry() == "ghcr.io" && image.repository() == "static-web-server/static-web-server" && image.digest().is_some());
    assert_eq!((generated.builder_images.len(), images), (0, named(&generated.text, false)));
    Ok(())
}

#[test]
fn a_recipe_refuses_a_closure_from_another_root_or_an_invalid_base_image() -> Result<(), Refusal> {
    let base = node("./apps/portfolio")?;
    let outside = Closure { root: "apps/other".to_owned(), ..portfolio() };
    let draw = |closure| Dockerfile::try_from(&Build::Base { base: &base, closure, file: None, served: None });
    assert_matches!(draw(&outside), Err(ImageError::Unlisted { folder, root }) if folder == Path::new("apps/portfolio") && root == Path::new("apps/other"));
    let invalid = "registry.example/namespace/tool@sha256:wrong";
    let closure = Closure { images: Images { build: invalid, ..node27() }, ..portfolio() };
    assert_matches!(draw(&closure), Err(ImageError::Reference { image, .. }) if image == invalid);
    Ok(())
}

#[rstest]
#[case::pnpm_links_through_dev_dependencies_and_leaves_dependents_out(
    node("./apps/portfolio"),
    stated(workspace(), &[("patches/left-pad@1.3.0.patch", "--- a\n"), (".npmrc", "auto-install-peers=true\n")]),
    ran,
    "",
    [
        set(&[".npmrc", "package.json", "patches", "pnpm-lock.yaml", "pnpm-workspace.yaml"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/tokens", "packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_workspace_below_the_repository_root(
    node("web/packages/ui"),
    workspace().into_iter().map(|(path, bytes)| (format!("web/{path}"), bytes)).collect(),
    ran,
    "web",
    [
        set(&["web/package.json", "web/pnpm-lock.yaml", "web/pnpm-workspace.yaml"]),
        set(&["web/apps/portfolio/package.json", "web/packages/tokens/package.json", "web/packages/ui/package.json", "web/packages/unrelated/package.json"]),
        set(&["web/packages/tokens", "web/packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_package_at_its_workspace_root(
    node("./"),
    workspace(),
    ran,
    "",
    [
        set(&["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"]),
        set(&["apps/portfolio/package.json", "packages/tokens/package.json", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&[""]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_lone_package(
    node("."),
    snapshot([
        ("package.json", r#"{ "name": "solo", "version": "1.0.0", "packageManager": "pnpm@12.24.0" }"#),
        ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\n\nimporters:\n\n  .: {}\n"),
    ]),
    ran,
    "",
    [set(&["package.json", "pnpm-lock.yaml"]), set(&[]), set(&[""]), set(&[])],
    None
)]
#[case::pnpm_file_folders_tarballs_and_injected_packages_before_the_install(
    node("./apps/web"),
    injected(),
    ran,
    "",
    [
        set(&["package.json", "packages/ui/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "vendor/bar-1.0.0.tgz", "vendor/foo/package.json"]),
        set(&["apps/web/package.json", "packages/tokens/package.json", "packages/ui", "packages/unused/package.json", "vendor/foo"]),
        set(&["apps/web", "packages/tokens"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_uses_v13_project_graph_with_a_v9_boot_document(
    node("./apps/portfolio"),
    stated(workspace(), &[("pnpm-lock.yaml", r#"---
lockfileVersion: '9.0'
importers:
  .:
    packageManagerDependencies:
      pnpm: {specifier: 13.0.0-alpha.0, version: 13.0.0-alpha.0}
---
{
	"lockfileVersion": "13.0",
	"settings": {"catalogs": {"default": {"layout": "npm:layout-tools@1.0.0"}}},
	"projects": {
		".": {},
		"apps/portfolio": {"dependencies": {"ui": "workspace:@studio/ui@*", "@studio/tokens": {"specifier": "workspace:*", "injected": true}, "layout": "catalog:"}},
		"packages/ui": {"name": "@studio/ui", "optionalDependencies": {"schema": {"specifier": "file:../../schema.tgz", "version": "file:schema.tgz"}}},
		"packages/tokens": {},
		"packages/unrelated": {},
	},
	"packages": {
		"layout-tools@1.0.0": {"integrity": "sha512-AAAA"},
		"schema@file:schema.tgz": {"resolution": {"tarball": "file:schema.tgz"}, "integrity": "sha512-AAAA"},
		"@studio/tokens@file:packages/tokens": {},
	},
}
"#)]),
    ran,
    "",
    [
        set(&["package.json", "packages/tokens/package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "schema.tgz"]),
        set(&["apps/portfolio/package.json", "packages/tokens", "packages/ui/package.json", "packages/unrelated/package.json"]),
        set(&["apps/portfolio", "packages/ui"]),
        set(&[]),
    ],
    None
)]
#[case::pnpm_reads_the_checked_in_workspace_lockfile(
    node("."),
    snapshot([
        ("package.json", include_str!("../../package.json")),
        ("pnpm-lock.yaml", include_str!("../../pnpm-lock.yaml")),
        ("pnpm-workspace.yaml", include_str!("../../pnpm-workspace.yaml")),
        ("sdks/typescript/zirbana/package.json", include_str!("../../sdks/typescript/zirbana/package.json")),
    ]),
    ran,
    "",
    [
        set(&["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml"]),
        set(&["sdks/typescript/zirbana/package.json"]),
        set(&["", "sdks/typescript/zirbana"]),
        set(&[]),
    ],
    None
)]
#[case::uv_workspace_below_the_repository_root_with_a_virtual_member(
    package("./services/apps/ingest").map(Base::Python),
    stated(services(), &[("services/apps/ingest/.python-version", "3.15\n")]),
    uv,
    "services",
    [
        set(&["services/.python-version", "services/apps/ingest/.python-version", "services/pyproject.toml", "services/uv.lock"]),
        set(&["services/apps/ingest/pyproject.toml", "services/apps/web/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"]),
        set(&["services/apps/ingest", "services/packages/lib"]),
        set(&[]),
    ],
    Some(("/repo/services", &[
        "services/.python-version",
        "services/apps/ingest/.python-version",
        "services/apps/ingest/pyproject.toml",
        "services/apps/web/pyproject.toml",
        "services/packages/lib/pyproject.toml",
        "services/packages/other/pyproject.toml",
        "services/pyproject.toml",
        "services/uv.lock",
    ][..]))
)]
#[case::dotnet_restore_graph_excludes_paths_in_property_values(
    project("./apps/api/Api.csproj"),
    solution(Some("{\n  // The SDK band used to capture the restore graph and imports.\n  \"sdk\": { \"version\": \"11.0.100\", \"rollForward\": \"latestFeature\" }\n}\n")),
    sdk,
    "",
    [set(&["Directory.Build.props", "build/common.targets", "global.json"]), set(&["apps/api/Api.csproj", "libs/Shared/Shared.csproj"]), set(&["apps/api", "libs/Shared"]), set(&[])],
    Some(("/repo", &["Directory.Build.props", "apps/api/Api.csproj", "build/common.targets", "build/unrelated.targets", "global.json", "libs/Other/Other.csproj", "libs/Shared/Shared.csproj"][..]))
)]
fn closure_of_an_app_is_its_root_files_every_manifest_and_the_source_it_reaches(
    #[case] base: Result<Base, Refusal>,
    #[case] snapshot: BTreeMap<String, Vec<u8>>,
    #[case] answer: fn(&[String]) -> Option<&'static str>,
    #[case] root: &str,
    #[case] paths: [BTreeSet<String>; 4],
    #[case] container: Option<(&str, &[&str])>,
) -> Result<(), Read> {
    let (read, offered) = read(&base?, &snapshot, answer)?;
    let expected = (root.to_owned(), paths);
    assert_eq!((read.root.clone(), [read.files, read.manifests, read.sources, read.stubs]), expected, "root, root files, manifests, sources, and stubs");
    let wanted = container.into_iter().flat_map(|(workdir, held)| iter::repeat_n((workdir.to_owned(), set(held)), 2)).collect::<Vec<_>>();
    assert_eq!(offered, wanted, "native evaluation sees only restore inputs, once for each tool operation");
    Ok(())
}

#[test]
fn cargo_closure_is_what_cargo_resolves_and_its_paths_with_their_stubs_load_alone() -> Result<(), Box<dyn Error>> {
    let manifest = |name: &str, rest: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{rest}");
    let tools = concat!(
        "\n[lib]\npath = \"lib/tools.rs\"\n\n[[bin]]\nname = \"tools\"\n\n[[bin]]\nname = \"probe\"\npath = \"probe.rs\"\n",
        "\n[[example]]\nname = \"demo\"\n\n[[test]]\nname = \"it\"\n\n[[bench]]\nname = \"speed\"\n",
    );
    let fixture = [
        ("Cargo.toml", manifest("site", "\n[workspace]\nmembers = [\"apps/*\", \"crates/*\"]\nexclude = [\"crates/legacy\"]\n\n[workspace.dependencies]\ngeo = { path = \"crates/geo\" }\n")),
        (".cargo/config.toml", "[net]\noffline = true\n".to_owned()),
        ("src/lib.rs", String::new()),
        ("apps/tiler/Cargo.toml", manifest("tiler", "\n[dependencies]\ngeo.workspace = true\n")),
        ("apps/tiler/src/main.rs", "fn main() {}\n".to_owned()),
        ("crates/geo/Cargo.toml", manifest("geo", "\n[target.'cfg(unix)'.dev-dependencies]\ntestkit = { path = \"../../tools/testkit\" }\n")),
        ("crates/geo/src/lib.rs", String::new()),
        ("crates/other/Cargo.toml", manifest("other", "\n[dependencies]\ngeo = { path = \"../geo\" }\n")),
        ("crates/other/src/lib.rs", String::new()),
        ("crates/tools/Cargo.toml", manifest("tools", tools)),
        ("crates/tools/lib/tools.rs", String::new()),
        ("crates/tools/probe.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/src/bin/tools.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/examples/demo.rs", "fn main() {}\n".to_owned()),
        ("crates/tools/tests/it.rs", String::new()),
        ("crates/tools/benches/speed.rs", "fn main() {}\n".to_owned()),
        ("crates/legacy/Cargo.toml", manifest("legacy", "\n[workspace]\n")),
        ("crates/legacy/src/lib.rs", String::new()),
        ("tools/testkit/Cargo.toml", manifest("testkit", "")),
        ("tools/testkit/src/lib.rs", String::new()),
        ("README.md", "Not a manifest\n".to_owned()),
    ];
    let metadata = |folder: &TempDir, options: &[&str]| MetadataCommand::new().current_dir(folder.path()).other_options(options.iter().map(|&option| option.to_owned()).collect::<Vec<_>>()).exec();
    let written = |folder: &TempDir, files: Vec<(&str, &[u8])>| {
        files.into_iter().try_for_each(|(path, bytes)| {
            let file = folder.path().join(path);
            fs_err::create_dir_all(file.parent().unwrap_or_else(|| folder.path()))?;
            fs_err::write(&file, bytes)
        })
    };
    let whole = TempDir::new()?;
    written(&whole, fixture.iter().map(|(path, text)| (*path, text.as_bytes())).collect())?;
    let resolved = metadata(&whole, &[])?;
    let lockfile = ("Cargo.lock".to_owned(), fs_err::read(whole.path().join("Cargo.lock"))?);
    let snapshot = iter::chain(snapshot(fixture.iter().map(|(path, text)| (*path, text.as_str()))), [lockfile]).collect();
    let (read, offered) = read(&crate_("./apps/tiler", None)?, &snapshot, ran)?;
    let relative = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&resolved.workspace_root).map(|inner| inner.as_str().to_owned());
    let folder = |package: &cargo_metadata::Package| relative(package.manifest_path.parent().unwrap_or(&package.manifest_path));
    let packages = resolved.packages.iter().map(|package| Ok((folder(package)?, package))).collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
    let members = resolved.workspace_packages().into_iter().map(folder).collect::<Result<BTreeSet<_>, _>>()?;
    let mut next = vec!["apps/tiler".to_owned()];
    let mut reached = BTreeSet::new();
    iter::from_fn(|| {
        let at = next.pop()?;
        let paths = packages.get(&at).into_iter().flat_map(|package| package.dependencies.iter().filter_map(|dependency| dependency.path.as_deref().map(relative)));
        Some(paths.collect::<Result<Vec<_>, _>>().map(|paths| {
            next.extend(paths.into_iter().filter(|path| !reached.contains(path)));
            reached.insert(at);
        }))
    })
    .collect::<Result<(), _>>()?;
    let folders = read.manifests.iter().map(|listed| listed.trim_end_matches("/Cargo.toml").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(read.sources, reached, "the sources are the path packages Cargo reaches from the app, through workspace, dev, and target tables");
    assert_eq!(folders, (&members | &reached).into_iter().filter(|member| !member.is_empty()).collect(), "the manifests are every member's but the root's");
    assert_eq!((&read.files, offered.as_slice()), (&set(&[".cargo/config.toml", "Cargo.lock", "Cargo.toml"]), &[][..]), "the root files, read with no program run");
    let part = TempDir::new()?;
    let kept = snapshot.iter().filter(|(path, _)| read.files.contains(*path) || read.manifests.contains(*path) || read.sources.iter().any(|source| path.starts_with(&format!("{source}/"))));
    written(&part, kept.map(|(path, bytes)| (path.as_str(), bytes.as_slice())).chain(read.stubs.iter().map(|stub| (stub.as_str(), &b""[..]))).collect())?;
    let loaded = metadata(&part, &["--locked"])?;
    let cargo_targets = |graph: &cargo_metadata::Metadata| {
        let rooted = |path: &cargo_metadata::camino::Utf8Path| path.strip_prefix(&graph.workspace_root).map(cargo_metadata::camino::Utf8Path::to_path_buf);
        graph
            .workspace_packages()
            .into_iter()
            .map(|package| {
                let targets = package.targets.iter().map(|target| Ok((target.name.clone(), target.kind.clone(), rooted(&target.src_path)?))).collect::<Result<BTreeSet<_>, Box<dyn Error>>>()?;
                Ok((rooted(&package.manifest_path)?, targets))
            })
            .collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()
    };
    assert_eq!(cargo_targets(&loaded)?, cargo_targets(&resolved)?, "the reduced tree keeps every workspace member and its original target paths with the same lockfile");
    Ok(())
}

#[rstest]
#[case::pnpm_folder_no_importer_names(
    node("./apps/blog"),
    workspace(),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unlisted { folder, root } if folder == Path::new("apps/blog") && root.is_empty())
)]
#[case::pnpm_no_lockfile_at_or_above(
    node("./apps/portfolio"),
    without(workspace(), "pnpm-lock.yaml"),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unlocked { folder, lockfile: "pnpm-lock.yaml" } if folder == Path::new("apps/portfolio"))
)]
#[case::node_range_no_pin_admits(
    node("./apps/portfolio"),
    stated(workspace(), &[("apps/portfolio/package.json", r#"{ "name": "portfolio", "engines": { "node": ">=1000" } }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unsatisfied { path, tool: Tool::Node, range: _ } if path == Path::new("apps/portfolio/package.json"))
)]
#[case::pnpm_package_manager_with_no_exact_version(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "name": "studio", "packageManager": "pnpm@^12" }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unmanaged { path, field: PackageManagerField::PackageManager } if path == Path::new("package.json"))
)]
#[case::package_manager_other_than_pnpm(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "name": "studio", "packageManager": "yarn@4.5.0" }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unmanaged { path, field: PackageManagerField::PackageManager } if path == Path::new("package.json"))
)]
#[case::root_pinning_no_package_manager(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "name": "studio" }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unmanaged { path, field: PackageManagerField::PackageManager } if path == Path::new("package.json"))
)]
#[case::dev_engines_pnpm_ignores_over_a_package_manager(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "packageManager": "pnpm@12.23.0", "devEngines": { "packageManager": { "name": "pnpm", "version": "^12", "onFail": "ignore" } } }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unmanaged { path, field: PackageManagerField::DevEngines } if path == Path::new("package.json"))
)]
#[case::dev_engines_entry_of_another_package_manager(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "npm", "version": "^11" } } }"#)]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unmanaged { path, field: PackageManagerField::DevEngines } if path == Path::new("package.json"))
)]
#[case::dev_engines_range_its_lockfile_records_no_version_of(
    node("./apps/portfolio"),
    stated(workspace(), &[("package.json", r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^13" } } }"#)]),
    ran,
    |refused: &ImageError| matches!(
        refused,
        ImageError::Unsatisfied { path, tool: Tool::Pnpm, range } if path == Path::new("package.json") && Range::parse("^13").is_ok_and(|stated| **range == stated)
    )
)]
#[case::cargo_crate_its_lockfile_lists_not(
    crate_("./crates/legacy", None),
    crates(),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unlisted { folder, root } if folder == Path::new("crates/legacy") && root.is_empty())
)]
#[case::cargo_no_lockfile(
    crate_("./apps/tiler", None),
    without(crates(), "Cargo.lock"),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Unlocked { folder, lockfile: "Cargo.lock" } if folder == Path::new("apps/tiler"))
)]
#[case::cargo_target_name_holding_a_nul(
    crate_("./apps/tiler", None),
    stated(crates(), &[("apps/tiler/Cargo.toml", "[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"ti\\u0000ler\"\n")]),
    ran,
    |refused: &ImageError| matches!(refused, ImageError::Named { path, source: _ } if path == Path::new("apps/tiler/Cargo.toml"))
)]
#[case::uv_folder_no_member_holds(
    package("./services/apps/blog").map(Base::Python),
    services(),
    uv,
    |refused: &ImageError| matches!(refused, ImageError::Unlisted { folder, root } if folder == Path::new("services/apps/blog") && root == Path::new("services"))
)]
#[case::uv_project_name_holding_a_nul(
    package("./services/apps/ingest").map(Base::Python),
    stated(services(), &[("services/apps/ingest/pyproject.toml", "[project]\nname = \"in\\u0000gest\"\n")]),
    uv,
    |refused: &ImageError| matches!(refused, ImageError::Toml { input: Input::File(path), source: _ } if path == Path::new("services/apps/ingest/pyproject.toml"))
)]
fn closure_no_workspace_reads_is_refused_naming_its_cause(
    #[case] base: Result<Base, Refusal>,
    #[case] snapshot: BTreeMap<String, Vec<u8>>,
    #[case] answer: fn(&[String]) -> Option<&'static str>,
    #[case] refused: fn(&ImageError) -> bool,
) -> Result<(), Refusal> {
    let read = read(&base?, &snapshot, answer);
    assert_matches!(&read, Err(Read::Image(error)) if refused(error), "the reading's refusal");
    Ok(())
}

#[test]
fn node_and_pnpm_are_the_newest_pins_the_apps_manifests_admit_else_the_workspaces() -> Result<(), Box<dyn Error>> {
    let read = |own: Option<&str>, above: Option<&str>| {
        let engines = |range: Option<&str>| match range {
            Some(stated) => format!(r#", "engines": {{ "node": "{stated}" }}"#),
            None => String::new(),
        };
        let app = format!(r#"{{ "name": "portfolio", "packageManager": "yarn@4.5.0"{} }}"#, engines(own));
        let root = format!(r#"{{ "name": "studio", "packageManager": "pnpm@11.4.2+sha512.{}"{} }}"#, "0f".repeat(64), engines(above));
        read(&node("./apps/portfolio")?, &stated(workspace(), &[("apps/portfolio/package.json", &app), ("package.json", &root)]), ran).map(|(closure, _)| closure.images)
    };
    let newest = read(None, None)?;
    let version = |image: &str| -> Result<Version, Box<dyn Error>> {
        let reference: Reference = image.parse()?;
        let tag = reference.tag().ok_or("an image version tag")?;
        Ok(Version::parse(tag.strip_suffix("-trixie-slim").ok_or("the build image's variant")?)?)
    };
    let newest_node = version(newest.build)?;
    let below = format!("<{}", newest_node.major());
    let older = read(Some(&below), Some(">=0"))?;
    let older_node = version(older.build)?;
    assert_eq!(read(Some(">=0"), None)?, older, "a stable range excludes the current alpha");
    assert!(older_node < newest_node && Range::parse(&below)?.satisfies(&older_node), "the app's range over the workspace's: {older:?}");
    assert_eq!(read(None, Some(&below))?, older, "the workspace's range where the app states none");
    assert_eq!(newest.manager, Some(Version::from((11, 4, 2))), "the build installs the pnpm the root's `packageManager` names, its hash left off, and a member's is not read");
    Ok(())
}

#[rstest]
#[case::range_takes_the_version_its_lockfile_records(r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "^12.20.0" } } }"#, (12, 23, 0))]
#[case::dev_engines_governs_where_both_are_stated(
    r#"{ "packageManager": "pnpm@11.4.2", "devEngines": { "packageManager": { "name": "pnpm", "version": "^12.20.0" } } }"#,
    (12, 23, 0)
)]
#[case::listed_pnpm_entry_after_another_managers(
    r#"{ "devEngines": { "packageManager": [{ "name": "npm", "version": "^11" }, { "name": "pnpm", "version": "^12.20.0" }] } }"#,
    (12, 23, 0)
)]
#[case::exact_version_the_lockfile_records_not(r#"{ "devEngines": { "packageManager": { "name": "pnpm", "version": "12.24.0" } } }"#, (12, 24, 0))]
fn pnpm_is_the_release_pnpm_itself_switches_to_for_its_workspace(#[case] root: &str, #[case] want: (u64, u64, u64)) -> Result<(), Read> {
    let (read, _) = read(&node("./apps/portfolio")?, &stated(workspace(), &[("package.json", root)]), ran)?;
    assert_eq!(read.images.manager, Some(Version::from(want)), "{root}");
    Ok(())
}

#[test]
fn uv_project_its_export_installs_none_of_is_built_from_its_own_folder() -> Result<(), Read> {
    let (read, _) = read(&package("./services/apps/web").map(Base::Python)?, &services(), uv)?;
    assert_eq!((read.installed, read.sources), (false, set(&["services/apps/web", "services/packages/lib"])), "a virtual project's folder joins the sources uv's export names");
    Ok(())
}

#[rstest]
#[case::no_global_json(None, [11, 0, 1])]
#[case::no_version_stated(Some(r#"{ "sdk": {} }"#), [11, 0, 1])]
#[case::patch_by_default_within_its_band(Some(r#"{ "sdk": { "version": "10.0.400" } }"#), [10, 0, 4])]
#[case::latest_feature_past_its_band(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestFeature" } }"#), [10, 0, 4])]
#[case::major_to_the_next_band_first(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "major" } }"#), [10, 0, 4])]
#[case::major_past_its_major(Some(r#"{ "sdk": { "version": "10.0.500", "rollForward": "major" } }"#), [11, 0, 1])]
#[case::latest_major_to_the_newest(Some(r#"{ "sdk": { "version": "10.0.100", "rollForward": "latestMajor" } }"#), [11, 0, 1])]
fn dotnet_sdk_is_the_band_global_json_rolls_forward_to(#[case] global: Option<&str>, #[case] band: [u64; 3]) -> Result<(), Box<dyn Error>> {
    let (Closure { images: Images { build, run: _, manager: _ }, root: _, files: _, manifests: _, sources: _, stubs: _, installed: _ }, _) =
        read(&project("./apps/api/Api.csproj")?, &solution(global), sdk)?;
    let reference: Reference = build.parse()?;
    let semver::Version { major, minor, patch, .. } = semver::Version::parse(reference.tag().ok_or("the SDK image's version")?)?;
    assert_eq!([major, minor, patch / 100], band, "the catalog pins SDK bands 10.0.4xx and 11.0.1xx, chosen by .NET's `rollForward` rules");
    Ok(())
}

#[rstest]
#[case::patch_with_no_pin_in_its_band(r#"{ "sdk": { "version": "10.0.100" } }"#, semver::Version::new(10, 0, 100), RollForward::Patch)]
#[case::disable_at_a_version_no_pin_holds(r#"{ "sdk": { "version": "10.0.403", "rollForward": "disable" } }"#, semver::Version::new(10, 0, 403), RollForward::Disable)]
#[case::latest_minor_above_every_pin(r#"{ "sdk": { "version": "11.1.100", "rollForward": "latestMinor" } }"#, semver::Version::new(11, 1, 100), RollForward::LatestMinor)]
fn dotnet_sdk_no_pin_satisfies_is_refused_with_its_version_and_roll(#[case] global: &str, #[case] stated: semver::Version, #[case] rolled: RollForward) -> Result<(), Refusal> {
    let read = read(&project("./apps/api/Api.csproj")?, &solution(Some(global)), sdk);
    assert_matches!(read, Err(Read::Image(ImageError::Unrolled { path, version, roll })) if path == Path::new("global.json") && version == stated && roll == rolled, "{global}");
    Ok(())
}

#[rstest]
#[case::a_files_bytes(evaluation(uv_pin().build, ("services/uv.lock", "version = 2\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]))]
#[case::a_files_path(evaluation(uv_pin().build, ("uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]))]
#[case::the_image(evaluation(DEBIAN, ("services/uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]))]
#[case::the_workdir(evaluation(uv_pin().build, ("services/uv.lock", "version = 1\n"), "/repo", &["uv", "workspace", "list", "--paths"]))]
#[case::the_command(evaluation(uv_pin().build, ("services/uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list"]))]
fn a_reading_is_kept_under_a_key_each_input_it_holds_changes(#[case] changed: Evaluation<'static>) {
    let listing = || evaluation(uv_pin().build, ("services/uv.lock", "version = 1\n"), "/repo/services", &["uv", "workspace", "list", "--paths"]);
    let platform = Platform::default();
    let mut other = platform.clone();
    other.set_architecture(match platform.architecture() {
        Arch::ARM64 => Arch::Amd64,
        _ => Arch::ARM64,
    });
    let key = listing().key(&platform);
    assert_ne!(changed.key(&platform), key, "{changed:?} changes the evaluated inputs");
    assert_ne!(listing().key(&other), key, "evaluation on another builder architecture must not reuse this key");
}
