//! Independently launched Drawboard package, using the same native canvas.
#![allow(dead_code)]
#[path = "../excalidraw_ui.rs"]
mod excalidraw_ui;
#[path = "../font_assets.rs"]
mod font_assets;
#[path = "../notices.rs"]
mod notices;
#[path = "../plugin_protocol.rs"]
mod plugin_protocol;
#[path = "../plugin_repaint.rs"]
mod plugin_repaint;
#[path = "../svg_loader.rs"]
mod svg_loader;
#[allow(unused_imports)]
#[path = "../theme.rs"]
mod theme;
#[path = "../ui_probe.rs"]
mod ui_probe;

use eframe::egui;
use plugin_protocol::{Frame, Mesh, Painted, VERSION};
use rustidian::vault::Document;
use std::{collections::HashMap, io};

fn serve() -> Result<(), String> {
    let context = egui::Context::default();
    plugin_repaint::install(&context)?;
    theme::configure_input(&context);
    theme::install_fonts(&context);
    theme::install_icons(&context);
    let mut states: HashMap<(u64, std::path::PathBuf), excalidraw_ui::ExcalidrawViewState> =
        HashMap::new();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let frame: Frame = plugin_protocol::read(&mut input)?;
        if frame.protocol != VERSION {
            return Err("Unsupported plugin protocol".into());
        }
        let theme = if frame.style.visuals.dark_mode {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        };
        context.set_theme(theme);
        context.set_style_of(theme, frame.style);
        theme::apply_button_outlines(&context, frame.button_outlines.unwrap_or(true));
        let state = states.entry(frame.key.clone()).or_default();
        state.show_markdown = !frame.show_drawing;
        state.apply_host_frame(&frame.capabilities, frame.host_responses);
        let effective_root = frame
            .capabilities
            .local_picker_dir
            .as_deref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| frame.vault.clone());
        let mut document = Document::new(frame.key.1.clone());
        document.text.clone_from(&frame.text);
        let mut rendered = context.run_ui(frame.input, |ui| {
            if frame.disabled {
                ui.disable();
            }
            excalidraw_ui::show(ui, &mut document, &effective_root, state);
            notices::show(ui.ctx(), ui.max_rect());
        });
        let host_requests = state.take_host_requests();
        let meshes = context
            .tessellate(rendered.shapes, rendered.pixels_per_point)
            .into_iter()
            .filter_map(|shape| match shape.primitive {
                egui::epaint::Primitive::Mesh(mesh) => Some(Mesh {
                    clip: shape.clip_rect,
                    mesh,
                }),
                egui::epaint::Primitive::Callback(_) | egui::epaint::Primitive::Clear(_) => None,
            })
            .collect();
        plugin_protocol::write(
            &mut output,
            &Painted {
                protocol: VERSION,
                notice: None,
                host_requests,
                sequence: frame.sequence,
                text: (document.text != frame.text).then_some(document.text),
                fallthrough: state.show_markdown,
                meshes,
                textures: std::mem::take(&mut rendered.textures_delta.set)
                    .into_iter()
                    .map(|(id, updates)| (id, updates.into_vec()))
                    .collect(),
                free: std::mem::take(&mut rendered.textures_delta.free)
                    .into_iter()
                    .collect(),
                platform: rendered.platform_output,
                text_focus: context.text_edit_focused(),
                keyboard_focus: context.egui_wants_keyboard_input(),
                fullscreen: false,
                repaint_ms: rendered
                    .viewport_output
                    .values()
                    .map(|output| output.repaint_delay.as_millis().min(u64::MAX as u128) as u64)
                    .min()
                    .unwrap_or(u64::MAX),
                viewport_commands: rendered
                    .viewport_output
                    .values()
                    .flat_map(|output| output.commands.iter().cloned())
                    .collect(),
                controls: ui_probe::take(&context),
            },
        )?;
    }
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--plugin-check") {
        std::process::exit(
            if std::env::args()
                .nth(2)
                .and_then(|value| value.parse::<u32>().ok())
                == Some(plugin_protocol::VERSION)
            {
                0
            } else {
                1
            },
        );
    }
    if let Err(error) = serve() {
        eprintln!("Drawboard: {error}");
        std::process::exit(1);
    }
}
