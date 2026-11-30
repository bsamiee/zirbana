# [HARDENING]

Checks standing between the internet and an environment's routes and machines, and between a build and a release: a firewall over routes, rate limits, bans of hostile addresses, and image scanning, each with its failure mode stated.

## [01]-[FORMS]

| [INDEX] | [CHECK]        | [RUNS_AS]                                                         | [ON_FAILURE]                                   |
| :-----: | :------------- | :---------------------------------------------------------------- | :--------------------------------------------- |
|  [01]   | Route firewall | CrowdSec's AppSec component running OWASP CRS, asked by the proxy | Opens: requests pass, a derived rule fires     |
|  [02]   | Rate limit     | API gateway's count, asked by the proxy                           | Opens on its counter server, closes on its own |
|  [03]   | Ban            | CrowdSec agent per machine, its decisions in nftables sets        | Kept: held bans stay in the kernel's sets      |
|  [04]   | Image scan     | BuildKit's SBOM attestation, matched against OSV                  | Closes: no release of an image it cannot judge |

- Every environment with machines holds each check with no row, and `local` holds none, since nothing there takes public traffic
- Firewalls closing on their own failure would fail every route of a machine together, so it opens and alerts
- Limits open when their counter server fails, and a machine's limited routes answer 500 while its own gateway is down, as its gated routes do
- Scanning closes, since a release waits for its judgement and nothing serving fails meanwhile

## [02]-[FIREWALL]

Every route's requests are judged by OWASP CRS before they reach their target:
- CrowdSec's AppSec component runs CRS on each machine, asked by its proxy before each forward
- Traefik asks through the CrowdSec bouncer plugin, with `crowdsecAppsecFailureBlock` and `crowdsecAppsecUnreachableBlock` off and `updateMaxFailure` at -1
- Under nginx the proxy asks through CrowdSec's nginx bouncer, whose `APPSEC_FAILURE_ACTION` defaults to `passthrough` and whose unreachable local API passes
- CRS runs at paranoia level 1 and its anomaly threshold of 5, its own defaults, so one critical rule, scoring 5, blocks alone
- Requests scoring past that threshold are answered 403
- Rule exclusions are catalog data per member and base (the directory's login paths, framework bodies CRS misreads), so no consumer tunes one
- Routes to a `{ tcp }` port and bucket hosts take no firewall, since neither holds an HTTP request the proxy reads
- Blocked requests are log records with their rule ids and route, and a derived rule fires on a route's first block of a day
- Under `cloudflare.tunnel()` every request still reaches its machine's proxy, so the same rules judge it
- Cloudflare's managed rules take no form, since its OWASP set needs a paid plan and repeats CRS

## [03]-[RATE_LIMITS]

`limit` of a route is `{ requests, per }`, counted per client address across every machine:
- Each limited route's proxy asks its machine's API gateway, which counts every machine's requests in one counter of its own Valkey server
- Client addresses come from the edge: the connection's on the self-hosted edge, `CF-Connecting-IP` under a Tunnel, whose connector sends every request
- Requests past a limit are answered 429 with `Retry-After`, the app never called
- Routes stating no `limit` take none, and limits per customer key are the API gateway's
- Tailnet addresses are never limited, so operators and CI pass

## [04]-[BANS]

Each machine runs CrowdSec's agent and its firewall bouncer, and each environment one local API:
- Agent reads the journal and Docker's container logs, the proxy's access log among them
- It scores each source by scenarios the catalog selects per member and baseline: SSH, HTTP probing, credential stuffing on the directory
- Local API is placed by derived placement, its store CrowdSec's default SQLite on its own volume, so one decision reaches every machine
- Losing that volume loses held bans alone: bans last hours, agents register again at the next apply, and the blocklist is pulled again
- Firewall bouncer is a daemon of each baseline writing decisions into nftables sets, so a ban holds in the kernel under one rule
- Bans last 4 hours, CrowdSec's default, and repeat offenders take its escalation
- Local API registers with CrowdSec's central API at its first start and pulls its community blocklist into the same sets
- Tailnet's range and each machine's own addresses are allowlisted, so no operator, CI job, or machine bans another
- Under `'cluster'` the agent is a DaemonSet and the bouncer stays a daemon on each node
- `plan` prints each scenario set per machine, and `zirbana logs` reads decisions as log records

## [05]-[IMAGE_SCANNING]

Every image a release deploys is scanned before its first container starts:
- Each build takes BuildKit's SBOM attestation, an SPDX document its scanner plugin writes beside the image, so no second scanner reads layers
- Engine matches each package of that SBOM against OSV through `querybatch`, over a client generated from OSV's published Swagger document
- `querybatch` answers each match's id and modified time alone, following each query's `next_page_token`, and `GET /v1/vulns/{id}` reads each distinct id whole
- Severities, affected ranges, and fixed versions come from those whole records, kept by id and modified time between scans
- Packages holding a vulnerability of severity high or critical with a fixed version refuse their image's release
- Each refusal names its package, vulnerability, and fixing version
- Every other vulnerability is printed by `plan` beside its image, and a fix released later is found by the daily drift job's scan of every running image
- Images named by `image(reference)` take the same scan of their own attestation, or of an SBOM BuildKit writes for them where none is attached
- Catalog members' images are scanned at their pin's bump, so a member pin holding a refused vulnerability never reaches `main`
- OSV unreachable, or a page or record a scan could not read, leaves the release waiting, and the plan names the scan as its one waiting step
