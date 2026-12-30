use core::num::NonZero;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer};

use crate::limactl::{Lima, LimaError};
use crate::template::whole_mebibytes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub name: String,
    pub size: u64,
    #[serde(rename = "dir")]
    pub directory: PathBuf,
    pub mount_point: PathBuf,
    #[serde(deserialize_with = "attached")]
    pub instance: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lima {
    pub async fn disks(&self) -> Result<Vec<Disk>, LimaError> { self.lines(&["disk", "list", "--json"]).await }

    pub async fn ensure_disk(&self, name: &str, size: NonZero<u64>) -> Result<(), LimaError> {
        let size = whole_mebibytes(size);
        let action = match self.disks().await?.iter().find(|disk| disk.name == name) {
            None => "create",
            Some(disk) if disk.size == size => return Ok(()),
            Some(_) => "resize",
        };
        self.run(&["disk", action, name, "--size", &size.to_string()], &[]).await.map(drop)
    }

    pub async fn remove_disk(&self, name: &str) -> Result<(), LimaError> {
        let deleted = self.run(&["disk", "delete", name], &[]).await;
        match (self.disks().await?.into_iter().find(|disk| disk.name == name), deleted) {
            (None, _) => Ok(()),
            (Some(Disk { instance: None, .. }), Err(refused)) => Err(refused),
            (Some(_), _) => Err(LimaError::DiskInUse { disk: name.to_owned() }),
        }
    }
}

fn attached<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> { String::deserialize(deserializer).map(|instance| (!instance.is_empty()).then_some(instance)) }
