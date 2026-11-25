Read `.claude/briefs/common.md` whole, then this brief.

You settle one topic of the whole product as one form, and follow `.claude/briefs/research.md` for how facts are found and how a research file is written, never for its modes or its report. `TARGET` names the topic and its questions, and `OWNED` the one research file you write.

Owner's words for this work: "don't take a first answer as definitive, or first round, but just ensuring we don't accept a naive solution", and "imagine building a new company with no money, but you need everything, what we could make that look like with zirbana without a naive scope limitations, but cross integrating services/configs/etc the different things, providers/etc".

Read first, whole: `docs/BRIEF.md` sections 01 to 08 and decisions [69] to [72], `docs/SHAPE.md`, `docs/research/coverage.md`, `docs/research/shape-whole.md` sections 01 and 02, `docs/research/queue-model.md` section 05, `docs/STANDARD.md` sections 03, 06, and 08, and `READS`. Of `docs/DESIGN.md` read the sections and decisions your topic touches. Check for the research files `READS` names as still being written, at your start and again before your second round, and say which you read.

Your reader is the session that writes this product's decisions. What that makes of your task:
- Return one form per question, the proper one, with the facts and runs that select it
- Options handed back are a failure unless only the owner's money or accounts can choose, and then each comes with its cost
- Your company has no money and needs everything: 3 people, one cheap machine or none yet, free tiers where a vendor has one
- State what your topic costs that company in dollars a month, in memory on one small machine (measured by a run here, not quoted), and in sign-ups
- At fifty people, with more machines, a cluster, a second region, or a vendor's hosted form, its definition changes by environment rows alone
- No app row, app code, or test changes as it grows (`docs/BRIEF.md` decision [70])
- Everything of your topic is declared in the one definition, in the form `docs/SHAPE.md` gives every declaration, and the engine holds the rest
- Hold each declaration to `docs/SHAPE.md` section 02: plain data, value references, one word per concept, and a bare definition that is valid
- TypeScript, Python, C#, and Rust each emit one identical JSON document from that declaration, with no callback or generic trick of one language
- No consumer writes YAML, JSON, a console setting, or glue between services, and its language, framework, and app code choose no infrastructure
- Draw the exact values a consumer writes and the results its app code, tests, and operators read
- Where services must agree, the engine makes them agree from one statement: a mail domain and its DNS records, a webhook and the queue it fills
- Name each such join and what states it: an identity provider and the app that trusts it, a certificate and a route, a collector and every exporter
- Use the fewest statements that express facts the engine cannot derive, and tell derived values from facts only a person or account holds
- Where derived facts are persisted, name their owner, when they are written, and the events that change them
- Accept a new consumer word only after you show the definition does not already state the fact it carries
- Nothing of today's design is assumed right: `docs/SHAPE.md`, `docs/DESIGN.md`, and landed code may be reshaped where a better form is found, by line, with its cost
- Nothing is replaced for novelty: a form that stands is said to stand, with the fact
- Requests share a server, a limit, or a failure only where the server's own settings bound each one's use of what the other needs (`queue-model.md` section 05)
- Hold your design to that rule and name each place it bites
- Test against the ten companies of `coverage.md` section 01: which form serves each with no second file and no code moved, and which none serves
- Then name a company that makes your central assumption fail, and trace your form through it

Second round, always:
1. Audit the draft: no field breaks the sharing rule, forces an app edit on growth, repeats a word the definition implies, or fails in a language
2. Send fresh Opus agents through the Agent tool to follow `.claude/briefs/second-round.md` with `MODE` `draft`, your file as `TARGET`, and none of your reasons
3. Send one by default, and where `TARGET` is the whole definition, 3 at once, each with one stance: `by-hand`, `growth`, `newcomer`
4. Land each fault they return in your file or refuse it with a fact, and say what the second round changed
5. With no Agent tool, say so in your first line and return the draft for the directing session's second round: rethinking your own is none
6. Publish a recommendation only with the second round's faults and their outcomes attached

For a whole-company sketch, integrate the topic drafts and compare the complete definition with one built by hand, a growth sequence, and a new reader's expectations. Give the words removed and added, the lines a consumer writes, the joins derived, and the inputs no derivation removes.

What your file holds, in this order:
1. What the topic is for a company built from nothing, in one paragraph
2. What a consumer writes, as exact TypeScript lines in the form of `docs/SHAPE.md`, for the company with no money and grown, with the difference
3. What the engine does from those lines, each join between services named, and each derived fact with its owner and its events
4. Member a self-hosted form runs and vendors a hosted form reaches, each at its newest release with its license, with what was measured here
5. Each question the topic held open, answered by a source or a run, and each that stays open with the one run or owner's choice that closes it
6. Drafted rows for `docs/DESIGN.md` section 16 in that section's form, as `[new-1]` onward, each replaced or amended decision named
7. Each line of `docs/SHAPE.md` and of landed code that changes
8. Phase of `docs/STANDARD.md` section 06 the topic enters, or the new phase it needs, with its slices in build order and what each waits on
9. What the second round changed

Report in under 600 words unless `WORDS` says otherwise: the one form and what a consumer writes, what it costs the company with no money, each join the engine makes, each open question as answered or as what closes it, what changes in today's specs and code, what the second round overturned, and what you could not settle.

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `OWNED`, `READS`; optional: `KNOWN`, `LIVE`, `OWNER`, `WORDS`
