# As built: reliable Callgrind symbol loading in the instruction-count gate

Under [ADR 0005](../../0005-north-star-is-client-observed-end-to-end-latency.md). Ticket [#246](https://github.com/pyowell/mokeql/issues/246) follows up on [the instruction-count gate](11-instruction-count-gate.md).

## Why both tools/list counts vanished

On the same revision (`05b864a`), changing the Cargo home path reproduced two layouts of the same benchmark. Both binaries had the same Cargo filename and both called the generated wrapper. In the failing layout, the first writable ELF load segment ended exactly at the start of the next in both file and memory. Valgrind 3.22 combined them into one file mapping at startup. Its [symbol loader](https://sourceware.org/git/?p=valgrind.git;a=blob;f=coregrind/m_debuginfo/debuginfo.c;hb=VALGRIND_3_22_0#l1470) waited for two and never read the executable's symbols.

The [iai-callgrind 0.16.1 toggle](https://github.com/gungraun/gungraun/blob/27399d0b42e56ec636d84f4a4712d3a24248e7c7/iai-callgrind-runner/src/runner/mod.rs#L52) needs the wrapper name. Both saved profiles had zero instructions. Without the toggle, the call at the wrapper's relocated address ran once in each case and included 8,186 instructions for the modern request and 4,924 for the legacy request. The working layout reported those same counts with the toggle.

## Gate behavior

For both bench builds only, xtask passes [`-Clinker-features=-lld`](https://doc.rust-lang.org/rustc/codegen-options/index.html#linker-features) to use the Linux runner's GNU linker. Its single writable load segment avoids the mismatch. The benchmark work, separate build directories and 3% limit stay the same.

After each successful run, xtask checks the Callgrind profiles by case. It looks up `Ir` in `events:` and follows the [runner's parser](https://github.com/gungraun/gungraun/blob/27399d0b42e56ec636d84f4a4712d3a24248e7c7/iai-callgrind-runner/src/runner/callgrind/summary_parser.rs#L61-L91), preferring `totals:` over `summary:`. A missing or invalid measurement fails the gate. A zero across all parts of a case fails before comparison on the merge base and before accepting an apparent improvement on the head.
