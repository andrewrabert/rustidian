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
// and expose the UI host modules when building the Android shared library.
// These modules also compile in binaries that refer to this library by name.
#[cfg(any(feature = "sidebar-sdk", feature = "android"))]
extern crate self as rustidian;
#[cfg(any(feature = "sidebar-sdk", feature = "android"))]
mod font_assets;
#[cfg(any(feature = "sidebar-sdk", feature = "android"))]
#[allow(dead_code)]
mod svg_loader;
#[cfg(any(feature = "sidebar-sdk", feature = "android"))]
#[allow(dead_code, unused_imports)]
mod theme;
#[cfg(any(feature = "sidebar-sdk", feature = "android"))]
#[allow(dead_code)]
mod ui_probe;

#[cfg(feature = "android")]
#[allow(dead_code)]
mod account_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod admin_ui;
#[cfg(all(feature = "android", target_os = "android"))]
pub mod android_host;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod app;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod callout_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod client_bridge;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod code_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod collab_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod diagrams;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod editor_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod explorer_selection;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod file_move_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod file_tree;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod graph_animation;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod graph_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod image_view;
#[cfg(all(feature = "android", unix, not(target_os = "android")))]
#[allow(dead_code)]
mod instance;
#[cfg(all(feature = "android", target_os = "macos"))]
#[allow(dead_code)]
mod macos_menu;
#[cfg(all(feature = "android", target_os = "macos"))]
#[allow(dead_code)]
mod macos_url;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod math_inline;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod math_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod media_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod note_embed_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod notices;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod page_pan;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod page_preview;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod paged_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_job;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_packages;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_protocol;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_repaint;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_settings;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugin_surface;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod plugins;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod preview;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod properties_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod recovery_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod session;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod syntax;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod table_layout;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod table_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod title_ui;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod vault_manager;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod window;
#[cfg(feature = "android")]
#[allow(dead_code)]
mod workspace_ui;
