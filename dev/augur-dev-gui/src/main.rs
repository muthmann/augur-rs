use std::process::Command;

use egui_clicket::{Config, Feedback};

fn main() -> eframe::Result<()> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/egui-clicket.toml");
    let mut config = Config::from_file(path).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    config.app_version = commit().unwrap_or_default();

    augur_gui::run_app_with_overlay(&|ctx| {
        let feedback = Feedback::install(ctx, config.clone());
        Box::new(move |ctx| feedback.show(ctx))
    })
}

/// Line numbers in a ticket are only meaningful together with the commit.
fn commit() -> Option<String> {
    let output = Command::new("git")
        .args(["describe", "--always", "--dirty"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_owned())
}
