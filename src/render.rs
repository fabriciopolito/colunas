//! Desenho das linhas das listas, usando só cores tiradas do tema do Mint
//! (nada de CSS próprio): o cinza da seleção nas colunas inativas, a seta
//! ">" discreta e as miniaturas nítidas em telas HiDPI.

use gtk::gdk::prelude::GdkPixbufExt;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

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
    let thumb = thumb.map(|pb| fit_cell(cell, scale, pb));
    match thumb.and_then(|pb| pb.create_surface(scale, None::<&gdk::Window>)) {
        Some(surface) => cell.set_property("surface", &surface),
        None => cell.set_property("gicon", icon),
    }
}

/// Miniatura maior que a célula (o zoom acabou de diminuir e a miniatura no
/// tamanho novo ainda está sendo lida): reduz para caber, sem vazar para as
/// linhas vizinhas. Fora desse momento a miniatura já cabe e nada muda.
fn fit_cell(cell: &gtk::CellRenderer, scale: i32, pb: Pixbuf) -> Pixbuf {
    let (fw, fh) = cell.fixed_size();
    let (xpad, ypad) = cell.padding();
    let inner = ((fw - 2 * xpad).min(fh - 2 * ypad)) * scale.max(1);
    let (w, h) = (pb.width(), pb.height());
    if fw <= 0 || fh <= 0 || inner <= 0 || (w <= inner && h <= inner) {
        return pb;
    }
    let ratio = (inner as f64 / w as f64).min(inner as f64 / h as f64);
    let nw = ((w as f64 * ratio).round() as i32).max(1);
    let nh = ((h as f64 * ratio).round() as i32).max(1);
    pb.scale_simple(nw, nh, gtk::gdk_pixbuf::InterpType::Bilinear).unwrap_or(pb)
}

// ----------------------------------------------------------------------
// Nome dos itens na grade de Ícones: até 3 linhas
// ----------------------------------------------------------------------

/// Linhas do nome embaixo do ícone; o que passar vira "…" no meio
/// (a extensão continua visível).
const NAME_LINES: i32 = 3;

/// Texto do nome já quebrado em até 3 linhas, centralizado, para `width` px.
pub fn name_layout(widget: &gtk::Widget, text: &str, width: i32) -> pango::Layout {
    let layout = widget.create_pango_layout(Some(text));
    layout.set_width(width.max(1) * pango::SCALE);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_ellipsize(pango::EllipsizeMode::Middle);
    layout.set_height(-NAME_LINES);
    layout.set_alignment(pango::Alignment::Center);
    layout
}

/// Altura (px) das 3 linhas do nome, na fonte atual do widget.
pub fn name_height(widget: &gtk::Widget) -> i32 {
    let sample = vec!["Ag"; NAME_LINES as usize].join("\n");
    widget.create_pango_layout(Some(&sample)).pixel_size().1
}

mod lines_text {
    use gtk::prelude::*;
    use gtk::subclass::prelude::*;
    use gtk::{gdk, glib};

    /// O desenhista de texto do GTK, mudando só o desenho: o GTK3 não tem
    /// "no máximo N linhas" (com reticências ele corta em 1 linha). Ele é
    /// usado com tamanho fixo, então o GTK não mede o texto de cada item:
    /// só os itens visíveis passam por aqui.
    #[derive(Default)]
    pub struct LinesText;

    #[glib::object_subclass]
    impl ObjectSubclass for LinesText {
        const NAME: &'static str = "ColunasLinesText";
        type Type = super::LinesText;
        type ParentType = gtk::CellRendererText;
    }

    impl ObjectImpl for LinesText {}

    impl CellRendererImpl for LinesText {
        fn render<P: IsA<gtk::Widget>>(
            &self,
            cr: &gtk::cairo::Context,
            widget: &P,
            _background_area: &gdk::Rectangle,
            cell_area: &gdk::Rectangle,
            flags: gtk::CellRendererState,
        ) {
            let cell = self.obj();
            let widget = widget.as_ref();
            let Some(text) = cell.property::<Option<String>>("text") else { return };
            let (xpad, ypad) = cell.padding();
            let layout = super::name_layout(widget, &text, cell_area.width() - 2 * xpad);
            // Mesmo estado que o GTK usaria: selecionado, esmaecido (oculto)...
            let ctx = widget.style_context();
            let state = cell.state(Some(widget), flags);
            ctx.save();
            ctx.set_state(state);
            cr.save().ok();
            cr.rectangle(
                cell_area.x() as f64,
                cell_area.y() as f64,
                cell_area.width() as f64,
                cell_area.height() as f64,
            );
            cr.clip();
            gtk::render_layout(
                &ctx,
                cr,
                (cell_area.x() + xpad) as f64,
                (cell_area.y() + ypad) as f64,
                &layout,
            );
            cr.restore().ok();
            ctx.restore();
        }
    }

    impl CellRendererTextImpl for LinesText {}
}

glib::wrapper! {
    pub struct LinesText(ObjectSubclass<lines_text::LinesText>)
        @extends gtk::CellRendererText, gtk::CellRenderer;
}

/// Desenhista do nome na grade de Ícones (até 3 linhas, "…" no meio).
pub fn lines_text_renderer() -> gtk::CellRendererText {
    glib::Object::new::<LinesText>().upcast()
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
