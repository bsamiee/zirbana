use core::num::NonZero;
use std::collections::BTreeSet;

use proptest::collection::vec;
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use proptest::sample::select;
use zirbana_postgres::databases::{Acquisition, Claim, Database, DatabaseRefusal, SchemaState, ServerPlan};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseChange, DatabaseSpec};

use super::fixtures::{requested, roles, server, spec};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Created,
    Kept,
    Emptied,
    AdoptedWhereNoneIs,
    ReadWhereNoneIs,
    LosingItsSchema,
}

impl Fate {
    fn held(self, name: &str) -> Option<Database> {
        let held = |owner: String, schema| Some(Database { owner, schema, claim: Claim::Own, privileges_current: true, ..Database::default() });
        match self {
            Self::Created | Self::AdoptedWhereNoneIs | Self::ReadWhereNoneIs => None,
            Self::Kept => held(name.to_owned(), SchemaState::Unmanaged),
            Self::Emptied => held(format!("{name}_owner"), SchemaState::Empty),
            Self::LosingItsSchema => held(format!("{name}_owner"), SchemaState::Applied(String::new())),
        }
    }

    const fn acquisition(self) -> Acquisition {
        match self {
            Self::AdoptedWhereNoneIs => Acquisition::Adopt,
            Self::ReadWhereNoneIs => Acquisition::Read,
            Self::Created | Self::Kept | Self::Emptied | Self::LosingItsSchema => Acquisition::Create,
        }
    }

    fn refusal(self, name: &str) -> Option<DatabaseRefusal> {
        let database = name.to_owned();
        match self {
            Self::Created | Self::Kept | Self::Emptied => None,
            Self::AdoptedWhereNoneIs | Self::ReadWhereNoneIs => Some(DatabaseRefusal::Absent { database }),
            Self::LosingItsSchema => Some(DatabaseRefusal::SchemaManagement { database }),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn apart_from_shares(plan: ServerPlan) -> Vec<DatabaseChange> {
    let unshared = plan.changes.into_iter().map(|change| match change {
        DatabaseChange::LimitConnections { role, .. } => DatabaseChange::LimitConnections { role, connections: 0 },
        DatabaseChange::SetTempFileLimit { database, roles, .. } => DatabaseChange::SetTempFileLimit { database, roles, kibibytes: None },
        other => other,
    });
    unshared.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_refused_database_is_named_and_leaves_its_neighbors_the_plan_they_have_without_it(
    #[strategy = vec(select(vec![Fate::Created, Fate::Kept, Fate::Emptied, Fate::AdoptedWhereNoneIs, Fate::ReadWhereNoneIs, Fate::LosingItsSchema]), 1..6)] fates: Vec<Fate>,
) {
    let named = fates.iter().enumerate().map(|(index, fate)| (roles(&format!("app{index}_db")), *fate)).collect::<Vec<_>>();
    let databases = named.iter().filter_map(|(names, fate)| Some((names.writer.clone(), fate.held(&names.writer)?))).collect();
    let observed = LiveState { databases, ..server(400) };
    let wanted = named.iter().map(|(names, fate)| DatabaseSpec { acquisition: fate.acquisition(), ..requested(names) }).collect::<Vec<_>>();
    let expected = named.iter().filter_map(|(names, fate)| fate.refusal(&names.writer)).collect::<Vec<_>>();
    let refused = expected.iter().map(DatabaseRefusal::database).collect::<BTreeSet<_>>();
    let sound = wanted.iter().filter(|database| !refused.contains(database.name)).copied().collect::<Vec<_>>();
    let (together, refusals) = spec(&wanted).plan(&observed, NonZero::<usize>::MIN);
    let (alone, _) = spec(&sound).plan(&observed, NonZero::<usize>::MIN);
    prop_assert_eq!(&refusals, &expected);
    prop_assert_eq!(apart_from_shares(together), apart_from_shares(alone), "changes beside {:?}, and without them", refused);
}
