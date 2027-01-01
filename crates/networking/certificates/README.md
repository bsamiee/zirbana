# [CERTIFICATES]

`zirbana-certificates` orders and renews TLS certificates at an ACME authority such as Let's Encrypt, signs private ones, and stores and hands on both with their private keys. An order that was interrupted goes on where it stood, with the same key.

What a Zirbana deployment does with certificates is in [routes](../../../docs/design/routes.md#02-certificates).

## [01]-[READ_A_CERTIFICATE]

```toml
[dependencies]
zirbana-certificates = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

`Certificate` is a chain with the private key of its first certificate. It parses from PEM text that holds both, in any order, and refuses a key that belongs to another certificate.

```rust
use core::error::Error;
use std::fs;

use zirbana_certificates::{Certificate, SubjectName};

pub fn serving(name: &str) -> Result<Option<Certificate>, Box<dyn Error>> {
    let name = name.parse::<SubjectName>()?;
    let certificate = [fs::read_to_string("chain.pem")?, fs::read_to_string("key.pem")?].concat().parse::<Certificate>()?;
    Ok(Some(certificate).filter(|certificate| certificate.answers_for(&name)))
}
```

| [INDEX] | [MEMBER]        | [HOLDS]                                                  |
| :-----: | :-------------- | :------------------------------------------------------- |
|  [01]   | `chain`         | Certificates as PEM, the one of the server first         |
|  [02]   | `key`           | `PrivateKey`, whose PEM text `expose_secret` gives       |
|  [03]   | `leaf`          | Certificate of the server as DER                         |
|  [04]   | `names`         | DNS names, wildcards and IP addresses it is issued for   |
|  [05]   | `validity`      | First and last moment clients accept it                  |
|  [06]   | `fingerprint()` | SHA-256 of `leaf` in lowercase hex, as proxies report it |
|  [07]   | `renew_at()`    | When a third of its lifetime is left, however long it is |

`to_pem` returns chain and key in one text, and `Serialize` writes the same text into a record. Both hold the private key, so encrypt what you store.

Wildcards answer for names with one label in their place: `*.example.com` for `www.example.com`, and neither for `example.com` nor for `v1.api.example.com`. Names compare without case, and international names in their ASCII form.

## [02]-[ISSUE_CERTIFICATES]

`Authority` signs certificates for names no public authority knows, such as `db.internal` or an address in a private network. Its own certificate permits a scope of domains and address ranges, and clients refuse everything else it signs. Give it the private names and ranges of one environment, so that nobody can answer for another site with a stolen key. `Scope::private` holds the address ranges of private use, and a scope without a domain permits none. A domain stands for all names below it, so `*.internal` and `internal` are the same scope.

```rust
#![feature(default_field_values)]

use core::error::Error;

use jiff::{Span, Timestamp};
use nonempty_collections::nebts;
use zirbana_certificates::{Authority, Certificate, Domain, Scope, Trust};

pub fn database(now: Timestamp) -> Result<(Trust, Certificate), Box<dyn Error>> {
    let scope = nebts![Scope::from("internal".parse::<Domain>()?), Scope::Range("10.77.0.0/24".parse()?)];
    let trust = Trust { current: Authority::new("shop/production", scope, &(now..=now + Span::new().hours(5 * 365 * 24)))?, .. };
    let certificate = trust.issue(&nebts!["db.internal".parse()?, "10.77.0.4".parse()?], &(now..=now + Span::new().hours(90 * 24)))?;
    Ok((trust, certificate))
}
```

Servers take `chain` and `key` of the certificate, clients the text of `Trust::bundle`. `Trust::directory` gives each authority the file name that OpenSSL looks up in a folder of `SSL_CERT_DIR`. `Trust::is_current` says whether a stored certificate still serves: it names all you ask for, comes from the present authority and has a third of its lifetime left. Both values serialize with their private keys, so encrypt what you store.

Each certificate has the name of its authority as organization. Linux reads no client certificate without a subject, so an NFS server over TLS would refuse whoever presents one. There is no common name, as OpenSSL and GnuTLS take it for a host name and compare it with the scope.

`Trust::permits` answers before the call whether `issue` can sign for these names. No certificate outlives its authority, and one that has ended signs nothing.

Clients read their trust once at the start, so an authority is replaced in steps. Save `Trust` after each one. While the next authority is introduced, it already signs for names outside the scope of the present one, and for all names once that one has ended.

| [INDEX] | [BESIDE_CURRENT] | [CLIENTS_TRUST] | [GO_ON_WHEN]                                                               |
| :-----: | :--------------- | :-------------- | :------------------------------------------------------------------------- |
|  [01]   | Nothing          | `current`       | `needs_next` answers `true`, by age or for a wider scope. Call `introduce` |
|  [02]   | `next`           | Both            | Every client has the new bundle. Call `advance`                            |
|  [03]   | `former`         | Both            | Every server has a certificate of `current`. Call `advance`                |

`introduce` leaves a trust as it is while another change goes on.

## [03]-[ORDER_CERTIFICATES]

With the feature `acme`, the library orders certificates from a public authority. You prove each name with a `TXT` record, so nothing has to run at the name yet, and wildcards work. The library says which record needs which values, and you publish it, for example with [`zirbana-dns`](../dns/README.md).

```toml
[dependencies]
reqwest = "0.13"
zirbana-certificates = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["acme"] }
```

`acme` takes `instant-acme` 0.9.0 from a commit of its repository, as crates.io has 0.8.6. Once 0.9.0 is released there, take `git` and `rev` out of its line in the root manifest.

### [03.1]-[ACCOUNT]

Register once with a key of your own, and store that key before the call. Registering agrees to the terms of the authority.

```rust
use core::time::Duration;

use reqwest::Client;
use zirbana_certificates::acme::{Account, AccountKey, LetsEncrypt, RequestError};

pub async fn register(stored: &AccountKey, contact: &str) -> Result<Account, RequestError> {
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    Account::register(client, LetsEncrypt::Production.url(), stored, &[&format!("mailto:{contact}")], None).await
}
```

`AccountKey::generate` makes the key. An authority has one account per key, so register again with the same key if the reply is lost. Google and ZeroSSL ask for an `ExternalAccountKey` with the ID and the base64url text they give you. Some authorities accept it once. `register` therefore asks first whether your key already has an account, and a repeated call uses nothing up.

Store `Account::credentials`, encrypted. `Account::open` takes them from then on.

`Account::set_contacts` replaces the addresses the authority writes to.

`Account::replace_key` puts a new key in the place of the current one. The account keeps its ID, its limits and its orders. Store the new key before the call, and call again with the same one until it answers, as either key can be the valid one in between. An authority that lets no account change its key refuses with `Unsupported`. `Account::deactivate` ends the account for good, and succeeds again for one that has ended, so repeat it after a lost reply.

### [03.2]-[ORDER]

This function takes an order from its request to the certificate, also when an earlier run died on the way:

```rust
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_certificates::acme::{Account, Order, Progress};
use zirbana_certificates::{Certificate, Domain, PrivateKey};

trait Team {
    async fn save(&self, order: &Order) -> Result<(), Box<dyn Error>>;
    async fn publish(&self, proofs: &BTreeMap<Domain, BTreeSet<String>>) -> Result<(), Box<dyn Error>>;
    async fn withdraw(&self, proofs: &BTreeMap<Domain, BTreeSet<String>>) -> Result<(), Box<dyn Error>>;
}

async fn obtain(account: &Account, team: &impl Team, key: &PrivateKey, mut order: Order) -> Result<Certificate, Box<dyn Error>> {
    loop {
        team.save(&order).await?;
        team.publish(&order.proofs).await?;
        match account.advance(&order, key, Duration::from_mins(1)).await? {
            Progress::Next(next) => order = next,
            Progress::Wait { .. } => (),
            Progress::Issued(certificate) => return team.withdraw(&order.proofs).await.map(|()| certificate),
            Progress::Ended(reason) => {
                team.withdraw(&order.proofs).await?;
                return Err(reason.into());
            }
        }
    }
}
```

New orders start as `Order { names, .. }`, with a key from `PrivateKey::generate`. Encrypt and store the key before the first call. The order holds no secret, so you can show it and compare its `names` with those you want now.

- Save each order that `Next` gives you before you go on with it
- Call `advance` any number of times, as it asks the authority where the order stands and does what is left
- Publish `proofs` before each call, also after an interruption, as the authority may already look for them. New orders have none
- Publish each value as a `TXT` record at `Domain::validation_name`, all values of a domain beside each other
- Keep the values of `example.com` and `*.example.com` together, as both are proven at the same name
- Call `advance` once every name server gives the values, as an authority that finds none ends the order
- `Wait` means that the authority needs more time than you gave `advance`. Call it again, after `until` if it says so
- Store the certificate before you forget the order. Until then, `advance` gives it again
- If the reply to the first call is lost, call again. Some authorities then hold a second order, which nobody completes and which expires

| [INDEX] | [FIELD]    | [CHOICE]                                                                                     |
| :-----: | :--------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `names`    | Domains and wildcards                                                                        |
|  [02]   | `profile`  | Kind of certificate, one of `Account::profiles`. Let's Encrypt has `shortlived` for six days |
|  [03]   | `replaces` | `CertificateId` of the certificate it renews                                                 |

Let's Encrypt refuses a name that a wildcard in the same order covers, which `Domain::covers` tells you before. For its profiles `tlsserver` and `shortlived`, it takes at most 25 names in an order.

For a domain of a customer, the customer adds one `CNAME` from the `validation_name` of that domain to a name in your zone, and you publish the values there.

## [04]-[RENEW]

`Account::renewal` says when to renew. The authority suggests a window, which moves forward when it has to revoke the certificate, and each certificate gets one moment inside it. Without a window, the certificate renews when a third of its lifetime is left, and `basis` says why there was none.

Pass the answer you stored last as `former`. When the authority does not answer, an earlier moment it gave before stays, as a certificate it is about to revoke has to go in time. `Renewal::unanswered` gives the same answer when the account does not open. `ask_again` is then an hour away for an authority out of reach, and six hours for one that refuses.

Store the answer, and call again only after `ask_again`. Once `at` has passed, order the same names with `replaces`. Inside the window, Let's Encrypt then counts it against no rate limit. When the authority refuses the replacement, as for a certificate that was replaced before or belongs to another account, `Next` gives the same request without `replaces`.

`Account::revoke` revokes a certificate whose key others may have.

## [05]-[FAILURES]

`RequestError::kind` says what a failure asks of you, and `retry_at` when a limit ends:

| [INDEX] | [KIND]                                         | [WHAT_TO_DO]                                         |
| :-----: | :--------------------------------------------- | :--------------------------------------------------- |
|  [01]   | `ResourceBusy`, `TimedOut`, `Other`            | Call again with the same order, after `retry_at`     |
|  [02]   | `Interrupted`, `NotFound`                      | Place a new order, as this one is over               |
|  [03]   | `PermissionDenied`                             | Check the account, its binding and the terms         |
|  [04]   | `InvalidInput`, `AlreadyExists`, `Unsupported` | Change the request, or the records the message names |
|  [05]   | `InvalidData`                                  | Check the key and the PEM text                       |

`Refused` holds the `Problem` of the authority, with a subproblem for each name it refuses, also when it did not find the proof of one. An `Err` leaves the order as it was. `Progress::Ended` is final for the order: withdraw its proofs and place a new one when its cause is gone. Let's Encrypt allows five failed proofs per name and hour.
