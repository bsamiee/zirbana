# [VENDOR_DOUBLES_2]

Second investigation of how a machine vendor's module is tried with no vendor account and no payment, from its first write through every commit after it, read and run on 2026-11-25 at `BASE` `a6acb52`. It extends `vendor-doubles.md`, whose rows hold and are not repeated: it adds the cadence maintained projects use for the same problem, a stand-in run that needs no nested virtualization, stand-ins and catalogs the first file did not read, and corrections to that file. Sources were read in each project at the commit or tag named in its row through the GitHub API; runs took place on this Mac (Apple M4 Max, macOS 27.2.1) with OpenTofu 1.13.10, `lxc/incus` 1.2.1, and `hashicorp/google` 8.12.0. Every object was named `zirbana-trial-research-vendor-doubles-2-...` and removed, and Colima, `~/.lima`, `~/.ssh`, Docker's settings and contexts, and launchd were read the same before and after, `~/.lima`'s own modification time aside. No vendor account was made, no vendor was paid, and the only calls to vendors were unauthenticated catalog reads of section 04.

## [01]-[PEERS]

No maintained project in any language emulates DigitalOcean, OVHcloud, Scaleway, Vultr, Akamai, UpCloud, Contabo, or Oracle in a form their providers drive (`vendor-doubles.md` 05, and the searches of section 03). Maintained projects that ship a module per cloud vendor solve the same problem in one pattern: a local machine per commit with no account, and each vendor on a schedule with that project's own account:

| [INDEX] | [PROJECT]                                   | [EVERY_COMMIT]                                                         |
| :-----: | :------------------------------------------ | :--------------------------------------------------------------------- |
|  [01]   | `canonical/cloud-init` at `d8f758fcc2`      | Integration suite on LXD system containers on `ubuntu-latest`          |
|  [02]   | `lxc/terraform-provider-incus` `dcdbad0c3e` | Acceptance tests against Incus installed on `ubuntu-24.04`, `TF_ACC=1` |
|  [03]   | `kubernetes-sigs/cluster-api` v1.14.4       | Pre-submit e2e on its Docker provider, machines as containers          |
|  [04]   | `cluster-api-provider-digitalocean`         | Unit tests                                                             |
|  [05]   | `canonical/cloud-init` datasources          | Unit tests over recorded metadata per vendor                           |

Vendors each project of that table runs:

| [INDEX] | [PROJECT]                                   | [VENDORS]                                                     |
| :-----: | :------------------------------------------ | :------------------------------------------------------------ |
|  [01]   | `canonical/cloud-init` at `d8f758fcc2`      | EC2, Azure, GCE, OCI, IBM by cron `2 22 * * 1,4` with secrets |
|  [02]   | `lxc/terraform-provider-incus` `dcdbad0c3e` | None needed                                                   |
|  [03]   | `kubernetes-sigs/cluster-api` v1.14.4       | Each infrastructure provider's own e2e with its own account   |
|  [04]   | `cluster-api-provider-digitalocean`         | DigitalOcean with `DIGITALOCEAN_ACCESS_TOKEN` and a janitor   |
|  [05]   | `canonical/cloud-init` datasources          | Same as row [01]                                              |

- Cloud-init's pull-request workflow builds its package, sets up LXD, and writes `[lxd]` alone into `pycloudlib.toml` (`.github/workflows/24-pr-integration.yml:3-11,26,56,67`), and its suite defaults to `PLATFORM = "lxd_container"` (`tests/integration_tests/integration_settings.py:30`)
- Cloud-init's vendor runs are separate workflows on a schedule (`131-daily-integration-24.04-ec2.yml:21,33-35`), and no workflow names DigitalOcean, Vultr, Linode, or OVHcloud
- Cloud-init's unit tests hold datasource fixtures (`tests/unittests/sources/test_<vendor>.py`) for these vendors:
  - DigitalOcean, Vultr, UpCloud, Scaleway, Hetzner, Oracle, EC2, GCE, and Azure
  - Fixtures test cloud-init's reading of each vendor's metadata and nothing of a vendor's API
- Incus provider workflow (`.github/workflows/test.yml:1-5,19,64-75`) gives a hosted Linux runner Incus with no setup of its own:
  - Workflow runs on `push` and `pull_request`, installs Incus from Zabbly's packages, and adds a trust token
  - Workflow sets `core.storage_buckets_address`
- Cluster API runs its pre-submit e2e through `test/e2e/config/docker.yaml` on Prow (`docs/book/src/developer/core/testing.md:208,259`), and its DigitalOcean provider reads a real token (`cloud/scope/sessions.go`) and deletes leaked resources with `hack/do-janitor/do-janitor.go`

## [02]-[TRIALS_RUN]

### [02.1]-[INCUS_SYSTEM_CONTAINER]

Document of `vendor-doubles.md` 02 [04] ran with its instance changed to `type: container`, image `images:debian/13/cloud` (arm64, build `20261118_05:24`), and `security.nesting: true`, in a Lima guest of `vmType: vz` with no `nestedVirtualization`:

| [INDEX] | [ACT]                                | [RESULT]                                                                                         |
| :-----: | :----------------------------------- | :----------------------------------------------------------------------------------------------- |
|  [01]   | Create network, ACL, zone, instance  | 5 created in 7 s, IPv4 known at create                                                           |
|  [02]   | Boot with the engine's cloud-config  | Cloud-init 25.1.4 `done` through `DataSourceNoCloud`, `sudo` installed, systemd `running`        |
|  [03]   | SSH                                  | Refused: the image holds no `openssh-server`                                                     |
|  [04]   | Same, `openssh-server` in `packages` | Replaced in 9 s, cloud-init done 2 s later, `ssh-keyscan` gave the engine's Ed25519 host key     |
|  [05]   | Root login                           | Engine's key logged in as `root`, uid 0                                                          |
|  [06]   | Docker by `get.docker.com`           | 29.10.1 in 15 s, `overlayfs`, cgroup 2, `hello-world` ran, a published port answered 200         |
|  [07]   | Firewall                             | Port 80 answered, 8080 shut; a rule added by hand opened 8080, `plan` showed it, `apply` shut it |
|  [08]   | DNS                                  | AXFR to a configured peer gave `web` at the instance address; a plain A query got no answer      |
|  [09]   | Destroy                              | 5 destroyed                                                                                      |

- `openssh-server` installed after cloud-init's `ssh` module kept the host key the engine wrote, since its post-install script generates only absent keys
- Incus's DNS listener on `127.0.0.1:5353` failed beside systemd-resolved's mDNS on the same port in Debian 13, and listened on `127.0.0.1:8853`
- Incus serves a zone to the peers listed in `peers.<name>.address` alone, so a test reads a record by AXFR or through the API

### [02.2]-[JAISCLOUD_GCP]

JaisCloud GCP 0.1.1, its static Linux binary run in an `alpine:3.22` container with no Docker socket on `127.0.0.1:18080`, took a network, subnetwork, firewall, instance with `user-data` and `ssh-keys` metadata, zone, record, and bucket through `hashicorp/google` 8.12.0 with `compute_custom_endpoint`, `dns_custom_endpoint`, and `storage_custom_endpoint`:
- Network, firewall, and bucket were created
- Provider refused to read the subnetwork and the zone: `subnetwork_id: '' expected type 'int', got unconvertible type 'string', value: '12387335876764033111'`, an identifier above 2^63, and the same for `managed_zone_id`, on every name tried
- Instance's create stopped at `Error resolving image name 'debian-cloud/debian-13'`, a 501 for image lookup
- Its README states Compute is "metadata-only", `metadata` is "cosmetic", and images, `instances.setMetadata`, and `operations.wait` answer 501 (`README-GCP.md:43,681` at v0.1.1)

## [03]-[STAND_INS_FOUND]

Projects the first file did not read, each read at the commit or tag named:

| [INDEX] | [PROJECT]                                 | [NEWEST]              | [SERVES]                                                       |
| :-----: | :---------------------------------------- | :-------------------- | :------------------------------------------------------------- |
|  [01]   | `jaisrajms/jaiscloud`, AWS and GCP, Go    | `v0.1.1`, 2026-10-27  | Google Compute, Cloud DNS, Storage as records; AWS unread      |
|  [02]   | `hashicorp/terraform-provider-tfcoremock` | `v0.6.0`, 2026-10-30  | Any resource type named in a JSON file, state as files on disk |
|  [03]   | `aws/amazon-ec2-metadata-mock`            | `v1.13.0`, 2025-02-13 | EC2's metadata service with user data, outside EC2             |
|  [04]   | `andrewsomething/do-api-slugs`            | `5a13d4c9fd`, 2025-05 | DigitalOcean's sizes, regions, and images with no token        |

What each project of that table loses:

| [INDEX] | [PROJECT]                                 | [LOSES]                                                        |
| :-----: | :---------------------------------------- | :------------------------------------------------------------- |
|  [01]   | `jaisrajms/jaiscloud`, AWS and GCP, Go    | Section 02.2: the provider fails on its identifiers and images |
|  [02]   | `hashicorp/terraform-provider-tfcoremock` | Every vendor decision, as `mock_provider` loses them           |
|  [03]   | `aws/amazon-ec2-metadata-mock`            | No commit in 90 days; serves no vendor API                     |
|  [04]   | `andrewsomething/do-api-slugs`            | Third-party proxy with a CDN cache; catalog alone              |

- JaisCloud has one maintainer, 100 commits in 90 days, and an Apache-2.0 `LICENSE` file that GitHub's metadata reads as `NOASSERTION`
- `tfcoremock` names each dynamic resource by its key (`internal/resource/resource.go:44-46` at v0.6.0):
  - `required_providers` mapping `digitalocean` to `hashicorp/tfcoremock` serves `digitalocean_droplet`
  - Schema takes its own format, and drift is made by editing a file under `terraform.resource`
- `do-api-slugs` proxies DigitalOcean's API "so that an API token is not required" (`README.md:10`), served at `slugs.do-api.dev/api/sizes`, `/api/regions`, and `/api/images/distros`
- UpCloud's client reads `UPCLOUD_DEBUG_API_BASE_URL` (`UpCloudLtd/upcloud-go-api@5fdf510fa0:upcloud/client/client.go:25,63`), and Contabo's provider takes `api` and `oauth2_token_url` (`contabo/terraform-provider-contabo@v0.1.44:contabo/provider.go:23-32`), so both reach a stand-in, and neither has one
- Searches of GitHub repositories sorted by update on 2026-11-25 found nothing for these queries:
  - "localstack digitalocean", "digitalocean local emulator", "droplet emulator", "vps api emulator"
  - "cloud api emulator terraform", "fake cloud provider terraform testing", "vultr api mock server"
  - "linode emulator", "ovh api mock", "upcloud mock api", "contabo mock", "oci emulator oracle cloud"
- Search "multi-cloud emulator" found JaisCloud and one empty project

## [04]-[CATALOGS_WITH_NO_ACCOUNT]

Vendors refuse a plan, region, or image their catalog lacks, and most catalogs answer with no credential (each a `GET` from this Mac):

| [INDEX] | [VENDOR]     | [ENDPOINT]                                                          | [ANSWER]                    |
| :-----: | :----------- | :------------------------------------------------------------------ | :-------------------------- |
|  [01]   | DigitalOcean | `api.digitalocean.com/v2/sizes`, `/v2/regions`                      | 401                         |
|  [02]   | DigitalOcean | `slugs.do-api.dev/api/sizes`, `/api/regions`, `/api/images/distros` | 200, third party            |
|  [03]   | Vultr        | `api.vultr.com/v2/plans`, `/v2/regions`                             | 200                         |
|  [04]   | Akamai       | `api.linode.com/v4/linode/types`, `/v4/regions`                     | 200                         |
|  [05]   | Scaleway     | `api.scaleway.com/instance/v1/zones/<zone>/products/servers`        | 200, 50 types in `fr-par-1` |
|  [06]   | OVHcloud     | `eu.api.ovh.com/v1/order/catalog/public/cloud?ovhSubsidiary=FR`     | 200, 7.9 MB                 |
|  [07]   | AWS          | `pricing.us-east-1.amazonaws.com/offers/v1.0/aws/AmazonEC2/...`     | 200                         |
|  [08]   | UpCloud      | `api.upcloud.com/1.3/plan`, `/1.3/zone`                             | 401                         |
|  [09]   | Contabo      | `api.contabo.com/v1/compute/instances`                              | 401                         |

- Through the proxy, `s-2vcpu-4gb` at $24 a month sold in `ams3 blr1 fra1 lon1 nyc1 nyc2 nyc3 sfo2 sfo3 sgp1 syd1`, and `debian-13-x64` and `ubuntu-26-04-x64` were listed
- Vendor values a catalog lacks are refused at planning with no account once the catalog is data of `crates/providers`
- Scheduled job that reads these endpoints finds the day a vendor drops a plan or region

## [05]-[CADENCE]

Each stage is placed where the peers of section 01 place it:

| [INDEX] | [WHEN]                    | [WHAT_RUNS]                                                                                                 |
| :-----: | :------------------------ | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | Every edit and commit     | JSON snapshots, `tofu validate`, `tofu plan -refresh=false` first-boot rules, vendor values by catalog data |
|  [02]   | Every commit, CI on Linux | Incus system containers for every machine case; AWS Emulator for the AWS module                             |
|  [03]   | Every commit, on a Mac    | Same as row [02] inside a Lima guest of the test run's own                                                  |
|  [04]   | Daily                     | Each catalog of section 04 read again and diffed against the data                                           |
|  [05]   | Scheduled, later          | One live case per vendor with an account, and a janitor that deletes `zirbana-trial-` leftovers             |

What each stage of that table needs:

| [INDEX] | [WHEN]                    | [NEEDS]                           |
| :-----: | :------------------------ | :-------------------------------- |
|  [01]   | Every edit and commit     | Cached providers, no network      |
|  [02]   | Every commit, CI on Linux | Hosted runner, no KVM, no account |
|  [03]   | Every commit, on a Mac    | Any Apple silicon, no nesting     |
|  [04]   | Daily                     | Network, no account               |
|  [05]   | Scheduled, later          | Owner's account at that vendor    |

## [06]-[OWNER_CHOICE]

AWS's Free account plan "ensures you won't incur any charges", gives $100 in credits with up to $100 more, and closes the account after six months or when credits run out, unless upgraded (`docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/free-tier-plans.html`). EC2 is on that plan with `t4g.micro` and `t4g.small` free-tier eligible (`docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-free-tier-usage.html`). The AWS module can take a real live case at no charge on that plan:

| [INDEX] | [OPTION]                     | [COST]                                                                                   |
| :-----: | :--------------------------- | :--------------------------------------------------------------------------------------- |
|  [01]   | AWS Emulator alone           | Nothing; AWS's quota, IPv4 price, and image `disable_root` stay untried                  |
|  [02]   | AWS Free plan, one live case | No charge; an account made, closed after six months, services limited to the plan's list |

## [07]-[RECOMMENDATION]

Phase [07] keeps the layers of `vendor-doubles.md` 09 and runs them on the cadence of section 05, with one change: the machine stand-in of every live case is an Incus system container, not a VM. It booted Debian 13 with the engine's cloud-config, host key, root login, Docker, firewall, and record in seconds, under no nested virtualization, so it runs on every Apple silicon Mac and on a hosted Linux runner, as cloud-init and the Incus provider run per commit. The stand-in's image is `images:debian/13/cloud` with `openssh-server` added before the test, so the engine's cloud-config stays byte for byte what a vendor receives. Vendor values are checked against each vendor's public catalog as data, refreshed daily. A live case at a vendor runs on a schedule once the owner holds an account there, as every peer does.

Caveats of that recommendation:
- System containers share the guest kernel, so kernel modules, `sysctl` outside its namespace, and a kernel `tailscaled` (trial [19]) need a VM:
  - Those cases take a VM or a `tun` device passed in
  - Incus VM keeps the boot path of `vendor-doubles.md` 02 [04] for those cases
- Linuxcontainers' cloud image holds no `openssh-server`, where every vendor image does, so a stand-in image adds it, untried as a published image
- Incus's network is a bridge with no public address, and its datasource is NoCloud:
  - Neither a vendor's metadata service nor its public address is proven
- DigitalOcean's catalog answers only through a third party's cached proxy, and UpCloud's and Contabo's not at all
- No stand-in exists for any plain-machine vendor's API: those modules rest on layer 1 of `vendor-doubles.md` 09 until an account exists
- Incus vendor module in `crates/providers` driven by a test is a module a consumer could declare, and a test-only document leaves `crates/providers` untried by that case

Alternatives, and what each loses:

| [INDEX] | [ALTERNATIVE]                               | [LOSES]                                                                           |
| :-----: | :------------------------------------------ | :-------------------------------------------------------------------------------- |
|  [01]   | Incus VM under nested virtualization        | M3 or later on a Mac, minutes per boot, KVM on a runner                           |
|  [02]   | JaisCloud GCP for Google                    | Subnetwork, zone, and instance, all refused by the provider                       |
|  [03]   | `tfcoremock` in place of a vendor provider  | Every replace and update rule of the vendor's provider, and a hand-written schema |
|  [04]   | EC2 metadata mock beside Debian's EC2 image | Upkeep, no commit in 90 days; vendors but AWS                                     |
|  [05]   | `docker:dind` as the machine                | Systemd, cloud-init, and the engine's boot data                                   |

## [08]-[CONTRADICTIONS]

- `vendor-doubles.md:152`, `:133`: Incus VM with nested virtualization as the stand-in; a system container served every act with none
- `vendor-doubles.md:160`: "A Mac before M3 runs no nested guest" stops no case a system container serves
- `vendor-doubles.md:81`: JaisCloud GCP holds Cloud DNS zones as records; `hashicorp/google` 8.12.0 refused to read one
- `vendor-doubles.md:192`: Settled: an Incus zone answers AXFR to a listed peer alone, and port 5353 is systemd-resolved's in Debian 13
- `vendor-doubles.md:189`: Floci runs user data as a script (`docs/services/ec2.md:247` at 2.5.0), so a `#cloud-config` runs on `ami-ubuntu2404-cloud` alone
- `machine-vendors.md:174`: `s-2vcpu-4gb` listed 11 regions through the proxy, with no `tor1`
- `machine-vendors.md:234`: DigitalOcean's sizes read with no token through `slugs.do-api.dev`

## [09]-[UNVERIFIED]

- Unverified: a published stand-in image with `openssh-server`, settled by `incus launch images:debian/13/cloud <name>`, `apt-get install openssh-server`, `incus publish <name> --alias zirbana-trial-debian-13-ssh`, and section 02.1 run again on it
- Unverified: section 02.1 on a hosted `ubuntu-24.04` amd64 runner, settled by the Incus provider's setup steps and the same document
- Unverified: Docker inside a system container under the engine's whole baseline of slice S6, settled by `live-tests/tests/baseline_converges.rs` on the stand-in
- Unverified: a kernel `tailscaled` in a system container with `/dev/net/tun` passed as a `unix-char` device, settled by trial [19] on a pair of containers
- Unverified: whether the AWS Free plan asks for a payment method at sign-up, settled by AWS's sign-up page
- Unverified: JaisCloud AWS's EC2 with `hashicorp/aws`, settled by `jaiscloud-aws` and the document of `vendor-doubles.md` 02
- Unverified: Floci with the engine's cloud-config on `ami-ubuntu2404-cloud`, settled by Floci inside a guest's own Docker
  - Floci needs that guest, since a run here gives no container the owner's socket
