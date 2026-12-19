use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use microlp::{ComparisonOp, OptimizationDirection, Problem, SolveOutcome, Variable};
use nonempty_collections::NEBTreeMap;
use num_integer::Integer;
use num_traits::ToPrimitive;
use zirbana_document::{Environment, Id, Kind, Name, Size, Thing};

use crate::placement::row;
use crate::{PlanError, Run};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub available: bool,
    pub cpus: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub gpus: Option<u32>,
    pub incompatible: BTreeSet<Name>,
}

#[derive(Debug)]
pub struct Schedule {
    problem: Problem,
    processes: Vec<(usize, BTreeMap<Id<{ Kind::Machine }>, Variable>)>,
}

impl Schedule {
    pub fn new(processes: &[Run], environment: &Environment, limits: &BTreeMap<Name, Limits>) -> Result<Self, PlanError> {
        let mut problem = Problem::new(OptimizationDirection::Minimize);
        let all = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let mut requests = BTreeMap::<_, Vec<_>>::new();
        let assignments = processes
            .iter()
            .map(|run| {
                let placement = row(environment, &Thing::Process(run.process.clone()));
                let exact = placement.as_ref().is_some_and(|row| row.replicas.is_none());
                let machines = placement.and_then(|row| row.on).map_or_else(|| all.clone(), |on| on.iter().collect());
                let total = run.on.iter().map(|(_, count)| count.get()).sum::<usize>();
                let copies = total.to_f64().ok_or(PlanError::ReplicaCount)?;
                let variables = machines
                    .into_iter()
                    .map(|machine| {
                        let initial = run.on.get(machine).and_then(|count| count.get().to_f64()).unwrap_or_default();
                        let blocked =
                            limits.get(machine.name()).is_some_and(|limit| !limit.available || limit.incompatible.contains(run.process.app.name()) || (run.gpus.is_some() && limit.gpus.is_none()));
                        let maximum = match (blocked, exact) {
                            (true, _) => 0.0,
                            (_, true) => initial,
                            _ => copies,
                        };
                        let assigned = problem.add_integer_var(0.0, (0.0, maximum));
                        let shifted = problem.add_var(1.0, (0.0, copies));
                        problem.add_constraint([(assigned, 1.0), (shifted, -1.0)], ComparisonOp::Le, initial);
                        requests.entry(machine).or_default().push((assigned, run));
                        (machine.clone(), assigned)
                    })
                    .collect::<BTreeMap<_, _>>();
                problem.add_constraint(variables.values().map(|&assigned| (assigned, 1.0)), ComparisonOp::Eq, copies);
                Ok::<_, PlanError>((total, variables))
            })
            .collect::<Result<Vec<_>, _>>()?;
        requests.iter().filter_map(|(machine, terms)| Some((limits.get(machine.name())?, terms))).for_each(|(limit, terms)| {
            if let Some(cpus) = limit.cpus {
                let requested = terms.iter().filter_map(|(var, run)| Some((*var, f64::from(run.cpus?.get()))));
                problem.add_constraint(requested, ComparisonOp::Le, f64::from(cpus));
            }
            if let Some(gpus) = limit.gpus {
                let requested = terms.iter().filter_map(|(var, run)| Some((*var, f64::from(run.gpus?.get()))));
                problem.add_constraint(requested, ComparisonOp::Le, f64::from(gpus));
            }
            if let Some(bytes) = limit.memory_bytes {
                let sizes = terms.iter().filter_map(|(var, run)| {
                    let Size(memory) = run.memory?;
                    Some((*var, memory.get()))
                });
                let unit = sizes.clone().fold(bytes, |gcd, (_, size)| gcd.gcd(&size)).max(1);
                let requested = sizes.filter_map(|(var, size)| Some((var, (size / unit).to_f64()?)));
                problem.add_constraint(requested, ComparisonOp::Le, (bytes / unit).to_f64().unwrap_or_default());
            }
        });
        Ok(Self { problem, processes: assignments })
    }

    pub fn solve(mut self, budget: Option<Duration>) -> Result<Vec<NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>, PlanError> {
        if let Some(remaining) = budget {
            (!remaining.is_zero()).then_some(()).ok_or(PlanError::Interrupted)?;
            self.problem.set_time_limit(remaining);
        }
        let SolveOutcome::Solution(solution) = self.problem.solve()? else { return Err(PlanError::Interrupted) };
        self.processes
            .into_iter()
            .map(|(total, variables)| {
                let assigned = variables
                    .into_iter()
                    .filter_map(|(machine, var)| {
                        let replicas = NonZero::new(solution.var_value(var).round().to_usize()?)?;
                        Some((machine, replicas))
                    })
                    .collect::<BTreeMap<_, _>>();
                let count = assigned.values().map(|replicas| replicas.get()).sum::<usize>();
                NEBTreeMap::try_from_map(assigned).filter(|_| count == total).ok_or(PlanError::ReplicaCount)
            })
            .collect()
    }
}
