use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use jsonc_parser::ParseOptions;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use roxmltree::{Document, Node};
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::ecosystems::recipe::{Inputs, Purpose, Reaction, Recipe, Step, Toolchain, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, Evaluation, FileRole, IMAGES, Language, Project, Reading, decode, folder, in_repository, join, patterns, release, text};
use crate::variables::secrets;

// --- [VALUES] --------------------------------------------------------------------------

const GLOBAL: &str = "global.json";
const CONFIGURATION: [&str; 5] = [GLOBAL, "Directory.Build.rsp", "VERSION", ".version", "version.txt"];

pub(super) static LANGUAGE: Language = Language {
    projects: &["csproj", "fsproj", "vbproj"],
    roles: LazyLock::new(|| {
        let dependencies = vec![GLOBAL, "{nuget,packages}.config", "packages{.lock,.*.lock}.json", "*.{*proj,nupkg,props,sln,slnx,targets}"];
        patterns([(FileRole::Dependency, dependencies), (FileRole::Configuration, iter::chain(CONFIGURATION, ["*.{config,projitems,xml}"]).collect())])
    }),
    runnable,
    read,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SDK]

#[derive(Clone, Copy, derive_more::FromStr)]
enum RollForward {
    Disable,
    Patch,
    Feature,
    Minor,
    Major,
    LatestPatch,
    LatestFeature,
    LatestMinor,
    LatestMajor,
}

impl RollForward {
    fn range(self, version: &Version) -> String {
        let (major, minor, band) = (version.major(), version.minor(), version.patch() / 100);
        let limit = match self {
            Self::Disable => format!("<={version}"),
            Self::Patch | Self::LatestPatch => format!("<{major}.{minor}.{}", (band + 1) * 100),
            Self::Feature | Self::LatestFeature => format!("<{major}.{}.0", minor + 1),
            Self::Minor | Self::LatestMinor => format!("<{}.0.0", major + 1),
            Self::Major | Self::LatestMajor => String::new(),
        };
        format!(">={version} {limit}")
    }
}

#[derive(Default, Deserialize)]
struct GlobalJson {
    #[serde(default)]
    sdk: SdkSelection,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SdkSelection {
    version: Option<Version>,
    #[serde_as(as = "Option<DisplayFromStr>")]
    roll_forward: Option<RollForward>,
}

impl SdkSelection {
    fn images(&self, root: &str, sdks: &'static [PinnedImage], framework: Option<u64>) -> Result<[&'static PinnedImage; 2], EcosystemError> {
        let path = join(root, GLOBAL);
        let roll = self.roll_forward.unwrap_or(RollForward::Patch);
        let range = self.version.as_ref().map(|version| Range::parse(roll.range(version))).transpose().map_err(EcosystemError::malformed(&path))?;
        let takes_nearest = range.is_some() && matches!(roll, RollForward::Feature | RollForward::Minor | RollForward::Major);
        let rank = |sdk: &Version| (Some(sdk.major()) == framework, takes_nearest.then(|| Reverse(sdk.clone())), sdk.clone());
        let (sdk, builder) = release(sdks, ".NET SDK", range.map(|range| (path, range)), rank)?;
        let (_, runtime) = release(&IMAGES.dotnet_runtime, ".NET", None, |runtime| runtime.major() == sdk.major())?;
        Ok([builder, runtime])
    }
}

// --- [PROJECT_GRAPH]

#[derive(Deserialize)]
struct ProjectGraph {
    projects: BTreeSet<String>,
    imports: BTreeSet<String>,
    references: BTreeSet<String>,
    extensions: BTreeSet<String>,
    intermediates: BTreeSet<String>,
    aot: bool,
    runtime: Runtime,
}

#[derive(Deserialize)]
struct Runtime {
    folder: String,
    framework: Option<u64>,
    supported: bool,
}

struct EntryProject<'files> {
    project: Project<'files>,
    sdk: SdkSelection,
    evaluator: &'files PinnedImage,
}

impl EntryProject<'_> {
    fn global_properties(&self) -> &'static [&'static str] {
        match (self.project.command(), self.project.purpose) {
            (Some(_), _) => &[],
            (None, Purpose::Release) => &["SelfContained=true", "Configuration=Release"],
            (None, Purpose::Development(_)) => &[
                "SelfContained=false",
                "Configuration=Debug",
                "PublishAot=false",
                "PublishTrimmed=false",
                "PublishSingleFile=false",
                "PublishReadyToRun=false",
                "RunAOTCompilation=false",
                "CompressionEnabled=false",
            ],
        }
    }

    fn inputs(&self, ProjectGraph { projects, imports, references, extensions, .. }: &ProjectGraph) -> Result<[Inputs; 2], EcosystemError> {
        let files = self.project.files;
        let folders = projects.iter().map(|path| folder(path)).collect::<BTreeSet<_>>();
        let configuration = folders.iter().flat_map(|source| self.project.above(source, &CONFIGURATION)).map(str::to_owned);
        let settings = configuration.chain(imports.iter().filter(|path| files.contains_key(*path)).cloned()).collect::<BTreeSet<_>>();
        let is_outside = |path: &&String| !folders.iter().any(|source| Path::new(path).starts_with(source));
        let linked = references.iter().filter(|path| files.contains_key(*path) && !settings.contains(*path)).filter(is_outside).cloned();
        let sources = folders.iter().map(|source| (*source).to_owned()).chain(linked).collect();
        let omitted = files.keys().map(String::as_str).filter(|path| {
            let path = Path::new(path);
            path.extension() == Some(OsStr::new("nupkg")) || path.ends_with("Properties/launchSettings.json") || extensions.iter().any(|at| path.starts_with(at))
        });
        Ok([Inputs { paths: settings.iter().chain(projects).cloned().collect(), .. }, self.project.sources(&sources, omitted)?])
    }

    fn recipe(&self, printed: &[u8]) -> Result<Recipe, EcosystemError> {
        const DOWNLOADS: &str = "/root/.local/share/NuGet";
        const OUTPUT: &str = "/out";
        let Self { project, sdk, evaluator } = self;
        let graph = decode::<ProjectGraph>(&format!("MSBuild's evaluation of `{}`", project.path), printed)?;
        let [dependencies, sources] = self.inputs(&graph)?;
        let ProjectGraph { intermediates, aot, runtime, .. } = graph;
        let images @ [builder, _] = project.images(|| sdk.images(&project.root, if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk }, runtime.framework))?;
        let toolchain = Toolchain::new(project, images, None, &[DOWNLOADS])?;

        let (member, folder) = (project.quoted()?, in_repository(folder(&project.path)));
        let host = (runtime.supported || builder != *evaluator).then_some(runtime.folder);
        let (self_contained, developing): (_, &[_]) = match host {
            Some(_) => ("", &["IsImplicitlyTriggeredBuild"]),
            None => (" -p:SelfContained=true", &["IsImplicitlyTriggeredBuild", "SelfContained"]),
        };
        let options = self.global_properties().iter().flat_map(|&property| [" -p:", property]).collect::<String>();
        let released = format!(" -a $TARGETARCH{options}");
        let publish = |options: &str| Command::Shell(format!("dotnet publish {member} --no-restore -o {OUTPUT}{options}"));
        let copied = |built: &str| Some(vec![from_build(built, &folder)]);
        let restored = |restore: &str, properties: &[&'static str], instructions: Vec<Instruction>| {
            let properties = properties.iter().map(|&name| (name, "true".to_owned())).chain([("NUGET_SCRATCH", format!("{DOWNLOADS}/scratch"))]);
            Recipe {
                setup: vec![Instruction::environment(properties)],
                dependencies: Step { inputs: dependencies, instructions: vec![toolchain.run(format!("dotnet restore {member} --locked-mode{restore}"))] },
                build: Step { inputs: sources, instructions },
                toolchain: toolchain.clone(),
                ..
            }
        };
        Ok(match (project.command(), project.purpose) {
            (Some(command), _) => Recipe { files: copied(&folder), ..restored(&released, &[], toolchain.build(command)) },
            (None, Purpose::Release) => Recipe { native: !aot, output: Some(OUTPUT), files: copied(OUTPUT), ..restored(&released, &[], toolchain.build(publish(&released))) },
            (None, Purpose::Development(Reaction::Restart)) => {
                let compiled = intermediates.iter().map(|at| (in_repository(at), None));
                let shared = host.iter().flat_map(|host| {
                    let files = Selection::Parts { root: host.clone(), paths: ["host", "shared"].map(str::to_owned).into() };
                    let installed = FileCopy { from: Some(builder.reference.whole()), files, to: host.clone() };
                    [Instruction::Copy(installed), Instruction::environment([("DOTNET_ROOT", host.as_str())])]
                });
                let instructions = toolchain.compile(publish(&format!("{options}{self_contained}")), compiled, "");
                Recipe { environment: shared.collect(), output: Some(OUTPUT), files: copied(OUTPUT), ..restored(self_contained, developing, instructions) }
            }
            (None, Purpose::Development(Reaction::Reload)) => {
                let watcher = [
                    ("ASPNETCORE_ENVIRONMENT", "Development"),
                    ("DOTNET_USE_POLLING_FILE_WATCHER", "false"),
                    ("DOTNET_WATCH_RESTART_ON_RUDE_EDIT", "true"),
                    ("DOTNET_WATCH_SUPPRESS_BROWSER_REFRESH", "true"),
                ];
                Recipe { environment: vec![Instruction::environment(watcher)], ..restored(self_contained, developing, Vec::new()) }
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let above = |name: &str| Path::new(folder(path)).ancestors().find_map(|at| Some(files.get_key_value(at.join(name).to_str()?)?.0.as_str()));
    let layers = [above("Directory.Build.props"), Some(path), above("Directory.Build.targets")].into_iter().flatten();
    let documents = layers.map(|file| Document::parse(text(file, files)?).map_err(EcosystemError::malformed(file)));
    let documents = documents.collect::<Result<Vec<_>, EcosystemError>>()?;
    let roots = || documents.iter().map(Document::root_element);
    let is_applied = |node: &Node<'_, '_>, name: &str| node.has_tag_name(name) && !node.has_attribute("Condition");
    let property = |name: &str| {
        let groups = roots().flat_map(|root| root.children()).filter(|group| is_applied(group, "PropertyGroup"));
        groups.flat_map(|group| group.children()).rfind(|value| is_applied(value, name)).map(|value| value.text().unwrap_or_default().trim())
    };
    let sdks = roots().flat_map(|root| root.attribute("Sdk").into_iter().chain(root.children().filter(|child| child.has_tag_name("Sdk")).filter_map(|sdk| sdk.attribute("Name"))));
    let launch = property("OutputType").map_or_else(
        || sdks.flat_map(|names| names.split(';')).filter_map(|sdk| sdk.trim().split('/').next()).any(|name| matches!(name, "Microsoft.NET.Sdk.Web" | "Microsoft.NET.Sdk.Worker")),
        |kind| kind.eq_ignore_ascii_case("Exe") || kind.eq_ignore_ascii_case("WinExe"),
    );
    let tests = property("IsTestProject").is_some_and(|value| value.eq_ignore_ascii_case("true"));
    let name = Path::new(path).file_stem().and_then(OsStr::to_str).unwrap_or_default();
    let program = property("AssemblyName").map(|assembly| assembly.replace("$(MSBuildProjectName)", name)).filter(|assembly| assembly != name);
    let is_runnable = launch && !tests && program.as_ref().is_none_or(|assembly| !assembly.is_empty() && !assembly.contains("$("));
    let application = Application { project: name.to_owned(), ecosystem: Ecosystem::Dotnet { project: PathBuf::from(path) }, .. };
    Ok(is_runnable.then(|| (application, program.map(|program| NEVec::new(format!("./{program}"))))))
}

// --- [EVALUATION]

fn is_expanded(files: &BTreeMap<String, Vec<u8>>) -> impl Fn(&Path) -> bool {
    let texts = files.iter().filter(|(path, _)| LANGUAGE.role(Path::new(path)).is_some()).filter_map(|(_, bytes)| str::from_utf8(bytes).ok());
    let words = texts.flat_map(|text| text.split(|mark: char| mark.is_whitespace() || "\"'<>;,".contains(mark))).filter(|word| !word.is_empty()).collect::<HashSet<_>>();
    let is_outward = words.iter().any(|word| word.contains('*') && (word.contains("..") || word.contains("$(") || word.starts_with('/')));
    let names = words.iter().filter_map(|word| word.rsplit(['/', '\\']).next()).collect::<HashSet<_>>();
    move |path| is_outward || path.file_name().and_then(OsStr::to_str).is_some_and(|name| names.contains(name))
}

fn read(project: Project<'_>) -> Result<Reading<'_>, EcosystemError> {
    const SCRIPT: &str = r#"export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 POWERSHELL_TELEMETRY_OPTOUT=1
export DOTNET_HOST_PATH=$(command -v dotnet)
sdk=$(dirname "$(readlink -f "$DOTNET_HOST_PATH")")/sdk/$(dotnet --version)
export MSBUILD_EXE_PATH="$sdk/MSBuild.dll" MSBuildSDKsPath="$sdk/Sdks"
script=$1
shift
pwsh -NoProfile -CommandWithArgs "$script" "$sdk" "$@""#;
    let Project { application: Application { ecosystem, packages, variables, .. }, path, files, purpose, .. } = &project;
    files.contains_key(path).ok_or_else(|| project.unlisted())?;
    let global = project.above(path, &[GLOBAL]).next();
    let selecting = global.map(|path| jsonc_parser::parse_to_serde_value::<GlobalJson>(text(path, files)?, &ParseOptions::default()).map_err(EcosystemError::malformed(path)));
    let GlobalJson { sdk } = selecting.transpose()?.unwrap_or_default();
    let root = global.map_or_default(folder).to_owned();
    let [image, _] = project.images(|| sdk.images(&root, &IMAGES.dotnet_sdk, None))?;

    let is_expanded = is_expanded(files);
    let is_read = |path: &Path| LANGUAGE.role(path).is_some() || is_expanded(path);
    let read = files.iter().filter(|(path, _)| is_read(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
    let response = project.above(folder(path), &["Directory.Build.rsp"]).next().map_or_default(in_repository);
    let arguments = [include_str!("project-graph.ps1"), &in_repository(""), &in_repository(path), &response].map(str::to_owned);
    let subject = Some(ecosystem.subject(*purpose));
    let entry = EntryProject { project: Project { root, ..project }, sdk, evaluator: image };
    let command = ["sh", "-ec", SCRIPT, "sh"].map(str::to_owned).into_iter().chain(arguments).chain(entry.global_properties().iter().map(|&property| property.to_owned())).collect();
    let evaluation = Evaluation { image, files: read, folder: in_repository(&entry.project.root), command, secrets: secrets(variables).collect(), packages: &packages.builder, subject };
    Ok(Reading::Evaluation(evaluation, Box::new(move |printed: &[u8]| entry.recipe(printed))))
}
