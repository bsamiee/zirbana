Read the file `/Users/bardiasamiee/Developer/zirbana/.claude/briefs/research.md` and follow it exactly, in the repository `/Users/bardiasamiee/Developer/zirbana`, at `HEAD` (run `git log --oneline -1`). The session that sent you here names one topic and the one file you own. This file states what every topic of this round shares.

## The purpose, in the owner's words of 2026-11-24

"these kind of things are all the goals we have to build the unified builder/sdk for all things disparate/backend/infrastructure/etc for new companies, on the newest/modern tooling, capability". "an entire backend/infrastructure/full thing of a new company, being made root up, if they have this should be so clean, extendable, and simple, solving the headache we had ourself in the past too. Easily growing/adding machines, stores, cluster vs not none of that should matter, we handle all the logic/etc in our engine/product". "instead of dozens of sources, mixed files configs/per supplier/source headaches". "all of this we get done so that no yaml/yml file junk is needed in consumers they have a clean experience".

And the instruction for this round: "understand the goals/intentions i have - and do the investigation/research and build on that with agents, don't take a first answer as definitive, or first round, but just ensuring we don't accept a naive solution - you can answer most if not all [open] things, if they are objective, if you understand the use scenario/ambition/intent + reimagining that shape doc we have - but imagine building a new company with no money, but you need everything, what we could make that look like with zirbana without a naive scope limitations, but cross integrating services/configs/etc the different things, providers/etc - and that should be able to handle all questions".

Earlier the same day the owner refused "a lazy optional or dual paradigm" and asked for "something that isn't naive and coupling in the wrong place(s)".

## What that makes of your task

- The reader of your file is the session that writes this product's decisions. Return one form per question, the proper one, with the facts and runs that select it. An option handed back is a failure unless only the owner's money or accounts can choose it, and then it comes with each option's cost
- The company you design for has no money and needs everything: three people, one cheap machine or none yet, free tiers where a vendor has one. State what your topic costs that company in dollars a month, in memory on one small machine (measured by a run here, not quoted), and in things it must sign up for. Then the same company at fifty people and several machines, a cluster, a second region, or a vendor's hosted form: what changes in its definition must be environment rows alone, with no app row, app code, or test changed (`docs/BRIEF.md` decision [70])
- Everything of your topic is declared in the one definition, in the form `docs/SHAPE.md` gives every declaration (a request under `needs`, a field, a row of an environment), and the engine holds the rest. No consumer writes YAML, JSON, a console setting, or glue code between two services. Where two things of a backend must agree (a mail domain and its DNS records, a webhook and the queue it fills, an identity provider and the app that trusts it, a collector and every app's exporter, a certificate and a route), the engine makes them agree from one statement: name each such join in your topic and what states it
- Nothing of today's design is assumed right. `docs/SHAPE.md`, `docs/DESIGN.md`, and landed code may be reshaped where a better form is found: say what changes, by line, and what it costs. Nothing is replaced for novelty: a form that stands is said to stand, with the fact
- Newest only: each tool, standard, and service at its newest release on the day you read it, a prerelease included, read in its source, its documentation, and its changelog, never from memory, with the release and its date stated
- Two requests share a server, a limit, or a failure only where the server's own settings bound each one's use of what the other needs (`docs/research/queue-model.md` section 05 states the rule): hold your design to it and name each place it bites
- The ten companies of `docs/research/coverage.md` section 01 are the test: say for each which form of yours serves it with no second file and no code moved, and where one is not served, say so

## Two rounds, never one

Your first answer is a draft. Before you report: send one fresh Opus agent through the Agent tool (`subagent_type: general-purpose`, `model: opus`) that is given your draft file and the purpose above and none of your reasons, told to assume the draft is naive, coupled in the wrong place, bound to its first finding, or wrong about a tool, and to return each fault with the source or the run that shows it, trying each claim a run on this Mac can settle. Then land each fault it finds in your file, or refuse it with a fact, and say in your report what the second round changed. If you hold no Agent tool, say so in your first line and attack your own draft section by section against sources you had not read in the first round.

## Read first, whole

`CLAUDE.md`, `docs/BRIEF.md` (amended on 2026-11-24: its sections 01 to 08 and decisions [69] to [72]), `docs/SHAPE.md`, `docs/research/coverage.md` (ten companies, sixty categories with each one's standing, where growth moves code today, and the contradictions it found), `docs/research/queue-model.md` section 05, `docs/STANDARD.md` sections 03, 06, and 08, and of `docs/DESIGN.md` (680 KB) the sections and decisions your topic touches, found with `rg`. Other agents hold uncommitted edits across `crates`, `tests`, and `live-tests`: read code with `git show HEAD:<path>`.

## Bounds

- You own the one file the session that sent you names, under `docs/research/`, written under `writing:prose` (newest folder under `~/.claude/plugins/cache/rasm/writing/`) in the form of the other research files. Every other file is read-only
- Trials run in containers named `zirbana-trial-<topic>-...` that you remove, with the owner's Colima, Docker's settings, launchd, `~/.ssh`, and every account left exactly as found. Docker Hub allows this address 100 anonymous pulls an hour: prefer an image's copy on the GitHub Container Registry or Quay, and pull little. The computer is shared with about twelve agents: run one heavy thing at a time
- Make no account, token, purchase, DNS record, or sign-up anywhere. A fact only a paid or signed-in account can show is returned as the one run that would show it
- Put no name of the owner, of this product, or of this repository in any request to an outside service
- Working files go only inside the scratch folder the session that sent you names under `<scratch>/agents/` (create it; delete or overwrite nothing outside it). Stage nothing

## What your file holds, in this order

1. What the topic is for a company built from nothing, in one paragraph
2. What a consumer writes, as the exact lines of a definition in TypeScript in the form `docs/SHAPE.md` uses, for the company with no money and for the same company grown, with the difference between the two
3. What the engine does from those lines, each join between two services named
4. The member a self-hosted form runs and the vendors a hosted form reaches, each at its newest release with its license, with what was measured here
5. Each question the topic held open, answered by a source or a run, and each that stays open with the one run or the one owner's choice that closes it
6. Drafted rows for `docs/DESIGN.md` section 16 in that section's form, as `[new-1]` onward, each replaced or amended decision named, and each line of `docs/SHAPE.md` and of landed code that changes
7. The phase of `docs/STANDARD.md` section 06 the topic enters or the new phase it needs, with its slices in the order they can be built and what each waits on
8. What the second round changed

Report in under 600 words: the one form and what a consumer writes, what it costs the company with no money, each join the engine makes, each open question as answered or as what closes it, what changes in today's specs and code, what the second round overturned, and what you could not settle.
