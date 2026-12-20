//! The web app's colours (kestrel/web/index.html :root), dark and light, as app/theme.h has them, and egui's look set from
//! them as the Qt style sheet sets Qt's.

use eframe::egui::{self, Color32, CornerRadius, Stroke, Visuals};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub panel2: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent2: Color32,
    pub win: Color32,
    pub loss: Color32,
}

pub const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: hex(0x0A0C11),
            panel: hex(0x12151C),
            panel2: hex(0x181C25),
            line: hex(0x232837),
            text: hex(0xE6E8EE),
            muted: hex(0x8A91A3),
            accent: hex(0xF97316),
            accent2: hex(0xFDBA74),
            win: hex(0x22C55E),
            loss: hex(0xEF4444),
        }
    } else {
        Palette {
            bg: hex(0xF5F6F8),
            panel: hex(0xFFFFFF),
            panel2: hex(0xF0F2F6),
            line: hex(0xE2E5EC),
            text: hex(0x111827),
            muted: hex(0x6B7280),
            accent: hex(0xF97316),
            accent2: hex(0xC2410C),
            win: hex(0x16A34A),
            loss: hex(0xDC2626),
        }
    }
}

pub fn apply(ctx: &egui::Context, dark: bool) {
    let p = palette(dark);
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.override_text_color = Some(p.text);
    v.panel_fill = p.bg;
    v.window_fill = p.panel;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.extreme_bg_color = p.panel;
    v.faint_bg_color = p.panel2;
    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.hyperlink_color = p.accent;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.weak_bg_fill = p.panel2;
        w.bg_fill = p.panel2;
        w.bg_stroke = Stroke::new(1.0, p.line);
        w.corner_radius = CornerRadius::same(8);
        w.fg_stroke = Stroke::new(1.0, p.text);
    }
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = egui::vec2(14.0, 6.0);
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        s.text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
    });
}
