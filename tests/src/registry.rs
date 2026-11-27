use core::assert_matches;

use nonempty_collections::nev;
use rstest::rstest;
use zirbana_catalog::Digests;
use zirbana_planner::docker::{Daemon, Image, Route, Store, Untunnelled, tunnelled};
use zirbana_types::Name;

type Failure = Box<dyn core::error::Error>;

const MANIFEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const CONFIG: &str = "sha256:2222222222222222222222222222222222222222222222222222222222222222";

fn digests() -> Digests<String> { Digests { manifest: MANIFEST.to_owned(), config: CONFIG.to_owned() } }

#[rstest]
#[case::containerd(Store::Containerd, MANIFEST)]
#[case::graph_driver(Store::Graph, CONFIG)]
fn an_app_image_is_pulled_by_its_manifest_digest_at_the_forwarded_port_and_held_by_its_stores_digest(#[case] store: Store, #[case] id: &str) -> Result<(), Failure> {
    let daemon = Daemon { platform: "linux/amd64".to_owned(), store, loopback: true };
    let image = tunnelled(&Name::try_new("tools")?, &Name::try_new("web")?, 43901, &digests(), &daemon)?;
    let reference = format!("127.0.0.1:43901/tools/web@{MANIFEST}");
    assert_eq!(image, Image { name: id.to_owned(), digest: id.to_owned(), routes: nev![Route::Registry(reference)] }, "the image of `web` on {store:?}");
    Ok(())
}

#[test]
fn a_docker_that_pulls_no_plain_http_from_loopback_is_refused_naming_its_setting() -> Result<(), Failure> {
    let daemon = Daemon { platform: "linux/amd64".to_owned(), store: Store::Containerd, loopback: false };
    let refused = tunnelled(&Name::try_new("tools")?, &Name::try_new("web")?, 43901, &digests(), &daemon);
    assert_matches!(&refused, Err(Untunnelled), "a Docker that treats loopback as secure, got {refused:?}");
    let said = refused.map_or_else(|refusal| refusal.to_string(), |image| format!("{image:?}"));
    assert!(said.contains("`insecure-registries`") && said.contains("`127.0.0.0/8`"), "the refusal names the setting and the range it lacks: {said}");
    Ok(())
}
