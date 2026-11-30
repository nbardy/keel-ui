//! Containers: `panel`, `glass` and `inset`.
use crate::common::surface;
use kit_core::kurbo::Vec2;
use kit_core::peniko::Color;
use kit_core::{Backdrop, Border, Shadow, Surface, Theme};
use kit_view::panel as panel_node;
use kit_view::{Node, Style};

/// Raised surface with a 1px border and a soft drop shadow (the HUD's `panel`). `style` decides size and content flow.
pub fn panel<Msg>(theme: &Theme, style: Style, children: Vec<Node<Msg>>) -> Node<Msg> {
    let c = &theme.colors;
    let shadow = Shadow::Drop {
        offset: Vec2::new(0.0, 2.0),
        blur: 6.0,
        spread: 0.0,
        color: c.scrim,
    };
    let border = Border::Solid {
        width: 1.0,
        color: c.field_border,
    };
    panel_node(
        style,
        surface(c.surface, theme.radii.lg, border, shadow),
        children,
    )
}

/// Frosted glass over the game scene: the backdrop blurred (Gaussian sigma 20 px) under the theme's surface at 55%,
/// a light hairline edge and the panel's soft shadow. Where the renderer has no backdrop it is the translucent
/// surface alone. Another tint or strength is a `kit_view::panel` with its own `Surface { backdrop, .. }`.
pub fn glass<Msg>(theme: &Theme, style: Style, children: Vec<Node<Msg>>) -> Node<Msg> {
    let c = &theme.colors;
    let surface = Surface {
        backdrop: Backdrop::Blur { radius: 20.0 },
        ..surface(
            c.surface.multiply_alpha(0.55),
            theme.radii.lg,
            Border::Solid {
                width: 1.0,
                color: Color::WHITE.with_alpha(0.18),
            },
            Shadow::Drop {
                offset: Vec2::new(0.0, 2.0),
                blur: 6.0,
                spread: 0.0,
                color: c.scrim,
            },
        )
    };
    panel_node(style, surface, children)
}

/// Recessed well (bar tracks, slot backgrounds): darker than the panel, no border, no shadow.
pub fn inset<Msg>(theme: &Theme, style: Style, children: Vec<Node<Msg>>) -> Node<Msg> {
    panel_node(
        style,
        surface(
            theme.colors.surface_inset,
            theme.radii.md,
            Border::None,
            Shadow::None,
        ),
        children,
    )
}
