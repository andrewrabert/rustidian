pub use rustidian_client;
pub use rustidian_core;
pub use rustidian_core::{
    assets, autosave, bookmarks, callouts, commands, crdt, dataview, editor, elsewhere,
    explorer_order, folding, frecency, graph, graph_layout, highlight, home_note, html_import,
    html_layout, inline_style, math, metadata, navigation, note_aids, operations, paths, phase_log,
    query, recovery, recovery_capture, search, snapshot, structure, tab, tables, url_scheme, vault,
    vaults, watcher, workspaces,
};
pub use rustidian_protocol;

pub mod excalidraw;
pub mod native_picker;
pub mod paged;
pub mod shared_behavior;
#[cfg(feature = "sidebar-sdk")]
pub mod sidebar;
pub mod vault_ext;

pub const APP_NAME: &str = "Rustidian";

// Share the desktop host's fonts, controls and native test probes with panels,
// and expose the UI host modules when building the Android or WebAssembly library.
// These modules also compile in binaries that refer to this library by name.
#[cfg(any(feature = "sidebar-sdk", feature = "android", feature = "web"))]
extern crate self as rustidian;
#[cfg(any(feature = "sidebar-sdk", feature = "android", feature = "web"))]
mod font_assets;
#[cfg(any(feature = "sidebar-sdk", feature = "android", feature = "web"))]
#[allow(dead_code)]
mod svg_loader;
#[cfg(any(feature = "sidebar-sdk", feature = "android", feature = "web"))]
#[allow(dead_code, unused_imports)]
mod theme;
#[cfg(any(feature = "sidebar-sdk", feature = "android", feature = "web"))]
#[allow(dead_code)]
mod ui_probe;

#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod account_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod admin_ui;
#[cfg(all(feature = "android", target_os = "android"))]
pub mod android_host;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod app;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod callout_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod client_bridge;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod code_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod collab_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod diagrams;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod editor_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod explorer_selection;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod file_move_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod file_tree;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod graph_animation;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod graph_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod image_view;
#[cfg(all(
    any(feature = "android", feature = "web"),
    unix,
    not(target_os = "android")
))]
#[allow(dead_code)]
mod instance;
#[cfg(all(any(feature = "android", feature = "web"), target_os = "macos"))]
#[allow(dead_code)]
mod macos_menu;
#[cfg(all(any(feature = "android", feature = "web"), target_os = "macos"))]
#[allow(dead_code)]
mod macos_url;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod math_inline;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod math_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod media_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod note_embed_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod notices;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod page_pan;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod page_preview;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod paged_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_job;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_packages;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_protocol;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_repaint;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_settings;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugin_surface;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod plugins;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod preview;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod properties_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod recovery_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod session;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod syntax;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod table_layout;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod table_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod title_ui;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod vault_manager;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub mod web_host;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod window;
#[cfg(any(feature = "android", feature = "web"))]
#[allow(dead_code)]
mod workspace_ui;
