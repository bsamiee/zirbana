# Vendor and release facts, read 2026-11-24 (local) / 2026-11-25 UTC

Raw responses sit beside this file under `raw/`.

## Q1 Backblaze B2 conditional writes

1. B2's S3 `PutObject` reference documents no `If-None-Match` or `If-Match` header today. The only `x-amz-*` headers on the page are acl, expected-bucket-owner, object-lock (legal-hold, mode, retain-until-date), server-side-encryption (+ customer algorithm/key), and the response's request-id and version-id. The page holds zero matches for `if-none-match|if-match|conditional`. Source: https://www.backblaze.com/apidocs/s3-put-object, fetched fresh by Exa (`maxAgeHours: 0`) and by `curl` on 2026-11-25 UTC (`raw/b2put.html`, `raw/b2docs.json`).
2. Backblaze's "Unsupported Features" list for the S3-compatible API names ACLs, IAM Roles, Object Tagging, Website Configuration, and browser POST uploads. It does not mention conditional writes in either direction. Source: https://www.backblaze.com/docs/cloud-storage-s3-compatible-api, fetched 2026-11-25 UTC.
3. Native `b2_upload_file` takes these headers and no others: Authorization, Content-Length, Content-Type, X-Bz-File-Name, X-Bz-Content-Sha1, X-Bz-Info-* (src_last_modified_millis and the b2-content-*/expires/cache-control ones), X-Bz-Custom-Upload-Timestamp, X-Bz-File-Legal-Hold, X-Bz-File-Retention-Mode, X-Bz-File-Retention-Retain-Until-Timestamp, and X-Bz-Server-Side-Encryption(-Customer-*). None is a conditional create. Source: https://www.backblaze.com/apidocs/b2-upload-file, fetched 2026-11-25 UTC.
4. A third-party report dated 2026-11-21 says B2 still answers `If-None-Match` on PutObject with `501 A header you provided implies functionality that is not implemented`. With `aws s3api put-object --if-none-match '*'` on an existing key, the connection closed and no 412 came back. Source: https://nateshoffner.com/blog/2026/11/backblaze-b2-for-elasticsearch-snapshots (2026-11-21).
5. A third-party capability table (undated, read 2026-11-25) lists "Backblaze B2: No (it drops the connection on a conditional `PUT`)". Source: https://deltaglider.com/docs/how-to/backend-capability-validation/.
6. Backblaze's help-center release notes are frozen at 2016 entries (page byline "Andy January 26, 2023"). Backblaze-domain searches for conditional writes or If-None-Match returned no announcement. Searched with Exa on `backblaze.com` for "release notes conditional writes If-None-Match If-Match", and openly for "Backblaze B2 now supports conditional writes" since 2025-09-01. Source: https://help.backblaze.com/hc/en-us/articles/224857667-B2-Release-Notes, `raw/b2rn.json`, `raw/b2news.json`. Tavily was out of quota (`{"error":"This request exceeds the pay-as-you-go limit..."}`), so it was not searched.

## Q2 Hetzner Object Storage conditional PUT

7. Hetzner's "supported actions" page is unchanged. Its header reads "Last change on 2024-09-23 • Created on 2024-09-23 • ID: ST-010B8", and it lists "Conditional PUT/DELETE operations on versioned Buckets" as a limitation, with nothing on unversioned buckets. Source: https://docs.hetzner.com/storage/object-storage/supported-actions/, fetched fresh 2026-11-25 UTC. Exa could not crawl `docs.hetzner.com/storage/object-storage/changelog/` (`CRAWL_NOT_FOUND`).
8. A third-party commit measured these results against a live Hetzner bucket (it does not say whether the bucket was versioned). It names the date 2026-08-07 in its code comment:
   - `PUT If-None-Match: *` on an absent key returned OK
   - `PUT If-None-Match: *` on an existing key returned 412
   - `PUT If-Match: "<correct etag>"` (quoted) returned 412, which is wrong
   - `PUT If-Match: <correct etag>` (unquoted) returned OK
   - Unquoted wrong etag returned 412
   - `DELETE If-Match: "<etag>"` returned OK

   Source: https://amadan.net/carlos/platform/commit/6a52ae09c2be7ade8a76e4cae5ce24ac938e8ab0.
9. A third party states that Ceph RGW, which Hetzner runs, compares a PUT's `If-Match` against the unquoted ETag, and that "Hetzner also ignores `If-Match` on `DELETE`: a `DELETE` with a wrong ETag deletes the object." Undated, read 2026-11-25. Source: https://deltaglider.com/docs/how-to/backend-capability-validation/. This and row 8 are third-party claims, not Hetzner's.

## Q3 Cloudflare R2 DeleteObject If-Match

10. R2's S3 compatibility table still lists no conditional header for `DeleteObject`, neither ✅ nor ❌. Its only entries are ❌ x-amz-mfa, ❌ x-amz-bypass-governance-retention, ❌ x-amz-request-payer, and ❌ x-amz-expected-bucket-owner. `PutObject`, `CreateMultipartUpload`, and `CompleteMultipartUpload` list ✅ If-Match and ✅ If-None-Match. Source: https://developers.cloudflare.com/r2/api/s3/api/index.md lines 143-158, fetched 2026-11-25 05:57 UTC (`raw/r2api.md`).
11. The page's last source commit is `cloudflare/cloudflare-docs@cd05cef` of 2026-11-10, "[R2] Document Conditional Multipart Uploads (#34860)". Command: `gh api "repos/cloudflare/cloudflare-docs/commits?path=src/content/docs/r2/api/s3/api.mdx&per_page=1"`.

## Q4 Hetzner Cloud server types and Debian 13

12. On the Cost-Optimized page, all eight rows (CX23, CX33, CX43, CX53, CAX11, CAX21, CAX31, CAX41) carry a server-rendered label `<div class="... product-highlight-label-NotAvailable">not available</div>`. The page also says "the number of available servers is limited". Source: https://www.hetzner.com/cloud/cost-optimized/, `curl` 2026-11-25 UTC (`raw/hz-cost-optimized.html`).
13. No CPX or CCX row carries that label. Regular Performance has create links for cpx02, cpx11, cpx12, cpx21, cpx22, cpx31, cpx32, cpx41, cpx42, cpx51, cpx52, and cpx62. General Purpose has ccx13, ccx23, ccx33, ccx43, ccx53, and ccx63. Each row's create button has a hidden tooltip, "This product is currently unavailable. Please check back later.", but the label appears only on CX/CAX. Sources: https://www.hetzner.com/cloud/regular-performance/ and https://www.hetzner.com/cloud/general-purpose/, same fetch (`raw/hz-*.html`, label counted with `rg -c 'not available'`, which found 0 on both pages).
14. Hetzner's own status incident "Limited availability of cloud instances" is open: status Identified, affecting Cloud Server, started 2026-06-26 06:00 UTC. It says "we are currently required to restrict the creation of new cloud servers for both new customers and some of our existing customers. The selection of affected existing customers is made at random." Source: https://status.hetzner.com/incident/0a75c7ae-3377-41dc-aabe-601063724d24, fetched fresh 2026-11-25. Whether one given account can order a type needs that account's API (`/server_types`, `/datacenters`). No Hetzner token was on this machine (no `hcloud` CLI, no 1Password item matching hetzner/hcloud), so this stays unresolved per account.
15. Third parties dated 2026-10-15, 2026-11-04, and 2026-11-10 report all eight CX/CAX plans marked "not available". Sources: https://hostmath.dev/guides/hetzner-cx-cax-unavailable-what-to-buy, https://www.rakibulinux.com/blogs/hetzner-cx-unavailable-vps-alternatives, https://hetscale.com/blog/hetzner-resource-unavailable.
16. Hetzner's image name for Debian 13 is `debian-13`. Sources:
   - `hetznercloud/terraform-provider-hcloud@v1.70.2:docs/guides/multiple-projects.md:42-43` (`server_type = "cpx22"`, `image = "debian-13"`)
   - `hetznercloud/terraform-provider-hcloud@v1.70.2:internal/image/model_test.go:19`
   - `hetznercloud/packer-plugin-hcloud@main:builder/hcloud/builder_acc_test.go:52-53` (`cpx12`, `debian-13`)

## Q5 Newest releases

Command: one GraphQL query over the 19 repositories (`latestRelease` plus the last 5 releases), run 2026-11-25 UTC. Output is in `raw/releases.json`.

17. moby/moby: docker-v29.10.1, 2026-11-24 (docker-v29.10.0 2026-11-16; api/v1.57.0 2026-11-13)
18. moby/buildkit: v0.35.1, 2026-11-19 (v0.35.0 2026-11-11; dockerfile/1.29.0 2026-11-11)
19. docker/buildx: v0.39.1, 2026-11-19 (v0.39.0 2026-11-11)
20. traefik/traefik: v3.8.0, 2026-11-23 (v3.7.20 and v2.11.64 the same day)
21. coredns/coredns: v1.15.0, 2026-10-21
22. distribution/distribution: v3.1.2, 2026-09-24
23. opentofu/opentofu: v1.13.10, 2026-11-23
24. lima-vm/lima: v2.3.0, 2026-11-06
25. pgplex/pgschema: latest stable v1.15.0, 2026-11-22. v2.0.0 was published the same day as a prerelease, and its tag points at `1b7eaf2`, which is main's head ("chore: upgrade from 1.15.0 to 2.0.0 (#714)", 2026-11-22T16:28Z). No commit after 1b7eaf2 exists. The version map still stops at 18 on main, v2.0.0, and v1.15.0: `pgplex/pgschema@v2.0.0:internal/postgres/embedded.go:447-463` reads "Supported versions: 14, 15, 16, 17, 18" and returns `unsupported PostgreSQL version %d (supported: 14-18)`. The last commit to that file is `c3a65ce` of 2026-11-22. go.mod pins `github.com/fergusstrange/embedded-postgres v1.34.0`. No PR or issue in pgschema mentions PostgreSQL 19 (`gh search prs/issues --repo pgplex/pgschema 'PostgreSQL 19'`).
26. pgbackrest/pgbackrest: release/2.60.1, 2026-11-16
27. tailscale/tailscale: v1.104.7, 2026-11-12
28. tailscale/terraform-provider-tailscale: v0.30.0, 2026-11-13
29. hetznercloud/terraform-provider-hcloud: v1.70.2, 2026-10-26
30. cloudflare/terraform-provider-cloudflare: v5.29.0, 2026-11-11 (v4.52.10 and v3.35.1 are maintenance releases of 2026-10-22)
31. cloudflare/cloudflared: 2026.11.2, 2026-11-23
32. open-telemetry/opentelemetry-collector-releases: v0.166.0, 2026-11-24
33. VictoriaMetrics/VictoriaMetrics: v1.157.0, 2026-11-23
34. VictoriaMetrics/VictoriaLogs: v1.54.0, 2026-11-13 (v1.52.2 the same day)
35. VictoriaMetrics/VictoriaTraces: v0.13.0, 2026-11-05
36. docker/buildx native gRPC on the docker socket is still unmerged. #3369 "Add support for native grpc on the docker socket" and #3780 "driver: support native grpc on the docker socket" are both `state=open merged=false`, last updated 2026-09-30T11:34Z. Command: `gh api repos/docker/buildx/pulls/{3369,3780}`.

## Q6 Traefik v3.8 file provider, write-then-rename (trial run)

37. Image: `traefik:v3.8.0` was already local at `sha256:00c9734983e74ae35a1fc18eaee9e9da13f3dde95c4e45b3b8c3b60e0dbd2d17`, the same index digest as `docker.io/library/traefik:v3.8.0`. `ghcr.io/traefik/traefik:v3.8.0` exists at a different index digest, `sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098`. Quay answered 401, and `docker.io/traefik/traefik` does not exist. Because no copy sits at the same digest, the local Docker Hub image ran. `traefik version` printed "Version: 3.8.0, Codename: salers". Images pulled: none. Images removed: none.
38. Colima on this Mac does not share `/private/tmp` into its VM, so a bind mount of a FOLDER path made an empty directory on the VM's own ext4 disk. Inside the container, `mount` shows `/dev/root on /dynamic type ext4`. Files written on the macOS host never reached the container (nothing listed, no router). The trial therefore wrote the files from inside the container (`docker exec`), which is the Linux inotify path a Linux host takes.
39. Writing `a.yml.tmp` in `/dynamic` produced no router. The debug log reads `file.go:425 > Skipping file, unsupported extension filename=a.yml.tmp`.
40. Renaming `a.yml.tmp` to `a.yml` produced `/api/http/routers` → `[{"name":"first@file","rule":"Host(`first.test`)"}]` within 3 s. The log records "Configuration received ... routers":{"first":...}".
41. Writing a new `a.yml.tmp` (router `second`) and renaming it over the existing `a.yml` produced `[{"name":"second@file","rule":"Host(`second.test`)"}]`, and `first@file` was gone, within 3 s.
42. Source of this behavior: on every fsnotify event in directory mode, the watcher reloads the whole directory (`traefik/traefik@v3.8.0:pkg/provider/file/file.go:191-206`). Only `.toml`, `.yaml`, and `.yml` files load (`file.go:517-518`), and other extensions are skipped with the log line of row 39 (`file.go:425`). The full log is in `raw/traefik-log.txt`.
43. Cleanup:
   - `docker rm -f zirbana-trial-plan07r-traefik` succeeded, and `docker ps -a --filter name=zirbana-trial-plan07r` counts 0
   - The VM-side directory Docker created, `/private/tmp/claude-501/.../scratchpad/agents/plan-07-refresh` inside the Colima VM, was removed with `colima ssh -- sudo rm -r`. `/private/tmp` and another agent's `design-whole-3` folder existed in the VM before this run and were left alone
   - No prune ran, and Colima config, ~/.lima, ~/.ssh, Docker settings, and launchd were not touched

## Q7 git daemon on GitHub's ubuntu-24.04 runner

44. The ubuntu-24.04 image (Image Version 20261116.376.1, readme commit `998568e` of 2026-11-20) ships Git 2.56.1. Source: `actions/runner-images@main:images/ubuntu/Ubuntu2404-Readme.md:10,79`.
45. The image installs `git` from `ppa:git-core/ppa` with `apt-get install git`, then removes the PPA. It does not install `git-daemon-run`. Source: `actions/runner-images@main:images/ubuntu/scripts/build/install-git.sh:11,26,34,51` (last change `b7d9397`, 2026-10-12).
46. The PPA's noble amd64 `git` package, version `1:2.56.1-0ppa1~ubuntu24.04.1`, contains `./usr/lib/git-core/git-daemon` and `./usr/lib/git-core/git-http-backend`. Command: I downloaded `pool/main/g/git/git_2.56.1-0ppa1~ubuntu24.04.1_amd64.deb` from `ppa.launchpadcontent.net/git-core/ppa/ubuntu` and listed its `data.tar.zst`, and the last lines printed were these two paths. Ubuntu's own noble `git` (1:2.43.0-1ubuntu7.4) lists the same binary (https://packages.ubuntu.com/noble/amd64/git/filelist). `git-daemon-run` is a separate runit service package. So `git daemon` is present on the runner through the core `git` package, and no service runs it.
