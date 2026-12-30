use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use heck::ToUpperCamelCase;
use tokio::process::Command;
use zirbana::project::Version;
use zirbana_filesystem::{existing, replace};

use super::{Installer, Runtime};
use crate::DeploymentError;
use crate::definition::starter::{Parts, Starter, Syntax};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct CSharp;

impl CSharp {
    fn dotnet(&self, verb: &str) -> Command {
        let mut dotnet = Command::new(self.program());
        dotnet.env("DOTNET_NOLOGO", "1").args([verb, "--property:PublishAot=false"]);
        dotnet
    }

    fn exclude_from(&self, project: PathBuf) -> io::Result<Option<PathBuf>> {
        const END: &str = "</Project>";
        let (file, text) = (self.file(), fs_err::read_to_string(&project)?);
        let Some((body, rest)) = text.rsplit_once(END).filter(|_| !text.contains(file)) else { return Ok(None) };
        let line = body.strip_suffix("\r\n").map_or("\n", |_| "\r\n");
        let excluded = format!("{body}  <ItemGroup>{line}    <Compile Remove=\"{file}\" />{line}  </ItemGroup>{line}{END}{rest}");
        replace(&project, None, excluded.as_bytes()).map(|()| Some(project))
    }
}

impl Runtime for CSharp {
    fn file(&self) -> &'static str { "backend.cs" }

    fn program(&self) -> &'static str { "dotnet" }

    fn sdk_variable(&self) -> &'static str { "RestoreAdditionalProjectSources" }

    fn evaluator(&self, output: &Path) -> Command {
        let mut run = self.dotnet("run");
        run.args(["--no-launch-profile", "--property:DeterministicSourcePaths=false", "--file", self.file(), "--"]).arg(output);
        run
    }

    fn starter(&self, starter: &Starter, folder: &Path) -> String {
        let syntax = Syntax { name: str::to_upper_camel_case, declared: ("[", "]"), options: ("", ": ", ""), web: ("new() { [\"web\"] = new() { ", " } }"), field: ("", " = ") };
        let Parts { server, backend, declared, .. } = syntax.parts(starter);
        let server = server.map_or_default(|server| format!("var server = {server};\n\n"));
        let is_central = folder.ancestors().any(|folder| !matches!(existing(fs_err::metadata(folder.join("Directory.Packages.props"))), Ok(None)));
        let central = if is_central { "#:property ManagePackageVersionsCentrally=false\n" } else { "" };
        format!(
            "#:package Zirbana.Definition@{version}
{central}
using Zirbana.Definition;
using static Zirbana.Definition.Builders;

{server}return Backend({backend},
[
{declared}]).Write(args);
",
            version = Version::VERSION
        )
    }

    fn exclude(&self, folder: &Path) -> io::Result<BTreeSet<PathBuf>> {
        let paths = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<Vec<_>>>()?;
        let projects = paths.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "csproj"));
        projects.filter_map(|project| self.exclude_from(project).transpose()).collect()
    }

    fn installer(&self, _: &Path) -> Result<Option<Installer>, DeploymentError> {
        let mut command = self.dotnet("restore");
        command.arg(self.file());
        Ok(Some(Installer { command, .. }))
    }

    fn build_lock(&self, project: &Path) -> Option<PathBuf> { Some(project.to_owned()) }
}
