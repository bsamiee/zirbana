# [MACHINE_VENDORS]

Which vendors a company built from nothing rents its Linux machines from, ranked by evidence of use and not by reputation, with the cheapest plan of each that holds a small backend, its billing unit, its regions, and what a new account meets. Evidence was read on 2026-11-25: the Stack Overflow Developer Survey of 2026 and 2025, the Terraform registry's download summaries, npm and PyPI download counts, Homebrew's install analytics, GitHub release downloads and code search, W3Techs' hosting survey, and each vendor's own filings and statements. Plans, prices, regions, and account rules come from each vendor's public API or documents, read that day by two research agents whose notes and raw responses sit at `<scratchpad>/agents/research-machine-vendors-use/plans-a.md`, `plans-b.md`, and `raw/`; Hostinger's catalog, data centres, and templates were read with the owner's Hostinger token. Each vendor's API, OpenTofu provider, and object storage are read in depth in `research/machine-vendors-mechanism.md`, and this file holds use and cost alone. Specs were read at `BASE` `86e34cf`.

## [01]-[QUESTION]

Plain virtual machines are rented Linux computers with a public address, billed per machine, with no platform service around them. Small backend means the size `research/growth.md` gives its one machine (`cx23`, 2 vCPU and 4 GB): at least 2 vCPU, 4 GB of memory, SSD or NVMe disk, and one public IPv4.

Evidence counts what people and programs do, not what pages say:
- Survey share counts people who did extensive work with a vendor in the past year
- Registry, package, and CLI downloads count machines and CI runs, so one busy pipeline inflates a vendor, and each count is read beside the others
- Public code counts repositories that declare a vendor's machine
- Websites hosted counts sites, where shared web hosting outweighs machines
- Company figures count customers and revenue as each company reports them, unaudited where the company is private

Hetzner ranks first or second among plain-VM vendors on every developer signal of section 02 and leads Terraform and Pulumi downloads; the owner removed it from the product on 2026-11-25, so it is no candidate, and the ranking below leaves it out.

## [02]-[EVIDENCE]

### [02.1]-[SURVEY]

Stack Overflow 2026, question "Which cloud platforms ... have you done extensive development work in over the past year?", n = 10,889:

| [INDEX] | [VENDOR]           | [RESPONDENTS] | [SHARE] |
| :-----: | :----------------- | ------------: | ------: |
|  [01]   | AWS                |         4,549 |   41.8% |
|  [02]   | Microsoft Azure    |         2,737 |   25.1% |
|  [03]   | Google Cloud       |         2,663 |   24.5% |
|  [04]   | DigitalOcean       |         1,040 |    9.6% |
|  [05]   | Hetzner Cloud      |           849 |    7.8% |
|  [06]   | OVHcloud           |           361 |    3.3% |
|  [07]   | Oracle Cloud (OCI) |           308 |    2.8% |
|  [08]   | Vultr              |           170 |    1.6% |
|  [09]   | Scaleway           |           151 |    1.4% |

- Akamai (Linode), Hostinger, UpCloud, and Contabo are no option of the 2026 question, so the survey measures none of them
- Vultr and Scaleway differ by 19 respondents, about one standard error of the difference, so the survey does not order them
- Stack Overflow 2025 had DigitalOcean at 10.7% of all respondents and AWS at 43.3%
- Hetzner Cloud is admired by 63.6% of its users and DigitalOcean by 44.1% (2026)

### [02.2]-[DOWNLOADS]

Terraform registry, `GET /v2/providers/<id>/downloads/summary`, read 2026-11-25; the trend is the last week times 52 over the last year:

| [INDEX] | [PROVIDER]                  |    [WEEK] |  [YEAR] | [TREND] |
| :-----: | :-------------------------- | --------: | ------: | ------: |
|  [01]   | `hashicorp/aws`             |    64.1 M | 3,268 M |    1.0x |
|  [02]   | `hashicorp/google`          |    24.7 M | 1,248 M |    1.0x |
|  [03]   | `hashicorp/azurerm`         |    14.8 M |   919 M |    0.8x |
|  [04]   | `ovh/ovh`                   | 1,632,894 |  39.2 M |    2.2x |
|  [05]   | `oracle/oci`                |   853,749 |  47.6 M |    0.9x |
|  [06]   | `hetznercloud/hcloud`       |   266,402 |  10.7 M |    1.3x |
|  [07]   | `scaleway/scaleway`         |   250,161 |   7.5 M |    1.7x |
|  [08]   | `digitalocean/digitalocean` |   222,749 |   7.6 M |    1.5x |
|  [09]   | `linode/linode`             |    44,904 |   6.4 M |    0.4x |
|  [10]   | `vultr/vultr`               |    31,168 |   1.1 M |    1.5x |
|  [11]   | `UpCloudLtd/upcloud`        |    23,094 |  0.56 M |    2.1x |
|  [12]   | `contabo/contabo`           |     7,363 |  0.15 M |    2.6x |
|  [13]   | `hostinger/hostinger`       |     2,166 |  0.06 M |    1.9x |

Packages and CLIs, read 2026-11-25:

| [INDEX] | [VENDOR]     | [PULUMI_NPM_MONTH]                   | [PYPI_MONTH]          | [BREW_365D]        | [CLI_RELEASES]           |
| :-----: | :----------- | :----------------------------------- | :-------------------- | :----------------- | :----------------------- |
|  [01]   | Hetzner      | `@pulumi/hcloud` 185,701             | `hcloud` 270,120      | `hcloud` 20,982    | 1,962,581                |
|  [02]   | DigitalOcean | `@pulumi/digitalocean` 162,791       | `pydo` 193,957        | `doctl` 47,790     | 16,286,415               |
|  [03]   | OVHcloud     | `@ovhcloud/pulumi-ovh` 194,328       | `ovh` 526,828         | None               | 19,677                   |
|  [04]   | Scaleway     | `@pulumiverse/scaleway` 108,453      | `scaleway` 312,352    | `scw` 7,015        | 2,175,002                |
|  [05]   | Vultr        | `@ediri/vultr` 15,205                | `vultr-python` 388    | `vultr-cli` 766    | 209,304                  |
|  [06]   | Akamai       | `@pulumi/linode` 7,812               | `linode-api4` 214,108 | `linode-cli` 2,129 | PyPI `linode-cli` 28,612 |
|  [07]   | UpCloud      | `@upcloud/pulumi-upcloud` 7,430      | `upcloud-api` 18,553  | 433, from its tap  | 87,933                   |
|  [08]   | Hostinger    | None; SDK `hostinger-api-sdk` 11,720 | `hostinger-api` 9,725 | 712, from its tap  | 25,040                   |
|  [09]   | Contabo      | None                                 | None                  | None               | 25,748                   |

- Pulumi months run 2026-10-25 to 2026-11-23, PyPI months are pypistats' last 30 days, and Homebrew counts installs on request from 2025-11-25 to 2026-11-25
- CLI releases sum every asset download of the CLI's GitHub releases: `hetznercloud/cli`, `digitalocean/doctl`, `scaleway/scaleway-cli`, `vultr/vultr-cli`, `UpCloudLtd/upcloud-cli`, `hostinger/api-cli`, `ovh/ovhcloud-cli`, `contabo/cntb`
- OVHcloud's Terraform and npm counts outrun its survey share and its public code by an order of magnitude, the shape of a few heavy pipelines, and its users reach Public Cloud through the generic OpenStack provider as well
- Linode's yearly downloads fell to 0.4x, the one falling trend among plain-VM vendors
- OpenTofu's registry publishes no download count: `api.opentofu.org` gives `popularity`, a star count, and no downloads field
- AWS's `@pulumi/aws` takes 14.3 M a month and `boto3` 2.5 billion, two orders above every plain-VM vendor

### [02.3]-[PUBLIC_CODE]

GitHub code search, `"resource \"<type>\"" language:HCL`, total counts on 2026-11-25:

| [INDEX] | [RESOURCE]                      | [FILES] |
| :-----: | :------------------------------ | ------: |
|  [01]   | `aws_instance`                  | 125,440 |
|  [02]   | `google_compute_instance`       |  17,056 |
|  [03]   | `azurerm_linux_virtual_machine` |  12,624 |
|  [04]   | `digitalocean_droplet`          |   4,136 |
|  [05]   | `oci_core_instance`             |   3,236 |
|  [06]   | `hcloud_server`                 |   2,840 |
|  [07]   | `aws_lightsail_instance`        |     683 |
|  [08]   | `linode_instance`               |     475 |
|  [09]   | `scaleway_instance_server`      |     351 |
|  [10]   | `vultr_instance`                |     337 |
|  [11]   | `upcloud_server`                |     229 |
|  [12]   | `contabo_instance`              |      40 |
|  [13]   | `ovh_cloud_project_instance`    |      19 |
|  [14]   | `hostinger_vps`                 |      14 |

### [02.4]-[WEBSITES]

W3Techs, share of all websites by hosting provider, 2026-11-25: Hostinger 5.3%, Amazon 4.5%, OVH 2.3%, Hetzner 2.1%, Google 1.9%, DigitalOcean Group 1.4%, Microsoft 0.8%, Contabo Group 0.4%, Vultr 0.2%, Oracle 0.2%, Linode 0.1%, UpCloud 0.1%. Hostinger's share is mostly shared and WordPress hosting, which a company built from nothing does not rent for a backend.

### [02.5]-[COMPANIES]

| [INDEX] | [VENDOR]     | [REPORTED]                                                                                                   | [SOURCE]                          |
| :-----: | :----------- | :----------------------------------------------------------------------------------------------------------- | :-------------------------------- |
|  [01]   | DigitalOcean | Q3 2026 revenue $321.2 M; 22,000 customers above $500 a month; users at or below $500 a month 31% of revenue | 10-Q of 2026-11-03                |
|  [02]   | DigitalOcean | ARR $1,285 M, AI customer ARR $376 M; 640,000 customers in 2025                                              | Q3 2026 release; 2025 report      |
|  [03]   | OVHcloud     | FY2026 revenue €1,145.1 M; Public Cloud €255.1 M, up 18.9%; "very strong volume on the VPS"                  | FY2026 results, 2026-10-20        |
|  [04]   | OVHcloud     | Customers under €2,000 a month ("Digital Starters") €563.9 M, 49% of revenue; 1.6 M customers in FY2025      | FY2026 results; FY2025 report     |
|  [05]   | Akamai       | Cloud infrastructure services Q3 2026 $108.8 M, up 34%, much of it from three large contracts                | 10-Q of 2026-11-06, call          |
|  [06]   | Hostinger    | 2025 revenue €275.4 M, up 51%; 4.6 M customers in 2025, more than 5 M in August 2026                         | Company, 2026-02-18, 2026-08-20   |
|  [07]   | Hostinger    | About 196,000 VPS customers opened its web terminal in October 2026; new VPS orders grew about fourfold      | Hostinger blog, 2026-11-20, 06-25 |
|  [08]   | Vultr        | 33 cloud regions after Milan (2026-05-19); private, publishes no customer count; $1.2 B AMD rack order       | Vultr news; Reuters 2026-09-30    |
|  [09]   | Scaleway     | Part of Iliad Group, publishes no separate customer count for Instances                                      | No figure found                   |

Hostinger's 196,000 is a floor of active VPS customers, larger than the developer signals of section 02.2 suggest: its VPS buyers order through its panel and touch no provider, SDK, or CLI.

## [03]-[RANKING]

Rank follows the survey where it names a vendor and separates two by more than its noise, and the five machine signals of sections 02.2 and 02.3 (Terraform week, Pulumi month, Homebrew, CLI release downloads, public code) elsewhere. Websites hosted orders no row, since it counts shared hosting:

| [INDEX] | [VENDOR]        | [SURVEY] | [TF_WEEK] | [PUBLIC_CODE] | [WHY_THIS_PLACE]                                                                    |
| :-----: | :-------------- | -------: | --------: | ------------: | :---------------------------------------------------------------------------------- |
|  [01]   | DigitalOcean    |     9.6% |   222,749 |         4,136 | First of plain-VM vendors in survey, Homebrew, CLI downloads, and public code       |
|  [02]   | OVHcloud        |     3.3% | 1,632,894 |            19 | Second in survey and websites, first in downloads; public code low                  |
|  [03]   | Scaleway        |     1.4% |   250,161 |           351 | Level with Vultr in survey, ahead of it on every machine signal                     |
|  [04]   | Vultr           |     1.6% |    31,168 |           337 | Level with Scaleway in survey, behind it on downloads and CLIs                      |
|  [05]   | Akamai (Linode) |     None |    44,904 |           475 | No survey option; second in public code, downloads falling to 0.4x a year           |
|  [06]   | UpCloud         |     None |    23,094 |           229 | Below Akamai on every machine signal                                                |
|  [07]   | Hostinger       |     None |     2,166 |            14 | Last or next to last on every machine signal, first in websites, 196,000+ VPS users |
|  [08]   | Contabo         |     None |     7,363 |            40 | Level with Hostinger on machine signals                                             |

- AWS, Azure, and Google Cloud lead every signal by one to two orders of magnitude, and Oracle Cloud sits between OVHcloud and Vultr in the survey; each is a general cloud whose machine bills disk and IPv4 apart and sits among hundreds of services, so the ranking holds them as their own class
- Hetzner, left out by the owner, would rank first or second, beside DigitalOcean
- Places three to five rest on machine signals that one busy pipeline moves, so they are close, and Scaleway's regions are all in Europe (section 04)
- Hostinger is outside the top five by every developer signal: a team of three to fifty reaches it through its panel, and its automated use is two orders of magnitude below DigitalOcean's

## [04]-[PLANS]

Cheapest plan of each that holds a small backend, prices before tax on 2026-11-25:

| [INDEX] | [VENDOR]                | [PLAN]                  | [SIZE]                          | [PRICE]                                                                | [IPV4]          |
| :-----: | :---------------------- | :---------------------- | :------------------------------ | :--------------------------------------------------------------------- | :-------------- |
|  [01]   | DigitalOcean            | `s-2vcpu-4gb`           | 2 vCPU, 4 GiB, 80 GiB, 4 TiB    | $24.00 a month, $0.03571 an hour                                       | Included        |
|  [02]   | OVHcloud VPS            | `vps-2027-model1`       | 2 vCore, 4 GB, 40 GB NVMe       | €4.49 a month, €3.81 on 12 months prepaid                              | Included        |
|  [03]   | OVHcloud Public Cloud   | `d2-4`                  | 2 vCore, 4 GB, 50 GB NVMe       | €0.0206 an hour, or €11.44 a month                                     | €0.0027 an hour |
|  [04]   | Scaleway                | `DEV1-M`                | 3 vCPU, 4 GiB, disk extra       | €0.020196 an hour; about €19.1 with IPv4 and 20 GB                     | €0.005 an hour  |
|  [05]   | Vultr                   | `vc2-2c-4gb`            | 2 vCPU, 4 GB, 80 GB, 3 TB       | $20.00 a month; $0.03 page, $0.027 API an hour                         | Included        |
|  [06]   | Akamai (Linode)         | `g6-standard-2`         | 2 vCPU, 4 GB, 80 GB, 4 TB       | $24.00 a month, $0.036 an hour                                         | Included        |
|  [07]   | Hostinger               | `hostingercom-vps-kvm2` | 2 vCPU, 8 GB, 100 GB NVMe, 8 TB | $13.99 first month then $24.49; $8.79 on 24 months, renewing at $14.99 | Included        |
|  [08]   | AWS EC2, for comparison | `t4g.medium`            | 2 vCPU, 4 GiB, arm64            | $0.0336 an hour; about $29.80 with 20 GB gp3 and IPv4                  | $0.005 an hour  |

Billing unit, and what a stopped machine costs:

| [INDEX] | [VENDOR]              | [UNIT]                                                     | [STOPPED]                        | [API_CREATE_DESTROY]                                       |
| :-----: | :-------------------- | :--------------------------------------------------------- | :------------------------------- | :--------------------------------------------------------- |
|  [01]   | DigitalOcean          | Per second since 2026-01-01, 60 s minimum, cap 672 hours   | Billed until destroyed           | Both, no person                                            |
|  [02]   | OVHcloud VPS          | Monthly rental, or 6 and 12 months prepaid; no hourly form | Billed                           | Create by cart; terminate needs a token mailed to a person |
|  [03]   | OVHcloud Public Cloud | Per second, 1 minute minimum, or monthly by switch         | Billed, unless shelved           | Both, no person                                            |
|  [04]   | Scaleway              | Per hour, 60 minute minimum per run                        | Compute stops; disk, IPv4 billed | Both, no person                                            |
|  [05]   | Vultr                 | Per hour, 1 hour minimum, cap 672 hours                    | Billed until destroyed           | Both, no person; its $2.50 and $3.50 plans refuse the API  |
|  [06]   | Akamai (Linode)       | Per hour rounded up, cap per month on g6 and g7            | Billed until removed             | Both, no person                                            |
|  [07]   | Hostinger             | Prepaid terms of 1 month, 1 year, or 2 years               | Billed, the term is prepaid      | Create by API; no cancel, auto-renewal off alone           |

Regions where the small-backend plan is sold:

| [INDEX] | [VENDOR]              | [COUNT] | [REGIONS]                                                                                                |
| :-----: | :-------------------- | :-----: | :------------------------------------------------------------------------------------------------------- |
|  [01]   | DigitalOcean          |   12    | Of 16 open: `nyc1 nyc2 nyc3 ams3 sfo2 sfo3 sgp1 lon1 fra1 tor1 blr1 syd1`; `atl1 ric1 mkc1 mem1` lack it |
|  [02]   | OVHcloud VPS          |   11    | `BHS DE EU-SOUTH-MIL EU-WEST-RBX GRA SBG SGP SYD UK WAW YNM`; US is a separate account with 2            |
|  [03]   | OVHcloud Public Cloud |   11    | Strasbourg, Gravelines, Roubaix, London, Frankfurt, Warsaw, Montreal, Singapore, Sydney, and 2 in the US |
|  [04]   | Scaleway              |    6    | `fr-par-1 fr-par-2 nl-ams-1 nl-ams-2 pl-waw-1 pl-waw-2`, of 12 zones all in Europe                       |
|  [05]   | Vultr                 |   31    | Of 33: every region but `hnl` and `mxp`                                                                  |
|  [06]   | Akamai (Linode)       |   33    | Every region, on 5 continents                                                                            |
|  [07]   | Hostinger             |   10    | Vilnius, Singapore, Manchester, Jakarta, Kuala Lumpur, Campinas, Mumbai, Boston, Düsseldorf, Paris       |

What a new account meets:

| [INDEX] | [VENDOR]              | [SIGN_UP]                                        | [FIRST_LIMIT]                                           | [PORT_25]                                    | [CREDIT]                 |
| :-----: | :-------------------- | :----------------------------------------------- | :------------------------------------------------------ | :------------------------------------------- | :----------------------- |
|  [01]   | DigitalOcean          | Email, a payment method before any Droplet       | 3 Droplets up to $48 a month each; $50 prepaid gives 10 | Blocked, no way to open                      | $5 for 90 days           |
|  [02]   | OVHcloud VPS          | Account; US orders can ask for photo ID          | Not found                                               | Open in the EU, blocked in the US            | None                     |
|  [03]   | OVHcloud Public Cloud | Project in discovery mode until a payment method | Quota by account age and paid invoices                  | Blocked, support opens it                    | One month trial credit   |
|  [04]   | Scaleway              | SMS code, card under 3-D Secure, no prepaid card | `DEV1-M` 8, 15 after identity check                     | Blocked, open after identity check           | €100 for companies alone |
|  [05]   | Vultr                 | Email, card with a $0 hold                       | Per-account instance and cost limits, numbers unstated  | Can be blocked, support opens it             | Coupons up to 30 days    |
|  [06]   | Akamai (Linode)       | Email, SMS code, card or PayPal                  | Not published                                           | Restricted on some accounts, ticket opens it | $100 for 60 days         |
|  [07]   | Hostinger             | Account; ID asked of flagged accounts alone      | None documented; API 90 requests a minute               | Open                                         | None                     |

## [05]-[RECOMMENDATION]

DigitalOcean is the first vendor module. It leads every plain-VM signal a team leaves behind (survey, CLI installs, CLI downloads, public code), its use rises 1.5x a year in Terraform downloads, it sells the small-backend plan in 12 regions on four continents, it bills per second, and its API creates and destroys a Droplet with no person, which `ARCHITECTURE.md` section 02.4 needs of a rented machine. Its provider reads `DIGITALOCEAN_TOKEN` (`digitalocean/terraform-provider-digitalocean@v2.109.0:digitalocean/provider.go:55`), and its machine resource `digitalocean_droplet` collides with no other vendor's builder name (`research/declaring-forms.md` section 03.2).

Caveats of that recommendation:
- Price: $24 a month for 2 vCPU and 4 GiB is about five times OVHcloud's VPS and 2.7 times Hostinger's two-year term
- New account: 3 Droplets of at most $48 a month each until $50 is prepaid, which a three-machine backend with a sandbox outgrows on day one
- Mail: ports 25, 465, and 587 are blocked on every Droplet with no way to open them, so the mail category of decision [72] sends through a mail vendor's HTTP API from DigitalOcean machines
- Stopped machines bill in full, so a sandbox's expiry destroys its Droplet rather than stopping it
- Plans: `s-2vcpu-4gb` is absent from the four newest datacenters, where v5 Droplets (`s5-*`) bill IPv4 apart at $0.00 "subject to change" and take no monthly cap
- AI customers are 29% of DigitalOcean's ARR, up 288% in a year, and customers above $1 M a year rose from 11% to 30% of its revenue, while developers at or below $500 a month fell from 40% to 31%

Alternatives, and what each loses:

| [INDEX] | [VENDOR]              | [LOSES]                                                                                                              |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------------------------------------- |
|  [01]   | OVHcloud VPS          | Destroy needs a token mailed to a person, and billing is a monthly rental with no hourly form                        |
|  [02]   | OVHcloud Public Cloud | IPv4 billed apart, a first project that can create nothing until paid, US as a separate account and API              |
|  [03]   | Scaleway              | Every region in Europe, and port 25 shut until an identity check                                                     |
|  [04]   | Vultr                 | Weakest developer signals of the top five, and an hourly price its API and pricing page state differently            |
|  [05]   | Akamai (Linode)       | Absent from the survey with downloads falling, unpublished account limits                                            |
|  [06]   | Hostinger             | Prepaid terms of a month at least, no cancel by API, a Terraform provider whose destroy calls a removed route        |
|  [07]   | AWS EC2               | Disk, IPv4, and IAM as separate parts, a 5 vCPU quota per region on a new account, and the highest price per machine |

Owner's existing Hostinger account changes no order: Hostinger's VPS line serves a person in a panel, and a machine the definition creates and destroys needs hourly or per-second billing and a destroy by API, which Hostinger lacks on 2026-11-25.

## [06]-[CONTRADICTIONS]

Lines of governing documents that name Hetzner as the vendor a consumer imports, which the owner removed on 2026-11-25:
- `docs/SHAPE.md:79`, `83`, `638`, `645`, `659` import `hetzner` and call `hetzner.server`; the DigitalOcean form is `import { digitalocean } from 'zirbana/digitalocean';` and `machine('web', digitalocean.droplet({ size: '<plan>', region: '<region>' }))`, tagged `"digitalocean.droplet"` under decision [197]
- `docs/SHAPE.md:3` lists `hetzner` among sketch modules
- `docs/SHAPE.md:107`, `docs/ARCHITECTURE.md:154`, and `docs/DESIGN.md:1147` cite `HCLOUD_TOKEN` as a provider's variable; DigitalOcean's is `DIGITALOCEAN_TOKEN`
- `docs/ARCHITECTURE.md:204` names `zirbana/hetzner` as a module path
- `docs/STANDARD.md:209`, open row [51], holds Hetzner's locations and plans as data for phase [07]
- `docs/DESIGN.md:1416`, decision [185], states `hetzner.server({ size, region })`, and decisions [140] and [197] use Hetzner as their example

## [07]-[UNVERIFIED]

- Whether the survey omits Akamai, Hostinger, UpCloud, and Contabo by design or by threshold: Stack Overflow's 2026 questionnaire, published with its methodology
- OVHcloud's real users behind its Terraform downloads: none of the public counts separates one pipeline from many teams, and no source settles it
- DigitalOcean's live sizes and regions: `curl -s -H "Authorization: Bearer $DIGITALOCEAN_TOKEN" 'https://api.digitalocean.com/v2/sizes?per_page=200' | jq '.sizes[] | select(.slug == "s-2vcpu-4gb")'`
- Vultr's hourly rate for `vc2-2c-4gb`, $0.027 or $0.03: one instance run for an hour, then `GET /v2/billing/pending-charges`
- Default machine limits of new Vultr and Linode accounts: the Limits page of a new Vultr account, and Linodes created on a new Linode account until the API refuses one
- Whether `terraform destroy` of `hostinger_vps` v0.1.23 fails: a throwaway `KVM 1` monthly machine destroyed through the provider
- Default quota of a new OVHcloud Public Cloud project: `GET /cloud/project/{serviceName}/quota` on a fresh project
