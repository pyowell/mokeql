# How the pinned mcpfs discovers a skill

Source review for [#218](https://github.com/pyowell/mokeql/issues/218), 2026-12-12.
[`cargo xtask mcpfs`][pin] [checks out and builds][locked] OpenAI mcpfs
`48b359f59fb58b7d679594d42dadaa205fd2e62c` with [rmcp 3.6.0][sdk].

**A file alone cannot prove extension discovery.** The pin [mirrors any listed
`skill://` resource under `skills/`][paths]. Only the [server capability][catalog]
triggers `skills/list`. [Prompts have no filesystem mapping][mount].

**Mapping for #218.** Each [role-visible][roles] `AgentPrompt` with zero
required arguments also yields one skill. Render omitted optional arguments as
empty strings. A prompt with any required argument stays prompt-only, like
[the spec’s weekly report][mapping]. Omit the skills extension for a role with
no eligible prompts.

## What travels on the wire

- On [HTTP and stdio][connect] the pin tries **2026-07-28** `server/discover`
  first, as [observed on HTTP in #107][prev]. [Legacy detection or timeout][auto]
  can lead to **2025-11-25** `initialize`. rmcp takes server capabilities from
  either [discover][peer2] or [initialize][peer1].
- [Modern requests][modern] carry `params._meta` with
  `io.modelcontextprotocol/protocolVersion` and
  `io.modelcontextprotocol/clientCapabilities`. **The pin sends `{}` for client
  capabilities.** Its [handler][handler] inherits [rmcp’s default][defaults]
  [configuration][config] with [every capability omitted][caps].
  [Discovery][discover] includes client info. [Subsequent calls][context] add
  `progressToken`, including [custom requests][custom]. A client opt-in
  requirement would suppress skills discovery.
- [Extension maps][negotiation] live at `result.capabilities.extensions` on
  the server and `params._meta["io.modelcontextprotocol/clientCapabilities"].extensions`
  on the modern client. [Legacy initialization][init] uses
  `params.capabilities.extensions` on the client. Both legacy maps are optional
  conventions outside the [2025 schema][legacycaps]. The [Skills beta][beta]
  specifies 2026-07-28 and later.
- [Modern HTTP][http] mirrors the version and method in `MCP-Protocol-Version`
  and `Mcp-Method`. Compare [decoded][decode] `Mcp-Name` with `params.name` for
  `prompts/get` and `params.uri` for `resources/read`. [Neither skills method
  requires it][names]. A [header mismatch][validation] gives HTTP 400, `-32020`.

## Prompts and skills

[Legacy][legacycaps] and [modern][pcaps] servers advertise `capabilities.prompts`.
The [2025-11-25][prompts1] and [2026-07-28][prompts2] schemas agree on these shapes.

- `prompts/list` returns paginated `prompts[]` with `name`, optional description
  and optional `arguments[]`. An argument needs a name. Its title, description
  and boolean `required` are optional. Neither schema defines a type field.
- `prompts/get` takes `name` and an optional `arguments` object with **string
  values only**. [#218](https://github.com/pyowell/mokeql/issues/218) requires
  type checks and rejection of extra or repeated keys. A complete result
  requires `messages[]` and may include `description`. Each message has a `user` or
  `assistant` role and one content block, e.g. `{"type":"text","text":"Review sales."}`.
  [Legacy][pold] and [modern][pnew] guidance recommends `-32602` for unknown
  names or missing required arguments.

[Skills beta][beta] requires server `resources` support. For static files
the pinned client needs the following members in `result.capabilities`.

```json
{
  "resources": {"listChanged": false},
  "extensions": {"io.modelcontextprotocol/skills": {"directoryRead": false}}
}
```

**Keep the explicit `false`.** After listing, [line 700][directoryflag]
indexes `settings["directoryRead"]` directly. Each [extension value][map]
is a [JSON object map][object]. An empty settings object panicked with
`no entry found for key` in both tool modes and on a single-skill stdio
mount. The explicit flag disables directory reads.

The [pin lists tools, resources and skills concurrently][catalog] when
advertised. [Its extension requests][methods] cover only listing and optional
directory reads.

| Method | Request and result |
| --- | --- |
| [`skills/list`][ls] | The [pin][paging] starts with just `params._meta` on modern MCP, reads `result.skills[]` and follows each string `nextCursor` as `params.cursor`. No prompt arguments. |
| [`skills/get`][get] | **Required even though this mount skips it.** `params.uri` names the full `SKILL.md`. [`result.skill`][getrules] is the same entry, with no pagination. |
| [`resources/list`][resources] | List the role’s [resource descriptors][descriptor] in `result.resources[]`. For a skill use its URI, [frontmatter name and description, `mimeType: "text/markdown"`][rmeta] and byte size. |
| [`resources/read`][resourceread] | Opening the file passes only its URI plus request metadata. Return one `contents` item with `uri`, `mimeType` and the entire file as `text`. The [pin][read] converts text to UTF-8, decodes a single blob, or serializes multiple items as JSON, then verifies size and digest. |
| [`resources/directory/read`][dir] | The pin walks only `"resources":"dynamic"` roots with `directoryRead: true`. This method is unnecessary for static files. |

Modern successes here use [`resultType: "complete"`][result].
[Discovery, lists and resource reads][hints], [skills/list][ls] and
[skills/get][getrules] carry [`ttlMs` ≥ 0 and `cacheScope: "private"`][scope]
for role-dependent data. `prompts/get` has no caching requirement. Keep
rendered user input out of caches and preserve [legacy result shapes][legacy].
Unknown skill URIs give [`-32602`][missing]. For missing resources [legacy MCP
suggests `-32002`][oldmissing], while [MokeQL already uses `-32602`][legacyerror].

## One static file

This [skill entry][entry] describes 72 UTF-8 bytes including frontmatter and a
final LF. The [manifest][static] includes every file exactly once. The [pin
checks][manifest] the literal `/SKILL.md` suffix, presence of that URI, the
directory prefix of each URI, unsigned byte size and [raw file digest][digest]
(`sha256:` plus 64 lowercase hex digits).

```json
{
  "uri": "skill://sales-guide/SKILL.md",
  "frontmatter": {"name": "sales-guide", "description": "Explain sales."},
  "resources": [{
    "uri": "skill://sales-guide/SKILL.md",
    "size": 72,
    "digest": "sha256:7ff3f523d2e2748f84b9a2457cdfe5fdb9433fd4be3fd7be84e62481a9e52c71"
  }]
}
```

```markdown
---
name: "sales-guide"
description: "Explain sales."
---
Review sales.
```

The [JSON frontmatter][front] must match the YAML fields. The pin [stores it
as an attribute][attr] and [checks bytes][read] without parsing YAML.
[Agent Skills][format] requires a 1–64 character lowercase alphanumeric name
with optional single interior hyphens, matching the [parent directory][address],
and a nonempty description of at most 1,024 characters. Uppercase letters and
underscores can survive [mcpfs path encoding][encode] yet violate the skill
format. Case folding or replacing underscores can merge distinct prompt names.

## What proves the mount

Use [fresh mounts][transport] per role in both tool modes, separate from
reference traffic. The [original HTTP recorder][record] captures neither
the discovery response nor the resource URI. For the allowed role verify the
declaration, successful `skills/list`, and `resources/read` for the precise URI.
Check known bytes at `skills/sales-guide/SKILL.md` and
`resources/skill/sales-guide/SKILL.md`. They are [hard links sharing a cache][cache]
with [mode 0400][modes], so one read can cover both. A [manifest alone][paths]
also adds the resource path. Including the file in `resources/list` preserves
the [test’s exact file set][reference]. Other schemes appear under
[`skills/~scheme/<scheme>/…`][paths]. Check [context and glossary][cards]
under `resources/mokeql/context/` and `resources/mokeql/glossary/` too.

For a role with zero skills, expect no declaration, no `skills/list` and no
skill paths. Look up the exact URI in the [per-role catalog][roles] without
resolving path segments. Exercise guessed names and URIs separately, including
roles with identical tools. Hidden and unknown items must give the same error
([#218](https://github.com/pyowell/mokeql/issues/218)).

[pin]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/xtask/src/main.rs#L1036-L1044
[locked]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/xtask/src/main.rs#L1156-L1198
[sdk]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/Cargo.lock#L1050-L1053
[mapping]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/docs/spec/11-metadata-kinds.md?plain=1#L81-L97
[roles]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/docs/spec/12-permissions.md?plain=1#L5-L9
[connect]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L281-L322
[auto]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/service/client.rs#L861-L904
[prev]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/docs/adr/0016/as-built/107-mcpfs.md?plain=1#L17-L21
[negotiation]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/extensions/overview.mdx?plain=1#L200-L275
[init]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2025-11-25/schema.ts#L255-L285
[legacycaps]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2025-11-25/schema.ts#L381-L422
[peer1]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model.rs#L1427-L1437
[peer2]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model.rs#L1574-L1585
[modern]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/index.mdx?plain=1#L366-L386
[handler]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L40-L61
[defaults]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/handler/client.rs#L277-L279
[config]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model.rs#L1602-L1610
[caps]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model/capabilities.rs#L174-L195
[discover]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/service/client.rs#L1038-L1086
[context]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/service.rs#L869-L882
[custom]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model/serde_impl.rs#L404-L428
[http]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L250-L297
[decode]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L496-L514
[validation]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/basic/transports/streamable-http.mdx?plain=1#L586-L609
[names]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/transport/common/mcp_headers.rs#L20-L46
[prompts1]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2025-11-25/schema.ts#L927-L1035
[prompts2]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1567-L1708
[pold]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2025-11-25/server/prompts.mdx?plain=1#L269-L279
[pnew]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/prompts.mdx?plain=1#L324-L340
[pcaps]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/prompts.mdx?plain=1#L41-L64
[result]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L223-L236
[hints]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/utilities/caching.mdx?plain=1#L11-L22
[scope]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1082-L1111
[legacy]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/docs/adr/0016/as-built/106-client-era.md?plain=1#L9-L12
[beta]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L25-L67
[catalog]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L667-L707
[directoryflag]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L695-L701
[map]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model/capabilities.rs#L28-L32
[object]: https://github.com/modelcontextprotocol/rust-sdk/blob/74d789515fdee63ef46a1635b801364aad6695e4/crates/rmcp/src/model.rs#L41-L43
[methods]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/catalog_result.rs#L10-L27
[paging]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L325-L405
[ls]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L347-L356
[get]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L358-L414
[getrules]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L445-L464
[dir]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L572-L624
[manifest]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L464-L516
[static]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L223-L244
[digest]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L478-L483
[front]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L206-L212
[entry]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L139-L186
[format]: https://github.com/agentskills/agentskills/blob/83021e2be457a9b6679148719c1f6074f0ad975e/docs/specification.mdx?plain=1#L19-L95
[address]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L80-L108
[attr]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L552-L570
[read]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/mcp.rs#L723-L783
[resources]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/resources.mdx?plain=1#L74-L81
[rmeta]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L120-L129
[resourceread]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2026-07-28/server/resources.mdx?plain=1#L135-L175
[descriptor]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/schema/2026-07-28/schema.ts#L1442-L1475
[oldmissing]: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/1df64b25288f208a4a5f82558f968197053e2cf2/docs/specification/2025-11-25/server/resources.mdx?plain=1#L384-L399
[missing]: https://github.com/modelcontextprotocol/ext-skills/blob/c040fe23ec084fbb540390f994a50c8c75e72f7b/specification/beta/skills.mdx?plain=1#L872-L881
[legacyerror]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/crates/mcp/src/handle/legacy.rs#L182-L195
[paths]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/tree.rs#L288-L317
[encode]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/tree.rs#L106-L165
[modes]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/vfs/src/lib.rs#L261-L281
[cache]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md?plain=1#L168-L174
[mount]: https://github.com/openai/mcpfs/blob/48b359f59fb58b7d679594d42dadaa205fd2e62c/README.md?plain=1#L110-L127
[reference]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/crates/engine/tests/mcpfs.rs#L437-L478
[record]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/crates/engine/tests/mcpfs.rs#L1099-L1133
[transport]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/crates/engine/tests/mcpfs.rs#L307-L363
[cards]: https://github.com/pyowell/mokeql/blob/85149aeaf49004ff036c2e9559d2267c152e0c91/crates/mcp/src/cards.rs#L1-L16
