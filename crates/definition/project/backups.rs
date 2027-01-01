use core::num::NonZero;

use zirbana_service_manager::supervision::Period;

use crate::hosting::HostedService;
use crate::names::VariableName;
use crate::provider::Store;
use crate::quantities::{Days, Duration, Interval};
use crate::reference::{Id, Kind};
use crate::schema::{builder, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Store and policy for recovery copies of durable data.", transform = builder(&["store"]))]
pub struct Backups {
    #[schemars(description = "Existing bucket, separate from the backend's state.")]
    pub store: Store,
    #[schemars(description = "Copies to take while the engine keeps running, one of each database, key-value store, bucket and volume. Omit to take copies on request.")]
    pub schedule: Option<BackupSchedule> = None,
    #[schemars(description = "Archive every change of each PostgreSQL server on your machines, to return to any moment within `keep`. State `schedule` beside it, \
        as sanitized archives and moves to another major version or supplier start from copies of single databases. Hosted servers have the recovery of their supplier. \
        Omit to return to scheduled and requested copies alone.")]
    pub continuous: Option<Continuous> = None,
    #[schemars(description = "Sanitized archives to make while the engine keeps running, from which checkouts and previews start. They hold the resources that state `copies`. \
        Machines make those of their own data, and a controller those of PostgreSQL at a supplier, on a temporary copy of the server there. Omit to make them on request.")]
    pub sanitized: Option<BackupSchedule> = None,
    #[schemars(description = "Neon project of its own, stated as `neon.postgres`, in which previews and checkouts start within seconds. `backup create --sanitized` loads the sanitized \
        archives of each PostgreSQL server into a branch there, and each preview or checkout is a branch of that one, which shares its storage. State another project than the one of an \
        environment, as a key for Neon reaches a whole project. Omit to load archives into each preview and checkout.")]
    pub branches: Option<HostedService> = None,
    #[schemars(description = "Duration of the object lock placed on every completed archive, starting at upload. It leaves out the files of `continuous`, as pgBackRest locks none. \
        A default retention of the bucket locks those too.")]
    pub lock: Option<Duration> = None,
    #[schemars(description = "Distinct credential used to remove expired archives and unfinished uploads. Omit to keep them all.")]
    pub deletion: Option<ArchiveDeletion> = None,
    #[schemars(description = "Restore scheduled copies into disposable instances, and with `continuous` replay each PostgreSQL server to its newest instant beside it. Reports stale rehearsals.")]
    pub rehearsals: Option<Rehearsals> = None,
}

#[record]
pub struct ArchiveDeletion {
    #[schemars(description = "Credential variable prefix for deletion. The writer uses a different credential.")]
    pub credential: VariableName,
    #[schemars(description = "Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
}

#[record]
pub struct Rehearsals {
    #[schemars(description = "Time between rehearsal attempts for each archive subject.")]
    pub every: Interval,
    #[schemars(description = "Time since the last successful rehearsal before the alert fires.")]
    pub fresh_for: Duration,
    #[schemars(description = "Maximum time for one rehearsal. Defaults to the interval between attempts.")]
    pub within: Option<Duration> = None,
    #[schemars(description = "Machine that runs disposable restorations. Defaults to the first shared store, or the first reachable machine in name order. \
        Continuous archives are replayed on the disk of their own server.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
}

#[record(Copy)]
#[schemars(description = "An explicit schedule and retention policy for recovery copies in the selected bucket.")]
pub struct BackupSchedule {
    #[schemars(description = "Time between scheduled backup attempts for one database or key-value store.")]
    pub every: Interval,
    #[schemars(description = "Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed.")]
    pub within: Option<Duration> = None,
    #[schemars(description = "Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them.")]
    pub keep: Duration,
}

impl BackupSchedule {
    pub fn limit(&self) -> Duration { self.within.unwrap_or(self.every.into()) }

    pub(crate) fn overlong(&self) -> Option<String> { (self.limit() > self.every.into()).then(|| format!("is longer than the {} between two runs", self.every)) }
}

#[record(Copy)]
#[schemars(
    rename = "ContinuousArchiving",
    description = "Base backups of whole PostgreSQL servers with the write-ahead log (WAL) of every change since, both written by pgBackRest. \
    `lock` does not cover them, but a default retention of the bucket does. The alert `recovery-point-late` fires while changes older than `recoveryPointObjective` are in no archive."
)]
pub struct Continuous {
    #[schemars(description = "How far back you can return, in whole days such as `14d`. The store also holds the full base backup this time starts from, which is older.")]
    pub keep: Days,
    #[schemars(description = "Recovery point objective (RPO): the longest time whose changes may be lost with a server. Defaults to 5 minutes. \
        A server with new changes uploads its log at least this often, so a shorter time stores more files.")]
    pub recovery_point_objective: Duration = Duration::from_secs(const { NonZero::new(5 * 60).unwrap() }),
    #[schemars(description = "Copies of whole servers from which a recovery starts, to replay the log from there.")]
    pub base_backups: BaseBackups = BaseBackups { .. },
}

#[record(Default, Copy)]
#[expect(clippy::module_name_repetitions, reason = "PostgreSQL calls a copy of a whole server a base backup")]
#[schemars(description = "How often whole PostgreSQL servers are copied. Most copies hold only what changed since the one before.")]
pub struct BaseBackups {
    #[schemars(description = "Time between two base backups. Defaults to a day. A recovery replays the log since one of them, so a shorter time makes it faster.")]
    pub every: Interval = Interval(const { Period::from_mins(24 * 60).unwrap() }),
    #[schemars(description = "Time between two full ones, and no less than `every`. Defaults to 7 days. A longer time uploads less, but a recovery reads more base backups, \
        and the store holds expired ones for longer.")]
    pub full: Duration = Duration::from_secs(const { NonZero::new(7 * 24 * 60 * 60).unwrap() }),
}
