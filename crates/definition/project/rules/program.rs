use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::errors::{Refusal, circular};
use crate::program::{Program, ProgramKind, Wait};
use crate::reference::Address;
use crate::values::Evaluation;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check<'view, 'document: 'view>(evaluations: impl Iterator<Item = &'view Evaluation<'document>> + Clone) -> Vec<Refusal> {
    let declared = evaluations.clone().flat_map(Evaluation::running).map(|program| &program.address).collect::<BTreeSet<_>>();
    evaluations.flat_map(|evaluation| check_order(evaluation, &declared)).collect()
}

fn check_order(evaluation: &Evaluation<'_>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let running = evaluation.running().map(|program| (&program.address, program)).collect::<BTreeMap<_, _>>();
    let waits = evaluation.running().flat_map(|program| program.waits(evaluation).into_iter().map(move |Wait { earlier, at }| (program.address.clone(), earlier, at))).collect_vec();
    evaluation.running().flat_map(|program| unready(evaluation, program, &running, declared)).chain(circular(&waits, "waits for")).collect()
}

fn unready(evaluation: &Evaluation<'_>, program: &Program<'_>, running: &BTreeMap<&Address, &Program<'_>>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let refused = program.after(evaluation.view.document).filter_map(|(stated, earlier)| {
        let reason = match earlier.map(|earlier| (running.get(&earlier), declared.contains(&earlier))) {
            Err(reason) => reason,
            Ok((None, false)) => "is not declared".to_owned(),
            Ok((None, true)) if matches!(program.kind, ProgramKind::Process(..)) => return None,
            Ok((None, true)) => format!("{} does not run. Declare it there too, or leave it out of `after`", evaluation.site.subject),
            Ok((Some(other), _)) if other.is_deferred() => "runs on a schedule or on request and is never ready".to_owned(),
            Ok((Some(other), _)) => {
                let (scope, separate) = program.scope().zip(other.scope()).filter(|(scope, separate)| scope != separate)?;
                format!("runs in the `{separate}` scope. The service manager of the `{scope}` scope does not wait for that one, so state one `scope` for both")
            }
        };
        Some(program.at.key("after").refuse(format!("`{}` starts after `{stated}`, which {reason}", program.address)))
    });
    refused.collect()
}
