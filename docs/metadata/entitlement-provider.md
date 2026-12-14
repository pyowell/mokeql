# EntitlementProvider v1

One optional object in `supergraph.objects` supplies trusted permission
variables on every authenticated request. Declaring the provider opts in
to the mandatory stage and its bounded cache. The former internal
`--unstable-feature entitlement-sources` flag is accepted for existing
deployments and has no effect. Omit the object to keep ordinary authentication.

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
    "timeoutMs": 500,
    "ttlSeconds": 30,
    "cacheBytes": 33554432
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

## API example

To query an HTTPS endpoint, replace `source` in the file example with

```json
{
  "api": {
    "url": "https://access.example.com/memberships",
    "bearerToken": {"valueFromEnv": "MOKEQL_MEMBERSHIP_READER_TOKEN"}
  }
}
```

The environment variable name must start with the case-sensitive prefix
`MOKEQL_` and contain only ASCII letters, digits and underscores. If you
used a different name, rename the variable and update `valueFromEnv` before
upgrading. Startup and reload reject invalid references without printing
the name or value.

Set the named environment variable to the token alone. Give this credential
read access only to the membership lookup. The engine reads it when binding
the provider at startup or reload. A missing, empty or invalid header value
prevents publication. Keep credentials out of metadata. Inline tokens, URL
credentials, query strings, fragments and HTTP URLs are rejected.

For a service on a private network, set `"allowPrivateAddresses": true`
alongside `url` in `source.api`. The default is `false`. Only a JSON boolean
is accepted. This permits RFC 1918 IPv4 and unique-local IPv6 (`fc00::/7`)
except for the cloud service addresses below. HTTPS and certificate
verification still apply.

The following destinations remain blocked even with private access enabled.

- Loopback, link-local, unspecified, multicast and IPv4 limited broadcast.
- Shared carrier-grade NAT space (`100.64.0.0/10`).
- Cloud metadata and credential services, including `169.254.169.254`,
  `100.100.100.200`, the AWS service range `fd00:ec2::/32` and
  Google Cloud metadata at `fd20:ce::254`.

The same rules cover IPv4-mapped and IPv4-compatible IPv6. Startup and
reload reject blocked IP literals. For names, each new connection uses
only the permitted addresses from its DNS lookup. If none remain, the
lookup fails closed. A failed reload keeps the previous generation.

On a cache miss the engine sends an authenticated JSON `POST` to that URL.
It sets `Authorization: Bearer …` from the service credential. The entire
body consists of the verified issuer and subject, for example

```json
{"issuer":"directory","userId":"reader-a"}
```

The endpoint receives no caller headers, JWT, token marker, role or session
variables. It must return HTTP 200 with a JSON array of rows. For example,
reader-a's projects in the file example become

```json
[
  {"issuer":"directory","userId":"reader-a","projectId":7},
  {"issuer":"directory","userId":"reader-a","projectId":9}
]
```

Every row must carry both exact identity strings and only the mapped
fields alongside them. The two identity fields cannot be mapped. A single
mismatch, duplicate key, unknown field or invalid value denies the whole
lookup. Return `[]` for a known user with no memberships and **404 for
an unknown user**. Like a missing file key, an unknown user is denied
before planning. Returning an empty exclusion list instead could grant
unrestricted access under `_nin`.

The client follows no redirects and requests no compression. Send
uncompressed JSON. One deadline covers connection, send, body, parsing
and mapping (500 ms by default, at most 10,000 ms). For this source
`maxBytesPerUser` bounds both the response body before parsing and the
compact mapped result. Count the repeated identity fields and whitespace
in the body. API limits can be lowered from 65,536 bytes and 1,000 mapped
scalar entries. Exceeding either limit returns `ENTITLEMENTS_TOO_LARGE`.
Failures never populate the cache.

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
- The numeric settings are optional integers. Only `cacheBytes` accepts
  zero. Defaults are shown above. The size limits count the whole compact UTF-8 JSON
  variable map including keys, and scalar entries across all variables.
  Exceeding either denies the user with `ENTITLEMENTS_TOO_LARGE`. The
  engine never truncates. Model replies also have a wire limit of 16 times
  the byte cap, with a 64 KiB minimum for the row envelope.
- `timeoutMs` defaults to 500 and must be between 1 and 10,000 inclusive.
  The model deadline includes waiting behind another token's refresh and
  receiving the body. Invalid data, missing results, source errors and
  timeouts deny access. A malformed file prevents
  publication. Only complete results can reach permission filters.

## Freshness and revocation

Each node caches grants independently. The default `ttlSeconds` is 30
(range 30–60), measured from the start of the read. Hits never extend it.
A change to one subject in the model or API takes effect on the next refresh,
at most one TTL after the source reflects the change for new requests.
There is no per-user purge endpoint. File edits require a successful
reload or restart. For immediate changes, publish on every node.
Existing reads can finish. A failed reload preserves the active grants.

Set `cacheBytes` to a smaller budget or to zero to disable storage.
Even at zero, overlapping requests with the same key share one fill.
The next independent request reads the source again.
The maximum and default are 32 MiB per node. This budget charges keys,
markers, typed values and bookkeeping. Entries that do not fit are served
only for the current fill. Eviction forces a miss. Neither this setting nor
the result-cache switch can disable permission checks. If a lookup fails,
all requests sharing that fill are denied. No failure or stale value is reused.

Each verified principal has one current set of grants in this provider
and metadata generation. The first use of a new token refreshes it.
Two live tokens can alternate and see the same latest grants. The engine
uses the full verified JWT digest or the trusted webhook marker. A hook
that omits its marker relies on TTL and reload for changes. A third
distinct marker displaces the older one. The provider must return grants
for the principal independently of the token or selected role.

On protected MCP, requests lacking read or role scope receive
`insufficient_scope` before a source read. WebSocket operations and
subscription polls repeat authentication, including any webhook call,
and reuse fresh grants. Changed authorization closes the socket.
Every successful reload with a provider in the old or new generation
immediately starts closing all retired WebSockets, including sockets
already draining. Reconnect even if the declaration is unchanged.
The file contents or permissions may have changed.

The `mokeql_entitlement_*` series on `/metrics` cover entries, charged
bytes, in-flight fills, hits, misses, joins, evictions, fills, failures
and cumulative fill seconds by source type and outcome (`success` or `denied`). Counters reset on publication.
No subject, marker, grant, provider name or role is a label.

See [ADR 0031](../adr/0031-mandatory-entitlement-stage.md) for the proposed
defaults and rollout.
