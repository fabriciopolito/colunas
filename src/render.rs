//! Desenho das linhas das listas, usando só cores tiradas do tema do Mint
//! (nada de CSS próprio): o cinza da seleção nas colunas inativas, a seta
//! ">" discreta e as miniaturas nítidas em telas HiDPI.

use gtk::gdk::prelude::GdkPixbufExt;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{gdk, gio};

/// Cores e setas calculadas a partir do tema atual.
pub struct Palette {
    /// Fundo da seleção nas colunas que não estão ativas (cinza).
    pub inactive_bg: gdk::RGBA,
    /// Cor do texto normal (usada sobre o fundo cinza).
    pub text: gdk::RGBA,
    pub arrow_normal: Option<gtk::cairo::Surface>,
    pub arrow_selected: Option<gtk::cairo::Surface>,
    pub arrow_inactive: Option<gtk::cairo::Surface>,
}

fn lookup(ctx: &gtk::StyleContext, names: &[&str], fallback: gdk::RGBA) -> gdk::RGBA {
    names
        .iter()
        .find_map(|n| ctx.lookup_color(n))
        .unwrap_or(fallback)
}

/// Mistura duas cores: `t` = 0 dá `a`, `t` = 1 dá `b`.
fn mix(a: &gdk::RGBA, b: &gdk::RGBA, t: f64) -> gdk::RGBA {
    gdk::RGBA::new(
        a.red() + (b.red() - a.red()) * t,
        a.green() + (b.green() - a.green()) * t,
        a.blue() + (b.blue() - a.blue()) * t,
        1.0,
    )
}

impl Palette {
    pub fn for_widget(widget: &impl IsA<gtk::Widget>) -> Palette {
        let ctx = widget.as_ref().style_context();
        let white = gdk::RGBA::new(1.0, 1.0, 1.0, 1.0);
        let black = gdk::RGBA::new(0.0, 0.0, 0.0, 1.0);
        let base = lookup(&ctx, &["theme_base_color", "base_color"], white);
        let text = lookup(&ctx, &["theme_text_color", "text_color", "theme_fg_color"], black);
        let selected_fg = lookup(&ctx, &["theme_selected_fg_color", "selected_fg_color"], white);
        let scale = widget.as_ref().scale_factor();
        Palette {
            inactive_bg: mix(&base, &text, 0.15),
            text,
            arrow_normal: arrow(&mix(&base, &text, 0.45), scale),
            arrow_selected: arrow(&selected_fg, scale),
            arrow_inactive: arrow(&mix(&base, &text, 0.6), scale),
        }
    }
}

/// Seta ">" pequena (12 px) pintada na cor pedida.
fn arrow(color: &gdk::RGBA, scale: i32) -> Option<gtk::cairo::Surface> {
    let theme = gtk::IconTheme::default()?;
    let info = theme.lookup_icon_for_scale(
        "go-next-symbolic",
        12,
        scale,
        gtk::IconLookupFlags::FORCE_SIZE,
    )?;
    let (pixbuf, _) = info.load_symbolic(color, None, None, None).ok()?;
    pixbuf.create_surface(scale, None::<&gdk::Window>)
}

/// Mostra a miniatura (se houver) ou o ícone do tema numa célula.
pub fn set_cell_image(cell: &gtk::CellRenderer, scale: i32, thumb: Option<Pixbuf>, icon: &gio::Icon) {
    match thumb.and_then(|pb| pb.create_surface(scale, None::<&gdk::Window>)) {
        Some(surface) => cell.set_property("surface", &surface),
        None => cell.set_property("gicon", icon),
    }
}

/// Liga ou desliga o fundo cinza de "selecionado, mas coluna inativa".
pub fn set_inactive_selection(cell: &gtk::CellRenderer, palette: &Palette, on: bool) {
    if on {
        cell.set_property("cell-background-rgba", &palette.inactive_bg);
    } else {
        cell.set_property("cell-background-set", false);
    }
    if let Some(text) = cell.downcast_ref::<gtk::CellRendererText>() {
        if on {
            text.set_property("foreground-rgba", &palette.text);
        } else {
            text.set_property("foreground-set", false);
        }
    }
}
