use lilia_storage::LiliaDataPaths;
use liliacode_host::LiliaDesktopApp;
use nana_ui::{
    ApplicationIdentity, DiagnosticsConfig, HostedRunError, NanaApplication, RuntimeApplication,
    WindowDescriptor,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct MainWindowState {
    width: Option<f64>,
    height: Option<f64>,
}

fn resolve_initial_window_size() -> (f64, f64) {
    let default = (1280.0_f64, 800.0_f64);
    let path = LiliaDataPaths::resolve()
        .home()
        .join("main-window-state.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return default;
    };
    let Ok(state) = serde_json::from_str::<MainWindowState>(&raw) else {
        return default;
    };
    match (state.width, state.height) {
        (Some(width), Some(height))
            if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 =>
        {
            (width, height)
        }
        _ => default,
    }
}

fn main() -> Result<(), HostedRunError> {
    let identity =
        ApplicationIdentity::new("dev.lilia.code", "LiliaCode", env!("CARGO_PKG_VERSION"));
    let (width, height) = resolve_initial_window_size();
    NanaApplication::builder(identity)
        .diagnostics(DiagnosticsConfig::default())
        .run::<RuntimeApplication<LiliaDesktopApp>>(
            WindowDescriptor::new("LiliaCode").initial_size(width, height),
        )
}
