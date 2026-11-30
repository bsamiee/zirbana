# [PEERS_NETWORK]

Inventory of every peer in networking, identity, secrets, and hardening, read on 2026-11-29 under the owner's ruling of that day: each peer is mined for how it does its job (data model, configuration model, key decisions, failure modes), Zirbana rebuilds a better approach of its own in Rust that takes the best of each, and a peer stays in the product only as substrate where it is a runtime or service Zirbana runs as itself. Specs read whole: `BRIEF.md` sections 06 and 07, `ARCHITECTURE.md`, and `DESIGN.md` sections 12, 15, and 22; `SHAPE.md` read where it names a form of this area. Code read: `crates/catalog/src/traefik.rs`, `crates/drivers/src/secrets.rs`, `crates/drivers/src/share/traefik.rs`, and `crates/providers/src/{cloudflare,tailscale,doppler}.rs` at `HEAD` `bd79ef3`. Releases, licenses, and last pushes come from GitHub's REST API that day (`/repos/{r}`, `/repos/{r}/releases`, `/repos/{r}/tags`), crates.io, PyPI, and Docker Hub; a release cell reads `tag, date` of the newest stable release, a tag with no release object reads `tag (tag)`, and a prerelease newer than it is named after a `+`. Source paths under worth mining were listed from each repository's tree at `HEAD` that day and are files that exist there. Facts from a page other than a repository carry `[Sxx]`, a row of section 11. This file decides nothing.

## [01]-[COLUMNS]

Each category holds its peers over one `[INDEX]`:
- Inventory: `[PEER]` as `owner/repo` or vendor, `[FORM]` (Rust crate, Go library, binary, image, hosted API), `[LICENSE]` as its SPDX id or license file states it
  - Second table: `[RELEASE]` and `[ACTIVITY]` of each peer
- Mining: `[SUBSTRATE]` of each peer, then a list of each peer's mechanism in one line and its worth mining, naming the design to study and its paths

Activity words:
- Maintained: a release within 6 months and a push within 3 months
- Slowed: no release within 6 months while pushes continue, a push older than 3 months, or a stated cadence of 1 or 2 releases a year
- Dormant: no push within 6 months
- Archived: GitHub marks the repository archived

Substrate words:
- Yes: Zirbana runs it as itself (a proxy, an agent, a server, a vendor's API), and rebuilding it is absurd or impossible
- Linked: a crate the engine links, whose protocol rebuilding would be absurd
- No: mined for design alone

## [02]-[DNS_AND_ZONES]

### [02.1]-[INVENTORY]

| [INDEX] | [PEER]                                     | [FORM]                    | [LICENSE]         |
| :-----: | :----------------------------------------- | :------------------------ | :---------------- |
|  [01]   | `DNSControl/dnscontrol`                    | Go binary, JS definition  | MIT               |
|  [02]   | `octodns/octodns`                          | Python package            | MIT               |
|  [03]   | `octodns/octodns-cloudflare`               | Python provider           | MIT               |
|  [04]   | `kubernetes-sigs/external-dns`             | Go controller, image      | Apache-2.0        |
|  [05]   | `cloudflare/terraform-provider-cloudflare` | OpenTofu provider         | Apache-2.0        |
|  [06]   | `cloudflare/cloudflare-go`                 | Go SDK, generated         | Apache-2.0        |
|  [07]   | `cloudflare/cloudflare-rs`                 | Rust crate `cloudflare`   | BSD-3-Clause      |
|  [08]   | `libdns/libdns`                            | Go interfaces             | MIT               |
|  [09]   | `AnalogJ/lexicon`                          | Python package            | MIT               |
|  [10]   | `desec-io/desec-stack`                     | Hosted API and its server | MIT               |
|  [11]   | Cloudflare DNS API                         | Hosted API                | Service           |
|  [12]   | Route 53, Google Cloud DNS, Azure DNS      | Hosted API                | Service           |
|  [13]   | DigitalOcean DNS, Bunny DNS                | Hosted API                | Service           |
|  [14]   | `PowerDNS/pdns`                            | C++ authoritative server  | GPL-2.0           |
|  [15]   | `hickory-dns/hickory-dns`                  | Rust crates and server    | MIT OR Apache-2.0 |
|  [16]   | `stalwartlabs/mail-auth`                   | Rust crate `mail-auth`    | Apache-2.0 OR MIT |
|  [17]   | `domainaware/checkdmarc`                   | Python package            | Apache-2.0        |

Release and activity of each peer:

| [INDEX] | [PEER]                                     | [RELEASE]                               | [ACTIVITY]                       |
| :-----: | :----------------------------------------- | :-------------------------------------- | :------------------------------- |
|  [01]   | `DNSControl/dnscontrol`                    | `v5.11.0`, 2026-11-29 + `v5.12.0-rc2`   | Maintained                       |
|  [02]   | `octodns/octodns`                          | `1.22.0`, 2026-08-15 (PyPI)             | Maintained                       |
|  [03]   | `octodns/octodns-cloudflare`               | `2.0.1`, 2026-11-18 (PyPI)              | Maintained                       |
|  [04]   | `kubernetes-sigs/external-dns`             | `v0.24.0`, 2026-10-23                   | Maintained                       |
|  [05]   | `cloudflare/terraform-provider-cloudflare` | `v5.29.0`, 2026-11-11                   | Maintained                       |
|  [06]   | `cloudflare/cloudflare-go`                 | `v7.15.0`, 2026-11-10                   | Maintained                       |
|  [07]   | `cloudflare/cloudflare-rs`                 | `v0.14.0`, 2025-03-13                   | Dormant                          |
|  [08]   | `libdns/libdns`                            | `v1.1.1`, 2025-08-29 + `v1.2.0-alpha.1` | Slowed                           |
|  [09]   | `AnalogJ/lexicon`                          | `3.26.0`, 2026-11-01 (PyPI)             | Maintained on PyPI, GitHub stale |
|  [10]   | `desec-io/desec-stack`                     | No release, service                     | Maintained                       |
|  [11]   | Cloudflare DNS API                         | Service                                 | Maintained                       |
|  [12]   | Route 53, Google Cloud DNS, Azure DNS      | Service                                 | Maintained                       |
|  [13]   | DigitalOcean DNS, Bunny DNS                | Service                                 | Maintained                       |
|  [14]   | `PowerDNS/pdns`                            | `auth-5.1.7` (tag), 2026-11-26          | Maintained                       |
|  [15]   | `hickory-dns/hickory-dns`                  | `v0.26.4`, 2026-11-24                   | Maintained                       |
|  [16]   | `stalwartlabs/mail-auth`                   | `0.16.1`, 2026-11-28 (crates.io)        | Maintained                       |
|  [17]   | `domainaware/checkdmarc`                   | `6.0.4`, 2026-10-13                     | Maintained                       |

### [02.2]-[MINING]

| [INDEX] | [PEER]                                     | [SUBSTRATE] |
| :-----: | :----------------------------------------- | :---------: |
|  [01]   | `DNSControl/dnscontrol`                    |     No      |
|  [02]   | `octodns/octodns`                          |     No      |
|  [03]   | `octodns/octodns-cloudflare`               |     No      |
|  [04]   | `kubernetes-sigs/external-dns`             |     No      |
|  [05]   | `cloudflare/terraform-provider-cloudflare` |     Yes     |
|  [06]   | `cloudflare/cloudflare-go`                 |     No      |
|  [07]   | `cloudflare/cloudflare-rs`                 |     No      |
|  [08]   | `libdns/libdns`                            |     No      |
|  [09]   | `AnalogJ/lexicon`                          |     No      |
|  [10]   | `desec-io/desec-stack`                     |     Yes     |
|  [11]   | Cloudflare DNS API                         |     Yes     |
|  [12]   | Route 53, Google Cloud DNS, Azure DNS      |     Yes     |
|  [13]   | DigitalOcean DNS, Bunny DNS                |     Yes     |
|  [14]   | `PowerDNS/pdns`                            |     No      |
|  [15]   | `hickory-dns/hickory-dns`                  |   Linked    |
|  [16]   | `stalwartlabs/mail-auth`                   |   Linked    |
|  [17]   | `domainaware/checkdmarc`                   |     No      |

Mechanism and worth mining of each peer:
- `DNSControl/dnscontrol`:
  - Mechanism: Zones declared in JS, diffed per record against each provider, pushed by `preview` and `push`
  - Worth mining: Record-level diff and change ordering `pkg/diff2/analyze.go`, `ordering.go`; records left alone `pkg/diff2/handsoff.go` (`IGNORE`, `NO_PURGE`, safety check); SPF flattening `pkg/spflib/flatten.go`
- `octodns/octodns`:
  - Mechanism: Zones in YAML synced source to target providers, a plan refused past a change threshold
  - Worth mining: Plan safety threshold `octodns/provider/plan.py`; TXT ownership `octodns/processor/ownership.py`; processors as a pipeline `octodns/processor/base.py`, `spf.py`, `acme.py`
- `octodns/octodns-cloudflare`:
  - Mechanism: octoDNS target over Cloudflare's API, proxied flag and TTL floors
  - Worth mining: How Cloudflare's proxied records and TTL 1 map onto a generic record
- `kubernetes-sigs/external-dns`:
  - Mechanism: Controller reading Services and Gateway routes, writing records it owns by TXT registry
  - Worth mining: Ownership by TXT with owner id and migration `registry/txt/registry.go`; conflict rules `plan/conflict.go`; policies `plan/policy.go` (`sync`, `upsert-only`, `create-only`)
- `cloudflare/terraform-provider-cloudflare`:
  - Mechanism: OpenTofu resources `cloudflare_dns_record` and batch records over API v4
  - Worth mining: The provider Zirbana's `vendor` driver already drives for records
- `cloudflare/cloudflare-go`:
  - Mechanism: Stainless-generated SDK of the whole v4 API
  - Worth mining: Batch DNS endpoint and its field names, the shape a Rust client decodes
- `cloudflare/cloudflare-rs`:
  - Mechanism: Hand-written Rust client of part of API v4
  - Worth mining: Nothing current: last release predates API v4's batch records
- `libdns/libdns`:
  - Mechanism: Four Go interfaces (`RecordGetter`, `RecordAppender`, `RecordSetter`, `RecordDeleter`) every provider implements
  - Worth mining: The smallest provider contract across 80+ DNS providers, read before Zirbana shapes a zone vendor's trait
- `AnalogJ/lexicon`:
  - Mechanism: One CLI over 100+ providers' APIs
  - Worth mining: Provider breadth, nothing of design
- `desec-io/desec-stack`:
  - Mechanism: Free DNSSEC hosting with RRset bulk writes and scoped tokens
  - Worth mining: Token policies by subname and type, and bulk RRset `PATCH` [S16]; wildcard scopes are absent [S16]
- Cloudflare DNS API:
  - Mechanism: Zones, records, batch writes, proxied flag
  - Worth mining: Records and the batch call `DESIGN.md` 15.6 names
- Route 53, Google Cloud DNS, Azure DNS:
  - Mechanism: Each cloud's zone API
  - Worth mining: Hosted forms of a zone vendor's module
- DigitalOcean DNS, Bunny DNS:
  - Mechanism: Each vendor's zone API
  - Worth mining: Hosted forms of a zone vendor's module
- `PowerDNS/pdns`:
  - Mechanism: Authoritative server with SQL and API backends
  - Worth mining: Self-hosted authoritative DNS, which no company of the ten runs in a first year
- `hickory-dns/hickory-dns`:
  - Mechanism: Rust DNS protocol, resolver, and authoritative server with in-memory, file, and SQLite stores
  - Worth mining: In-memory zone handler `crates/server/src/store/in_memory/inner.rs`, catalog `crates/server/src/zone_handler/catalog.rs`: an `internal` answerer inside the engine's own daemon
- `stalwartlabs/mail-auth`:
  - Mechanism: Rust DKIM signing and verification, SPF, DMARC, ARC
  - Worth mining: DKIM key generation and record text for `mail.<zone>`, and the relay's check of received mail
- `domainaware/checkdmarc`:
  - Mechanism: Checks SPF, DMARC, MX, and DNSSEC of a domain
  - Worth mining: The checks a `plan` runs on a zone's mail records before a send

### [02.3]-[TAKE]

- Ownership of each record a writer stated, so a zone shared with a person's own records keeps them
  - Peers: external-dns's TXT registry, octoDNS's ownership processor, DNSControl's `IGNORE` and `NO_PURGE`
- Plan that refuses a change touching more than a share of a zone's records: octoDNS's update and delete thresholds
- Records changed in an order that never leaves a name without an answer: DNSControl's `pkg/diff2/ordering.go`
- SPF flattened under the ten-lookup limit when a zone holds more than one sender: DNSControl's `pkg/spflib`
- Provider contract of four operations: libdns
- Bulk writes over per-record calls, since deSEC limits writes and re-signs a zone per write [S16]: deSEC and Cloudflare's batch endpoint

### [02.4]-[GAPS]

- No peer derives records from routes, a directory, a relay, and a mail domain of one definition; each takes records as typed input
- No peer moves a host between edge forms (A records to a Tunnel CNAME and back) as one derived move with a keep-serving hour
- `external-dns` owns by TXT records beside each name, which doubles the zone and leaks owner ids
  - Zirbana's store records ownership without writing a second record
- DNSControl and octoDNS hold one zone file per run and no lock across concurrent runs; Zirbana's unit lock in the store covers it
- None writes DKIM keys it generated itself; each takes key text from the mail vendor

### [02.5]-[ZIRBANA]

- Strongest peer: DNSControl for diff and ordering, external-dns for ownership
- Substrate: Cloudflare's API through `cloudflare/terraform-provider-cloudflare` v5.29.0, as `phase-07-plan.md` slice S4 plans
- Zirbana builds:
  - Records derived from routes, directory, relay, and mail domain
  - Ownership in its store; a change threshold at `plan`; moves between edge forms
- Built code reshaped: `crates/providers/src/cloudflare.rs` holds `Zone` alone and no record type; phase [07] slice [01] adds records, and a change threshold and ownership enter it

## [03]-[CERTIFICATES]

### [03.1]-[INVENTORY]

| [INDEX] | [PEER]                         | [FORM]                   | [LICENSE]         |
| :-----: | :----------------------------- | :----------------------- | :---------------- |
|  [01]   | `djc/instant-acme`             | Rust crate               | Apache-2.0        |
|  [02]   | `FlorianUekermann/rustls-acme` | Rust crate               | Apache-2.0 OR MIT |
|  [03]   | `nginx/nginx-acme`             | Rust nginx module        | Apache-2.0        |
|  [04]   | `go-acme/lego`                 | Go library and binary    | MIT               |
|  [05]   | `caddyserver/certmagic`        | Go library               | Apache-2.0        |
|  [06]   | `cert-manager/cert-manager`    | Kubernetes controller    | Apache-2.0        |
|  [07]   | `certbot/certbot`              | Python binary            | Apache-2.0        |
|  [08]   | `acmesh-official/acme.sh`      | Shell script             | GPL-3.0           |
|  [09]   | `smallstep/certificates`       | Go private CA with ACME  | Apache-2.0        |
|  [10]   | `letsencrypt/pebble`           | Go test ACME server      | MPL-2.0           |
|  [11]   | `rustls/rcgen`                 | Rust crate               | MIT OR Apache-2.0 |
|  [12]   | `cloudflare/cfssl`             | Go PKI toolkit           | BSD-2-Clause      |
|  [13]   | `FiloSottile/mkcert`           | Go binary, local CA      | BSD-3-Clause      |
|  [14]   | Traefik's ACME provider        | Inside `traefik/traefik` | MIT               |
|  [15]   | Let's Encrypt                  | Hosted ACME CA           | Service           |

Release and activity of each peer:

| [INDEX] | [PEER]                         | [RELEASE]                                           | [ACTIVITY] |
| :-----: | :----------------------------- | :-------------------------------------------------- | :--------- |
|  [01]   | `djc/instant-acme`             | `0.8.5`, 2026-02-24                                 | Slowed     |
|  [02]   | `FlorianUekermann/rustls-acme` | `0.15.4`, 2026-08-11 (crates.io)                    | Maintained |
|  [03]   | `nginx/nginx-acme`             | `v0.4.2`, 2026-11-09                                | Maintained |
|  [04]   | `go-acme/lego`                 | `v5.8.1`, 2026-11-28                                | Maintained |
|  [05]   | `caddyserver/certmagic`        | `v0.25.6`, 2026-09-30                               | Maintained |
|  [06]   | `cert-manager/cert-manager`    | `v1.21.3`, 2026-10-23 + `v1.22.0-alpha.0`           | Maintained |
|  [07]   | `certbot/certbot`              | `v5.10.0`, 2026-11-10                               | Maintained |
|  [08]   | `acmesh-official/acme.sh`      | `3.1.7`, 2026-11-19                                 | Maintained |
|  [09]   | `smallstep/certificates`       | `v0.30.2`, 2026-03-23                               | Slowed     |
|  [10]   | `letsencrypt/pebble`           | `v2.10.3`, 2026-11-11                               | Maintained |
|  [11]   | `rustls/rcgen`                 | `v0.14.10`, 2026-08-28                              | Maintained |
|  [12]   | `cloudflare/cfssl`             | `v1.7.2`, 2026-11-19                                | Maintained |
|  [13]   | `FiloSottile/mkcert`           | `v1.4.4`, 2022-04-26                                | Dormant    |
|  [14]   | Traefik's ACME provider        | `v3.8.0`, 2026-11-23                                | Maintained |
|  [15]   | Let's Encrypt                  | Profiles `classic`, `tlsserver`, `shortlived` [S07] | Maintained |

### [03.2]-[MINING]

| [INDEX] | [PEER]                         | [SUBSTRATE] |
| :-----: | :----------------------------- | :---------: |
|  [01]   | `djc/instant-acme`             |   Linked    |
|  [02]   | `FlorianUekermann/rustls-acme` |     No      |
|  [03]   | `nginx/nginx-acme`             |     No      |
|  [04]   | `go-acme/lego`                 |     No      |
|  [05]   | `caddyserver/certmagic`        |     No      |
|  [06]   | `cert-manager/cert-manager`    |     No      |
|  [07]   | `certbot/certbot`              |     No      |
|  [08]   | `acmesh-official/acme.sh`      |     No      |
|  [09]   | `smallstep/certificates`       |     No      |
|  [10]   | `letsencrypt/pebble`           |     Yes     |
|  [11]   | `rustls/rcgen`                 |   Linked    |
|  [12]   | `cloudflare/cfssl`             |     No      |
|  [13]   | `FiloSottile/mkcert`           |     No      |
|  [14]   | Traefik's ACME provider        |     No      |
|  [15]   | Let's Encrypt                  |     Yes     |

Mechanism and worth mining of each peer:
- `djc/instant-acme`:
  - Mechanism: Async RFC 8555 client: account, order, authorizations, finalize, with ARI and profiles
  - Worth mining: `src/order.rs` (`poll_ready`, `poll_certificate`, `RetryPolicy`), `src/types.rs` (`RenewalInfo`, `SuggestedWindow`, `ProfileMeta`), `src/account.rs`
- `FlorianUekermann/rustls-acme`:
  - Mechanism: TLS-ALPN-01 inside a rustls acceptor, certificates cached by a trait
  - Worth mining: Cache trait `src/cache.rs` and `src/caches/composite.rs`; nothing for DNS-01
- `nginx/nginx-acme`:
  - Mechanism: nginx orders its own certificates by HTTP-01 and TLS-ALPN-01, state in a shared zone
  - Worth mining: Issuer and order state `src/state/issuer.rs`, `src/conf/order.rs`: the nginx member orders its own unless the engine's certificate is written
- `go-acme/lego`:
  - Mechanism: ACME client with 180+ DNS-01 providers, CNAME following, propagation precheck
  - Worth mining: CNAME delegation `challenge/dns01/client_cname.go`; propagation check against authoritative servers `challenge/dns01/dns_challenge_precheck.go`, `client_nameservers.go`; ARI `acme/api/certificate_renewal.go`
- `caddyserver/certmagic`:
  - Mechanism: Certificate cache, renewal loop, on-demand issuance, storage with a distributed lock
  - Worth mining: Renewal and ARI queue `maintain.go` (`RenewManagedCertificates`, `updateARI`); `Locker` with fencing tokens `storage.go`; issuer fallback `config.go`; rate limiter `ratelimiter.go`
- `cert-manager/cert-manager`:
  - Mechanism: Certificate, CertificateRequest, Order, Challenge resources reconciled by controllers
  - Worth mining: Split of trigger, key manager, request manager, issuing, readiness `pkg/controller/certificates/*/`; DNS-01 waits `pkg/issuer/acme/dns/util/wait.go`
- `certbot/certbot`:
  - Mechanism: Interactive and scripted client with installers per web server
  - Worth mining: Profile flag `--preferred-profile` and IP certificates [S08]
- `acmesh-official/acme.sh`:
  - Mechanism: Shell client over many DNS APIs
  - Worth mining: Nothing beyond lego
- `smallstep/certificates`:
  - Mechanism: Private CA serving ACME, OIDC, cloud identity, SSH, and Nebula provisioners
  - Worth mining: Provisioner model `authority/provisioner/provisioner.go`, `claims.go`, `policy.go`; ACME server `acme/order.go`: device and partner mTLS of companies [04] and [05]
- `letsencrypt/pebble`:
  - Mechanism: Test ACME server with random delays and refusals
  - Worth mining: Stands for Let's Encrypt in every live case of renewal
- `rustls/rcgen`:
  - Mechanism: X.509 and CSR generation in Rust
  - Worth mining: CSR for `finalize`, a route's `ca` and device CA in tests
- `cloudflare/cfssl`:
  - Mechanism: Signing, bundling, and a CA server
  - Worth mining: Bundle building; superseded by step-ca for a served CA
- `FiloSottile/mkcert`:
  - Mechanism: Local CA installed into trust stores
  - Worth mining: How a Mac's and Linux's trust stores take a root, if `local` ever serves TLS
- Traefik's ACME provider:
  - Mechanism: Per-instance ACME over lego, `acme.json` per instance, no shared store in open source
  - Worth mining: `pkg/provider/acme/provider.go`, `local_store.go`: the failure `DESIGN.md` 15.6 measured (2 instances, one 403)
- Let's Encrypt:
  - Mechanism: Public CA; 160-hour `shortlived` and 45-day `tlsserver` profiles, ARI-exempt renewals
  - Worth mining: Profile choice per host, and lifetimes falling to 200 days from 2026-03-15, 100 from 2027-03-15, 47 from 2029-03-15 [S09]

### [03.3]-[TAKE]

- One orderer per name across machines, under a lock with a fencing token: certmagic's `Locker`, which is Zirbana's unit lock in the store
- Renewal driven by ACME Renewal Information, with the window refreshed on its own queue: certmagic's `maintain.go`, lego's ARI client, instant-acme's `RenewalInfo`
- DNS-01 through a CNAME to a delegated zone, so a token reaches only `_acme-challenge`: lego's `client_cname.go`
- Propagation checked at each authoritative server before `ready`: lego's precheck, cert-manager's `wait.go`
- Controllers split by stage (trigger, key, request, issue, ready): cert-manager, whose stages map onto `tend` steps
- Private CA with provisioners per kind of caller: step-ca, for device certificates and partner mTLS

### [03.4]-[GAPS]

- Every proxy peer (Traefik, Caddy, kamal-proxy, nginx-acme) orders per instance, so 2 machines order twice
  - Only certmagic shares storage, and only across Caddy instances
- No client picks a certificate profile from the route that needs it; each takes one flag per process
- `cert-manager` lives only in Kubernetes, and the cluster baseline holds none, since the engine orders every certificate
- None writes one certificate to machines and to a cluster's Secrets from one record
- Lifetimes falling to 47 days by 2029 [S09] make renewal a `tend` step every week, which no one-machine peer schedules under a cross-machine lock

### [03.5]-[ZIRBANA]

- Strongest peer: certmagic for renewal and locking, lego for DNS-01
- Substrate: `instant-acme` linked, Let's Encrypt as CA, Pebble in tests
- Zirbana builds: one order per name under the store's lock, ARI-driven renewal as a `tend` step, a profile per host, writes to every proxy and Secret
- Built code reshaped: nothing built; phase [07] slice [07] (S12 Routes) adds `instant-acme` 0.8.5, whose `ProfileMeta` and `RenewalInfo` the slice reads

## [04]-[EDGE_AND_ROUTES]

### [04.1]-[INVENTORY]

| [INDEX] | [PEER]                        | [FORM]                                       | [LICENSE]                         |
| :-----: | :---------------------------- | :------------------------------------------- | :-------------------------------- |
|  [01]   | `traefik/traefik`             | Go binary, image                             | MIT                               |
|  [02]   | `caddyserver/caddy`           | Go binary, image                             | Apache-2.0                        |
|  [03]   | `cloudflare/pingora`          | Rust framework crates                        | Apache-2.0                        |
|  [04]   | `memorysafety/river`          | Rust binary over Pingora                     | Apache-2.0                        |
|  [05]   | `vicanso/pingap`              | Rust binary over Pingora                     | Apache-2.0                        |
|  [06]   | `junkurihara/rust-rpxy`       | Rust binary and library                      | MIT                               |
|  [07]   | `ferronweb/ferron`            | Rust web server                              | MIT                               |
|  [08]   | `sozu-proxy/sozu`             | Rust binary                                  | AGPL-3.0                          |
|  [09]   | `basecamp/kamal-proxy`        | Go binary                                    | MIT                               |
|  [10]   | `envoyproxy/envoy`            | C++ binary                                   | Apache-2.0                        |
|  [11]   | `envoyproxy/gateway`          | Go controller, standalone mode               | Apache-2.0                        |
|  [12]   | `haproxy/haproxy`             | C binary                                     | GPL-2.0 with LGPL headers         |
|  [13]   | `nginx/nginx`                 | C binary                                     | BSD-2-Clause                      |
|  [14]   | `webserver-llc/angie`         | C binary, nginx fork                         | BSD-2-Clause                      |
|  [15]   | `nginx/nginx-gateway-fabric`  | Go controller                                | Apache-2.0                        |
|  [16]   | `kubernetes-sigs/gateway-api` | Kubernetes API standard                      | Apache-2.0                        |
|  [17]   | `kgateway-dev/kgateway`       | Go controller over Envoy                     | Apache-2.0                        |
|  [18]   | `projectcontour/contour`      | Go controller over Envoy                     | Apache-2.0                        |
|  [19]   | `istio/istio`                 | Mesh and Gateway API                         | Apache-2.0                        |
|  [20]   | `cilium/cilium`               | CNI over eBPF with Gateway API               | Apache-2.0                        |
|  [21]   | `apache/apisix`               | Lua API gateway on OpenResty                 | Apache-2.0                        |
|  [22]   | `Kong/kong`                   | Lua API gateway on OpenResty                 | Apache-2.0                        |
|  [23]   | `cloudflare/cloudflared`      | Go binary                                    | Apache-2.0                        |
|  [24]   | `fosrl/pangolin`              | TypeScript server over Traefik and WireGuard | AGPL-3.0 and Fossorial Commercial |
|  [25]   | `fatedier/frp`                | Go tunnel                                    | Apache-2.0                        |
|  [26]   | `rathole-org/rathole`         | Rust tunnel                                  | Apache-2.0                        |
|  [27]   | `openziti/zrok`               | Go tunnel over OpenZiti                      | Apache-2.0                        |
|  [28]   | Tailscale Funnel, ngrok       | Hosted tunnels                               | Service                           |
|  [29]   | Cloud load balancers          | Hosted API                                   | Service                           |

Row [29] covers the load balancers of DigitalOcean, AWS, Google, Azure, and bunny.net.

Release and activity of each peer:

| [INDEX] | [PEER]                        | [RELEASE]                        | [ACTIVITY] |
| :-----: | :---------------------------- | :------------------------------- | :--------- |
|  [01]   | `traefik/traefik`             | `v3.8.0`, 2026-11-23             | Maintained |
|  [02]   | `caddyserver/caddy`           | `v2.11.9`, 2026-11-05            | Maintained |
|  [03]   | `cloudflare/pingora`          | `0.9.1`, 2026-11-03              | Maintained |
|  [04]   | `memorysafety/river`          | `v0.5.0`, 2024-08-30             | Dormant    |
|  [05]   | `vicanso/pingap`              | `v0.16.2`, 2026-11-08            | Maintained |
|  [06]   | `junkurihara/rust-rpxy`       | `0.14.1`, 2026-11-20             | Maintained |
|  [07]   | `ferronweb/ferron`            | `3.0.0-rc.11`, 2026-11-08 (pre)  | Maintained |
|  [08]   | `sozu-proxy/sozu`             | `2.3.7`, 2026-11-24              | Maintained |
|  [09]   | `basecamp/kamal-proxy`        | `v0.10.3` (tag), 2026-11-16      | Maintained |
|  [10]   | `envoyproxy/envoy`            | `v1.40.2`, 2026-10-27            | Maintained |
|  [11]   | `envoyproxy/gateway`          | `v1.10.0`, 2026-11-06            | Maintained |
|  [12]   | `haproxy/haproxy`             | `v3.4.0` (tag), 2026-06-03 [S11] | Maintained |
|  [13]   | `nginx/nginx`                 | `1.31.10`, 2026-11-23            | Maintained |
|  [14]   | `webserver-llc/angie`         | `1.12.6`, 2026-11-26             | Maintained |
|  [15]   | `nginx/nginx-gateway-fabric`  | `v2.9.1`, 2026-11-23             | Maintained |
|  [16]   | `kubernetes-sigs/gateway-api` | `v1.7.0`, 2026-10-29             | Maintained |
|  [17]   | `kgateway-dev/kgateway`       | `v2.5.2`, 2026-11-13             | Maintained |
|  [18]   | `projectcontour/contour`      | `v1.33.8`, 2026-10-31            | Maintained |
|  [19]   | `istio/istio`                 | `1.32.0`, 2026-11-09             | Maintained |
|  [20]   | `cilium/cilium`               | `v1.20.5`, 2026-11-17            | Maintained |
|  [21]   | `apache/apisix`               | `3.21.0`, 2026-11-19             | Maintained |
|  [22]   | `Kong/kong`                   | `3.9.5`, 2026-11-19              | Maintained |
|  [23]   | `cloudflare/cloudflared`      | `2026.11.2`, 2026-11-23          | Maintained |
|  [24]   | `fosrl/pangolin`              | `1.27.1`, 2026-11-20             | Maintained |
|  [25]   | `fatedier/frp`                | `v0.72.0`, 2026-11-04            | Maintained |
|  [26]   | `rathole-org/rathole`         | `v0.5.0`, 2023-10-01             | Slowed     |
|  [27]   | `openziti/zrok`               | `v2.0.11`, 2026-11-19            | Maintained |
|  [28]   | Tailscale Funnel, ngrok       | Service                          | Maintained |
|  [29]   | Cloud load balancers          | Service                          | Maintained |

### [04.2]-[MINING]

| [INDEX] | [PEER]                        |               [SUBSTRATE]               |
| :-----: | :---------------------------- | :-------------------------------------: |
|  [01]   | `traefik/traefik`             |                   Yes                   |
|  [02]   | `caddyserver/caddy`           |        Yes, as the second member        |
|  [03]   | `cloudflare/pingora`          | Linked, if Zirbana builds its own proxy |
|  [04]   | `memorysafety/river`          |                   No                    |
|  [05]   | `vicanso/pingap`              |                   No                    |
|  [06]   | `junkurihara/rust-rpxy`       |                   No                    |
|  [07]   | `ferronweb/ferron`            |                   No                    |
|  [08]   | `sozu-proxy/sozu`             |                   No                    |
|  [09]   | `basecamp/kamal-proxy`        |                   No                    |
|  [10]   | `envoyproxy/envoy`            |   Yes, under a Gateway implementation   |
|  [11]   | `envoyproxy/gateway`          |   Yes, as a cluster member candidate    |
|  [12]   | `haproxy/haproxy`             |                   No                    |
|  [13]   | `nginx/nginx`                 |               Yes, member               |
|  [14]   | `webserver-llc/angie`         |                   No                    |
|  [15]   | `nginx/nginx-gateway-fabric`  |               Yes, member               |
|  [16]   | `kubernetes-sigs/gateway-api` |                   Yes                   |
|  [17]   | `kgateway-dev/kgateway`       |                   No                    |
|  [18]   | `projectcontour/contour`      |                   No                    |
|  [19]   | `istio/istio`                 |                   No                    |
|  [20]   | `cilium/cilium`               |                   No                    |
|  [21]   | `apache/apisix`               |                   No                    |
|  [22]   | `Kong/kong`                   |                   No                    |
|  [23]   | `cloudflare/cloudflared`      |                   Yes                   |
|  [24]   | `fosrl/pangolin`              |                   No                    |
|  [25]   | `fatedier/frp`                |                   No                    |
|  [26]   | `rathole-org/rathole`         |                   No                    |
|  [27]   | `openziti/zrok`               |                   No                    |
|  [28]   | Tailscale Funnel, ngrok       |              Yes, as forms              |
|  [29]   | Cloud load balancers          |              Yes, as forms              |

Mechanism and worth mining of each peer:
- `traefik/traefik`:
  - Mechanism: Providers (file, Docker, Kubernetes, Gateway API) feed one dynamic model of routers, services, middlewares
  - Worth mining: Balancers `pkg/server/service/loadbalancer/{wrr,hrw,leasttime,failover,mirror}/`; checks `pkg/healthcheck/healthcheck.go` (servers start healthy); file watch `pkg/provider/file/file.go`; Redis rate limit `pkg/middlewares/ratelimiter/redis_limiter.go`
- `caddyserver/caddy`:
  - Mechanism: One JSON config loaded atomically through an admin API, modules by ID, certmagic for TLS
  - Worth mining: Atomic load with rollback `admin.go`, `caddyconfig/load.go`; active and passive checks `modules/caddyhttp/reverseproxy/healthchecks.go`; selection policies `selectionpolicies.go`; dynamic upstreams `upstreams.go`
- `cloudflare/pingora`:
  - Mechanism: Rust library: a `ProxyHttp` trait a program implements per phase, with pools, balancing, checks
  - Worth mining: Phases `pingora-proxy/src/proxy_trait.rs`; checks and discovery `pingora-load-balancing/src/health_check.rs`, `discovery.rs`, `background.rs`; consistent hashing `selection/consistent.rs`; limits `pingora-limits/src/rate.rs`, `inflight.rs`
- `memorysafety/river`:
  - Mechanism: Config-driven proxy over Pingora, KDL and TOML
  - Worth mining: How a declarative file maps onto Pingora: `source/river/src/config/internal.rs`, `proxy/request_selector.rs`, `proxy/rate_limiting/`
- `vicanso/pingap`:
  - Mechanism: Pingora proxy with TOML config, ACME, plugins, admin UI
  - Worth mining: A maintained River: how ACME and hot reload sit on Pingora
- `junkurihara/rust-rpxy`:
  - Mechanism: Rust proxy with ACME (TLS-ALPN-01), HTTP/3, sticky cookies, health checks
  - Worth mining: `rpxy-lib/src/backend/health_check/checker.rs`, `counter.rs`; certificate reload `rpxy-certs/src/reloader_service.rs`; ACME manager `rpxy-acme/src/manager.rs`
- `ferronweb/ferron`:
  - Mechanism: Rust web server with automatic TLS
  - Worth mining: Its Coraza binding (section 08 row [06])
- `sozu-proxy/sozu`:
  - Mechanism: Rust proxy reconfigured live over a Unix socket of protobuf commands, workers handed sockets
  - Worth mining: Command protocol and state `command/src/state.rs`, `request.rs`, `scm_socket.rs` (listener hand-off); trie router `lib/src/router/pattern_trie.rs`; retry `lib/src/retry.rs`
- `basecamp/kamal-proxy`:
  - Mechanism: Deploy command blocks until a target's check passes, switches traffic, drains the old
  - Worth mining: Gate and drain `internal/server/target.go`, `service.go`, `rollout_controller.go`, `pause_controller.go`; ACME `cert.go`, `tls_on_demand.go`
- `envoyproxy/envoy`:
  - Mechanism: xDS-configured L4/L7 proxy
  - Worth mining: Outlier detection and retry budgets, the design behind passive checks
- `envoyproxy/gateway`:
  - Mechanism: Gateway API translated to xDS, also run outside Kubernetes
  - Worth mining: Translator `internal/gatewayapi/translator.go`, `route.go`, `listener.go`, `tls.go`; host mode `internal/infrastructure/host/proxy_infra.go`
- `haproxy/haproxy`:
  - Mechanism: Event-driven L4/L7 balancer, runtime API, ACME since 3.2
  - Worth mining: Runtime server state over its socket; expanded ACME in 3.3 [S11]
- `nginx/nginx`:
  - Mechanism: Event-driven server, reload by signal
  - Worth mining: `server` block reload the nginx member already uses
- `webserver-llc/angie`:
  - Mechanism: nginx fork with built-in ACME and an API
  - Worth mining: Built-in ACME and dynamic upstreams in an nginx
- `nginx/nginx-gateway-fabric`:
  - Mechanism: Gateway API over nginx
  - Worth mining: Member named by `DESIGN.md` 15.4 under `'cluster'`
- `kubernetes-sigs/gateway-api`:
  - Mechanism: `Gateway`, `HTTPRoute`, `TLSRoute`, `ListenerSet`, `BackendTLSPolicy` as the routing standard
  - Worth mining: Resource model a route row maps onto under `'cluster'`
- `kgateway-dev/kgateway`:
  - Mechanism: Gateway API over Envoy
  - Worth mining: Conformance reports, nothing of design beyond row [11]
- `projectcontour/contour`:
  - Mechanism: `HTTPProxy` and Gateway API over Envoy
  - Worth mining: Delegation of route ownership between teams
- `istio/istio`:
  - Mechanism: Mesh with Gateway API
  - Worth mining: Ambient mode, outside a first year
- `cilium/cilium`:
  - Mechanism: eBPF data path with Gateway API
  - Worth mining: A CNI choice, outside K3s's flannel
- `apache/apisix`:
  - Mechanism: Routes, plugins, and upstreams in etcd
  - Worth mining: Plugin chain for an API product (company [10])
- `Kong/kong`:
  - Mechanism: Routes, services, plugins in PostgreSQL or declarative
  - Worth mining: Key auth, rate limits per consumer
- `cloudflare/cloudflared`:
  - Mechanism: Outbound QUIC or HTTP/2 connectors to Cloudflare, ingress rules mapping hosts to origins
  - Worth mining: Connector supervision `supervisor/tunnel.go`, `supervisor.go`; ingress rule matching `ingress/rule.go`, `ingress/ingress.go`
- `fosrl/pangolin`:
  - Mechanism: Self-hosted Tunnel: WireGuard sites (`newt`) into a public Traefik, identity-aware access
  - Worth mining: How it writes Traefik's config `server/routers/traefik/`; certificate sync `server/lib/acmeCertSync.ts`: one product over edge, private network, and identity
- `fatedier/frp`:
  - Mechanism: Reverse tunnel client to a public server
  - Worth mining: Nothing beyond `cloudflared`
- `rathole-org/rathole`:
  - Mechanism: Rust reverse tunnel
  - Worth mining: Nothing current
- `openziti/zrok`:
  - Mechanism: Tunnel shares over an identity overlay
  - Worth mining: Shares by identity rather than address
- Tailscale Funnel, ngrok:
  - Mechanism: Public URL to a private service
  - Worth mining: Funnel as an edge form for a machine with no public address
- Cloud load balancers (DigitalOcean, AWS, Google, Azure, bunny.net):
  - Mechanism: Vendor L4/L7 balancers in front of machines
  - Worth mining: Hosted edge forms with health checks and a stable address

### [04.3]-[TAKE]

- Readiness gate before a switch and a drain after it: kamal-proxy's `target.go` and `rollout_controller.go`, which Traefik lacks since its servers start healthy
- Configuration loaded whole and atomically with rollback, never file by file: Caddy's admin API; sozu's command channel
- Passive checks with outlier ejection and retry budgets: Envoy, Caddy's `healthchecks.go`
- Rust proxy whose routing, checks, and limits are code over typed values: Pingora's `ProxyHttp` phases
  - River and pingap show those phases running as config-driven binaries
- Listener hand-off between processes so a proxy upgrade drops no connection: sozu's `scm_socket.rs`
- Distributed rate limit over Valkey: Traefik's `redis_limiter.go` at v3.8.0
- Gateway API as the one route model under `'cluster'`, and Envoy Gateway's host mode as the same translator outside Kubernetes

### [04.4]-[GAPS]

- Traefik's file provider reloads on each file event, so Zirbana stages and renames every file (`DESIGN.md` 15.4)
  - None of Traefik's providers loads a whole configuration atomically
- Traefik starts a server healthy and gates nothing, and its ACME is per instance
  - `kamal-proxy` gates but holds one host's targets and no cross-machine view
- No peer holds a route, its DNS record, its certificate, its firewall port, and its edge form as one value
  - Pangolin comes closest and keeps them in its own database behind a dashboard
- Pingora has no configuration, no ACME, and no file format, and River, the config-driven binary, has had no push since 2024-09-06
- Every Gateway API implementation needs Kubernetes, except Envoy Gateway's host mode

### [04.5]-[ZIRBANA]

- Strongest peer:
  - Traefik as the proxy it runs; kamal-proxy for release gating; Caddy for configuration loading
  - Pingora as the Rust base of a proxy of Zirbana's own
- Substrate: Traefik v3.8.0 and `cloudflared` 2026.11.2; Gateway API v1.7.0 under `'cluster'`
- Owner's call:
  - Keep Traefik as substrate with the engine's gate, drain, and certificates outside it
  - Or build Zirbana's own proxy on Pingora holding gate, drain, failover, certificates, and limits natively
  - River and pingap show such a proxy is a program and not a framework's lack
- Zirbana builds today: the gate and drain of each release, failover across locations, and every certificate, over Traefik's routers
- Built code reshaped:
  - `crates/catalog/src/traefik.rs` (pin, flags, file provider)
  - `crates/drivers/src/share/traefik.rs` (routers file read and written)
  - `crates/planner/src/proxy.rs` (routers)
  - Pingora proxy replaces all 3 and the staged-rename rule of `DESIGN.md` 15.4

## [05]-[PRIVATE_NETWORK_AND_SERVICE_ADDRESSES]

### [05.1]-[INVENTORY]

| [INDEX] | [PEER]                                   | [FORM]                         | [LICENSE]                               |
| :-----: | :--------------------------------------- | :----------------------------- | :-------------------------------------- |
|  [01]   | `tailscale/tailscale`                    | Go daemon, `tsnet` library     | BSD-3-Clause                            |
|  [02]   | `tailscale/tailscale-rs`                 | Rust crate `tailscale`         | BSD-3-Clause                            |
|  [03]   | `tailscale/libtailscale`                 | C library over `tsnet`         | BSD-3-Clause                            |
|  [04]   | `tailscale/terraform-provider-tailscale` | OpenTofu provider              | MIT                                     |
|  [05]   | Tailscale control plane and API          | Hosted API                     | Service                                 |
|  [06]   | `juanfont/headscale`                     | Go control server              | BSD-3-Clause                            |
|  [07]   | `jsiebens/ionscale`                      | Go control server              | BSD-3-Clause                            |
|  [08]   | `netbirdio/netbird`                      | Go client and servers          | BSD-3-Clause, AGPL-3.0 for servers      |
|  [09]   | `slackhq/nebula`                         | Go binary                      | MIT                                     |
|  [10]   | `zerotier/ZeroTierOne`                   | C++ binary                     | MPL-2.0 and source-available `nonfree/` |
|  [11]   | `cloudflare/boringtun`                   | Rust crate                     | BSD-3-Clause                            |
|  [12]   | `DefGuard/defguard`                      | Rust VPN server                | AGPL-3.0 and enterprise directory       |
|  [13]   | `defguard_wireguard_rs`                  | Rust crate                     | Apache-2.0                              |
|  [14]   | `tonarino/innernet`                      | Rust binaries                  | MIT                                     |
|  [15]   | `firezone/firezone`                      | Rust data plane, Elixir portal | Apache-2.0                              |
|  [16]   | `gravitl/netmaker`                       | Go server                      | Apache-2.0 and `pro/`                   |
|  [17]   | `wg-easy/wg-easy`                        | TypeScript server, image       | AGPL-3.0                                |
|  [18]   | `openziti/ziti`                          | Go overlay and SDKs            | Apache-2.0                              |
|  [19]   | `gravitational/teleport`                 | Go access proxy                | AGPL-3.0                                |
|  [20]   | `hashicorp/consul`                       | Go catalog, DNS, mesh          | BUSL-1.1                                |
|  [21]   | `coredns/coredns`                        | Go DNS server                  | Apache-2.0                              |
|  [22]   | `hickory-dns/hickory-dns`                | Rust DNS server and crates     | MIT OR Apache-2.0                       |

Release and activity of each peer:

| [INDEX] | [PEER]                                   | [RELEASE]                        | [ACTIVITY]               |
| :-----: | :--------------------------------------- | :------------------------------- | :----------------------- |
|  [01]   | `tailscale/tailscale`                    | `v1.104.7`, 2026-11-12           | Maintained               |
|  [02]   | `tailscale/tailscale-rs`                 | `v0.7.1`, 2026-11-06             | Maintained, experimental |
|  [03]   | `tailscale/libtailscale`                 | No release                       | Maintained               |
|  [04]   | `tailscale/terraform-provider-tailscale` | `v0.30.0`, 2026-11-13            | Maintained               |
|  [05]   | Tailscale control plane and API          | Services GA 2026-02-19 [S05]     | Maintained               |
|  [06]   | `juanfont/headscale`                     | `v0.29.8`, 2026-11-26            | Maintained               |
|  [07]   | `jsiebens/ionscale`                      | `v0.18.0`, 2025-05-24            | Dormant                  |
|  [08]   | `netbirdio/netbird`                      | `v0.84.0`, 2026-11-27            | Maintained               |
|  [09]   | `slackhq/nebula`                         | `v1.12.0`, 2026-10-29            | Maintained               |
|  [10]   | `zerotier/ZeroTierOne`                   | `1.16.2`, 2026-05-28             | Slowed                   |
|  [11]   | `cloudflare/boringtun`                   | `0.7.1`, 2026-05-01 (crates.io)  | Slowed                   |
|  [12]   | `DefGuard/defguard`                      | `v2.2.1`, 2026-11-27             | Maintained               |
|  [13]   | `defguard_wireguard_rs`                  | `0.12.6`, 2026-11-17 (crates.io) | Maintained               |
|  [14]   | `tonarino/innernet`                      | `v2.0.0`, 2026-07-02             | Maintained               |
|  [15]   | `firezone/firezone`                      | `gateway-1.6.5`, 2026-11-10      | Maintained               |
|  [16]   | `gravitl/netmaker`                       | `v1.8.0`, 2026-11-17             | Maintained               |
|  [17]   | `wg-easy/wg-easy`                        | `v15.5.0`, 2026-10-24            | Maintained               |
|  [18]   | `openziti/ziti`                          | `v1.6.22`, 2026-10-19 + `v2.0.9` | Maintained               |
|  [19]   | `gravitational/teleport`                 | `v18.11.10`, 2026-11-16          | Maintained               |
|  [20]   | `hashicorp/consul`                       | `v2.1.0`, 2026-10-22             | Maintained               |
|  [21]   | `coredns/coredns`                        | `v1.15.0`, 2026-10-21            | Maintained               |
|  [22]   | `hickory-dns/hickory-dns`                | `v0.26.4`, 2026-11-24            | Maintained               |

### [05.2]-[MINING]

| [INDEX] | [PEER]                                   |           [SUBSTRATE]            |
| :-----: | :--------------------------------------- | :------------------------------: |
|  [01]   | `tailscale/tailscale`                    |               Yes                |
|  [02]   | `tailscale/tailscale-rs`                 |  Linked, once it routes subnets  |
|  [03]   | `tailscale/libtailscale`                 |                No                |
|  [04]   | `tailscale/terraform-provider-tailscale` |                No                |
|  [05]   | Tailscale control plane and API          |               Yes                |
|  [06]   | `juanfont/headscale`                     |                No                |
|  [07]   | `jsiebens/ionscale`                      |                No                |
|  [08]   | `netbirdio/netbird`                      |                No                |
|  [09]   | `slackhq/nebula`                         |                No                |
|  [10]   | `zerotier/ZeroTierOne`                   |                No                |
|  [11]   | `cloudflare/boringtun`                   |                No                |
|  [12]   | `DefGuard/defguard`                      |                No                |
|  [13]   | `defguard_wireguard_rs`                  | Linked, only if Tailscale leaves |
|  [14]   | `tonarino/innernet`                      |                No                |
|  [15]   | `firezone/firezone`                      |                No                |
|  [16]   | `gravitl/netmaker`                       |                No                |
|  [17]   | `wg-easy/wg-easy`                        |                No                |
|  [18]   | `openziti/ziti`                          |                No                |
|  [19]   | `gravitational/teleport`                 |                No                |
|  [20]   | `hashicorp/consul`                       |                No                |
|  [21]   | `coredns/coredns`                        |   Yes, as planned per machine    |
|  [22]   | `hickory-dns/hickory-dns`                |              Linked              |

Mechanism and worth mining of each peer:
- `tailscale/tailscale`:
  - Mechanism: WireGuard mesh coordinated by a control plane, DERP relays, grants, Tailscale SSH, local API, `tsnet`
  - Worth mining: Netmap and capability model `tailcfg/tailcfg.go`; embedding `tsnet/tsnet.go`; local API client `client/local/local.go`; Services and Serve `ipn/ipnlocal/serve.go`; tailnet lock `tka/`
- `tailscale/tailscale-rs`:
  - Mechanism: Rust implementation: TCP and UDP sockets on a tailnet, DERP, direct paths; no subnet routes, MagicDNS, or exit nodes [S06]
  - Worth mining: Control client `crates/control_plane/ts_control/`, Noise transport `ts_control_noise/`, data plane `crates/net/ts_dataplane/`; the route by which the engine itself joins a tailnet with no `tailscaled`
- `tailscale/libtailscale`:
  - Mechanism: C ABI over Go `tsnet`
  - Worth mining: Nothing beyond row [02]
- `tailscale/terraform-provider-tailscale`:
  - Mechanism: Resources for keys, ACL, DNS, devices
  - Worth mining: `tailscale_acl` owns a whole policy file, which `DESIGN.md` 15.1 refuses
- Tailscale control plane and API:
  - Mechanism: Policy file with `ETag`, auth keys, OAuth clients, workload identity federation, Services with virtual IPs
  - Worth mining: Services: a name and virtual IPv4 and IPv6 pair served by one or more advertising hosts [S05]
- `juanfont/headscale`:
  - Mechanism: Open control server for Tailscale clients
  - Worth mining: Policy compiler `hscontrol/policy/v2/compiled.go`, `filter.go`; netmap batching `hscontrol/mapper/batcher.go`; node state `hscontrol/state/node_store.go`
- `jsiebens/ionscale`:
  - Mechanism: Control server with OIDC and ACL per tailnet
  - Worth mining: Nothing beyond Headscale
- `netbirdio/netbird`:
  - Mechanism: WireGuard mesh with management, signal, and relay servers, posture checks, routes, DNS
  - Worth mining: Peer DNS forwarder `client/internal/dns/server.go`, `upstream.go`, `handler_chain.go`
- `slackhq/nebula`:
  - Mechanism: Certificate per host from an offline CA carrying name, IPs, and groups; lighthouses; firewall by group
  - Worth mining: Identity in a certificate `cert/cert.go`, `cert/sign.go`; firewall over groups `firewall.go`; lighthouse discovery `lighthouse.go`
- `zerotier/ZeroTierOne`:
  - Mechanism: Layer-2 virtual Ethernet with a network controller
  - Worth mining: Nothing of design for this product
- `cloudflare/boringtun`:
  - Mechanism: Userspace WireGuard
  - Worth mining: A tunnel inside a process with no kernel module
- `DefGuard/defguard`:
  - Mechanism: WireGuard VPN with OIDC sign-in and MFA per connection
  - Worth mining: Operator access gated by identity
- `defguard_wireguard_rs`:
  - Mechanism: Kernel and userspace WireGuard interfaces managed from Rust
  - Worth mining: Interface, peer, and key management in Rust, if a machine's WireGuard is driven directly
- `tonarino/innernet`:
  - Mechanism: WireGuard network with CIDR groups and a central server
  - Worth mining: Address ledger by CIDR `shared/src/types.rs`, `server/src/lib.rs`, the ledger Zirbana keeps in tailnet policy
- `firezone/firezone`:
  - Mechanism: Zero-trust access: resources, policies, gateways, Rust data plane
  - Worth mining: Gateway event loop `rust/gateway/src/eventloop.rs`
- `gravitl/netmaker`:
  - Mechanism: WireGuard mesh manager
  - Worth mining: Nothing beyond NetBird
- `wg-easy/wg-easy`:
  - Mechanism: One-host WireGuard with a web UI
  - Worth mining: Nothing
- `openziti/ziti`:
  - Mechanism: Identity-based overlay; services dialed by name through an SDK, no open ports
  - Worth mining: Service addressing by identity rather than address
- `gravitational/teleport`:
  - Mechanism: Access proxy issuing short-lived SSH, Kubernetes, and database certificates
  - Worth mining: Operator access by short-lived certificate and audit, against Tailscale SSH's `check`
- `hashicorp/consul`:
  - Mechanism: Service catalog, health checks, DNS interface, mesh
  - Worth mining: Catalog with checks feeding DNS `agent/dns.go`, `agent/checks/check.go`; BUSL-1.1 bars shipping it
- `coredns/coredns`:
  - Mechanism: Plugin chain answering names from hosts, files, templates, Kubernetes
  - Worth mining: `plugin/hosts/hostsfile.go`, `plugin/file/reload.go`, `plugin/template/`, `plugin/kubernetes/`
- `hickory-dns/hickory-dns`:
  - Mechanism: Rust authoritative server with in-memory and SQLite stores
  - Worth mining: `crates/server/src/store/in_memory/`, `zone_handler/catalog.rs`: `internal` answered by the engine's own Rust daemon in place of CoreDNS

### [05.3]-[TAKE]

- Netmap as one versioned capability document every node receives: `tailcfg/tailcfg.go`, which Headscale's batcher shows compiled from policy
- Identity carried by the transport, read by `WhoIs`: Tailscale; by certificate groups: Nebula
- Virtual service addresses decoupled from machines: Tailscale Services [S05], OpenZiti
- Address ledger kept by the network's own authority: innernet's CIDRs, which Zirbana keeps as `autoApprovers.routes`
- Joining a tailnet inside a process: `tsnet`, and in Rust `tailscale-rs` [S06]
- Short-lived operator certificates with an audit trail: Teleport

### [05.4]-[GAPS]

- No peer allocates container ranges across more than one backend sharing one tailnet; Zirbana's `If-Match` write of policy is its own
- Tailscale Services balance across advertising hosts with no readiness of a process, so the caller's proxy stays the checker (`DESIGN.md` 15.3)
- `tailscale-rs` routes no subnet and resolves no MagicDNS name today [S06], so machines keep kernel `tailscaled`
- Headscale lacks Services, Funnel, and workload identity federation, and NetBird lacks `WhoIs`
- CoreDNS answers from files the engine writes, which reload on a timer; an answerer inside the engine's daemon reads its record directly

### [05.5]-[ZIRBANA]

- Strongest peer: Tailscale, its control plane and `tailscaled`
- Substrate: `tailscaled` v1.104.7 on machines and CI, Tailscale's API for policy and keys
- Owner's call:
  - CoreDNS per machine as planned, or `internal` answered by `hickory-server` 0.26.4 inside the engine's daemon
  - Engine joining a tailnet through `tailscale-rs` in place of a person's device once it routes subnets
- Zirbana builds: range ledger in policy, tags, grants, SSH rules, names under `internal`
- Built code reshaped: `crates/providers/src/tailscale.rs` holds credential names alone; phase [07] slices [04] (S18) and [05] (S19) build the join and names

## [06]-[SECRETS]

### [06.1]-[INVENTORY]

| [INDEX] | [PEER]                                                      | [FORM]                       | [LICENSE]                      |
| :-----: | :---------------------------------------------------------- | :--------------------------- | :----------------------------- |
|  [01]   | Doppler (`DopplerHQ/cli`)                                   | Hosted API, Go CLI           | Service, CLI Apache-2.0        |
|  [02]   | `DopplerHQ/terraform-provider-doppler`                      | OpenTofu provider            | Apache-2.0                     |
|  [03]   | `Infisical/infisical`                                       | TypeScript server, image     | MIT and `ee/`                  |
|  [04]   | `openbao/openbao`                                           | Go server                    | MPL-2.0                        |
|  [05]   | `hashicorp/vault`                                           | Go server                    | BUSL-1.1, licensor IBM         |
|  [06]   | `getsops/sops`                                              | Go binary                    | MPL-2.0                        |
|  [07]   | `FiloSottile/age`                                           | Go binary and format         | BSD-3-Clause                   |
|  [08]   | `str4d/rage`                                                | Rust crate `age`             | MIT OR Apache-2.0              |
|  [09]   | `1Password/connect`, SDKs, provider                         | Image, Go SDK, provider      | Image proprietary, SDK MIT     |
|  [10]   | `bitwarden/sdk-sm`, `bitwarden/server`                      | Rust SDK, C# server          | Bitwarden SDK License, not OSI |
|  [11]   | `phasehq/console`                                           | Python and TypeScript server | MIT and `ee/`                  |
|  [12]   | `external-secrets/external-secrets`                         | Kubernetes controller        | Apache-2.0                     |
|  [13]   | `bitnami/sealed-secrets`                                    | Kubernetes controller        | Apache-2.0                     |
|  [14]   | `tellerops/teller`                                          | Rust binary                  | Apache-2.0                     |
|  [15]   | `dotenvx/dotenvx`                                           | JavaScript binary            | BSD-3-Clause                   |
|  [16]   | `cyberark/conjur`                                           | Ruby server                  | LGPL-3.0                       |
|  [17]   | `pulumi/esc`                                                | Go CLI and hosted service    | Apache-2.0                     |
|  [18]   | `dani-garcia/vaultwarden`                                   | Rust password manager server | AGPL-3.0                       |
|  [19]   | `spiffe/spire`                                              | Go workload identity         | Apache-2.0                     |
|  [20]   | AWS Secrets Manager, Google Secret Manager, Azure Key Vault | Hosted API                   | Service                        |

Release and activity of each peer:

| [INDEX] | [PEER]                                                      | [RELEASE]                                                    | [ACTIVITY] |
| :-----: | :---------------------------------------------------------- | :----------------------------------------------------------- | :--------- |
|  [01]   | Doppler (`DopplerHQ/cli`)                                   | CLI `3.77.1`, 2026-10-22                                     | Maintained |
|  [02]   | `DopplerHQ/terraform-provider-doppler`                      | `v1.23.2`, 2026-11-17                                        | Maintained |
|  [03]   | `Infisical/infisical`                                       | `v0.167.17`, 2026-11-27                                      | Maintained |
|  [04]   | `openbao/openbao`                                           | `v2.7.3`, 2026-11-19                                         | Maintained |
|  [05]   | `hashicorp/vault`                                           | `v2.2.2`, 2026-11-12                                         | Maintained |
|  [06]   | `getsops/sops`                                              | `v3.13.3`, 2026-07-23                                        | Maintained |
|  [07]   | `FiloSottile/age`                                           | `v1.3.2`, 2026-08-29                                         | Maintained |
|  [08]   | `str4d/rage`                                                | `0.12.1`, 2026-07-14                                         | Maintained |
|  [09]   | `1Password/connect`, SDKs, provider                         | Connect `1.8.4`, 2026-10-21; SDK `v0.4.1`; provider `v3.4.1` | Maintained |
|  [10]   | `bitwarden/sdk-sm`, `bitwarden/server`                      | `rust-v2.1.0`, 2026-05-21; server `v2026.11.1`               | Maintained |
|  [11]   | `phasehq/console`                                           | `v2.82.0`, 2026-11-26                                        | Maintained |
|  [12]   | `external-secrets/external-secrets`                         | `v2.15.0`, 2026-11-10                                        | Maintained |
|  [13]   | `bitnami/sealed-secrets`                                    | `v0.41.2`, 2026-10-26                                        | Maintained |
|  [14]   | `tellerops/teller`                                          | `v2.0.7`, 2024-05-20                                         | Dormant    |
|  [15]   | `dotenvx/dotenvx`                                           | `v2.38.2`, 2026-10-20                                        | Maintained |
|  [16]   | `cyberark/conjur`                                           | `v1.27.0`, 2026-06-16                                        | Slowed     |
|  [17]   | `pulumi/esc`                                                | `v0.26.0`, 2026-07-09                                        | Archived   |
|  [18]   | `dani-garcia/vaultwarden`                                   | `1.37.5`, 2026-11-01                                         | Maintained |
|  [19]   | `spiffe/spire`                                              | `v1.16.0`, 2026-11-05                                        | Maintained |
|  [20]   | AWS Secrets Manager, Google Secret Manager, Azure Key Vault | Service                                                      | Maintained |

### [06.2]-[MINING]

| [INDEX] | [PEER]                                                      |         [SUBSTRATE]         |
| :-----: | :---------------------------------------------------------- | :-------------------------: |
|  [01]   | Doppler (`DopplerHQ/cli`)                                   |             Yes             |
|  [02]   | `DopplerHQ/terraform-provider-doppler`                      |             Yes             |
|  [03]   | `Infisical/infisical`                                       |             No              |
|  [04]   | `openbao/openbao`                                           |             No              |
|  [05]   | `hashicorp/vault`                                           |             No              |
|  [06]   | `getsops/sops`                                              |             No              |
|  [07]   | `FiloSottile/age`                                           |             No              |
|  [08]   | `str4d/rage`                                                |           Linked            |
|  [09]   | `1Password/connect`, SDKs, provider                         |       Yes, as a form        |
|  [10]   | `bitwarden/sdk-sm`, `bitwarden/server`                      | Yes, as a form by API alone |
|  [11]   | `phasehq/console`                                           |             No              |
|  [12]   | `external-secrets/external-secrets`                         |             No              |
|  [13]   | `bitnami/sealed-secrets`                                    |             No              |
|  [14]   | `tellerops/teller`                                          |             No              |
|  [15]   | `dotenvx/dotenvx`                                           |             No              |
|  [16]   | `cyberark/conjur`                                           |             No              |
|  [17]   | `pulumi/esc`                                                |             No              |
|  [18]   | `dani-garcia/vaultwarden`                                   |             No              |
|  [19]   | `spiffe/spire`                                              |             No              |
|  [20]   | AWS Secrets Manager, Google Secret Manager, Azure Key Vault |        Yes, as forms        |

Mechanism and worth mining of each peer:
- Doppler (`DopplerHQ/cli`):
  - Mechanism: Projects of configs per environment, inheritance, service tokens, a download endpoint
  - Worth mining: Config inheritance and fallback file `pkg/controllers/fallback.go`, `pkg/controllers/secrets.go`, `pkg/http/api.go`; the download `crates/drivers/src/secrets.rs` already calls
- `DopplerHQ/terraform-provider-doppler`:
  - Mechanism: Projects, configs, service tokens as resources
  - Worth mining: `doppler_service_token`, which `DESIGN.md` 24.3 uses
- `Infisical/infisical`:
  - Mechanism: Secrets by environment and folder, sync to destinations, rotation, dynamic secrets, references
  - Worth mining: Sync engine `backend/src/services/secret-sync/secret-sync-queue.ts`, `secret-sync-fns.ts`; references `secret-v2-bridge/secret-reference-fns.ts`; rotation `ee/services/secret-rotation-v2/`
- `openbao/openbao`:
  - Mechanism: Barrier-encrypted storage, seal and auto-unseal, leases, dynamic secrets, PKI, transit
  - Worth mining: Lease expiry `internal/vault/expiration.go`; seal manager `internal/vault/seal_manager.go`, `seal_autoseal.go`; dynamic database credentials `internal/builtin/logical/database/`; PKI `internal/builtin/logical/pki/`
- `hashicorp/vault`:
  - Mechanism: Same design as OpenBao
  - Worth mining: Nothing OpenBao lacks; BUSL-1.1 bars shipping it
- `getsops/sops`:
  - Mechanism: Each value of a structured file encrypted under one data key wrapped to age, PGP, or KMS recipients, key groups split by Shamir
  - Worth mining: Key groups and threshold `sops.go`, `config/config.go`; age key source `age/keysource.go`; MAC over the tree `sops.go`; key service `keyservice/server.go`
- `FiloSottile/age`:
  - Mechanism: File format of X25519 and plugin recipients
  - Worth mining: Plugin protocol for hardware-held keys, against `DESIGN.md` 22.6's key-file rule
- `str4d/rage`:
  - Mechanism: Rust implementation of age
  - Worth mining: `age/src/plugin.rs`, `identity.rs`, `ssh.rs`; the crate the store already pins
- `1Password/connect`, SDKs, provider:
  - Mechanism: Vaults and items over a REST server or the hosted API, SDKs on a shared core
  - Worth mining: Operator keys held in 1Password, and the Connect server as a hosted form
- `bitwarden/sdk-sm`, `bitwarden/server`:
  - Mechanism: Projects and machine accounts with access tokens, client-side decryption
  - Worth mining: Licence bars linking the SDK in an Apache or MIT engine
- `phasehq/console`:
  - Mechanism: End-to-end encrypted apps and environments, service tokens
  - Worth mining: Client-side encryption of every value, the server holding ciphertext alone
- `external-secrets/external-secrets`:
  - Mechanism: `ExternalSecret` and `PushSecret` reconciled from 40+ store providers
  - Worth mining: Provider contract `apis/externalsecrets/v1/provider.go`; refresh and ownership `pkg/controllers/externalsecret/`; push direction `pkg/controllers/pushsecret/`
- `bitnami/sealed-secrets`:
  - Mechanism: Secrets encrypted to a controller's key, committed, decrypted in cluster
  - Worth mining: Nothing the age records lack
- `tellerops/teller`:
  - Mechanism: One CLI over many secret stores
  - Worth mining: Nothing current
- `dotenvx/dotenvx`:
  - Mechanism: Encrypted `.env` files, a public key in the file, the private key outside
  - Worth mining: Per-value encryption with the recipient in the file
- `cyberark/conjur`:
  - Mechanism: Policy-as-code secrets server
  - Worth mining: Nothing beyond OpenBao
- `pulumi/esc`:
  - Mechanism: Environments composing secrets from providers
  - Worth mining: Archived
- `dani-garcia/vaultwarden`:
  - Mechanism: Bitwarden-compatible server for people's passwords
  - Worth mining: No machine secret API
- `spiffe/spire`:
  - Mechanism: Workload identity: nodes and workloads attested, short-lived SVIDs issued
  - Worth mining: Attestors `pkg/agent/plugin/workloadattestor/docker/docker.go`, `systemd/systemd.go`; node join `pkg/server/plugin/nodeattestor/jointoken/join_token.go`, `sshpop/sshpop.go`
- AWS Secrets Manager, Google Secret Manager, Azure Key Vault:
  - Mechanism: Each cloud's secret store with IAM
  - Worth mining: Hosted forms of the secret store on each cloud machine vendor

### [06.3]-[TAKE]

- One data key per record wrapped to each recipient, with a threshold of key groups: SOPS, beyond the plain recipient list `DESIGN.md` 22.6 states
- MAC over the whole record so a removed or reordered value is caught: SOPS
- Leases with expiry and revocation for every credential the engine makes: OpenBao's `expiration.go`
- Dynamic database credentials per process start: OpenBao's database backend, beside the share credentials Zirbana already draws
- Sync from the store to each place a value is read (CI secrets, a cluster's Secrets): Infisical's secret sync, External Secrets' `PushSecret`
- Config inheritance with a branch per person: Doppler
- Workload identity by attestation in place of a stored token: SPIRE's Docker and systemd attestors

### [06.4]-[GAPS]

- No peer derives which secrets a plan needs from the definition and refuses a plan lacking one by its first reader, as `DESIGN.md` 22.6 does
- SOPS and age hold no operator list tied to a repository's collaborators; Zirbana's records do
- OpenBao and Infisical are servers a company runs and unseals before anything else starts, the circular start a bare definition refuses
- Hardware-held keys can never decrypt an age file without a plugin, which `DESIGN.md` 22.6 reads as a key file for every operator
  - Plugin protocol of age is the unread alternative

### [06.5]-[ZIRBANA]

- Strongest peer: SOPS for record design, OpenBao for leases and dynamic credentials, Doppler as the hosted form
- Substrate: Doppler's API, the `age` crate, each cloud's secret store as later forms
- Zirbana builds: records sealed by age to operators and CI, plan-time refusal of a missing secret, generated secrets per member
- Built code reshaped: `crates/drivers/src/secrets.rs` (Doppler download alone) and `crates/providers/src/doppler.rs`
  - Phase [R] slice [04] (self-hosted secrets) takes key groups, a record MAC, and leases from this section

## [07]-[USER_IDENTITY]

### [07.1]-[INVENTORY]

| [INDEX] | [PEER]                                                | [FORM]                     | [LICENSE]                        |
| :-----: | :---------------------------------------------------- | :------------------------- | :------------------------------- |
|  [01]   | `zitadel/zitadel`                                     | Go server, image           | AGPL-3.0                         |
|  [02]   | `zitadel/terraform-provider-zitadel`                  | OpenTofu provider          | Apache-2.0                       |
|  [03]   | `keycloak/keycloak`                                   | Java server, image         | Apache-2.0                       |
|  [04]   | `keycloak/terraform-provider-keycloak`                | OpenTofu provider          | Apache-2.0                       |
|  [05]   | `ory/kratos`, `hydra`, `keto`, `oathkeeper`, `polis`  | Go and TypeScript servers  | Apache-2.0                       |
|  [06]   | `kanidm/kanidm`                                       | Rust server                | MPL-2.0                          |
|  [07]   | `sebadob/rauthy`                                      | Rust server                | Apache-2.0                       |
|  [08]   | `goauthentik/authentik`                               | Python server, Go outposts | MIT and `authentik/enterprise/`  |
|  [09]   | `authelia/authelia`                                   | Go server                  | Apache-2.0                       |
|  [10]   | `logto-io/logto`                                      | TypeScript server          | MPL-2.0                          |
|  [11]   | `supertokens/supertokens-core`                        | Java core, SDKs            | Apache-2.0 and `ee/`             |
|  [12]   | `better-auth/better-auth`                             | TypeScript library         | MIT                              |
|  [13]   | `pocket-id/pocket-id`                                 | Go server                  | BSD-2-Clause                     |
|  [14]   | `casdoor/casdoor`                                     | Go server                  | Apache-2.0                       |
|  [15]   | `lldap/lldap`                                         | Rust LDAP server           | GPL-3.0                          |
|  [16]   | `dexidp/dex`                                          | Go federating OIDC server  | Apache-2.0                       |
|  [17]   | `teamhanko/hanko`                                     | Go server, web elements    | AGPL-3.0                         |
|  [18]   | `hexclave/hexclave`, was Stack Auth                   | TypeScript server          | AGPL-3.0 server, MIT clients     |
|  [19]   | `authgear/authgear-server`                            | Go server                  | Apache-2.0                       |
|  [20]   | `supabase/auth`                                       | Go server                  | MIT                              |
|  [21]   | FusionAuth                                            | Image, closed source       | Proprietary, free community plan |
|  [22]   | `anomalyco/openauth`                                  | TypeScript library         | MIT                              |
|  [23]   | `kanidm/webauthn-rs`                                  | Rust crate                 | MPL-2.0                          |
|  [24]   | `ramosbugs/openidconnect-rs`                          | Rust crate                 | MIT                              |
|  [25]   | `openfga/openfga`, `authzed/spicedb`, `cerbos/cerbos` | Go authorization servers   | Apache-2.0                       |
|  [26]   | Hosted directories                                    | Hosted API                 | Service                          |

Row [26] covers Zitadel Cloud, Clerk, WorkOS, Auth0, Stytch, Descope, Kinde, Cognito, and Firebase Auth.

Release and activity of each peer:

| [INDEX] | [PEER]                                                | [RELEASE]                                | [ACTIVITY] |
| :-----: | :---------------------------------------------------- | :--------------------------------------- | :--------- |
|  [01]   | `zitadel/zitadel`                                     | `v4.20.6`, 2026-11-25                    | Maintained |
|  [02]   | `zitadel/terraform-provider-zitadel`                  | `v3.8.8`, 2026-11-17                     | Maintained |
|  [03]   | `keycloak/keycloak`                                   | `26.8.2`, 2026-11-05                     | Maintained |
|  [04]   | `keycloak/terraform-provider-keycloak`                | `v5.11.0`, 2026-11-20                    | Maintained |
|  [05]   | `ory/kratos`, `hydra`, `keto`, `oathkeeper`, `polis`  | `v26.2.0`, 2026-03-20                    | Slowed     |
|  [06]   | `kanidm/kanidm`                                       | `v1.12.2`, 2026-11-26                    | Maintained |
|  [07]   | `sebadob/rauthy`                                      | `v0.37.2`, 2026-10-19                    | Maintained |
|  [08]   | `goauthentik/authentik`                               | `2026.8.7`, 2026-11-25 + `2026.11.0-rc3` | Maintained |
|  [09]   | `authelia/authelia`                                   | `v4.39.28`, 2026-09-17                   | Maintained |
|  [10]   | `logto-io/logto`                                      | `v1.46.0`, 2026-11-05                    | Maintained |
|  [11]   | `supertokens/supertokens-core`                        | `v12.5.1`, 2026-11-27                    | Maintained |
|  [12]   | `better-auth/better-auth`                             | `v1.7.29`, 2026-11-28 + `v1.8.0-beta.12` | Maintained |
|  [13]   | `pocket-id/pocket-id`                                 | `v2.19.3`, 2026-11-15                    | Maintained |
|  [14]   | `casdoor/casdoor`                                     | `v4.32.0`, 2026-11-27                    | Maintained |
|  [15]   | `lldap/lldap`                                         | `v0.6.3`, 2026-04-30                     | Slowed     |
|  [16]   | `dexidp/dex`                                          | `v2.46.1`, 2026-10-21                    | Maintained |
|  [17]   | `teamhanko/hanko`                                     | `backend/v3.2.0`, 2026-11-20             | Maintained |
|  [18]   | `hexclave/hexclave`, was Stack Auth                   | `dashboard-v1.0.137`, 2026-11-12         | Maintained |
|  [19]   | `authgear/authgear-server`                            | `2026-11-19.0`, 2026-11-19               | Maintained |
|  [20]   | `supabase/auth`                                       | `v2.199.0`, 2026-11-25                   | Maintained |
|  [21]   | FusionAuth                                            | `1.71.1`, 2026-11-19 (Docker Hub)        | Maintained |
|  [22]   | `anomalyco/openauth`                                  | `0.4.3`, 2025-03-04                      | Slowed     |
|  [23]   | `kanidm/webauthn-rs`                                  | `0.6.2`, 2026-10-31 (crates.io)          | Maintained |
|  [24]   | `ramosbugs/openidconnect-rs`                          | `4.1.0`, 2026-10-31                      | Maintained |
|  [25]   | `openfga/openfga`, `authzed/spicedb`, `cerbos/cerbos` | `v1.23.0`; `v1.57.1`; `v0.58.0`, 2026-11 | Maintained |
|  [26]   | Hosted directories                                    | Service                                  | Maintained |

Row [05] slowed: code lands at releases alone since July 2026, with 2 releases a year from 2027 [S12].

### [07.2]-[MINING]

| [INDEX] | [PEER]                                                |           [SUBSTRATE]           |
| :-----: | :---------------------------------------------------- | :-----------------------------: |
|  [01]   | `zitadel/zitadel`                                     |               Yes               |
|  [02]   | `zitadel/terraform-provider-zitadel`                  |               No                |
|  [03]   | `keycloak/keycloak`                                   |     Yes, as a second member     |
|  [04]   | `keycloak/terraform-provider-keycloak`                |               No                |
|  [05]   | `ory/kratos`, `hydra`, `keto`, `oathkeeper`, `polis`  |               No                |
|  [06]   | `kanidm/kanidm`                                       | Yes, as a Rust member candidate |
|  [07]   | `sebadob/rauthy`                                      |               No                |
|  [08]   | `goauthentik/authentik`                               |               No                |
|  [09]   | `authelia/authelia`                                   |               No                |
|  [10]   | `logto-io/logto`                                      |               No                |
|  [11]   | `supertokens/supertokens-core`                        |               No                |
|  [12]   | `better-auth/better-auth`                             |               No                |
|  [13]   | `pocket-id/pocket-id`                                 |               No                |
|  [14]   | `casdoor/casdoor`                                     |               No                |
|  [15]   | `lldap/lldap`                                         |               No                |
|  [16]   | `dexidp/dex`                                          |               No                |
|  [17]   | `teamhanko/hanko`                                     |               No                |
|  [18]   | `hexclave/hexclave`, was Stack Auth                   |               No                |
|  [19]   | `authgear/authgear-server`                            |               No                |
|  [20]   | `supabase/auth`                                       |               No                |
|  [21]   | FusionAuth                                            |               No                |
|  [22]   | `anomalyco/openauth`                                  |               No                |
|  [23]   | `kanidm/webauthn-rs`                                  |             Linked              |
|  [24]   | `ramosbugs/openidconnect-rs`                          |             Linked              |
|  [25]   | `openfga/openfga`, `authzed/spicedb`, `cerbos/cerbos` |               No                |
|  [26]   | Hosted directories                                    |          Yes, as forms          |

Mechanism and worth mining of each peer:
- `zitadel/zitadel`:
  - Mechanism: Event-sourced on PostgreSQL: instances, organizations, projects, applications; OIDC, SAML, passkeys, SCIM preview
  - Worth mining: Event store `internal/eventstore/eventstore.go`, `write_model.go`, `unique_constraint.go`; commands `internal/command/project_application_oidc.go`, `user_v2_passkey.go`; SCIM `internal/api/scim/`
- `zitadel/terraform-provider-zitadel`:
  - Mechanism: Resources for orgs, projects, applications, machine users, actions
  - Worth mining: Which objects a definition declares and which a person's console owns; the engine's own calls replace it per `docs/design/identity.md`
- `keycloak/keycloak`:
  - Mechanism: Realms, clients, federation, flows in Java
  - Worth mining: Realm import and export `services/src/main/java/org/keycloak/exportimport/ExportImportManager.java`; 617 MiB idle (`docs/design/identity.md`)
- `keycloak/terraform-provider-keycloak`:
  - Mechanism: Realm and client resources
  - Worth mining: Declared realm surface
- `ory/kratos`, `hydra`, `keto`, `oathkeeper`, `polis`:
  - Mechanism: Headless identity (Kratos), OAuth2 server (Hydra), Zanzibar permissions (Keto), gate (Oathkeeper), SAML and SCIM (Polis)
  - Worth mining: Self-service flows as state machines `selfservice/flow/{login,registration,recovery,settings}/flow.go`, `state.go`; identity schema `identity/identity.go`; open source stated single-tenant [S12]
- `kanidm/kanidm`:
  - Mechanism: One Rust binary: OAuth2 and OIDC, attested passkeys, read-only LDAP, RADIUS, SCIM, replication; no SAML [S14]
  - Worth mining: Replication `server/lib/src/repl/{supplier,consumer,ruv}.rs`; credential update sessions `server/lib/src/idm/credupdatesession.rs`; SCIM `server/lib/src/idm/scim.rs`
- `sebadob/rauthy`:
  - Mechanism: Rust OIDC provider with passkeys, embedded Raft SQLite or PostgreSQL
  - Worth mining: Clients and providers `src/api/src/clients.rs`, `auth_providers.rs`; events `src/api/src/events.rs`
- `goauthentik/authentik`:
  - Mechanism: Flows of stages, providers for OIDC, SAML, LDAP, RADIUS, SCIM
  - Worth mining: Flow and stage model, outposts as separate processes
- `authelia/authelia`:
  - Mechanism: Forward-auth portal and certified OIDC provider over file or LDAP users
  - Worth mining: Forward-auth contract with a proxy
- `logto-io/logto`:
  - Mechanism: OIDC with organizations and enterprise SSO
  - Worth mining: Organization and enterprise connector model
- `supertokens/supertokens-core`:
  - Mechanism: Core service with per-language SDKs and session rotation
  - Worth mining: Refresh-token rotation and theft detection
- `better-auth/better-auth`:
  - Mechanism: Library in the app, plugins for organization, passkey, SSO, SCIM, OAuth provider
  - Worth mining: SCIM server `packages/scim/src/group-provisioning.ts`, `connection-decommission.ts`; organizations `packages/better-auth/src/plugins/organization/index.ts`; `packages/sso`, `packages/oauth-provider`
- `pocket-id/pocket-id`:
  - Mechanism: Passkey-only OIDC, LDAP sync in, SCIM out [S15]
  - Worth mining: `backend/internal/scimsync/`, `webauthn/`, `oidc/`
- `casdoor/casdoor`:
  - Mechanism: Many protocols in one server (OIDC, SAML, CAS, LDAP, SCIM)
  - Worth mining: Breadth alone
- `lldap/lldap`:
  - Mechanism: Light LDAP server for people and groups
  - Worth mining: LDAP as an output for legacy readers
- `dexidp/dex`:
  - Mechanism: OIDC server federating upstream connectors
  - Worth mining: Connector model
- `teamhanko/hanko`:
  - Mechanism: Passkey-first API and elements
  - Worth mining: Passkey enrollment flow
- `hexclave/hexclave`, was Stack Auth:
  - Mechanism: User management with teams and dashboard
  - Worth mining: Nothing beyond Logto
- `authgear/authgear-server`:
  - Mechanism: Auth server with portal
  - Worth mining: Nothing beyond Zitadel
- `supabase/auth`:
  - Mechanism: JWT auth server over PostgreSQL row security
  - Worth mining: Tokens read by database policies
- FusionAuth:
  - Mechanism: Closed server, tenants and applications
  - Worth mining: Nothing open to read
- `anomalyco/openauth`:
  - Mechanism: Issuer library with pluggable providers
  - Worth mining: Nothing current
- `kanidm/webauthn-rs`:
  - Mechanism: WebAuthn relying party in Rust
  - Worth mining: Passkey checks in the engine's live cases of a directory
- `ramosbugs/openidconnect-rs`:
  - Mechanism: OIDC relying party in Rust
  - Worth mining: The engine's token test flow against a directory
- `openfga/openfga`, `authzed/spicedb`, `cerbos/cerbos`:
  - Mechanism: Relationship-based (OpenFGA, SpiceDB) and policy-based (Cerbos) authorization
  - Worth mining: Tenant SaaS (company [02]) permissions, a category `BRIEF.md` 07 does not list
- Zitadel Cloud, Clerk, WorkOS, Auth0, Stytch, Descope, Kinde, Cognito, Firebase Auth:
  - Mechanism: Hosted directories
  - Worth mining: Hosted forms of identity; a free start binds passkeys to a vendor's host (`docs/design/identity.md`)

### [07.3]-[TAKE]

- Event-sourced directory whose events an outside reader can follow: Zitadel's `ListEvents`, which the relay already reads
- Self-service flows as explicit state machines with a state per step: Kratos
- Multi-master replication with a replication update vector in Rust: Kanidm's `repl/`
- SCIM in and out as connections with decommission: Better Auth's `packages/scim`, Pocket ID's SCIM out
- Passkeys as the default login with no password column: Pocket ID, Hanko
- Refresh-token rotation with theft detection: SuperTokens

### [07.4]-[GAPS]

- No server derives its projects, clients, redirects, and audiences from apps' requests; each takes a console or a provider file
- Every directory binds passkeys to its host, so a rename breaks them (`DESIGN.md` 15.5); none plans a host change as a refused move
- No open server holds tenants, SAML, SCIM with groups, and passkeys together at small memory:
  - Zitadel's SCIM is a preview without groups (`docs/design/identity.md`)
  - Kanidm holds no SAML [S14]; Ory's open source is single-tenant [S12]
- Authorization (relations or policies per tenant) has no category in `BRIEF.md` 07, though company [02] meets it in a first year

### [07.5]-[ZIRBANA]

- Strongest peer: Zitadel
- Substrate: Zitadel v4.20.6 as the default member; Keycloak and Kanidm as other members a later phase measures
- Zirbana builds: projects, clients, scopes, and audiences derived per app; mail through the relay; host as a route
- Built code reshaped: nothing built; phase [I] slice [07] builds Zitadel's instance, and authorization is a category question for the owner

## [08]-[HARDENING]

### [08.1]-[INVENTORY]

| [INDEX] | [PEER]                                             | [FORM]                           | [LICENSE]                               |
| :-----: | :------------------------------------------------- | :------------------------------- | :-------------------------------------- |
|  [01]   | `coreruleset/coreruleset`                          | Rule corpus                      | Apache-2.0                              |
|  [02]   | `corazawaf/coraza`                                 | Go WAF library                   | Apache-2.0                              |
|  [03]   | `corazawaf/coraza-caddy`                           | Caddy module                     | Apache-2.0                              |
|  [04]   | `corazawaf/coraza-proxy-wasm`                      | Proxy-Wasm filter for Envoy      | Apache-2.0                              |
|  [05]   | `jcchavezs/coraza-http-wasm-traefik`               | Traefik Wasm plugin              | Apache-2.0                              |
|  [06]   | `ferronweb/coraza-rs`                              | Rust crate `coraza`              | Apache-2.0                              |
|  [07]   | `owasp-modsecurity/ModSecurity`                    | C++ library                      | Apache-2.0                              |
|  [08]   | `bunkerity/bunkerweb`                              | WAF over nginx, image            | AGPL-3.0                                |
|  [09]   | `chaitin/SafeLine`                                 | WAF on its own engine, images    | GPL-3.0                                 |
|  [10]   | `openappsec/openappsec`                            | ML-based WAF attachment          | Apache-2.0                              |
|  [11]   | Cloudflare WAF and rate limiting rules             | Hosted                           | Service                                 |
|  [12]   | `crowdsecurity/crowdsec`                           | Go agent, local API, AppSec      | MIT                                     |
|  [13]   | `crowdsecurity/cs-firewall-bouncer`                | Go nftables bouncer              | MIT                                     |
|  [14]   | `maxlerebourg/crowdsec-bouncer-traefik-plugin`     | Traefik plugin                   | Apache-2.0                              |
|  [15]   | `falcosecurity/falco`                              | C++ eBPF agent                   | Apache-2.0                              |
|  [16]   | `cilium/tetragon`                                  | Go and eBPF agent                | Apache-2.0                              |
|  [17]   | `aquasecurity/tracee`                              | Go eBPF agent                    | Apache-2.0                              |
|  [18]   | `wazuh/wazuh`                                      | C++ agent, manager, indexer      | GPL-2.0, AGPL-3.0 engine                |
|  [19]   | `osquery/osquery`                                  | C++ agent                        | Apache-2.0 or GPL-2.0                   |
|  [20]   | `fail2ban/fail2ban`                                | Python daemon                    | GPL-2.0                                 |
|  [21]   | `boinkor-net/governor`                             | Rust crate                       | MIT                                     |
|  [22]   | `gubernator-io/gubernator`                         | Go distributed rate limiter      | Apache-2.0                              |
|  [23]   | `envoyproxy/ratelimit`                             | Go rate limit service            | Apache-2.0                              |
|  [24]   | Unkey                                              | API keys and rate limits, hosted | Unresolved: `unkeyed/unkey` answers 404 |
|  [25]   | Traefik `RateLimit`                                | Inside `traefik/traefik`         | MIT                                     |
|  [26]   | `CISOfy/lynis`, `aquasecurity/kube-bench`          | Audit scripts                    | GPL-3.0; Apache-2.0                     |
|  [27]   | `aquasecurity/trivy`                               | Go image scanner                 | Apache-2.0                              |
|  [28]   | `gvisor/gvisor`, `kata-containers/kata-containers` | Sandboxed runtimes               | Apache-2.0                              |

Release of each peer:

| [INDEX] | [PEER]                                             | [RELEASE]                                                     |
| :-----: | :------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | `coreruleset/coreruleset`                          | `v4.31.0`, 2026-11-23                                         |
|  [02]   | `corazawaf/coraza`                                 | `v3.8.1`, 2026-10-02                                          |
|  [03]   | `corazawaf/coraza-caddy`                           | `v2.6.2`, 2026-10-08                                          |
|  [04]   | `corazawaf/coraza-proxy-wasm`                      | `0.6.0`, 2025-07-06                                           |
|  [05]   | `jcchavezs/coraza-http-wasm-traefik`               | `v0.3.0`, 2024-10-29 [S13]                                    |
|  [06]   | `ferronweb/coraza-rs`                              | `0.1.0`, 2026-06-11 (crates.io)                               |
|  [07]   | `owasp-modsecurity/ModSecurity`                    | `v3.0.17`, 2026-09-29                                         |
|  [08]   | `bunkerity/bunkerweb`                              | `v1.6.18`, 2026-11-20                                         |
|  [09]   | `chaitin/SafeLine`                                 | `v9.4.7`, 2026-11-23                                          |
|  [10]   | `openappsec/openappsec`                            | `1.1.36`, 2026-08-24                                          |
|  [11]   | Cloudflare WAF and rate limiting rules             | Free plan: Free Managed Ruleset, one rate limiting rule [S17] |
|  [12]   | `crowdsecurity/crowdsec`                           | `v1.8.2`, 2026-10-26 + `v1.8.3-rc1`                           |
|  [13]   | `crowdsecurity/cs-firewall-bouncer`                | `v0.0.38`, 2026-09-29                                         |
|  [14]   | `maxlerebourg/crowdsec-bouncer-traefik-plugin`     | `v1.8.2`, 2026-11-14                                          |
|  [15]   | `falcosecurity/falco`                              | `0.45.2`, 2026-10-29                                          |
|  [16]   | `cilium/tetragon`                                  | `v1.8.0`, 2026-10-30                                          |
|  [17]   | `aquasecurity/tracee`                              | `v0.24.1`, 2025-11-19                                         |
|  [18]   | `wazuh/wazuh`                                      | `v4.14.11`, 2026-11-25 + `v5.0.0-rc2`                         |
|  [19]   | `osquery/osquery`                                  | `5.24.1`, 2026-10-29                                          |
|  [20]   | `fail2ban/fail2ban`                                | `1.1.1`, 2026-08-15                                           |
|  [21]   | `boinkor-net/governor`                             | `0.10.4`, 2025-12-16                                          |
|  [22]   | `gubernator-io/gubernator`                         | `v2.21.0`, 2026-11-03                                         |
|  [23]   | `envoyproxy/ratelimit`                             | `v1.4.0`, 2020-03-16; images from `main`, push 2026-11-21     |
|  [24]   | Unkey                                              | Changelog 2026-11-27 [S18]                                    |
|  [25]   | Traefik `RateLimit`                                | `v3.8.0`, in-memory and Redis limiters                        |
|  [26]   | `CISOfy/lynis`, `aquasecurity/kube-bench`          | `3.1.7`, 2026-06-25; `v0.16.0`, 2026-08-05                    |
|  [27]   | `aquasecurity/trivy`                               | `v0.76.2`, 2026-11-05                                         |
|  [28]   | `gvisor/gvisor`, `kata-containers/kata-containers` | `release-20261123.2`; `4.4.0`, 2026-11-17                     |

Activity of each peer:

| [INDEX] | [PEER]                                             | [ACTIVITY]                           |
| :-----: | :------------------------------------------------- | :----------------------------------- |
|  [01]   | `coreruleset/coreruleset`                          | Maintained                           |
|  [02]   | `corazawaf/coraza`                                 | Maintained                           |
|  [03]   | `corazawaf/coraza-caddy`                           | Maintained                           |
|  [04]   | `corazawaf/coraza-proxy-wasm`                      | Slowed                               |
|  [05]   | `jcchavezs/coraza-http-wasm-traefik`               | Slowed                               |
|  [06]   | `ferronweb/coraza-rs`                              | Maintained                           |
|  [07]   | `owasp-modsecurity/ModSecurity`                    | Maintained by OWASP since 2024 [S10] |
|  [08]   | `bunkerity/bunkerweb`                              | Maintained                           |
|  [09]   | `chaitin/SafeLine`                                 | Maintained                           |
|  [10]   | `openappsec/openappsec`                            | Maintained                           |
|  [11]   | Cloudflare WAF and rate limiting rules             | Maintained                           |
|  [12]   | `crowdsecurity/crowdsec`                           | Maintained                           |
|  [13]   | `crowdsecurity/cs-firewall-bouncer`                | Maintained                           |
|  [14]   | `maxlerebourg/crowdsec-bouncer-traefik-plugin`     | Maintained                           |
|  [15]   | `falcosecurity/falco`                              | Maintained                           |
|  [16]   | `cilium/tetragon`                                  | Maintained                           |
|  [17]   | `aquasecurity/tracee`                              | Slowed                               |
|  [18]   | `wazuh/wazuh`                                      | Maintained                           |
|  [19]   | `osquery/osquery`                                  | Maintained                           |
|  [20]   | `fail2ban/fail2ban`                                | Maintained                           |
|  [21]   | `boinkor-net/governor`                             | Slowed                               |
|  [22]   | `gubernator-io/gubernator`                         | Maintained                           |
|  [23]   | `envoyproxy/ratelimit`                             | Maintained without releases          |
|  [24]   | Unkey                                              | Maintained                           |
|  [25]   | Traefik `RateLimit`                                | Maintained                           |
|  [26]   | `CISOfy/lynis`, `aquasecurity/kube-bench`          | Maintained                           |
|  [27]   | `aquasecurity/trivy`                               | Maintained                           |
|  [28]   | `gvisor/gvisor`, `kata-containers/kata-containers` | Maintained                           |

### [08.2]-[MINING]

| [INDEX] | [PEER]                                             |               [SUBSTRATE]               |
| :-----: | :------------------------------------------------- | :-------------------------------------: |
|  [01]   | `coreruleset/coreruleset`                          |         Yes, as the rule corpus         |
|  [02]   | `corazawaf/coraza`                                 |           Yes, inside a proxy           |
|  [03]   | `corazawaf/coraza-caddy`                           |                   No                    |
|  [04]   | `corazawaf/coraza-proxy-wasm`                      |                   No                    |
|  [05]   | `jcchavezs/coraza-http-wasm-traefik`               |                   No                    |
|  [06]   | `ferronweb/coraza-rs`                              | Linked, if Zirbana builds its own proxy |
|  [07]   | `owasp-modsecurity/ModSecurity`                    |                   No                    |
|  [08]   | `bunkerity/bunkerweb`                              |                   No                    |
|  [09]   | `chaitin/SafeLine`                                 |                   No                    |
|  [10]   | `openappsec/openappsec`                            |                   No                    |
|  [11]   | Cloudflare WAF and rate limiting rules             |             Yes, as a form              |
|  [12]   | `crowdsecurity/crowdsec`                           |                   Yes                   |
|  [13]   | `crowdsecurity/cs-firewall-bouncer`                |                   Yes                   |
|  [14]   | `maxlerebourg/crowdsec-bouncer-traefik-plugin`     |                   Yes                   |
|  [15]   | `falcosecurity/falco`                              |       Yes, as an agent candidate        |
|  [16]   | `cilium/tetragon`                                  |       Yes, as an agent candidate        |
|  [17]   | `aquasecurity/tracee`                              |                   No                    |
|  [18]   | `wazuh/wazuh`                                      |                   No                    |
|  [19]   | `osquery/osquery`                                  |                   No                    |
|  [20]   | `fail2ban/fail2ban`                                |                   No                    |
|  [21]   | `boinkor-net/governor`                             |                 Linked                  |
|  [22]   | `gubernator-io/gubernator`                         |                   No                    |
|  [23]   | `envoyproxy/ratelimit`                             |                   No                    |
|  [24]   | Unkey                                              |                   No                    |
|  [25]   | Traefik `RateLimit`                                |                   Yes                   |
|  [26]   | `CISOfy/lynis`, `aquasecurity/kube-bench`          |                   No                    |
|  [27]   | `aquasecurity/trivy`                               |        Yes, as a step candidate         |
|  [28]   | `gvisor/gvisor`, `kata-containers/kata-containers` |            Yes, as runtimes             |

Mechanism and worth mining of each peer:
- `coreruleset/coreruleset`:
  - Mechanism: SecLang rules scoring anomalies per request, blocking at a paranoia level and threshold
  - Worth mining: Setup and paranoia `crs-setup.conf.example`; scoring `rules/REQUEST-949-BLOCKING-EVALUATION.conf`; rule families `REQUEST-920`, `REQUEST-942`
- `corazawaf/coraza`:
  - Mechanism: SecLang parsed into rule groups run in phases over a transaction
  - Worth mining: Parser `internal/seclang/parser.go`, `rule_parser.go`; transaction phases `internal/corazawaf/transaction.go`, `rulegroup.go`; `http/middleware.go`; plugin points `experimental/plugins/`
- `corazawaf/coraza-caddy`:
  - Mechanism: Coraza as a Caddy handler
  - Worth mining: How a proxy hands bodies to a WAF without buffering whole uploads
- `corazawaf/coraza-proxy-wasm`:
  - Mechanism: Coraza compiled to Proxy-Wasm
  - Worth mining: Wasm boundary costs
- `jcchavezs/coraza-http-wasm-traefik`:
  - Mechanism: Coraza compiled to Traefik's http-wasm
  - Worth mining: Reported unreliable for blocking, no release since 2024-10 [S13]
- `ferronweb/coraza-rs`:
  - Mechanism: Rust bindings over Coraza's C library
  - Worth mining: The route by which a Pingora proxy of Zirbana's own runs CRS
- `owasp-modsecurity/ModSecurity`:
  - Mechanism: Original SecLang engine
  - Worth mining: Nothing Coraza lacks
- `bunkerity/bunkerweb`:
  - Mechanism: nginx with ModSecurity, CRS, antibot, limits, CrowdSec, ACME as plugins
  - Worth mining: Plugin manifests `src/common/core/*/plugin.json`: one place to see every hardening setting a site needs
- `chaitin/SafeLine`:
  - Mechanism: Semantic analysis of payloads in place of regex rules
  - Worth mining: Detection by parsing SQL and HTML
- `openappsec/openappsec`:
  - Mechanism: Machine-learned anomaly scoring
  - Worth mining: Nothing current
- Cloudflare WAF and rate limiting rules:
  - Mechanism: Managed rules at Cloudflare's edge
  - Worth mining: Hosted firewall under `cloudflare.tunnel()`; OWASP rules need Pro [S17]
- `crowdsecurity/crowdsec`:
  - Mechanism: Logs acquired, parsed, scored by leaky buckets into decisions; bouncers enforce; AppSec WAF; community blocklist
  - Worth mining: Acquisition from Docker and journald `pkg/acquisition/modules/{docker,journalctl}/`; AppSec runner `pkg/acquisition/modules/appsec/appsec_runner.go`; buckets `pkg/leakybucket/`
- `crowdsecurity/cs-firewall-bouncer`:
  - Mechanism: Decisions to nftables sets
  - Worth mining: Bans enforced in a set, never in rules per address
- `maxlerebourg/crowdsec-bouncer-traefik-plugin`:
  - Mechanism: Yaegi plugin asking CrowdSec per request, AppSec forwarding
  - Worth mining: Fail-open against fail-closed when AppSec is unreachable [S19]
- `falcosecurity/falco`:
  - Mechanism: Syscall events matched against YAML rules
  - Worth mining: Rule loading and compiling `userspace/engine/rule_loader_compiler.cpp`, `evttype_index_ruleset.cpp`
- `cilium/tetragon`:
  - Mechanism: eBPF tracing policies with in-kernel enforcement
  - Worth mining: Policy model `pkg/k8s/apis/cilium.io/v1alpha1/tracing_policy_types.go`; enforcer `pkg/sensors/tracing/enforcer.go`
- `aquasecurity/tracee`:
  - Mechanism: eBPF runtime detection
  - Worth mining: Nothing beyond Falco and Tetragon
- `wazuh/wazuh`:
  - Mechanism: Agent, manager, indexer, dashboard
  - Worth mining: A SIEM, heavier than a first year
- `osquery/osquery`:
  - Mechanism: Host state as SQL tables
  - Worth mining: Drift queries of a machine's baseline
- `fail2ban/fail2ban`:
  - Mechanism: Regex over logs, bans by firewall action
  - Worth mining: Superseded by CrowdSec
- `boinkor-net/governor`:
  - Mechanism: GCRA rate limiting in memory
  - Worth mining: `governor/src/gcra.rs`, `quota.rs`, `state.rs`: limits inside a Rust proxy or the relay
- `gubernator-io/gubernator`:
  - Mechanism: Peer-to-peer limits, owner by consistent hash, `GLOBAL` limits replicated
  - Worth mining: `algorithms.go`, `global.go`, `replicated_hash.go`, `peer_client.go`: limits across machines with no store
- `envoyproxy/ratelimit`:
  - Mechanism: Descriptor-keyed limits in Redis behind Envoy
  - Worth mining: `src/config/config_impl.go`, `src/redis/fixed_cache_impl.go`
- Unkey:
  - Mechanism: Key verification, per-key limits, decaying windows
  - Worth mining: Limits per customer key of an API product (company [10]) [S18]
- Traefik `RateLimit`:
  - Mechanism: Token bucket per source, in memory or Redis with a Lua script
  - Worth mining: `pkg/middlewares/ratelimiter/redis_limiter.go`, `lua.go`: limits across machines over the Valkey member
- `CISOfy/lynis`, `aquasecurity/kube-bench`:
  - Mechanism: Host and K3s benchmarks
  - Worth mining: Checks a baseline's `plan` can state
- `aquasecurity/trivy`:
  - Mechanism: Image and configuration vulnerability scan
  - Worth mining: A release step scanning each built image
- `gvisor/gvisor`, `kata-containers/kata-containers`:
  - Mechanism: Sandboxed container runtimes
  - Worth mining: Isolation of sandboxes and model code (company [03])

### [08.3]-[TAKE]

- Anomaly scoring with a paranoia level, never one rule blocking alone: CRS
- One rule language run by an engine inside the proxy, no extra hop: Coraza, and Traefik Hub's built-in Coraza [S13]
- Decisions as data shared across machines and a community, enforced by bouncers at the firewall and the proxy: CrowdSec
- Bans held in an nftables set: `cs-firewall-bouncer`
- In-kernel enforcement from a declared policy: Tetragon
- Limits keyed by a declared descriptor, kept in the store a backend already has: Envoy's ratelimit, Traefik's Redis limiter over Valkey

### [08.4]-[GAPS]

- No peer derives WAF exclusions from what an app declares (its upload paths, its JSON bodies), so CRS false positives are tuned by hand per site
- Traefik's open-source Coraza runs only as a Wasm plugin reported unreliable for blocking [S13], and its native Coraza is Traefik Hub's
- CrowdSec's Traefik plugin blocks every site when AppSec is unreachable by default [S19], a shared failure `BRIEF.md` 10 refuses unless stated
- No design section of `DESIGN.md` and no slice of `PLAN.md` holds hardening, though `BRIEF.md` 07 lists it inside

### [08.5]-[ZIRBANA]

- Strongest peer: CrowdSec for machines and proxy, CRS for request rules
- Substrate: CrowdSec agent and its nftables bouncer, CRS v4.31.0, Traefik's Redis limiter over Valkey
  - Cloudflare's managed rules under the Tunnel form
- Zirbana builds: WAF exclusions and limits derived from app rows, one decision path per machine, the stated failure mode of each check
- Built code reshaped: nothing built and no phase; `phases-after-07.md` row of hardening names CrowdSec, Falco, gVisor, and Kata, and the owner rules which phase holds it

## [09]-[BRIEF_AND_DOCS]

`BRIEF.md` section 06 lists 25 peers and none of this area's, though its members (Traefik, Tailscale, Zitadel, Doppler, Cloudflare) are the product's defaults. Peers it misses:
- Caddy: proxy, automatic certificates, and one atomically loaded configuration, the nearest peer to the edge category whole
- Pangolin: tunnel, proxy, certificates, and identity-aware access in one self-hosted product, kept in a database behind a dashboard
  - Nearest peer to this area whole
- Tailscale with `tsnet` and `tailscale-rs`: private network, service addresses by Services, and operator access by SSH rules
- DNSControl, external-dns, octoDNS: zones as code with ownership
- `cert-manager` and certmagic: certificates ordered and renewed without a person
- SOPS, OpenBao, Infisical: secrets as encrypted records, leases, and sync
- Zitadel, Keycloak, Kanidm, Ory: directories, Kanidm the one in Rust
- CrowdSec and Coraza with CRS: hardening of machines and routes
- `kamal-proxy` appears only inside row [09]'s Kamal, though its gate and drain are the release design `DESIGN.md` 15.4 follows

Facts of other files this reading overturns or dates:
- `phases-after-07.md` section 04 states that open-source `RateLimit` counts per instance and never across machines
  - Traefik v3.8.0 holds `redis_limiter.go`, a limiter over Redis and so over the Valkey member
- `DESIGN.md` 15.1 has the engine drive no `tailscaled` of its own; `tailscale-rs` v0.7.1 joins a tailnet inside a Rust process with no daemon [S06], and routes no subnet yet
- `coverage.md` section 03 reads Headscale v0.29.7 and NetBird v0.83.2; v0.29.8 and v0.84.0 are newest
- ModSecurity is maintained by OWASP with releases on 2026-09-29 [S10], not ended
- Let's Encrypt profiles and the CA/Browser Forum's falling lifetimes [S07] [S09] enter certificate renewal, which `DESIGN.md` 15.6 states without a profile

## [10]-[UNRESOLVED]

- Unresolved: Unkey's repository, since `unkeyed/unkey` answers 404 through GitHub's API on 2026-11-29; its changelog is live [S18]
- Unresolved: HAProxy's newest 3.4 patch release, kept on `git.haproxy.org`; GitHub's mirror shows tag `v3.4.0` and `v3.5-dev14`
- Unresolved: whether 1Password's SDK core is linkable from Rust; its Go SDK is MIT and the Connect image is proprietary
- Unresolved: Keycloak's SCIM state at 26.8.2, read in no source this round
- Unresolved: release numbers of hosted APIs, which version no software a consumer runs
  - Hosted APIs: Cloudflare, Route 53, deSEC, Doppler, cloud secret managers, hosted directories
- Unresolved: whether Traefik's Redis limiter keeps its count when Valkey restarts, read in no trial

## [11]-[SOURCES]

- [01]: Every `owner/repo` of sections 02 to 08: metadata, releases, tags, trees, license files, 2026-11-29
  - `https://github.com/<owner>/<repo>`, read as `https://api.github.com/repos/<owner>/<repo>`
- [02]: Crates on crates.io: `rustls-acme`, `mail-auth`, `cloudflare`, `webauthn-rs`, `tailscale`, `boringtun`, `defguard_wireguard_rs`, `coraza`, `bitwarden-sm`, 2026-11-29
  - `https://crates.io/api/v1/crates/<crate>`
- [03]: PyPI: `octodns`, `octodns-cloudflare`, `dns-lexicon`, `checkdmarc`, 2026-11-29
  - `https://pypi.org/pypi/<package>/json`
- [04]: Docker Hub: `1password/connect-api`, `fusionauth/fusionauth-app`, 2026-11-29
  - `https://hub.docker.com/v2/repositories/<image>/tags`
- [05]: Tailscale Services generally available, 2026-02-19
  - <https://tailscale.com/blog/services-ga>
- [06]: `tailscale-rs` README, Caveats and Status, 2026-11-29
  - <https://github.com/tailscale/tailscale-rs/blob/main/README.md>
- [07]: Let's Encrypt six-day and IP certificates generally available, 2026-01-15
  - <https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability>
- [08]: Certbot profile and IP address flags, 2026-03-11
  - <https://letsencrypt.org/2026/03/11/shorter-certs-certbot>
- [09]: CA/Browser Forum ballot SC-081v3 schedule, 2026-11-13
  - <https://monitorssl.eu/learn/shorter-certificate-lifetimes>
- [10]: ModSecurity under OWASP, releases of 2026-09-29, 2026-11-09
  - <https://zopanel.net/blog/modsecurity-owasp-crs-hosting>
- [11]: HAProxy 3.3 announcement, 3.4 named latest, 2025-11-26
  - <https://www.haproxy.com/blog/announcing-haproxy-3-3>
- [12]: Ory open source release policy
  - <https://github.com/ory/kratos/discussions/4640>, 2026-11-12
  - <https://mig5.net/news/ory-identity-crisis/>, 2026-11-19
- [13]: Traefik Hub's built-in Coraza; the Wasm plugin's last release
  - <https://traefik.io/blog/php2shell-buy-time-with-a-waf-then-patch-the-servers>, 2026-10-23
  - <https://dev.to/postmanpat/eight-reasons-i-switched-from-traefik-to-haproxy-ingress-5fmg>, 2026-11-23
- [14]: Kanidm feature list without SAML
  - <https://hysenlabs.com/projects/kanidm-kanidm>, 2026-09-22
  - <https://github.com/kanidm/kanidm/discussions/4154>, 2026-02-19
- [15]: Pocket ID LDAP in and SCIM out, 2026-11-16
  - <https://papyrus.z29k.com/en/gemshelf/pocket-id/>
- [16]: Token scopes, bulk RRsets, and rate limits of deSEC
  - <https://talk.desec.io/t/token-scoping-allow-recursive/1874>, 2026-11-18
  - <https://talk.desec.io/t/api-rate-limits-in-the-context-of-terraform-opentofu-ansible-etc-automation/1589>, 2025-11-14
- [17]: Cloudflare WAF on the Free plan
  - <https://www.amariq.com/blogs/cloudflare-waf-free-plan-what-you-get-and-what-you-do-not>, 2026-10-22
  - <https://developers.cloudflare.com/changelog/post/2026-10-21-emergency-waf-release-free/>, 2026-10-21
- [18]: Unkey changelog, decaying-window rate limits, 2026-11-27
  - <https://www.unkey.com/changelog/2026-11-27.md>
- [19]: CrowdSec AppSec on Traefik, unreachable-block default
  - <https://www.crowdsec.net/blog/waf-traefik-crowdsec>, 2026-07-24
  - <https://elearning.rousseltm.fr/article/en/protecting-traefik-with-crowdsec-the-bouncer-plugin-488>, 2026-11-07
