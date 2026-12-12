# As built: Linux amd64 releases and startup failures

Under [ADR 0004](../../0004-rebrand-in-two-phases-keeping-apache-attribution.md) for [#204](https://github.com/pyowell/mokeql/issues/204).

The [release workflow](../../../../.github/workflows/release.yml) builds the
[production image](../../../../docker/production/Dockerfile) once on boat.
The archive takes the versioned binary, `LICENSE` and `NOTICE` from that
image. The image runs as UID and GID 65532. Both the image and the unpacked
binary must answer `/health` on the sample metadata. Only a tag push passes
the tested archive and its checksum to a separate job with release write
access. See [release instructions](../../../release.md).

A returned startup error used to print a diagnostic and let `main` return
success. The engine now exits 1 after tracing shuts down. The tracing utility
keeps the SDK provider so shutdown can flush buffered spans before exit.
The [binary regression test](../../../../crates/engine/tests/startup_failure.rs)
passes valid JSON of the wrong kind as metadata and checks the diagnostic
and process status.
