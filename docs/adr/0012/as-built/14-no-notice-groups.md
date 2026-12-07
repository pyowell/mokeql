# As built: `NO_NOTICE` rules in groups, a ticket's list in a module of its own

Under [ADR 0012: the patch list is generated from a one-line notice in each edited upstream file](../../0012-patch-list-generated-from-notices-in-files.md). Ticket [#14](https://github.com/pyowell/mokeql/issues/14), the first ticket to edit upstream files that cannot hold a comment line in numbers; what it renamed is in [As built: `x-mokeql-role` and the `x-mokeql-*` JWT role claims](../../0003/as-built/14-role-and-jwt-claim-names.md).

## What changed

- `NO_NOTICE` in `xtask/src/patches.rs` holds groups, `(&[files], reason)`, instead of one `(file, reason)` per entry. The check (`--check` passes an upstream file that differs without a notice only if a rule lists it) and `MOKEQL_PATCHES.md` (one row per file, with its reason) are unchanged: the rule is still per file, with a reason.
- A ticket that exempts many files keeps its list in a module of its own under `xtask/src/patches/`, and `NO_NOTICE` gets one line for it. #14's is `xtask/src/patches/role_names.rs`: 223 files (196 `session_variables.json` fixtures, two generated JSON Schemas, 25 insta snapshots), one reason, and a test that the list is sorted, has no duplicates and names files that exist.
- Why: one flat list of about 220 paths would be one long hunk that every ticket of the rebrand edits at the same place, and rustfmt splits each long `(path, reason)` pair over several lines. With a module per ticket, tickets built side by side touch only their own file and one line of `NO_NOTICE`.

ADR 0012's body still says "Today that is `Cargo.lock` only"; that sentence describes the day it was written. Its decision is unchanged.

**Decision (technical, an agent's, Paul can overrule):** the layout above. Two questions it leaves to Paul:

- Whether JSON fixtures, snapshots and generated schemas should be exempt as a class (open on [#4](https://github.com/pyowell/mokeql/issues/4)). If they are, `role_names.rs` goes.
- Which number phase B's trigger watches: "`MOKEQL_PATCHES.md` passes about 50 upstream files" (spec 08, ADR 0004). ADR 0012 says it is the table of noticed files, 26 after #14. Counting the files listed without a notice too, it is 250 (26, `Cargo.lock`, and #14's 223).
