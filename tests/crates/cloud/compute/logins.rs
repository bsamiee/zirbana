use reqwest::StatusCode;
use serde_json::{Value, json};
use zirbana_accounts::{Status, http::parse};
use zirbana_accounts_tests::{Cloud, Outcome, Shelf, bought, online, reply};
use zirbana_compute::machines::{self, Machine};
use zirbana_compute::{Compute, KeyAuthority, KeyChange, LoginKey};

use crate::accounts::{OWNER, ZONE, found, google, order, request};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_key_comes_and_goes_beside_all_others_after_a_lost_race_unless_its_project_or_zone_governs_the_login() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let keys = "deploy:ssh-ed25519 AAAA google-ssh-workstation\ndeploy:ssh-ed25519 BBBB google-ssh {\"userName\":\"deploy\",\"expireOn\":\"2030-04-01T00:00:00+0000\"}";
        let items = json!([{ "key": "enable-oslogin", "value": "false" }, { "key": "block-project-ssh-keys", "value": "true" }, { "key": "ssh-keys", "value": keys }]);
        objects.stock(&format!("{ZONE}/instances/web"), &json!({ "id": "7000", "metadata": { "items": items } }));
        objects.stock(&format!("{ZONE}/instances/open"), &json!({ "id": "7001" }));
    });
    let governed = shelf.answering(usize::MAX, |request| {
        let zoned = json!({
            "name": "zoned",
            "id": "7002",
            "selfLink": format!("https://www.googleapis.com/{ZONE}/instances/zoned"),
            "zone": "zones/us-central1-a",
            "machineType": "zones/us-central1-a/machineTypes/e2-small",
            "status": "RUNNING",
            "resourceStatus": { "effectiveInstanceMetadata": { "enableOsloginMetadataValue": true } },
        });
        request.uri().path().ends_with("/instances/zoned").then(|| reply(StatusCode::OK, zoned.to_string()))
    });
    let raced = governed.answering(1, |request| request.uri().path().ends_with("/setMetadata").then(|| reply(StatusCode::PRECONDITION_FAILED, "{}")));
    online(raced, async |_| {
        let project = &google()?;
        let (web, open) = (found::<Machine>(project, "web").await?, found::<Machine>(project, "open").await?);
        let [commented, expiring, new] = ["ssh-ed25519 AAAA", "ssh-ed25519 BBBB", "ssh-ed25519 CCCC web"].map(|public| LoginKey { user: "deploy", public });
        let authorities = async || Outcome::Ok([project.key_authority(&web, commented).await?, project.key_authority(&web, expiring).await?, project.key_authority(&web, new).await?]);
        let before = authorities().await?;
        project.change_key(&web, KeyChange::Authorize(new)).await?;
        let authorized = authorities().await?;
        project.change_key(&web, KeyChange::Revoke(new)).await?;
        let without = [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Guest];
        assert_eq!([before, authorized, authorities().await?], [without.clone(), [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Machine], without]);
        let refused = project.change_key(&web, KeyChange::Revoke(expiring)).await;
        assert!(refused.as_ref().is_err_and(|error| error.refusal().is_some()), "Google Cloud ends an expiring key by itself: {refused:?}");
        let unknown = project.key_authority(&open, new).await;
        assert!(unknown.as_ref().is_err_and(|error| error.status() == Status::Absent), "nobody knows which keys the project has: {unknown:?}");
        let zoned = found::<Machine>(project, "zoned").await?;
        assert_eq!(project.key_authority(&zoned, new).await?, KeyAuthority::Account(None), "neither the instance nor its project turns OS Login on");
        Ok(())
    })
}

#[test]
fn a_project_with_os_login_takes_the_key_into_the_account_and_names_its_user() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let governed = json!({ "items": [{ "key": "enable-oslogin", "value": "TRUE" }] });
        objects.stock("compute/v1/projects/shop", &json!({ "name": "shop", "commonInstanceMetadata": governed }));
    });
    let governed = shelf.answering(usize::MAX, |request| match request.uri().path() {
        "/v1/users/deploy@shop.iam.gserviceaccount.com:importSshPublicKey" => {
            let is_ours = parse::<Value>(request.body()).is_ok_and(|key| key == json!({ "key": "ssh-ed25519 AAAA web" }));
            Some(reply(if is_ours { StatusCode::OK } else { StatusCode::BAD_REQUEST }, "{}"))
        }
        "/v1/users/deploy@shop.iam.gserviceaccount.com/loginProfile" => {
            let accounts = json!([{ "username": "windows", "primary": true, "systemId": "1" }, { "username": "sa_7", "primary": true }, { "username": "former" }]);
            Some(reply(StatusCode::OK, json!({ "name": "7", "posixAccounts": accounts, "sshPublicKeys": { "1": { "key": "ssh-ed25519 AAAA" } } }).to_string()))
        }
        _ => None,
    });
    online(governed, async |_| {
        let launch = machines::google::Launch { image: "debian".to_owned(), network: Some("global/networks/default".to_owned()), .. };
        let (project, order) = (&google()?, order("e2-small", launch));
        let web = bought::<Machine>(project, request(&order), OWNER).await?;
        let [held, other] = ["ssh-ed25519 AAAA another-comment", "ssh-ed25519 BBBB web"].map(|public| project.key_authority(&web, LoginKey { user: "deploy", public }));
        let logins = [held.await?, other.await?];
        assert_eq!(logins, [KeyAuthority::Account(Some("sa_7".to_owned())), KeyAuthority::Account(None)], "the user of a key the account holds, and of one it does not");
        Ok(())
    })
}
