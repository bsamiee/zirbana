use core::num::NonZero;

use zirbana_service_manager::supervision::Period;

use crate::errors::{Refusal, Site};
use crate::hosting::HostedService;
use crate::names::VariableName;
use crate::provider::{CompatibleBucket, Store};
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
}

impl Backups {
    pub(crate) fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let Self { store, schedule, continuous, sanitized, branches, lock, deletion } = self;
        let endpoint = if let Store::Compatible(CompatibleBucket { endpoint, .. }) = store { Some(endpoint) } else { None };
        let nested = endpoint.filter(|endpoint| continuous.is_some() && endpoint.as_ref().path() != "/").map(|endpoint| {
            let reason = format!("pgBackRest writes these archives, and it reaches an S3 server without a path alone. `{endpoint}` has one");
            at.key("continuous").refuse(reason).beside(at.keys(&["store", "s3Compatible", "endpoint"]))
        });
        let is_lockable = matches!(store, Store::Aws(_) | Store::Azure(_) | Store::Backblaze(_) | Store::Compatible(_) | Store::Google(_));
        let is_shared = deletion.as_ref().is_some_and(|deletion| store.credential_scope() == Some(&deletion.credential));
        let is_expiring = schedule.or(*sanitized).is_some() || continuous.is_some();
        let pruning = deletion.as_ref().and_then(|deletion| deletion.on.as_ref()).filter(|_| !is_expiring);
        let unshared = branches.as_ref().filter(|offering| !matches!(offering, HostedService::NeonPostgres(_)));
        let base = continuous.map(|continuous| continuous.base_backups).filter(|BaseBackups { every, full }| *full < (*every).into());
        let faults = at.faults([
            (&["store"], matches!(store, Store::Postgres(_)).then(|| "a PostgreSQL store holds state alone. Backups need object storage".to_owned())),
            (&["schedule", "within"], schedule.and_then(|schedule| schedule.overlong())),
            (&["continuous", "baseBackups", "full"], base.map(|BaseBackups { every, .. }| format!("is shorter than the {every} between two base backups"))),
            (&["sanitized", "within"], sanitized.and_then(|schedule| schedule.overlong())),
            (&["branches"], unshared.map(|offering| format!("{offering} copies a whole server for each preview, and `neon.postgres` alone shares storage with a copy"))),
            (&["lock"], lock.filter(|_| !is_lockable).map(|_| "the selected store does not support an object lock on an individual archive".to_owned())),
            (&["deletion", "credential"], is_shared.then(|| "must name a different credential from the archive writer".to_owned())),
            (&["deletion", "on"], pruning.map(|machine| format!("nothing here expires that {machine} could remove. State `schedule`, `sanitized` or `continuous`"))),
        ]);
        faults.chain(nested).chain(branches.as_ref().map_or_default(|offering| offering.check(&at.key("branches"))))
    }
}

#[record]
pub struct ArchiveDeletion {
    #[schemars(description = "Credential variable prefix for deletion. The writer uses a different credential.")]
    pub credential: VariableName,
    #[schemars(description = "Machine that runs retention, for `continuous` too. It must not write archives. Omit to run retention through the operator.")]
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
    #[must_use]
    pub fn limit(&self) -> Duration { self.within.unwrap_or(self.every.into()) }

    fn overlong(&self) -> Option<String> { (self.limit() > self.every.into()).then(|| format!("is longer than the {} between two runs", self.every)) }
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
