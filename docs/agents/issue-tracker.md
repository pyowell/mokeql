# Issue tracker: GitHub

Issues, the wayfinder map and its tickets for MokeQL live as GitHub issues on **pyowell/mokeql**. Use the `gh` CLI for all operations, and pass `-R pyowell/mokeql` on every call.

**Never touch upstream.** This checkout has an `upstream` remote, hasura/graphql-engine, used only to fetch for syncs. `gh` may pick it when it infers the repository, which is why every command below names the repository explicitly. Never open, comment on, label or push anything to hasura/graphql-engine.

## Conventions

- **Create an issue**: `gh issue create -R pyowell/mokeql --title "..." --body-file <file>`. Write multi-line bodies to a file (or a heredoc).
- **Read an issue**: `gh issue view <number> -R pyowell/mokeql --comments`, filtering comments by `jq` and also fetching labels. Then its blockers, which the view does not print, each with whether it is open: `gh api --paginate 'repos/pyowell/mokeql/issues/<number>/dependencies/blocked_by?per_page=100' --jq '.[] | "#\(.number) \(.state) \(.title)"'`.
- **List issues**: `gh issue list -R pyowell/mokeql --state open --json number,title,body,labels,comments --jq '[.[] | {number, title, body, labels: [.labels[].name], comments: [.comments[].body]}]'` with appropriate `--label` and `--state` filters.
- **Comment on an issue**: `gh issue comment <number> -R pyowell/mokeql --body "..."`
- **Apply / remove labels**: `gh issue edit <number> -R pyowell/mokeql --add-label "..."` / `--remove-label "..."`
- **Close**: `gh issue close <number> -R pyowell/mokeql --comment "..."`

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external PRs as feature requests; `/triage` reads this flag.)_

When set to `yes`, PRs run through the same labels and states as issues, using the `gh pr` equivalents, each with `-R pyowell/mokeql`:

- **Read a PR**: `gh pr view <number> -R pyowell/mokeql --comments` and `gh pr diff <number> -R pyowell/mokeql` for the diff.
- **List external PRs for triage**: `gh pr list -R pyowell/mokeql --state open --json number,title,body,labels,author,authorAssociation,comments` then keep only `authorAssociation` of `CONTRIBUTOR`, `FIRST_TIME_CONTRIBUTOR`, or `NONE` (drop `OWNER`/`MEMBER`/`COLLABORATOR`).
- **Comment / label / close**: `gh pr comment`, `gh pr edit --add-label`/`--remove-label`, `gh pr close`.

GitHub shares one number space across issues and PRs, so a bare `#42` may be either: resolve with `gh pr view 42 -R pyowell/mokeql` and fall back to `gh issue view 42 -R pyowell/mokeql`.

## When a skill says "publish to the issue tracker"

Create a GitHub issue on pyowell/mokeql.

## When a skill says "fetch the relevant ticket"

Run `gh issue view <number> -R pyowell/mokeql --comments`, then the blockers query of "Read an issue" above.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets.

- **Map**: a single issue labelled `wayfinder:map`, holding the Destination / Notes / Decisions-so-far / Not-yet-specified / Out-of-scope body. `gh issue create -R pyowell/mokeql --label wayfinder:map`.
- **Child ticket**: an issue linked to the map as a GitHub **sub-issue**: `gh api --method POST repos/pyowell/mokeql/issues/<map>/sub_issues -F sub_issue_id=<child-db-id>`. Labels: `wayfinder:<type>` (`research`/`prototype`/`grilling`/`task`) plus `afk` or `hitl`. The body is the question (or, for a build ticket, what to build and "Done when"), and ends with a footer line such as `AFK · wayfinder:task · part of the map [<map title>](<map url>)`. Once claimed, the ticket is assigned to the driving dev.
- **Database id**: the sub-issue and dependency endpoints take an issue's numeric **database id**, not its `#number` or `node_id`: `gh api repos/pyowell/mokeql/issues/<n> --jq .id`.
- **Blocking**: GitHub's **native issue dependencies**, the canonical, UI-visible representation. Add an edge with `gh api --method POST repos/pyowell/mokeql/issues/<child>/dependencies/blocked_by -F issue_id=<blocker-db-id>`. GitHub reports `issue_dependencies_summary.blocked_by` on each issue: the number of **open** blockers, the live gate. A ticket is unblocked when every blocker is closed. A body may also name its blockers under "Blocked by" for the reader, but the links are what count.
- **Blockers of one ticket**: the blockers query of "Read an issue" above.
- **Frontier query**: the map's open sub-issues with no assignee and no open blocker, in map order (first wins). Narrow it with a label test, for example `afk`:

  ```sh
  gh api --paginate 'repos/pyowell/mokeql/issues/<map>/sub_issues?per_page=100' --jq '
    .[] | select(.state == "open" and (.assignees | length) == 0
                 and (.issue_dependencies_summary.blocked_by // 0) == 0)
        # | select(any(.labels[]; .name == "afk"))
        | "#\(.number)\t\([.labels[].name] | join(","))\t\(.title)"'
  ```

  There is no script for this yet; if one is added, this section names it.
- **Launch**: whoever launches a ticket runs the frontier query right before starting it, and starts only a ticket it prints. Never launch one with an open blocker, even when the ticket's body, or the prompt it was given, names fewer blockers than its links: read them with the blockers query.
- **Claim**: `gh issue edit <n> -R pyowell/mokeql --add-assignee @me`, the session's first write.
- **Resolve**: `gh issue comment <n> -R pyowell/mokeql --body "<answer>"`, then `gh issue close <n> -R pyowell/mokeql`, then append a context pointer (gist + link) to the map's Decisions-so-far. What the ticket built goes in an As-built note of its own, and its ADR gets only an index line (`docs/agents/domain.md`, "ADRs and their notes").
