# Define a prompt and mount a skill

An `AgentPrompt` is a named template that a role can ask MokeQL to render.
An **argument** is an input declared by the template author. A **skill** is
the static file a client can read when the template needs no input. Both
come from the same subgraph object and use its `permissions.roles`.

## Try it

Add these two objects to a subgraph's `objects` array. This example uses
the existing `user` and `editor` roles in the
[example metadata](../../crates/engine/tests/mokeql_names/metadata.json).

```json
[
  {
    "kind": "AgentPrompt",
    "version": "v1",
    "definition": {
      "name": "catalog-guide",
      "description": "Browse the catalog.",
      "arguments": [{"name": "extra", "type": "string", "required": false}],
      "template": "---\nname: catalog-guide\ndescription: Browse the catalog.\n---\nRead the schema.{{extra}}\n",
      "permissions": {"roles": ["editor"]}
    }
  },
  {
    "kind": "AgentPrompt",
    "version": "v1",
    "definition": {
      "name": "weekly_report",
      "description": "Summarize articles for the week.",
      "arguments": [
        {"name": "week", "type": "string", "required": true},
        {"name": "top", "type": "integer", "required": true}
      ],
      "template": "For {{week}}, summarize the top {{top}} articles.",
      "permissions": {"roles": ["user", "editor"]}
    }
  }
]
```

To try the example from the repository root, save the array as
`prompts.json`. Use a local [stdio config](../mcp-stdio.md) for `editor`.
The following commands create example files in the current directory.

```sh
jq --slurpfile prompts prompts.json '.subgraphs[0].objects += $prompts[0]' \
  crates/engine/tests/mokeql_names/metadata.json > example-metadata.json
echo '{"version":"v4","definition":{"mode":{"noAuth":{"role":"editor","sessionVariables":{}}}}}' > editor.json
mokeql mcp-stdio --role editor --metadata-path example-metadata.json --authn-config-path editor.json <<'REQUESTS'
{"jsonrpc":"2.0","id":1,"method":"prompts/list","params":{}}
{"jsonrpc":"2.0","id":2,"method":"prompts/get","params":{"name":"weekly_report","arguments":{"week":"2026-12-07","top":"5"}}}
{"jsonrpc":"2.0","id":3,"method":"skills/list","params":{}}
{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"skill://catalog-guide/SKILL.md"}}
REQUESTS
```

The editor sees two prompts and one skill. Request 2 returns one user text
message, `For 2026-12-07, summarize the top 5 articles.` The client decides
what to do with the text. Rendering makes no query, connector call or model
call. The `user` role sees only `weekly_report` and has no skills capability.

## Declare and render arguments

- Names are case-sensitive. Use 1–128 ASCII letters, digits, `-`, `_` or
  `.` for prompt names. The path components `.` and `..` are reserved.
  All subgraphs share a namespace. Even names differing only by ASCII case
  conflict. Give each prompt a nonblank description of at most 1,024
  characters and a nonempty list of distinct, existing roles.
  [`response.maxDescriptionChars`](mokeql-kinds.md) limits the description
  by role across prompt, skill and resource descriptors. Keep frontmatter
  descriptions within that limit so they match the manifest.
- Omit `arguments` or supply up to 64 distinct declarations. Each has a
  `name`, a `type` and an explicit boolean `required`. Argument names match
  `[A-Za-z_][A-Za-z0-9_]*` and have at most 128 bytes.
- Write `{{argName}}` exactly. Repeat a placeholder to insert the value
  again. Write `{{{{` for literal `{{`. Each declaration needs at least one
  placeholder and each placeholder needs a declaration. At startup, invalid
  metadata stops loading with the object location and the reason.
- Every MCP argument value travels as a JSON **string**. The prompt list
  gives the expected type in each argument's description. Omit an optional
  argument to insert the empty string. Missing required, extra, repeated
  and mistyped arguments produce `-32602`.

| Type | Accepted string values |
| --- | --- |
| `string` | Any text within the size limits |
| `integer` | Decimal digits with an optional leading minus and no redundant leading zeros |
| `number` | A finite JSON number, including fractional and exponent forms |
| `boolean` | `"true"` or `"false"` |

Use `string` for dates. Substitution is literal, single-pass and JSON-escaped.
Inserted braces remain text. The only escape is `{{{{`. There are no
conditionals, loops, filters, partials, includes or executable expressions.
Templates and rendered text each have a 64 KiB UTF-8 limit before JSON
escaping. A `prompts/get` request also has a 512 KiB limit including its
envelope. The server never caches supplied arguments or rendered replies.

## Read a skill

Files have no argument channel. A prompt with **any required argument**
appears only in `prompts/list` and `prompts/get`. Each other visible prompt
yields one `skill://<name>/SKILL.md` resource. Its manifest uses the prompt's
name and description. Its exact file bytes are the rendering with all
optional arguments absent. Put matching YAML frontmatter in the template,
as above, for clients that parse it. For portable Agent Skills names, use
1–64 lowercase ASCII letters and digits with single interior hyphens.
MokeQL preserves names and adds no wrapper to the file.

The [pinned mcpfs client](../research/0218-mcpfs-skills.md) checks
`capabilities.extensions["io.modelcontextprotocol/skills"]`, calls
`skills/list` and reads the file through `resources/read`. A client can
also use `skills/get` with the same `uri` to read a single manifest.
The example mounts at both `skills/catalog-guide/SKILL.md` and
`resources/skill/catalog-guide/SKILL.md`. Both paths contain the same bytes.

Modern `server/discover` and legacy `initialize` advertise only what the
role can use. Modern HTTP requires the usual version, method and `_meta`
fields. Set `Mcp-Name` to the prompt name on `prompts/get` and to the exact
URI on `resources/read`. The stdio example uses the legacy envelope.

Author text for everyone in the role list. Tool visibility does not grant
access to a prompt or restrict what its author writes. Hidden and unknown
names and URIs receive identical errors. Prebuilt discovery, list and file
results are private to the role. No prompt adds per-session state.
