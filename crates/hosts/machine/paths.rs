use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub async fn existing(&self, paths: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<BTreeSet<PathBuf>, MachineError> {
        const FIND: &str = r#"for path do test ! -e "$path" || printf '%s\0' "$path"; done"#;
        let reply = self.exec(shell(FIND, paths), &[], privilege).await?;
        Ok(self.records::<1>("existing paths", &reply)?.into_iter().map(|[path]| OsStr::from_bytes(path).into()).collect())
    }

    pub async fn remove_empty(&self, folders: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<(), MachineError> {
        const REMOVE: &str = r#"for folder do rmdir -- "$folder" 2>/dev/null || :; done"#;
        self.exec(shell(REMOVE, folders), &[], privilege).await.map(drop)
    }
}
