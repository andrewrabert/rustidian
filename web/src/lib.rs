//! The web entry point, run by the browser when the page loads.

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
fn start() -> Result<(), wasm_bindgen::JsError> {
    rustidian::web_host::start().map_err(|error| wasm_bindgen::JsError::new(&error))
}
