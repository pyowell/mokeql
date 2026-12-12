# Release MokeQL for Linux amd64

## Cut a release

1. In GitHub Actions, choose **Release → Run workflow** on the commit's branch.
   This dry run builds the [production image](../docker/production/Dockerfile),
   checks its health and tests the unpacked archive. It publishes nothing,
   even when run manually on a tag.
2. After the dry run passes, tag the tested commit. Replace the example version
   and commit below. A push of a `v*` tag publishes a GitHub release and
   starts the separate performance workflow. Use a new version each time.
   Before any public announcement, confirm the review of `NOTICE` and the
   MokeQL name in [#43](https://github.com/pyowell/mokeql/issues/43).

   ```sh
   version=v3.0.0
   commit=REPLACE_WITH_TESTED_COMMIT
   git tag -a "$version" "$commit" -m "MokeQL $version"
   git push origin "refs/tags/$version"
   ```

3. Check the [release](https://github.com/pyowell/mokeql/releases) for
   `mokeql-<tag>-linux-amd64.tar.gz` and `SHA256SUMS`. The archive contains
   `mokeql`, `LICENSE` and `NOTICE`. The workflow does not push a container image.

## Verify a download

In an empty directory on Linux amd64, set the published tag and run

```sh
version=v3.0.0
archive="mokeql-$version-linux-amd64.tar.gz"
gh release download "$version" -R pyowell/mokeql -p "$archive" -p SHA256SUMS
sha256sum --check SHA256SUMS && tar -xzf "$archive"
./mokeql --version
```

Expect `OK` for the archive and `mokeql` followed by the tag.
The checksum checks file integrity. It is not a signature.

## Build and run the image

From the repository root at the same tag, with `version` set as above,
mount your metadata and authentication configuration read-only. Both
files must be readable by UID 65532.

```sh
docker build -f docker/production/Dockerfile --build-arg RELEASE_VERSION="$version" \
  -t "mokeql:$version" .
docker run --rm -p 127.0.0.1:3000:3000 -v "$PWD/config:/config:ro" \
  "mokeql:$version" --metadata-path /config/metadata.json \
  --authn-config-path /config/auth_config.json
```

Check `curl -fsS http://127.0.0.1:3000/health`. To change the internal
port, set the container's `PORT` environment variable so the server and
health check agree, and adjust the port mapping.
