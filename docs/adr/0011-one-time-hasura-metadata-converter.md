---
status: accepted
---

# A one-time converter migrates metadata written for Hasura; the engine accepts no old names

MokeQL accepts only `x-mokeql-*` names ([ADR 0003](0003-x-mokeql-headers-only.md)), so metadata written for Hasura stops matching: permissions reference `x-hasura-*` session variables, and auth settings name Hasura claims and namespaces. Paul decided migrating from Hasura is a use case (Dec 5, 2026, [#34](https://github.com/pyowell/mokeql/issues/34)). Rather than aliases in the engine, which would put compatibility code on every request, MokeQL ships a one-time converter, `mokeql migrate` (Rust), that rewrites those names in a copy of the metadata and reports every change and anything it could not convert. The engine still accepts no old names, and the metadata build warns about any `x-hasura-*` session variable left in permissions. The converter takes its target names from `crates/mokeql-brand`, so it follows the phase A renames, including the domain placeholder until Paul picks a domain ([#33](https://github.com/pyowell/mokeql/issues/33)).

Spec: [08 Rebranding](../spec/08-rebranding.md). Build: [Build mokeql migrate: a one-time converter of Hasura metadata to MokeQL names](https://github.com/pyowell/mokeql/issues/46).

## Notes as built

- [As built: `mokeql migrate`, the one-time metadata converter](0011/as-built/46-mokeql-migrate.md)
