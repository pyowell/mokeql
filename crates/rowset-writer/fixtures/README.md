# rowset-writer fixtures

Connector responses the tests and benches of `crates/rowset-writer` read.

- `recorded/*.json`: response bodies of ndc-postgres (the `postgres_connector_ndc_v01` service of `docker-compose.yaml`, on the Chinook data), recorded once on 2026-12-07 for the requests in `requests/` with the same name. They are a JSON array of `RowSet`s, as `/query` returns them.
- Small hand-written `RowSet`s for what the Chinook data has no example of (global IDs, commands and their forwarded headers, bad responses) are in `tests/write.rs`, modelled on the custom connector's responses in the engine's tests (`crates/custom-connector`).

`requests/` are NDC v0.1 query requests written by hand to return what the engine asks for on the named query; the output shapes the tests and benches build for them are in `benches/support/inputs.rs` and `tests/write.rs`.

To record again, on a boat sandbox with this worktree pushed (`CLAUDE.md`, "For several commands on one sandbox"):

```bash
docker compose -f docker-compose.yaml up -d postgres postgres_connector_ndc_v01
mkdir -p out
for f in crates/rowset-writer/fixtures/requests/*.json; do
  curl -sS -X POST localhost:8080/query -H 'content-type: application/json' \
    --data @"$f" -o "out/$(basename "$f")"
done
```

then copy `out/` back with `boat files get` and delete the sandbox.
