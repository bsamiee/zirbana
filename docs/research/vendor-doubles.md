# [VENDOR_DOUBLES]

How the engine's machine vendor modules are built and tried with no vendor account and no payment: every maintained project in any language that stands in for a vendor's API or for a rented machine, what each serves of what phase [07] drives, and what each proves about the real vendor. Read and run on 2026-11-25 at `BASE` `c5cd8a6`, after `machine-vendors.md` and `machine-vendors-mechanism.md`, whose rows this file does not repeat. Opus agents read the emulators of AWS, Azure, and Google Cloud and the stand-ins of the plain-machine vendors in source at their newest tags, with activity counted as commits, releases, and issues of the 90 days since 2026-08-27; their notes sit at `SCRATCH/agents/research-vendor-doubles/hyperscalers.md` and `plain-vendors.md`, raw answers under `raw/`, and a row resting on them names its source as they read it. Every row marked run ran on this Mac (Apple M4 Max, macOS 27.2.1) with OpenTofu 1.13.10, the newest release, each provider at the version of `machine-vendors-mechanism.md` section 01, every object named `zirbana-trial-research-vendor-doubles-...` and removed, Colima, `~/.lima`, `~/.ssh`, Docker's settings, and launchd read the same before and after; the runs' files sit under `SCRATCH/agents/research-vendor-doubles/trials/`. No vendor account was made, no vendor was paid, and the only call to a vendor was one unauthenticated `GET /v4/linode/types` the Linode provider makes during a plan.

## [01]-[WHAT_IS_DRIVEN]

Phase [07] drives each vendor through `tofu` and that vendor's own provider (ARCH 02.4), and a stand-in is judged against six acts:

| [INDEX] | [ACT]       | [WHAT_A_STAND_IN_MUST_DO]                                                                                  |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Machine     | Create with an access key and cloud-init, read back with no change, show a hand change, correct it, delete |
|  [02]   | Boot        | Run the cloud-init the engine writes: host key, `disable_root: false`, `packages: [sudo]`, a root login    |
|  [03]   | Firewall    | Hold 22, 80, and 443 open and every other port shut, and show a rule added by hand                         |
|  [04]   | Network     | A private network the machine sits on                                                                      |
|  [05]   | DNS         | A zone and a record naming the machine                                                                     |
|  [06]   | Bucket lock | `PUT` with `If-None-Match: *` answering 200 then 412, and 412 to a stale `If-Match` on `PUT` and `DELETE`  |

Four kinds of stand-in exist, and each replaces a different thing:
- An emulator serves the vendor's API, so the engine's driver, `tofu`, and the vendor's real provider all run unchanged and only the vendor's server is replaced
- A provider run with no server proves the provider's own planning logic, which needs no answer from the vendor
- A machine on this computer behind a provider of its own is a vendor of the product's own, booting the same Debian image with real cloud-init
- A recorded answer replays a run someone made with an account, inside that run's own test process

## [02]-[TRIALS_RUN]

Each stand-in took one Terraform JSON document like the engine writes, with a VPC, a subnet, a security group opening 22, 80, and 443, a key pair, a `t4g.nano` instance with the engine's cloud-config as `user_data`, a Route 53 zone and record, and a bucket; drift was a tag, an extra ingress rule, and an instance type changed through the emulator's own API, and the lock was the probe of trial [04] in twenty races:

| [INDEX] | [STAND_IN]                     | [VERSION]           | [CREATE_READ_BACK]             | [HAND_CHANGE]                                         | [USER_DATA_CHANGE]                                       | [LOCK]    | [DELETE]       |
| :-----: | :----------------------------- | :------------------ | :----------------------------- | :---------------------------------------------------- | :------------------------------------------------------- | :-------- | :------------- |
|  [01]   | AWS Emulator, `-a off`, Docker | 1.0.611             | 8 created, plan clean          | Tag and rule seen and corrected; running type refused | Stopped, modified, started in place                      | 20 of 20  | 8 destroyed    |
|  [02]   | Moto server                    | 5.2.6.dev56         | 8 created, record left `""`    | Tag, rule, and type seen and corrected                | `InvalidUserData.Malformed` on `ModifyInstanceAttribute` | 20 of 20  | Record refused |
|  [03]   | MiniStack                      | 1.5.44              | 8 created, plan clean          | Tag and rule seen and corrected                       | `Unknown EC2 action: ModifyInstanceAttribute`            | 20 of 20  | 8 destroyed    |
|  [04]   | Incus in a Lima guest          | 7.6, provider 1.2.1 | VM, network, ACL, zone, record | ACL rule added by hand seen, removed, port shut again | Updated in place, cloud-init not rerun                   | Not tried | 5 destroyed    |

- AWS Emulator refused `ModifyInstanceAttribute` of a running instance's type with `IncorrectInstanceState`, and a bucket created in `us-east-1` with a location constraint with `InvalidLocationConstraint`, as AWS documents both
- AWS Emulator accepted an `x86_64` image on `t4g.nano`, an arm64 type, which AWS refuses, and refused the provider's create with `Invalid value '' for availabilityZone` until the instance stated `availability_zone`, which AWS does not require
- Moto accepted an A record whose value was the empty public address of an instance on a subnet with no public addresses, then refused that record's delete with `InvalidInput`, so its create checks less than its delete
- Moto refuses the provider's in-place `user_data` change at `moto/ec2/responses/instances.py:348` through `parse_user_data` (`moto/ec2/utils.py:950-960`), where `RunInstances` took the same bytes
- Moto, MiniStack, and AWS Emulator each reported `Drift detected` on resources whose tags read back `{}` for `null`, which planned no change
- In Incus, the VM booted Debian's own `debian-13-genericcloud-arm64-20261103-2651.qcow2`, the image the engine's Lima guest pins, under KVM in a Lima guest with `nestedVirtualization: true`, cloud-init 25.1.4 read the engine's cloud-config from a `cloud-init:config` disk, `ssh-keyscan` returned the engine's Ed25519 host key, the engine's key logged in as `root`, and `sudo` was installed
- In Incus, a network ACL on the NIC with ingress default `drop` kept 22 and 80 open and 8080 shut; a rule for 8080 added by hand opened it, `tofu plan` showed the change, and `apply` shut it again
- In Incus, a boot under nested virtualization at a load average of 57 took longer than the provider's `wait_for { type = "ipv4" }` of 3 minutes, and a second `apply` finished the record
- Incus's zone record was read back through its API, and the zone's answer to a DNS query was not tried, since Incus serves zones only once `core.dns_address` is set

## [03]-[AWS]

Emulators that `hashicorp/aws` v6.74.0 reaches through its `endpoints` block, each read at its newest release (`hyperscalers.md` 02):

| [INDEX] | [PROJECT]                        | [NEWEST]             | [LICENSE]   | [ACTIVITY_90D]                        | [MACHINE]                                                    | [FIREWALL]          | [LOCK]   |
| :-----: | :------------------------------- | :------------------- | :---------- | :------------------------------------ | :----------------------------------------------------------- | :------------------ | :------- |
|  [01]   | `aws/aws-emulator`, Rust         | v1.0.611, 2026-11-25 | CC0-1.0     | 41,461 commits, 100+ releases         | Record, user data run by an in-process shell                 | Record              | Real     |
|  [02]   | `floci-io/floci`, Java           | 2.5.0, 2026-11-15    | MIT         | 4,717 commits, 7 releases             | Container per instance, key in `authorized_keys`, script run | Real under nftables | Real     |
|  [03]   | `faiscadev/fakecloud`, Rust      | v0.52.0, 2026-11-13  | AGPL-3.0    | 1,711 commits, 10 releases            | Container, user data piped to `sh`, no key                   | Real, opt-in        | Real     |
|  [04]   | `ministackorg/ministack`, Python | v1.5.44, 2026-11-23  | MIT         | 764 commits, 42 releases              | Record; a registered image boots, no IMDS, no key            | Record              | Real     |
|  [05]   | `getmoto/moto`, Python           | 5.2.6, 2026-11-23    | Apache-2.0  | 284 commits, 3 releases               | Record                                                       | Record              | Real     |
|  [06]   | `sivchari/kumo`, Go              | v0.33.1, 2026-10-23  | MIT         | 237 commits, 6 releases               | Record                                                       | Record              | Real     |
|  [07]   | LocalStack for AWS               | 2026.10.8, closed    | Proprietary | Public repository archived 2026-03-23 | Record on the free plan, containers on a paid plan           | Default group only  | Not read |

- AWS published AWS Emulator on 2026-11-11 as free and needing no AWS account (`README.md:3`); it serves HTTPS on `127.0.0.1:9297` with a CA it writes per run, `-a off` turns off signature checks and `-t off` its telemetry, which is on by default (`aws-emulator --help` at 1.0.611, run)
- AWS Emulator publishes no image; its guide builds one from `amazonlinux:2023-minimal` and its RPM, which built and ran here, and it keeps one Region and one account
- AWS Emulator's scores of 1.0.611 pass EC2 in 2,916 of 4,013 units, Route 53 in 186 of 221, and S3 in 2,620 of 2,988, and skip every OpenTofu unit (`scores.json.gz`, `hyperscalers.md` 02 [01])
- AWS Emulator's embedded mode compiles it into a Rust test binary with no endpoint, builds from source on Linux alone, and is no crate on crates.io (`cargo search aws-emulator`, empty)
- Floci starts sshd in each instance's container with the key in `/root/.ssh/authorized_keys` and runs user data as a script, and runs real cloud-init only on its experimental `ami-ubuntu2404-cloud` image (`floci-io/floci@2.5.0:docs/services/ec2.md:187,219-223,247`)
- LocalStack's single image needs a LocalStack account and an auth token since 2026-03-23, its free Hobby plan bars commercial use, and its EC2 there is a record alone (`hyperscalers.md` 02 [07])
- Moto removed its run of the provider's acceptance tests in 2024-01 (commit `416ca0c5be`), so no project but fakecloud runs those tests, and fakecloud pins the provider at v5.97.0 with no `aws_instance` test (`allowlist.rs:25,545-559`)

## [04]-[AZURE_AND_GOOGLE]

| [INDEX] | [VENDOR] | [PROJECT]                | [NEWEST]            | [MACHINE]                                                 | [FIREWALL]              | [DNS]         | [LOCK]                           |
| :-----: | :------- | :----------------------- | :------------------ | :-------------------------------------------------------- | :---------------------- | :------------ | :------------------------------- |
|  [01]   | Azure    | `floci-io/floci-az`      | 0.17.0, 2026-11-15  | Record; its container mode applies no `customData` or key | Record                  | Record        | 409 on create-only, 412 on stale |
|  [02]   | Azure    | `Azure/Azurite`          | v3.38.0, 2026-11-19 | None                                                      | None                    | None          | 409 on create-only, 412 on stale |
|  [03]   | Azure    | LocalStack for Azure     | Closed, preview     | None, no `Microsoft.Compute`                              | Record                  | Private zones | Account and token needed         |
|  [04]   | Google   | `floci-io/floci-gcp`     | 0.13.0, 2026-11-15  | Container, real cloud-init on Ubuntu images, not Debian   | Allowed ports published | None          | 412 on `ifGenerationMatch`       |
|  [05]   | Google   | `fsouza/fake-gcs-server` | v1.56.1, 2026-08-24 | None                                                      | None                    | None          | 412 on `ifGenerationMatch`       |

- `hashicorp/azurerm` v5.15.0 reaches a stand-in by `metadata_host`, fetched over HTTPS alone, so the stand-in's CA sits in the macOS keychain (`internal/provider/provider.go:145-150,413`)
- `hashicorp/google` v8.12.0 takes `compute_custom_endpoint`, `dns_custom_endpoint`, and `storage_custom_endpoint` (`google/provider/provider.go:489,624,1044`)
- Azure answers a second create-only Put Blob with 409 `BlobAlreadyExists`, not 412, and Google's create-only write is `ifGenerationMatch=0`, so neither is the store's S3 lock of decision [548]
- Google's recorded test cassettes sit in bucket `ci-vcr-cassettes`, which answered 401 to a list and 403 to a read with no account (`hyperscalers.md` 04 [03])
- No stand-in boots an Azure machine with `customData`, and none serves Google Cloud DNS, searched on GitHub, in LocalStack's service list, and in each project's documents

## [05]-[PLAIN_MACHINE_VENDORS]

No vendor of plain machines runs a sandbox, and no maintained emulator serves DigitalOcean, Hostinger, Vultr, Akamai, or OVHcloud (`plain-vendors.md` 01, each search named there):

| [INDEX] | [VENDOR]     | [ENDPOINT_ARGUMENT]                                                                         | [NEAREST_STAND_IN]                                                        | [SERVES]                         |
| :-----: | :----------- | :------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------ | :------------------------------- |
|  [01]   | DigitalOcean | `api_endpoint`, `spaces_endpoint` (`digitalocean/provider.go:60-69`)                        | Prism over `digitalocean/openapi`, which DigitalOcean runs at Prism 4.1.2 | Stateless examples, no read-back |
|  [02]   | Hostinger    | None, `BaseURL` fixed (`hostinger/client.go:25`)                                            | Prism over `hostinger/api` OpenAPI 3.9.0, through `HTTPS_PROXY` alone     | Stateless examples               |
|  [03]   | Vultr        | None, `govultr`'s `SetBaseURL` never called (`vultr/config.go:50-70`)                       | Through `HTTPS_PROXY` and a trusted CA alone                              | Nothing maintained               |
|  [04]   | Akamai       | `url`, `api_ca_path` (`linode/framework_provider.go:185-200`)                               | `linodego`'s 407 go-vcr fixtures, in its own test process                 | Recorded, in-process alone       |
|  [05]   | OVHcloud     | `endpoint`, OAuth2 refused for a custom URL (`go-ovh@v1.10.0:ovh/configuration.go:179-180`) | DevStack or Kolla all-in-one through the `openstack` provider             | Real, but not OVHcloud's own API |
|  [06]   | Scaleway     | `api_url`                                                                                   | `redscaresu/mockway`, SQLite state, no release, one maintainer            | Machine and group, no user data  |

- DigitalOcean starts `stoplight/prism:4.1.2` as a mock and a proxy from its own document (`digitalocean/openapi@0644e10:docker-compose.yaml:5-19`), where Prism's newest is 5.16.0 and keeps no state (`stoplightio/prism@v5.16.0:README.md:106`)
- Microcks 1.16.0, Mockoon 9.10.0, WireMock 4.0.0-beta.44, and Counterfact 3.3.0 hold state only through routes a person writes per operation, so a stand-in built on one shows what its writer believed of the vendor
- `leynos/digitalpuddle`, a DigitalOcean simulator, has not built Droplets or Spaces (`docs/roadmap.md:381-413`), and `@api-emulator/digitalocean` 0.2.2 serves one seeded Droplet with no create or delete
- Scaleway's provider alone imports go-vcr, and its 993 cassettes replay inside its own test binary, which a separate `tofu` process never passes through (`internal/acctest/acctest.go:80-134`)
- A recording needs an account to make, holds one request sequence, and misses on a changed name, size, or region, so no recorded-response tool serves a vendor the owner holds no account at
- OpenStack 2026.2 serves Nova with cloud-init, Neutron groups and networks, Designate, and Swift's `If-None-Match: *` (`openstack/swift@2.38.3:swift/common/middleware/s3api/s3request.py:1638-1643`), on Ubuntu 24.04 with 8 GB and more, untested on arm64 by Kolla, and OVHcloud's own resources (`ovh_cloud_instance`, `ovh_domain_zone_record`, its S3 service) sit on OVHcloud's API, which no OpenStack speaks

## [06]-[PROVIDER_LOGIC_WITH_NO_SERVER]

A vendor's provider decides what a plan replaces in its own process, so its decision needs no vendor. A state written for one Droplet, one Vultr instance, and one Linode, and a plan with `-refresh=false`, a fake credential, and `HTTPS_PROXY` set to a closed port, gave (run):

| [INDEX] | [PROVIDER]                                                     | [USER_DATA_CHANGED]                             | [NETWORK_CALL]                                  |
| :-----: | :------------------------------------------------------------- | :---------------------------------------------- | :---------------------------------------------- |
|  [01]   | `digitalocean` v2.109.0                                        | Replace, `replace_paths` `user_data`            | None                                            |
|  [02]   | `linode` v4.10.0                                               | Replace, `replace_paths` `metadata.0.user_data` | `GET /v4/linode/types`, refused under the proxy |
|  [03]   | `vultr` v2.33.2                                                | Update in place                                 | None                                            |
|  [04]   | `digitalocean`, `ignore_changes` on `user_data` and `ssh_keys` | No replacement                                  | None                                            |

- `tofu validate` over the same document checked every attribute against each provider's schema with no credential, and `tofu providers schema -json` gives each resource's schema version a written state takes
- DigitalOcean stores `user_data` as its SHA-1 (`digitalocean/util/hash.go:12-28`), so a state the engine writes for a test holds that hash
- A plan with refresh calls the vendor: `GET https://api.digitalocean.com/v2/droplets/<id>` was the first call refused under the proxy
- OpenTofu's `mock_provider` in `tofu test` replaces the provider's code with generated values: after a `user_data` change it kept the Droplet's id that the real provider replaces, stored `user_data` as written where the provider stores a hash, and gave `ipv4_address` a random string (run, `trials/mocktest`), so it proves the shape of a document and nothing a vendor decides
- Second round F2 of `behind/second-round-first-vendor.md` holds: DigitalOcean and Linode replace a machine on any first-boot change, Vultr and Incus update in place without running cloud-init again, AWS stops and starts, and `ignore_changes` on the first-boot fields removes the replacement

## [07]-[A_VENDOR_OF_ITS_OWN]

Projects that boot a Linux machine on one computer behind a provider OpenTofu drives:

| [INDEX] | [PROJECT]                    | [NEWEST]                           | [ON_A_MAC]                                      | [MACHINE_FIREWALL_NETWORK_DNS_BUCKET]                                                                       |
| :-----: | :--------------------------- | :--------------------------------- | :---------------------------------------------- | :---------------------------------------------------------------------------------------------------------- |
|  [01]   | Incus, `lxc/incus` provider  | 7.6, 2026-10-30; 1.2.1, 2026-10-14 | In a Lima guest with nested virtualization, run | `incus_instance`, `incus_network_acl`, `incus_network`, `incus_network_zone_record`, `incus_storage_bucket` |
|  [02]   | libvirt, `dmacvicar/libvirt` | 0.9.9                              | Not tried                                       | Domain with a cloud-init disk and networks; no firewall, DNS, or bucket                                     |
|  [03]   | Lima                         | 2.3.0                              | The engine's own guest                          | No OpenTofu provider, so it does not exercise the vendor driver                                             |
|  [04]   | OpenStack all-in-one         | 2026.2                             | 8 to 16 GB, arm64 untested                      | All five, through the `openstack` provider                                                                  |

- Incus is the one project with a resource for every act of section 01 behind one provider, and the run of section 02 [04] served the machine, its boot, the firewall, the network, and the record
- Incus's storage buckets need a MinIO binary, which Debian does not package, so the bucket lock stays on SeaweedFS of trial [04]
- A Linux computer runs Incus directly, and a Mac runs it inside a Lima guest with `vmType: vz` and `nestedVirtualization: true`, which Apple allows on M3 and later
- Incus's VM differs from a rented one in its network, which is a bridge in the guest with no public address, and in its datasource, a NoCloud disk where vendors serve their own metadata

## [08]-[WHAT_A_STAND_IN_KEEPS]

ARCH:615 states "no driver is replaced by a fake". Every stand-in above keeps that line: the engine's vendor driver, `tofu`, the state copy through the store, its encryption, and each vendor's real provider all run, and only the vendor's server or the vendor's machine is replaced. What each gives up:

| [INDEX] | [STAND_IN]                   | [PROVES]                                                                                       | [CANNOT_PROVE]                                                                              |
| :-----: | :--------------------------- | :--------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Provider with no server      | Each vendor's replace and update rules, schema validity of the engine's document               | Any answer of the vendor                                                                    |
|  [02]   | Emulator of the vendor's API | Create, read-back, drift, correction, and delete through the real provider; the store's lock   | Quotas, billing, images, the vendor's cloud-init and agents, error shapes beyond its scores |
|  [03]   | Machine of its own (Incus)   | The engine's cloud-config booting Debian's image, host key, root login, firewall, the SSH path | The vendor's provider, its image build, its datasource, its public address                  |
|  [04]   | Recorded answers             | The vendor's answers to one recorded sequence                                                  | Any other request, and nothing at all without an account to record with                     |
|  [05]   | Real vendor, one live case   | Everything the vendor does                                                                     | Nothing is left, at the cost of an account and cents per run                                |

## [09]-[RECOMMENDATION]

Phase [07] builds and tries every vendor module with no account in layers, and one vendor takes one live case against itself:
1. Each vendor module's Terraform JSON snapshot checked by `tofu validate` with that vendor's real provider, and each first-boot rule checked by `tofu plan -refresh=false` over a written state with a fake credential, as rows of `tests/src/providers.rs` with no network once the providers are cached
2. Incus as the machine stand-in of every live case that needs a Linux machine with systemd (S3, S4's trial [05], S6's trial [21], S10 to S16): the engine's cloud-config on Debian's genericcloud image through `lxc/incus` 1.2.1, in a Lima guest on a Mac and directly on Linux, replacing the `docker:dind` stand-in of `phase-07-plan.md` 05.1
3. AWS Emulator for the AWS module's create, read-back, drift, correction, delete, and lock, floci-gcp for Google's machine and firewall once tried, and floci-az for Azure's records
4. DigitalOcean as the one vendor tried against itself, where the owner asked for it and no stand-in exists

Caveats of that recommendation:
- AWS Emulator boots no machine, accepted an architecture mismatch AWS refuses, refused a create AWS accepts, keeps one Region, and was published on 2026-11-11, so its scores and releases move daily
- No stand-in exists for DigitalOcean, Hostinger, Vultr, Akamai, or OVHcloud's own API, so those modules rest on layer 1 and on the vendor itself until one is written
- Incus proves the engine's boot data on Debian's own image, not on a vendor's image: DigitalOcean builds `debian-13-x64` itself, and Debian's EC2 image is another build of the same release
- Incus under nested virtualization booted past the provider's three-minute wait at high load, so a live case waits on the machine's own SSH answer, and a Mac before M3 runs no nested guest
- A test that drives Incus needs either an Incus vendor module in `crates/providers`, which a consumer could then declare, or Terraform JSON the test writes itself, which leaves the module of `crates/providers` untried by that case
- Hostinger takes no stand-in: its provider fixes its URL, every create is a purchase of a prepaid term, and its destroy calls a removed route (`machine-vendors-mechanism.md` 03), so it stays an owned machine of decision [186]
- The owner pays nothing at AWS: the AWS module is tried against AWS Emulator alone, which leaves its quota, its IPv4 price, and its image's `disable_root` untried

Alternatives, and what each loses:

| [INDEX] | [ALTERNATIVE]                                  | [LOSES]                                                                                |
| :-----: | :--------------------------------------------- | :------------------------------------------------------------------------------------- |
|  [01]   | `tofu test` with `mock_provider`               | Every vendor decision: it kept a machine the real provider replaces                    |
|  [02]   | Moto or MiniStack for AWS                      | The in-place `user_data` change, which both refused, and a record check Moto skips     |
|  [03]   | LocalStack                                     | A LocalStack account and token, commercial use on the free plan, and a booting machine |
|  [04]   | Floci for AWS                                  | Cloud-init outside its experimental image; untried here                                |
|  [05]   | A stand-in written for DigitalOcean over Prism | A server whose behavior is its writer's guess, kept by the product                     |
|  [06]   | OpenStack all-in-one for OVHcloud              | OVHcloud's own API, 8 GB and more, and arm64 untested                                  |
|  [07]   | Real accounts at every vendor                  | Payment at each, which the owner refused for AWS                                       |

## [10]-[CONTRADICTIONS]

| [INDEX] | [LINE]                                | [FACT]                                                                                                                   |
| :-----: | :------------------------------------ | :----------------------------------------------------------------------------------------------------------------------- |
|  [01]   | ARCH:615                              | Names Docker alone; a vendor's server stood in by an emulator or a machine of its own keeps "no driver is replaced"      |
|  [02]   | ARCH:627, trial [05]                  | Needs no Hetzner or Cloudflare account: a machine and a record were created, drifted, and corrected through Incus        |
|  [03]   | `phase-07-plan.md` 03, S4 tests       | `tofu_makes_a_machine.rs` waits on "a Hetzner and a Cloudflare account", where Incus and AWS Emulator serve it with none |
|  [04]   | `phase-07-plan.md` 05.1               | The `docker:dind` stand-in has no systemd, where Incus boots Debian 13 with systemd, cloud-init, and the engine's keys   |
|  [05]   | `machine-vendors-mechanism.md` 02, 11 | "No run on any vendor wrote an engine host key": cloud-init 25.1.4 on Debian's genericcloud image wrote it under Incus   |

## [11]-[UNVERIFIED]

- Unverified: Floci 2.5.0 with `hashicorp/aws` v6.74.0, an instance reached over SSH with the engine's key and its user data run, settled by `docker run floci/floci:2.5.0` with Docker's socket and this file's document against `http://localhost:4566`
- Unverified: floci-gcp 0.13.0 with `hashicorp/google` v8.12.0, a `google_compute_instance` with `ssh-keys` and a firewall, settled by `tofu apply` with `compute_custom_endpoint = "http://localhost:4588/compute/v1/"` and `FLOCI_GCP_SERVICES_COMPUTE_MOCK=false`
- Unverified: floci-az 0.17.0 with `azurerm` v5.15.0, settled by `tofu plan` with `metadata_host = "localhost:4577"` and its CA in the keychain
- Unverified: an Incus zone answering a DNS query, settled by `incus config set core.dns_address 127.0.0.1:5353` and `dig @127.0.0.1 -p 5353 web.<zone>` in the guest
- Unverified: AWS Emulator's embedded mode as a git dependency of a test crate under `deny.toml`, settled by a scratch crate depending on `aws/aws-emulator` at `v1.0.611` and `cargo deny check`
- Unverified: AWS Emulator's refusal of an empty `availabilityZone`, settled by `RunInstances` with `Placement.AvailabilityZone=""` from boto3 against it beside the provider's request read from `TF_LOG=trace`
- Unverified: Incus on Linux x86_64 with the same document and the amd64 genericcloud image, settled by the run of section 02 [04] on one Linux runner
- Unverified: cloud-init writing the engine's host key on DigitalOcean's own `debian-13-x64`, settled by the live case of layer 4 and `ssh-keyscan -t ed25519`
