//! Lets the threads that receive camera data run before other work.
//!
//! A camera cannot wait. On a busy computer a thread of normal rank is left
//! out for tens of milliseconds, which is longer than the queued USB transfers
//! can bridge at full rate. Linux only grants this to users who may raise their
//! programs, see `docs/performance.md`.

/// Raises the calling thread. For threads that mostly wait and then have
/// little to do.
pub fn raise_this_thread() {
    platform::raise_this_thread();
}

/// Raises the calling thread if it also has a lot to do, like the one that
/// writes a recording or reads a camera of a plugin. macOS has no rank for
/// this and does well without.
pub(crate) fn raise_this_busy_thread() {
    platform::raise_this_busy_thread();
}

/// Raises the threads of this program that carry `name`, for example one that
/// a USB library started. Returns how many it found. Only macOS needs this.
pub fn raise_threads_named(name: &str) -> usize {
    platform::raise_threads_named(name)
}

#[cfg(target_os = "macos")]
#[allow(deprecated)] // `libc` points to another crate for the same functions.
mod platform {
    use std::ffi::CStr;

    extern "C" {
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    /// Puts a thread into the class that macOS has for audio: it runs at once
    /// when its data arrives. The system takes the class away from a thread
    /// that does not pause.
    fn raise(thread: libc::mach_port_t) {
        let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: the pointer is valid, and the call only fills the struct.
        unsafe { libc::mach_timebase_info(&mut timebase) };
        if timebase.numer == 0 {
            return;
        }
        let ticks = |ms: u64| {
            (ms * 1_000_000 * u64::from(timebase.denom) / u64::from(timebase.numer)) as u32
        };
        let mut policy = libc::thread_time_constraint_policy {
            period: 0,
            computation: ticks(2),
            constraint: ticks(5),
            preemptible: 1,
        };
        // SAFETY: the pointer is valid for the length that is passed. The call
        // fails without an effect.
        unsafe {
            libc::thread_policy_set(
                thread,
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                std::ptr::addr_of_mut!(policy).cast(),
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            );
        }
    }

    pub(super) fn raise_this_thread() {
        // SAFETY: plain calls about the calling thread.
        raise(unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) });
    }

    pub(super) fn raise_this_busy_thread() {}

    pub(super) fn raise_threads_named(name: &str) -> usize {
        let mut found = 0;
        for_each_thread(|port| {
            let mut buffer = [0; 64];
            // SAFETY: the buffer has the length that is passed, and the system
            // ends the name with a zero. A thread that has ended gives null.
            let matches = unsafe {
                let thread = libc::pthread_from_mach_thread_np(port);
                thread != 0
                    && libc::pthread_getname_np(thread, buffer.as_mut_ptr(), buffer.len()) == 0
                    && CStr::from_ptr(buffer.as_ptr()).to_str() == Ok(name)
            };
            if matches {
                raise(port);
                found += 1;
            }
        });
        found
    }

    fn for_each_thread(mut visit: impl FnMut(libc::mach_port_t)) {
        let mut threads: libc::thread_act_array_t = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: on success the system hands over a list of `count` ports.
        // Both the ports and the list are given back exactly once.
        unsafe {
            let task = libc::mach_task_self();
            if libc::task_threads(task, &mut threads, &mut count) != libc::KERN_SUCCESS {
                return;
            }
            for &port in std::slice::from_raw_parts(threads, count as usize) {
                visit(port);
                mach_port_deallocate(task, port);
            }
            libc::vm_deallocate(
                task,
                threads as libc::vm_address_t,
                count as usize * std::mem::size_of::<libc::mach_port_t>(),
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn is_raised(thread: libc::mach_port_t) -> bool {
            let mut policy = libc::thread_time_constraint_policy {
                period: 0,
                computation: 0,
                constraint: 0,
                preemptible: 0,
            };
            let mut count = libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT;
            let mut is_default = 0;
            let status = unsafe {
                libc::thread_policy_get(
                    thread,
                    libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                    std::ptr::addr_of_mut!(policy).cast(),
                    &mut count,
                    &mut is_default,
                )
            };
            status == libc::KERN_SUCCESS && is_default == 0
        }

        #[test]
        fn a_thread_is_raised_by_itself_and_by_its_name() {
            let port = || unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
            std::thread::spawn(move || {
                assert!(!is_raised(port()));
                raise_this_thread();
                assert!(is_raised(port()));
            })
            .join()
            .unwrap();

            let name = "augur-priority-test";
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
            let waiting = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    ready_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    is_raised(port())
                })
                .unwrap();
            ready_rx.recv().unwrap();
            assert_eq!(raise_threads_named(name), 1);
            assert_eq!(raise_threads_named("no such thread"), 0);
            go_tx.send(()).unwrap();
            assert!(waiting.join().unwrap());
        }
    }
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    };

    pub(super) fn raise_this_thread() {
        // SAFETY: the handle of the current thread is always valid. The call
        // fails without an effect.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    }

    pub(super) fn raise_this_busy_thread() {
        // SAFETY: as above.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    }

    pub(super) fn raise_threads_named(_name: &str) -> usize {
        0
    }
}

#[cfg(target_os = "linux")]
mod platform {
    /// Between normal programs (0) and the most urgent ones (-20). The
    /// real-time class was not better in tests and at times much worse.
    const NICE: libc::c_int = -11;

    /// Refused unless the user has a `nice` limit that allows it. On Linux the
    /// value belongs to the thread, not to the whole program.
    pub(super) fn raise_this_thread() {
        // SAFETY: a plain call about the calling thread, without an effect if
        // it fails.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, NICE) };
    }

    pub(super) fn raise_this_busy_thread() {
        raise_this_thread();
    }

    pub(super) fn raise_threads_named(_name: &str) -> usize {
        0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn nice() -> libc::c_int {
            unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }
        }

        #[test]
        fn only_the_thread_that_asks_is_raised() {
            let before = nice();
            let raised = std::thread::spawn(|| {
                raise_this_thread();
                nice()
            })
            .join()
            .unwrap();
            // An ordinary user may not raise anything.
            assert!(raised == NICE || raised == before, "{raised}");
            assert_eq!(nice(), before);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    pub(super) fn raise_this_thread() {}

    pub(super) fn raise_this_busy_thread() {}

    pub(super) fn raise_threads_named(_name: &str) -> usize {
        0
    }
}
