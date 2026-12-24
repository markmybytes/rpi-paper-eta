# AGENTS.md — rules for agents working in this repo

Authority order: code > `docs/SPEC.md` > this file. If a check in code contradicts prose, the prose is wrong — fix the prose.

## The one standing rule: code is memory

You are the biggest context input to every future agent, and the codebase is ours. Workarounds, anti-patterns, and dead code do not look like debt to the next agent — they look like the house style, and they get copied. So:

- **A workaround must be labeled as one, in the moment**: `shortcut: <the limit>, <when to upgrade>` — a bare undocumented workaround is a bug in the repo's teaching, not just the code.
- **Delete rather than park**: deprecated/dead code is removed in the change that obsoletes it — unbundled drivers and dead integrations do not belong in the tree.
- **Every corrected bug leaves a check that fails on reintroduction** — fix order: deterministic check (test, lint, type-state, CI gate) → code repair → prose only for judgment that cannot be compiled.

Confidence stack (each layer handles only what the one below cannot): contracts enforced by construction → static analysis (fmt/clippy/goldens/proptest) → runtime verification (validated swaps, clock gate, health FSM) → prose → human review — and the last layer means humans read the code sometimes, especially at gates; agent summaries are claims, not evidence.

## Project shape (read `docs/SPEC.md` before any non-trivial change)

- A Rust single-binary appliance for e-paper transit ETA displays on Raspberry Pi. Settled decisions are settled: single daemon, HTML/CSS rendering, realtime-only providers, no ferry providers.
- Schema and contracts are frozen. A schema/contract change requires a written rework note naming every affected work item.
- Verification criteria are commands, not opinions. Don't claim a check passed without running its commands.

## Workflow

- Lint/format gates (spec §13) always apply: `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test`. CI runs them; so should you, before pushing.
- UI authoring: load the `frontend-design` skill before starting (spec §13).
- Commit style: Conventional Commits; body answers *why*, not *what*.
- Feature branches, PRs to the default branch.
