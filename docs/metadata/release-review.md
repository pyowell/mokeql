# Review an entitlement release

Use a private checkout with one immutable directory per revision. Keep
membership files and probe expectations in protected storage. Review the
[provider contract](entitlement-provider.md) before running a live check.

## Inspect the change offline

```sh
mokeql release diff approved/metadata.json candidate/metadata.json
```

The first two lines give the base and candidate SHA-256 digests. The command
resolves both schemas and catalogs and reads referenced membership files.
It does not load startup authentication, resolve API tokens, open journals
or query a connector or API.

Read `-` as removed, `+` as added, `~` as changed and `!` as a review
reminder. An oversized entry in the installed base appears as a denial
count. Any such entry in the candidate fails review. For example, removing
a membership filter widens access.

```text
- model reader default:Projects filter id _in $x-mokeql-projects
+ model reader default:Projects filter all
~ file subjects added=1 removed=0 changed=2
```

Field lines name the object type. Tool lines reflect the per-role catalog.
In compact mode the same tools can reach different models or commands.
Check the resolved MCP exclusions too. For example,
`- mcp exclude model reader default:Projects` removes an exclusion and
can **expand** access. A rules line compares the full set of enforced
rules, including earlier entries for a repeated role.

An explicit empty membership and a missing subject count as distinct states.
Changing a mapping can change the effective grants of every file subject.
Literal changes, conditional rules and changed tool definitions can appear
as changes to redacted details. Check the private source diff for the actual
values, access changes, destinations, credential references and journal
paths. An API candidate with a different digest always prompts this review.
Get independent approval of these settings before running validation.

## Validate the reviewed candidate

On a trusted runner with read-only source credentials, prepare a separate
JSON file. Use three distinct, designated test subjects. Name a permission
that must restrict the indicated role and model. For a reader whose
`default:Projects` model filters `id` by the
[project mapping](entitlement-provider.md#file-example), use

```json
{
  "visibility": {
    "model": "default:Projects", "role": "reader",
    "field": "id", "sessionVariable": "x-mokeql-project-ids"
  },
  "narrow": {"subject": "reader-a", "rows": [{"projectId": 7}, {"projectId": 9}]},
  "empty": "reader-b",
  "missing": "reader-unknown"
}
```

```sh
mokeql release validate candidate/metadata.json \
  --authn-config-path startup/auth.json --probes review/probes.json
```

Validation checks the startup auth policy, provider, mappings and filters.
If auditing is configured, it checks the path settings and opens an isolated
temporary journal pair. The publishing process must still verify its live
pair. The command uses the configured source directly with its time and
size limits, without caller headers or cached grants.

| Case | Required result |
| --- | --- |
| Narrow | Nonempty, exact mapped values in source order, including types and multiplicity |
| Empty | Present subject with zero rows and empty collections |
| Missing | Absent file key, API 404, or zero model rows |

The designated role must have a direct membership select filter on the
named field and mapped variable. The connector must declare the operator
as NDC `in`. A custom operator named `_in` fails this check.
The CLI checks this without querying application data. A missing filter,
wrong target or compound predicate on that permission fails closed.

Use collection mappings for this check. Scalars require one row, so a
successful empty case cannot be established. The command rejects the
candidate if any file entry exceeds a limit. A collection filter needs a
positive membership check that still excludes all rows on empty input.
An exclusion alone, a negation alone or an OR branch that bypasses the
membership check fails validation. The check covers resolved predicates
that reference mapped collections. It cannot infer which unrestricted
models were meant to use entitlements. Inspect those in the diff.

Success prints the candidate digest and a summary such as
`file narrow=2 empty=1 missing=1`. The narrow count is rows. The other
counts are successful cases. Failure prints a class such as
`grant overbroad` or `source timeout`. Exit status is 0 on success, 1 on a
failed review and 2 for incorrect usage. Neither command publishes a
release. A successful diff alone says nothing about live grants.

Keep the two digests, the private probe specification and its outcome
together. If the candidate digest differs between commands, start again.
Live replies, probes and startup settings are outside this digest. A sample
cannot predict later live replies. See the [release design and open
defaults](../adr/0031/as-built/286-release-validate-and-diff.md).

## Publish the reviewed bytes

**Defaults for Paul to confirm.** Set `MOKEQL_APPROVED_RELEASE_FILE` in the
HTTP or stdio process environment to the path of a separate, read-only
approval file. Its entire content must be the independently approved
64 lowercase SHA-256 hex digits, optionally followed by one LF. Put it
outside the release directory under separate write controls. Never
derive approval from the files on the serving node. Without the setting,
ordinary startup and reload skip the digest check.

1. Serialize deployments. Record the active revision, candidate digest,
   probe evidence, reviewer, actor and time in protected storage. Recheck
   the base and get independent approval, including for reinstated grants.
   Separately check startup authentication, listener policy and client CA.
   They are outside the release digest.
2. Drain the process. Stage immutable referenced files, replace the pin
   atomically, then rename the metadata over its startup path. Preserve
   the reviewed basename, relative paths and exact bytes. Keep these
   inputs fixed through verification.
3. Follow [metadata reload](../metadata-reload.md#when-a-change-takes-effect).
   On Unix HTTP, signal each process with SIGHUP. Restart stdio and
   non-Unix processes, or any process with changed startup settings.
   A missing, malformed or mismatched pin prevents startup or refuses the
   reload. On failed reload the **old permissions remain live**.
4. For HTTP check for `release approval matched` on the relevant start
   or publication message. Check a fresh process or the expected advance
   of `mokeql_metadata_generation`, no increase in
   `mokeql_metadata_reload_failures_total`, and real allow and deny
   requests. For stdio verify the fresh child's configuration and exercise
   its permitted and forbidden operations. Record each outcome. Keep
   unverified nodes out of rotation, including when diagnostics are lost.

## Emergency rollback

Record the decision immediately in UTC Unix milliseconds. The clock
includes isolation. Block traffic, disable automatic restart of the bad
revision and terminate old connections and processes. Restore the prior
approved metadata and dependencies, repeat
review and validation, and install the independently approved prior digest.
Start a fresh HTTP process with the same startup settings and both rollback
options, for example

```sh
MOKEQL_APPROVED_RELEASE_FILE=review/approved.sha256 \
  mokeql --metadata-path active/metadata.json --authn-config-path startup/auth.json \
  --rollback-decision-ms "$decision_ms" --rollback-probes review/probes.json
```

The replacement requires a provider and reruns the validation cases above
before serving. The five minutes include independent review and the live
checks in step 4. Keep the original decision time across retries. Reject
future timestamps. A missing reviewer, unsafe restore, failed probe or
deadline expiry means a full traffic block. Leave ingress closed, stop
any unverified process and alert the deployment owner. The engine cannot
fence other processes or undo changes at a live source. See the
[open defaults](../adr/0031/as-built/287-release-binding-and-rollback.md#defaults-for-paul-to-confirm).
