use super::{Partial, operations};
use crate::Operator;
use crate::releases::machines::updates::MaintenanceReport;

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    maintain: Change Maintenance = Operator::maintain_machines => Partial<MaintenanceReport>, "Apply pending host updates during the declared maintenance window";
}
