# [DECISIONS_TO_WRITE]

Text that returned agents drafted for `DESIGN.md` section 16 on 2026-11-24 while another agent held that file. The directing session numbers each row after the last decision and removes it from this file.

Each section was written on 2026-11-24: images as decisions [506] to [510] with [483] amended, the resolver as [511] and [512] with [172], [176], and [255] amended, Docker as [513] with [204], [214], [218], [221], [223], [248], [400], and [435] amended, and daemons as [514] with [228], [234], [235], [239], [384], [405], [430], and [431] amended.

Left for the shapes' rebuild:
- Vendor instances that state `keep` values equal to the defaults pass, since `Instance.keep` cannot tell stated from left out

## [05]-[PINS]

From the measurement of Docker Hub's pull limit on 2026-11-24, with its facts in `~/Developer/mazan-group/suppliers/docker-hub.md` section 07, numbered after the rows the Lima trial writes:

- A catalog pin names a registry other than Docker Hub where the member's own project publishes the same index digest (GHCR, then Quay, then ECR Public), and Docker Hub only where none does; a bump reads the digest from both and refuses a pin where they differ. Reason: a consumer's machine pulls with no login, and Docker Hub allows an address 100 an hour while GHCR and Quay publish no limit; on 2026-11-24 the rustfs, seaweedfs, valkey, and curl pins sat at those digests on `ghcr.io/rustfs/rustfs`, `ghcr.io/chrislusf/seaweedfs`, `ghcr.io/valkey-io/valkey`, and `quay.io/curl/curl` (`regctl image digest`, run), and `postgres:19` exists elsewhere only on `public.ecr.aws` and `mirror.gcr.io`
- The engine's own pulls carry no credentials: a pull through the Engine API counts against the daemon's address, 100 an hour, where a full run of the live cases pulls about 6 with every image held and about 16 with none, and a pull by digest of a held image counts nothing
- Docker Hub's window, measured: an exhausted anonymous address read 0 until 21 minutes after the 429 and 100 again at 31, so the window is about an hour, which settles the unverified row of `research/image-distribution.md` section 08
- A quiet `/build` with no session fails with `no active sessions` where its base image is not held, so the base is pulled first: for slice S1 of the plan

## [06]-[SHAPES]

From the rebuild of `types`, `document`, and `providers`, with its tests in `tests/src/document.rs`, `local.rs`, `apps.rs`, `environments.rs`, and `vendors.rs`:

- `DESIGN.md` section 08.3 row [09] and decision [236]: a log limit is `logs: { maxSize }`, and `max` is refused as an unknown field
- Amend decision [386]: a resolved container or daemon is the document's type with each field the resolver decides as its type parameter: `keep` as `Keep<Start, Restart>`, a daemon's `scope`, and the machine each lands on
- A request `bucket` is written `{ "bucket": { ... } }` in a document, as `postgres` is under decision [101], since it takes fields under decision [464], and a document that writes the word alone is refused
- An account's five slots decode as serde's derived externally tagged enums, so a form refused in a slot is refused at the form's own path (`capacity.ssh`), one segment past the slot
- A duplicate names at least one other subject, held as a nonempty set
- A daemon's unqualified program that differs from its uploaded file's name is refused at checking, with the program and `binary` named (decision [383])
- An entry repeated within one instance's `serves` is refused once
