# As built: `.github/boat/run` reports boat's own failures as infrastructure (#121, #71)

Under [ADR 0005: the north star is client-observed end-to-end latency](../../0005-north-star-is-client-observed-end-to-end-latency.md), which runs every build, test and benchmark on boat. Tickets [#121](https://github.com/pyowell/mokeql/issues/121) (`run` exits 1 within a second with no message) and [#71](https://github.com/pyowell/mokeql/issues/71) (a boat control-plane error looks like a failing check). Besides this note and its index line, only `.github/boat/run` and `.github/boat/README.md` change: no engine code, no workflow.

## What changed

- **`boat new` fails (#121).** The old line `id="$(boat new … | jq … 'select(.event=="ready")…')"` ran under `set -euo pipefail`: when `boat new` failed, jq dropped its error object and `set -e` exited 1 before the script's own message. Now `run` keeps `boat new`'s output, takes the id from the `ready` event, and when none comes prints that output (boat's reason) with "infrastructure, not a product failure" and exits **4**, as the old message meant to. Any sandbox the output names (a `created` event before the failure) is deleted. A `boat new` that exits non-zero after `ready` is reported and the run goes on, since the sandbox exists (before, `set -e` exited and left it to its TTL).
- **boat fails mid-run (#71).** The command's output still streams through the same jq filter, and is also kept in a temporary file (removed by cleanup). When `boat exec` exits non-zero, `run` reads the frames: if no `exit` frame brought an exit code, and boat sent an `error` frame (`{"type":"error",…}` as boat's stream documents it, or a bare `{"error":"box_direct_failed",…}` as #71 saw) or an `exit` frame without a code (status `lost`), it prints "boat failed while the command ran … infrastructure, not a product failure" and exits **75** (sysexits' `EX_TEMPFAIL`: retry). A failed `boat push` exits 75 the same way, with what it printed. Anything else keeps boat's status, which is the command's.
- **Cleanup checks the sandbox is gone (#71).** After `boat delete`, `run` reads `boat list --all --json`; while the sandbox is still listed, or the list cannot be read, it deletes and looks again, three tries 5 s apart, and a second Ctrl-C does not stop it. If it is still not shown gone, it prints two lines starting `!!!` (saying whether the delete answered ok, and whether the list still shows it, could not be read, or has more than one page) with the command to delete it by hand. The exit status stays the command's. A deleted sandbox drops out of `boat list --all` (boat has no "deleted" state; checked against a real listing, whose shape `{pageInfo, sandboxes: [{id, state, …}]}` the stub copies).
- **README.** `.github/boat/README.md`, "What `run`'s exit status means", lists every status: the command's, 2, 3, 4, 6, 8, 75, 130.

The command's own result is unchanged, byte for byte: when the command ran to its end (an `exit` frame with a code, or no boat error at all), stdout, stderr and the exit status are exactly what main's script gives (dry run below). The one added call on that path is a `boat list` after the delete, about a second; it spends no sandbox start.

It stays shell. [ADR 0002](../../0002-rust-only.md) sends repository tasks longer than a line of shell to `cargo xtask`, but `run` is what carries `cargo` to boat, so it cannot need a local Rust build (`CLAUDE.md`: no `cargo build` on a developer's machine), and it was shell already.

## Dry run with a stub `boat`

Dec 11, 2026, on macOS's bash 3.2 (the oldest bash `run` meets). No test of this exists in the repository (there is no shell-test convention, and ADR 0002 above), so it is a documented manual dry run. The driver builds, for each scenario, a temporary repository holding `run`, `starts-left` and `wait-for-restore`, with a single commit, no `origin`, and no committer identity in any git config (`GIT_CONFIG_GLOBAL=/dev/null`; its own commit passes `-c user.name -c user.email`). It runs `.github/boat/run cargo xtask pr` there with an empty environment, `HOME` in the temporary folder (so `~/.local/bin/boat` cannot be found), and `PATH` starting with a folder that holds the stub `boat` below and a `sleep` that returns at once. It ran once with this branch's script and once with main's (`old`), and compared their output.

| Scenario (stub behaviour) | main | this branch | Output |
| --- | --- | --- | --- |
| `pass`: command exits 0 | 0 | 0 | identical |
| `cmd-fails`: `exit` frame, code 1 | 1 | 1 | identical (bar the seconds in "deleted after") |
| `cmd-fails-101-no-exit-frame`: boat exits 101, no frame | 101 | 101 | identical |
| `cmd-exits-75`: the command itself exits 75 | 75 | 75 | identical, no infrastructure message |
| `error-then-exit`: `error` frame, then `exit` frame code 2 | 2 | 2 | identical |
| `new-fails`: `boat new` prints `{"error":"no_ready_machine",…}`, exits 1 | 1, no message | **4** | boat's error object, "infrastructure, not a product failure" |
| `new-fails-silent`: `boat new` prints nothing, exits 1 | 1, no message | **4** | "(nothing)" |
| `new-fails-after-create`: `created` event, then an error | 1, sandbox left | **4** | the half-made sandbox is deleted and checked gone |
| `new-nonzero-after-ready`: `ready`, then `boat new` exits 3 | 3, sandbox left | 0 | "boat new exited 3 after sandbox … was ready; going on" |
| `push-fails` | 1 | **75** | what `boat push` printed |
| `error-frame`: `{"type":"error","error":"box_unresponsive",…}` mid-stream | 1 | **75** | "boat failed while the command ran" |
| `error-frame-untyped`: `{"error":"box_direct_failed",…}` (#71's frame) | 1 | **75** | same |
| `exit-lost`: `exit` frame, status `lost`, no code | 1 | **75** | same |
| `delete-fails`: every delete fails, list still shows it | 0, "Delete … by hand" then "deleted" | 0 | `!!!` lines: delete failed every time, list still shows it |
| `delete-fails-once`: first delete fails | 0 | 0 | second try; normal "deleted after" line |
| `delete-fails-list-fails`: delete and list both fail (HTTP 500) | 0, "… by hand" then "deleted" | 0 | `!!!` lines: list could not be read |
| `list-paged`: the list has more pages and does not show it | 0 | 0 | `!!!` lines: more than one page, could not be checked |
| `interrupt`: Ctrl-C while the command runs | 130 | 130 | sandbox deleted and checked gone |

No scenario left a temporary file behind. Then the one real run, `.github/boat/run cargo xtask pr`, went through this script on a boat large sandbox (pull request description).

To repeat it: save the two files below as `dry/stub/boat` and `dry/drive`, make them executable, add an executable `dry/stub/sleep` that does nothing (`#!/bin/sh`, then `:`), and run `dry/drive <worktree> <out-dir>` (and again with `old` as a third argument for main's script). Each scenario's stdout, stderr, status and the stub's call log land in `<out-dir>`.
`dry/stub/boat`:

```bash
#!/usr/bin/env bash
# Stub of the boat CLI for dry runs of .github/boat/run. It never talks to
# boat. STUB_SCENARIO picks the behaviour; STUB_STATE is a folder for the call
# log (calls) and counters.
set -u
s="${STUB_SCENARIO:-pass}"
st="${STUB_STATE:?}"
echo "boat $*" >> "$st/calls"
count() { local n; n=$(( $(cat "$st/$1" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$st/$1"; echo "$n"; }
case "$1" in
  limits)
    echo '{"starts":{"unlimited":false,"day":{"remaining":999},"hour":{"remaining":99},"minute":{"remaining":9}}}' ;;
  new)
    case "$s" in
      new-fails)
        echo '{"error":"no_ready_machine","message":"No large machine is ready. Retry in a minute."}'
        exit 1 ;;
      new-fails-silent) exit 1 ;;
      new-fails-after-create)
        touch "$st/created-bx_half"
        echo '{"event":"created","id":"bx_half"}'
        echo '{"error":"box_direct_failed","message":"Can not reach database server"}'
        exit 1 ;;
      new-nonzero-after-ready)
        touch "$st/created-bx_stub"
        echo '{"event":"created","id":"bx_stub"}'
        echo '{"event":"ready","id":"bx_stub"}'
        exit 3 ;;
      *)
        touch "$st/created-bx_stub"
        echo '{"event":"created","id":"bx_stub"}'
        echo '{"event":"ready","id":"bx_stub"}' ;;
    esac ;;
  push)
    [ "$s" != push-fails ] || { echo '{"error":"box_unresponsive","message":"Sandbox did not answer."}'; echo "push: connection refused" >&2; exit 1; }
    echo '{"pushed":true}' ;;
  exec)
    echo '{"type":"attached","processId":7,"stdoutOffset":0,"stderrOffset":0}'
    echo '{"type":"stdout","data":"Running 386 tests\n"}'
    echo '{"type":"stderr","data":"   Compiling engine\n"}'
    case "$s" in
      cmd-fails)
        echo '{"type":"stdout","data":"test x ... FAILED\n"}'
        echo '{"type":"exit","status":"exited","exitCode":1,"signal":null}'
        exit 1 ;;
      cmd-fails-101-no-exit-frame)
        echo '{"type":"stdout","data":"error: could not compile\n"}'
        exit 101 ;;
      cmd-exits-75)
        echo '{"type":"exit","status":"exited","exitCode":75,"signal":null}'
        exit 75 ;;
      error-frame)
        echo '{"type":"error","error":"box_unresponsive","message":"Sandbox did not answer. Retry in a minute.","stdoutOffset":40,"stderrOffset":20}'
        exit 1 ;;
      error-frame-untyped)
        echo '{"error":"box_direct_failed","message":"Can not reach database server"}'
        exit 1 ;;
      exit-lost)
        echo '{"type":"exit","status":"lost","exitCode":null,"signal":null}'
        exit 1 ;;
      interrupt)
        kill -INT "$PPID"
        exit 130 ;;
      error-then-exit)
        echo '{"type":"error","error":"heartbeat_late","message":"late"}'
        echo '{"type":"exit","status":"exited","exitCode":2,"signal":null}'
        exit 2 ;;
      *)
        echo '{"type":"stdout","data":"ok\n"}'
        echo '{"type":"exit","status":"exited","exitCode":0,"signal":null}' ;;
    esac ;;
  delete)
    n=$(count deletes)
    case "$s" in
      delete-fails|delete-fails-list-fails) echo '{"error":"internal","message":"HTTP 500"}'; exit 1 ;;
      delete-fails-once) [ "$n" -gt 1 ] || { echo '{"error":"internal","message":"HTTP 500"}'; exit 1; } ;;
    esac
    touch "$st/deleted-$2" ;;
  list)
    case "$s" in
      delete-fails-list-fails) echo 'HTTP 500 Internal Server Error' >&2; exit 1 ;;
      list-paged) echo '{"pageInfo":{"hasMore":true},"sandboxes":[{"id":"bx_other"}]}'; exit 0 ;;
    esac
    printf '{"pageInfo":{"hasMore":false},"sandboxes":['
    sep=""
    for i in bx_other bx_stub bx_half; do
      if [ "$i" = bx_other ] || { [ ! -e "$st/deleted-$i" ] && [ -e "$st/created-$i" ]; }; then
        printf '%s{"id":"%s","name":"x"}' "$sep" "$i"; sep=","
      fi
    done
    echo ']}' ;;
  *) echo "stub boat: unexpected $*" >&2; exit 99 ;;
esac
```

`dry/drive`:

```bash
#!/usr/bin/env bash
# Dry runs of .github/boat/run against the stub boat. Usage: drive <worktree> <out dir> [old]
# With "old", runs main's script (git show origin/main:.github/boat/run) instead.
set -uo pipefail
wt="$1"; out="$2"; which="${3:-new}"
here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$out"
scenarios=(pass cmd-fails cmd-fails-101-no-exit-frame cmd-exits-75 new-fails new-fails-silent
  new-fails-after-create new-nonzero-after-ready push-fails error-frame error-frame-untyped
  exit-lost error-then-exit delete-fails delete-fails-once delete-fails-list-fails list-paged interrupt)
for s in "${scenarios[@]}"; do
  tmp="$(mktemp -d)"
  repo="$tmp/mokeql"; mkdir -p "$repo/.github/boat" "$tmp/home" "$tmp/state"
  for f in starts-left wait-for-restore; do cp "$wt/.github/boat/$f" "$repo/.github/boat/"; done
  if [ "$which" = old ]; then git -C "$wt" show origin/main:.github/boat/run > "$repo/.github/boat/run"
  else cp "$wt/.github/boat/run" "$repo/.github/boat/"; fi
  chmod +x "$repo/.github/boat/"*
  echo hello > "$repo/README.md"
  # A single-commit HEAD, no origin, no committer identity in any config.
  ( cd "$repo" && GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git init -q \
      && git add -A && GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
         git -c user.name=dry -c user.email=dry@localhost commit -qm one )
  ( cd "$repo" && env -i HOME="$tmp/home" PATH="$here/stub:/usr/bin:/bin:/usr/sbin:/sbin" \
      GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 TMPDIR="$tmp" \
      STUB_SCENARIO="$s" STUB_STATE="$tmp/state" \
      .github/boat/run cargo xtask pr > "$out/$s.stdout" 2> "$out/$s.stderr" )
  echo "$?" > "$out/$s.status"
  cp "$tmp/state/calls" "$out/$s.calls" 2>/dev/null || : > "$out/$s.calls"
  # Temporary files the script left behind (it should leave none).
  find "$tmp" -maxdepth 1 -type f > "$out/$s.leftover"
  rm -rf "$tmp"
  printf '%-30s exit %s\n' "$s" "$(cat "$out/$s.status")"
done
```

## Open

- **Exit 75 can be the command's.** A command that exits 75 by itself is told apart only by the message, never by the code; nothing in this repository exits 75 today.
- **The stub follows boat's documented frames** (`CommandAttachFrame`: `attached`, `stdout`, `stderr`, `heartbeat`, `exit` with `status`/`exitCode`, `reconnect`, `error` with `error`/`message`) and #71's bare `{"error":…}` frame. If the CLI stops forwarding `exit` frames, a failing command still keeps its status: only an error frame with no exit code counts as boat's failure.
- **Not caught:** a boat failure that reaches only stderr as plain text, with no JSON frame on stdout (only stdout is read), and a `boat exec` that ends non-zero with neither an `exit` nor an `error` frame: both keep boat's status, as before, so a failing command is never relabelled. A command killed by a signal (an `exit` frame with a code of 128 + n) stays the command's. A Ctrl-C during `boat new` still leaves that sandbox to its TTL (`BOAT_TTL`), as before: the cleanup trap is set once the id is known.
