#[cfg(debug_assertions)]
mod offscreen_host {
    use std::error::Error;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::Path;
    use std::time::{Duration, Instant};

    use liliacode_host::{LiliaDesktopApp, agent_debug};
    use nana_ui::runtime::SemanticColorRole;
    use nana_ui::{ApplicationState, RuntimeApplication, RuntimeProgramUpdate, WindowDescriptor};
    use nana_ui_devtools::headless::{HeadlessHost, HeadlessOptions, headless_geometry};
    use nana_ui_devtools::offscreen::OffscreenSnapshots;
    use nana_ui_platform::WindowId;
    use serde_json::{Value, json};

    const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

    fn resolve_initial_window_size() -> (f32, f32) {
        std::env::var("LILIA_AGENT_DEBUG_VIEWPORT")
            .ok()
            .and_then(|raw| {
                let (width, height) = raw.split_once('x')?;
                Some((width.parse::<f32>().ok()?, height.parse::<f32>().ok()?))
            })
            .unwrap_or((
                liliacode_host::app::DEFAULT_WINDOW_WIDTH,
                liliacode_host::app::DEFAULT_WINDOW_HEIGHT,
            ))
    }

    fn current_clear_color(host: &HeadlessHost<RuntimeApplication<LiliaDesktopApp>>) -> [f32; 4] {
        if let Ok(Some(color)) = host.with_document(WindowId::PRIMARY, |document| {
            let bg = document
                .context()
                .world()
                .style_model()
                .color(SemanticColorRole::Background);
            [bg.r, bg.g, bg.b, bg.a]
        }) {
            return color;
        }
        let bg = host.program().state.theme().palette().background;
        [bg.r, bg.g, bg.b, bg.a]
    }

    fn settle_host(host: &mut HeadlessHost<RuntimeApplication<LiliaDesktopApp>>, max_steps: usize) {
        host.apply_update(RuntimeProgramUpdate::redraw(WindowId::PRIMARY));
        host.turn_until_quiescent(Duration::from_millis(16), max_steps);
        host.present(WindowId::PRIMARY);
    }

    fn write_ready_address(addr: std::net::SocketAddr) -> Result<(), Box<dyn Error>> {
        if let Ok(ready_path) = std::env::var("LILIA_AGENT_DEBUG_READY") {
            let trimmed = ready_path.trim();
            if !trimmed.is_empty() {
                let path = Path::new(trimmed);
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, addr.to_string())?;
            }
        }
        Ok(())
    }

    fn handle_capture(
        host: &mut HeadlessHost<RuntimeApplication<LiliaDesktopApp>>,
        request: &Value,
    ) -> Value {
        let Some(path) = request
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return json!({
                "ok": false,
                "error": "missing `path` string field",
            });
        };

        let out_path = Path::new(path);
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            return json!({
                "ok": false,
                "error": format!("failed to create capture directory: {err}"),
            });
        }

        settle_host(host, 8);
        let clear_color = current_clear_color(host);
        match host.screenshot_png(WindowId::PRIMARY, clear_color, out_path) {
            Ok(stats) => {
                let total_pixels = u64::from(stats.width) * u64::from(stats.height);
                let non_background_pixels =
                    ((f64::from(stats.nonclear_ratio)) * total_pixels as f64).round() as u64;
                json!({
                    "ok": true,
                    "path": path,
                    "width": stats.width,
                    "height": stats.height,
                    "uniqueColors": stats.unique_colors,
                    "nonclearRatio": stats.nonclear_ratio,
                    "nonBackgroundPixels": non_background_pixels,
                    "meanLuminance": stats.mean_luma,
                })
            }
            Err(err) => json!({
                "ok": false,
                "error": err.to_string(),
            }),
        }
    }

    fn handle_frame_probe(
        host: &mut HeadlessHost<RuntimeApplication<LiliaDesktopApp>>,
        request: &Value,
    ) -> Value {
        let started = Instant::now();
        let prep_result = {
            let program = host.program_mut();
            let Some(window) = program.windows.get_mut(&WindowId::PRIMARY) else {
                return json!({
                    "ok": false,
                    "error": "primary window is not mounted",
                });
            };
            let cx = window.document.context_mut();
            agent_debug::prepare_frame_probe_request(
                &mut program.state,
                WindowId::PRIMARY,
                cx,
                request,
            )
        };
        let observation = match prep_result {
            Ok(observation) => observation,
            Err(error) => {
                return json!({
                    "ok": false,
                    "error": error,
                });
            }
        };

        settle_host(host, 4);
        let clear_color = current_clear_color(host);
        if let Err(err) = host.screenshot(WindowId::PRIMARY, clear_color) {
            return json!({
                "ok": false,
                "error": err.to_string(),
            });
        }
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        json!({
            "ok": true,
            "durationMs": duration_ms,
            "observation": observation,
        })
    }

    fn handle_request(
        host: &mut HeadlessHost<RuntimeApplication<LiliaDesktopApp>>,
        request: &Value,
    ) -> (Value, bool) {
        let command = request.get("command").and_then(Value::as_str).unwrap_or("");
        match command {
            "quit" => (json!({ "ok": true }), true),
            "capture" => (handle_capture(host, request), false),
            "ui-input-frame" | "resize-panel-frame" => (handle_frame_probe(host, request), false),
            _ => {
                let mut reply = {
                    let program = host.program_mut();
                    let Some(window) = program.windows.get_mut(&WindowId::PRIMARY) else {
                        return (
                            json!({
                                "ok": false,
                                "error": "primary window is not mounted",
                            }),
                            false,
                        );
                    };
                    let cx = window.document.context_mut();
                    let reply = agent_debug::handle_sync_request(
                        &mut program.state,
                        WindowId::PRIMARY,
                        cx,
                        request,
                    );
                    let _ = cx.flush_reactive();
                    reply
                };
                settle_host(host, 8);
                if matches!(command, "ui-click" | "ui-input" | "set-theme")
                    && reply.get("ok").and_then(Value::as_bool) == Some(true)
                    && let Ok(observation) =
                        agent_debug::build_observation(&host.program().state, WindowId::PRIMARY)
                {
                    reply["observation"] = observation;
                }
                (reply, false)
            }
        }
    }

    fn handle_stream(
        mut stream: TcpStream,
        host: &mut HeadlessHost<RuntimeApplication<LiliaDesktopApp>>,
    ) -> bool {
        let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
        let Ok(reader_stream) = stream.try_clone() else {
            return false;
        };
        let mut reader = BufReader::new(reader_stream);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return false,
                Ok(_) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (response, should_quit) = match serde_json::from_str::<Value>(trimmed) {
                Ok(request) => handle_request(host, &request),
                Err(err) => (
                    json!({
                        "ok": false,
                        "error": format!("invalid agent debug JSON request: {err}"),
                    }),
                    false,
                ),
            };
            if let Ok(encoded) = serde_json::to_string(&response) {
                let _ = writeln!(stream, "{encoded}");
                let _ = stream.flush();
            }
            if should_quit {
                return true;
            }
        }
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        agent_debug::mark_offscreen_host_active();

        let (width, height) = resolve_initial_window_size();
        let snapshots = OffscreenSnapshots::new()?;
        let descriptor =
            WindowDescriptor::new("LiliaCode").initial_size(f64::from(width), f64::from(height));
        let mut host = HeadlessHost::<RuntimeApplication<LiliaDesktopApp>>::new(
            snapshots.gpu,
            descriptor,
            headless_geometry((width, height), 1.0),
            HeadlessOptions::default(),
        )
        .map_err(|err| err.to_string())?;
        settle_host(&mut host, 8);

        let addr = std::env::var("LILIA_AGENT_DEBUG_ADDR")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| String::from("127.0.0.1:0"));
        let listener = TcpListener::bind(&addr)?;
        let bound_addr = listener.local_addr()?;
        write_ready_address(bound_addr)?;

        for incoming in listener.incoming() {
            let Ok(stream) = incoming else {
                continue;
            };
            if handle_stream(stream, &mut host) {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(debug_assertions)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    offscreen_host::run()
}

#[cfg(not(debug_assertions))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    Err("agent_debug_offscreen requires debug assertions".into())
}
