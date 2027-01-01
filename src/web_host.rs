//! Browser (`wasm32-unknown-unknown`) entry point for Rustidian via `eframe::WebRunner`.

use wasm_bindgen::JsCast as _;

const CANVAS_ID: &str = "canvas";

/// Mounts Rustidian onto `<canvas id="canvas">` and starts the `eframe` WebGL2 loop.
pub fn start() -> Result<(), String> {
    let window = web_sys::window().ok_or_else(|| "Browser window is unavailable.".to_owned())?;
    let document = window
        .document()
        .ok_or_else(|| "Browser document is unavailable.".to_owned())?;
    let canvas = document
        .get_element_by_id(CANVAS_ID)
        .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
        .ok_or_else(|| format!("Cannot find <canvas id=\"{CANVAS_ID}\"> element."))?;

    let initial_server_url = window
        .location()
        .search()
        .ok()
        .and_then(|search| extract_query_param(&search, "server"));

    let started = web_time::Instant::now();
    wasm_bindgen_futures::spawn_local(async move {
        let started = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(move |cc| {
                    let app = crate::app::NotesApp::new_web(cc, started, initial_server_url);
                    Ok(Box::new(app))
                }),
            )
            .await;
        if let Err(error) = started {
            web_sys::console::error_1(&error);
        }
    });
    Ok(())
}

fn extract_query_param(search: &str, name: &str) -> Option<String> {
    let dummy = format!("https://rustidian.local/{search}");
    let parsed = url::Url::parse(&dummy).ok()?;
    parsed
        .query_pairs()
        .find_map(|(k, v)| (k == name && !v.trim().is_empty()).then(|| v.into_owned()))
}
