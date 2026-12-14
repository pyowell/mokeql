//! Moka 0.12's mock clock is private. Without quanta it reads Instant, so
//! freeze CLOCK_MONOTONIC on the thread running one synchronous iai case.
//! Only the two bench binaries and the isolated regression test link this
//! module. JWT exp/nbf checks still read the real CLOCK_REALTIME.

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod linux {
    use std::cell::Cell;

    thread_local! {
        static FROZEN: Cell<Option<libc::timespec>> = const { Cell::new(None) };
    }

    pub fn freeze() {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: now is writable and the clock ID is valid.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) },
            0
        );
        FROZEN.set(Some(now));
    }

    // SAFETY: this symbol implements the Linux 64-bit clock_gettime ABI.
    // Call the kernel directly for unfrozen clocks to avoid recursion.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn clock_gettime(
        id: libc::clockid_t,
        out: *mut libc::timespec,
    ) -> libc::c_int {
        if id == libc::CLOCK_MONOTONIC
            && let Some(now) = FROZEN.get()
        {
            // SAFETY: clock_gettime requires a writable timespec.
            unsafe { out.write(now) };
            return 0;
        }
        // SAFETY: pass the original arguments unchanged. The result is 0 or -1.
        match unsafe { libc::syscall(libc::SYS_clock_gettime, id, out) } {
            0 => 0,
            _ => -1,
        }
    }
}

/// The gate runs on 64-bit Linux. Other targets retain their native clock.
pub fn freeze() {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    linux::freeze();
}
