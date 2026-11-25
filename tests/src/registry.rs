//! An app image reaching a machine through the tunnelled registry (slice S10 of `docs/research/phase-07-plan.md`): the image a machine's
//! Docker pulls from a registry on the deploying computer, reached at a loopback port of the machine its SSH connection forwards back, with no
//! Docker and no connection.
//!
//! Interface these tests are written against, in `zirbana_planner::docker`:
//! - `tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<String>, daemon: &Daemon) -> Result<Image, Untunnelled>`: the image of
//!   `app` that a Docker of `daemon` pulls through the forward bound at `port`, or its refusal where that Docker pulls no plain HTTP from loopback
//! - `Daemon { platform: String, store: Store, loopback: bool }`, `loopback` whether its registry configuration treats `127.0.0.1` as insecure
//! - `Digests<D> { manifest: D, config: D }` of `zirbana_catalog`, the two digests of one platform's image
//!
//! Expected values are literals of `docs/DESIGN.md` section 09.2 (an image a registry holds is pulled by its manifest digest, and Docker names
//! it by that digest under the containerd image store and by its config digest under a graph driver, as decision 482 states for a member's),
//! gap 04.10 rows 02 and 04 of the plan (`127.0.0.1:<forwarded port>/<backend>/<app>@<manifest digest>`, and an owned machine whose Docker lists
//! `insecure-registries` refused at planning by name), and Moby's registry configuration at `docker-v29.10.1`, which treats `127.0.0.0/8` as
//! insecure only while `insecure-registries` is unset (`daemon/pkg/registry/config.go:142-153`). The digests are of no real image: each case
//! reads them back from where its oracle places them.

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

/// Section 09.2: the pull names the manifest digest at the forwarded port, and the image is held under the digest its Docker's store names it by,
/// so a create that names that digest names no port, which differs per connection (gap 04.10 row 02).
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

/// Gap 04.10 row 04: a Docker whose `insecure-registries` leaves out loopback pulls over TLS alone, which the plain registry on this computer
/// does not serve, so its machine is refused at planning, naming the setting and the range that admits the registry.
#[test]
fn a_docker_that_pulls_no_plain_http_from_loopback_is_refused_naming_its_setting() -> Result<(), Failure> {
    let daemon = Daemon { platform: "linux/amd64".to_owned(), store: Store::Containerd, loopback: false };
    let refused = tunnelled(&Name::try_new("tools")?, &Name::try_new("web")?, 43901, &digests(), &daemon);
    assert_matches!(&refused, Err(Untunnelled), "a Docker that treats loopback as secure, got {refused:?}");
    let said = refused.map_or_else(|refusal| refusal.to_string(), |image| format!("{image:?}"));
    assert!(said.contains("`insecure-registries`") && said.contains("`127.0.0.0/8`"), "the refusal names the setting and the range it lacks: {said}");
    Ok(())
}
