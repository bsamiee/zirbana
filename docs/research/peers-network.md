# [PEERS_NETWORK]

Inventory of every peer in networking, identity, secrets, and hardening, read on 2026-11-29 under the owner's ruling of that day: each peer is mined for how it does its job (data model, configuration model, key decisions, failure modes), Zirbana rebuilds a better approach of its own in Rust that takes the best of each, and a peer stays in the product only as substrate where it is a runtime or service Zirbana runs as itself. Specs read whole: `BRIEF.md` sections 06 and 07, `ARCHITECTURE.md`, and `DESIGN.md` sections 12, 15, and 22; `SHAPE.md` read where it names a form of this area. Code read: `crates/catalog/src/traefik.rs`, `crates/drivers/src/secrets.rs`, `crates/drivers/src/share/traefik.rs`, and `crates/providers/src/{cloudflare,tailscale,doppler}.rs` at `HEAD` `bd79ef3`. Releases, licenses, and last pushes come from GitHub's REST API that day (`/repos/{r}`, `/repos/{r}/releases`, `/repos/{r}/tags`), crates.io, PyPI, and Docker Hub; a release cell reads `tag, date` of the newest stable release, a tag with no release object reads `tag (tag)`, and a prerelease newer than it is named after a `+`. Source paths in `[WORTH_MINING]` were listed from each repository's tree at `HEAD` that day and are files that exist there. Facts from a page other than a repository carry `[Sxx]`, a row of section 10. Scratch listings sit at `<scratchpad>/peers-network/` (`summary.txt`, `tree*.json`, `exa-*.json`). This file decides nothing.

## [01]-[COLUMNS]

Each category holds two tables over one `[INDEX]`:
- Inventory: `[PEER]` as `owner/repo` or vendor, `[FORM]` (Rust crate, Go library, binary, image, hosted API), `[LICENSE]` as its SPDX id or license file states it, `[RELEASE]`, `[ACTIVITY]`
- Mining: `[MECHANISM]` in one line, `[WORTH_MINING]` naming the design to study and its paths, `[SUBSTRATE]`

Activity words:
- Maintained: a release within six months and a push within three months
- Slowed: no release within six months while pushes continue, a push older than three months, or a stated cadence of one or two releases a year
- Dormant: no push within six months
- Archived: GitHub marks the repository archived

Substrate words:
- Yes: Zirbana runs it as itself (a proxy, an agent, a server, a vendor's API), and rebuilding it is absurd or impossible
- Linked: a crate the engine links, whose protocol rebuilding would be absurd
- No: mined for design alone

## [02]-[DNS_AND_ZONES]

### [02.1]-[INVENTORY]

| [INDEX] | [PEER]                                     | [FORM]                    | [LICENSE]         | [RELEASE]                           | [ACTIVITY]                       |
| :-----: | :----------------------------------------- | :------------------------ | :---------------- | :---------------------------------- | :------------------------------- |
|  [01]   | `DNSControl/dnscontrol`                    | Go binary, JS definition  | MIT               | v5.11.0, 2026-11-29 + v5.12.0-rc2   | Maintained                       |
|  [02]   | `octodns/octodns`                          | Python package            | MIT               | 1.22.0, 2026-08-15 (PyPI)           | Maintained                       |
|  [03]   | `octodns/octodns-cloudflare`               | Python provider           | MIT               | 2.0.1, 2026-11-18 (PyPI)            | Maintained                       |
|  [04]   | `kubernetes-sigs/external-dns`             | Go controller, image      | Apache-2.0        | v0.24.0, 2026-10-23                 | Maintained                       |
|  [05]   | `cloudflare/terraform-provider-cloudflare` | OpenTofu provider         | Apache-2.0        | v5.29.0, 2026-11-11                 | Maintained                       |
|  [06]   | `cloudflare/cloudflare-go`                 | Go SDK, generated         | Apache-2.0        | v7.15.0, 2026-11-10                 | Maintained                       |
|  [07]   | `cloudflare/cloudflare-rs`                 | Rust crate `cloudflare`   | BSD-3-Clause      | v0.14.0, 2025-03-13                 | Dormant                          |
|  [08]   | `libdns/libdns`                            | Go interfaces             | MIT               | v1.1.1, 2025-08-29 + v1.2.0-alpha.1 | Slowed                           |
|  [09]   | `AnalogJ/lexicon`                          | Python package            | MIT               | 3.26.0, 2026-11-01 (PyPI)           | Maintained on PyPI, GitHub stale |
|  [10]   | `desec-io/desec-stack`                     | Hosted API and its server | MIT               | No release, service                 | Maintained                       |
|  [11]   | Cloudflare DNS API                         | Hosted API                | Service           | Service                             | Maintained                       |
|  [12]   | Route 53, Google Cloud DNS, Azure DNS      | Hosted API                | Service           | Service                             | Maintained                       |
|  [13]   | DigitalOcean DNS, Bunny DNS                | Hosted API                | Service           | Service                             | Maintained                       |
|  [14]   | `PowerDNS/pdns`                            | C++ authoritative server  | GPL-2.0           | auth-5.1.7 (tag), 2026-11-26        | Maintained                       |
|  [15]   | `hickory-dns/hickory-dns`                  | Rust crates and server    | MIT OR Apache-2.0 | v0.26.4, 2026-11-24                 | Maintained                       |
|  [16]   | `stalwartlabs/mail-auth`                   | Rust crate `mail-auth`    | Apache-2.0 OR MIT | 0.16.1, 2026-11-28 (crates.io)      | Maintained                       |
|  [17]   | `domainaware/checkdmarc`                   | Python package            | Apache-2.0        | 6.0.4, 2026-10-13                   | Maintained                       |

### [02.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                      | [WORTH_MINING]                                                                                                                                                                                       | [SUBSTRATE] |
| :-----: | :--------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | Zones declared in JS, diffed per record against each provider, pushed by `preview` and `push`                    | Record-level diff and change ordering `pkg/diff2/analyze.go`, `ordering.go`; records left alone `pkg/diff2/handsoff.go` (`IGNORE`, `NO_PURGE`, safety check); SPF flattening `pkg/spflib/flatten.go` |     No      |
|  [02]   | Zones in YAML synced source to target providers, a plan refused past a change threshold                          | Plan safety threshold `octodns/provider/plan.py`; TXT ownership `octodns/processor/ownership.py`; processors as a pipeline `octodns/processor/base.py`, `spf.py`, `acme.py`                          |     No      |
|  [03]   | octoDNS target over Cloudflare's API, proxied flag and TTL floors                                                | How Cloudflare's proxied records and TTL 1 map onto a generic record                                                                                                                                 |     No      |
|  [04]   | Controller reading Services and Gateway routes, writing records it owns by TXT registry                          | Ownership by TXT with owner id and migration `registry/txt/registry.go`; conflict rules `plan/conflict.go`; policies `plan/policy.go` (`sync`, `upsert-only`, `create-only`)                         |     No      |
|  [05]   | OpenTofu resources `cloudflare_dns_record` and batch records over API v4                                         | The provider Zirbana's `vendor` driver already drives for records                                                                                                                                    |     Yes     |
|  [06]   | Stainless-generated SDK of the whole v4 API                                                                      | Batch DNS endpoint and its field names, the shape a Rust client decodes                                                                                                                              |     No      |
|  [07]   | Hand-written Rust client of part of API v4                                                                       | Nothing current: last release predates API v4's batch records                                                                                                                                        |     No      |
|  [08]   | Four Go interfaces (`RecordGetter`, `RecordAppender`, `RecordSetter`, `RecordDeleter`) every provider implements | The smallest provider contract across 80+ DNS providers, read before Zirbana shapes a zone vendor's trait                                                                                            |     No      |
|  [09]   | One CLI over 100+ providers' APIs                                                                                | Provider breadth, nothing of design                                                                                                                                                                  |     No      |
|  [10]   | Free DNSSEC hosting with RRset bulk writes and scoped tokens                                                     | Token policies by subname and type, and bulk RRset `PATCH` [S12]; wildcard scopes are absent [S12]                                                                                                   |     Yes     |
|  [11]   | Zones, records, batch writes, proxied flag                                                                       | Records and the batch call `DESIGN.md` 15.6 names                                                                                                                                                    |     Yes     |
|  [12]   | Each cloud's zone API                                                                                            | Hosted forms of a zone vendor's module                                                                                                                                                               |     Yes     |
|  [13]   | Each vendor's zone API                                                                                           | Hosted forms of a zone vendor's module                                                                                                                                                               |     Yes     |
|  [14]   | Authoritative server with SQL and API backends                                                                   | Self-hosted authoritative DNS, which no company of the ten runs in a first year                                                                                                                      |     No      |
|  [15]   | Rust DNS protocol, resolver, and authoritative server with in-memory, file, and SQLite stores                    | In-memory zone handler `crates/server/src/store/in_memory/inner.rs`, catalog `crates/server/src/zone_handler/catalog.rs`: an `internal` answerer inside the engine's own daemon                      |   Linked    |
|  [16]   | Rust DKIM signing and verification, SPF, DMARC, ARC                                                              | DKIM key generation and record text for `mail.<zone>`, and the relay's check of received mail                                                                                                        |   Linked    |
|  [17]   | Checks SPF, DMARC, MX, and DNSSEC of a domain                                                                    | The checks a `plan` runs on a zone's mail records before a send                                                                                                                                      |     No      |

### [02.3]-[TAKE]

- Ownership of each record a writer stated, so a zone shared with a person's own records keeps them: external-dns's TXT registry, octoDNS's ownership processor, DNSControl's `IGNORE` and `NO_PURGE`
- A plan that refuses a change touching more than a share of a zone's records: octoDNS's update and delete thresholds
- Records changed in an order that never leaves a name without an answer: DNSControl's `pkg/diff2/ordering.go`
- SPF flattened under the ten-lookup limit when a zone holds several senders: DNSControl's `pkg/spflib`
- A provider contract of four operations: libdns
- Bulk writes over per-record calls, since deSEC limits writes and re-signs a zone per write [S12]: deSEC and Cloudflare's batch endpoint

### [02.4]-[GAPS]

- No peer derives records from routes, a directory, a relay, and a mail domain of one definition; each takes records as typed input
- No peer moves a host between edge forms (A records to a Tunnel CNAME and back) as one derived move with a keep-serving hour
- external-dns owns by TXT records beside each name, which doubles the zone and leaks owner ids; Zirbana's store records ownership without writing a second record
- octoDNS and DNSControl hold one zone file per run and no lock across concurrent runs; Zirbana's unit lock in the store covers it
- None writes DKIM keys it generated itself; each takes key text from the mail vendor

### [02.5]-[ZIRBANA]

- Strongest peer: DNSControl for diff and ordering, external-dns for ownership
- Substrate: Cloudflare's API through `cloudflare/terraform-provider-cloudflare` v5.29.0, as `phase-07-plan.md` slice S4 plans
- Zirbana builds: records derived from routes, directory, relay, and mail domain; ownership in its store; a change threshold at `plan`; moves between edge forms
- Built code reshaped: `crates/providers/src/cloudflare.rs` holds `Zone` alone and no record type; phase [07] slice [01] adds records, and a change threshold and ownership enter it

## [03]-[CERTIFICATES]

### [03.1]-[INVENTORY]

| [INDEX] | [PEER]                         | [FORM]                   | [LICENSE]         | [RELEASE]                                           | [ACTIVITY] |
| :-----: | :----------------------------- | :----------------------- | :---------------- | :-------------------------------------------------- | :--------- |
|  [01]   | `djc/instant-acme`             | Rust crate               | Apache-2.0        | 0.8.5, 2026-02-24                                   | Slowed     |
|  [02]   | `FlorianUekermann/rustls-acme` | Rust crate               | Apache-2.0 OR MIT | 0.15.4, 2026-08-11 (crates.io)                      | Maintained |
|  [03]   | `nginx/nginx-acme`             | Rust nginx module        | Apache-2.0        | v0.4.2, 2026-11-09                                  | Maintained |
|  [04]   | `go-acme/lego`                 | Go library and binary    | MIT               | v5.8.1, 2026-11-28                                  | Maintained |
|  [05]   | `caddyserver/certmagic`        | Go library               | Apache-2.0        | v0.25.6, 2026-09-30                                 | Maintained |
|  [06]   | `cert-manager/cert-manager`    | Kubernetes controller    | Apache-2.0        | v1.21.3, 2026-10-23 + v1.22.0-alpha.0               | Maintained |
|  [07]   | `certbot/certbot`              | Python binary            | Apache-2.0        | v5.10.0, 2026-11-10                                 | Maintained |
|  [08]   | `acmesh-official/acme.sh`      | Shell script             | GPL-3.0           | 3.1.7, 2026-11-19                                   | Maintained |
|  [09]   | `smallstep/certificates`       | Go private CA with ACME  | Apache-2.0        | v0.30.2, 2026-03-23                                 | Slowed     |
|  [10]   | `letsencrypt/pebble`           | Go test ACME server      | MPL-2.0           | v2.10.3, 2026-11-11                                 | Maintained |
|  [11]   | `rustls/rcgen`                 | Rust crate               | MIT OR Apache-2.0 | v0.14.10, 2026-08-28                                | Maintained |
|  [12]   | `cloudflare/cfssl`             | Go PKI toolkit           | BSD-2-Clause      | v1.7.2, 2026-11-19                                  | Maintained |
|  [13]   | `FiloSottile/mkcert`           | Go binary, local CA      | BSD-3-Clause      | v1.4.4, 2022-04-26                                  | Dormant    |
|  [14]   | Traefik's ACME provider        | Inside `traefik/traefik` | MIT               | v3.8.0, 2026-11-23                                  | Maintained |
|  [15]   | Let's Encrypt                  | Hosted ACME CA           | Service           | Profiles `classic`, `tlsserver`, `shortlived` [S03] | Maintained |

### [03.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                            | [WORTH_MINING]                                                                                                                                                                                                  | [SUBSTRATE] |
| :-----: | :------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------: |
|  [01]   | Async RFC 8555 client: account, order, authorizations, finalize, with ARI and profiles | `src/order.rs` (`poll_ready`, `poll_certificate`, `RetryPolicy`), `src/types.rs` (`RenewalInfo`, `SuggestedWindow`, `ProfileMeta`), `src/account.rs`                                                            |   Linked    |
|  [02]   | TLS-ALPN-01 inside a rustls acceptor, certificates cached by a trait                   | Cache trait `src/cache.rs` and `src/caches/composite.rs`; nothing for DNS-01                                                                                                                                    |     No      |
|  [03]   | nginx orders its own certificates by HTTP-01 and TLS-ALPN-01, state in a shared zone   | Issuer and order state `src/state/issuer.rs`, `src/conf/order.rs`: the nginx member orders its own unless the engine's certificate is written                                                                   |     No      |
|  [04]   | ACME client with 180+ DNS-01 providers, CNAME following, propagation precheck          | CNAME delegation `challenge/dns01/client_cname.go`; propagation check against authoritative servers `challenge/dns01/dns_challenge_precheck.go`, `client_nameservers.go`; ARI `acme/api/certificate_renewal.go` |     No      |
|  [05]   | Certificate cache, renewal loop, on-demand issuance, storage with a distributed lock   | Renewal and ARI queue `maintain.go` (`RenewManagedCertificates`, `updateARI`); `Locker` with fencing tokens `storage.go`; issuer fallback `config.go`; rate limiter `ratelimiter.go`                            |     No      |
|  [06]   | Certificate, CertificateRequest, Order, Challenge resources reconciled by controllers  | Split of trigger, key manager, request manager, issuing, readiness `pkg/controller/certificates/*/`; DNS-01 waits `pkg/issuer/acme/dns/util/wait.go`                                                            |     No      |
|  [07]   | Interactive and scripted client with installers per web server                         | Profile flag `--preferred-profile` and IP certificates [S04]                                                                                                                                                    |     No      |
|  [08]   | Shell client over many DNS APIs                                                        | Nothing beyond lego                                                                                                                                                                                             |     No      |
|  [09]   | Private CA serving ACME, OIDC, cloud identity, SSH, and Nebula provisioners            | Provisioner model `authority/provisioner/provisioner.go`, `claims.go`, `policy.go`; ACME server `acme/order.go`: device and partner mTLS of companies [04] and [05]                                             |     No      |
|  [10]   | Test ACME server with random delays and refusals                                       | Stands for Let's Encrypt in every live case of renewal                                                                                                                                                          |     Yes     |
|  [11]   | X.509 and CSR generation in Rust                                                       | CSR for `finalize`, a route's `ca` and device CA in tests                                                                                                                                                       |   Linked    |
|  [12]   | Signing, bundling, and a CA server                                                     | Bundle building; superseded by step-ca for a served CA                                                                                                                                                          |     No      |
|  [13]   | Local CA installed into trust stores                                                   | How a Mac's and Linux's trust stores take a root, if `local` ever serves TLS                                                                                                                                    |     No      |
|  [14]   | Per-instance ACME over lego, `acme.json` per instance, no shared store in open source  | `pkg/provider/acme/provider.go`, `local_store.go`: the failure `DESIGN.md` 15.6 measured (two instances, one 403)                                                                                               |     No      |
|  [15]   | Public CA; 160-hour `shortlived` and 45-day `tlsserver` profiles, ARI-exempt renewals  | Profile choice per host, and lifetimes falling to 200 days from 2026-03-15, 100 from 2027-03-15, 47 from 2029-03-15 [S05]                                                                                       |     Yes     |

### [03.3]-[TAKE]

- One orderer per name across machines, under a lock with a fencing token: certmagic's `Locker`, which is Zirbana's unit lock in the store
- Renewal driven by ACME Renewal Information, with the window refreshed on its own queue: certmagic's `maintain.go`, lego's ARI client, instant-acme's `RenewalInfo`
- DNS-01 through a CNAME to a delegated zone, so a token reaches only `_acme-challenge`: lego's `client_cname.go`
- Propagation checked at each authoritative server before `ready`: lego's precheck, cert-manager's `wait.go`
- Controllers split by stage (trigger, key, request, issue, ready): cert-manager, whose stages map onto `tend` steps
- A private CA with provisioners per kind of caller: step-ca, for device certificates and partner mTLS

### [03.4]-[GAPS]

- Every proxy peer (Traefik, Caddy, kamal-proxy, nginx-acme) orders per instance, so two machines order twice; certmagic alone shares storage, and only across Caddy instances
- No client picks a certificate profile from the route that needs it; each takes one flag per process
- cert-manager lives only in Kubernetes, and the cluster baseline holds none, since the engine orders every certificate
- None writes one certificate to machines and to a cluster's Secrets from one record
- Lifetimes falling to 47 days by 2029 [S05] make renewal a `tend` step every week, which no one-machine peer schedules under a cross-machine lock

### [03.5]-[ZIRBANA]

- Strongest peer: certmagic for renewal and locking, lego for DNS-01
- Substrate: `instant-acme` linked, Let's Encrypt as CA, Pebble in tests
- Zirbana builds: one order per name under the store's lock, ARI-driven renewal as a `tend` step, a profile per host, writes to every proxy and Secret
- Built code reshaped: nothing built; phase [07] slice [07] (S12 Routes) adds `instant-acme` 0.8.5, whose `ProfileMeta` and `RenewalInfo` the slice reads

## [04]-[EDGE_AND_ROUTES]

### [04.1]-[INVENTORY]

| [INDEX] | [PEER]                                                             | [FORM]                                       | [LICENSE]                         | [RELEASE]                      | [ACTIVITY] |
| :-----: | :----------------------------------------------------------------- | :------------------------------------------- | :-------------------------------- | :----------------------------- | :--------- |
|  [01]   | `traefik/traefik`                                                  | Go binary, image                             | MIT                               | v3.8.0, 2026-11-23             | Maintained |
|  [02]   | `caddyserver/caddy`                                                | Go binary, image                             | Apache-2.0                        | v2.11.9, 2026-11-05            | Maintained |
|  [03]   | `cloudflare/pingora`                                               | Rust framework crates                        | Apache-2.0                        | 0.9.1, 2026-11-03              | Maintained |
|  [04]   | `memorysafety/river`                                               | Rust binary over Pingora                     | Apache-2.0                        | v0.5.0, 2024-08-30             | Dormant    |
|  [05]   | `vicanso/pingap`                                                   | Rust binary over Pingora                     | Apache-2.0                        | v0.16.2, 2026-11-08            | Maintained |
|  [06]   | `junkurihara/rust-rpxy`                                            | Rust binary and library                      | MIT                               | 0.14.1, 2026-11-20             | Maintained |
|  [07]   | `ferronweb/ferron`                                                 | Rust web server                              | MIT                               | 3.0.0-rc.11, 2026-11-08 (pre)  | Maintained |
|  [08]   | `sozu-proxy/sozu`                                                  | Rust binary                                  | AGPL-3.0                          | 2.3.7, 2026-11-24              | Maintained |
|  [09]   | `basecamp/kamal-proxy`                                             | Go binary                                    | MIT                               | v0.10.3 (tag), 2026-11-16      | Maintained |
|  [10]   | `envoyproxy/envoy`                                                 | C++ binary                                   | Apache-2.0                        | v1.40.2, 2026-10-27            | Maintained |
|  [11]   | `envoyproxy/gateway`                                               | Go controller, standalone mode               | Apache-2.0                        | v1.10.0, 2026-11-06            | Maintained |
|  [12]   | `haproxy/haproxy`                                                  | C binary                                     | GPL-2.0 with LGPL headers         | v3.4.0 (tag), 2026-06-03 [S07] | Maintained |
|  [13]   | `nginx/nginx`                                                      | C binary                                     | BSD-2-Clause                      | 1.31.10, 2026-11-23            | Maintained |
|  [14]   | `webserver-llc/angie`                                              | C binary, nginx fork                         | BSD-2-Clause                      | 1.12.6, 2026-11-26             | Maintained |
|  [15]   | `nginx/nginx-gateway-fabric`                                       | Go controller                                | Apache-2.0                        | v2.9.1, 2026-11-23             | Maintained |
|  [16]   | `kubernetes-sigs/gateway-api`                                      | Kubernetes API standard                      | Apache-2.0                        | v1.7.0, 2026-10-29             | Maintained |
|  [17]   | `kgateway-dev/kgateway`                                            | Go controller over Envoy                     | Apache-2.0                        | v2.5.2, 2026-11-13             | Maintained |
|  [18]   | `projectcontour/contour`                                           | Go controller over Envoy                     | Apache-2.0                        | v1.33.8, 2026-10-31            | Maintained |
|  [19]   | `istio/istio`                                                      | Mesh and Gateway API                         | Apache-2.0                        | 1.32.0, 2026-11-09             | Maintained |
|  [20]   | `cilium/cilium`                                                    | eBPF CNI with Gateway API                    | Apache-2.0                        | v1.20.5, 2026-11-17            | Maintained |
|  [21]   | `apache/apisix`                                                    | Lua API gateway on OpenResty                 | Apache-2.0                        | 3.21.0, 2026-11-19             | Maintained |
|  [22]   | `Kong/kong`                                                        | Lua API gateway on OpenResty                 | Apache-2.0                        | 3.9.5, 2026-11-19              | Maintained |
|  [23]   | `cloudflare/cloudflared`                                           | Go binary                                    | Apache-2.0                        | 2026.11.2, 2026-11-23          | Maintained |
|  [24]   | `fosrl/pangolin`                                                   | TypeScript server over Traefik and WireGuard | AGPL-3.0 and Fossorial Commercial | 1.27.1, 2026-11-20             | Maintained |
|  [25]   | `fatedier/frp`                                                     | Go tunnel                                    | Apache-2.0                        | v0.72.0, 2026-11-04            | Maintained |
|  [26]   | `rathole-org/rathole`                                              | Rust tunnel                                  | Apache-2.0                        | v0.5.0, 2023-10-01             | Slowed     |
|  [27]   | `openziti/zrok`                                                    | Go tunnel over OpenZiti                      | Apache-2.0                        | v2.0.11, 2026-11-19            | Maintained |
|  [28]   | Tailscale Funnel, ngrok                                            | Hosted tunnels                               | Service                           | Service                        | Maintained |
|  [29]   | Cloud load balancers (DigitalOcean, AWS, Google, Azure, bunny.net) | Hosted API                                   | Service                           | Service                        | Maintained |

### [04.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                | [WORTH_MINING]                                                                                                                                                                                                                                             |               [SUBSTRATE]               |
| :-----: | :--------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------: |
|  [01]   | Providers (file, Docker, Kubernetes, Gateway API) feed one dynamic model of routers, services, middlewares | Balancers `pkg/server/service/loadbalancer/{wrr,hrw,leasttime,failover,mirror}/`; checks `pkg/healthcheck/healthcheck.go` (servers start healthy); file watch `pkg/provider/file/file.go`; Redis rate limit `pkg/middlewares/ratelimiter/redis_limiter.go` |                   Yes                   |
|  [02]   | One JSON config loaded atomically through an admin API, modules by ID, certmagic for TLS                   | Atomic load with rollback `admin.go`, `caddyconfig/load.go`; active and passive checks `modules/caddyhttp/reverseproxy/healthchecks.go`; selection policies `selectionpolicies.go`; dynamic upstreams `upstreams.go`                                       |        Yes, as the second member        |
|  [03]   | Rust library: a `ProxyHttp` trait a program implements per phase, with pools, balancing, checks            | Phases `pingora-proxy/src/proxy_trait.rs`; checks and discovery `pingora-load-balancing/src/health_check.rs`, `discovery.rs`, `background.rs`; consistent hashing `selection/consistent.rs`; limits `pingora-limits/src/rate.rs`, `inflight.rs`            | Linked, if Zirbana builds its own proxy |
|  [04]   | Config-driven proxy over Pingora, KDL and TOML                                                             | How a declarative file maps onto Pingora: `source/river/src/config/internal.rs`, `proxy/request_selector.rs`, `proxy/rate_limiting/`                                                                                                                       |                   No                    |
|  [05]   | Pingora proxy with TOML config, ACME, plugins, admin UI                                                    | A maintained River: how ACME and hot reload sit on Pingora                                                                                                                                                                                                 |                   No                    |
|  [06]   | Rust proxy with ACME (TLS-ALPN-01), HTTP/3, sticky cookies, health checks                                  | `rpxy-lib/src/backend/health_check/checker.rs`, `counter.rs`; certificate reload `rpxy-certs/src/reloader_service.rs`; ACME manager `rpxy-acme/src/manager.rs`                                                                                             |                   No                    |
|  [07]   | Rust web server with automatic TLS                                                                         | Its Coraza binding (section 08 row [06])                                                                                                                                                                                                                   |                   No                    |
|  [08]   | Rust proxy reconfigured live over a Unix socket of protobuf commands, workers handed sockets               | Command protocol and state `command/src/state.rs`, `request.rs`, `scm_socket.rs` (listener hand-off); trie router `lib/src/router/pattern_trie.rs`; retry `lib/src/retry.rs`                                                                               |                   No                    |
|  [09]   | Deploy command blocks until a target's check passes, switches traffic, drains the old                      | Gate and drain `internal/server/target.go`, `service.go`, `rollout_controller.go`, `pause_controller.go`; ACME `cert.go`, `tls_on_demand.go`                                                                                                               |                   No                    |
|  [10]   | xDS-configured L4/L7 proxy                                                                                 | Outlier detection and retry budgets, the design behind passive checks                                                                                                                                                                                      |   Yes, under a Gateway implementation   |
|  [11]   | Gateway API translated to xDS, also run outside Kubernetes                                                 | Translator `internal/gatewayapi/translator.go`, `route.go`, `listener.go`, `tls.go`; host mode `internal/infrastructure/host/proxy_infra.go`                                                                                                               |   Yes, as a cluster member candidate    |
|  [12]   | Event-driven L4/L7 balancer, runtime API, ACME since 3.2                                                   | Runtime server state over its socket; expanded ACME in 3.3 [S07]                                                                                                                                                                                           |                   No                    |
|  [13]   | Event-driven server, reload by signal                                                                      | `server` block reload the nginx member already uses                                                                                                                                                                                                        |               Yes, member               |
|  [14]   | nginx fork with built-in ACME and an API                                                                   | Built-in ACME and dynamic upstreams in an nginx                                                                                                                                                                                                            |                   No                    |
|  [15]   | Gateway API over nginx                                                                                     | Member named by `DESIGN.md` 15.4 under `'cluster'`                                                                                                                                                                                                         |               Yes, member               |
|  [16]   | `Gateway`, `HTTPRoute`, `TLSRoute`, `ListenerSet`, `BackendTLSPolicy` as the routing standard              | Resource model a route row maps onto under `'cluster'`                                                                                                                                                                                                     |                   Yes                   |
|  [17]   | Gateway API over Envoy                                                                                     | Conformance reports, nothing of design beyond row [11]                                                                                                                                                                                                     |                   No                    |
|  [18]   | `HTTPProxy` and Gateway API over Envoy                                                                     | Delegation of route ownership between teams                                                                                                                                                                                                                |                   No                    |
|  [19]   | Mesh with Gateway API                                                                                      | Ambient mode, outside a first year                                                                                                                                                                                                                         |                   No                    |
|  [20]   | eBPF data path with Gateway API                                                                            | A CNI choice, outside K3s's flannel                                                                                                                                                                                                                        |                   No                    |
|  [21]   | Routes, plugins, and upstreams in etcd                                                                     | Plugin chain for an API product (company [10])                                                                                                                                                                                                             |                   No                    |
|  [22]   | Routes, services, plugins in PostgreSQL or declarative                                                     | Key auth, rate limits per consumer                                                                                                                                                                                                                         |                   No                    |
|  [23]   | Outbound QUIC or HTTP/2 connectors to Cloudflare, ingress rules mapping hosts to origins                   | Connector supervision `supervisor/tunnel.go`, `supervisor.go`; ingress rule matching `ingress/rule.go`, `ingress/ingress.go`                                                                                                                               |                   Yes                   |
|  [24]   | Self-hosted Tunnel: WireGuard sites (`newt`) into a public Traefik, identity-aware access                  | How it writes Traefik's config `server/routers/traefik/`; certificate sync `server/lib/acmeCertSync.ts`: one product over edge, private network, and identity                                                                                              |                   No                    |
|  [25]   | Reverse tunnel client to a public server                                                                   | Nothing beyond `cloudflared`                                                                                                                                                                                                                               |                   No                    |
|  [26]   | Rust reverse tunnel                                                                                        | Nothing current                                                                                                                                                                                                                                            |                   No                    |
|  [27]   | Tunnel shares over an identity overlay                                                                     | Shares by identity rather than address                                                                                                                                                                                                                     |                   No                    |
|  [28]   | Public URL to a private service                                                                            | Funnel as an edge form for a machine with no public address                                                                                                                                                                                                |              Yes, as forms              |
|  [29]   | Vendor L4/L7 balancers in front of machines                                                                | Hosted edge forms with health checks and a stable address                                                                                                                                                                                                  |              Yes, as forms              |

### [04.3]-[TAKE]

- Readiness gate before a switch and a drain after it: kamal-proxy's `target.go` and `rollout_controller.go`, which Traefik lacks since its servers start healthy
- Configuration loaded whole and atomically with rollback, never file by file: Caddy's admin API; sozu's command channel
- Passive checks with outlier ejection and retry budgets: Envoy, Caddy's `healthchecks.go`
- A Rust proxy whose routing, checks, and limits are code over typed values: Pingora's `ProxyHttp` phases, which River and pingap show running as config-driven binaries
- Listener hand-off between processes so a proxy upgrade drops no connection: sozu's `scm_socket.rs`
- Distributed rate limit over Valkey: Traefik's `redis_limiter.go` at v3.8.0
- Gateway API as the one route model under `'cluster'`, and Envoy Gateway's host mode as the same translator outside Kubernetes

### [04.4]-[GAPS]

- Traefik's file provider reloads on each file event, so Zirbana stages and renames every file (`DESIGN.md` 15.4); none of its providers loads a whole configuration atomically
- Traefik starts a server healthy and gates nothing, and its ACME is per instance; kamal-proxy gates but holds one host's targets and no cross-machine view
- No peer holds a route, its DNS record, its certificate, its firewall port, and its edge form as one value; Pangolin comes closest and keeps them in its own database behind a dashboard
- Pingora has no configuration, no ACME, and no file format, and River, the config-driven binary, has had no push since 2024-09-06
- Every Gateway API implementation needs Kubernetes, except Envoy Gateway's host mode

### [04.5]-[ZIRBANA]

- Strongest peer: Traefik as the proxy it runs; kamal-proxy for release gating; Caddy for configuration loading; Pingora as the Rust base of a proxy of Zirbana's own
- Substrate: Traefik v3.8.0 and `cloudflared` 2026.11.2; Gateway API v1.7.0 under `'cluster'`
- Owner's call: keep Traefik as substrate with the engine's gate, drain, and certificates outside it, or build Zirbana's own proxy on Pingora holding gate, drain, failover, certificates, and limits natively, which River and pingap show is a program and not a framework's lack
- Zirbana builds today: the gate and drain of each release, failover across locations, and every certificate, over Traefik's routers
- Built code reshaped: `crates/catalog/src/traefik.rs` (pin, flags, file provider), `crates/drivers/src/share/traefik.rs` (routers file read and written), `crates/planner/src/proxy.rs` (routers); a Pingora proxy replaces all three and the staged-rename rule of `DESIGN.md` 15.4

## [05]-[PRIVATE_NETWORK_AND_SERVICE_ADDRESSES]

### [05.1]-[INVENTORY]

| [INDEX] | [PEER]                                   | [FORM]                         | [LICENSE]                               | [RELEASE]                      | [ACTIVITY]               |
| :-----: | :--------------------------------------- | :----------------------------- | :-------------------------------------- | :----------------------------- | :----------------------- |
|  [01]   | `tailscale/tailscale`                    | Go daemon, `tsnet` library     | BSD-3-Clause                            | v1.104.7, 2026-11-12           | Maintained               |
|  [02]   | `tailscale/tailscale-rs`                 | Rust crate `tailscale`         | BSD-3-Clause                            | v0.7.1, 2026-11-06             | Maintained, experimental |
|  [03]   | `tailscale/libtailscale`                 | C library over `tsnet`         | BSD-3-Clause                            | No release                     | Maintained               |
|  [04]   | `tailscale/terraform-provider-tailscale` | OpenTofu provider              | MIT                                     | v0.30.0, 2026-11-13            | Maintained               |
|  [05]   | Tailscale control plane and API          | Hosted API                     | Service                                 | Services GA 2026-02-19 [S01]   | Maintained               |
|  [06]   | `juanfont/headscale`                     | Go control server              | BSD-3-Clause                            | v0.29.8, 2026-11-26            | Maintained               |
|  [07]   | `jsiebens/ionscale`                      | Go control server              | BSD-3-Clause                            | v0.18.0, 2025-05-24            | Dormant                  |
|  [08]   | `netbirdio/netbird`                      | Go client and servers          | BSD-3-Clause, AGPL-3.0 for servers      | v0.84.0, 2026-11-27            | Maintained               |
|  [09]   | `slackhq/nebula`                         | Go binary                      | MIT                                     | v1.12.0, 2026-10-29            | Maintained               |
|  [10]   | `zerotier/ZeroTierOne`                   | C++ binary                     | MPL-2.0 and source-available `nonfree/` | 1.16.2, 2026-05-28             | Slowed                   |
|  [11]   | `cloudflare/boringtun`                   | Rust crate                     | BSD-3-Clause                            | 0.7.1, 2026-05-01 (crates.io)  | Slowed                   |
|  [12]   | `DefGuard/defguard`                      | Rust VPN server                | AGPL-3.0 and enterprise directory       | v2.2.1, 2026-11-27             | Maintained               |
|  [13]   | `defguard_wireguard_rs`                  | Rust crate                     | Apache-2.0                              | 0.12.6, 2026-11-17 (crates.io) | Maintained               |
|  [14]   | `tonarino/innernet`                      | Rust binaries                  | MIT                                     | v2.0.0, 2026-07-02             | Maintained               |
|  [15]   | `firezone/firezone`                      | Rust data plane, Elixir portal | Apache-2.0                              | gateway-1.6.5, 2026-11-10      | Maintained               |
|  [16]   | `gravitl/netmaker`                       | Go server                      | Apache-2.0 and `pro/`                   | v1.8.0, 2026-11-17             | Maintained               |
|  [17]   | `wg-easy/wg-easy`                        | TypeScript server, image       | AGPL-3.0                                | v15.5.0, 2026-10-24            | Maintained               |
|  [18]   | `openziti/ziti`                          | Go overlay and SDKs            | Apache-2.0                              | v1.6.22, 2026-10-19 + v2.0.9   | Maintained               |
|  [19]   | `gravitational/teleport`                 | Go access proxy                | AGPL-3.0                                | v18.11.10, 2026-11-16          | Maintained               |
|  [20]   | `hashicorp/consul`                       | Go catalog, DNS, mesh          | BUSL-1.1                                | v2.1.0, 2026-10-22             | Maintained               |
|  [21]   | `coredns/coredns`                        | Go DNS server                  | Apache-2.0                              | v1.15.0, 2026-10-21            | Maintained               |
|  [22]   | `hickory-dns/hickory-dns`                | Rust DNS server and crates     | MIT OR Apache-2.0                       | v0.26.4, 2026-11-24            | Maintained               |

### [05.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                                | [WORTH_MINING]                                                                                                                                                                                           |           [SUBSTRATE]            |
| :-----: | :------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------: |
|  [01]   | WireGuard mesh coordinated by a control plane, DERP relays, grants, Tailscale SSH, local API, `tsnet`                      | Netmap and capability model `tailcfg/tailcfg.go`; embedding `tsnet/tsnet.go`; local API client `client/local/local.go`; Services and Serve `ipn/ipnlocal/serve.go`; tailnet lock `tka/`                  |               Yes                |
|  [02]   | Rust implementation: TCP and UDP sockets on a tailnet, DERP, direct paths; no subnet routes, MagicDNS, or exit nodes [S02] | Control client `crates/control_plane/ts_control/`, Noise transport `ts_control_noise/`, data plane `crates/net/ts_dataplane/`; the route by which the engine itself joins a tailnet with no `tailscaled` |  Linked, once it routes subnets  |
|  [03]   | C ABI over Go `tsnet`                                                                                                      | Nothing beyond row [02]                                                                                                                                                                                  |                No                |
|  [04]   | Resources for keys, ACL, DNS, devices                                                                                      | `tailscale_acl` owns a whole policy file, which `DESIGN.md` 15.1 refuses                                                                                                                                 |                No                |
|  [05]   | Policy file with `ETag`, auth keys, OAuth clients, workload identity federation, Services with virtual IPs                 | Services: a name and virtual IPv4 and IPv6 pair served by one or more advertising hosts [S01]                                                                                                            |               Yes                |
|  [06]   | Open control server for Tailscale clients                                                                                  | Policy compiler `hscontrol/policy/v2/compiled.go`, `filter.go`; netmap batching `hscontrol/mapper/batcher.go`; node state `hscontrol/state/node_store.go`                                                |                No                |
|  [07]   | Control server with OIDC and ACL per tailnet                                                                               | Nothing beyond Headscale                                                                                                                                                                                 |                No                |
|  [08]   | WireGuard mesh with management, signal, and relay servers, posture checks, routes, DNS                                     | Peer DNS forwarder `client/internal/dns/server.go`, `upstream.go`, `handler_chain.go`                                                                                                                    |                No                |
|  [09]   | Certificate per host from an offline CA carrying name, IPs, and groups; lighthouses; firewall by group                     | Identity in a certificate `cert/cert.go`, `cert/sign.go`; firewall over groups `firewall.go`; lighthouse discovery `lighthouse.go`                                                                       |                No                |
|  [10]   | Layer-2 virtual Ethernet with a network controller                                                                         | Nothing of design for this product                                                                                                                                                                       |                No                |
|  [11]   | Userspace WireGuard                                                                                                        | A tunnel inside a process with no kernel module                                                                                                                                                          |                No                |
|  [12]   | WireGuard VPN with OIDC sign-in and MFA per connection                                                                     | Operator access gated by identity                                                                                                                                                                        |                No                |
|  [13]   | Kernel and userspace WireGuard interfaces managed from Rust                                                                | Interface, peer, and key management in Rust, if a machine's WireGuard is driven directly                                                                                                                 | Linked, only if Tailscale leaves |
|  [14]   | WireGuard network with CIDR groups and a central server                                                                    | Address ledger by CIDR `shared/src/types.rs`, `server/src/lib.rs`, the ledger Zirbana keeps in tailnet policy                                                                                            |                No                |
|  [15]   | Zero-trust access: resources, policies, gateways, Rust data plane                                                          | Gateway event loop `rust/gateway/src/eventloop.rs`                                                                                                                                                       |                No                |
|  [16]   | WireGuard mesh manager                                                                                                     | Nothing beyond NetBird                                                                                                                                                                                   |                No                |
|  [17]   | One-host WireGuard with a web UI                                                                                           | Nothing                                                                                                                                                                                                  |                No                |
|  [18]   | Identity-based overlay; services dialed by name through an SDK, no open ports                                              | Service addressing by identity rather than address                                                                                                                                                       |                No                |
|  [19]   | Access proxy issuing short-lived SSH, Kubernetes, and database certificates                                                | Operator access by short-lived certificate and audit, against Tailscale SSH's `check`                                                                                                                    |                No                |
|  [20]   | Service catalog, health checks, DNS interface, mesh                                                                        | Catalog with checks feeding DNS `agent/dns.go`, `agent/checks/check.go`; BUSL-1.1 bars shipping it                                                                                                       |                No                |
|  [21]   | Plugin chain answering names from hosts, files, templates, Kubernetes                                                      | `plugin/hosts/hostsfile.go`, `plugin/file/reload.go`, `plugin/template/`, `plugin/kubernetes/`                                                                                                           |   Yes, as planned per machine    |
|  [22]   | Rust authoritative server with in-memory and SQLite stores                                                                 | `crates/server/src/store/in_memory/`, `zone_handler/catalog.rs`: `internal` answered by the engine's own Rust daemon in place of CoreDNS                                                                 |              Linked              |

### [05.3]-[TAKE]

- The netmap as one versioned capability document every node receives: `tailcfg/tailcfg.go`, which Headscale's batcher shows compiled from policy
- Identity carried by the transport, read by `WhoIs`: Tailscale; by certificate groups: Nebula
- Virtual service addresses decoupled from machines: Tailscale Services [S01], OpenZiti
- An address ledger kept by the network's own authority: innernet's CIDRs, which Zirbana keeps as `autoApprovers.routes`
- Joining a tailnet inside a process: `tsnet`, and in Rust `tailscale-rs` [S02]
- Short-lived operator certificates with an audit trail: Teleport

### [05.4]-[GAPS]

- No peer allocates container ranges across several backends sharing one tailnet; Zirbana's `If-Match` write of policy is its own
- Tailscale Services balance across advertising hosts with no readiness of a process, so the caller's proxy stays the checker (`DESIGN.md` 15.3)
- `tailscale-rs` routes no subnet and resolves no MagicDNS name today [S02], so machines keep kernel `tailscaled`
- Headscale lacks Services, Funnel, and workload identity federation, and NetBird lacks `WhoIs`
- CoreDNS answers from files the engine writes, which reload on a timer; an answerer inside the engine's daemon reads its record directly

### [05.5]-[ZIRBANA]

- Strongest peer: Tailscale, its control plane and `tailscaled`
- Substrate: `tailscaled` v1.104.7 on machines and CI, Tailscale's API for policy and keys
- Owner's call: CoreDNS per machine as planned, or `internal` answered by `hickory-server` 0.26.4 inside the engine's daemon; and the engine joining a tailnet through `tailscale-rs` in place of a person's device once it routes subnets
- Zirbana builds: range ledger in policy, tags, grants, SSH rules, names under `internal`
- Built code reshaped: `crates/providers/src/tailscale.rs` holds credential names alone; phase [07] slices [04] (S18) and [05] (S19) build the join and names

## [06]-[SECRETS]

### [06.1]-[INVENTORY]

| [INDEX] | [PEER]                                                      | [FORM]                       | [LICENSE]                      | [RELEASE]                                              | [ACTIVITY] |
| :-----: | :---------------------------------------------------------- | :--------------------------- | :----------------------------- | :----------------------------------------------------- | :--------- |
|  [01]   | Doppler (`DopplerHQ/cli`)                                   | Hosted API, Go CLI           | Service, CLI Apache-2.0        | CLI 3.77.1, 2026-10-22                                 | Maintained |
|  [02]   | `DopplerHQ/terraform-provider-doppler`                      | OpenTofu provider            | Apache-2.0                     | v1.23.2, 2026-11-17                                    | Maintained |
|  [03]   | `Infisical/infisical`                                       | TypeScript server, image     | MIT and `ee/`                  | v0.167.17, 2026-11-27                                  | Maintained |
|  [04]   | `openbao/openbao`                                           | Go server                    | MPL-2.0                        | v2.7.3, 2026-11-19                                     | Maintained |
|  [05]   | `hashicorp/vault`                                           | Go server                    | BUSL-1.1, licensor IBM         | v2.2.2, 2026-11-12                                     | Maintained |
|  [06]   | `getsops/sops`                                              | Go binary                    | MPL-2.0                        | v3.13.3, 2026-07-23                                    | Maintained |
|  [07]   | `FiloSottile/age`                                           | Go binary and format         | BSD-3-Clause                   | v1.3.2, 2026-08-29                                     | Maintained |
|  [08]   | `str4d/rage`                                                | Rust crate `age`             | MIT OR Apache-2.0              | 0.12.1, 2026-07-14                                     | Maintained |
|  [09]   | `1Password/connect`, SDKs, provider                         | Image, Go SDK, provider      | Image proprietary, SDK MIT     | Connect 1.8.4, 2026-10-21; SDK v0.4.1; provider v3.4.1 | Maintained |
|  [10]   | `bitwarden/sdk-sm`, `bitwarden/server`                      | Rust SDK, C# server          | Bitwarden SDK License, not OSI | rust-v2.1.0, 2026-05-21; server v2026.11.1             | Maintained |
|  [11]   | `phasehq/console`                                           | Python and TypeScript server | MIT and `ee/`                  | v2.82.0, 2026-11-26                                    | Maintained |
|  [12]   | `external-secrets/external-secrets`                         | Kubernetes controller        | Apache-2.0                     | v2.15.0, 2026-11-10                                    | Maintained |
|  [13]   | `bitnami/sealed-secrets`                                    | Kubernetes controller        | Apache-2.0                     | v0.41.2, 2026-10-26                                    | Maintained |
|  [14]   | `tellerops/teller`                                          | Rust binary                  | Apache-2.0                     | v2.0.7, 2024-05-20                                     | Dormant    |
|  [15]   | `dotenvx/dotenvx`                                           | JavaScript binary            | BSD-3-Clause                   | v2.38.2, 2026-10-20                                    | Maintained |
|  [16]   | `cyberark/conjur`                                           | Ruby server                  | LGPL-3.0                       | v1.27.0, 2026-06-16                                    | Slowed     |
|  [17]   | `pulumi/esc`                                                | Go CLI and hosted service    | Apache-2.0                     | v0.26.0, 2026-07-09                                    | Archived   |
|  [18]   | `dani-garcia/vaultwarden`                                   | Rust password manager server | AGPL-3.0                       | 1.37.5, 2026-11-01                                     | Maintained |
|  [19]   | `spiffe/spire`                                              | Go workload identity         | Apache-2.0                     | v1.16.0, 2026-11-05                                    | Maintained |
|  [20]   | AWS Secrets Manager, Google Secret Manager, Azure Key Vault | Hosted API                   | Service                        | Service                                                | Maintained |

### [06.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                                     | [WORTH_MINING]                                                                                                                                                                                                         |         [SUBSTRATE]         |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------: |
|  [01]   | Projects of configs per environment, inheritance, service tokens, a download endpoint                                           | Config inheritance and fallback file `pkg/controllers/fallback.go`, `pkg/controllers/secrets.go`, `pkg/http/api.go`; the download `crates/drivers/src/secrets.rs` already calls                                        |             Yes             |
|  [02]   | Projects, configs, service tokens as resources                                                                                  | `doppler_service_token`, which `DESIGN.md` 24.3 uses                                                                                                                                                                   |             Yes             |
|  [03]   | Secrets by environment and folder, sync to destinations, rotation, dynamic secrets, references                                  | Sync engine `backend/src/services/secret-sync/secret-sync-queue.ts`, `secret-sync-fns.ts`; references `secret-v2-bridge/secret-reference-fns.ts`; rotation `ee/services/secret-rotation-v2/`                           |             No              |
|  [04]   | Barrier-encrypted storage, seal and auto-unseal, leases, dynamic secrets, PKI, transit                                          | Lease expiry `internal/vault/expiration.go`; seal manager `internal/vault/seal_manager.go`, `seal_autoseal.go`; dynamic database credentials `internal/builtin/logical/database/`; PKI `internal/builtin/logical/pki/` |             No              |
|  [05]   | Same design as OpenBao                                                                                                          | Nothing OpenBao lacks; BUSL-1.1 bars shipping it                                                                                                                                                                       |             No              |
|  [06]   | Each value of a structured file encrypted under one data key wrapped to age, PGP, or KMS recipients, key groups split by Shamir | Key groups and threshold `sops.go`, `config/config.go`; age key source `age/keysource.go`; MAC over the tree `sops.go`; key service `keyservice/server.go`                                                             |             No              |
|  [07]   | File format of X25519 and plugin recipients                                                                                     | Plugin protocol for hardware-held keys, against `DESIGN.md` 22.6's key-file rule                                                                                                                                       |             No              |
|  [08]   | Rust implementation of age                                                                                                      | `age/src/plugin.rs`, `identity.rs`, `ssh.rs`; the crate the store already pins                                                                                                                                         |           Linked            |
|  [09]   | Vaults and items over a REST server or the hosted API, SDKs on a shared core                                                    | Operator keys held in 1Password, and the Connect server as a hosted form                                                                                                                                               |       Yes, as a form        |
|  [10]   | Projects and machine accounts with access tokens, client-side decryption                                                        | Licence bars linking the SDK in an Apache or MIT engine                                                                                                                                                                | Yes, as a form by API alone |
|  [11]   | End-to-end encrypted apps and environments, service tokens                                                                      | Client-side encryption of every value, the server holding ciphertext alone                                                                                                                                             |             No              |
|  [12]   | `ExternalSecret` and `PushSecret` reconciled from 40+ store providers                                                           | Provider contract `apis/externalsecrets/v1/provider.go`; refresh and ownership `pkg/controllers/externalsecret/`; push direction `pkg/controllers/pushsecret/`                                                         |             No              |
|  [13]   | Secrets encrypted to a controller's key, committed, decrypted in cluster                                                        | Nothing the age records lack                                                                                                                                                                                           |             No              |
|  [14]   | One CLI over many secret stores                                                                                                 | Nothing current                                                                                                                                                                                                        |             No              |
|  [15]   | Encrypted `.env` files, a public key in the file, the private key outside                                                       | Per-value encryption with the recipient in the file                                                                                                                                                                    |             No              |
|  [16]   | Policy-as-code secrets server                                                                                                   | Nothing beyond OpenBao                                                                                                                                                                                                 |             No              |
|  [17]   | Environments composing secrets from providers                                                                                   | Archived                                                                                                                                                                                                               |             No              |
|  [18]   | Bitwarden-compatible server for people's passwords                                                                              | No machine secret API                                                                                                                                                                                                  |             No              |
|  [19]   | Workload identity: nodes and workloads attested, short-lived SVIDs issued                                                       | Attestors `pkg/agent/plugin/workloadattestor/docker/docker.go`, `systemd/systemd.go`; node join `pkg/server/plugin/nodeattestor/jointoken/join_token.go`, `sshpop/sshpop.go`                                           |             No              |
|  [20]   | Each cloud's secret store with IAM                                                                                              | Hosted forms of the secret store on each cloud machine vendor                                                                                                                                                          |        Yes, as forms        |

### [06.3]-[TAKE]

- One data key per record wrapped to each recipient, with a threshold of key groups: SOPS, beyond the plain recipient list `DESIGN.md` 22.6 states
- A MAC over the whole record so a removed or reordered value is caught: SOPS
- Leases with expiry and revocation for every credential the engine makes: OpenBao's `expiration.go`
- Dynamic database credentials per process start: OpenBao's database backend, beside the share credentials Zirbana already draws
- Sync from the store to each place a value is read (CI secrets, a cluster's Secrets): Infisical's secret sync, External Secrets' `PushSecret`
- Config inheritance with a branch per person: Doppler
- Workload identity by attestation in place of a stored token: SPIRE's Docker and systemd attestors

### [06.4]-[GAPS]

- No peer derives which secrets a plan needs from the definition and refuses a plan lacking one by its first reader, as `DESIGN.md` 22.6 does
- SOPS and age hold no operator list tied to a repository's collaborators; Zirbana's records do
- OpenBao and Infisical are servers a company runs and unseals before anything else starts, the circular start a bare definition refuses
- Hardware-held keys can never decrypt an age file without a plugin, which `DESIGN.md` 22.6 reads as a key file for every operator; age's plugin protocol is the unread alternative

### [06.5]-[ZIRBANA]

- Strongest peer: SOPS for record design, OpenBao for leases and dynamic credentials, Doppler as the hosted form
- Substrate: Doppler's API, the `age` crate, each cloud's secret store as later forms
- Zirbana builds: records sealed by age to operators and CI, plan-time refusal of a missing secret, generated secrets per member
- Built code reshaped: `crates/drivers/src/secrets.rs` (Doppler download alone) and `crates/providers/src/doppler.rs`; phase [R] slice [04] (self-hosted secrets) takes key groups, a record MAC, and leases from this section

## [07]-[USER_IDENTITY]

### [07.1]-[INVENTORY]

| [INDEX] | [PEER]                                                                              | [FORM]                     | [LICENSE]                        | [RELEASE]                            | [ACTIVITY]                                                                                |
| :-----: | :---------------------------------------------------------------------------------- | :------------------------- | :------------------------------- | :----------------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | `zitadel/zitadel`                                                                   | Go server, image           | AGPL-3.0                         | v4.20.6, 2026-11-25                  | Maintained                                                                                |
|  [02]   | `zitadel/terraform-provider-zitadel`                                                | OpenTofu provider          | Apache-2.0                       | v3.8.8, 2026-11-17                   | Maintained                                                                                |
|  [03]   | `keycloak/keycloak`                                                                 | Java server, image         | Apache-2.0                       | 26.8.2, 2026-11-05                   | Maintained                                                                                |
|  [04]   | `keycloak/terraform-provider-keycloak`                                              | OpenTofu provider          | Apache-2.0                       | v5.11.0, 2026-11-20                  | Maintained                                                                                |
|  [05]   | `ory/kratos`, `hydra`, `keto`, `oathkeeper`, `polis`                                | Go and TypeScript servers  | Apache-2.0                       | v26.2.0, 2026-03-20                  | Slowed: code lands at releases alone since July 2026, two releases a year from 2027 [S08] |
|  [06]   | `kanidm/kanidm`                                                                     | Rust server                | MPL-2.0                          | v1.12.2, 2026-11-26                  | Maintained                                                                                |
|  [07]   | `sebadob/rauthy`                                                                    | Rust server                | Apache-2.0                       | v0.37.2, 2026-10-19                  | Maintained                                                                                |
|  [08]   | `goauthentik/authentik`                                                             | Python server, Go outposts | MIT and `authentik/enterprise/`  | 2026.8.7, 2026-11-25 + 2026.11.0-rc3 | Maintained                                                                                |
|  [09]   | `authelia/authelia`                                                                 | Go server                  | Apache-2.0                       | v4.39.28, 2026-09-17                 | Maintained                                                                                |
|  [10]   | `logto-io/logto`                                                                    | TypeScript server          | MPL-2.0                          | v1.46.0, 2026-11-05                  | Maintained                                                                                |
|  [11]   | `supertokens/supertokens-core`                                                      | Java core, SDKs            | Apache-2.0 and `ee/`             | v12.5.1, 2026-11-27                  | Maintained                                                                                |
|  [12]   | `better-auth/better-auth`                                                           | TypeScript library         | MIT                              | v1.7.29, 2026-11-28 + v1.8.0-beta.12 | Maintained                                                                                |
|  [13]   | `pocket-id/pocket-id`                                                               | Go server                  | BSD-2-Clause                     | v2.19.3, 2026-11-15                  | Maintained                                                                                |
|  [14]   | `casdoor/casdoor`                                                                   | Go server                  | Apache-2.0                       | v4.32.0, 2026-11-27                  | Maintained                                                                                |
|  [15]   | `lldap/lldap`                                                                       | Rust LDAP server           | GPL-3.0                          | v0.6.3, 2026-04-30                   | Slowed                                                                                    |
|  [16]   | `dexidp/dex`                                                                        | Go federating OIDC server  | Apache-2.0                       | v2.46.1, 2026-10-21                  | Maintained                                                                                |
|  [17]   | `teamhanko/hanko`                                                                   | Go server, web elements    | AGPL-3.0                         | backend/v3.2.0, 2026-11-20           | Maintained                                                                                |
|  [18]   | `hexclave/hexclave`, was Stack Auth                                                 | TypeScript server          | AGPL-3.0 server, MIT clients     | dashboard-v1.0.137, 2026-11-12       | Maintained                                                                                |
|  [19]   | `authgear/authgear-server`                                                          | Go server                  | Apache-2.0                       | 2026-11-19.0, 2026-11-19             | Maintained                                                                                |
|  [20]   | `supabase/auth`                                                                     | Go server                  | MIT                              | v2.199.0, 2026-11-25                 | Maintained                                                                                |
|  [21]   | FusionAuth                                                                          | Image, closed source       | Proprietary, free community plan | 1.71.1, 2026-11-19 (Docker Hub)      | Maintained                                                                                |
|  [22]   | `anomalyco/openauth`                                                                | TypeScript library         | MIT                              | 0.4.3, 2025-03-04                    | Slowed                                                                                    |
|  [23]   | `kanidm/webauthn-rs`                                                                | Rust crate                 | MPL-2.0                          | 0.6.2, 2026-10-31 (crates.io)        | Maintained                                                                                |
|  [24]   | `ramosbugs/openidconnect-rs`                                                        | Rust crate                 | MIT                              | 4.1.0, 2026-10-31                    | Maintained                                                                                |
|  [25]   | `openfga/openfga`, `authzed/spicedb`, `cerbos/cerbos`                               | Go authorization servers   | Apache-2.0                       | v1.23.0; v1.57.1; v0.58.0, 2026-11   | Maintained                                                                                |
|  [26]   | Zitadel Cloud, Clerk, WorkOS, Auth0, Stytch, Descope, Kinde, Cognito, Firebase Auth | Hosted API                 | Service                          | Service                              | Maintained                                                                                |

### [07.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                              | [WORTH_MINING]                                                                                                                                                                                         |           [SUBSTRATE]           |
| :-----: | :----------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-----------------------------: |
|  [01]   | Event-sourced on PostgreSQL: instances, organizations, projects, applications; OIDC, SAML, passkeys, SCIM preview        | Event store `internal/eventstore/eventstore.go`, `write_model.go`, `unique_constraint.go`; commands `internal/command/project_application_oidc.go`, `user_v2_passkey.go`; SCIM `internal/api/scim/`    |               Yes               |
|  [02]   | Resources for orgs, projects, applications, machine users, actions                                                       | Which objects a definition declares and which a person's console owns; the engine's own calls replace it per `docs/design/identity.md`                                                                 |               No                |
|  [03]   | Realms, clients, federation, flows in Java                                                                               | Realm import and export `services/src/main/java/org/keycloak/exportimport/ExportImportManager.java`; 617 MiB idle (`docs/design/identity.md`)                                                          |     Yes, as a second member     |
|  [04]   | Realm and client resources                                                                                               | Declared realm surface                                                                                                                                                                                 |               No                |
|  [05]   | Headless identity (Kratos), OAuth2 server (Hydra), Zanzibar permissions (Keto), gate (Oathkeeper), SAML and SCIM (Polis) | Self-service flows as state machines `selfservice/flow/{login,registration,recovery,settings}/flow.go`, `state.go`; identity schema `identity/identity.go`; open source stated single-tenant [S08]     |               No                |
|  [06]   | One Rust binary: OAuth2 and OIDC, attested passkeys, read-only LDAP, RADIUS, SCIM, replication; no SAML [S10]            | Replication `server/lib/src/repl/{supplier,consumer,ruv}.rs`; credential update sessions `server/lib/src/idm/credupdatesession.rs`; SCIM `server/lib/src/idm/scim.rs`                                  | Yes, as a Rust member candidate |
|  [07]   | Rust OIDC provider with passkeys, embedded Raft SQLite or PostgreSQL                                                     | Clients and providers `src/api/src/clients.rs`, `auth_providers.rs`; events `src/api/src/events.rs`                                                                                                    |               No                |
|  [08]   | Flows of stages, providers for OIDC, SAML, LDAP, RADIUS, SCIM                                                            | Flow and stage model, outposts as separate processes                                                                                                                                                   |               No                |
|  [09]   | Forward-auth portal and certified OIDC provider over file or LDAP users                                                  | Forward-auth contract with a proxy                                                                                                                                                                     |               No                |
|  [10]   | OIDC with organizations and enterprise SSO                                                                               | Organization and enterprise connector model                                                                                                                                                            |               No                |
|  [11]   | Core service with per-language SDKs and session rotation                                                                 | Refresh-token rotation and theft detection                                                                                                                                                             |               No                |
|  [12]   | Library in the app, plugins for organization, passkey, SSO, SCIM, OAuth provider                                         | SCIM server `packages/scim/src/group-provisioning.ts`, `connection-decommission.ts`; organizations `packages/better-auth/src/plugins/organization/index.ts`; `packages/sso`, `packages/oauth-provider` |               No                |
|  [13]   | Passkey-only OIDC, LDAP sync in, SCIM out [S11]                                                                          | `backend/internal/scimsync/`, `webauthn/`, `oidc/`                                                                                                                                                     |               No                |
|  [14]   | Many protocols in one server (OIDC, SAML, CAS, LDAP, SCIM)                                                               | Breadth alone                                                                                                                                                                                          |               No                |
|  [15]   | Light LDAP server for people and groups                                                                                  | LDAP as an output for legacy readers                                                                                                                                                                   |               No                |
|  [16]   | OIDC server federating upstream connectors                                                                               | Connector model                                                                                                                                                                                        |               No                |
|  [17]   | Passkey-first API and elements                                                                                           | Passkey enrollment flow                                                                                                                                                                                |               No                |
|  [18]   | User management with teams and dashboard                                                                                 | Nothing beyond Logto                                                                                                                                                                                   |               No                |
|  [19]   | Auth server with portal                                                                                                  | Nothing beyond Zitadel                                                                                                                                                                                 |               No                |
|  [20]   | JWT auth server over PostgreSQL row security                                                                             | Tokens read by database policies                                                                                                                                                                       |               No                |
|  [21]   | Closed server, tenants and applications                                                                                  | Nothing open to read                                                                                                                                                                                   |               No                |
|  [22]   | Issuer library with pluggable providers                                                                                  | Nothing current                                                                                                                                                                                        |               No                |
|  [23]   | WebAuthn relying party in Rust                                                                                           | Passkey checks in the engine's live cases of a directory                                                                                                                                               |             Linked              |
|  [24]   | OIDC relying party in Rust                                                                                               | The engine's token test flow against a directory                                                                                                                                                       |             Linked              |
|  [25]   | Relationship-based (OpenFGA, SpiceDB) and policy-based (Cerbos) authorization                                            | Tenant SaaS (company [02]) permissions, a category `BRIEF.md` 07 does not list                                                                                                                         |               No                |
|  [26]   | Hosted directories                                                                                                       | Hosted forms of identity; a free start binds passkeys to a vendor's host (`docs/design/identity.md`)                                                                                                   |          Yes, as forms          |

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
- Zitadel's SCIM is a preview without groups (`docs/design/identity.md`); Kanidm holds no SAML [S10]; Ory's open source is single-tenant [S08]: no open server holds tenants, SAML, SCIM with groups, and passkeys together at small memory
- Authorization (relations or policies per tenant) has no category in `BRIEF.md` 07, though company [02] meets it in a first year

### [07.5]-[ZIRBANA]

- Strongest peer: Zitadel
- Substrate: Zitadel v4.20.6 as the default member; Keycloak and Kanidm as other members a later phase measures
- Zirbana builds: projects, clients, scopes, and audiences derived per app; mail through the relay; host as a route
- Built code reshaped: nothing built; phase [I] slice [07] builds Zitadel's instance, and authorization is a category question for the owner

## [08]-[HARDENING]

### [08.1]-[INVENTORY]

| [INDEX] | [PEER]                                             | [FORM]                           | [LICENSE]                               | [RELEASE]                                                     | [ACTIVITY]                           |
| :-----: | :------------------------------------------------- | :------------------------------- | :-------------------------------------- | :------------------------------------------------------------ | :----------------------------------- |
|  [01]   | `coreruleset/coreruleset`                          | Rule corpus                      | Apache-2.0                              | v4.31.0, 2026-11-23                                           | Maintained                           |
|  [02]   | `corazawaf/coraza`                                 | Go WAF library                   | Apache-2.0                              | v3.8.1, 2026-10-02                                            | Maintained                           |
|  [03]   | `corazawaf/coraza-caddy`                           | Caddy module                     | Apache-2.0                              | v2.6.2, 2026-10-08                                            | Maintained                           |
|  [04]   | `corazawaf/coraza-proxy-wasm`                      | Proxy-Wasm filter for Envoy      | Apache-2.0                              | 0.6.0, 2025-07-06                                             | Slowed                               |
|  [05]   | `jcchavezs/coraza-http-wasm-traefik`               | Traefik Wasm plugin              | Apache-2.0                              | v0.3.0, 2024-10-29 [S09]                                      | Slowed                               |
|  [06]   | `ferronweb/coraza-rs`                              | Rust crate `coraza`              | Apache-2.0                              | 0.1.0, 2026-06-11 (crates.io)                                 | Maintained                           |
|  [07]   | `owasp-modsecurity/ModSecurity`                    | C++ library                      | Apache-2.0                              | v3.0.17, 2026-09-29                                           | Maintained by OWASP since 2024 [S06] |
|  [08]   | `bunkerity/bunkerweb`                              | nginx-based WAF, image           | AGPL-3.0                                | v1.6.18, 2026-11-20                                           | Maintained                           |
|  [09]   | `chaitin/SafeLine`                                 | WAF on its own engine, images    | GPL-3.0                                 | v9.4.7, 2026-11-23                                            | Maintained                           |
|  [10]   | `openappsec/openappsec`                            | ML-based WAF attachment          | Apache-2.0                              | 1.1.36, 2026-08-24                                            | Maintained                           |
|  [11]   | Cloudflare WAF and rate limiting rules             | Hosted                           | Service                                 | Free plan: Free Managed Ruleset, one rate limiting rule [S13] | Maintained                           |
|  [12]   | `crowdsecurity/crowdsec`                           | Go agent, local API, AppSec      | MIT                                     | v1.8.2, 2026-10-26 + v1.8.3-rc1                               | Maintained                           |
|  [13]   | `crowdsecurity/cs-firewall-bouncer`                | Go nftables bouncer              | MIT                                     | v0.0.38, 2026-09-29                                           | Maintained                           |
|  [14]   | `maxlerebourg/crowdsec-bouncer-traefik-plugin`     | Traefik plugin                   | Apache-2.0                              | v1.8.2, 2026-11-14                                            | Maintained                           |
|  [15]   | `falcosecurity/falco`                              | C++ eBPF agent                   | Apache-2.0                              | 0.45.2, 2026-10-29                                            | Maintained                           |
|  [16]   | `cilium/tetragon`                                  | Go and eBPF agent                | Apache-2.0                              | v1.8.0, 2026-10-30                                            | Maintained                           |
|  [17]   | `aquasecurity/tracee`                              | Go eBPF agent                    | Apache-2.0                              | v0.24.1, 2025-11-19                                           | Slowed                               |
|  [18]   | `wazuh/wazuh`                                      | C++ agent, manager, indexer      | GPL-2.0, AGPL-3.0 engine                | v4.14.11, 2026-11-25 + v5.0.0-rc2                             | Maintained                           |
|  [19]   | `osquery/osquery`                                  | C++ agent                        | Apache-2.0 or GPL-2.0                   | 5.24.1, 2026-10-29                                            | Maintained                           |
|  [20]   | `fail2ban/fail2ban`                                | Python daemon                    | GPL-2.0                                 | 1.1.1, 2026-08-15                                             | Maintained                           |
|  [21]   | `boinkor-net/governor`                             | Rust crate                       | MIT                                     | 0.10.4, 2025-12-16                                            | Slowed                               |
|  [22]   | `gubernator-io/gubernator`                         | Go distributed rate limiter      | Apache-2.0                              | v2.21.0, 2026-11-03                                           | Maintained                           |
|  [23]   | `envoyproxy/ratelimit`                             | Go rate limit service            | Apache-2.0                              | v1.4.0, 2020-03-16; images from `main`, push 2026-11-21       | Maintained without releases          |
|  [24]   | Unkey                                              | API keys and rate limits, hosted | Unresolved: `unkeyed/unkey` answers 404 | Changelog 2026-11-27 [S14]                                    | Maintained                           |
|  [25]   | Traefik `RateLimit`                                | Inside `traefik/traefik`         | MIT                                     | v3.8.0, in-memory and Redis limiters                          | Maintained                           |
|  [26]   | `CISOfy/lynis`, `aquasecurity/kube-bench`          | Audit scripts                    | GPL-3.0; Apache-2.0                     | 3.1.7, 2026-06-25; v0.16.0, 2026-08-05                        | Maintained                           |
|  [27]   | `aquasecurity/trivy`                               | Go image scanner                 | Apache-2.0                              | v0.76.2, 2026-11-05                                           | Maintained                           |
|  [28]   | `gvisor/gvisor`, `kata-containers/kata-containers` | Sandboxed runtimes               | Apache-2.0                              | release-20261123.2; 4.4.0, 2026-11-17                         | Maintained                           |

### [08.2]-[MINING]

| [INDEX] | [MECHANISM]                                                                                                      | [WORTH_MINING]                                                                                                                                                                             |               [SUBSTRATE]               |
| :-----: | :--------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------: |
|  [01]   | SecLang rules scoring anomalies per request, blocking at a paranoia level and threshold                          | Setup and paranoia `crs-setup.conf.example`; scoring `rules/REQUEST-949-BLOCKING-EVALUATION.conf`; rule families `REQUEST-920`, `REQUEST-942`                                              |         Yes, as the rule corpus         |
|  [02]   | SecLang parsed into rule groups run in phases over a transaction                                                 | Parser `internal/seclang/parser.go`, `rule_parser.go`; transaction phases `internal/corazawaf/transaction.go`, `rulegroup.go`; `http/middleware.go`; plugin points `experimental/plugins/` |           Yes, inside a proxy           |
|  [03]   | Coraza as a Caddy handler                                                                                        | How a proxy hands bodies to a WAF without buffering whole uploads                                                                                                                          |                   No                    |
|  [04]   | Coraza compiled to Proxy-Wasm                                                                                    | Wasm boundary costs                                                                                                                                                                        |                   No                    |
|  [05]   | Coraza compiled to Traefik's http-wasm                                                                           | Reported unreliable for blocking, no release since 2024-10 [S09]                                                                                                                           |                   No                    |
|  [06]   | Rust bindings over Coraza's C library                                                                            | The route by which a Pingora proxy of Zirbana's own runs CRS                                                                                                                               | Linked, if Zirbana builds its own proxy |
|  [07]   | Original SecLang engine                                                                                          | Nothing Coraza lacks                                                                                                                                                                       |                   No                    |
|  [08]   | nginx with ModSecurity, CRS, antibot, limits, CrowdSec, ACME as plugins                                          | Plugin manifests `src/common/core/*/plugin.json`: one place to see every hardening setting a site needs                                                                                    |                   No                    |
|  [09]   | Semantic analysis of payloads in place of regex rules                                                            | Detection by parsing SQL and HTML                                                                                                                                                          |                   No                    |
|  [10]   | Machine-learned anomaly scoring                                                                                  | Nothing current                                                                                                                                                                            |                   No                    |
|  [11]   | Managed rules at Cloudflare's edge                                                                               | Hosted firewall under `cloudflare.tunnel()`; OWASP rules need Pro [S13]                                                                                                                    |             Yes, as a form              |
|  [12]   | Logs acquired, parsed, scored by leaky buckets into decisions; bouncers enforce; AppSec WAF; community blocklist | Acquisition from Docker and journald `pkg/acquisition/modules/{docker,journalctl}/`; AppSec runner `pkg/acquisition/modules/appsec/appsec_runner.go`; buckets `pkg/leakybucket/`           |                   Yes                   |
|  [13]   | Decisions to nftables sets                                                                                       | Bans enforced in a set, never in rules per address                                                                                                                                         |                   Yes                   |
|  [14]   | Yaegi plugin asking CrowdSec per request, AppSec forwarding                                                      | Fail-open against fail-closed when AppSec is unreachable [S15]                                                                                                                             |                   Yes                   |
|  [15]   | Syscall events matched against YAML rules                                                                        | Rule loading and compiling `userspace/engine/rule_loader_compiler.cpp`, `evttype_index_ruleset.cpp`                                                                                        |       Yes, as an agent candidate        |
|  [16]   | eBPF tracing policies with in-kernel enforcement                                                                 | Policy model `pkg/k8s/apis/cilium.io/v1alpha1/tracing_policy_types.go`; enforcer `pkg/sensors/tracing/enforcer.go`                                                                         |       Yes, as an agent candidate        |
|  [17]   | eBPF runtime detection                                                                                           | Nothing beyond Falco and Tetragon                                                                                                                                                          |                   No                    |
|  [18]   | Agent, manager, indexer, dashboard                                                                               | A SIEM, heavier than a first year                                                                                                                                                          |                   No                    |
|  [19]   | Host state as SQL tables                                                                                         | Drift queries of a machine's baseline                                                                                                                                                      |                   No                    |
|  [20]   | Regex over logs, bans by firewall action                                                                         | Superseded by CrowdSec                                                                                                                                                                     |                   No                    |
|  [21]   | GCRA rate limiting in memory                                                                                     | `governor/src/gcra.rs`, `quota.rs`, `state.rs`: limits inside a Rust proxy or the relay                                                                                                    |                 Linked                  |
|  [22]   | Peer-to-peer limits, owner by consistent hash, `GLOBAL` limits replicated                                        | `algorithms.go`, `global.go`, `replicated_hash.go`, `peer_client.go`: limits across machines with no store                                                                                 |                   No                    |
|  [23]   | Descriptor-keyed limits in Redis behind Envoy                                                                    | `src/config/config_impl.go`, `src/redis/fixed_cache_impl.go`                                                                                                                               |                   No                    |
|  [24]   | Key verification, per-key limits, decaying windows                                                               | Limits per customer key of an API product (company [10]) [S14]                                                                                                                             |                   No                    |
|  [25]   | Token bucket per source, in memory or Redis with a Lua script                                                    | `pkg/middlewares/ratelimiter/redis_limiter.go`, `lua.go`: limits across machines over the Valkey member                                                                                    |                   Yes                   |
|  [26]   | Host and K3s benchmarks                                                                                          | Checks a baseline's `plan` can state                                                                                                                                                       |                   No                    |
|  [27]   | Image and configuration vulnerability scan                                                                       | A release step scanning each built image                                                                                                                                                   |        Yes, as a step candidate         |
|  [28]   | Sandboxed container runtimes                                                                                     | Isolation of sandboxes and model code (company [03])                                                                                                                                       |            Yes, as runtimes             |

### [08.3]-[TAKE]

- Anomaly scoring with a paranoia level, never one rule blocking alone: CRS
- One rule language run by an engine inside the proxy, no extra hop: Coraza, and Traefik Hub's built-in Coraza [S09]
- Decisions as data shared across machines and a community, enforced by bouncers at the firewall and the proxy: CrowdSec
- Bans held in an nftables set: `cs-firewall-bouncer`
- In-kernel enforcement from a declared policy: Tetragon
- Limits keyed by a declared descriptor, kept in the store a backend already has: Envoy's ratelimit, Traefik's Redis limiter over Valkey

### [08.4]-[GAPS]

- No peer derives WAF exclusions from what an app declares (its upload paths, its JSON bodies), so CRS false positives are tuned by hand per site
- Traefik's open-source Coraza runs only as a Wasm plugin reported unreliable for blocking [S09], and its native Coraza is Traefik Hub's
- CrowdSec's Traefik plugin blocks every site when AppSec is unreachable by default [S15], a shared failure `BRIEF.md` 10 refuses unless stated
- No design section of `DESIGN.md` and no slice of `PLAN.md` holds hardening, though `BRIEF.md` 07 lists it inside

### [08.5]-[ZIRBANA]

- Strongest peer: CrowdSec for machines and proxy, CRS for request rules
- Substrate: CrowdSec agent and its nftables bouncer, CRS v4.31.0, Traefik's Redis limiter over Valkey, Cloudflare's managed rules under the Tunnel form
- Zirbana builds: WAF exclusions and limits derived from app rows, one decision path per machine, the stated failure mode of each check
- Built code reshaped: nothing built and no phase; `phases-after-07.md` row of hardening names CrowdSec, Falco, gVisor, and Kata, and the owner rules which phase holds it

## [09]-[BRIEF_AND_DOCS]

`BRIEF.md` section 06 lists 25 peers and none of this area's, though its members (Traefik, Tailscale, Zitadel, Doppler, Cloudflare) are the product's defaults. Peers it misses:
- Caddy: proxy, automatic certificates, and one atomically loaded configuration, the nearest peer to the edge category whole
- Pangolin: tunnel, proxy, certificates, and identity-aware access in one self-hosted product, the nearest peer to this area whole, kept in a database behind a dashboard
- Tailscale with `tsnet` and `tailscale-rs`: private network, service addresses by Services, and operator access by SSH rules
- external-dns, DNSControl, octoDNS: zones as code with ownership
- cert-manager and certmagic: certificates ordered and renewed without a person
- SOPS, OpenBao, Infisical: secrets as encrypted records, leases, and sync
- Zitadel, Keycloak, Kanidm, Ory: directories, Kanidm the one in Rust
- CrowdSec and Coraza with CRS: hardening of machines and routes
- kamal-proxy appears only inside row [09]'s Kamal, though its gate and drain are the release design `DESIGN.md` 15.4 follows

Facts of other files this reading overturns or dates:
- `phases-after-07.md` section 04 states that open-source `RateLimit` counts per instance and never across machines; Traefik v3.8.0 holds `redis_limiter.go`, a limiter over Redis and so over the Valkey member
- `DESIGN.md` 15.1 has the engine drive no `tailscaled` of its own; `tailscale-rs` v0.7.1 joins a tailnet inside a Rust process with no daemon [S02], and routes no subnet yet
- `coverage.md` section 03 reads Headscale v0.29.7 and NetBird v0.83.2; v0.29.8 and v0.84.0 are newest
- ModSecurity is maintained by OWASP with releases on 2026-09-29 [S06], not ended
- Let's Encrypt profiles and the CA/Browser Forum's falling lifetimes [S03] [S05] enter certificate renewal, which `DESIGN.md` 15.6 states without a profile

## [10]-[UNRESOLVED]

- Unresolved: Unkey's repository, since `unkeyed/unkey` answers 404 through GitHub's API on 2026-11-29; its changelog is live [S14]
- Unresolved: HAProxy's newest 3.4 patch release, kept on `git.haproxy.org`; GitHub's mirror shows tag `v3.4.0` and `v3.5-dev14`
- Unresolved: whether 1Password's SDK core is linkable from Rust; its Go SDK is MIT and the Connect image is proprietary
- Unresolved: Keycloak's SCIM state at 26.8.2, read in no source this round
- Unresolved: release numbers of hosted APIs (Cloudflare, Route 53, deSEC, Doppler, cloud secret managers, hosted directories), which version no software a consumer runs
- Unresolved: whether Traefik's Redis limiter keeps its count when Valkey restarts, read in no trial

## [11]-[SOURCES]

| [INDEX] | [SOURCE]                                                                                                                                        | [URL]                                                                                                                                                                               | [DATE]                 |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------- |
|  [01]   | Every `owner/repo` of sections 02 to 08: metadata, releases, tags, trees, license files                                                         | `https://github.com/<owner>/<repo>`, read as `https://api.github.com/repos/<owner>/<repo>`                                                                                          | 2026-11-29             |
|  [02]   | crates.io: `rustls-acme`, `mail-auth`, `cloudflare`, `webauthn-rs`, `tailscale`, `boringtun`, `defguard_wireguard_rs`, `coraza`, `bitwarden-sm` | `https://crates.io/api/v1/crates/<crate>`                                                                                                                                           | 2026-11-29             |
|  [03]   | PyPI: `octodns`, `octodns-cloudflare`, `dns-lexicon`, `checkdmarc`                                                                              | `https://pypi.org/pypi/<package>/json`                                                                                                                                              | 2026-11-29             |
|  [04]   | Docker Hub: `1password/connect-api`, `fusionauth/fusionauth-app`                                                                                | `https://hub.docker.com/v2/repositories/<image>/tags`                                                                                                                               | 2026-11-29             |
|  [05]   | Tailscale Services generally available                                                                                                          | <https://tailscale.com/blog/services-ga>                                                                                                                                            | 2026-02-19             |
|  [06]   | `tailscale-rs` README, Caveats and Status                                                                                                       | <https://github.com/tailscale/tailscale-rs/blob/main/README.md>                                                                                                                     | 2026-11-29             |
|  [07]   | Let's Encrypt six-day and IP certificates generally available                                                                                   | <https://letsencrypt.org/2026/01/15/6day-and-ip-general-availability>                                                                                                               | 2026-01-15             |
|  [08]   | Certbot profile and IP address flags                                                                                                            | <https://letsencrypt.org/2026/03/11/shorter-certs-certbot>                                                                                                                          | 2026-03-11             |
|  [09]   | CA/Browser Forum ballot SC-081v3 schedule                                                                                                       | <https://monitorssl.eu/learn/shorter-certificate-lifetimes>                                                                                                                         | 2026-11-13             |
|  [10]   | ModSecurity under OWASP, releases of 2026-09-29                                                                                                 | <https://zopanel.net/blog/modsecurity-owasp-crs-hosting>                                                                                                                            | 2026-11-09             |
|  [11]   | HAProxy 3.3 announcement, 3.4 named latest                                                                                                      | <https://www.haproxy.com/blog/announcing-haproxy-3-3>                                                                                                                               | 2025-11-26             |
|  [12]   | Ory open source release policy                                                                                                                  | <https://github.com/ory/kratos/discussions/4640>, <https://mig5.net/news/ory-identity-crisis/>                                                                                      | 2026-11-12, 2026-11-19 |
|  [13]   | Traefik Hub's built-in Coraza; the Wasm plugin's last release                                                                                   | <https://traefik.io/blog/php2shell-buy-time-with-a-waf-then-patch-the-servers>, <https://dev.to/postmanpat/eight-reasons-i-switched-from-traefik-to-haproxy-ingress-5fmg>           | 2026-10-23, 2026-11-23 |
|  [14]   | Kanidm feature list without SAML                                                                                                                | <https://hysenlabs.com/projects/kanidm-kanidm>, <https://github.com/kanidm/kanidm/discussions/4154>                                                                                 | 2026-09-22, 2026-02-19 |
|  [15]   | Pocket ID LDAP in and SCIM out                                                                                                                  | <https://papyrus.z29k.com/en/gemshelf/pocket-id/>                                                                                                                                   | 2026-11-16             |
|  [16]   | deSEC token scopes, bulk RRsets, and rate limits                                                                                                | <https://talk.desec.io/t/token-scoping-allow-recursive/1874>, <https://talk.desec.io/t/api-rate-limits-in-the-context-of-terraform-opentofu-ansible-etc-automation/1589>            | 2026-11-18, 2025-11-14 |
|  [17]   | Cloudflare WAF on the Free plan                                                                                                                 | <https://www.amariq.com/blogs/cloudflare-waf-free-plan-what-you-get-and-what-you-do-not>, <https://developers.cloudflare.com/changelog/post/2026-10-21-emergency-waf-release-free/> | 2026-10-22, 2026-10-21 |
|  [18]   | Unkey changelog, decaying-window rate limits                                                                                                    | <https://www.unkey.com/changelog/2026-11-27.md>                                                                                                                                     | 2026-11-27             |
|  [19]   | CrowdSec AppSec on Traefik, unreachable-block default                                                                                           | <https://www.crowdsec.net/blog/waf-traefik-crowdsec>, <https://elearning.rousseltm.fr/article/en/protecting-traefik-with-crowdsec-the-bouncer-plugin-488>                           | 2026-07-24, 2026-11-07 |
