# [MACHINE_VENDORS_MECHANISM]

What the engine can drive at each machine vendor a new company rents plain Linux machines from, read on 2026-11-25 with no account made and no write sent to any vendor: Hostinger, which the owner holds, then Amazon Web Services EC2, DigitalOcean, OVHcloud, Vultr, and Akamai Cloud (Linode). Hetzner left the product on 2026-11-25 and is read nowhere here, and `machine-vendors.md` ranks vendors by evidence of use, so this file holds mechanism alone. The five beside Hostinger are the vendors of plain virtual machines with the most use in the Stack Overflow survey of 2026 (n = 10,889: AWS 41.8%, DigitalOcean 9.6%, OVHcloud 3.3%, Vultr 1.6%), with Akamai added since that survey lists no Akamai row. Hostinger was read by this file's agent in `hostinger/api@f5021c4d20` (OpenAPI 3.8.0 of 2026-11-25), `hostinger/terraform-provider-hostinger@v0.1.23` and `main`, and Hostinger's support pages; the other five were read by Opus agents in each provider at its newest tag, each vendor's API reference, and unauthenticated vendor endpoints (`GET /v2/os` at Vultr, `GET /v4/images` at Akamai, OVHcloud's public catalog). Raw responses sit under `SCRATCH/agents/research-machine-vendors-mechanism/` at `raw/`, `aws-do/raw/`, `vultr-linode/raw/`, and `ovh/raw/`. A provider path `P@tag:path:line` reads at that tag, and a claim no vendor makes is marked third party.

## [01]-[APIS_AND_PROVIDERS]

| [INDEX] | [VENDOR]     | [API]                                                            | [PROVIDER]                  | [NEWEST]             | [TIER]    | [VM_RESOURCE]          |
| :-----: | :----------- | :--------------------------------------------------------------- | :-------------------------- | :------------------- | :-------- | :--------------------- |
|  [01]   | Hostinger    | `developers.hostinger.com`, bearer token, OpenAPI 3.8.0          | `hostinger/hostinger`       | v0.1.23, 2026-09-07  | Community | `hostinger_vps`        |
|  [02]   | AWS          | EC2 Query with SigV4, Smithy model 2016-11-15, no OpenAPI        | `hashicorp/aws`             | v6.74.0, 2026-11-23  | Official  | `aws_instance`         |
|  [03]   | DigitalOcean | `api.digitalocean.com/v2`, bearer token, OpenAPI 3.0.0           | `digitalocean/digitalocean` | v2.109.0, 2026-11-20 | Partner   | `digitalocean_droplet` |
|  [04]   | OVHcloud     | `eu.api.ovh.com/v1` and `/v2`, OAuth2 service account, OpenAPI   | `ovh/ovh`                   | v2.25.0, 2026-11-13  | Partner   | `ovh_cloud_instance`   |
|  [05]   | Vultr        | `api.vultr.com/v2`, bearer key bound to source subnets, OpenAPI  | `vultr/vultr`               | v2.33.2, 2026-10-14  | Partner   | `vultr_instance`       |
|  [06]   | Akamai       | `api.linode.com/v4`, scoped token, OpenAPI 4.229.1 of 2026-10-28 | `linode/linode`             | v4.10.0, 2026-11-19  | Partner   | `linode_instance`      |

- Each provider is in the OpenTofu registry at the release above, Hostinger's v0.1.23 included with `linux_arm64` and `darwin_arm64` builds (`registry.opentofu.org/v1/providers/<ns>/<name>/versions`)
- Tier is the Terraform registry's field, and every provider sits in its vendor's own GitHub organization, so "community" at Hostinger means unreviewed by HashiCorp, not unowned
- Hostinger's provider holds `hostinger_vps`, `hostinger_vps_post_install_script`, `hostinger_vps_ssh_key`, and `hostinger_dns_record`, reads `HOSTINGER_API_TOKEN` (`hostinger@v0.1.23:hostinger/provider.go:19-26`), and its `main` adds `hostinger_vps_firewall` and `hostinger_vps_firewall_activation` unreleased (pull request #38, 2026-10-15)
- OVHcloud's own guides still map an instance to `openstack_compute_instance_v2` of `terraform-provider-openstack/openstack` v3.4.0 (2025-11-11, community), which needs an OpenStack user, an OpenRC file per region, and `OS_*` variables; `ovh_cloud_instance` of v2.19.0 (2026-08-07) needs the OAuth2 service account and a project id alone, and the older `ovh_cloud_project_instance` documents "Prefer the new `ovh_cloud_instance`" (`ovh@v2.25.0:docs/resources/cloud_project_instance.md:7-9`)
- OVHcloud also sells monthly VPS through `ovh_vps`, ordered with no user data and deleted by a termination token the provider reads from the account's mail for up to 30 minutes, with deletion taking up to 30 days (`ovh@v2.25.0:ovh/resource_vps.go:304-338`, `ovh/order.go:495-540`); Public Cloud is the form this file reads for OVHcloud
- Rate limits: Hostinger 90 requests per 60 s with `RateLimit` headers; DigitalOcean 5,000 an hour and 250 a minute per token; Vultr 30 a second per IP; Akamai 20 Linode creates per 15 s and 1,600 other calls a minute; AWS a token bucket per action with `RunInstances` refilled at 2 a second; OVHcloud's Keystone 60 a minute per user and Nova 20 a second per project

## [02]-[CREATE]

How a machine takes the engine's access key and first-boot data, and which change of the resource replaces it:

| [INDEX] | [VENDOR]     | [KEY]                                       | [FIRST_BOOT]                                      | [LIMIT]   | [HOST_KEY]                     | [REPLACED_BY]                                                  |
| :-----: | :----------- | :------------------------------------------ | :------------------------------------------------ | :-------- | :----------------------------- | :------------------------------------------------------------- |
|  [01]   | Hostinger    | `ssh_keys` text on purchase; provider by id | `/post_install` shell script, stored by id        | 48 KB     | Script writes it as root       | `plan`, `data_center_id`, `password`; `template_id` reinstalls |
|  [02]   | AWS          | `key_name` of `aws_key_pair`                | Cloud-init or shell, `user_data`                  | 16 KB raw | Cloud-init `ssh_keys`          | `ami`, `key_name`; `user_data` restarts in place unless a flag |
|  [03]   | DigitalOcean | `ssh_keys` of `digitalocean_ssh_key` ids    | Cloud-init or shell, `user_data`                  | 64 KiB    | Cloud-init `ssh_keys`, untried | `user_data`, `ssh_keys`, `image`, `region`, `vpc_uuid`         |
|  [04]   | OVHcloud     | `ssh_key_name` of `ovh_cloud_ssh_key`       | Cloud-init in base64, config drive                | 65,535 B  | Cloud-init `ssh_keys`, untried | `ssh_key_name`, `region`; `user_data` and `image_id` reinstall |
|  [05]   | Vultr        | `ssh_key_ids` of `vultr_ssh_key` ids        | Cloud-init, provider encodes base64               | Unstated  | Cloud-init `ssh_keys`, untried | `os_id`, `ssh_key_ids`, `hostname`, `region`; `user_data` none |
|  [06]   | Akamai       | `authorized_keys` inline for root           | Cloud-init in base64 through Metadata, 33 regions | 65,535 B  | Cloud-init `ssh_keys`, untried | `image`, keys, `metadata.user_data`, `firewall_id`             |

- Hostinger takes no cloud-init: a post-install script is an account object made by `POST /api/vps/v1/post-install-scripts`, saved to `/post_install`, run once after install with output in `/post_install.log`, and named by id at purchase (OpenAPI 3.8.0 `VPS.V1.PostInstallScript.StoreRequest`), so a host key per machine is one script per machine, made before the purchase and deleted after
- Hostinger's `setup` takes `ssh_keys` as OpenSSH text and a password of 12 to 50 characters with one of `# + ? @`; v0.1.23 sends no `ssh_keys` and attaches by id through `POST /api/vps/v1/public-keys/attach/{id}`, which a third party's live run of 2026-10-22 found answering 200 while installing no key (issue #45)
- Hostinger answers a purchase whose payment is still processing with 202 and no setup, the machine left in state `initial`, and v0.1.23 accepts 200 alone, so a retry orders a second machine (OpenAPI description of `POST /api/vps/v1/virtual-machines`, issue #45)
- AWS's `user_data` change stops and starts the instance unless `user_data_replace_on_change = true` (`aws@v6.74.0:internal/service/ec2/ec2_instance.go:1111-1166`, `:1674-1700`), Vultr's applies by `PATCH` with no reinstall so cloud-init does not run again (`vultr@v2.33.2:vultr/resource_vultr_instance.go:772-776`), and OVHcloud's v2 resource reinstalls in place keeping its id and addresses (`ovh@v2.25.0:docs/resources/cloud_instance.md:318-340`), so a change of first-boot data holding a host key replaces the machine at DigitalOcean and Akamai alone, takes `user_data_replace_on_change` at AWS, wipes the disk under the same addresses at OVHcloud, and takes a `replace_triggered_by` at Vultr
- Cloud-init's `ssh_keys` writes `<type>_private` and `<type>_public` host keys (`canonical/cloud-init@26.2:cloudinit/config/cc_ssh.py:107-121`), and Debian 13's EC2 image of 2026-11-23 holds cloud-init 25.1.4; no run on any vendor wrote an engine host key
- AWS images log in as the distribution's user with cloud-init's `disable_root: true`, so `root` takes `disable_root: false` in the engine's cloud-config, unread on Debian's image; DigitalOcean, Vultr, Akamai, and Hostinger log in as `root`

## [03]-[BILLING]

| [INDEX] | [VENDOR]     | [SMALLEST_UNIT]                       | [DELETE]                                           | [STOPPED]                   | [PUBLIC_IPV4]           |
| :-----: | :----------- | :------------------------------------ | :------------------------------------------------- | :-------------------------- | :---------------------- |
|  [01]   | Hostinger    | Prepaid month, longer terms cheaper   | Auto-renewal off, machine runs to its period's end | Billed, power alone changes | Included                |
|  [02]   | AWS          | Second, 60 s minimum                  | Any time, billing stops                            | No compute, disks billed    | $0.005 an hour          |
|  [03]   | DigitalOcean | Second since 2026-01-01, 60 s minimum | Any time, billing stops                            | Billed in full              | Included                |
|  [04]   | OVHcloud     | Second, 60 s minimum from `ACTIVE`    | Any time on hourly billing                         | Billed in full              | 0.0027 EUR an hour, opt |
|  [05]   | Vultr        | Hour, capped at 672 a month           | Any time, billing stops                            | Billed in full              | Included                |
|  [06]   | Akamai       | Hour, capped at the monthly price     | Any time, billing stops                            | Billed in full              | Included                |

- Hostinger's API dropped `DELETE /api/billing/v1/subscriptions/{subscriptionId}` ("Cancel a subscription and stop any further billing") between `hostinger/api@2925a504e3` of 2025-12-10, which holds it, and `@a4da3be212` of 2025-12-18, which does not, and OpenAPI 3.8.0 keeps `auto-renewal/disable`, `auto-renewal/enable`, and `renew` alone
- Hostinger's provider deletes a `hostinger_vps` by that removed route at v0.1.23 and at `main` (`hostinger@v0.1.23:hostinger/client.go:137-159`), a third party's run answered 404 so every destroy fails (issue #45, open), and a Crossplane provider built on it turns auto-renewal off in its place (`hayone1/crossplane-provider-hostinger:config/vps/delete.go:16-21`)
- Hostinger refunds a VPS cancelled within 30 days of a transaction and erases it at once, only from hPanel and only once per 180 days across every VPS (`hostinger.com/legal/refund-policy`), and `POST .../stop` "does not affect billing"
- Hostinger's catalog item names its period (`hostingercom-vps-kvm2-usd-1m`), its price resource holds `period` and `period_unit`, and its pricing page lists 24-month terms from $6.49 a month for KVM 1, every plan paid upfront
- OVHcloud's monthly price of a flavor (about half) bills each commenced month, and `ovh_cloud_instance` has no billing argument, so the engine's machines take the hourly default
- OVHcloud's instance takes no public IPv4 by default and AWS bills each address above the price of `t4g.nano` ($0.0042 an hour), so a machine reached at its public address costs a row at both

## [04]-[NETWORK]

| [INDEX] | [VENDOR]     | [FIREWALL]                                                  | [ATTACH]                   | [PRIVATE_NETWORK]                           | [SPAN]               |
| :-----: | :----------- | :---------------------------------------------------------- | :------------------------- | :------------------------------------------ | :------------------- |
|  [01]   | Hostinger    | API firewall, inbound rules, one active per VM; `main` only | Activate per VM, then sync | None                                        | None                 |
|  [02]   | AWS          | `aws_security_group`, stateful allow rules both ways        | Ids                        | `aws_vpc`, `aws_subnet`                     | Region, peering      |
|  [03]   | DigitalOcean | `digitalocean_firewall`, free, both ways                    | Ids or tags                | `digitalocean_vpc`, free, address at create | Region, $0.01 a GiB  |
|  [04]   | OVHcloud     | `ovh_cloud_security_group`, both ways, project default open | Ids                        | `ovh_cloud_network_private_vrack` on vRack  | Regions by one vRack |
|  [05]   | Vultr        | `vultr_firewall_group`, free, inbound only, 50 rules        | One group id               | `vultr_vpc`, free, 5 a region               | Region, NAT gateway  |
|  [06]   | Akamai       | `linode_firewall`, free, both ways                          | Ids, per interface         | `linode_vpc`, free, address at create       | Data center          |

- Hostinger's firewall endpoints sit under `/api/vps/v1/firewall`, a rule taking a protocol, a port or range, and a source of `any` or a CIDR, and a firewall loses sync with its machines when a rule changes until `POST .../sync` runs (OpenAPI 3.8.0)
- Hostinger sells no private network for a VPS: the virtual machine resource holds `ipv4` and `ipv6` alone, and no endpoint or support page names one
- Tailnet of `growth [new-4]` joins machines of any vendor here, so no vendor's private network is read by the engine's model, and a vendor network that spans one region alone stops none of the ten companies
- OVHcloud's instance with `security_group_ids = []` accepts no inbound traffic, and an omitted argument takes the project's `default` group, which allows all (`ovh@v2.25.0:docs/resources/cloud_instance.md:215-230`)

## [05]-[IMAGES]

| [INDEX] | [VENDOR]     | [DEBIAN_13]                                                       | [UBUNTU_26_04]                       | [ARM64]                                          |
| :-----: | :----------- | :---------------------------------------------------------------- | :----------------------------------- | :----------------------------------------------- |
|  [01]   | Hostinger    | Offered, template id read by `GET /api/vps/v1/templates`          | Offered                              | None, AMD EPYC alone                             |
|  [02]   | AWS          | SSM `/aws/service/debian/release/13/latest`, owner `136693071363` | SSM under `/aws/service/canonical/`  | Graviton, `t4g.nano` $0.0042 an hour, 36 regions |
|  [03]   | DigitalOcean | `debian-13-x64`, since 2025-09-13                                 | `ubuntu-26-04-x64`, since 2026-07-01 | None, request open                               |
|  [04]   | OVHcloud     | Name `Debian 13`, id per region                                   | Listed, name unread                  | None before 2028, by its product manager         |
|  [05]   | Vultr        | `os_id` 2625                                                      | `os_id` 2760                         | None in cloud plans                              |
|  [06]   | Akamai       | `linode/debian13`, cloud-init, end of life 2030-06-30             | `linode/ubuntu26.04`                 | None                                             |

- Hostinger's support page lists Debian 12 and 13, Ubuntu 22.04, 24.04, and 26.04, and NixOS 26.05 among its plain templates, every one 64-bit, and the template id needs a token
- AWS is the one vendor of six with arm64 machines, where the Mac's guest is arm64 (decision [207]), so at the other five every architecture-specific stage of a Mac's deploy runs on the target machine's daemon (DESIGN:927)

## [06]-[OBJECT_STORAGE]

Store's lock is taken by `PUT` with `If-None-Match: *`, 200 for the holder and 412 for another (ARCH:142), and trial [04] showed R2 holding it and B2 answering 501:

| [INDEX] | [VENDOR]     | [PRODUCT]                                                      | [IF_NONE_MATCH]                                     | [IF_MATCH]                       | [PROVIDER]                                  |
| :-----: | :----------- | :------------------------------------------------------------- | :-------------------------------------------------- | :------------------------------- | :------------------------------------------ |
|  [01]   | Hostinger    | None                                                           | None                                                | None                             | None                                        |
|  [02]   | AWS          | S3, `<bucket>.s3.<region>.amazonaws.com`                       | Documented on `PutObject`, `*` alone                | Documented                       | `aws_s3_bucket`, `aws_iam_access_key`       |
|  [03]   | DigitalOcean | Spaces, `<region>.digitaloceanspaces.com`, $5 a month floor    | Undocumented, no run found                          | Unquoted ETag alone, third party | `digitalocean_spaces_bucket`, `_spaces_key` |
|  [04]   | OVHcloud     | Object Storage, `s3.<region>.io.cloud.ovh.net`                 | Documented: 412 on an existing key, live 2026-06-09 | Bare ETag alone, documented      | `ovh_cloud_storage_object_bucket`           |
|  [05]   | Vultr        | Object Storage, `<cluster>.vultrobjects.com`, from $18 a month | Undocumented; its guide states no locking           | Undocumented                     | `vultr_object_storage`, no key resource     |
|  [06]   | Akamai       | Object Storage, `<region>-N.linodeobjects.com`, $5 a month     | Undocumented, no run found                          | Undocumented                     | `linode_object_storage_bucket`, `_key`      |

- Hostinger's own index states "When not to use Hostinger: standalone CDN, object storage, or managed database products" (`hostinger.com/llms.txt:23-26`), so a company on Hostinger takes its store's bucket at another vendor
- AWS documents "The `If-None-Match` header expects the * (asterisk) value" for `PutObject`, `CompleteMultipartUpload`, and `CopyObject` (`docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html`)
- OVHcloud documents `412 Precondition Failed` for `If-None-Match: *` on an existing object, `409 ConditionalRequestConflict` on a concurrent operation, and 400 for both headers together, and its own blog showed OpenTofu's `use_lockfile` refused with 412 (`docs.ovhcloud.com/en/guides/storage-and-backup/object-storage/s3-conditional-writes`); no independent run was found
- Vultr's Terraform-state guide of 2026-04-15 states "Vultr Object Storage does not provide file locking", and its S3 table states `PutObject` with no header named
- DigitalOcean's `PutObject` row lists neither header, and a third party reports support confirming `If-Match` works with an unquoted ETag outside region RIC1 alone (`slatedb#1818`, 2026-06-24 and 2026-07-09)
- OVHcloud documents and DigitalOcean reportedly compares `If-Match` against a bare ETag, so `[new-1]`'s per-unit record, which needs no `If-Match`, serves both

## [07]-[DNS]

| [INDEX] | [VENDOR]     | [ZONE_RESOURCE]       | [RECORD_RESOURCE]        | [COST]                        | [CONDITION]                            |
| :-----: | :----------- | :-------------------- | :----------------------- | :---------------------------- | :------------------------------------- |
|  [01]   | Hostinger    | None, zone exists     | `hostinger_dns_record`   | Included                      | Domain on Hostinger's nameservers      |
|  [02]   | AWS          | `aws_route53_zone`    | `aws_route53_record`     | $0.50 a zone a month, queries | None                                   |
|  [03]   | DigitalOcean | `digitalocean_domain` | `digitalocean_record`    | Free                          | 6 domains on its first tier            |
|  [04]   | OVHcloud     | `ovh_domain_zone`     | `ovh_domain_zone_record` | 0 EUR a year, ordered         | Payment method, deleted by termination |
|  [05]   | Vultr        | `vultr_dns_domain`    | `vultr_dns_record`       | Free                          | None                                   |
|  [06]   | Akamai       | `linode_domain`       | `linode_domain_record`   | Free                          | None                                   |

- Hostinger's DNS API operates on a domain of the account whose nameservers are Hostinger's, and a zone with no records at Hostinger shows none until the domain points there (`hostinger.com/support/how-to-use-hostingers-dns-zone-editor/`)

## [08]-[ACCOUNT]

Steps a new account takes by hand before its first API call:

| [INDEX] | [VENDOR]     | [STEPS]                                                                                            | [LIMITS_ON_A_NEW_ACCOUNT]                                   |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Hostinger    | Sign up, add a payment method in hPanel, make a token on hPanel's API page                         | KYC by email on suspicion, 7 days to answer                 |
|  [02]   | AWS          | Sign up, pick Free or Paid plan, make an IAM user and access key with a policy                     | Free plan closes the account after 6 months; low vCPU quota |
|  [03]   | DigitalOcean | Sign up, add a payment method ($1 card hold), make a token, full or by scope                       | 3 Droplets, Basic plans to $48, no VPC peering              |
|  [04]   | OVHcloud     | Sign up, make a Public Cloud project, validate a payment method, make a service account and policy | Discovery mode runs nothing until payment; ID on request    |
|  [05]   | Vultr        | Sign up, verify email, add a payment method ($0 hold), enable the API key, list its subnets        | Instance limit unpublished                                  |
|  [06]   | Akamai       | Sign up, verify email, verify a phone by SMS, add a card, make a scoped token                      | Manual review of some accounts                              |

- Hostinger's payment methods are added in hPanel alone (`GET /api/billing/v1/payment-methods` description), a token "will have same permissions as the owning user" with no scope, and it can expire
- Vultr refuses its key from any address outside the subnets listed for it, so a CI runner with a changing address needs its range listed or the list opened
- DigitalOcean blocks SMTP ports 25, 465, and 587 on every Droplet, which `integrations.md`'s mail category meets where it sends from a machine

## [09]-[RECOMMENDATION]

Rented-machine form of ARCH 02.4 takes AWS, DigitalOcean, OVHcloud Public Cloud, Vultr, and Akamai as one shape: a machine created by its provider with the engine's access key and host key in cloud-init, `root` reached with `disable_root: false`, a firewall resource of that provider opening 22, 80, and 443, Debian 13, hourly or finer billing, and a destroy that stops billing. Hostinger enters as an owned machine of decision [186], `ssh({ host })` with `user` `root`, bought, renewed, and ended in hPanel, until a release of its provider destroys a machine and attaches a key. DigitalOcean takes S4's first live case: a vendor-maintained provider, per-second billing, 64 KiB of cloud-init, a free firewall, network, and DNS, `debian-13-x64`, and an account with one payment method.

Caveats of that recommendation:
- Hostinger's rented form needs one thing the engine lacks: a provider release on the API's own routes, a client of Hostinger's API in the engine beside OpenTofu, which ARCH:155 refuses, or a destroy after which the machine runs and bills to the end of its paid term, which the next plan reads as a machine that still exists
- Hostinger's machine as an owned machine holds no engine host key at create, so decision `[new-6]`'s owned half learns it at the first `apply`
- DigitalOcean replaces a Droplet on any `user_data` change, has no arm64, holds 3 Droplets on its first tier, blocks SMTP, and its Spaces holds no proven lock, so its store's bucket sits at R2, S3, or OVHcloud
- No vendor of six was seen writing an engine host key through first-boot data, so `[new-6]`'s rented half rests on cloud-init source alone
- AWS's `root` login rests on `disable_root: false`, unread on Debian's image

Alternatives and what each loses:
- AWS first: arm64 and a documented lock in S3, losing a token bucket for its API, IAM before the first call, $0.005 an hour per IPv4, 16 KB of user data, and an account that closes after 6 months on its Free plan
- OVHcloud first: a documented lock in its own object storage, losing a public IPv4 by default, a project in discovery mode until payment, and a `user_data` change that reinstalls in place
- Vultr first: cheapest smallest plan at $5 a month, losing a key bound to listed subnets, a `user_data` change that never reruns, and a bucket its own guide calls lockless
- Akamai first: free firewall, network, and DNS with cloud-init in every region, losing SMS verification and a replacement on every first-boot change
- Hostinger through its provider: the owner's own account, losing every destroy and every key attach at v0.1.23

## [10]-[CONTRADICTIONS]

| [INDEX] | [LINE]                        | [FACT]                                                                                                                                               |
| :-----: | :---------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | ARCH:108, DESIGN:560          | Cloud-init installs the access key "and nothing else", where `[new-6]` adds the host key, `[new-9]` adds `sudo`, and AWS needs `disable_root: false` |
|  [02]   | ARCH:108, DESIGN:560          | Hostinger has no cloud-init, its first-boot form a stored shell script of 48 KB                                                                      |
|  [03]   | ARCH:155                      | Hostinger's provider destroys no machine at v0.1.23, its route removed from the API in 2025-12                                                       |
|  [04]   | ARCH:154, SHAPE:107           | `HCLOUD_TOKEN` names a vendor the owner removed; `HOSTINGER_API_TOKEN` or `DIGITALOCEAN_TOKEN` serves                                                |
|  [05]   | SHAPE:3, :79, :83, :638, :659 | Sketches draw `hetzner.server`, a vendor the owner removed                                                                                           |
|  [06]   | DESIGN decisions [140], [185] | Hetzner names the example type and the one machine builder                                                                                           |
|  [07]   | `phase-07-plan.md` S4, 04.4   | S4 owns `crates/providers/src/hetzner.rs`, its image `debian-13` at Hetzner, and its firewall the Hetzner resource                                   |
|  [08]   | `phase-07-plan.md` `[new-7]`  | "Reached as `root`" holds by default at DigitalOcean, Vultr, Akamai, and Hostinger, and at AWS only with `disable_root: false`                       |
|  [09]   | `iac-tools.md:174`            | Hostinger's API now has a firewall, unreleased in the provider, and its provider's destroy cancels nothing, failing with 404                         |

## [11]-[UNVERIFIED]

- Unverified: whether Hostinger's undocumented `DELETE /api/billing/v1/subscriptions/{id}` still answers 404 to every account, settled by `terraform destroy` of one `hostinger_vps` with the owner's token
- Unverified: Hostinger's Debian 13 template id and whether its image holds cloud-init, settled by `GET /api/vps/v1/templates` and `command -v cloud-init` on one machine
- Unverified: whether a Hostinger post-install script runs before sshd accepts a connection, settled by one purchase with a script writing `/etc/ssh/ssh_host_ed25519_key` and `ssh-keyscan` from the first answer on
- Unverified: cloud-init `ssh_keys` writing an Ed25519 host key on each of DigitalOcean, Vultr, Akamai, OVHcloud, and AWS, settled by one machine per vendor and `ssh-keyscan -t ed25519`
- Unverified: `disable_root` and the default user of Debian 13's EC2 image, settled by reading `/etc/cloud/cloud.cfg` in `cloud.debian.org/images/cloud/trixie/latest/debian-13-ec2-amd64.tar.xz`
- Unverified: `If-None-Match: *` on DigitalOcean Spaces, Vultr Object Storage, and Akamai Object Storage, and OVHcloud's documented answer, settled by `live-tests/tests/bucket_lock_refuses_a_second_holder.rs` with a row per vendor
- Unverified: Vultr's user-data size limit and its default instance limit, settled by a create over 64 KiB and the console's Limits page
- Unverified: OVHcloud's Ubuntu 26.04 image name and vRack's price, settled by `GET /v2/publicCloud/project/{id}/reference/instance/image` and the console's order page
- Unverified: a new AWS account's vCPU quota and default VPC, settled by Service Quotas `L-1216C47A` and `aws ec2 describe-vpcs` on that account
