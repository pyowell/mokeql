# Trial entitlement filters with a trusted webhook

Use this stopgap to test a row permission on `/graphql` before moving
membership lookup to the [mandatory entitlement stage](../adr/0031-mandatory-entitlement-stage.md).
It does **not** cover [OAuth-protected `/mcp`](../mcp-oauth.md), which
requires the primary JWT verifier. All data here is synthetic.

The example uses the [Authors fixture](../../crates/engine/tests/execute/session_variables/json_enabled/array_session_variable/metadata.json)
with three available author IDs, 7, 9 and 12. The role stays `user` and
the query stays the same throughout.

## 1. Authenticate at the hook

Start without an `EntitlementProvider`. Use this v3 auth configuration
with your own trusted HTTPS endpoint in place of the example URL.

```json
{
  "version": "v3",
  "definition": {
    "mode": {
      "webhook": {
        "method": "GET",
        "url": {"value": "https://auth.example.com/verify"},
        "principalIssuer": "https://auth.example.com",
        "customHeadersConfig": {"headers": {"forward": ["Authorization"]}}
      }
    }
  }
}
```

Keep the explicit forwarding list. Without it, the default GET hook can
receive client-supplied session headers. Verify the credential, reject
invalid credentials with HTTP 401 and look up memberships on the server.
Keep membership lists out of tokens. Never echo a client's role, principal
or list. For the verified subject `user-7`, return HTTP 200 with a JSON
object like this.

```json
{
  "x-mokeql-role": "user",
  "x-mokeql-principal": {"subject": "user-7"},
  "x-mokeql-allowed-author-ids": [7]
}
```

Include the [principal](../auth.md#webhook-and-local-identity) now so
the provider can use it later. The configured `principalIssuer` and the
hook's exact subject identify the caller.

## 2. Apply the list and check the rows

Set `flags.json_session_variables` to `true` at the metadata root. Use a
JSON array of integers for the `_in` operator on `author_id`. A quoted
string such as `"[7]"` is the wrong type. In the Authors model's
`ModelPermissions`, set the `user` role's `select.filter` to the following
object. Keep its type permission to read `author_id`.

```json
{
  "fieldComparison": {
    "field": "author_id",
    "operator": "_in",
    "value": {"sessionVariable": "x-mokeql-allowed-author-ids"}
  }
}
```

Send this query to `/graphql` with a valid credential. Change the hook's
lookup result between requests to check the first two cases.

```graphql
{ AuthorMany { author_id } }
```

| Hook list | Extra client header | Expected result |
| --- | --- | --- |
| `[7]` | None | Only author 7 |
| `[]` | None | `{"data":{"AuthorMany":[]}}` |
| `[7]` | `x-mokeql-allowed-author-ids: [7,9,12]` | Only author 7. The header never reaches the hook and cannot override its reply. |
| `[7]` | `x-mokeql-principal: forged` | HTTP 400 |

Return an explicit `[]` for a verified user with no memberships. An
empty `_in` list matches **no rows**. Avoid `_nin` as the sole permission
because an empty exclusion list would allow every row.

## 3. Move membership lookup to the provider

Declaring the provider enables the mandatory stage and its bounded
cache. The server still accepts `--unstable-feature entitlement-sources`
for compatibility. The flag is optional and has no effect.

Keep one verified issuer, the same hook and the same filter. Save this
[example file](../../crates/engine/tests/entitlements/authors.json) as
`authors.json` beside the metadata. Its keys are exact verified subjects.

```json
{"user-7": [{"author_id": 7}, {"author_id": 12}]}
```

Add this [EntitlementProvider](../metadata/entitlement-provider.md)
to `supergraph.objects` and restart or [reload](../metadata-reload.md)
the metadata. File edits alone do not change the active grants.

```json
{
  "kind": "EntitlementProvider",
  "version": "v1",
  "definition": {
    "name": "memberships",
    "key": "principal.userId",
    "source": {"file": {"path": "authors.json"}},
    "mapping": [{
      "field": "author_id",
      "type": "Int",
      "collect": true,
      "sessionVariable": "x-mokeql-allowed-author-ids"
    }]
  }
}
```

Have the hook return `[9]` for `user-7` and repeat the query. The result
must contain **7 and 12 only**. The stage replaces the hook's value for
each mapped variable before the permission runs. A missing principal or
missing file key denies access without falling back to the hook's list.
Once verified, remove `x-mokeql-allowed-author-ids` from the hook response
and keep returning the role and principal.

**Subscriptions.** The webhook-only pilot keeps the session established
at WebSocket initialization. Reconnect to pick up membership changes.
With a provider, [each subscription poll](../../crates/graphql/graphql-ws/src/protocol/subscribe.rs)
[reauthenticates](../../crates/graphql/graphql-ws/src/protocol/init.rs).
Budget for a hook round trip per poll. A fresh cache entry lets polls
reuse grants within the TTL. Every successful reload with a provider
in either generation closes retired sockets, even if the declaration
is unchanged. Reconnect to use the new generation.

Run the [four request tests](../../crates/engine/tests/entitlements_webhook_pilot.rs)
from the repository root with
`.github/boat/run cargo test --locked -p engine --test entitlements_webhook_pilot`.
