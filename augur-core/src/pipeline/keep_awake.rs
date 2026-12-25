//! Keeps the computer awake while a recording runs.
//!
//! A computer that falls asleep stops reading the camera, and macOS slows down
//! programs whose window is not visible. Both leave gaps in a recording. The
//! operating system lifts the request when the program ends for any reason.
//! Closing the lid of a laptop still puts it to sleep.

pub(super) struct KeepAwake {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    _request: Option<platform::Request>,
}

impl KeepAwake {
    pub(super) fn start() -> Self {
        Self {
            _request: platform::Request::new(),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::{rc::Retained, runtime::ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString};

    pub(super) struct Request(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    // SAFETY: the token is only stored and handed back once. `NSProcessInfo` is
    // documented as thread-safe on macOS.
    unsafe impl Send for Request {}

    impl Request {
        pub(super) fn new() -> Option<Self> {
            let reason = NSString::from_str("Recording events from a camera");
            Some(Self(
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiated | NSActivityOptions::LatencyCritical,
                    &reason,
                ),
            ))
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            // SAFETY: the token comes from `beginActivityWithOptions` above.
            unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{sync::mpsc, thread};

    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };

    /// The request belongs to a thread, so it gets one of its own.
    pub(super) struct Request {
        release: Option<mpsc::Sender<()>>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl Request {
        pub(super) fn new() -> Option<Self> {
            let (release, released) = mpsc::channel::<()>();
            let thread = thread::spawn(move || {
                // SAFETY: plain calls without pointers.
                unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
                let _ = released.recv();
                unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            });
            Some(Self {
                release: Some(release),
                thread: Some(thread),
            })
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            drop(self.release.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::process::{Child, Command, Stdio};

    /// `systemd-inhibit` holds the request for as long as its command runs.
    /// `cat` ends when this program does, because its input closes. Systems
    /// without systemd have no common way to ask.
    pub(super) struct Request(Child);

    impl Request {
        pub(super) fn new() -> Option<Self> {
            Command::new("systemd-inhibit")
                .args(["--what=sleep:idle", "--who=AugurRS"])
                .args(["--why=Recording events from a camera", "cat"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
                .map(Self)
        }
    }

    impl Drop for Request {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
}
