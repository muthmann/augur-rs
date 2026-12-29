//! AugurRS Design System tokens for egui.
//!
//! Single source of truth for chrome colors, spacing, radii, and the
//! `egui::Visuals` configuration that gives the app its scientific-workbench
//! aesthetic. Light is the first-class theme; dark is a faithful mirror.
//!
//! Tokens mirror `colors_and_type.css` from the design bundle. Data colors
//! (LUTs, raw event ON/OFF, polarity-mode ON/OFF) live next to chrome tokens
//! so callers have one place to look. Tokens are theme-aware where the design
//! system provides a dark counterpart, theme-stable where they encode data.

use egui::epaint::Shadow;
use egui::{Color32, CornerRadius, Stroke, Vec2};

/// Fonts used by the whole GUI: egui's defaults, the Phosphor icons, and Hack
/// as the last proportional fallback. Ubuntu-Light and the emoji fonts carry
/// no arrows or `▸`/`●`, so without Hack those render as empty boxes in
/// ordinary labels and tooltips.
pub fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .push("Hack".to_owned());
    fonts
}

/// 4-based spacing scale (px). Matches `--aug-sp-*`.
#[allow(dead_code)]
pub mod sp {
    pub const SP_0: f32 = 2.0;
    pub const SP_1: f32 = 4.0;
    pub const SP_2: f32 = 8.0;
    pub const SP_3: f32 = 12.0;
    pub const SP_4: f32 = 16.0;
    pub const SP_5: f32 = 20.0;
    pub const SP_6: f32 = 24.0;
    pub const SP_7: f32 = 32.0;
    pub const SP_8: f32 = 40.0;
}

/// Compact corner radii. Matches `--aug-r-*`.
#[allow(dead_code)]
pub mod radius {
    pub const R_1: u8 = 2; // chips, inputs
    pub const R_2: u8 = 4; // buttons
    pub const R_3: u8 = 6; // panels (PANEL_ROUNDING)
    pub const R_4: u8 = 8; // large cards
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// Resolved chrome palette for one theme mode.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    // Surfaces
    pub bg_0: Color32,
    pub bg_1: Color32,
    pub bg_2: Color32,
    pub bg_3: Color32,
    pub bg_4: Color32,
    // Lines
    pub line: Color32,
    pub line_strong: Color32,
    pub line_subtle: Color32,
    // Text
    pub fg_0: Color32,
    pub fg_1: Color32,
    pub fg_2: Color32,
    pub fg_3: Color32,
    pub fg_4: Color32,
    // Brand ink
    pub ink: Color32,
    // Accent
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_press: Color32,
    pub accent_weak: Color32,
    pub focus_ring: Color32,
    // Status
    pub status_success: Color32,
    pub status_info: Color32,
    pub status_warn: Color32,
    pub status_error: Color32,
    pub status_record: Color32,
}

impl Palette {
    pub const fn light() -> Self {
        Self {
            bg_0: rgb(0xfa, 0xfa, 0xfa),
            bg_1: rgb(0xff, 0xff, 0xff),
            bg_2: rgb(0xf2, 0xf3, 0xf5),
            bg_3: rgb(0xe8, 0xea, 0xed),
            bg_4: rgb(0xdc, 0xdf, 0xe3),

            line: rgb(0xd8, 0xdb, 0xe0),
            line_strong: rgb(0xb8, 0xbc, 0xc2),
            line_subtle: rgb(0xec, 0xee, 0xf1),

            fg_0: rgb(0x0f, 0x11, 0x14),
            fg_1: rgb(0x2a, 0x2e, 0x35),
            fg_2: rgb(0x5b, 0x61, 0x6b),
            fg_3: rgb(0x8a, 0x90, 0x9a),
            fg_4: rgb(0xb4, 0xb9, 0xc1),

            ink: rgb(0x11, 0x13, 0x18),

            accent: rgb(0x1e, 0x64, 0xdc),
            accent_hover: rgb(0x15, 0x53, 0xbe),
            accent_press: rgb(0x0e, 0x42, 0x99),
            accent_weak: rgb(0xe6, 0xee, 0xfb),
            focus_ring: rgb(0x4b, 0x8d, 0xf8),

            status_success: rgb(0x00, 0xa0, 0x3c),
            status_info: rgb(0x1e, 0x64, 0xdc),
            status_warn: rgb(0xc4, 0x7a, 0x00),
            status_error: rgb(0xd0, 0x32, 0x32),
            status_record: rgb(0xdc, 0x32, 0x32),
        }
    }

    pub const fn dark() -> Self {
        Self {
            bg_0: rgb(0x10, 0x12, 0x17),
            bg_1: rgb(0x15, 0x18, 0x1e),
            bg_2: rgb(0x1b, 0x1f, 0x26),
            bg_3: rgb(0x23, 0x28, 0x30),
            bg_4: rgb(0x2c, 0x32, 0x3c),

            line: rgb(0x2a, 0x2f, 0x38),
            line_strong: rgb(0x3b, 0x42, 0x4d),
            line_subtle: rgb(0x1e, 0x23, 0x2b),

            fg_0: rgb(0xf1, 0xf3, 0xf6),
            fg_1: rgb(0xd8, 0xdc, 0xe2),
            fg_2: rgb(0xa2, 0xa9, 0xb4),
            fg_3: rgb(0x75, 0x7d, 0x88),
            fg_4: rgb(0x54, 0x5b, 0x64),

            ink: rgb(0xf1, 0xf3, 0xf6),

            accent: rgb(0x6e, 0xa8, 0xff),
            accent_hover: rgb(0x8d, 0xba, 0xff),
            accent_press: rgb(0x4b, 0x8d, 0xf8),
            accent_weak: rgb(0x1a, 0x27, 0x40),
            focus_ring: rgb(0x6e, 0xa8, 0xff),

            status_success: rgb(0x4f, 0xd6, 0x8a),
            status_info: rgb(0x6e, 0xa8, 0xff),
            status_warn: rgb(0xff, 0xc1, 0x5c),
            status_error: rgb(0xff, 0x6e, 0x6e),
            status_record: rgb(0xdc, 0x32, 0x32),
        }
    }

    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark => Self::dark(),
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Raw event ON colour in the 3D view and the layer list. The same hue as the
/// 2D polarity preview, so ON looks the same in both halves of the split view.
/// Theme-stable: events encode data.
pub const RAW_EVENT_ON_RGBA: [u8; 4] = with_alpha(POLARITY_ON_RGB, 240);
/// Raw event OFF colour. Theme-stable.
pub const RAW_EVENT_OFF_RGBA: [u8; 4] = with_alpha(POLARITY_OFF_RGB, 220);

const fn with_alpha([r, g, b]: [u8; 3], a: u8) -> [u8; 4] {
    [r, g, b, a]
}

/// Polarity-mode ON (hot magenta). Replaces the generic red half of the
/// red/blue cliché when rendering the polarity preview.
pub const POLARITY_ON_RGB: [u8; 3] = [0xe8, 0x3e, 0xb0];
/// Polarity-mode OFF (arctic cyan). Replaces the generic blue half.
pub const POLARITY_OFF_RGB: [u8; 3] = [0x00, 0xb8, 0xd4];

/// ROI / annotation accent colours from the design bundle.
pub const ROI_AMBER: Color32 = rgb(0xff, 0xc4, 0x40);
pub const ROI_CYAN: Color32 = rgb(0x40, 0xdc, 0xff);

/// Pick the right palette for the active visuals.
pub fn palette_for_visuals(visuals: &egui::Visuals) -> Palette {
    if visuals.dark_mode {
        Palette::dark()
    } else {
        Palette::light()
    }
}

/// Build the AugurRS `egui::Visuals` for a given mode.
///
/// This replaces `egui::Visuals::dark()` / `light()`. It tunes panel/window
/// fills, hairline strokes, hover/press tints, focus ring, hyperlink and
/// status text so the chrome reads as a dense scientific instrument panel.
pub fn visuals(mode: ThemeMode) -> egui::Visuals {
    let p = Palette::for_mode(mode);
    let mut visuals = if mode.is_dark() {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.dark_mode = mode.is_dark();

    visuals.panel_fill = p.bg_0;
    visuals.window_fill = p.bg_1;
    visuals.window_stroke = Stroke::new(1.0, p.line);
    visuals.window_corner_radius = CornerRadius::same(radius::R_3);
    visuals.menu_corner_radius = CornerRadius::same(radius::R_3);

    visuals.faint_bg_color = p.bg_2;
    visuals.extreme_bg_color = p.bg_1;
    visuals.code_bg_color = p.bg_2;

    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.status_warn;
    visuals.error_fg_color = p.status_error;

    visuals.selection.bg_fill = p.accent_weak;
    visuals.selection.stroke = Stroke::new(1.0, p.accent);

    // Subtle, restrained shadows — design says "1px outline preferred over a shadow".
    visuals.window_shadow = Shadow {
        offset: [0, 2],
        blur: 6,
        spread: 0,
        color: if mode.is_dark() {
            Color32::from_black_alpha(160)
        } else {
            Color32::from_black_alpha(20)
        },
    };
    visuals.popup_shadow = visuals.window_shadow;

    // Buttons & widgets
    let widgets = &mut visuals.widgets;
    let widget_rounding = CornerRadius::same(radius::R_2);

    // Noninteractive: panel separators, frame outlines, default text.
    widgets.noninteractive.bg_fill = p.bg_1;
    widgets.noninteractive.weak_bg_fill = p.bg_1;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.fg_1);
    widgets.noninteractive.corner_radius = widget_rounding;
    widgets.noninteractive.expansion = 0.0;

    // Inactive: at-rest button.
    widgets.inactive.bg_fill = p.bg_2;
    widgets.inactive.weak_bg_fill = p.bg_1;
    // Strong enough to see an empty checkbox.
    widgets.inactive.bg_stroke = Stroke::new(1.0, p.line_strong);
    widgets.inactive.fg_stroke = Stroke::new(1.0, p.fg_1);
    widgets.inactive.corner_radius = widget_rounding;
    widgets.inactive.expansion = 0.0;

    // Hovered: ~6% darker fill (light) / lighter fill (dark), no scaling.
    widgets.hovered.bg_fill = p.bg_3;
    widgets.hovered.weak_bg_fill = p.bg_2;
    widgets.hovered.bg_stroke = Stroke::new(1.0, p.fg_4);
    widgets.hovered.fg_stroke = Stroke::new(1.0, p.fg_0);
    widgets.hovered.corner_radius = widget_rounding;
    widgets.hovered.expansion = 0.0;

    // Active (pressed): one step darker still.
    widgets.active.bg_fill = p.bg_4;
    widgets.active.weak_bg_fill = p.bg_3;
    widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    widgets.active.fg_stroke = Stroke::new(1.0, p.fg_0);
    widgets.active.corner_radius = widget_rounding;
    widgets.active.expansion = 0.0;

    // Focus ring uses Visuals::selection.stroke — already wired above. Make
    // the open dropdown / focused-input visual pick up the accent color.
    widgets.open.bg_fill = p.accent_weak;
    widgets.open.weak_bg_fill = p.bg_2;
    widgets.open.bg_stroke = Stroke::new(1.0, p.accent);
    widgets.open.fg_stroke = Stroke::new(1.0, p.fg_0);
    widgets.open.corner_radius = widget_rounding;
    widgets.open.expansion = 0.0;

    visuals.indent_has_left_vline = false;
    visuals.button_frame = true;
    visuals.collapsing_header_frame = false;
    visuals.striped = true;
    visuals.slider_trailing_fill = true;

    visuals.text_cursor.stroke = Stroke::new(1.0, p.accent);

    visuals
}

/// AugurRS card frame: background fill on `bg_1`, single hairline stroke,
/// 6px corners, dense interior padding. The design system says cards are
/// flat — use this instead of `egui::Frame::group` for panels in the
/// settings / analysis / investigation surfaces.
pub fn card_frame(ui: &egui::Ui) -> egui::Frame {
    let p = palette_for_visuals(ui.visuals());
    egui::Frame::NONE
        .fill(p.bg_1)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(radius::R_3))
        .inner_margin(egui::Margin::symmetric(sp::SP_3 as i8, sp::SP_3 as i8))
}

/// Clamp a sub-area to the available/clip width and enable wrapping, so dense
/// single-row sections don't overflow their panel. Returns the resolved width.
pub fn constrain_section_width(ui: &mut egui::Ui) -> f32 {
    let width = ui.available_width().min(ui.clip_rect().width()).max(0.0);
    ui.set_min_width(width);
    ui.set_max_width(width);
    ui.set_width(width);
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
    width
}

/// Render a terse uppercase section subhead — the workbench design uses
/// these to label sub-areas inside dense panels (`SETTINGS`, `LAYERS`,
/// `STATUS & WARNINGS`).
pub fn section_subhead(ui: &mut egui::Ui, text: &str) {
    let p = palette_for_visuals(ui.visuals());
    ui.add_space(sp::SP_1);
    ui.label(
        egui::RichText::new(text.to_uppercase())
            .size(11.0)
            .color(p.fg_2)
            .strong(),
    );
    ui.add_space(sp::SP_0);
}

/// Tone for chips, metric pills and inline status badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Info,
    Warn,
    Error,
}

impl Tone {
    pub fn color(self, p: &Palette) -> Color32 {
        match self {
            Self::Neutral => p.fg_2,
            Self::Success => p.status_success,
            Self::Info => p.status_info,
            Self::Warn => p.status_warn,
            Self::Error => p.status_error,
        }
    }

    fn bg(self, p: &Palette) -> Color32 {
        let fg = self.color(p);
        if matches!(self, Self::Neutral) {
            p.bg_2
        } else {
            // Tint the foreground colour toward the panel background so the
            // chip reads as muted-coloured fill, not a saturated badge.
            let alpha = if p.bg_0.r() > 200 { 32 } else { 56 };
            Color32::from_rgba_unmultiplied(fg.r(), fg.g(), fg.b(), alpha)
        }
    }

    fn border(self, p: &Palette) -> Color32 {
        if matches!(self, Self::Neutral) {
            p.line
        } else {
            Color32::TRANSPARENT
        }
    }
}

/// Render a small monospace pill chip. Use for plugin phase, dirty
/// indicators, and the layer-count badge in the analysis panel.
pub fn chip(ui: &mut egui::Ui, text: &str, tone: Tone) -> egui::Response {
    let p = palette_for_visuals(ui.visuals());
    let fg = tone.color(&p);
    let bg = tone.bg(&p);
    let border = tone.border(&p);

    let font = egui::FontId::monospace(11.0);
    let text_galley = ui
        .ctx()
        .fonts_mut(|fonts| fonts.layout_no_wrap(text.to_owned(), font.clone(), fg));
    let pad_x = 7.0;
    let pad_y = 2.0;
    let size = egui::vec2(
        text_galley.size().x + pad_x * 2.0,
        text_galley.size().y + pad_y * 2.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let radius = rect.height() * 0.5;
    ui.painter().rect_filled(rect, radius, bg);
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.0, border),
            egui::StrokeKind::Middle,
        );
    }
    let text_pos = egui::pos2(rect.left() + pad_x, rect.top() + pad_y);
    ui.painter().galley(text_pos, text_galley, fg);
    response
}

/// Style a button as the primary action — ink-coloured background, light
/// text, no shadow. Use sparingly: design says one primary per surface.
pub fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(Palette::light().accent)
}

/// Button that starts or stops a recording, in the recording colour.
pub fn record_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE))
        .fill(Palette::light().status_record)
}

/// Title of a floating tool panel. The default heading size is meant for
/// documents and dwarfs a small panel.
pub fn window_title(text: &str) -> egui::RichText {
    egui::RichText::new(text).size(13.0).strong()
}

pub fn window_id(title: &str) -> egui::Id {
    egui::Id::new(("window", title))
}

/// A floating window that opens in the middle of the screen, clear of menus and
/// panels, and stays where the user moves it.
pub fn window(ctx: &egui::Context, title: &str) -> egui::Window<'static> {
    egui::Window::new(window_title(title))
        .id(window_id(title))
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .collapsible(false)
}

/// Gives checkboxes and number fields in a menu their outline back. egui
/// removes it there for the sake of the buttons, and an empty checkbox then
/// cannot be seen. Buttons added after this call get an outline too.
pub fn outline_menu_controls(ui: &mut egui::Ui) {
    let palette = palette_for_visuals(ui.visuals());
    let inactive = &mut ui.visuals_mut().widgets.inactive;
    inactive.bg_stroke = Stroke::new(1.0, palette.line_strong);
    inactive.weak_bg_fill = palette.bg_1;
}

/// A checkbox in a menu.
pub fn menu_checkbox(
    ui: &mut egui::Ui,
    enabled: bool,
    checked: &mut bool,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    ui.scope(|ui| {
        outline_menu_controls(ui);
        ui.add_enabled(enabled, egui::Checkbox::new(checked, text.into()))
    })
    .inner
}

fn escape_id() -> egui::Id {
    egui::Id::new("window_closed_by_escape")
}

/// Once per frame, before anything else reads the keys: Escape belongs to the
/// window in front, if there is one that [`closed_by_escape`] asked for in the
/// previous frame. Only without one does it reach the tools.
pub fn give_escape_to_front_window(ctx: &egui::Context) {
    let front = ctx.memory(|memory| {
        memory
            .areas()
            .top_layer_id(egui::Order::Middle)
            .filter(|layer| memory.areas().is_visible(layer))
            .map(|layer| layer.id)
    });
    let menu_open = egui::Popup::is_any_open(ctx);
    let closable = ctx.data_mut(|data| {
        data.remove_temp::<Vec<egui::Id>>(escape_id())
            .unwrap_or_default()
    });
    let Some(front) = front.filter(|front| !menu_open && closable.contains(front)) else {
        return;
    };
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        ctx.data_mut(|data| data.insert_temp(escape_id(), Some(front)));
    }
}

/// Whether Escape closes the window from [`window`] with this title. Call it
/// in every frame in which the window is open.
pub fn closed_by_escape(ctx: &egui::Context, title: &str) -> bool {
    let id = window_id(title);
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Vec<egui::Id>>(escape_id())
            .push(id);
        let closing = data.get_temp::<Option<egui::Id>>(escape_id()) == Some(Some(id));
        if closing {
            data.remove_temp::<Option<egui::Id>>(escape_id());
        }
        closing
    })
}

/// Height of the header row of every column. The settings panel, the viewer and
/// the analysis panel share it, so their hairlines form one line.
pub const PANEL_HEAD_HEIGHT: f32 = 34.0;

/// Frame for a column that starts with a [`panel_header`]: no margin at the
/// top, so the header sits at the same height everywhere.
pub fn column_frame(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::NONE
        .fill(ui.visuals().panel_fill)
        .inner_margin(egui::Margin {
            left: sp::SP_3 as i8,
            right: sp::SP_3 as i8,
            top: 0,
            bottom: sp::SP_2 as i8,
        })
}

/// Header row of a column with a hairline across the full column width. Mount
/// it first inside a panel that uses [`column_frame`].
pub fn panel_header<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let line = palette_for_visuals(ui.visuals()).line;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), PANEL_HEAD_HEIGHT),
        egui::Sense::hover(),
    );
    ui.painter().hline(
        ui.clip_rect().x_range(),
        rect.bottom(),
        Stroke::new(1.0, line),
    );
    let inner = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = sp::SP_2;
                add_contents(ui)
            },
        )
        .inner;
    ui.add_space(sp::SP_1);
    inner
}

/// Title of a side panel, for use inside [`panel_header`].
pub fn panel_title(ui: &mut egui::Ui, text: &str) {
    let ink = palette_for_visuals(ui.visuals()).ink;
    ui.label(egui::RichText::new(text).size(13.0).strong().color(ink));
}

/// Compact icon-only button rendered as a single phosphor glyph with a
/// hover background. Used by the panel-header collapse toggle and any
/// other "single-glyph button" the design needs (close ×, expand ▸,
/// kebab …). The framed hover/press states inherit `egui::Visuals` so
/// the button matches the rest of the chrome.
pub fn icon_button(ui: &mut egui::Ui, glyph: &str, tooltip: &str) -> egui::Response {
    let p = palette_for_visuals(ui.visuals());
    let size = egui::vec2(22.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    // The glyph is only painted, so screen readers and inspection tools need a name.
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), tooltip)
    });
    let bg = if response.is_pointer_button_down_on() {
        p.bg_3
    } else if response.hovered() {
        p.bg_2
    } else {
        Color32::TRANSPARENT
    };
    let fg = if response.hovered() { p.fg_0 } else { p.fg_2 };
    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius::R_2, bg);
    }
    let font = egui::FontId::proportional(13.0);
    let galley = ui
        .ctx()
        .fonts_mut(|f| f.layout_no_wrap(glyph.to_owned(), font.clone(), fg));
    let pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(pos, galley, fg);
    if !tooltip.is_empty() {
        response.clone().on_hover_text(tooltip)
    } else {
        response
    }
}

/// Two-column inspector row used in the right Workspace panel: a left
/// `aug-label` and a right monospace caption value. Mirrors
/// `.inspector-row` from the design.
///
/// Returns the whole-row response, so callers can attach hover text that
/// explains the value without the user having to find the label exactly.
pub fn inspector_row(ui: &mut egui::Ui, label: &str, value: &str) -> egui::Response {
    let p = palette_for_visuals(ui.visuals());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).size(12.0).color(p.fg_2).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(value)
                    .monospace()
                    .size(11.0)
                    .color(p.fg_2),
            );
        });
    })
    .response
}

/// A wrapping row whose *widgets* wrap as whole units.
///
/// `Ui::horizontal_wrapped` on its own is not enough: egui lays a button's
/// label out against the width still left on the line, so a nearly full row
/// squeezes the next button into a few pixels and its text breaks one
/// character per line instead of the button moving down. Disabling text wrap
/// inside the row makes each widget report its natural width, which is what
/// the wrapping placer needs to decide where the row breaks.
///
/// Use this for any row of buttons or chips that lives in a narrow panel.
pub fn wrap_row<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal_wrapped(|ui| {
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        add_contents(ui)
    })
    .inner
}

/// Width a default [`egui::Button`] occupies for `text`.
///
/// Measured from the laid-out galley plus the style's button padding, so a
/// row centred with [`centered_row`] lands correctly on its very first frame
/// rather than jumping once a measured-last-frame width arrives.
pub fn button_width(ui: &egui::Ui, text: &str) -> f32 {
    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let galley = ui
        .ctx()
        .fonts_mut(|f| f.layout_no_wrap(text.to_owned(), font_id, Color32::WHITE));
    galley.size().x + ui.spacing().button_padding.x * 2.0
}

/// Total width of a row of default buttons, including the spacing between
/// them. Pair with [`centered_row`] to centre a button row.
pub fn button_row_width(ui: &egui::Ui, labels: &[&str]) -> f32 {
    let buttons: f32 = labels.iter().map(|label| button_width(ui, label)).sum();
    let gaps = labels.len().saturating_sub(1) as f32 * ui.spacing().item_spacing.x;
    buttons + gaps
}

/// Lay `add_contents` out left-to-right in a row exactly `width` wide.
///
/// Inside a `top_down(Align::Center)` parent this is what actually centres a
/// row: `Ui::horizontal_centered` centres its contents *vertically* and still
/// starts them at the left edge, which leaves a button row stranded under a
/// centred heading.
pub fn centered_row<R>(
    ui: &mut egui::Ui,
    width: f32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let height = ui.spacing().interact_size.y;
    ui.allocate_ui_with_layout(
        egui::vec2(width.min(ui.available_width()), height),
        egui::Layout::left_to_right(egui::Align::Center),
        add_contents,
    )
    .inner
}

/// Connected pill cluster used by the design's layout toggle. Returns
/// the index of the clicked option, or `None`. The whole strip is
/// painted manually so the active segment inherits the cluster's outer
/// rounding (otherwise an ink-fill on a left/right segment looks like a
/// sharp rectangle inside a rounded frame).
///
/// `tooltips` is positional against `options`; a shorter slice simply leaves
/// the remaining segments without hover text.
pub fn pill_cluster(
    ui: &mut egui::Ui,
    options: &[&str],
    selected: usize,
    enabled: &[bool],
    tooltips: &[&str],
) -> Option<usize> {
    let p = palette_for_visuals(ui.visuals());
    let radius = radius::R_2;
    let segment_pad_x = sp::SP_2;
    let height = 22.0;

    // Measure each segment label so the layout is single-row, fixed-width.
    let font = egui::FontId::monospace(11.0);
    let widths: Vec<f32> = options
        .iter()
        .map(|label| {
            let g = ui
                .ctx()
                .fonts_mut(|f| f.layout_no_wrap((*label).to_owned(), font.clone(), p.fg_1));
            g.size().x + segment_pad_x * 2.0
        })
        .collect();
    let total_width: f32 = widths.iter().sum();
    let (cluster_rect, _) =
        ui.allocate_exact_size(egui::vec2(total_width, height), egui::Sense::hover());
    // Outer cluster outline.
    ui.painter().rect_stroke(
        cluster_rect,
        radius,
        Stroke::new(1.0, p.line_strong),
        egui::StrokeKind::Middle,
    );

    let mut clicked = None;
    let mut x = cluster_rect.left();
    let last_index = options.len().saturating_sub(1);
    for (i, label) in options.iter().enumerate() {
        let w = widths[i];
        let seg_rect =
            egui::Rect::from_min_size(egui::pos2(x, cluster_rect.top()), egui::vec2(w, height));
        x += w;
        let is_on = i == selected;
        let is_enabled = enabled.get(i).copied().unwrap_or(true);
        let fg = if is_on {
            p.bg_1
        } else if is_enabled {
            p.fg_1
        } else {
            p.fg_4
        };
        let painter = ui.painter();
        if is_on {
            // Inset the active fill so it sits inside the outer 1 px border;
            // round only the outer corners that touch the cluster edge.
            let fill_rect = seg_rect.shrink2(egui::vec2(1.0, 1.0));
            let r = if i == 0 && i == last_index {
                CornerRadius::same(radius.saturating_sub(1))
            } else if i == 0 {
                CornerRadius {
                    nw: radius.saturating_sub(1),
                    sw: radius.saturating_sub(1),
                    ne: 0,
                    se: 0,
                }
            } else if i == last_index {
                CornerRadius {
                    ne: radius.saturating_sub(1),
                    se: radius.saturating_sub(1),
                    nw: 0,
                    sw: 0,
                }
            } else {
                CornerRadius::ZERO
            };
            painter.rect_filled(fill_rect, r, p.ink);
        }
        // Hairline divider between segments.
        if i < last_index {
            painter.line_segment(
                [seg_rect.right_top(), seg_rect.right_bottom()],
                Stroke::new(1.0, p.line_strong),
            );
        }
        let galley = ui
            .ctx()
            .fonts_mut(|f| f.layout_no_wrap((*label).to_owned(), font.clone(), fg));
        let text_pos = egui::pos2(
            seg_rect.center().x - galley.size().x * 0.5,
            seg_rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, fg);
        let response = ui
            .interact(
                seg_rect,
                ui.id().with(("pill_cluster_segment", label, i)),
                egui::Sense::click(),
            )
            .on_hover_cursor(if is_enabled {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::NotAllowed
            });
        let response = match tooltips.get(i) {
            Some(tooltip) => response.on_hover_text(*tooltip),
            None => response,
        };
        if is_enabled && response.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// AugurRS-styled collapse — chevron + caret + label header with an
/// optional right counter. Body is laid out via the closure. Persists
/// open/closed state by `id_source` like egui's `CollapsingHeader`.
pub fn collapse<R>(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    default_open: bool,
    right: Option<&str>,
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    collapse_with(
        ui,
        id_source,
        label,
        default_open,
        |ui| {
            if let Some(right) = right {
                collapse_count(ui, right);
            }
        },
        body,
    )
}

/// Counter at the right end of a [`collapse`] header.
pub fn collapse_count(ui: &mut egui::Ui, text: &str) {
    let color = palette_for_visuals(ui.visuals()).fg_3;
    ui.label(
        egui::RichText::new(text)
            .monospace()
            .size(11.0)
            .color(color),
    );
}

/// [`collapse`] with controls of its own at the right end of the header, laid
/// out from right to left.
pub fn collapse_with<R>(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    default_open: bool,
    right: impl FnOnce(&mut egui::Ui),
    body: impl FnOnce(&mut egui::Ui) -> R,
) -> Option<R> {
    let id = ui.id().with(id_source);
    let mut open = ui
        .ctx()
        .data_mut(|d| d.get_persisted::<bool>(id))
        .unwrap_or(default_open);
    let p = palette_for_visuals(ui.visuals());
    let chevron = if open {
        egui_phosphor::regular::CARET_DOWN
    } else {
        egui_phosphor::regular::CARET_RIGHT
    };
    let header_response = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = sp::SP_1;
            let response = ui
                .add(
                    egui::Label::new(
                        egui::RichText::new(format!("{chevron}  {label}"))
                            .size(12.0)
                            .strong()
                            .color(p.ink),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
            response
        })
        .inner;
    if header_response.clicked() {
        open = !open;
        ui.ctx().data_mut(|d| d.insert_persisted(id, open));
    }
    if open {
        let r = ui
            .indent(id.with("body"), |ui| {
                ui.add_space(sp::SP_0);
                body(ui)
            })
            .inner;
        Some(r)
    } else {
        None
    }
}

/// Result from [`layer_row`].
pub struct LayerRowResponse {
    pub row: egui::Response,
    pub visible_changed: Option<bool>,
}

/// Compact layer row matching `.layer-row` from the design: eye toggle +
/// 10×10 swatch + name (mono, fg_1) + count (mono, fg_3). Returns the
/// full row response plus the new `visible` value when the eye is clicked.
pub fn layer_row(
    ui: &mut egui::Ui,
    id_source: impl std::hash::Hash + std::fmt::Debug,
    visible: bool,
    color: [u8; 4],
    name: &str,
    count: &str,
) -> LayerRowResponse {
    let p = palette_for_visuals(ui.visuals());
    let row_id = ui.id().with(id_source);
    let mut visible_changed: Option<bool> = None;
    let row_height = 22.0;
    // Allocate the full row width up front so the trailing right-aligned
    // count anchors to the right edge without forcing the parent panel to
    // grow. Without this allocation a nested `right_to_left` block ends up
    // measuring its desired width from content, which expands the right
    // SidePanel when many layers exist.
    let row_response = ui
        .push_id(row_id, |ui| {
            let row_width = ui.available_width();
            ui.allocate_ui_with_layout(
                egui::vec2(row_width, row_height),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    ui.spacing_mut().item_spacing.x = sp::SP_2;
                    let glyph = if visible {
                        egui_phosphor::regular::EYE
                    } else {
                        egui_phosphor::regular::EYE_SLASH
                    };
                    ui.push_id("visibility", |ui| {
                        if ui
                            .add(
                                egui::Label::new(
                                    egui::RichText::new(glyph).size(13.0).color(p.fg_2),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            visible_changed = Some(!visible);
                        }
                    });
                    // 10×10 swatch with hairline border.
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        rect,
                        radius::R_1,
                        Color32::from_rgba_unmultiplied(color[0], color[1], color[2], color[3]),
                    );
                    ui.painter().rect_stroke(
                        rect,
                        radius::R_1,
                        Stroke::new(1.0, Color32::from_black_alpha(40)),
                        egui::StrokeKind::Middle,
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(name)
                                .monospace()
                                .size(11.0)
                                .color(p.fg_1),
                        )
                        // Selectable text would take the clicks of the row.
                        .selectable(false)
                        .truncate(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(count)
                                    .monospace()
                                    .size(11.0)
                                    .color(p.fg_3),
                            )
                            .selectable(false),
                        );
                    });
                },
            )
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
        })
        .inner;
    row_response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), name));
    LayerRowResponse {
        row: row_response,
        visible_changed,
    }
}

/// Helper for the design's `.field` block — label with optional bracketed
/// `[unit]`. Caller follows up with the input widget(s).
pub fn field_label(ui: &mut egui::Ui, label: &str, unit: Option<&str>) {
    let p = palette_for_visuals(ui.visuals());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = sp::SP_1;
        ui.label(egui::RichText::new(label).size(12.0).color(p.fg_2).strong());
        if let Some(unit) = unit {
            ui.label(
                egui::RichText::new(format!("[{unit}]"))
                    .monospace()
                    .size(11.0)
                    .color(p.fg_3),
            );
        }
    });
}

/// Fixed dark background for the data viewport canvas. Independent of theme.
pub const CANVAS_BG: Color32 = Color32::from_rgb(0x0a, 0x0d, 0x12);

/// 22×22 icon-only toggle button used in the viewer toolbar. Mirrors the
/// design's `.icon-btn` — transparent at rest, `bg-2` on hover,
/// `accent-weak` fill + `accent-press` fg when active.
pub fn icon_toggle_button(
    ui: &mut egui::Ui,
    active: bool,
    glyph: &str,
    tooltip: &str,
) -> egui::Response {
    toggle_button(ui, active, glyph, tooltip, false)
}

fn toggle_button(
    ui: &mut egui::Ui,
    active: bool,
    glyph: &str,
    tooltip: &str,
    mirrored: bool,
) -> egui::Response {
    let p = palette_for_visuals(ui.visuals());
    let size = egui::vec2(22.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, tooltip)
    });

    let bg = if active {
        p.accent_weak
    } else if response.is_pointer_button_down_on() {
        p.bg_3
    } else if response.hovered() {
        p.bg_2
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        p.accent_press
    } else if response.hovered() {
        p.fg_0
    } else {
        p.fg_1
    };

    let painter = ui.painter();
    if bg != Color32::TRANSPARENT {
        painter.rect_filled(rect, radius::R_2, bg);
    }
    let font = egui::FontId::proportional(14.0);
    let galley = ui
        .ctx()
        .fonts_mut(|f| f.layout_no_wrap(glyph.to_owned(), font.clone(), fg));
    let pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    if mirrored {
        // The sidebar glyph is symmetric under a half turn except for the side
        // its bar is on, so turning it mirrors it.
        painter.add(
            egui::epaint::TextShape::new(pos, galley, fg)
                .with_angle_and_anchor(std::f32::consts::PI, egui::Align2::CENTER_CENTER),
        );
    } else {
        painter.galley(pos, galley, fg);
    }

    let response = if !tooltip.is_empty() {
        response.on_hover_text(tooltip)
    } else {
        response
    };
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// [`icon_toggle_button`] with a horizontally mirrored glyph, for the control
/// of the right-hand panel.
pub fn icon_toggle_button_mirrored(
    ui: &mut egui::Ui,
    active: bool,
    glyph: &str,
    tooltip: &str,
) -> egui::Response {
    toggle_button(ui, active, glyph, tooltip, true)
}

/// Vertical toolbar separator — 1px wide, 18px tall, `line` colour,
/// with 6px horizontal margins on each side.
pub fn toolbar_separator(ui: &mut egui::Ui) {
    let p = palette_for_visuals(ui.visuals());
    let size = egui::vec2(1.0 + 6.0 * 2.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let line_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(1.0, 18.0));
    ui.painter().rect_filled(line_rect, 0.0, p.line);
}

/// Apply the standard AugurRS spacing/typography baselines on top of an
/// `egui::Style`. Called once after `set_visuals` so that panel paddings,
/// item spacing and tabular numerals match the design.
pub fn apply_style(style: &mut egui::Style) {
    let s = &mut style.spacing;
    s.item_spacing = Vec2::new(sp::SP_2, sp::SP_1);
    s.button_padding = Vec2::new(sp::SP_2, sp::SP_1);
    s.menu_margin = egui::Margin::symmetric(sp::SP_1 as i8, sp::SP_1 as i8);
    s.window_margin = egui::Margin::same(sp::SP_3 as i8);
    s.indent = sp::SP_4;
    s.interact_size.y = 22.0;
    s.icon_width = 14.0;
    s.icon_width_inner = 8.0;
    s.icon_spacing = sp::SP_1;
    s.combo_width = 140.0;
    // egui's 9 points are hard to read.
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
}

/// Style both themes of `ctx` and make `mode` the active one. `None` follows
/// the appearance of the desktop, also when it changes while the app runs.
pub fn apply_mode(ctx: &egui::Context, mode: Option<ThemeMode>) {
    ctx.set_visuals_of(egui::Theme::Light, visuals(ThemeMode::Light));
    ctx.set_visuals_of(egui::Theme::Dark, visuals(ThemeMode::Dark));
    ctx.all_styles_mut(apply_style);
    ctx.set_theme(match mode {
        None => egui::ThemePreference::System,
        Some(ThemeMode::Light) => egui::ThemePreference::Light,
        Some(ThemeMode::Dark) => egui::ThemePreference::Dark,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proportional_font_covers_ui_symbols() {
        let ctx = egui::Context::default();
        ctx.set_fonts(super::font_definitions());
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let font = egui::FontId::proportional(13.0);
        // `has_glyph` reports false for every glyph that shares a face with
        // egui's replacement character (NotoEmoji here), so `◀▶❄` are left out.
        let symbols = format!("←↑→↓≈−⌘▸●□◯○…µ{}", egui_phosphor::regular::CHECK);
        for symbol in symbols.chars() {
            assert!(
                ctx.fonts_mut(|fonts| fonts.has_glyph(&font, symbol)),
                "{symbol:?} has no proportional glyph"
            );
        }
    }

    #[test]
    fn chosen_theme_survives_a_desktop_appearance_change() {
        for (mode, desktop) in [
            (ThemeMode::Light, egui::Theme::Dark),
            (ThemeMode::Dark, egui::Theme::Light),
        ] {
            let ctx = egui::Context::default();
            apply_mode(&ctx, Some(mode));
            let input = egui::RawInput {
                system_theme: Some(desktop),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |_| {});
            let active = ctx.style_of(ctx.theme()).visuals.clone();
            assert_eq!(active.dark_mode, mode.is_dark());
            assert_eq!(active.panel_fill, visuals(mode).panel_fill);
        }
    }

    #[test]
    fn system_theme_follows_the_desktop_while_running() {
        let ctx = egui::Context::default();
        apply_mode(&ctx, None);
        for (desktop, mode) in [
            (egui::Theme::Light, ThemeMode::Light),
            (egui::Theme::Dark, ThemeMode::Dark),
            (egui::Theme::Light, ThemeMode::Light),
        ] {
            let input = egui::RawInput {
                system_theme: Some(desktop),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |_| {});
            let active = ctx.style_of(ctx.theme()).visuals.clone();
            assert_eq!(active.panel_fill, visuals(mode).panel_fill);
        }
    }
}
