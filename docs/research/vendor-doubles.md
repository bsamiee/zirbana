# [VENDOR_DOUBLES]

How the engine's machine vendor modules are built and tried with no vendor account and no payment: every maintained project in any language that stands in for a vendor's API or for a rented machine, what each serves of what phase [07] drives, and what each proves about the real vendor. Read and run on 2026-11-25 at `BASE` `c5cd8a6`, after `machine-vendors.md` and `machine-vendors-mechanism.md`, whose rows this file does not repeat. Opus agents read the emulators of AWS, Azure, and Google Cloud and the stand-ins of the plain-machine vendors in source at their newest tags, with activity counted as commits, releases, and issues of the 90 days since 2026-08-27, and a row resting on their notes names its source as they read it. Every row marked run ran on this Mac (Apple M4 Max, macOS 27.2.1) with OpenTofu 1.13.10, the newest release, each provider at the version of `machine-vendors-mechanism.md` section 01, every object named `zirbana-trial-research-vendor-doubles-...` and removed, Colima, `~/.lima`, `~/.ssh`, Docker's settings, and launchd read the same before and after. No vendor account was made, no vendor was paid, and the only call to a vendor was one unauthenticated `GET /v4/linode/types` the Linode provider makes during a plan.

## [01]-[WHAT_IS_DRIVEN]

Phase [07] drives each vendor through `tofu` and that vendor's own provider (ARCH 02.4), and a stand-in is judged against six acts:

| [INDEX] | [ACT]       | [WHAT_A_STAND_IN_MUST_DO]                                                                                  |
| :-----: | :---------- | :--------------------------------------------------------------------------------------------------------- |
|  [01]   | Machine     | Create with an access key and cloud-init, read back with no change, show a hand change, correct it, delete |
|  [02]   | Boot        | Run the cloud-init the engine writes: host key, `disable_root: false`, `packages: [sudo]`, a root login    |
|  [03]   | Firewall    | Hold 22, 80, and 443 open and every other port shut, and show a rule added by hand                         |
|  [04]   | Network     | Private network the machine sits on                                                                        |
|  [05]   | DNS         | Zone and record naming the machine                                                                         |
|  [06]   | Bucket lock | `PUT` with `If-None-Match: *` answering 200 then 412, and 412 to a stale `If-Match` on `PUT` and `DELETE`  |

Four kinds of stand-in exist, and each replaces a different thing:
- Emulators serve the vendor's API: the engine's driver, `tofu`, and the vendor's real provider all run unchanged, and only the vendor's server is replaced
- Providers run with no server prove their own planning logic, which needs no answer from the vendor
- Machines on this computer behind a provider of their own are a vendor of the product's own, booting the same Debian image with real cloud-init
- Recorded answers replay a run someone made with an account, inside that run's own test process

## [02]-[TRIALS_RUN]

Each stand-in took one Terraform JSON document like the engine writes, with a VPC, a subnet, a security group opening 22, 80, and 443, a key pair, a `t4g.nano` instance with the engine's cloud-config as `user_data`, a Route 53 zone and record, and a bucket; drift was a tag, an extra ingress rule, and an instance type changed through the emulator's own API, and the lock was the probe of trial [04] in twenty races:

| [INDEX] | [STAND_IN]                     | [VERSION]           | [CREATE_READ_BACK]             | [LOCK]    | [DELETE]       |
| :-----: | :----------------------------- | :------------------ | :----------------------------- | :-------- | :------------- |
|  [01]   | AWS Emulator, `-a off`, Docker | 1.0.611             | 8 created, plan clean          | 20 of 20  | 8 destroyed    |
|  [02]   | Moto server                    | 5.2.6.dev56         | 8 created, record left `""`    | 20 of 20  | Record refused |
|  [03]   | MiniStack                      | 1.5.44              | 8 created, plan clean          | 20 of 20  | 8 destroyed    |
|  [04]   | Incus in a Lima guest          | 7.6, provider 1.2.1 | VM, network, ACL, zone, record | Not tried | 5 destroyed    |

Hand change through each stand-in's own API:

| [INDEX] | [STAND_IN]                     | [HAND_CHANGE]                                         |
| :-----: | :----------------------------- | :---------------------------------------------------- |
|  [01]   | AWS Emulator, `-a off`, Docker | Tag and rule seen and corrected; running type refused |
|  [02]   | Moto server                    | Tag, rule, and type seen and corrected                |
|  [03]   | MiniStack                      | Tag and rule seen and corrected                       |
|  [04]   | Incus in a Lima guest          | ACL rule added by hand seen, removed, port shut again |

Change of `user_data` through each stand-in:

| [INDEX] | [STAND_IN]                     | [USER_DATA_CHANGE]                                       |
| :-----: | :----------------------------- | :------------------------------------------------------- |
|  [01]   | AWS Emulator, `-a off`, Docker | Stopped, modified, started in place                      |
|  [02]   | Moto server                    | `InvalidUserData.Malformed` on `ModifyInstanceAttribute` |
|  [03]   | MiniStack                      | `Unknown EC2 action: ModifyInstanceAttribute`            |
|  [04]   | Incus in a Lima guest          | Updated in place, cloud-init not rerun                   |

- AWS Emulator refused `ModifyInstanceAttribute` of a running instance's type with `IncorrectInstanceState`, and a bucket created in `us-east-1` with a location constraint with `InvalidLocationConstraint`, as AWS documents both
- AWS Emulator accepted an `x86_64` image on `t4g.nano`, an arm64 type, which AWS refuses
- AWS Emulator refused the provider's create with `Invalid value '' for availabilityZone` until the instance stated `availability_zone`, which AWS does not require
- Moto accepted an A record whose value was the empty public address of an instance on a subnet with no public addresses
- Moto then refused that record's delete with `InvalidInput`, so its create checks less than its delete
- Moto refuses the provider's in-place `user_data` change at `moto/ec2/responses/instances.py:348` through `parse_user_data` (`moto/ec2/utils.py:950-960`), where `RunInstances` took the same bytes
- Moto, MiniStack, and AWS Emulator each reported `Drift detected` on resources whose tags read back `{}` for `null`, which planned no change
- In Incus, the VM booted Debian's own `debian-13-genericcloud-arm64-20261103-2651.qcow2`, the image the engine's Lima guest pins, under KVM in a Lima guest with `nestedVirtualization: true`
- In Incus, cloud-init 25.1.4 read the engine's cloud-config from a `cloud-init:config` disk
- In Incus, `ssh-keyscan` returned the engine's Ed25519 host key, the engine's key logged in as `root`, and `sudo` was installed
- In Incus, a network ACL on the NIC with ingress default `drop` kept 22 and 80 open and 8080 shut
- In Incus, a rule for 8080 added by hand opened it, `tofu plan` showed the change, and `apply` shut it again
- In Incus, a boot under nested virtualization at load average 57 outlasted the provider's `wait_for { type = "ipv4" }` of 3 minutes, and a second `apply` finished the record
- Incus's zone record was read back through its API, and the zone's answer to a DNS query was not tried, since Incus serves zones only once `core.dns_address` is set

## [03]-[AWS]

Emulators that `hashicorp/aws` v6.74.0 reaches through its `endpoints` block, each read at its newest release (`hyperscalers.md` 02):

| [INDEX] | [PROJECT]                        | [NEWEST]               | [LICENSE]   | [ACTIVITY_90D]                        |
| :-----: | :------------------------------- | :--------------------- | :---------- | :------------------------------------ |
|  [01]   | `aws/aws-emulator`, Rust         | `v1.0.611`, 2026-11-25 | CC0-1.0     | 41,461 commits, 100+ releases         |
|  [02]   | `floci-io/floci`, Java           | 2.5.0, 2026-11-15      | MIT         | 4,717 commits, 7 releases             |
|  [03]   | `faiscadev/fakecloud`, Rust      | `v0.52.0`, 2026-11-13  | AGPL-3.0    | 1,711 commits, 10 releases            |
|  [04]   | `ministackorg/ministack`, Python | `v1.5.44`, 2026-11-23  | MIT         | 764 commits, 42 releases              |
|  [05]   | `getmoto/moto`, Python           | 5.2.6, 2026-11-23      | Apache-2.0  | 284 commits, 3 releases               |
|  [06]   | `sivchari/kumo`, Go              | `v0.33.1`, 2026-10-23  | MIT         | 237 commits, 6 releases               |
|  [07]   | LocalStack for AWS               | 2026.10.8, closed      | Proprietary | Public repository archived 2026-03-23 |

What each emulator serves of the machine, the firewall, and the lock:

| [INDEX] | [PROJECT]                        | [MACHINE]                                                    | [FIREWALL]          | [LOCK]   |
| :-----: | :------------------------------- | :----------------------------------------------------------- | :------------------ | :------- |
|  [01]   | `aws/aws-emulator`, Rust         | Record, user data run by an in-process shell                 | Record              | Real     |
|  [02]   | `floci-io/floci`, Java           | Container per instance, key in `authorized_keys`, script run | Real under nftables | Real     |
|  [03]   | `faiscadev/fakecloud`, Rust      | Container, user data piped to `sh`, no key                   | Real, opt-in        | Real     |
|  [04]   | `ministackorg/ministack`, Python | Record; a registered image boots, no IMDS, no key            | Record              | Real     |
|  [05]   | `getmoto/moto`, Python           | Record                                                       | Record              | Real     |
|  [06]   | `sivchari/kumo`, Go              | Record                                                       | Record              | Real     |
|  [07]   | LocalStack for AWS               | Record on the free plan, containers on a paid plan           | Default group only  | Not read |

- AWS published AWS Emulator on 2026-11-11 as free and needing no AWS account (`README.md:3`)
- AWS Emulator serves HTTPS on `127.0.0.1:9297` with a CA it writes per run (`aws-emulator --help` at 1.0.611, run)
- AWS Emulator's `-a off` turns off signature checks and `-t off` its telemetry, which is on by default (`aws-emulator --help` at 1.0.611, run)
- AWS Emulator publishes no image; its guide builds one from `amazonlinux:2023-minimal` and its RPM, which built and ran here, and it keeps one Region and one account
- AWS Emulator's scores of 1.0.611 skip every OpenTofu unit and pass these units (`scores.json.gz`, `hyperscalers.md` 02 [01]):
  - EC2 in 2,916 of 4,013
  - Route 53 in 186 of 221
  - S3 in 2,620 of 2,988
- AWS Emulator's embedded mode compiles it into a Rust test binary with no endpoint
- AWS Emulator's embedded mode builds from source on Linux alone and is no crate on crates.io (`cargo search aws-emulator`, empty)
- Floci starts sshd in each instance's container with the key in `/root/.ssh/authorized_keys` and runs user data as a script (`floci-io/floci@2.5.0:docs/services/ec2.md:187,219-223,247`)
- Floci runs real cloud-init only on its experimental `ami-ubuntu2404-cloud` image (`floci-io/floci@2.5.0:docs/services/ec2.md:187,219-223,247`)
- LocalStack's single image needs a LocalStack account and an auth token since 2026-03-23 (`hyperscalers.md` 02 [07])
- LocalStack's free Hobby plan bars commercial use, and its EC2 there is a record alone (`hyperscalers.md` 02 [07])
- Moto removed its run of the provider's acceptance tests in 2024-01 (commit `416ca0c5be`), so no project but fakecloud runs those tests
- `fakecloud` pins the provider at v5.97.0 with no `aws_instance` test (`allowlist.rs:25,545-559`)

## [04]-[AZURE_AND_GOOGLE]

| [INDEX] | [VENDOR] | [PROJECT]                | [NEWEST]              | [DNS]         | [LOCK]                           |
| :-----: | :------- | :----------------------- | :-------------------- | :------------ | :------------------------------- |
|  [01]   | Azure    | `floci-io/floci-az`      | 0.17.0, 2026-11-15    | Record        | 409 on create-only, 412 on stale |
|  [02]   | Azure    | `Azure/Azurite`          | `v3.38.0`, 2026-11-19 | None          | 409 on create-only, 412 on stale |
|  [03]   | Azure    | LocalStack for Azure     | Closed, preview       | Private zones | Account and token needed         |
|  [04]   | Google   | `floci-io/floci-gcp`     | 0.13.0, 2026-11-15    | None          | 412 on `ifGenerationMatch`       |
|  [05]   | Google   | `fsouza/fake-gcs-server` | `v1.56.1`, 2026-08-24 | None          | 412 on `ifGenerationMatch`       |

What each project serves of the machine and the firewall:

| [INDEX] | [VENDOR] | [PROJECT]                | [MACHINE]                                                 | [FIREWALL]              |
| :-----: | :------- | :----------------------- | :-------------------------------------------------------- | :---------------------- |
|  [01]   | Azure    | `floci-io/floci-az`      | Record; its container mode applies no `customData` or key | Record                  |
|  [02]   | Azure    | `Azure/Azurite`          | None                                                      | None                    |
|  [03]   | Azure    | LocalStack for Azure     | None, no `Microsoft.Compute`                              | Record                  |
|  [04]   | Google   | `floci-io/floci-gcp`     | Container, real cloud-init on Ubuntu images, not Debian   | Allowed ports published |
|  [05]   | Google   | `fsouza/fake-gcs-server` | None                                                      | None                    |

- `hashicorp/azurerm` v5.15.0 reaches a stand-in by `metadata_host`, fetched over HTTPS alone, so the stand-in's CA sits in the macOS keychain (`internal/provider/provider.go:145-150,413`)
- `hashicorp/google` v8.12.0 takes `compute_custom_endpoint`, `dns_custom_endpoint`, and `storage_custom_endpoint` (`google/provider/provider.go:489,624,1044`)
- Neither Azure's nor Google's create-only write is the store's S3 lock of decision [548]:
  - Azure answers a second create-only Put Blob with 409 `BlobAlreadyExists`, not 412
  - Google's create-only write is `ifGenerationMatch=0`
- Google's recorded test cassettes sit in bucket `ci-vcr-cassettes`, which answered 401 to a list and 403 to a read with no account (`hyperscalers.md` 04 [03])
- No stand-in boots an Azure machine with `customData`, and none serves Google Cloud DNS:
  - Searches covered GitHub, LocalStack's service list, and each project's documents

## [05]-[PLAIN_MACHINE_VENDORS]

No vendor of plain machines runs a sandbox, and no maintained emulator serves DigitalOcean, Hostinger, Vultr, Akamai, or OVHcloud (`plain-vendors.md` 01, each search named there):

| [INDEX] | [VENDOR]     | [ENDPOINT_ARGUMENT]                                                                         |
| :-----: | :----------- | :------------------------------------------------------------------------------------------ |
|  [01]   | DigitalOcean | `api_endpoint`, `spaces_endpoint` (`digitalocean/provider.go:60-69`)                        |
|  [02]   | Hostinger    | None, `BaseURL` fixed (`hostinger/client.go:25`)                                            |
|  [03]   | Vultr        | None, `govultr`'s `SetBaseURL` never called (`vultr/config.go:50-70`)                       |
|  [04]   | Akamai       | `url`, `api_ca_path` (`linode/framework_provider.go:185-200`)                               |
|  [05]   | OVHcloud     | `endpoint`, OAuth2 refused for a custom URL (`go-ovh@v1.10.0:ovh/configuration.go:179-180`) |
|  [06]   | Scaleway     | `api_url`                                                                                   |

Nearest stand-in of each vendor, and what it serves:

| [INDEX] | [VENDOR]     | [NEAREST_STAND_IN]                                                        | [SERVES]                         |
| :-----: | :----------- | :------------------------------------------------------------------------ | :------------------------------- |
|  [01]   | DigitalOcean | Prism over `digitalocean/openapi`, which DigitalOcean runs at Prism 4.1.2 | Stateless examples, no read-back |
|  [02]   | Hostinger    | Prism over `hostinger/api` OpenAPI 3.9.0, through `HTTPS_PROXY` alone     | Stateless examples               |
|  [03]   | Vultr        | Through `HTTPS_PROXY` and a trusted CA alone                              | Nothing maintained               |
|  [04]   | Akamai       | `linodego`'s 407 go-vcr fixtures, in its own test process                 | Recorded, in-process alone       |
|  [05]   | OVHcloud     | DevStack or Kolla all-in-one through the `openstack` provider             | Real, but not OVHcloud's own API |
|  [06]   | Scaleway     | `redscaresu/mockway`, SQLite state, no release, one maintainer            | Machine and group, no user data  |

- DigitalOcean starts `stoplight/prism:4.1.2` as a mock and a proxy from its own document (`digitalocean/openapi@0644e10:docker-compose.yaml:5-19`), where Prism's newest is 5.16.0 and keeps no state (`stoplightio/prism@v5.16.0:README.md:106`)
- Microcks 1.16.0, Mockoon 9.10.0, WireMock 4.0.0-beta.44, and Counterfact 3.3.0 hold state only through routes a person writes per operation
- Stand-ins built on one of them show what their writer believed of the vendor
- `leynos/digitalpuddle`, a DigitalOcean simulator, has not built Droplets or Spaces (`docs/roadmap.md:381-413`), and `@api-emulator/digitalocean` 0.2.2 serves one seeded Droplet with no create or delete
- Scaleway's provider alone imports go-vcr, and its 993 cassettes replay inside its own test binary, which a separate `tofu` process never passes through (`internal/acctest/acctest.go:80-134`)
- Recordings need an account to make, hold one request sequence, and miss on a changed name, size, or region
- No recorded-response tool serves a vendor the owner holds no account at, since a recording needs an account to make
- OpenStack 2026.2 serves Nova with cloud-init, Neutron groups and networks, Designate, and Swift's `If-None-Match: *` (`openstack/swift@2.38.3:swift/common/middleware/s3api/s3request.py:1638-1643`)
- OpenStack 2026.2 runs on Ubuntu 24.04 with 8 GB and more, untested on arm64 by Kolla
- OVHcloud's own resources (`ovh_cloud_instance`, `ovh_domain_zone_record`, its S3 service) sit on OVHcloud's API, which no OpenStack speaks

## [06]-[PROVIDER_LOGIC_WITH_NO_SERVER]

Vendor providers decide what a plan replaces in their own process, so their decision needs no vendor. A state written for one Droplet, one Vultr instance, and one Linode, and a plan with `-refresh=false`, a fake credential, and `HTTPS_PROXY` set to a closed port, gave (run):

| [INDEX] | [PROVIDER]                                                     | [USER_DATA_CHANGED]                             |
| :-----: | :------------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | `digitalocean` v2.109.0                                        | Replace, `replace_paths` `user_data`            |
|  [02]   | `linode` v4.10.0                                               | Replace, `replace_paths` `metadata.0.user_data` |
|  [03]   | `vultr` v2.33.2                                                | Update in place                                 |
|  [04]   | `digitalocean`, `ignore_changes` on `user_data` and `ssh_keys` | No replacement                                  |

Network calls of the same plans:

| [INDEX] | [PROVIDER]                                                     | [NETWORK_CALL]                                  |
| :-----: | :------------------------------------------------------------- | :---------------------------------------------- |
|  [01]   | `digitalocean` v2.109.0                                        | None                                            |
|  [02]   | `linode` v4.10.0                                               | `GET /v4/linode/types`, refused under the proxy |
|  [03]   | `vultr` v2.33.2                                                | None                                            |
|  [04]   | `digitalocean`, `ignore_changes` on `user_data` and `ssh_keys` | None                                            |

- `tofu validate` over the same document checked every attribute against each provider's schema with no credential
- `tofu providers schema -json` gives each resource's schema version a written state takes
- DigitalOcean stores `user_data` as its SHA-1 (`digitalocean/util/hash.go:12-28`), so a state the engine writes for a test holds that hash
- Plans with refresh call the vendor: `GET https://api.digitalocean.com/v2/droplets/<id>` was the first call refused under the proxy
- OpenTofu's `mock_provider` in `tofu test` replaces the provider's code with generated values, which after a `user_data` change did these (run, `trials/mocktest`):
  - Kept the Droplet's id that the real provider replaces
  - Stored `user_data` as written where the provider stores a hash
  - Gave `ipv4_address` a random string
- `mock_provider` so proves the shape of a document and nothing a vendor decides
- Second round F2 of `behind/second-round-first-vendor.md` holds:
  - DigitalOcean and Linode replace a machine on any first-boot change
  - Vultr and Incus update in place without running cloud-init again
  - AWS stops and starts
  - `ignore_changes` on the first-boot fields removes the replacement

## [07]-[A_VENDOR_OF_ITS_OWN]

Projects that boot a Linux machine on one computer behind a provider OpenTofu drives:

| [INDEX] | [PROJECT]                      | [NEWEST]                           | [ON_A_MAC]                                      |
| :-----: | :----------------------------- | :--------------------------------- | :---------------------------------------------- |
|  [01]   | Incus, `lxc/incus` provider    | 7.6, 2026-10-30; 1.2.1, 2026-10-14 | In a Lima guest with nested virtualization, run |
|  [02]   | `libvirt`, `dmacvicar/libvirt` | 0.9.9                              | Not tried                                       |
|  [03]   | Lima                           | 2.3.0                              | Engine's own guest                              |
|  [04]   | OpenStack all-in-one           | 2026.2                             | 8 to 16 GB, arm64 untested                      |

What each project serves of machine, firewall, network, DNS, and bucket:
- Incus, `lxc/incus` provider: `incus_instance`, `incus_network_acl`, `incus_network`, `incus_network_zone_record`, `incus_storage_bucket`
- `libvirt`, `dmacvicar/libvirt`: Domain with a cloud-init disk and networks; no firewall, DNS, or bucket
- Lima: No OpenTofu provider, so it does not exercise the vendor driver
- OpenStack all-in-one: All five, through the `openstack` provider

- Incus is the one project with a resource for every act of section 01 behind one provider
- Run of section 02 [04] served Incus's machine, its boot, the firewall, the network, and the record
- Incus's storage buckets need a MinIO binary, which Debian does not package, so the bucket lock stays on SeaweedFS of trial [04]
- Linux computers run Incus directly, and a Mac runs it inside a Lima guest with `vmType: vz` and `nestedVirtualization: true`, which Apple allows on M3 and later
- Incus's VM differs from a rented one in its network and its datasource:
  - Network is a bridge in the guest with no public address
  - Datasource is a NoCloud disk, where vendors serve their own metadata

## [08]-[WHAT_A_STAND_IN_KEEPS]

ARCH:615 states "no driver is replaced by a fake". Every stand-in above keeps that line: the engine's vendor driver, `tofu`, the state copy through the store, its encryption, and each vendor's real provider all run, and only the vendor's server or the vendor's machine is replaced. What each gives up:

| [INDEX] | [STAND_IN]                   | [PROVES]                                                                                     |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | Provider with no server      | Each vendor's replace and update rules, schema validity of the engine's document             |
|  [02]   | Emulator of the vendor's API | Create, read-back, drift, correction, and delete through the real provider; the store's lock |
|  [03]   | Machine of its own (Incus)   | Engine's cloud-config booting Debian's image, host key, root login, firewall, the SSH path   |
|  [04]   | Recorded answers             | Vendor's answers to one recorded sequence                                                    |
|  [05]   | Real vendor, one live case   | Everything the vendor does                                                                   |

What each cannot prove:

| [INDEX] | [STAND_IN]                   | [CANNOT_PROVE]                                                                              |
| :-----: | :--------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Provider with no server      | Any answer of the vendor                                                                    |
|  [02]   | Emulator of the vendor's API | Quotas, billing, images, the vendor's cloud-init and agents, error shapes beyond its scores |
|  [03]   | Machine of its own (Incus)   | Vendor's provider, its image build, its datasource, its public address                      |
|  [04]   | Recorded answers             | Any other request, and nothing at all without an account to record with                     |
|  [05]   | Real vendor, one live case   | Nothing is left, at the cost of an account and cents per run                                |

## [09]-[RECOMMENDATION]

Phase [07] builds and tries every vendor module with no account in layers, and one vendor takes one live case against itself:
1. Checks of each vendor module, as rows of `tests/src/providers.rs` with no network once the providers are cached:
   - Terraform JSON snapshot checked by `tofu validate` with that vendor's real provider
   - Each first-boot rule checked by `tofu plan -refresh=false` over a written state with a fake credential
2. Incus as the machine stand-in of every live case that needs a Linux machine with systemd (S3, S4's trial [05], S6's trial [21], S10 to S16):
   - Engine's cloud-config on Debian's genericcloud image through `lxc/incus` 1.2.1
   - In a Lima guest on a Mac and directly on Linux
   - Replacing the `docker:dind` stand-in of `phase-07-plan.md` 05.1
3. Emulators of the hyperscalers:
   - AWS Emulator for the AWS module's create, read-back, drift, correction, delete, and lock
   - `floci-gcp` for Google's machine and firewall once tried
   - `floci-az` for Azure's records
4. DigitalOcean as the one vendor tried against itself, where the owner asked for it and no stand-in exists

Caveats of that recommendation:
- AWS Emulator boots no machine, accepted an architecture mismatch AWS refuses, refused a create AWS accepts, and keeps one Region
- AWS Emulator was published on 2026-11-11, so its scores and releases move daily
- No stand-in exists for DigitalOcean, Hostinger, Vultr, Akamai, or OVHcloud's own API:
  - Their modules rest on layer 1 and on the vendor itself until a stand-in is written
- Incus proves the engine's boot data on Debian's own image, not on a vendor's image:
  - DigitalOcean builds `debian-13-x64` itself
  - Debian's EC2 image is another build of the same release
- Incus under nested virtualization booted past the provider's three-minute wait at high load, so a live case waits on the machine's own SSH answer
- Macs before M3 run no nested guest
- Tests that drive Incus need one of these:
  - Incus vendor module in `crates/providers`, which a consumer could then declare
  - Terraform JSON the test writes itself, which leaves the module of `crates/providers` untried by that case
- Hostinger takes no stand-in, so it stays an owned machine of decision [186] (`machine-vendors-mechanism.md` 03):
  - Its provider fixes its URL
  - Every create is a purchase of a prepaid term
  - Its destroy calls a removed route
- Owner pays nothing at AWS: the AWS module is tried against AWS Emulator alone, which leaves its quota, its IPv4 price, and its image's `disable_root` untried

Alternatives, and what each loses:

| [INDEX] | [ALTERNATIVE]                                | [LOSES]                                                                              |
| :-----: | :------------------------------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | `tofu test` with `mock_provider`             | Every vendor decision: it kept a machine the real provider replaces                  |
|  [02]   | Moto or MiniStack for AWS                    | In-place `user_data` change, which both refused, and a record check Moto skips       |
|  [03]   | LocalStack                                   | LocalStack account and token, commercial use on the free plan, and a booting machine |
|  [04]   | Floci for AWS                                | Cloud-init outside its experimental image; untried here                              |
|  [05]   | Stand-in written for DigitalOcean over Prism | Server whose behavior is its writer's guess, kept by the product                     |
|  [06]   | OpenStack all-in-one for OVHcloud            | OVHcloud's own API, 8 GB and more, and arm64 untested                                |
|  [07]   | Real accounts at every vendor                | Payment at each, which the owner refused for AWS                                     |

## [10]-[CONTRADICTIONS]

Each line contradicted, with the fact:
- ARCH:615: Names Docker alone; a vendor's server stood in by an emulator or a machine of its own keeps "no driver is replaced"
- ARCH:627, trial [05]: Needs no Hetzner or Cloudflare account: a machine and a record were created, drifted, and corrected through Incus
- `phase-07-plan.md` 03, S4 tests: `tofu_makes_a_machine.rs` waits on "a Hetzner and a Cloudflare account", where Incus and AWS Emulator serve it with none
- `phase-07-plan.md` 05.1: `docker:dind` stand-in has no systemd, where Incus boots Debian 13 with systemd, cloud-init, and the engine's keys
- `machine-vendors-mechanism.md` 02, 11: "No run on any vendor wrote an engine host key": cloud-init 25.1.4 on Debian's genericcloud image wrote it under Incus

## [11]-[UNVERIFIED]

- Unverified: Floci 2.5.0 with `hashicorp/aws` v6.74.0, an instance reached over SSH with the engine's key and its user data run:
  - Settled by `docker run floci/floci:2.5.0` with Docker's socket and this file's document against `http://localhost:4566`
- Unverified: floci-gcp 0.13.0 with `hashicorp/google` v8.12.0, a `google_compute_instance` with `ssh-keys` and a firewall, settled by `tofu apply` with `compute_custom_endpoint = "http://localhost:4588/compute/v1/"` and `FLOCI_GCP_SERVICES_COMPUTE_MOCK=false`
- Unverified: floci-az 0.17.0 with `azurerm` v5.15.0, settled by `tofu plan` with `metadata_host = "localhost:4577"` and its CA in the keychain
- Unverified: an Incus zone answering a DNS query, settled by `incus config set core.dns_address 127.0.0.1:5353` and `dig @127.0.0.1 -p 5353 web.<zone>` in the guest
- Unverified: AWS Emulator's embedded mode as a git dependency of a test crate under `deny.toml`, settled by a scratch crate depending on `aws/aws-emulator` at `v1.0.611` and `cargo deny check`
- Unverified: AWS Emulator's refusal of an empty `availabilityZone`, settled by `RunInstances` with `Placement.AvailabilityZone=""` from boto3 against it beside the provider's request read from `TF_LOG=trace`
- Unverified: Incus on Linux x86_64 with the same document and the amd64 genericcloud image, settled by the run of section 02 [04] on one Linux runner
- Unverified: cloud-init writing the engine's host key on DigitalOcean's own `debian-13-x64`, settled by the live case of layer 4 and `ssh-keyscan -t ed25519`
