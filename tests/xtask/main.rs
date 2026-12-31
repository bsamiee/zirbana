use core::error::Error;
use std::collections::BTreeSet;

use itertools::Itertools;
use xtask::Changes;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn each_package_holds_what_its_sources_generate_and_nothing_older() -> Result<(), Box<dyn Error>> {
    let Changes { written, removed } = Changes::new()?;
    let outdated = written.keys().chain(&removed).map(|path| path.display()).join("\n");
    assert_eq!(outdated, "", "`cargo xtask generate` writes or removes these files");
    Ok(())
}

#[test]
fn no_type_of_an_operation_has_a_number_that_only_tells_it_from_another() -> Result<(), Box<dyn Error>> {
    const WORDS: [&str; 10] = ["B2", "Base64", "Ec2", "Ipv4", "Ipv6", "K3s", "P50", "R2", "Route53", "S3"];
    let source = fs_err::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana/operations.ts"))?;
    let names = source.lines().filter_map(|line| line.strip_prefix("export ")?.split([' ', '<']).nth(1));
    let is_numbered = |name: &&str| WORDS.iter().fold((*name).to_owned(), |rest, word| rest.replace(word, "")).contains(|letter: char| letter.is_ascii_digit());
    let numbered = names.filter(is_numbered).collect::<BTreeSet<_>>();
    assert_eq!(numbered, BTreeSet::new(), "types whose schemas have one name, which `names` in the operations of `zirbana-bindings` tells apart by the type that holds them");
    Ok(())
}
