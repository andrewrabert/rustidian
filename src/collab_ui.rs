//! Server-blind in-editor collaborative UI chrome (`MULTIUSER_EDITING.md` §8):
//! palette-harmonized collaborator colors, avatar stack + MCP/CLI agent badge,
//! remote cursors & selections with fade-to-dot flags, Follow Mode, status bar
//! sync chip, offline WAL banner, advisory lock banner, and reusable Vault
//! Collaboration Settings controls.
//!
//! Strictly inactive / zero overhead in Mode 1 Local Embedded.

use crate::{theme, ui_probe};
use eframe::egui::{
    self, Align, Color32, FontId, Layout, Pos2, Rect, RichText, Stroke, Vec2, Widget, text::CCursor,
};
use rustidian_protocol::{
    AdvisoryLock, CollabClientKind, CollabSyncState, PresenceEntry, RemoteCursor, UserId,
    VaultCollabSettings,
};
use std::collections::HashMap;

/// Active Follow Mode target tracking a peer's cursor and tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowTarget {
    pub session_id: String,
    pub user_id: UserId,
    pub display_name: String,
}

/// UI state for in-editor collaborative overlays and banners.
#[derive(Default)]
pub struct CollabUiState {
    pub following: Option<FollowTarget>,
    pub follow_picker_open: bool,
    /// Per-session `(anchor_char, head_char, last_moved_time_secs)` for 2.5s name-flag fade.
    cursor_activity: HashMap<String, (usize, usize, f64)>,
    /// Advisory lock awaiting admin force-unlock confirmation.
    pub force_unlock_confirm: Option<AdvisoryLock>,
    /// Reusable vault collaboration settings draft for Settings -> Files & links.
    pub vault_settings_draft: Option<VaultCollabSettings>,
    pub vault_settings_saving: bool,
    pub vault_settings_error: Option<String>,
}

impl CollabUiState {
    pub fn clear(&mut self) {
        self.following = None;
        self.follow_picker_open = false;
        self.cursor_activity.clear();
        self.force_unlock_confirm = None;
        self.vault_settings_draft = None;
        self.vault_settings_saving = false;
        self.vault_settings_error = None;
    }

    pub fn stop_following(&mut self) {
        self.following = None;
    }

    pub fn is_following(&self) -> bool {
        self.following.is_some()
    }
}

/// 8-slot perceptual hue ring (degrees) harmonized against active Light/Dark `window_fill`.
const HUE_RING: [f32; 8] = [205.0, 342.0, 148.0, 32.0, 272.0, 178.0, 12.0, 232.0];

fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> Color32 {
    let h = ((h_deg % 360.0) + 360.0) % 360.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Color32::from_rgb(
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// WCAG 2.1 relative luminance for contrast-ratio calculations.
#[must_use]
pub fn relative_luminance(color: Color32) -> f32 {
    let linear = |channel: u8| {
        let v = f32::from(channel) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
}

/// WCAG 2.1 contrast ratio between two opaque colors (1.0..=21.0).
#[must_use]
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Pick white or dark ink guaranteeing >= 4.5:1 WCAG AA contrast on `bg`.
#[must_use]
pub fn contrast_text_on(bg: Color32) -> Color32 {
    let dark_ink = Color32::from_rgb(18, 22, 24);
    if contrast_ratio(Color32::WHITE, bg) >= contrast_ratio(dark_ink, bg) {
        Color32::WHITE
    } else {
        dark_ink
    }
}

/// Palette-harmonized 8-slot collaborator color adapted to `window_fill` and Light/Dark mode.
#[must_use]
pub fn collaborator_color(color_slot: u8, window_fill: Color32, dark_mode: bool) -> Color32 {
    let hue = HUE_RING[usize::from(color_slot) % HUE_RING.len()];
    let saturation = if dark_mode { 0.74 } else { 0.72 };
    let mut lightness = if dark_mode { 0.68 } else { 0.40 };
    // Adjust lightness if needed so the color stays clearly distinct from window_fill
    // AND maintains >= 4.5:1 text contrast for its avatar/flag ink.
    for _ in 0..8 {
        let candidate = hsl_to_rgb(hue, saturation, lightness);
        let ink = contrast_text_on(candidate);
        let bg_contrast = contrast_ratio(candidate, window_fill);
        let ink_contrast = contrast_ratio(candidate, ink);
        if bg_contrast >= 3.0 && ink_contrast >= 4.5 {
            return candidate;
        }
        if dark_mode {
            lightness = (lightness + 0.03).min(0.84);
        } else {
            lightness = (lightness - 0.03).max(0.24);
        }
    }
    hsl_to_rgb(hue, saturation, lightness)
}

/// Translucent remote selection fill (`alpha = 46`, ~18% opacity per spec §8.2).
#[must_use]
pub fn collaborator_selection_fill(caret_color: Color32) -> Color32 {
    Color32::from_rgba_unmultiplied(caret_color.r(), caret_color.g(), caret_color.b(), 46)
}

/// Up to two uppercase initials from a collaborator's display name.
#[must_use]
pub fn initials(display_name: &str) -> String {
    let mut chars = Vec::new();
    for part in display_name.split_whitespace() {
        if let Some(ch) = part.chars().next() {
            chars.push(ch.to_ascii_uppercase());
            if chars.len() == 2 {
                break;
            }
        }
    }
    if chars.is_empty() {
        "?".to_owned()
    } else if chars.len() == 1 {
        let mut iter = display_name.trim().chars();
        let first = iter.next().map_or('?', |c| c.to_ascii_uppercase());
        if let Some(second) = iter.next() {
            format!("{first}{}", second.to_ascii_uppercase())
        } else {
            first.to_string()
        }
    } else {
        chars.into_iter().collect()
    }
}

/// Label for a collaborator's client kind.
#[must_use]
pub fn client_kind_label(kind: CollabClientKind) -> &'static str {
    match kind {
        CollabClientKind::Desktop => "Desktop",
        CollabClientKind::Android => "Android",
        CollabClientKind::Cli => "CLI",
        CollabClientKind::Mcp => "MCP",
        CollabClientKind::Http => "HTTP",
    }
}

fn is_agent_kind(kind: CollabClientKind) -> bool {
    matches!(
        kind,
        CollabClientKind::Mcp | CollabClientKind::Cli | CollabClientKind::Http
    )
}

/// Compute the minimal single UTF-8 byte range edit transforming `old` into `new`.
/// Returns `None` when `old == new`.
#[must_use]
pub fn minimal_byte_diff(old: &str, new: &str) -> Option<(usize, usize, String)> {
    if old == new {
        return None;
    }
    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();
    let min_len = old_bytes.len().min(new_bytes.len());
    let mut prefix = 0;
    while prefix < min_len && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut old_end = old_bytes.len();
    let mut new_end = new_bytes.len();
    while old_end > prefix && new_end > prefix && old_bytes[old_end - 1] == new_bytes[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    while old_end < old.len() && !old.is_char_boundary(old_end) {
        old_end += 1;
    }
    while new_end < new.len() && !new.is_char_boundary(new_end) {
        new_end += 1;
    }
    if old_end < prefix {
        old_end = prefix;
    }
    if new_end < prefix {
        new_end = prefix;
    }
    Some((prefix, old_end, new[prefix..new_end].to_owned()))
}

/// Unified participant summary used for rendering avatars and the follow popover.
#[derive(Clone, Debug)]
struct HeaderParticipant {
    session_id: String,
    user_id: UserId,
    display_name: String,
    client_kind: CollabClientKind,
    color_slot: u8,
    mode: String,
    activity_label: Option<String>,
}

fn collect_participants(
    cursors: &[RemoteCursor],
    presence: &[PresenceEntry],
) -> Vec<HeaderParticipant> {
    let mut list: Vec<HeaderParticipant> = Vec::new();
    for cursor in cursors {
        list.push(HeaderParticipant {
            session_id: cursor.session_id.clone(),
            user_id: cursor.user_id.clone(),
            display_name: cursor.display_name.clone(),
            client_kind: cursor.client_kind,
            color_slot: cursor.color_slot,
            mode: cursor.mode.clone(),
            activity_label: cursor.activity_label.clone(),
        });
    }
    for entry in presence {
        if !list.iter().any(|p| p.session_id == entry.session_id) {
            list.push(HeaderParticipant {
                session_id: entry.session_id.clone(),
                user_id: entry.user_id.clone(),
                display_name: entry.display_name.clone(),
                client_kind: entry.client_kind,
                color_slot: entry.color_slot,
                mode: entry.mode.clone().unwrap_or_else(|| "editing".into()),
                activity_label: entry.activity_label.clone(),
            });
        }
    }
    list
}

/// Right-aligned editor header Collaborator Avatar Stack (`collab-avatars`),
/// `+N` overflow popover with `[ Follow ]`, and distinct MCP/CLI/HTTP Agent Pill Badge.
pub fn show_header_avatars(
    ui: &mut egui::Ui,
    state: &mut CollabUiState,
    cursors: &[RemoteCursor],
    presence: &[PresenceEntry],
    show_agent_presence: bool,
) {
    let participants = collect_participants(cursors, presence);
    if participants.is_empty() {
        state.follow_picker_open = false;
        return;
    }

    let window_fill = ui.visuals().window_fill;
    let dark_mode = ui.visuals().dark_mode;

    // Distinct Agent Pill Badge when MCP/CLI/HTTP agent is active.
    if show_agent_presence
        && let Some(agent) = participants.iter().find(|p| is_agent_kind(p.client_kind))
    {
        let label = agent.activity_label.clone().unwrap_or_else(|| {
            format!(
                "{} ({})",
                agent.display_name,
                client_kind_label(agent.client_kind)
            )
        });
        let badge = egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .stroke(Stroke::new(theme::space::HAIRLINE, theme::accent(ui)))
            .corner_radius(theme::radius::CONTROL)
            .inner_margin(theme::space::margin(theme::space::S, theme::space::XXS))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = theme::space::XS;
                    theme::icon_image(theme::Icon::Agent, theme::accent(ui))
                        .fit_to_exact_size(Vec2::splat(theme::space::ICON_SM))
                        .ui(ui);
                    ui.label(RichText::new(label).size(12.0).monospace());
                });
            });
        ui_probe::record(ui.ctx(), "collab-agent-badge", badge.response.rect);
    }

    // Collaborator Avatar Stack (up to 4 circles + `+N` overflow popover).
    let stack = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::space::XS;
        let overflow = participants.len().saturating_sub(4);
        if overflow > 0 || state.follow_picker_open {
            let caption = if overflow > 0 {
                format!("+{overflow}")
            } else {
                format!("{}", participants.len())
            };
            let btn = ui.add(
                egui::Button::new(RichText::new(caption).size(11.0))
                    .corner_radius(theme::radius::CONTROL),
            );
            let mut popup = egui::Popup::menu(&btn);
            if state.follow_picker_open {
                popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
                state.follow_picker_open = false;
            }
            popup.show(|ui| {
                theme::menu_style(ui);
                ui.set_min_width(220.0);
                ui.label(RichText::new("Collaborators").strong());
                ui.separator();
                for peer in &participants {
                    let is_following = state
                        .following
                        .as_ref()
                        .is_some_and(|f| f.session_id == peer.session_id);
                    ui.horizontal(|ui| {
                        let color = collaborator_color(peer.color_slot, window_fill, dark_mode);
                        let (dot_rect, _) = ui.allocate_exact_size(
                            Vec2::splat(theme::space::S),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .circle_filled(dot_rect.center(), theme::space::XS, color);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(&peer.display_name);
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    client_kind_label(peer.client_kind),
                                    peer.mode
                                ))
                                .size(11.0)
                                .weak(),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = if is_following { "Following" } else { "Follow" };
                            let follow_btn = ui.small_button(label);
                            ui_probe::record(
                                ui.ctx(),
                                format!("collab-follow:{}", peer.user_id.as_str()),
                                follow_btn.rect,
                            );
                            if follow_btn.clicked() {
                                if is_following {
                                    state.following = None;
                                } else {
                                    state.following = Some(FollowTarget {
                                        session_id: peer.session_id.clone(),
                                        user_id: peer.user_id.clone(),
                                        display_name: peer.display_name.clone(),
                                    });
                                }
                                ui.close();
                            }
                        });
                    });
                }
            });
        }

        for peer in participants.iter().take(4) {
            let color = collaborator_color(peer.color_slot, window_fill, dark_mode);
            let ink = contrast_text_on(color);
            let is_following = state
                .following
                .as_ref()
                .is_some_and(|f| f.session_id == peer.session_id);
            let (rect, response) =
                ui.allocate_exact_size(Vec2::splat(theme::space::XL), egui::Sense::click());
            let radius = rect.width() * 0.5;
            ui.painter().circle_filled(rect.center(), radius, color);
            if is_following {
                ui.painter().circle_stroke(
                    rect.center(),
                    radius + theme::space::XXS,
                    Stroke::new(theme::space::XXS, theme::accent(ui)),
                );
            }
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                initials(&peer.display_name),
                FontId::proportional(11.0),
                ink,
            );
            ui_probe::record(
                ui.ctx(),
                format!("collab-avatar:{}", peer.user_id.as_str()),
                rect,
            );
            let tooltip = if is_following {
                format!(
                    "{} ({}) — Following · click to stop",
                    peer.display_name,
                    client_kind_label(peer.client_kind)
                )
            } else {
                format!(
                    "{} ({}) — Click to follow",
                    peer.display_name,
                    client_kind_label(peer.client_kind)
                )
            };
            if response.on_hover_text(tooltip).clicked() {
                if is_following {
                    state.following = None;
                } else {
                    state.following = Some(FollowTarget {
                        session_id: peer.session_id.clone(),
                        user_id: peer.user_id.clone(),
                        display_name: peer.display_name.clone(),
                    });
                }
            }
        }
    });
    ui_probe::record(ui.ctx(), "collab-avatars", stack.response.rect);
}

/// Paints remote peer selections (`alpha = 46`), 2px carets, and floating name flags
/// (fading after 2.5s to a 6px dot, re-expanding on hover) onto the editor galley.
/// Returns `Some(target_y)` in galley coordinates if Follow Mode is tracking one of these peers.
pub fn paint_remote_cursors(
    ui: &mut egui::Ui,
    state: &mut CollabUiState,
    output: &egui::text_edit::TextEditOutput,
    cursors: &[RemoteCursor],
    text_len_chars: usize,
) -> Option<f32> {
    if cursors.is_empty() {
        return None;
    }
    let now = ui.input(|i| i.time);
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let window_fill = ui.visuals().window_fill;
    let dark_mode = ui.visuals().dark_mode;
    let galley_offset = output.galley_pos.to_vec2();
    let clip = output.text_clip_rect.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clip);
    let mut follow_y = None;

    for cursor in cursors {
        let color = collaborator_color(cursor.color_slot, window_fill, dark_mode);
        let anchor = cursor.anchor_char.min(text_len_chars);
        let head = cursor.head_char.min(text_len_chars);

        // Track last cursor movement for 2.5s flag fade.
        let last_moved = match state.cursor_activity.get_mut(&cursor.session_id) {
            Some(entry) => {
                if entry.0 != anchor || entry.1 != head {
                    *entry = (anchor, head, now);
                }
                entry.2
            }
            None => {
                state
                    .cursor_activity
                    .insert(cursor.session_id.clone(), (anchor, head, now));
                now
            }
        };

        // Paint remote selection highlight behind caret if non-empty.
        if anchor != head {
            let sel_fill = collaborator_selection_fill(color);
            let (start_c, end_c) = if anchor < head {
                (anchor, head)
            } else {
                (head, anchor)
            };
            let start_rect = output
                .galley
                .pos_from_cursor(CCursor::new(start_c))
                .translate(galley_offset);
            let end_rect = output
                .galley
                .pos_from_cursor(CCursor::new(end_c))
                .translate(galley_offset);
            if (start_rect.min.y - end_rect.min.y).abs() < 1.0 {
                let rect = Rect::from_min_max(
                    Pos2::new(start_rect.min.x, start_rect.min.y),
                    Pos2::new(end_rect.max.x, end_rect.max.y),
                );
                painter.rect_filled(rect, theme::radius::ROW, sel_fill);
            } else {
                // Multi-line selection: paint per-row spans across the galley.
                for row in &output.galley.rows {
                    let row_top = galley_offset.y + row.min_y();
                    let row_bottom = galley_offset.y + row.max_y();
                    if row_bottom <= start_rect.min.y || row_top >= end_rect.max.y {
                        continue;
                    }
                    let left = if (row_top - start_rect.min.y).abs() < 1.0 {
                        start_rect.min.x
                    } else {
                        galley_offset.x + row.pos.x
                    };
                    let right = if (row_top - end_rect.min.y).abs() < 1.0 {
                        end_rect.max.x
                    } else {
                        galley_offset.x + row.pos.x + row.size.x.max(theme::space::S)
                    };
                    if right > left {
                        painter.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(left, row_top),
                                Pos2::new(right, row_bottom),
                            ),
                            theme::radius::ROW,
                            sel_fill,
                        );
                    }
                }
            }
        }

        // Paint 2px vertical caret.
        let head_local = output.galley.pos_from_cursor(CCursor::new(head));
        let head_rect = head_local.translate(galley_offset);
        let caret_rect = Rect::from_min_max(
            Pos2::new(head_rect.min.x, head_rect.min.y),
            Pos2::new(head_rect.min.x + theme::space::XXS, head_rect.max.y),
        );
        painter.rect_filled(caret_rect, 0.0, color);

        if state
            .following
            .as_ref()
            .is_some_and(|f| f.session_id == cursor.session_id)
        {
            follow_y = Some(head_local.center().y);
        }

        let elapsed = (now - last_moved).max(0.0);
        let dot_center = Pos2::new(caret_rect.center().x, caret_rect.min.y);
        let hovered = pointer.is_some_and(|p| {
            caret_rect.expand(theme::space::S).contains(p)
                || p.distance(dot_center) <= theme::space::M
        });
        let show_flag = hovered || elapsed < 2.5;
        let probe_rect = if show_flag {
            let label = cursor
                .activity_label
                .as_deref()
                .unwrap_or(cursor.display_name.as_str());
            let ink = contrast_text_on(color);
            let galley =
                ui.painter()
                    .layout_no_wrap(label.to_owned(), FontId::proportional(11.0), ink);
            let flag_size = galley.size() + Vec2::new(theme::space::S, theme::space::XXS);
            let above_y = caret_rect.min.y - flag_size.y;
            let flag_y = if above_y < clip.min.y {
                caret_rect.max.y
            } else {
                above_y
            };
            let flag_x = caret_rect
                .min
                .x
                .min((clip.max.x - flag_size.x).max(clip.min.x));
            let flag_rect = Rect::from_min_size(Pos2::new(flag_x, flag_y), flag_size);
            painter.rect_filled(flag_rect, theme::radius::ROW, color);
            painter.galley(
                Pos2::new(
                    flag_rect.min.x + theme::space::XS,
                    flag_rect.min.y + theme::space::HAIRLINE,
                ),
                galley,
                ink,
            );
            if elapsed < 2.5 {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(
                        (2.5 - elapsed).max(0.05),
                    ));
            }
            caret_rect.union(flag_rect)
        } else {
            // Compact 6px colored dot on top of the 2px caret.
            let dot_radius = theme::space::XS - theme::space::HAIRLINE;
            painter.circle_filled(dot_center, dot_radius, color);
            caret_rect.expand(dot_radius)
        };
        ui_probe::record(
            ui.ctx(),
            format!("collab-cursor:{}", cursor.user_id.as_str()),
            probe_rect,
        );
    }

    follow_y
}

/// Renders the Status Bar Collab Sync Chip (`collab-status:<state>`), Follow Mode stop pill
/// (`collab-follow-stop`), and records `collab-active-editors` & `collab-pending-wal-updates`.
/// Returns `true` if the user clicked the status chip.
pub fn show_status_bar_chip(
    ui: &mut egui::Ui,
    state: &mut CollabUiState,
    sync_state: CollabSyncState,
    active_editors: usize,
    pending_wal: usize,
) -> bool {
    ui_probe::metric(ui.ctx(), "collab-active-editors", active_editors as f32);
    ui_probe::metric(ui.ctx(), "collab-pending-wal-updates", pending_wal as f32);

    if let Some(target) = state.following.clone() {
        let stop = ui.small_button(format!("Following: {} · Stop", target.display_name));
        ui_probe::record(ui.ctx(), "collab-follow-stop", stop.rect);
        ui_probe::record(
            ui.ctx(),
            format!("collab-follow:{}", target.user_id.as_str()),
            stop.rect,
        );
        if stop.clicked() {
            state.stop_following();
        }
    }

    let (probe_suffix, label, color, show_spinner) = match sync_state {
        CollabSyncState::Synced => {
            let text = if active_editors > 1 {
                format!("{active_editors} editors")
            } else {
                "Synced".to_owned()
            };
            let color = if active_editors > 1 {
                theme::accent(ui)
            } else {
                ui.visuals().weak_text_color()
            };
            ("synced", text, color, false)
        }
        CollabSyncState::Syncing => (
            "syncing",
            "Syncing…".to_owned(),
            ui.visuals().weak_text_color(),
            true,
        ),
        CollabSyncState::Connecting => (
            "connecting",
            "Connecting…".to_owned(),
            ui.visuals().weak_text_color(),
            true,
        ),
        CollabSyncState::Offline { pending_updates } => {
            let count = (pending_updates as usize).max(pending_wal);
            let text = if count > 0 {
                format!("Offline — {count} pending edits")
            } else {
                "Offline".to_owned()
            };
            ("offline", text, ui.visuals().warn_fg_color, false)
        }
        CollabSyncState::ReadOnly => (
            "readonly",
            "Read-only".to_owned(),
            ui.visuals().weak_text_color(),
            false,
        ),
        CollabSyncState::Disconnected => (
            "offline",
            "Disconnected".to_owned(),
            ui.visuals().warn_fg_color,
            false,
        ),
    };

    let response = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::space::XS;
            if show_spinner {
                ui.add(egui::Spinner::new().size(theme::space::M));
            }
            ui.add(
                egui::Label::new(RichText::new(label).size(11.0).color(color))
                    .sense(egui::Sense::click()),
            )
        })
        .inner;
    ui_probe::record(
        ui.ctx(),
        format!("collab-status:{probe_suffix}"),
        response.rect,
    );
    response.clicked()
}

/// Non-blocking slim offline WAL banner (`collab-offline-banner`).
/// Returns `true` when `[ Retry now ]` is clicked.
pub fn show_offline_banner(ui: &mut egui::Ui, pending_updates: u32) -> bool {
    let mut retry = false;
    let frame = egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(
            theme::space::HAIRLINE,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ))
        .inner_margin(theme::space::margin(theme::space::M, theme::space::XS))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_image(theme::Icon::CalloutWarning, ui.visuals().warn_fg_color)
                    .fit_to_exact_size(Vec2::splat(theme::space::ICON_SM))
                    .ui(ui);
                ui.label(
                    RichText::new(format!(
                        "Working offline — {pending_updates} edit(s) saved locally and will merge automatically on reconnect."
                    ))
                    .size(13.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Retry now").clicked() {
                        retry = true;
                    }
                });
            });
        });
    ui_probe::record(ui.ctx(), "collab-offline-banner", frame.response.rect);
    retry
}

/// Non-blocking advisory lock banner (`collab-lock-banner`) with optional admin
/// `[ Force unlock… ]` (`collab-lock-force-release`) + confirmation modal.
/// Returns `Some(lock)` once an admin confirms force-release.
pub fn show_lock_banner(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut CollabUiState,
    lock: &AdvisoryLock,
    can_force_unlock: bool,
) -> Option<AdvisoryLock> {
    let expires = lock.expires_at.format("%H:%M UTC");
    let reason_part = lock
        .reason
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(|r| format!(" ({r})"))
        .unwrap_or_default();
    let frame = egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(
            theme::space::HAIRLINE,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ))
        .inner_margin(theme::space::margin(theme::space::M, theme::space::XS))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_image(theme::Icon::CalloutWarning, ui.visuals().warn_fg_color)
                    .fit_to_exact_size(Vec2::splat(theme::space::ICON_SM))
                    .ui(ui);
                ui.label(
                    RichText::new(format!(
                        "Locked by {} until {expires}{reason_part} — viewing read-only.",
                        lock.owner_display_name
                    ))
                    .size(13.0),
                );
                if can_force_unlock {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = ui.small_button("Force unlock…");
                        ui_probe::record(ctx, "collab-lock-force-release", btn.rect);
                        if btn.clicked() {
                            state.force_unlock_confirm = Some(lock.clone());
                        }
                    });
                }
            });
        });
    ui_probe::record(ctx, "collab-lock-banner", frame.response.rect);

    let mut confirmed = None;
    if let Some(target) = state.force_unlock_confirm.clone() {
        let mut close_modal = false;
        let modal = egui::Modal::new(egui::Id::unique("collab-force-unlock-modal"))
            .frame(theme::dialog_frame(ctx));
        let resp = modal.show(ctx, |ui| {
            theme::dialog_style(ui);
            ui.set_width((ctx.content_rect().width() - 96.0).clamp(280.0, 440.0));
            close_modal |=
                theme::dialog_header(ui, "Force release advisory lock?", "Close").clicked();
            ui.label(format!(
                "Release {}'s lock on {}? They may be actively editing this file.",
                target.owner_display_name,
                target.path.as_str()
            ));
            let (submit, cancel) = theme::dialog_actions(ui, "Force unlock", true);
            if submit.clicked() {
                confirmed = Some(target.clone());
                close_modal = true;
            }
            if cancel.clicked() {
                close_modal = true;
            }
        });
        if close_modal || resp.should_close() {
            state.force_unlock_confirm = None;
        }
    }
    confirmed
}

/// Reusable Vault Collaboration Settings widget rendered inside both Settings -> Files
/// and the Switcher Edit Remote Vault modal.
///
/// Records BOTH `settings-collab-*` AND `vault-settings-collab-*` probe IDs so both
/// specs (`USER_MANAGEMENT_UI.md` §6.2 & `MULTIUSER_EDITING.md` §8.5) are satisfied.
/// Returns `true` when the user clicks Save.
pub fn show_vault_collab_settings(
    ui: &mut egui::Ui,
    settings: &mut VaultCollabSettings,
    max_server_editors: u32,
    saving: bool,
    error: Option<&str>,
    show_save_button: bool,
) -> bool {
    let ctx = ui.ctx().clone();
    let max_cap = max_server_editors.clamp(2, 128);
    let mut save_clicked = false;

    ui.add_enabled_ui(!saving, |ui| {
        crate::app::settings_ui::group(ui, |ui| {
            crate::app::settings_ui::row(
                ui,
                "Enable real-time collaborative editing",
                "Allow multiple users and agents to co-edit notes live via CRDT.",
                |ui| {
                    let resp = crate::app::settings_ui::switch(ui, &mut settings.enabled);
                    ui_probe::record(&ctx, "settings-collab-enabled", resp.rect);
                    ui_probe::record(&ctx, "vault-settings-collab-enabled", resp.rect);
                    resp.changed()
                },
            );
            ui.separator();
            ui.add_enabled_ui(settings.enabled, |ui| {
                crate::app::settings_ui::row(
                    ui,
                    "Max concurrent editors per note",
                    "Maximum active write editors per note (2–128).",
                    |ui| {
                        let resp = ui.add(
                            egui::DragValue::new(&mut settings.max_editors_per_note)
                                .range(2..=max_cap),
                        );
                        ui_probe::record(&ctx, "settings-collab-max-editors", resp.rect);
                        resp.changed()
                    },
                );
                ui.separator();
                crate::app::settings_ui::row(
                    ui,
                    "Disk flush debounce (ms)",
                    "Delay before materializing live CRDT updates to Markdown on disk (250–10000 ms).",
                    |ui| {
                        let resp = ui.add(
                            egui::DragValue::new(&mut settings.flush_debounce_ms)
                                .range(250..=10_000)
                                .speed(50.0)
                                .suffix(" ms"),
                        );
                        ui_probe::record(&ctx, "settings-collab-flush-ms", resp.rect);
                        resp.changed()
                    },
                );
                ui.separator();
                crate::app::settings_ui::row(
                    ui,
                    "Show AI / MCP agent presence",
                    "Display MCP, CLI, and HTTP agent badges in the collaborator bar.",
                    |ui| {
                        let resp =
                            crate::app::settings_ui::switch(ui, &mut settings.show_agent_presence);
                        ui_probe::record(&ctx, "settings-collab-agent-presence", resp.rect);
                        ui_probe::record(&ctx, "vault-settings-collab-agent-presence", resp.rect);
                        resp.changed()
                    },
                );
                ui.separator();
                crate::app::settings_ui::row(
                    ui,
                    "Collaborative Excalidraw drawings",
                    "Sync drawing elements live; when off, drawings use advisory locks.",
                    |ui| {
                        let resp =
                            crate::app::settings_ui::switch(ui, &mut settings.excalidraw_crdt);
                        ui_probe::record(&ctx, "settings-collab-excalidraw", resp.rect);
                        ui_probe::record(&ctx, "vault-settings-collab-excalidraw", resp.rect);
                        resp.changed()
                    },
                );
            });
        });
    });

    if let Some(err) = error {
        ui.add_space(theme::space::XS);
        ui.colored_label(ui.visuals().error_fg_color, err);
    }

    if show_save_button {
        ui.add_space(theme::space::S);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save = ui
                    .add_enabled_ui(!saving, |ui| {
                        theme::button(ui, "Save collaboration settings", theme::Kind::Primary)
                    })
                    .inner;
                if save.clicked() {
                    save_clicked = true;
                }
                if saving {
                    ui.add(egui::Spinner::new().size(theme::space::ICON_SM));
                }
            });
        });
    }

    save_clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collaborator_palette_meets_wcag_aa_contrast_in_light_and_dark_themes() {
        let light_bgs = [
            Color32::from_rgb(247, 246, 242), // Original teal light
            Color32::from_rgb(251, 245, 245), // Love Space light
            Color32::from_rgb(250, 248, 240), // Elpis Gold light
        ];
        let dark_bgs = [
            Color32::from_rgb(23, 27, 29), // Original teal dark
            Color32::from_rgb(16, 21, 32), // Midnight Ice dark
            Color32::from_rgb(31, 31, 40), // Kanagawa dark
        ];
        for bg in light_bgs {
            for slot in 0..8 {
                let color = collaborator_color(slot, bg, false);
                let ink = contrast_text_on(color);
                assert!(
                    contrast_ratio(color, ink) >= 4.5,
                    "Light slot {slot} ink contrast too low: {:.2}",
                    contrast_ratio(color, ink)
                );
                assert!(
                    contrast_ratio(color, bg) >= 3.0,
                    "Light slot {slot} bg contrast too low: {:.2}",
                    contrast_ratio(color, bg)
                );
                assert_eq!(collaborator_selection_fill(color).a(), 46);
            }
        }
        for bg in dark_bgs {
            for slot in 0..8 {
                let color = collaborator_color(slot, bg, true);
                let ink = contrast_text_on(color);
                assert!(
                    contrast_ratio(color, ink) >= 4.5,
                    "Dark slot {slot} ink contrast too low: {:.2}",
                    contrast_ratio(color, ink)
                );
                assert!(
                    contrast_ratio(color, bg) >= 3.0,
                    "Dark slot {slot} bg contrast too low: {:.2}",
                    contrast_ratio(color, bg)
                );
            }
        }
    }

    #[test]
    fn minimal_byte_diff_handles_ascii_and_multibyte_utf8() {
        assert_eq!(minimal_byte_diff("hello", "hello"), None);
        assert_eq!(
            minimal_byte_diff("hello world", "hello rust world"),
            Some((6, 6, "rust ".to_owned()))
        );
        assert_eq!(
            minimal_byte_diff("سلام دنیا", "سلام رستم دنیا"),
            Some(("سلام ".len(), "سلام ".len(), "رستم ".to_owned()))
        );
        assert_eq!(
            minimal_byte_diff("abc🎉def", "abc🚀def"),
            Some((3, 7, "🚀".to_owned()))
        );
    }

    #[test]
    fn initials_extracts_two_uppercase_chars() {
        assert_eq!(initials("Alice Rivera"), "AR");
        assert_eq!(initials("bob"), "BO");
        assert_eq!(initials(""), "?");
    }
}
