# As built: trusted issuer lookup for previews

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#290](https://github.com/pyowell/mokeql/issues/290)

## G4 handoff

The [lookup module](../../../../crates/engine/src/state/entitlements/issuer_lookup.rs)
exports `engine::issuer_lookup`. Parse the reviewed bytes with
`Config::parse` and call `IssuerLookup::bind` with the pinned JWT issuer.
Check that it is the same unambiguous issuer as the provider and grant.
Without configuration, binding allocates no client and verification denies.
No route, middleware, journal, cache or metrics are installed here.

When the entitlement source uses HTTPS, G4 must check that the issuer
lookup uses both a different credential environment variable name and a
different endpoint URL. G8 binds each client independently and cannot
enforce this separation across the two configurations.

Follow the [approved order](280-management-path-design.md#bind-two-independent-permission-checks).
After grant checks and durable intent, call `verify` for the operator and
the exact enumerated target with the same grant tenant and absolute attempt
deadline. Require both results. Keep the operator's signed scope and
selected role checks. Use the target's attested default role and trusted
user ID for its own Session. Only active identities with all required
resource scopes pass. Check the frontend policy independently. Record
the pair in the protected preview journal before target entitlement
resolution. A lookup cannot authorize execution on its own.

The [shared client](../../../../crates/engine/src/state/entitlements/api.rs)
uses the [API source transport](262-api-source.md) with a separate binding.
It caps the wire body before buffering and checks the monotonic deadline
again after parsing. All failures become one denial. The synthetic
[issuer](../../../../crates/engine/src/state/entitlements/issuer_lookup/tests.rs)
is compiled only into the test harness. Its loopback transport uses the
existing dev-dependency feature. No deployment setting selects it.

## Issuer support

None of these documented directory operations directly implements the
[lookup contract](../../../trusted-issuer-lookup.md). Each provides part
of the evidence. Keep preview off unless a trusted issuer endpoint can
attest the whole answer, including current scopes for the intended resource.
A directory role, group, consent or administrator grant alone cannot
establish what that principal could read through MokeQL.

| Issuer | Available evidence and remaining work |
| --- | --- |
| Microsoft Entra ID | Microsoft Graph exposes [user ID and accountEnabled](https://learn.microsoft.com/en-us/graph/api/resources/user?view=graph-rest-1.0), [app role assignments](https://learn.microsoft.com/en-us/graph/api/user-list-approleassignments?view=graph-rest-1.0) and [delegated grants](https://learn.microsoft.com/en-us/graph/api/resources/oauth2permissiongrant?view=graph-rest-1.0). Bind the directory tenant and application. The [token subject is pairwise](https://learn.microsoft.com/en-us/entra/identity-platform/access-token-claims-reference), so substituting Graph object ID for JWT subject is unsafe. Resolve the default role and effective scopes. |
| Okta | [Users](https://developer.okta.com/docs/api/openapi/okta-management/management/tags/user) have IDs and lifecycle status. [User resources](https://developer.okta.com/docs/api/openapi/okta-management/management/tags/userresources) list groups. Bind the organization and authorization server, verify subject mapping and apply the [application claim policy](https://developer.okta.com/docs/guides/customize-tokens-returned-from-okta/main/) for role and scopes. |
| Auth0 | The [profile](https://auth0.com/docs/manage-users/user-accounts/user-profiles/user-profile-structure) includes user ID and blocking information. [Roles](https://auth0.com/docs/manage-users/access-control/configure-core-rbac/rbac-users/view-user-roles) and [permissions](https://auth0.com/docs/manage-users/access-control/configure-core-rbac/rbac-users/view-user-permissions) are separate. Verify tenant or organization membership, active status, one default role and resource-specific scopes. |
| Keycloak | The [Admin REST API](https://www.keycloak.org/docs-api/latest/rest-api/index.html) offers realm-scoped users, an enabled flag and effective client role mappings. Verify the realm-to-tenant and subject bindings, then apply client policy to select the default role and scopes. |
| Google Workspace | [Directory users](https://developers.google.com/workspace/admin/directory/reference/rest/v1/users) expose ID, customer ID and suspension status. [Role assignments](https://developers.google.com/workspace/admin/directory/reference/rest/v1/roleAssignments/list) describe administrative privileges. Verify the JWT subject and customer binding and supply independent application role and scope evidence. |

## Defaults for Paul to confirm

- What proves tenant membership for an issuer with no tenant concept?
  Require an explicit expected tenant even for a single tenant. The issuer
  must attest that exact value for each subject and it must match the
  grant. A configured string alone cannot replace evidence.
- Where should the separate lookup credential live? Require a read-only
  bearer token from a `MOKEQL_`-prefixed environment variable under the
  [#283 rules](283-api-source-hardening.md).
- Require an explicit, nonempty scope list for each allowed default role
  and the ordinary `x-mokeql-user-id` mapping. Keep preview off if either
  is unavailable.
- Apply the target checks to the operator too. The [#280 design](280-management-path-design.md#bind-two-independent-permission-checks)
  requires only tenant evidence from the issuer lookup for the operator.
  By default, `verify` also requires an active identity, an allowed default
  role, that role's scopes and a trusted user ID for the operator.
- Deny the identity if the reply includes `offline_access`, even when it
  also includes every required scope.
