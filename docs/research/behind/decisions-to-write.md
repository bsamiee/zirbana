# [DECISIONS_TO_WRITE]

Text that returned agents drafted for `DESIGN.md` section 16 on 2026-11-24 while another agent held that file. The directing session numbers each row after the last decision and removes it from this file.

Each section was written on 2026-11-24: images as decisions [506] to [510] with [483] amended, the resolver as [511] and [512] with [172], [176], and [255] amended, Docker as [513] with [204], [214], [218], [221], [223], [248], [400], and [435] amended, and daemons as [514] with [228], [234], [235], [239], [384], [405], [430], and [431] amended.

Left for the shapes' rebuild:
- Vendor instances that state `keep` values equal to the defaults pass, since `Instance.keep` cannot tell stated from left out

## [05]-[PINS]

Written on 2026-11-24 as decision [524], with its facts in `research/phase-06-plan.md` gaps [04.1][15] and [04.1][18] and `research/image-distribution.md` section 04

## [06]-[SHAPES]

Written on 2026-11-24 as decisions [525] and [526], with [160], [236], [383], [386], [387], and section 08.3 row [09] amended

## [07]-[COMMANDS]

From the rebuild of the binary's commands, with its tests in `crates/zirbana/tests` and its live cases:

- Amend decision [244]: runs its own binary again as `zirbana session serve` with null standard input, its standard output a pipe from which `attach` reads one JSON-RPC line, `listening` once it binds or the error that stopped it, reporting to `logs/session.log`
- Amend decision [245]: a second `serve` that fails the lock writes no line and exits; `attach` reads that line within 5 seconds and connects, starting `serve` again where no line came and no socket answers within those 5 seconds; a connection closed before its answer takes one more try; and `serve` removes its socket file before it exits idle
- Amend decision [490]: `plan` of a named environment prints where each thing runs as `placed` places it, `apply` of one is refused by name as an unavailable service until the machine step, and an environment the document lacks is refused naming those it holds
- `plan` installs and starts nothing: where Docker does not answer, its containers read `planned once Docker answers`, and a backend with no container starts no guest and installs no Docker (decision [208])
- A change whose files hold a `.timer` is loaded by `daemon-reload` and `enable --now` of the timer, reloaded by `restart` of it, and removed by `disable --now`, never its service, as decision [489] states, shown on systemd 255 to 262
