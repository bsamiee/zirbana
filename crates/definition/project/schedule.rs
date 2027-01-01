use zirbana_jobs::{Cron, MissedTimes};

use crate::schema::record;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "A calendar command, with rules for runs missed during downtime and runs due while another is still active.")]
pub struct Schedule {
    #[schemars(description = "Five-field cron expression with an optional time zone, such as `0 2 * * * [Europe/Vienna]`. The default zone is UTC.")]
    pub cron: Cron,
    #[schemars(description = "Run the newest missed time, all missed times, or skip missed times.")]
    pub missed: MissedTimes = MissedTimes::Newest,
    #[schemars(description = "Skip a run when another is active, wait for the earlier one, or allow both to run.")]
    pub overlap: Overlap = Overlap::Skip,
}

#[record(Copy)]
pub enum Overlap {
    Skip,
    Queue,
    Allow,
}
