# EntitlementProvider v1

One optional object in `supergraph.objects` supplies trusted permission
variables on every authenticated request. The binary rejects this kind
unless started with the internal `--unstable-feature entitlement-sources`
flag. Configured providers ship with [#261](https://github.com/pyowell/mokeql/issues/261).
This experimental path has no per-user cache or TTL setting. Without the
object, the flag has no effect.

## File example

Enable `flags.json_session_variables` for collections and non-string
scalars. Add this object to the supergraph alongside any other [MokeQL kinds](mokeql-kinds.md).

```json
{
  "kind": "EntitlementProvider",
  "version": "v1",
  "definition": {
    "name": "memberships",
    "key": "principal.userId",
    "source": { "file": { "path": "access/memberships.json" } },
    "mapping": [
      { "field": "projectId", "type": "Int", "collect": true,
        "sessionVariable": "x-mokeql-project-ids" }
    ],
    "maxBytesPerUser": 65536,
    "maxEntriesPerUser": 1000,
    "timeoutMs": 500
  }
}
```

The file is a JSON object keyed by exact verified subject. Each value is
an array of rows. For example, `reader-a` can match projects 7 and 9,
`reader-b` matches none, and a missing subject is denied.

```json
{
  "reader-a": [{"projectId": 7}, {"projectId": 9}],
  "reader-b": []
}
```

Keep the regular file within the metadata directory. Absolute paths,
parent traversal, paths resolving outside that directory, duplicate keys
and files above 32 MiB are rejected. The engine reads and validates the
file at startup and [reload](../metadata-reload.md). Editing the file alone
has no effect. A rejected reload leaves the last valid index and routes
in place.

## Model example

Replace only `source` to read the same rows from a configured model.

```json
{"model": {"name": "access:Memberships", "userIdField": "memberId"}}
```

Use a qualified, argument-free model. Its `memberId` field must map to
a connector column with an equality operator. Alternatively, use a model
whose sole argument filters by the user ID.

```json
{"model": {"name": "access:Memberships", "argument": "userId"}}
```

Both forms take a `String` or `ID` key. Field and argument names are model
names. An argument model must expose the key as a result field of the same
name as the argument (`userId` here). The query projects the key alongside
the mapped fields. Every returned key must match the verified subject byte
for byte. A missing or different key denies the whole lookup, even if the
connector treats the two values as equal. Use a dedicated read-only
connector with least-privilege credentials. This server-side query uses
the connector's read URL and configured headers outside the caller's
permission rules. It cannot depend on a client session, header presets or
request plugins. It follows no redirects. Every lookup must return exactly
one row set with a `rows` array.

**Use positive membership checks for access control.** A model cannot
distinguish an unknown subject from a known subject with no memberships.
Zero rows yield an empty array for each collection. A missing file key
denies access, while an explicit empty array in the file works like zero
model rows. An `_in` filter matches nothing with an empty list. A
`_nin` filter excludes nothing and can give an unknown user unrestricted
access if it is the only row filter. Scalar mappings require exactly one row.

## Mapping and limits

- Give the provider a nonempty `name` and use `principal.userId` as the key.
  Configure one verified issuer across all auth modes. A role, header or
  session variable cannot supply the subject. Requests without a verified
  principal, including noAuth and stdio, fail closed.
- Declare at least one mapping. Fields must be present and non-null on
  every row. Use `String`, `ID` (a JSON string), `Int`, `Float` or `Boolean`.
  A scalar mapping requires exactly one row. With `collect: true` the
  engine collects the values in row order for an `_in` predicate.
- Use distinct `x-mokeql-*` targets after trimming and case normalization.
  Role, default role, allowed roles, user ID, principal, token marker and
  trace-mapped names are reserved. Stage values replace conflicting inputs.
  Existing role and model permissions still apply.
- The three numeric settings are optional positive integers. Defaults
  are shown above. The size limits count the whole compact UTF-8 JSON
  variable map including keys, and scalar entries across all variables.
  Exceeding either denies the user with `ENTITLEMENTS_TOO_LARGE`. The
  engine never truncates. Model replies also have a wire limit of 16 times
  the byte cap, with a 64 KiB minimum for the row envelope.
- `timeoutMs` defaults to 500 and must be between 1 and 10,000 inclusive.
  The model deadline includes receiving the body. Invalid data, missing
  results, source errors and timeouts deny access. A malformed file prevents
  publication. Only complete results can reach permission filters.

See [ADR 0031](../adr/0031-mandatory-entitlement-stage.md) for the proposed
defaults and rollout.
