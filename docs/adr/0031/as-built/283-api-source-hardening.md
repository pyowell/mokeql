# As built: API entitlement source hardening

[ADR 0031](../../0031-mandatory-entitlement-stage.md) · [#283](https://github.com/pyowell/mokeql/issues/283)

## Credential and destination checks

The [metadata loader](../../../../crates/mokeql-metadata/src/entitlements.rs)
checks the credential reference and literal address before reading the
environment. The same validation runs on reload. A static diagnostic
identifies the failed rule without including the supplied name, token or
endpoint. A rejected candidate leaves the published generation in place.
Only the test-only loopback constructor pairs HTTP with a synthetic token.

[reqwest 0.12.28](https://docs.rs/reqwest/0.12.28/src/reqwest/async_impl/client.rs.html#436-454)
passes its resolver to [hyper-util 0.1.20](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/connect/http.rs.html#514-558).
The connector strips IPv6 brackets and connects directly to IP literals,
so the parsed URL needs a separate address check. For names, the connector
can [try later answers](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/connect/http.rs.html#763-790)
and [race address families](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/connect/http.rs.html#950-987).
For each new connection to a name, the [API adapter](../../../../crates/engine/src/state/entitlements/api.rs)
filters the system resolver's answers and returns only approved socket
addresses from that lookup. A second lookup could return different
addresses. Empty and failed lookups yield the same bounded denial.
Connection reuse, the entitlement stage and the cache are unchanged.

The [transport logs the destination before resolution](https://docs.rs/reqwest/0.12.28/src/reqwest/connect.rs.html#929).
The adapter suppresses tracing events while polling its HTTP lookup. A
subprocess test enables transport debug logging, checks a denied response
for disclosure and verifies that logging resumes outside the lookup.

The [resolver](https://docs.rs/reqwest/0.12.28/src/reqwest/dns/resolve.rs.html#20-34)
receives a name and returns socket addresses. An explicit URI port
[takes precedence](https://docs.rs/hyper-util/0.1.20/src/hyper_util/client/legacy/connect/http.rs.html#990-997).
Otherwise the connector keeps a nonzero answer port and replaces zero with
the scheme default (443 for HTTPS).

## Metadata addresses and private access

After checking native IPv6 loopback and unspecified addresses, the policy
uses [`Ipv6Addr::to_ipv4`](https://doc.rust-lang.org/std/net/struct.Ipv6Addr.html#method.to_ipv4)
to apply IPv4 exclusions to mapped and compatible forms alike.

- The [IPv4 link-local range](https://www.iana.org/assignments/iana-ipv4-special-registry)
  covers `169.254.169.254` for [EC2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html),
  [Azure](https://learn.microsoft.com/en-us/azure/virtual-machines/instance-metadata-service)
  and [Compute Engine](https://docs.cloud.google.com/compute/docs/metadata/querying-metadata),
  plus [ECS task metadata](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/task-metadata-endpoint-v2.html)
  at `169.254.170.2` and [EKS Pod Identity](https://docs.aws.amazon.com/eks/latest/userguide/pod-identities.html)
  at `169.254.170.23`.
- [AWS reserves `fd00:ec2::/32`](https://docs.aws.amazon.com/vpc/latest/userguide/subnet-route-tables.html)
  for services including EC2 metadata (`fd00:ec2::254`) and EKS Pod Identity
  (`fd00:ec2::23`). Compute Engine also uses `fd20:ce::254` on IPv6-only
  instances. All three fall in [unique-local `fc00::/7`](https://www.iana.org/assignments/iana-ipv6-special-registry),
  outside link-local `fe80::/10`.
- [Alibaba Cloud ECS metadata](https://www.alibabacloud.com/help/en/ecs/user-guide/view-instance-metadata)
  uses `100.100.100.200` in [shared address space `100.64.0.0/10`](https://www.rfc-editor.org/rfc/rfc6598.html#section-7).
  An RFC 1918 check alone misses it.

## Defaults for Paul to confirm

- Require the case-sensitive `MOKEQL_` prefix on `bearerToken.valueFromEnv`.
  Operators with other names must update both the environment and metadata.
- Block private, loopback, link-local, unspecified, multicast, IPv4 limited
  broadcast and the cloud destinations above. Also block CGNAT by default
  and with private access enabled.
- Default [`source.api.allowPrivateAddresses`](../../../metadata/entitlement-provider.md#api-example)
  to false. True permits only RFC 1918 and ULA in addition to the default
  destinations, with the cloud exclusions above. There is no metadata
  setting to allow cloud metadata, link-local or loopback access.
