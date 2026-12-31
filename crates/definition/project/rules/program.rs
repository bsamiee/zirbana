use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::errors::{Refusal, circular};
use crate::program::{Program, ProgramKind, Wait};
use crate::reference::Address;
use crate::values::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(places: &[(View<'_>, Vec<Program<'_>>)]) -> Vec<Refusal> {
    let declared = places.iter().flat_map(|(_, programs)| programs).map(|program| &program.address).collect::<BTreeSet<_>>();
    let checked = places.iter().flat_map(|(view, programs)| {
        let running = programs.iter().map(|program| (&program.address, program)).collect::<BTreeMap<_, _>>();
        let waits = programs.iter().flat_map(|program| program.waits(*view).into_iter().map(move |Wait { earlier, at }| (program.address.clone(), earlier, at))).collect_vec();
        programs.iter().flat_map(|program| unready(*view, program, &running, &declared)).chain(circular(&waits, "waits for")).collect_vec()
    });
    checked.collect()
}

fn unready(view: View<'_>, program: &Program<'_>, running: &BTreeMap<&Address, &Program<'_>>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let refused = program.after(view.document).filter_map(|(stated, earlier)| {
        let reason = match earlier.map(|earlier| (running.get(&earlier), declared.contains(&earlier))) {
            Err(reason) => reason,
            Ok((None, false)) => "is not declared".to_owned(),
            Ok((None, true)) if matches!(program.kind, ProgramKind::Process(..)) => return None,
            Ok((None, true)) => format!("{} does not run. Declare it there too, or leave it out of `after`", view.site().subject),
            Ok((Some(other), _)) if other.is_deferred() => "runs on a schedule or on request and is never ready".to_owned(),
            Ok((Some(other), _)) => {
                let (scope, separate) = program.scope(view).zip(other.scope(view)).filter(|(scope, separate)| scope != separate)?;
                format!("runs in the `{separate}` scope. The service manager of the `{scope}` scope does not wait for that one, so state one `scope` for both")
            }
        };
        Some(program.at.key("after").refuse(format!("`{}` starts after `{stated}`, which {reason}", program.address)))
    });
    refused.collect()
}
