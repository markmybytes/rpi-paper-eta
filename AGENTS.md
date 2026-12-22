# AGENTS.md — rules for agents working in this repo

Authority order: code > `docs/REWRITE_SPEC.md` > `docs/REWRITE_PLAN.md` > this file. If a check in code contradicts prose, the prose is wrong — fix the prose.

## The one standing rule: code is memory

You are the biggest context input to every future agent, and the codebase is ours. Workarounds, anti-patterns, and dead code do not look like debt to the next agent — they look like the house style, and they get copied. So:

- **A workaround must be labeled as one, in the moment**: `shortcut: <the limit>, <when to upgrade>` — a bare undocumented workaround is a bug in the repo's teaching, not just the code.
- **Delete rather than park**: deprecated/dead code is removed in the change that obsoletes it (v1's 52 dead drivers and NWFB remnants were dropped for exactly this reason).
- **Every corrected bug leaves a check that fails on reintroduction** — fix order: deterministic check (test, lint, type-state, CI gate) → code repair → prose only for judgment that cannot be compiled.

Confidence stack (each layer handles only what the one below cannot): contracts enforced by construction → static analysis (fmt/clippy/goldens/proptest) → runtime verification (validated swaps, clock gate, health FSM) → prose → human review — and the last layer means humans read the code sometimes, especially at gates; agent summaries are claims, not evidence.

## Project shape (read `docs/REWRITE_SPEC.md` before any non-trivial change)

- Rust rewrite of the v1 Python app (see `docs/REWRITE_PLAN.md` gates M0–M5). Settled decisions are settled: do not relitigate language, single daemon, HTML/CSS rendering, realtime-only providers, ferries excluded, clean cut (no v1 migration).
- Schema and contracts are frozen at M0 (plan T0.2). A schema/contract change after freeze requires a written rework note naming every affected work item.
- Milestone exit criteria are commands, not opinions. Don't claim a gate is passed without running its commands.

## Workflow

- Lint/format gates (spec §14) always apply: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test`. CI runs them; so should you, before pushing.
- UI authoring: load the `frontend-design` skill before starting (spec §14).
- Commit style: Conventional Commits; body answers *why*, not *what*.
- Branch `rewrite-baseline` carries the baseline docs; feature work branches per milestone.
