use reqwest::StatusCode;
use serde_json::{Value, json};
use zirbana_accounts::http::parse;
use zirbana_accounts_tests::{Cloud, Outcome, Shelf, bought, online, reply};
use zirbana_compute::machines::{self, Machine};
use zirbana_compute::{Compute, KeyAuthority, KeyChange, LoginKey};

use crate::accounts::{OWNER, OwnedRequest, ZONE, found, google};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_key_comes_and_goes_in_the_metadata_of_an_instance_and_leaves_all_others_there() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let keys = "deploy:ssh-ed25519 AAAA google-ssh-workstation\ndeploy:ssh-ed25519 BBBB google-ssh {\"userName\":\"deploy\",\"expireOn\":\"2030-04-01T00:00:00+0000\"}";
        let items = json!([{ "key": "enable-oslogin", "value": "false" }, { "key": "block-project-ssh-keys", "value": "true" }, { "key": "ssh-keys", "value": keys }]);
        objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000", "metadata": { "items": items } }));
    });
    online(shelf, async |_| {
        let project = &google()?;
        let web = found::<Machine>(project, "web").await?;
        let [commented, expiring, new] = ["ssh-ed25519 AAAA", "ssh-ed25519 BBBB", "ssh-ed25519 CCCC web"].map(|public| LoginKey { user: "deploy", public });
        let authorities = async || Outcome::Ok([project.key_authority(&web, commented).await?, project.key_authority(&web, expiring).await?, project.key_authority(&web, new).await?]);
        let before = authorities().await?;
        project.change_key(&web, KeyChange::Authorize(new)).await?;
        let authorized = authorities().await?;
        project.change_key(&web, KeyChange::Revoke(new)).await?;
        let refused = project.change_key(&web, KeyChange::Revoke(expiring)).await;
        let without = [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Guest];
        assert_eq!([before, authorized, authorities().await?], [without, [KeyAuthority::Machine, KeyAuthority::Shared, KeyAuthority::Machine], without]);
        assert!(refused.as_ref().is_err_and(|error| error.refusal().is_some()), "Google Cloud ends an expiring key by itself: {refused:?}");
        Ok(())
    })
}

#[test]
fn a_key_is_sent_again_when_somebody_else_wrote_the_metadata_first() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let items = json!([{ "key": "enable-oslogin", "value": "false" }, { "key": "block-project-ssh-keys", "value": "true" }]);
        objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000", "metadata": { "items": items } }));
    });
    let raced = shelf.answering(1, |request| request.uri().path().ends_with("/setMetadata").then(|| reply(StatusCode::PRECONDITION_FAILED, "{}")));
    online(raced, async |_| {
        let (project, key) = (&google()?, LoginKey { user: "deploy", public: "ssh-ed25519 AAAA" });
        let web = found::<Machine>(project, "web").await?;
        project.change_key(&web, KeyChange::Authorize(key)).await?;
        assert_eq!(project.key_authority(&web, key).await?, KeyAuthority::Machine);
        Ok(())
    })
}

#[test]
fn a_missing_project_leaves_ssh_key_authority_unresolved() -> Outcome {
    online(Shelf::google(|objects| objects.stock("instances", &format!("{ZONE}/instances/web"), &json!({ "name": "web", "id": "7000" }))), async |_| {
        let project = &google()?;
        let authority = project.key_authority(&found::<Machine>(project, "web").await?, LoginKey { user: "deploy", public: "ssh-ed25519 AAAA" }).await;
        assert!(authority.is_err_and(|error| error.status() == Some(StatusCode::NOT_FOUND)), "nobody knows whether the project governs its logins");
        Ok(())
    })
}

#[test]
fn a_project_with_os_login_takes_the_key_into_the_account_and_names_its_user() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let governed = json!({ "items": [{ "key": "enable-oslogin", "value": "TRUE" }] });
        objects.stock("projects", "compute/v1/projects/shop", &json!({ "name": "shop", "commonInstanceMetadata": governed }));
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
        let launch = machines::google::Launch { image: "debian".to_owned(), network: Some("global/networks/default".to_owned()), subnetwork: None, external_ip: true };
        let project = &google()?;
        let web = bought::<Machine>(project, OwnedRequest::new("e2-small", launch).request(), OWNER).await?;
        let users = (project.user(&web, "ssh-ed25519 AAAA another-comment").await?, project.user(&web, "ssh-ed25519 BBBB web").await?);
        assert_eq!(users, (Some("sa_7".to_owned()), None), "the user of a key the account holds, and of one it does not");
        Ok(())
    })
}
