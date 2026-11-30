use core::iter;
use core::time::Duration;
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::io::{self, BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Instant;

use rstest::rstest;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_docker::{Project, labels};

use crate::endpoint::guested;

#[path = "support/endpoint.rs"]
mod endpoint;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    MacArm64,
    LinuxArm64,
    LinuxX64,
}

const PLATFORMS: [Platform; 3] = [Platform::MacArm64, Platform::LinuxArm64, Platform::LinuxX64];

#[derive(Debug, Clone, Copy)]
struct Facts {
    target: &'static str,
    os: &'static str,
    cpu: &'static str,
    rid: &'static str,
    wheel: &'static [&'static str],
}

const fn facts(platform: Platform) -> Facts {
    const STATIC: &[&str] = &["--compatibility", "manylinux2014", "musllinux_1_2"];
    match platform {
        Platform::MacArm64 => Facts { target: "aarch64-apple-darwin", os: "darwin", cpu: "arm64", rid: "osx-arm64", wheel: &[] },
        Platform::LinuxArm64 => Facts { target: "aarch64-unknown-linux-musl", os: "linux", cpu: "arm64", rid: "linux-arm64", wheel: STATIC },
        Platform::LinuxX64 => Facts { target: "x86_64-unknown-linux-musl", os: "linux", cpu: "x64", rid: "linux-x64", wheel: STATIC },
    }
}

#[derive(Debug, Clone, Copy)]
enum Prints {
    Document,
    Version,
}

#[derive(Debug)]
struct Manager {
    project: &'static str,
    install: (&'static str, &'static [&'static str]),
    run: (&'static str, &'static [&'static str]),
    prints: Prints,
}

enum Place<'trial> {
    Here { root: &'trial Path, path: &'trial OsStr },
    Container { name: &'trial str, host: &'trial str },
}

struct Ran {
    took: Duration,
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Debug, Deserialize)]
struct Packed {
    filename: String,
    size: u64,
    integrity: String,
}

#[derive(Debug, Clone, Serialize)]
struct Manifest {
    name: String,
    version: &'static str,
    description: String,
    os: [&'static str; 1],
    cpu: [&'static str; 1],
    files: [&'static str; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    dist: Option<Dist>,
}

#[derive(Debug, Clone, Serialize)]
struct Dist {
    tarball: String,
    integrity: String,
}

#[derive(Debug, Deserialize)]
struct Message {
    executable: Option<PathBuf>,
}

struct Trial {
    folder: TempDir,
    path: OsString,
    sizes: Vec<(String, u64, Option<u64>)>,
}

struct Made<'name> {
    kind: &'static str,
    name: &'name str,
    host: &'name str,
}

impl Drop for Made<'_> {
    fn drop(&mut self) {
        match Command::new("docker").env("DOCKER_HOST", self.host).args([self.kind, "rm", "--force", self.name]).output() {
            Ok(output) => assert!(thread::panicking() || output.status.success(), "the trial removes the {} {}", self.kind, self.name),
            Err(error) => assert!(thread::panicking(), "the trial could not start `docker` to remove the {} {}: {error}", self.kind, self.name),
        }
    }
}

struct Serving(Child);

impl Drop for Serving {
    fn drop(&mut self) {
        match self.0.kill().and_then(|()| self.0.wait()) {
            Ok(_) => (),
            Err(error) => assert!(thread::panicking(), "the trial stops its registry: {error}"),
        }
    }
}

fn command(place: &Place<'_>, folder: &str, (program, arguments): (&str, &[&str])) -> Command {
    match place {
        Place::Here { root, path } => {
            let mut command = Command::new(program);
            command.args(arguments).current_dir(root.join(folder)).env_clear().env("PATH", path).env("HOME", root.join("home")).env("TMPDIR", root.join("tmp"));
            command.envs([("UV_PYTHON_DOWNLOADS", "never"), ("DOTNET_NOLOGO", "1"), ("DOTNET_CLI_TELEMETRY_OPTOUT", "1")]);
            command.envs([("MSBUILDDISABLENODEREUSE", "1"), ("DOTNET_CLI_USE_MSBUILD_SERVER", "0"), ("UseSharedCompilation", "false")]);
            command
        }
        Place::Container { name, host } => {
            let mut command = Command::new("docker");
            command.env("DOCKER_HOST", host).args(["exec", "--workdir", &format!("/trial/{folder}"), name, program]).args(arguments);
            command
        }
    }
}

#[expect(clippy::disallowed_methods, reason = "A trial runs no tokio runtime, and an install's wall time is a measurement it reports")]
fn ran(mut command: Command) -> io::Result<Ran> {
    let started = Instant::now();
    let output = command.output()?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok(Ran { took: started.elapsed(), status: output.status, stdout: text(&output.stdout), stderr: text(&output.stderr) })
}

fn prepared(command: Command) -> io::Result<String> {
    let shown = format!("{command:?}");
    let done = ran(command)?;
    assert!(done.status.success(), "{shown} ended with {}\n{}{}", done.status, done.stdout, done.stderr);
    Ok(done.stdout)
}

fn material(file: &str) -> io::Result<String> {
    const MATERIAL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/engine_binary_arrives");
    fs_err::read_to_string(Path::new(MATERIAL).join(file)).map(|text| text.replace("{version}", VERSION))
}

fn packed(case: Platform) -> io::Result<Trial> {
    const WORKSPACE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
    const PYPI_LIMIT: u64 = 100_000_000;
    const NUGET_LIMIT: u64 = 250_000_000;
    fn decoded<T>(printed: &str) -> io::Result<T>
    where T: DeserializeOwned {
        serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(printed)).map_err(io::Error::other)
    }
    #[expect(clippy::disallowed_methods, reason = "Package managers run on the PATH the trial runs on, which no argument of a test carries")]
    let path = std::env::var_os("PATH").ok_or(io::ErrorKind::NotFound)?;
    let elsewhere = std::env::split_paths(&path).map(|folder| folder.join("zirbana"));
    let elsewhere = elsewhere.filter_map(|engine| fs_err::exists(&engine).map(|held| held.then_some(engine)).transpose()).collect::<io::Result<Vec<_>>>()?;
    assert!(elsewhere.is_empty(), "no `zirbana` on the PATH the managers run on, so each start reaches the engine it installed: {elsewhere:?}");
    let folder = tempfile::Builder::new().prefix("zirbana-trial-").tempdir_in("/tmp")?;
    let root = folder.path();
    ["home", "tmp", "packed", "wheels", "feed"].into_iter().try_for_each(|name| fs_err::create_dir_all(root.join(name)))?;
    let here = Place::Here { root, path: &path };
    let written = |file: &Path, text: &str| file.parent().map_or(Ok(()), fs_err::create_dir_all).and_then(|()| fs_err::write(file, text));
    let musl = |platform: Facts| platform.target.strip_suffix("-unknown-linux-musl").map(|arch| (arch, root.join("zig").join(platform.target)));
    PLATFORMS.into_iter().map(facts).filter_map(musl).try_for_each(|(arch, zig)| {
        let cc =
            format!("#!/bin/sh\nfor word; do shift; case \"$word\" in --target=*) ;; *) set -- \"$@\" \"$word\" ;; esac; done\nexec zig cc -target {arch}-linux-musl -fno-sanitize=undefined \"$@\"\n");
        [("cc", cc.as_str()), ("ar", "#!/bin/sh\nexec zig ar \"$@\"\n")]
            .into_iter()
            .try_for_each(|(name, text)| written(&zig.join(name), text).and_then(|()| fs_err::set_permissions(zig.join(name), Permissions::from_mode(0o755))))
    })?;
    let linked = |command: &mut Command, platform: Facts| {
        if let Some((_, zig)) = musl(platform) {
            let target = platform.target.replace('-', "_");
            command.env(format!("CARGO_TARGET_{}_LINKER", target.to_uppercase()), "rust-lld");
            command.env(format!("CC_{target}"), zig.join("cc")).env(format!("AR_{target}"), zig.join("ar"));
        }
    };
    let engine = |platform: Facts| root.join("engines").join(platform.target).join("zirbana");

    let mut cargo = Command::new(env!("CARGO"));
    cargo.args(["build", "--profile", "dist", "--package", "zirbana-cli", "--message-format", "json-render-diagnostics"]).current_dir(WORKSPACE);
    cargo.env("MACOSX_DEPLOYMENT_TARGET", "11.0");
    PLATFORMS.into_iter().map(facts).for_each(|platform| linked(cargo.args(["--target", platform.target]), platform));
    let built = prepared(cargo)?.lines().map(|line| decoded(line).map(|Message { executable }| executable)).collect::<io::Result<Vec<_>>>()?;
    PLATFORMS.into_iter().map(facts).try_for_each(|platform| {
        let found = built.iter().flatten().find(|executable| executable.components().any(|part| part.as_os_str() == platform.target));
        let found = found.ok_or_else(|| io::Error::other(format!("cargo named no engine it built for {}", platform.target)))?;
        fs_err::create_dir_all(root.join("engines").join(platform.target)).and_then(|()| fs_err::copy(found, engine(platform)).map(drop))
    })?;

    let pack = |package: &str| -> io::Result<Packed> {
        let [entry] = decoded::<[Packed; 1]>(&prepared(command(&here, package, ("npm", &["pack", "--json", "--pack-destination", "../../packed"])))?)?;
        Ok(entry)
    };
    let npm = PLATFORMS.into_iter().map(facts).map(|platform| {
        let (os, cpu) = (platform.os, platform.cpu);
        let (name, package) = (format!("@zirbana/cli-{os}-{cpu}"), format!("npm/cli-{os}-{cpu}"));
        let manifest = Manifest { name, version: VERSION, description: format!("The zirbana engine for {os} on {cpu}"), os: [os], cpu: [cpu], files: ["zirbana"], dist: None };
        written(&root.join(&package).join("package.json"), &serde_json::to_string(&manifest)?)?;
        fs_err::copy(engine(platform), root.join(&package).join("zirbana"))?;
        let entry = pack(&package)?;
        let version = Manifest { dist: Some(Dist { tarball: format!("/{}", entry.filename), integrity: entry.integrity.clone() }), ..manifest };
        let document = json!({ "name": version.name, "dist-tags": { "latest": VERSION }, "versions": { VERSION: version } });
        written(&root.join("registry").join(&version.name), &document.to_string())?;
        fs_err::copy(root.join("packed").join(&entry.filename), root.join("registry").join(&entry.filename))?;
        Ok(entry)
    });
    let npm = npm.collect::<io::Result<Vec<_>>>()?;
    let declaring = Path::new(WORKSPACE).join("packages/javascript/zirbana");
    let mut tsc = Command::new("pnpm");
    tsc.args(["exec", "tsc", "--build"]).arg(&declaring).current_dir(WORKSPACE);
    prepared(tsc)?;
    let mut manifest = decoded::<serde_json::Map<String, Value>>(&fs_err::read_to_string(declaring.join("package.json"))?)?;
    let names = PLATFORMS.into_iter().map(facts).map(|platform| (format!("@zirbana/cli-{}-{}", platform.os, platform.cpu), Value::from(VERSION)));
    manifest.insert("optionalDependencies".to_owned(), Value::Object(names.collect()));
    written(&root.join("npm/zirbana/package.json"), &Value::Object(manifest).to_string())?;
    let mut copy = Command::new("cp");
    copy.arg("-R").arg(declaring.join("dist")).arg(root.join("npm/zirbana"));
    prepared(copy)?;
    let launcher = pack("npm/zirbana")?;

    let mut maturin = Command::new("uvx");
    maturin.args(["--from", "maturin==1.16.0", "maturin", "build", "--profile", "dist", "--target", facts(case).target, "--out"]).arg(root.join("wheels"));
    maturin.args(facts(case).wheel).current_dir(Path::new(WORKSPACE).join("packages/python/zirbana")).env("UV_CACHE_DIR", root.join("uv"));
    linked(&mut maturin, facts(case));
    prepared(maturin)?;
    let wheels = fs_err::read_dir(root.join("wheels"))?.collect::<io::Result<Vec<_>>>()?;
    let [wheel] = <[_; 1]>::try_from(wheels).map_err(|wheels| io::Error::other(format!("maturin wrote {} files, where one wheel belongs", wheels.len())))?;
    let wheel = (wheel.file_name().to_str().map(str::to_owned).ok_or(io::ErrorKind::InvalidFilename)?, wheel.metadata()?.len(), Some(PYPI_LIMIT));

    let (project, dotnet) = (root.join("nuget/Zirbana"), Path::new(WORKSPACE).join("packages/dotnet/Zirbana"));
    ["Zirbana.csproj", "Engine.cs", "build/Zirbana.props"].into_iter().try_for_each(|file| written(&project.join(file), &fs_err::read_to_string(dotnet.join(file))?))?;
    PLATFORMS.into_iter().map(facts).try_for_each(|platform| {
        let native = project.join("runtimes").join(platform.rid).join("native");
        fs_err::create_dir_all(&native).and_then(|()| fs_err::copy(engine(platform), native.join("zirbana")).map(drop))
    })?;
    prepared(command(&here, "nuget/Zirbana", ("dotnet", &["pack", "--configuration", "Release", &format!("-p:Version={VERSION}"), "--output", "../../feed"])))?;
    let nupkg = format!("Zirbana.{VERSION}.nupkg");
    let nuget = (nupkg.clone(), fs_err::metadata(root.join("feed").join(nupkg))?.len(), Some(NUGET_LIMIT));

    let definition = "import { backend } from 'zirbana';\n\nexport default backend('tools');\n";
    let dependent = json!({ "private": true, "type": "module", "devDependencies": { "zirbana": format!("file:../../packed/{}", launcher.filename) } }).to_string();
    let files = [
        ("npm/backend.ts", definition.to_owned()),
        ("npm/package.json", dependent.clone()),
        ("pnpm/backend.ts", definition.to_owned()),
        ("pnpm/package.json", dependent),
        ("uv/backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n".to_owned()),
        ("uv/pyproject.toml", material("uv/pyproject.toml")?),
        ("dotnet/zirbana-trial-backend.cs", material("nuget/zirbana-trial-backend.cs")?),
        ("dotnet/nuget.config", material("nuget/nuget.config")?),
        ("dotnet-test/Trial.Tests.csproj", material("nuget/Trial.Tests.csproj")?),
        ("dotnet-test/EngineTests.cs", material("nuget/EngineTests.cs")?),
        ("dotnet-test/global.json", material("nuget/global.json")?),
        ("dotnet-test/nuget.config", material("nuget/nuget.config")?),
    ];
    written(&root.join("registry.mts"), &material("npm/registry.mts")?)?;
    files.into_iter().try_for_each(|(file, text)| written(&root.join("projects").join(file), &text))?;
    let sizes = iter::chain(npm, [launcher]).map(|Packed { filename, size, integrity: _ }| (filename, size, None)).chain([wheel, nuget]).collect();
    Ok(Trial { folder, path, sizes })
}

fn serving(place: &Place<'_>) -> io::Result<Serving> {
    let mut child = command(place, "", ("node", &["registry.mts", "registry", "projects/npm", "projects/pnpm"])).stdout(Stdio::piped()).spawn()?;
    let mut line = String::new();
    child.stdout.take().map_or(Ok(0), |stdout| BufReader::new(stdout).read_line(&mut line))?;
    let serving = Serving(child);
    assert_eq!(line.trim(), "listening", "the trial's registry");
    Ok(serving)
}

fn managed(place: &Place<'_>, label: &str, platform: Facts) -> io::Result<Vec<String>> {
    const MANAGERS: [Manager; 5] = [
        Manager { project: "npm", install: ("npm", &["install", "--ignore-scripts", "--no-audit", "--no-fund"]), run: ("npx", &["--no", "--", "zirbana", "emit"]), prints: Prints::Document },
        Manager { project: "pnpm", install: ("pnpm", &["install"]), run: ("pnpm", &["exec", "zirbana", "emit"]), prints: Prints::Document },
        Manager { project: "uv", install: ("uv", &["sync", "--no-build"]), run: ("uv", &["run", "zirbana", "emit"]), prints: Prints::Document },
        Manager { project: "dotnet", install: ("dotnet", &["build", "zirbana-trial-backend.cs"]), run: ("dotnet", &["zirbana-trial-backend.cs", "--version"]), prints: Prints::Version },
        Manager { project: "dotnet-test", install: ("dotnet", &["build"]), run: ("dotnet", &["test", "--no-build"]), prints: Prints::Version },
    ];
    const REACHED: &str = concat!(
        r#"const zirbana = require("node:module").createRequire(require("node:fs").realpathSync("node_modules/zirbana/package.json")); "#,
        r#"console.log(process.argv.slice(1).filter((name) => { try { return zirbana.resolve(`${name}/package.json`); } catch { return false; } }).join(" "));"#,
    );
    let (document, version) = (json!({ "schema": VERSION, "backend": "tools" }), format!("zirbana {VERSION}\n"));
    let (own, names) = (format!("@zirbana/cli-{}-{}\n", platform.os, platform.cpu), PLATFORMS.map(|each| format!("@zirbana/cli-{}-{}", facts(each).os, facts(each).cpu)));
    let reach = [&["-e", REACHED][..], &names.each_ref().map(String::as_str)].concat();
    let kept = |folder: &&Path| folder.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with("zirbana-trial-backend-"));
    let runfile = |built: &str| built.lines().find_map(|line| line.split_once(" -> ")).and_then(|(_, output)| Path::new(output.trim()).ancestors().find(kept).map(Path::to_path_buf));
    let mut report = io::stdout().lock();
    let mut failures = MANAGERS.iter().try_fold(Vec::new(), |mut failures, Manager { project, install, run, prints }| {
        let folder = format!("projects/{project}");
        let (installed, started) = (ran(command(place, &folder, *install))?, ran(command(place, &folder, *run)));
        if let (Place::Here { root: _, path: _ }, Some(runfile)) = (place, runfile(&installed.stdout)) {
            fs_err::remove_dir_all(runfile)?;
        }
        let started = started?;
        writeln!(report, "[{label} {project}] install {:.1} s, start {:.1} s", installed.took.as_secs_f64(), started.took.as_secs_f64())?;
        writeln!(report, "[{label} {project}] install wrote:\n{}{}", installed.stdout, installed.stderr)?;
        writeln!(report, "[{label} {project}] start wrote:\n{}{}", started.stdout, started.stderr)?;
        let printed = match prints {
            Prints::Document => match serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(&started.stdout)) {
                Ok(printed) => printed == document,
                Err(unread) => {
                    writeln!(report, "[{label} {project}] what it printed reads as no document: {unread}")?;
                    false
                }
            },
            Prints::Version => started.stdout.contains(&version),
        };
        if !(installed.status.success() && started.status.success() && printed) {
            failures.push(format!("{label} {project}: install {}, start {}, printed {:?}\n{}{}", installed.status, started.status, started.stdout, installed.stderr, started.stderr));
        }
        io::Result::Ok(failures)
    })?;
    ["npm", "pnpm"].into_iter().try_for_each(|project| {
        let reached = ran(command(place, &format!("projects/{project}"), ("node", &reach)))?;
        if reached.stdout != own {
            failures.push(format!("{label} {project}: zirbana resolves {:?}, where {own:?} alone belongs\n{}", reached.stdout, reached.stderr));
        }
        io::Result::Ok(())
    })?;
    Ok(failures)
}

fn finish(trial: Trial, failures: &[String]) -> io::Result<()> {
    let limited = |limit: Option<u64>| limit.map_or_else(|| "none published".to_owned(), |limit| format!("{limit} bytes"));
    let mut report = io::stdout().lock();
    trial.sizes.iter().try_for_each(|(file, bytes, limit)| writeln!(report, "{file}: {bytes} bytes, limit {}", limited(*limit)))?;
    let over = trial.sizes.iter().filter(|(_, bytes, limit)| limit.is_some_and(|limit| *bytes > limit)).collect::<Vec<_>>();
    assert!(failures.is_empty(), "each manager installs the engine with no install script and starts it:\n{}", failures.join("\n"));
    assert!(over.is_empty(), "each packed file under its registry's limit: {over:?}");
    trial.folder.close()
}

#[test]
fn through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_this_mac() -> io::Result<()> {
    let trial = packed(Platform::MacArm64)?;
    let here = Place::Here { root: trial.folder.path(), path: &trial.path };
    let failures = {
        let _registry = serving(&here)?;
        managed(&here, "macOS arm64", facts(Platform::MacArm64))?
    };
    finish(trial, &failures)
}

#[rstest]
#[case::arm64(Platform::LinuxArm64, "linux/arm64")]
fn through_each_package_manager_with_no_install_script_under_each_registry_size_limit_on_linux(#[case] platform: Platform, #[case] docker: &str) -> io::Result<()> {
    let (trial, tag) = (packed(platform)?, format!("zirbana-trial-linux-{}", docker.trim_start_matches("linux/")));
    let socket = tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(guested())?;
    let host = format!("unix://{}", socket.display());
    let mut image = Command::new("docker");
    image.env("DOCKER_HOST", &host).args(["build", "--quiet", "--platform", docker, "--tag", &tag, "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut building = image.spawn()?;
    building.stdin.take().map_or(Ok(()), |mut stdin| stdin.write_all(material("linux.Dockerfile")?.as_bytes()))?;
    let output = building.wait_with_output()?;
    let _image = Made { kind: "image", name: &tag, host: &host };
    assert!(output.status.success(), "docker build of {tag} ended with {}\n{}", output.status, String::from_utf8_lossy(&output.stderr));
    drop(Made { kind: "container", name: &tag, host: &host });
    let fixture = Project::Fixture { label: tag.parse().map_err(io::Error::other)?, own: None };
    let labelled = labels(&fixture).into_iter().flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")]);
    let mut start = Command::new("docker");
    start.env("DOCKER_HOST", &host).args(["run", "--detach", "--name", &tag, "--platform", docker, "--workdir", "/trial"]).args(labelled).args([&tag, "sleep", "infinity"]);
    prepared(start)?;
    let _container = Made { kind: "container", name: &tag, host: &host };
    ["registry.mts", "registry", "packed", "wheels", "feed", "projects"].into_iter().try_for_each(|folder| {
        let mut copy = Command::new("docker");
        copy.env("DOCKER_HOST", &host).args(["cp", "--quiet"]).arg(trial.folder.path().join(folder)).arg(format!("{tag}:/trial/{folder}"));
        prepared(copy).map(drop)
    })?;
    let place = Place::Container { name: &tag, host: &host };
    let failures = {
        let _registry = serving(&place)?;
        managed(&place, docker, facts(platform))?
    };
    finish(trial, &failures)
}
