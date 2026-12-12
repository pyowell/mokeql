<!-- MokeQL modified this upstream file: rewritten for MokeQL (DCO sign-off, upstream syncs) -->
# Contributing to MokeQL

Thanks for your interest in MokeQL. This guide covers how to propose changes,
the sign-off we require, and how we keep up with upstream Hasura v3.

## Developer Certificate of Origin (DCO)

Every commit must be signed off under the
[Developer Certificate of Origin](https://developercertificate.org/). Sign off
by committing with `-s`:

```sh
git commit -s -m "engine: describe your change"
```

This adds a `Signed-off-by: Your Name <you@example.com>` line, which certifies
that you wrote the change or otherwise have the right to submit it under the
project's license (Apache-2.0). To fix a commit you forgot to sign off, run
`git commit --amend -s` (or `git rebase --signoff` for several commits).

**There is no CLA.** The DCO sign-off is all we ask for.

## Proposing changes

1. For anything larger than a small fix, open an issue first to discuss the
   idea, especially changes to metadata formats or public behavior.
2. Fork the repository and create a branch from `main`.
3. Keep each pull request focused on one change. Include tests where it makes
   sense, and note any latency impact: speed is the project's north star.
4. Run `cargo fmt --all` before pushing.
5. Open a pull request against `main`, with every commit signed off.

### Builds are verified in CI

You don't need to run heavy local builds before opening a pull request. CI
(`.github/workflows/ci.yml`) runs `cargo fmt --check`, `cargo check` and
`cargo clippy` across the whole workspace on every push and pull request.

## Syncing with upstream Hasura v3

This repository was created with `git subtree split --prefix=v3` from
[hasura/graphql-engine](https://github.com/hasura/graphql-engine), so `main`
carries the upstream v3 history with `v3/` as the repository root. The
`upstream` remote points at the full upstream repository:

```sh
git remote add upstream https://github.com/hasura/graphql-engine.git
```

To see which upstream v3 commits are not yet in `main`, run:

```sh
scripts/sync-upstream.sh            # compare against upstream master
scripts/sync-upstream.sh --since 2026-12-01   # only commits after a date
```

The script fetches upstream into a cached bare clone under
`~/.cache/mokeql/upstream.git` (override with `MOKEQL_UPSTREAM_CACHE`),
re-runs the subtree split, and lists candidate commits. It never modifies
`main` or your working tree. Commits are matched by patch-id (`git cherry`) and
by subject, because once MokeQL changes files (rebranding, new features)
upstream and MokeQL commit hashes diverge and some patches will no longer match
exactly. Review the list and cherry-pick what you want onto a branch:

```sh
git switch -c sync/upstream-YYYY-MM-DD main
git cherry-pick -x <sha>...
```

The split commits stay in the cached clone, so the SHAs the script prints can
be cherry-picked after `git fetch ~/.cache/mokeql/upstream.git mokeql-v3-split`.
Use `-x` so the upstream origin of each commit is recorded.

## Development setup

To run the engine on your own server, see the [self-hosting guide](docs/self-hosting.md).

### Getting started

#### Using Docker

Start a development container (which includes NDC agents for testing):

```
docker compose run --build --rm dev_setup bash
```

#### Without Docker

You will need to install some packages:

- The Rust compiler
- `protobuf-compiler`

For development, you may need to install some additional tools such as
`nextest`. See the [Dockerfile](Dockerfile).

#### Building the source

If the dependencies are correctly installed as above, you should now be able to
run

```
cargo build
```

The engine binary is `mokeql` (`cargo run --bin mokeql -- --help` lists its
options). To run it you need an OpenDD metadata file and an NDC data connector;
`docker compose up` starts the engine with a Postgres connector, and the
[justfile](justfile) has recipes for local runs and tests.

### Installing project dependencies with Nix

We maintain a [Nix Flake](flake.nix) that will install all of the project
dependencies required to work on `v3-engine`.

To use it:

1. [Install Nix](https://github.com/DeterminateSystems/nix-installer)
2. Run `nix develop` in the project root. This starts a new shell which exposes
   the Nix project dependencies on your `$PATH`, and can be exited with `exit`.
3. Type `echo $IN_NIX_SHELL` to confirm you're in a Nix shell. It should print
   "impure".
4. Run `which rustc` to verify that the Rust compiler is being provided by Nix.
   You should see a path starting with `/nix/store/` and ending in `/bin/rustc`.

We also supply configuration for [direnv](https://direnv.net/) to allow
autoloading the Nix dependencies upon entering the project folder.

To use this:

1. Install direnv:
1. [Install the direnv program](https://direnv.net/docs/installation.html)
1. [Add the direnv hook to your shell](https://direnv.net/docs/hook.html)
1. Open a new terminal
1. `cp .envrc.local.example .envrc.local`
1. Run `direnv allow`
1. Nix should now install project dependencies and put them in your `$PATH`
   whenever you enter the project folder.
1. Type `echo $IN_NIX_SHELL` to confirm you're in a Nix shell. It should print
   "impure".
1. Run `which rustc` to verify that the Rust compiler is being provided by Nix.
   You should see a path starting with `/nix/store/` and ending in `/bin/rustc`.

### Unstable features

When starting the engine, you can use the `UNSTABLE_FEATURES` env var to enable
work in progress features. Currently available:

- `enable-boolean-expression-types` - allow the new `BooleanExpressionType`
  metadata kind

### Additional Reading

- [Architecture](docs/architecture.md)
- [Roles and Annotations](docs/roles-and-annotations.md)
- [Errors](docs/errors.md)
