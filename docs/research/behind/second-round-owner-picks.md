I ran the second round on the five picks. None of them stands exactly as drafted. Each keeps the owner's form, where the engine derives the thing and the consumer states nothing, but each has a fault in what it keys on or where its stated form sits. The report below is based on BASE `adeefd3`. The harness refused the report file, so nothing was written to `SCRATCH/agents/second-draft-owner-five/report.md`.

## 1. Verdict

- **Pick 1 (moves):** `fix`. The derived move stands, but the stated form is anchored in the wrong place.
- **Pick 2 (identity):** `fix`. Self-hosted by default stands, but it needs a rule about moves that lose state.
- **Pick 3 (certificates):** `overturn` on where the renewer runs, plus a structure fix on the ACME crate.
- **Pick 4 (image push):** `fix`. Two joins are missing.
- **Pick 5 (timer of `tend`):** `overturn`. The timer is keyed on the wrong fact.

## 2. Faults, ranked by harm

**F1 `decision`, `self-contradiction`, pick 1, `delivery.md:487-490`.** `move(postgres, { method, at })` names a request builder. That cannot say which instance is meant when three PostgreSQL instances move at once (`growth.md` step [03]: `main`, `identity`, `relay`). `at` is a dated act inside a declaration, which SHAPE rule [07] forbids. The row also stays in the definition after the move finishes ("`plan` says it can leave"), so it is a migration file under another name. Replacement text:
> A move's method and moment are never a row of their own. The method is derived per pair (`growth.md` 03.7), and where the derived method cannot carry what the source holds, the engine takes `copy` and `plan` prints the write pause from the measured size; the merge is the consent. A consumer who wants another method states `move: 'copy' | 'replication'` on `instance(<part>, <name>, {...})`, the row that already overrides a derived instance and declares only the fields it decides. A consumer who wants another moment states `window` on the environment, one weekly UTC range that holds every step that pauses writes: a move's cutover, a `major` upgrade, a restart a setting needs. Copy and verification run at `apply`, and the cutover runs in the next window.

This deletes `moves`, `move`, `at` and the leftover row. One field then serves majors and moves, as "one choice, stated once" asks.

**F2 `fault`, `missing-join`, pick 1, moves to a vendor.** Neon's subscription opens the connection to the source. Its docs say "The source must accept connections from Neon through its network and firewall settings" and that Neon uses "3 to 6 IP addresses per region" (neon.com, `logical-replication-postgres-to-neon` and `logical-replication-neon`). A self-hosted source sits behind the tailnet (SHAPE:331), so the derived move to `neon.postgres()` fails at step 1. Change: for the life of the move, the engine opens port 5432 at the machine vendor's firewall to the NAT addresses of the target's region. TLS runs on a certificate the engine orders, which joins F4, and the port closes at cutover. `plan` prints each of these steps.

**F3 `fault`, `self-contradiction`, pick 1.** The documents disagree on a PostgreSQL move from one machine to another:
- `growth.md` 03.7 row [01] uses physical streaming.
- `delivery.md:478` says logical replication.
- `method: 'replication'` does not say which of the two it means.

Change: the closed set becomes `physical`, `logical` and `copy`.

**F4 `overturn`, `omitted-caveat`, pick 3, gap 04.12 [06].** "At the proxy" means each Traefik instance orders its own certificate.
- Let's Encrypt allows 5 certificates per exact set of names every 7 days, counting every order from any account (letsencrypt.org/docs/rate-limits, updated 2026-08-05). A sixth proxy, or a machine replaced within the same week, gets no certificate.
- Two of the three costs the gap weighs are about who can read a credential (the DNS token or the bucket's write key on a machine). The project rules say that is never raised, so those two costs do not count.
- The cost that stands is against the CI renewer. GitHub can delay scheduled runs, drops some under heavy load, and disables them after 60 days with no activity in a public repository (docs.github.com).

Replacement text:
> The engine orders each route name once by DNS-01, at the `apply` that adds the route, and holds the certificate in the store. Renewal is a step of `tend`'s system timer on the environment's machines (decision [488]): it takes the environment unit's lock in the store, renews inside ARI's window, and writes the certificate to every proxy, as a file under `'machine'` and as a Secret under `'cluster'`. No cert-manager is involved, so growth to a cluster moves nothing. ARI renewals are "exempt from all rate limits".

**F5 `structure`, pick 3, `phase-07-plan.md:99,149`.** "No ACME crate passes" comes down to three rows of the dependency graph. I ran a scratch crate with `instant-acme` 0.8.5 (`default-features = false`, `aws-lc-rs`):
- `time` arrives only through `rcgen` and `yasna`.
- `untrusted` 0.7.1 arrives through `aws-lc-rs`'s default features.
- `base64` 0.22 sits beside 0.23, which comes through `pem`.

Upstream `main` (0.9.0) already uses `base64 = "0.23"`, but it still turns on `rcgen/aws_lc_rs` with no `?`, so `rcgen` stays forced. Change in `deny.toml`, instead of a helper program:
- `{ crate = "time", wrappers = ["rcgen", "yasna"], reason = "rcgen's validity dates; jiff holds time in every crate of ours" }`, written the way the bollard row is.
- A `skip` row for `untrusted@0.7`.

Two config rows remove the cause, where a helper program would add an image, a runtime and output parsing.

**F6 `decision`, `missing-join`, pick 2.** "No decision of its own" fails, because identity is the one category whose change of form loses state.
- Zitadel's migration between self-hosted and Cloud leaves out passkeys, global identity providers, app and machine keys, and its event history (`behind/second-round-integrations.md` F1).
- Zitadel Cloud's free plan lists no custom domain, which is a Pro feature at $100 a month (zitadel.com/pricing). On the free plan, passkeys bind to the vendor's host, and moving to a custom domain later orphans them.

Rule text, which also serves pick 1 and leaves pick 2 needing no row of its own:
> A derived move whose method cannot carry every record the source holds is refused, naming each kind it loses. It runs only where `instance(<part>, <name>, { move: 'import' })` states the loss. `hosting: 'vendor'` on an environment does not move a directory that has users.

Self-hosted by default then stands for a reason the pick does not give: it never needs a lossy move as the company grows, because the directory's store moves whole as PostgreSQL rows. The owner should hear its cost: about 420 MiB, 58% of day one's idle memory. That means a CPX22 at €16.99 where a CPX12 at €9.99 would otherwise do (`shape-whole.md` 04.3).

**F7 `fault`, `missing-join`, pick 4.** A push from the release workflow still ends up private.
- A new package is private by default.
- A package linked to a repository takes its access but not its visibility.
- Making it public is a "Danger Zone" step in the web interface. The REST packages endpoints only list, get, delete and restore, and none of them sets visibility.

So the first public image is an owner console step whatever the timing. Since GitHub's billing page says "Container image storage and bandwidth for the Container registry is currently free", the better form is:
1. Push the index privately now.
2. Trials and machines pull the pinned digest, instead of building it locally in 21.5 to 96 s.
3. At the first release the owner changes visibility once, and that change is listed as a console step.

Everything stays reversible until that step.

**F8 `fault`, `missing-join`, pick 4.** The pin's digest is committed before the release builds the image. The release must therefore push those exact bytes: it either copies the index the pin names, or rebuilds and fails when the digest differs. Reproducing the digest depends on dated package archives (`image-distribution.md` 02 row [09]). Caveats for the owner:
- A keyless signature writes the repository URL, the workflow path and `repository_visibility` into Rekor and the certificate transparency log permanently, and decision [36] keeps the repository private.
- The engine trusts its digest pin, not the signature, so signing helps only readers outside the engine.

**F9 `overturn`, `naive-scope`, pick 5.** Keying on "the user's own home" treats two homes two ways and breaks the lifetime promise under the second.
- An `expiring` container or sandbox made under another home outlives its command, and nothing removes it. On a Mac the same goes for that home's whole Lima guest, since decision [205] puts the guest inside the engine folder.
- The account home on Linux with no user manager has the same gap. There the deepen loads no timer, and the pick lets only other homes sweep as they run.

Replacement text:
> Each engine folder gets its own timer, `zirbana.tend.<first 12 hex of the folder's hash>`, loaded wherever a supervisor of its scope runs. A run that finds its folder gone boots out its own job. Where no supervisor runs, every command sweeps its folder before it acts.

The rule keys on a fact the engine reads, whether a supervisor is present, and closes open row [195] a and b with no special case.

## 3. Trials

- **Scratch crate `zirbana-trial-acme`:** resolved only, nothing built. `time` 0.3.55 comes through `rcgen` 0.14.10 and `yasna` 0.6.0, `untrusted` 0.7.1 through `aws-lc-rs` 1.19.0, and `base64` 0.22.1 sits beside 0.23.1 through `pem` 4.0.0. BASE's lock holds `untrusted` 0.9.0 alone. The crate is at `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/second-draft-owner-five/acme`.
- **Vendor pages read today:** Neon's publisher access, Let's Encrypt's rate limits and ARI exemption, GitHub's schedule notes, Packages billing, package visibility and the REST packages endpoints, and Zitadel's pricing.

What stands after this round:
- Moves are derived, with no migration file.
- Identity is self-hosted by default.
- The engine orders each certificate once by DNS-01.
- Nothing goes public before the release.
- The consumer takes no step for the `tend` timer.

## 4. Ending

- **What changed:** no project file was edited. The new texts above amend `delivery.md` 05.10, `growth.md` 03.7, `shape-whole.md` [new-5], gap 04.12 [06], gap [04.1][20], the draft of [488], and `deny.toml`. A dated `moves` row was tried as the stated form and refused under F1. Traefik's own ACME was refused under F4 because of the duplicate-certificate limit.
- **Breaks:** none, since `draft` mode runs none.
- **Decisions amended:** BRIEF 05:127 and section 08 rows [03], [04], [13] and [18] drop "stated move" for F1's text. Decisions [488] and [251] take F9's text. Open row [195] a and b close under F9.
- **Spec lines in conflict:** SHAPE:336 refuses any move that is not stated, which contradicts pick 1. `shape-whole.md` 09 row [19] refuses a `moves` row, which contradicts `delivery.md` 05.10.
- **Unverified:** that `cargo deny check` passes over the workspace with F5's two rows. Settle it with `check.sh <name> -p zirbana-drivers` after adding `instant-acme`. Also unverified: that a launchd job can boot itself out from inside its own run. One `launchctl bootout gui/$UID/<label>` inside a trial job settles it.
