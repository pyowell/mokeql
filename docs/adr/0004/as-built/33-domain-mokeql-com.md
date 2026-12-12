# As built: `mokeql.com` for JWT claims and JSON Schema IDs

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md). Paul chose `mokeql.com` on Dec 12, 2026 in [#33](https://github.com/pyowell/mokeql/issues/33).

The single `domain!()` literal in `mokeql-brand` now gives the example JWT config `claims.jwt.mokeql.com`, metadata definitions the base `https://mokeql.com/jsonschemas/metadata/`, and `EnvironmentValue` the ID `https://mokeql.com/jsonschemas/EnvironmentValue`. JWT configs still specify their claims location explicitly.

Regenerate the three golden schemas for metadata, auth config and query usage analytics from the repository root with

```sh
UPDATE_GOLDENFILES=1 cargo test --locked -p open-dds -p hasura-authn -p query-usage-analytics \
  --lib -- --exact tests::test_metadata_schema tests::test_auth_config_schema tests::test_json_schema
```

Only the domain changed in 277 schema IDs and one example claims location. The JWT test token and the converter's expected `auth_config.json`, `schema_refs.json` and `report.txt` now use the same domain.

Both signed RS256 benchmark tokens also carried the old namespace. We regenerated them with fresh test keys of the same sizes (2048 and 3072 bits), keeping all other claims unchanged. Only the signed tokens and public keys are stored. Run `cargo test --locked -p hasura-authn-jwt --bench jwt_verify -- --test` to verify both fixtures without timing them.
