mod analysis_runs;
mod app;
pub mod colormap;
mod diagnostics;
mod export;
mod export_dialog;
mod gpu_timing;
mod help;
pub mod host_views;
mod inspection_3d;
pub mod investigation;
mod plugin_picker;
mod plugin_settings_ui;
mod point_cloud;
pub mod preview;
mod preview_perf;
mod preview_renderer;
mod profile_store;
mod python_ingress;
mod render_backend;
mod settings;
mod shortcuts;
mod statistics;
pub mod theme;
mod toast;
mod updates;
pub mod viewer_tools;
mod viewer_widget;

/// Draws on top of the main window; called once per frame before the app's own UI.
pub type Overlay = Box<dyn FnMut(&egui::Context)>;

pub fn run_app() -> eframe::Result<()> {
    run(None)
}

/// Run the app with extra UI from the caller, such as development tools that
/// must not become a dependency of the recorder itself.
///
/// `create` runs once per window start, which can be twice: startup falls back
/// to the glow renderer when wgpu fails.
pub fn run_app_with_overlay(create: &dyn Fn(&egui::Context) -> Overlay) -> eframe::Result<()> {
    run(Some(create))
}

fn run(overlay: Option<&dyn Fn(&egui::Context) -> Overlay>) -> eframe::Result<()> {
    app::remember_local_time_zone();
    // First, before anything can fail: a crash during startup is a crash worth
    // recording, and until this runs the program cannot report anything at all.
    if let Some(log) = diagnostics::install() {
        eprintln!("augur: session log → {}", log.display());
    }
    let result = render_backend::run_camera_app(overlay);
    // Reached on both Ok and Err — an `eframe` error is an orderly exit, not the
    // silent death the breadcrumb is looking for.
    diagnostics::mark_clean_exit();
    result
}
