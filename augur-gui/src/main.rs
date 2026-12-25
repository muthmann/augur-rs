// Without this, Windows opens a black terminal window next to the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    use_the_terminal_that_started_the_app();

    let result = augur_gui::run_app();
    if let Err(err) = &result {
        // Started with a double click, nobody would see the error.
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("AugurRS")
            .set_description(format!(
                "AugurRS could not open its window: {err}\n\n\
                 The Troubleshooting guide explains how to start it with another renderer."
            ))
            .show();
    }
    result
}

/// Started from a terminal, the app still writes its messages there.
#[cfg(windows)]
fn use_the_terminal_that_started_the_app() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: a plain call, which fails without an effect if there is no
    // terminal.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
