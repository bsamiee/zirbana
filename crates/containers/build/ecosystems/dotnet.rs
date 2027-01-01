use core::cmp::Reverse;
use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use itertools::Itertools;
use jsonc_parser::ParseOptions;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use roxmltree::{Document, Node};
use serde::Deserialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::PinnedImage;

use crate::dockerfile::Instruction;
use crate::ecosystems::recipe::{Inputs, Purpose, Reaction, Recipe, Step, Toolchain, from_build, shell};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, Evaluation, FileRole, IMAGES, Language, Project, Reading, folder, in_repository, join, json, parse, patterns, release};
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

#[derive(Clone, Copy, Default, derive_more::FromStr)]
enum RollForward {
    Disable,
    #[default]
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
#[serde(default, rename_all = "camelCase")]
struct SdkSelection {
    version: Option<Version>,
    #[serde_as(as = "DisplayFromStr")]
    roll_forward: RollForward,
}

impl SdkSelection {
    fn images(&self, root: &str, sdks: &'static [PinnedImage], framework: Option<u64>) -> Result<[&'static PinnedImage; 2], EcosystemError> {
        let path = join(root, GLOBAL);
        let range = self.version.as_ref().map(|version| Range::parse(self.roll_forward.range(version))).transpose().map_err(EcosystemError::malformed(&path))?;
        let takes_nearest = range.is_some() && matches!(self.roll_forward, RollForward::Feature | RollForward::Minor | RollForward::Major);
        let rank = |sdk: &Version| (Some(sdk.major()) == framework, takes_nearest.then(|| Reverse(sdk.clone())), sdk.clone());
        let (sdk, builder) = release(sdks, ".NET SDK", range.map(|range| (path, range)), rank)?;
        let (_, runtime) = release(&IMAGES.dotnet_runtime, ".NET", None, |runtime| runtime.major() == sdk.major())?;
        Ok([builder, runtime])
    }
}

// --- [PROJECTS]

#[derive(Deserialize)]
struct ProjectGraph {
    projects: BTreeSet<String>,
    imports: BTreeSet<String>,
    references: BTreeSet<String>,
    extensions: BTreeSet<String>,
    intermediates: BTreeSet<String>,
    aot: bool,
    framework: Option<u64>,
    installation: String,
    runs: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let above = |name: &str| Path::new(folder(path)).ancestors().find_map(|at| Some(files.get_key_value(at.join(name).to_str()?)?.0.as_str()));
    let layers = [above("Directory.Build.props"), Some(path), above("Directory.Build.targets")].into_iter().flatten();
    let documents = layers.map(|file| parse(file, files, Document::parse)).collect::<Result<Vec<_>, _>>()?;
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
    let selecting = global.map(|path| parse(path, files, |text| jsonc_parser::parse_to_serde_value::<GlobalJson>(text, &ParseOptions::default())));
    let GlobalJson { sdk } = selecting.transpose()?.unwrap_or_default();
    let root = global.map_or_default(folder).to_owned();
    let [image, _] = project.images(|| sdk.images(&root, &IMAGES.dotnet_sdk, None))?;

    let texts = files.iter().filter(|(path, _)| LANGUAGE.role(Path::new(path)).is_some()).filter_map(|(_, bytes)| str::from_utf8(bytes).ok());
    let words = texts.flat_map(|text| text.split(|mark: char| mark.is_whitespace() || "\"'<>;,".contains(mark))).filter(|word| !word.is_empty()).collect::<HashSet<_>>();
    let is_outward = words.iter().any(|word| word.contains('*') && (word.contains("..") || word.contains("$(") || word.starts_with('/')));
    let names = words.iter().filter_map(|word| word.rsplit(['/', '\\']).next()).collect::<HashSet<_>>();
    let is_read = |path: &Path| is_outward || LANGUAGE.role(path).is_some() || path.file_name().and_then(OsStr::to_str).is_some_and(|name| names.contains(name));
    let read = files.iter().filter(|(path, _)| is_read(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
    let response = project.above(folder(path), &["Directory.Build.rsp"]).next().map_or_default(in_repository);
    let (repository, entry) = (in_repository(""), in_repository(path));
    let arguments = ["sh", include_str!("project-graph.ps1"), &repository, &entry, &response].map(str::to_owned);
    let command = shell(SCRIPT).into_iter().chain(arguments).chain(global_properties(&project)).collect();
    let (secrets, packages, subject) = (secrets(variables).collect(), &packages.builder, ecosystem.subject(*purpose));
    let evaluation = Evaluation { image, files: read, folder: in_repository(&root), command, secrets, packages, subject };
    let project = Project { root, ..project };
    Ok(Reading::Evaluation(evaluation, Box::new(move |printed: &[u8]| recipe(&project, &sdk, image, printed))))
}

fn global_properties(project: &Project<'_>) -> Vec<String> {
    const DISABLED: [&str; 7] = ["SelfContained", "PublishAot", "PublishTrimmed", "PublishSingleFile", "PublishReadyToRun", "RunAOTCompilation", "CompressionEnabled"];
    match (project.command(), project.purpose) {
        (Some(_), _) => Vec::new(),
        (None, Purpose::Release) => ["SelfContained=true", "Configuration=Release"].map(str::to_owned).into(),
        (None, Purpose::Development(_)) => iter::once("Configuration=Debug".to_owned()).chain(DISABLED.map(|property| format!("{property}=false"))).collect(),
    }
}

// --- [RECIPE]

fn recipe(project: &Project<'_>, sdk: &SdkSelection, evaluator: &PinnedImage, printed: &[u8]) -> Result<Recipe, EcosystemError> {
    const DOWNLOADS: &str = "/root/.local/share/NuGet";
    const OUTPUT: &str = "/out";
    let graph = json::<ProjectGraph>(printed).map_err(EcosystemError::malformed(format!("MSBuild's evaluation of `{}`", project.path)))?;
    let ProjectGraph { projects, imports, references, extensions, intermediates, aot, framework, installation, runs } = graph;
    let files = project.files;
    let folders = projects.iter().map(|path| folder(path)).collect::<BTreeSet<_>>();
    let configuration = folders.iter().flat_map(|source| project.above(source, &CONFIGURATION)).map(str::to_owned);
    let settings = configuration.chain(imports.into_iter().filter(|path| files.contains_key(path))).collect::<BTreeSet<_>>();
    let is_linked = |path: &String| files.contains_key(path) && !settings.contains(path) && !folders.iter().any(|source| Path::new(path).starts_with(source));
    let sources = folders.iter().map(|source| (*source).to_owned()).chain(references.into_iter().filter(is_linked)).collect();
    let omitted = files.keys().map(String::as_str).filter(|path| {
        let path = Path::new(path);
        path.extension() == Some(OsStr::new("nupkg")) || path.ends_with("Properties/launchSettings.json") || extensions.iter().any(|at| path.starts_with(at))
    });
    let (dependencies, sources) = (Inputs { paths: &settings | &projects, .. }, project.sources(&sources, omitted)?);

    let images @ [builder, _] = project.images(|| sdk.images(&project.root, if aot { &IMAGES.dotnet_sdk_aot } else { &IMAGES.dotnet_sdk }, framework))?;
    let toolchain = Toolchain::new(project, images, None, &[DOWNLOADS])?;

    let (member, folder) = (project.quoted()?, in_repository(folder(&project.path)));
    let host = (runs || builder != evaluator).then_some(installation);
    let (self_contained, developing): (_, &[_]) = match host {
        Some(_) => ("", &["IsImplicitlyTriggeredBuild"]),
        None => (" -p:SelfContained=true", &["IsImplicitlyTriggeredBuild", "SelfContained"]),
    };
    let options = global_properties(project).iter().format_with("", |property, write| write(&format_args!(" -p:{property}"))).to_string();
    let released = format!(" -a $TARGETARCH{options}");
    let publish = |options: &str| shell(&format!("dotnet publish {member} --no-restore -o {OUTPUT}{options}"));
    let copied = |built: &str| Some(vec![from_build(built, &folder)]);
    let restored = |restore: &str, properties: &[&'static str], instructions: Vec<Instruction>| {
        let scratch = format!("{DOWNLOADS}/scratch");
        Recipe {
            setup: vec![Instruction::environment(properties.iter().map(|&name| (name, "true")).chain([("NUGET_SCRATCH", scratch.as_str())]))],
            dependencies: Step { inputs: dependencies, instructions: vec![toolchain.run(&format!("dotnet restore {member} --locked-mode{restore}"))] },
            build: Step { inputs: sources, instructions },
            toolchain: toolchain.clone(),
            ..
        }
    };
    Ok(match (project.command(), project.purpose) {
        (Some(command), _) => Recipe { files: copied(&folder), ..restored(&released, &[], toolchain.build(&command)) },
        (None, Purpose::Release) => Recipe { native: !aot, output: Some(OUTPUT), files: copied(OUTPUT), ..restored(&released, &[], toolchain.build(&publish(&released))) },
        (None, Purpose::Development(Reaction::Restart)) => {
            let compiled = intermediates.iter().map(|at| (in_repository(at), None));
            let shared = host.iter().flat_map(|host| {
                let installed = Instruction::copy_parts(Some(&builder.reference.whole()), host, ["host", "shared"], host);
                [installed, Instruction::environment([("DOTNET_ROOT", host.as_str())])]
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
