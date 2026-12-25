use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use zirbana_monitoring::alerts::{Bound, ThresholdRule};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_threshold_fires_once_its_bound_has_held() -> Result<(), Box<dyn Error>> {
    let cases: [(&str, Bound, &[(i64, f64)], Option<i64>, Option<bool>); 9] = [
        ("held", Bound::Above(5.0), &[(10, 9.0), (40, 6.0), (90, 7.0)], Some(10), Some(true)),
        ("too recent", Bound::Above(5.0), &[(10, 4.0), (60, 6.0), (90, 7.0)], Some(60), Some(false)),
        ("interrupted", Bound::Above(5.0), &[(10, 9.0), (40, 5.0), (90, 7.0)], Some(90), Some(false)),
        ("clear", Bound::Above(5.0), &[(10, 9.0), (90, 5.0)], None, Some(false)),
        ("below", Bound::Below(5.0), &[(10, 4.0), (90, 1.0)], Some(10), Some(true)),
        ("unknown", Bound::Above(5.0), &[], None, None),
        ("later samples alone", Bound::Below(5.0), &[(101, 1.0)], None, None),
        ("silent", Bound::Absent, &[(10, 9.0)], Some(10), Some(true)),
        ("never seen", Bound::Absent, &[], None, Some(true)),
    ];
    for (case, bound, samples, since, firing) in cases {
        let rule = ThresholdRule { name: "depth".to_owned(), bound, held: Duration::from_secs(60) };
        let samples = samples.iter().rev().map(|&(at, value)| Ok((Timestamp::from_second(at)?, value))).collect::<Result<Vec<_>, jiff::Error>>()?;
        let alert = rule.evaluate(BTreeMap::new(), samples, Timestamp::from_second(100)?);
        assert_eq!((alert.evidence.since.map(Timestamp::as_second), alert.firing), (since, firing), "{case}");
    }
    Ok(())
}
