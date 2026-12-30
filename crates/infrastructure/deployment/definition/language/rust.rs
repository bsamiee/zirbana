use core::iter;
use std::collections::BTreeSet;
use std::env;
use std::path::Path;

use itertools::Itertools;
use tokio::process::Command;
use zirbana::project::Version;

use super::{Installer, Runtime};
use crate::DeploymentError;
use crate::definition::starter::{Call, Starter, Term, quoted};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Rust;

impl Rust {
    fn cargo(&self) -> Command {
        let mut cargo = Command::new(self.program());
        cargo.envs([
            ("RUSTUP_TOOLCHAIN", env!("RUST_TOOLCHAIN")),
            ("CARGO_RESOLVER_LOCKFILE_PATH", ".zirbana/Cargo.lock"),
            ("CARGO_BUILD_BUILD_DIR", "{cargo-cache-home}/build/{workspace-path-hash}"),
        ]);
        let declarations = env::var_os(self.sdk_variable()).map(|folder| setting("patch.crates-io.zirbana-declarations.path", Path::new(&folder)));
        cargo.arg("-Zscript").args(setting("build.target", Path::new("host-tuple"))).args(declarations.into_iter().flatten());
        cargo
    }
}

impl Runtime for Rust {
    fn file(&self) -> &'static str { "backend.rs" }

    fn program(&self) -> &'static str { "cargo" }

    fn sdk_variable(&self) -> &'static str { "ZIRBANA_DEFINITION_CRATE" }

    fn evaluator(&self, output: &Path) -> Command {
        let mut script = self.cargo();
        script.env_remove("CARGO_TARGET_DIR").args(setting("build.target-dir", &output.join("target"))).arg(self.file()).arg(output);
        script
    }

    fn starter(&self, starter: &Starter, _: &Path) -> String {
        let (apps, server, environment) = (starter.apps(), starter.server(), starter.environment());
        let process = apps.iter().any(|app| !app.options.is_empty()).then_some("Process");
        let imports = iter::chain(&apps, &server).chain(&environment).flat_map(Call::builders).chain(["Backend", "backend", "local"]).chain(process).collect::<BTreeSet<_>>();
        let server = server.iter().format_with("", |server, out| out(&format_args!("    let server = {};\n\n", expression(server))));
        let apps = apps.iter().format_with("", |app, out| out(&format_args!("            {},\n", expression(app))));
        let environments = environment.iter().format_with("", |environment, out| out(&format_args!("\n        .environments({})", expression(environment))));
        format!(
            r#"---
[package]
edition = "2024"

[dependencies]
zirbana-declarations = "{version}"
---

use zirbana_declarations::{{{imports}}};

fn main() -> Backend {{
{server}    backend({backend:?})
        .apps([
{apps}        ]){environments}
        .local(local())
}}
"#,
            version = Version::VERSION,
            imports = imports.into_iter().format(", "),
            backend = starter.backend.as_ref()
        )
    }

    fn installer(&self, _: &Path) -> Result<Option<Installer>, DeploymentError> {
        let mut command = self.cargo();
        command.args(["build", "--manifest-path", self.file()]);
        Ok(Some(Installer { command, .. }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn setting(key: &str, value: &Path) -> [String; 2] { ["--config".to_owned(), format!("{key}={}", quoted(value.display().to_string()))] }

// --- [DECLARATIONS]

fn expression(Call { builder, keys, declared, options }: &Call) -> String {
    let (entrances, stated) = match *builder {
        "ingress" => (declared.as_slice(), [].as_slice()),
        _ => ([].as_slice(), declared.as_slice()),
    };
    let (required, options): (Vec<_>, Vec<_>) = options.iter().partition(|&&(name, _)| (*builder, name) == ("ssh", "host"));
    let arguments = iter::chain(keys, entrances).chain(required.into_iter().map(|(_, option)| option));
    let stated = stated.iter().format_with("", |declared, out| match declared {
        Term::Call(call) => out(&format_args!(".{}({})", call.builder, expression(call))),
        machine => out(&format_args!(".machines({})", term(machine))),
    });
    let options = options.into_iter().format_with("", |(name, option), out| match option {
        Term::Web(_) => out(&format_args!(".{name}(\"web\", Process::new(){})", term(option))),
        option => out(&format_args!(".{name}({})", term(option))),
    });
    format!("{builder}({}){stated}{options}", arguments.map(term).format(", "))
}

fn term(value: &Term) -> String {
    match value {
        Term::Text(text) => format!("{text:?}"),
        Term::Number(number) => number.to_string(),
        Term::Words(words) => match words.as_slice() {
            [word] => format!("{word:?}"),
            words => format!("{words:?}"),
        },
        Term::Server => "&server".to_owned(),
        Term::Web(fields) => fields.iter().format_with("", |(name, field), out| out(&format_args!(".{name}({})", term(field)))).to_string(),
        Term::Call(call) => expression(call),
    }
}
