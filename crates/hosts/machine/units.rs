use core::iter;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use itertools::Itertools;

use crate::commands::{Privilege, shell};
use crate::files::Content;
use crate::{Machine, MachineError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SHOW: &str = r#"
    show() {
        for pause in 1 2; do
            if reply=$(systemctl show "$@" 2>/dev/null); then printf '%s\n' "$reply"; return; fi
            sleep "$pause"
        done
        systemctl show "$@"
    }"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Unit {
    pub(crate) name: String,
    pub(crate) settings: String,
    pub(crate) targets: &'static [&'static str],
}

impl Unit {
    const FOLDER: &str = "/etc/systemd/system";

    pub(crate) fn path(&self) -> PathBuf { Path::new(Self::FOLDER).join(&self.name) }

    pub(crate) fn content(&self) -> Content {
        let text = format!("{}\n[Install]\nWantedBy={}\n", self.settings, self.targets.iter().format(" "));
        Content::file(text.into_bytes(), 0o644)
    }

    fn links(&self) -> impl Iterator<Item = PathBuf> { self.targets.iter().map(|target| Path::new(Self::FOLDER).join(format!("{target}.wants")).join(&self.name)) }

    fn placements(&self) -> impl Iterator<Item = (PathBuf, Content)> { iter::once((self.path(), self.content())).chain(self.links().map(|path| (path, Content::Link(self.path())))) }

    fn is_loaded(&self, [state, fragment, overrides, needs_reload]: &[String; 4]) -> bool {
        let is_general = |file: &str| Path::new(file).parent().and_then(Path::file_stem) == Path::new(&self.name).extension();
        state == "loaded" && Path::new(fragment) == self.path() && needs_reload == "no" && overrides.split_ascii_whitespace().all(is_general)
    }
}

#[derive(Debug)]
pub(crate) struct Units(pub(crate) Vec<Unit>);

impl Units {
    pub(crate) async fn are_installed(&self, machine: &Machine) -> Result<bool, MachineError> {
        let desired = self.0.iter().flat_map(Unit::placements).collect::<Vec<_>>();
        let nodes = machine.observe::<[u8; 32]>(desired.iter().map(|(path, _)| path.as_path()), Privilege::Root).await?;
        Ok(desired.iter().all(|(path, content)| nodes.get(path).is_some_and(|node| node.matches(content))) && self.are_loaded(machine).await?)
    }

    pub(crate) async fn install(&self, machine: &Machine) -> Result<(), MachineError> {
        let changed = machine.place(self.0.iter().flat_map(Unit::placements), Privilege::Root).await?;
        if changed.is_empty() && self.are_loaded(machine).await? {
            return Ok(());
        }
        reload(machine).await?;
        self.are_loaded(machine).await?.ok_or_else(|| machine.failed(format!("load {} as installed", self.names().format(", ")), None))
    }

    pub(crate) async fn start(&self, machine: &Machine) -> Result<(), MachineError> { machine.exec(iter::chain(["systemctl", "start", "--"], self.names()), &[], Privilege::Root).await.map(drop) }

    pub(crate) async fn disable(&self, machine: &Machine) -> Result<(), MachineError> {
        machine.place(self.0.iter().flat_map(Unit::links).map(|link| (link, Content::Absent)), Privilege::Root).await?;
        reload(machine).await
    }

    pub(crate) async fn remove(&self, machine: &Machine) -> Result<(), MachineError> {
        let states = machine.show_units(["ActiveState"], self.names()).await?;
        match iter::zip(self.names(), &states).filter(|(_, [state])| !matches!(state.as_str(), "inactive" | "failed")).map(|(name, _)| name).collect::<Vec<_>>().as_slice() {
            [] => (),
            active => drop(machine.exec(["systemctl", "stop", "--"].iter().chain(active), &[], Privilege::Root).await?),
        }
        machine.place(self.0.iter().flat_map(Unit::links).chain(self.0.iter().map(Unit::path)).map(|path| (path, Content::Absent)), Privilege::Root).await?;
        reload(machine).await
    }

    fn names(&self) -> impl Iterator<Item = &str> { self.0.iter().map(|unit| unit.name.as_str()) }

    async fn are_loaded(&self, machine: &Machine) -> Result<bool, MachineError> {
        let loaded = machine.show_units(["LoadState", "FragmentPath", "DropInPaths", "NeedDaemonReload"], self.names()).await?;
        Ok(loaded.len() == self.0.len() && iter::zip(&self.0, &loaded).all(|(unit, properties)| unit.is_loaded(properties)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub(crate) async fn show_units<'words, const N: usize>(&self, properties: [&'words str; N], units: impl IntoIterator<Item = &'words str>) -> Result<Vec<[String; N]>, MachineError> {
        let selection = properties.into_iter().flat_map(|property| ["--property", property]);
        let reply = self.exec(shell(&format!("{SHOW}\nshow \"$@\""), selection.chain(["--"]).chain(units)), &[], Privilege::Root).await?;
        let reply = str::from_utf8(&reply).map_err(|source| self.malformed("properties of systemd units", Some(source.into())))?;
        let states = reply.split("\n\n").map(|unit| {
            let values = unit.lines().filter_map(|line| line.split_once('=')).collect::<BTreeMap<_, _>>();
            properties.map(|property| values.get(property).copied().unwrap_or_default().to_owned())
        });
        Ok(states.collect())
    }
}

async fn reload(machine: &Machine) -> Result<(), MachineError> { machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await.map(drop) }
