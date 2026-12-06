# Domain Docs

How the engineering skills should consume this repo's domain documentation when exploring the codebase.

## Before exploring, read these

- **`docs/spec/`**: the MokeQL spec (start with `README.md`). It wins over anything else in the repository that disagrees with it.
- **`CONTEXT.md`** at the repo root: the glossary.
- **`docs/adr/`**: read ADRs that touch the area you're about to work in. An ADR's body is its decision and an index of its As-built notes; open only the notes your area needs (below).

If any of these files don't exist, **proceed silently**. Don't flag their absence; don't suggest creating them upfront. The `/domain-modeling` skill creates them lazily when terms or decisions actually get resolved.

## File structure

Single-context repo:

```
/
├── CONTEXT.md
├── docs/
│   ├── spec/            ← the spec, README.md first
│   └── adr/
│       ├── 0001-standalone-v3-only-repo-from-a-subtree-split.md
│       ├── 0001/as-built/<ticket>-<slug>.md
│       └── ...
└── crates/
```

## ADRs and their notes

In this repo an ADR's body (`docs/adr/NNNN-<slug>.md`) holds the decision and, at its end under "Notes as built", an index of its notes. What a ticket built under the decision, its "As built" note, is a file of its own:

- **The note**: `docs/adr/<NNNN>/as-built/<ticket>-<slug>.md`, for example `docs/adr/0005/as-built/12-client-side-latency-harness.md`. It starts with a heading (`# As built: …`) and a line linking back to its ADR. A ticket that builds under two ADRs writes a note for each.
- **The index**: one line in the ADR's "Notes as built", `- [As built: …](NNNN/as-built/<ticket>-<slug>.md)`, added at the end (replacing "None yet." the first time). Nothing else in the ADR's body changes, unless the ticket changes the decision itself.
- **A reference to a note** links its file: from an ADR's body `[As built: …](0005/as-built/12-….md)`, from another note `[As built: …](../../0005/as-built/12-….md)`, and in a code comment the path from the root of the repository.
- **A new decision** is a new ADR (next free number), never a section appended to another ADR. A technical decision an agent makes is an ADR Paul can overrule; a decision Paul makes says so ("Paul, <date>").
- **Not yet enforced by a check.** Reviewers hold pull requests to it until a check exists.

So tickets built side by side never edit the same lines of an ADR, and no shared doc grows a section per ticket.

## Use the glossary's vocabulary

When your output names a domain concept (in an issue title, a refactor proposal, a hypothesis, a test name), use the term as defined in `CONTEXT.md`. Don't drift to synonyms the glossary explicitly avoids.

If the concept you need isn't in the glossary yet, that's a signal: either you're inventing language the project doesn't use (reconsider) or there's a real gap (note it for `/domain-modeling`).

## Flag ADR conflicts

If your output contradicts an existing ADR, surface it explicitly rather than silently overriding:

> _Contradicts ADR-0003 (`x-mokeql-*` names only), but worth reopening because…_
