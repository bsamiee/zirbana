use core::iter;
use core::time::Duration;
use std::io;

use jiff::Timestamp;
use tokio::process::Command;
use zirbana::daemon::HostDuty;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Archive;
use zirbana_backup_tests::ArchiveStore;
use zirbana_deployment::continuity::recovery::Restore;
use zirbana_deployment::continuity::{Backups, CreatedArchives};
use zirbana_deployment::state::work::continuity::Restoration;
use zirbana_object_storage::servers::Engine;

use super::Deployment;
use crate::support::Invocation;
use crate::support::checkout::Workspace;
use crate::support::machines::Machine;
use crate::support::stores::{REMOVER, WRITER};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const RECEIPT_RESOLUTION: Duration = Duration::from_secs(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn in_an_hour() -> String { (Timestamp::now() + Duration::from_hours(1)).to_string() }

impl Workspace {
    pub(crate) async fn back_up(&self, data: &[&str]) -> Outcome<Vec<Archive>> { Ok(self.answer::<CreatedArchives>(&[&["backup", "create", "production"][..], data].concat()).await?.archives) }

    pub(crate) async fn backups(&self) -> Outcome<Backups> { self.answer(&["backup", "list", "production"]).await }

    pub(crate) async fn archives(&self) -> Outcome<Vec<Archive>> { Ok(self.backups().await?.archives().cloned().collect()) }

    pub(crate) fn restore(&self, data: &[&str]) -> Command { self.engine(&[&["backup", "restore", "production", "--apply", "--keep-until", &in_an_hour()][..], data].concat()) }

    pub(crate) async fn review_restore(&self, data: &[&str]) -> Outcome<Box<Restoration>> {
        let mut review = self.engine(&[&["backup", "restore", "production", "--keep-until", &in_an_hour()][..], data].concat());
        match review.arg("--out").arg(self.path("plan.json")).recorded().await? {
            Restore::Data(restoration) => Ok(restoration),
            other @ Restore::Hosted(_) => Err(format!("a restore of data: {other}").into()),
        }
    }
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    pub(crate) async fn with_archives(self) -> Outcome<(Self, ArchiveStore)> {
        let store = ArchiveStore::start(Engine::Seaweedfs).await?.on(&self.network)?;
        Ok((self.with_credentials(iter::chain(WRITER, REMOVER)), store))
    }

    pub(crate) fn perform(&self, on: &Machine, duty: HostDuty) -> io::Result<()> {
        const START: &str = r#"systemctl start "$0" || { journalctl --no-pager --lines=30 --unit="$0" >&2; exit 1; }"#;
        on.exec(&["sh", "-c", START, &self.unit(duty)]).map(drop)
    }
}
