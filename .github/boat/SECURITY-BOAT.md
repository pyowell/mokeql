# Security rules for boat

boat's servers are in the EU. A sandbox is someone else's machine.

1. Never sync `.env` files or secrets to boat. Exclude them, and use only short-lived/test credentials there, never production keys.
2. On VMs, use fine-grained GitHub tokens limited to the one repo, never a personal login.
3. Keep the boat API key in the keychain or a secrets manager, never in repos or agent instruction files.
4. Use `boat host` public links only for throwaway previews, and close them afterward.
5. Stop or delete VMs when a job ends, and set a spending cap.
6. boat servers are EU-only, so no real student, customer or production data and no real database contents or connection strings go there. Use synthetic or sanitized test data, and confirm data-residency rules first.

How this repository keeps them:

- `.github/boat/run` refuses a worktree holding a file that looks like a secret or real data (rules 1, 6). That covers:
  - `.env*`, and `.envrc` files other than the tracked root loader
  - keys and certificates
  - `.npmrc`, `.netrc` and `.pgpass`
  - credentials, `secrets*` and service-account JSON
  - database files and dumps
  - anything under `ws/`, the ignored folder for local helper files

  `.gitignore` excludes the same files, and `boat push` sends only what git tracks or does not ignore. Add any new private path to both.
- Sandboxes start with `--no-env`: no stored secrets, no GitHub login (rules 1, 2). The code is pushed to them; they need no GitHub access.
- `run` deletes its sandbox on exit, failure or interrupt, and gives it a TTL as a backstop. Check `boat list` for leftovers (rule 5).
- CI jobs get only GitHub's per-job token, which is read-only except for `issues: write` on the nightly's report. No workflow uses a repository secret.
- The repository is public, so every boat job runs only for this repository's own branches: `github.event.pull_request.head.repo.full_name == github.repository` on pull requests, and `github.repository == 'pyowell/mokeql'` elsewhere. No workflow uses `pull_request_target`. A pull request from a fork never reaches a boat runner.
- The test data here is synthetic: the Chinook sample database, and the connector fixtures under `crates/*/tests` and `static/`.
