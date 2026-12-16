mod analysis_runs;
mod app;
pub mod colormap;
mod diagnostics;
mod export;
mod export_dialog;
mod gpu_timing;
pub mod host_views;
mod hotpixel;
mod inspection_3d;
pub mod investigation;
mod plugin_settings_ui;
mod point_cloud;
pub mod preview;
mod preview_perf;
mod preview_renderer;
pub mod profile_store;
mod python_ingress;
mod render_backend;
mod settings;
pub mod theme;
mod toast;
mod updates;
pub mod viewer_tools;
mod viewer_widget;

pub fn run_app() -> eframe::Result<()> {
    // First, before anything can fail: a crash during startup is a crash worth
    // recording, and until this runs the program cannot report anything at all.
    if let Some(log) = diagnostics::install() {
        eprintln!("augur: session log → {}", log.display());
    }
    let result = render_backend::run_camera_app();
    // Reached on both Ok and Err — an `eframe` error is an orderly exit, not the
    // silent death the breadcrumb is looking for.
    diagnostics::mark_clean_exit();
    result
}
