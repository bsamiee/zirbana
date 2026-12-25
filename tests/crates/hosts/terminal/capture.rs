use core::num::NonZero;

use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use zirbana_terminal::capture::{Capture, Contents};

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_capture_holds_all_output_or_both_ends_of_it_as_text(
    #[strategy = 1_usize..7] limit: usize, #[strategy = "[aé€🦀]{0,12}"] text: String, #[strategy = vec(1_usize..9, 0..24)] writes: Vec<usize>
) {
    const LONGEST: usize = '🦀'.len_utf8();
    let mut capture = Capture::new(NonZero::try_from(limit)?);
    let rest = writes.into_iter().fold(text.as_bytes(), |rest, length| {
        let (write, rest) = rest.split_at(length.min(rest.len()));
        capture.push(write);
        rest
    });
    capture.push(rest);
    match capture.finish() {
        Contents::Whole(bytes) => prop_assert_eq!((bytes.as_slice(), text.len() <= 2 * limit), (text.as_bytes(), true)),
        Contents::Ends { first, last, omitted } => {
            prop_assert!(text.starts_with(&first) && text.ends_with(&last), "{:?} and {:?}", first, last);
            prop_assert_eq!(first.len() + omitted + last.len(), text.len());
            prop_assert!(omitted > 0 && first.len() + LONGEST > limit && last.len() + LONGEST > limit, "{:?} and {:?} are shorter than whole characters demand", first, last);
        }
    }
}
