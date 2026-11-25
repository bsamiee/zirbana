BASE: adeefd3. This is the second round on `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/second-draft-vendor/pick.md` (draft, adversary). I made no vendor account, sent no write to any vendor, and spent $0. The harness refused the file write, so `report.md` does not exist and this message is the whole report. Raw search answers are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/second-draft-vendor/raw/`.

## Verdict

The verdict is `overturn` on the first vendor and `fix` on the rest. DigitalOcean fails both halves of the purpose. It is not the vendor a new company most likely rents from, and it cannot try everything the product drives. AWS EC2 holds as the first vendor module. Hostinger as an owned machine stands with F5 and F6 added, and R2 as the store stands on trial [04].

## Faults, ranked by harm

**F1 `owner`, `naive-scope`** (pick line 6; `machine-vendors-mechanism.md` 09): DigitalOcean is the wrong first vendor, and AWS replaces it.
- **Use:**
  - The Stack Overflow survey of 2026 (n = 10,889) puts AWS at 41.8%, Azure at 25.1%, Google Cloud at 24.5% and DigitalOcean at 9.6%.
  - The ten companies of `coverage.md` 01 name AWS products in four of them (Aurora, DynamoDB, eksctl, "AWS with hosted PostgreSQL"). Google Cloud appears in three, Vultr in one and DigitalOcean in none.
- **Architecture:** DigitalOcean sells no arm64 machine.
  - DESIGN:927 builds architecture-specific stages on "this computer's [daemon] when it matches".
  - A Mac's guest is arm64 (decision [207]), so on DigitalOcean that branch is never tried for a rented machine.
  - AWS offers both arm64 (Graviton `t4g`) and amd64 (`t3a`), so both branches get tried.
- **Lock:** AWS documents `If-None-Match: *` on `PutObject`, so one AWS account can do everything the trial needs. DigitalOcean's Spaces `PutObject` row still lists neither header.
- **Cost:**
  - DigitalOcean now gives $5 of credit for 90 days (docs `platform/billing/signup-credit`). Its $200 offer ended in July 2026.
  - AWS gives $100 at sign-up on either plan, up to $200 in all, and its Paid plan never closes (aws.amazon.com/free).
  - A trial costs cents at either vendor.
- **What AWS costs the owner:**
  - Sign-up by root email, phone and card, with no Google sign-in
  - An IAM user and access key
  - A default quota of 5 vCPU, so two `t4g.nano` at once (docs `ec2-instance-quotas`)
  - $0.005 an hour for each IPv4 address
  - 16 KB of user data
  - A login as `admin` with sudo, which is already the owned machine's path in gap 04.4 [02]
- **What DigitalOcean costs the owner:** Google sign-in, a $1 card hold and a token. Tier 1 caps an account at 3 Droplets and blocks SMTP.
- **Change:** phase-07 S4 becomes `crates/providers/src/aws.rs` with `hashicorp/aws` v6.74.0. The S4 live case runs on `t4g.nano` with Debian 13 from SSM `/aws/service/debian/release/13/latest`.

**F2 `fault`, `coupling`** (ARCH:108; phase-07 04.4 [03], 04.3 [08]): a change to first-boot data replaces the machine and its data.
- `digitalocean@v2.109.0:digitalocean/droplet/resource_droplet.go:232-250` sets `ForceNew: true` on both `ssh_keys` and `user_data`.
- The engine's cloud-init holds the access key, the host key and `packages: [sudo]`. A key rotation, or any engine release that changes those bytes, would destroy every machine along with its PostgreSQL volume.
- Other vendors react differently: AWS restarts the instance, OVHcloud wipes the disk, and Vultr ignores the change.
- New ARCH:108 text: "Cloud-init on a rented machine installs the access key and host key at its first boot alone: every vendor resource holds its first-boot fields under `ignore_changes`, as decision [189] holds GitHub's merge flags, and a later key is a marked file of the baseline". This one rule makes all five vendors behave alike.

**F3 `naive-scope`** (head of the mechanism file): the file's rule for picking vendors contradicts itself.
- It says "most use", yet it reads Vultr (1.6%) and Akamai (not in the survey). It skips Azure (25.1%), Google Cloud (24.5%) and Oracle (2.8%) without a reason.
- The owner already holds Google Cloud project `rasm-release` with workload identity for GitHub (`~/Developer/Rasm/infra/repository-stack.ts:92-109`). CI could reach it with no stored key.
- Google's Debian 13 images run Google's own guest environment, not cloud-init, so Google would be a second first-boot form.
- **Change:** read Azure and Google Cloud into sections 01 to 08 before the S4 decision is written.

**F4 `omitted-caveat`** (mechanism 09): the line "an account that closes after 6 months on its Free plan" leaves out the Paid plan, which keeps the credits and never closes.

**F5 `missing-join`** (pick line 7): the pick names no target for the owned-machine trial.
- Trial [21] needs one owned machine, and neither held VPS can serve. Rasm converges both every day, with OpenSSH masked and port 22 closed (owned-infrastructure 03 [04], 06 [01]-[02]).
- The cheapest target is a second machine at the first vendor, made with its own CLI outside the engine. It is declared as `ssh({ host, user: 'admin' })` and deleted afterwards, for cents.
- A Hostinger KVM 1 costs $9.99. Hostinger refunds it only from hPanel within 30 days, and only once per 180 days across every VPS.

**F6 `omitted-caveat`** (pick line 7): Hostinger as an owned machine carries two costs the pick leaves out.
- **Repeated fact:** `host: '<address>'` repeats a fact Hostinger's API already holds (`vm list` `ipv4`), against SHAPE rule [03]. Each added machine is also a purchase plus a typed address.
- **No date:** "until its provider can delete" has no end date.
  - Provider `main` at `000542db4c` (2026-11-13) still deletes through the removed route (`client.go:87-90`).
  - Issue #45 is still open.
  - The maintainers merged four fixes in November (#47–#50), so an upstream patch could land. Even fixed, a delete would only turn off auto-renewal. The machine would keep running and billing to the end of its term, unlike the shared shape.

**F7 `omitted-caveat`:** growth hits new-account limits at both vendors.
- At DigitalOcean, the S18 pair plus an owned stand-in fills Tier 1's three Droplets.
- At AWS, the same three machines need 6 vCPU, one more than the default quota. They wait on EC2 raising it.

## Trace

**Worked company:** the ledger company (`coverage.md` 01.4) on DigitalOcean rotates its deploy key after an engineer leaves. Without F2's fix, `apply` replaces its database machine. With the fix, the key is a baseline file and nothing is replaced.

**Company that breaks the pick's assumption:** a team on Macs that wants Graviton prices finds no arm64 at DigitalOcean. Every architecture-specific stage then builds on the target machine.

## Trials and reads

- **Hostinger provider:** v0.1.23 (2026-09-07) is still the newest release. Issue #45, opened 2026-10-22, is open and confirms both 404s, and `main` still calls `DELETE /api/billing/v1/subscriptions`.
- **DigitalOcean provider:** v2.109.0 (2026-11-20) is the newest and sets `ForceNew` on `ssh_keys`, `user_data` and `vpc_uuid`.
- **DigitalOcean billing:** per second since 2026-01-01, with a minimum of 60 s or $0.01.
- **Owner's accounts:**
  - 1Password holds no AWS, DigitalOcean, Vultr, Akamai or OVHcloud item.
  - `gcloud` has no active login.
- **Search:** Tavily refused every call (pay-as-you-go limit), so I used Exa.

## What stands

- R2 as the store, on trial [04]'s run
- Hostinger as `ssh()` until its provider can delete
- Tables 02 to 08 of the mechanism file as read

## What changed and why

I edited no repository file, and the amended text is in F1 and F2. I tried two alternatives and refused both:
- **A Hostinger module through its API:** ARCH:155 drives vendors through OpenTofu alone.
- **Keeping DigitalOcean for its simplicity:** a shape proven only on the simplest vendor hides what AWS needs until a second vendor arrives. That means a security group, an SSM image lookup, a login other than root and paid IPv4.

There were no breaks, since this was a draft round.

## Decisions and open rows

- **ARCH:108:** changes as F2 states, which closes contradiction 10 [01] of the mechanism file.
- **ARCH:154:** `HCLOUD_TOKEN` becomes `AWS_ACCESS_KEY_ID` with `AWS_SECRET_ACCESS_KEY`.
- **Phase-07 gaps:** 04.4 [01] and [07] and 04.6 [07] name AWS's image, its quota read and `aws_security_group`.
- **Open row [51]:** moves to AWS instance types per region.

## Unverified

- Unverified: whether `rasm-release` has a billing account, settled by `gcloud auth login` then `gcloud billing projects describe rasm-release`
- Unverified: whether cloud-init `ssh_keys` writes an Ed25519 host key on Debian 13's AMI, settled by one `t4g.nano` and `ssh-keyscan -t ed25519`
- Unverified: whether the owner's Microsoft business tenant holds an Azure subscription, settled by `az account list` after login
