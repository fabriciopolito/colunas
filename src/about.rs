//! Janela "Sobre o Colunas" (menu ≡ → Sobre o Colunas).
//!
//! Usa o `gtk::AboutDialog` do sistema, que segue o tema, os ícones e as
//! cores do usuário. A versão vem do Cargo.toml, então acompanha os releases.

use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;

use crate::i18n::{self, Lang};

pub fn show(parent: &gtk::Window) {
    let dialog = gtk::AboutDialog::new();
    dialog.set_transient_for(Some(parent));
    dialog.set_modal(true);
    dialog.set_title(tr!("Sobre o Colunas"));
    dialog.set_program_name("Colunas");
    dialog.set_version(Some(env!("CARGO_PKG_VERSION")));

    let comments = format!(
        "{}\n\n{}\n\n{}",
        tr!("Seus arquivos, uma coluna de cada vez."),
        tr!("Gerenciador de arquivos para Linux, feito para se sentir em casa no seu sistema: respeita o tema, os ícones e as cores que você escolheu."),
        tr!("Feito no Brasil, em Rust + GTK."),
    );
    dialog.set_comments(Some(&comments));
    dialog.set_website(Some("https://github.com/fabriciopolito/colunas"));
    dialog.set_website_label(Some("github.com/fabriciopolito/colunas"));
    dialog.set_copyright(Some("© 2026 Fabricio Polito"));
    dialog.set_license_type(gtk::License::MitX11);

    // Créditos: seções próprias no lugar do "Criado por" padrão.
    dialog.add_credit_section(
        tr!("Ideia, arquitetura e direção"),
        &["Fabricio Polito <fabriciopolito@gmail.com>"],
    );
    dialog.add_credit_section(
        tr!("Desenvolvimento com IA"),
        &[tr!("Claude, da Anthropic https://www.anthropic.com/claude")],
    );
    dialog.add_credit_section(
        tr!("Testes e compilação"),
        &["Leonardo Kiyota <leokiyota@gmail.com>"],
    );
    dialog.add_credit_section(
        tr!("Construído sobre"),
        &[
            "Rust https://www.rust-lang.org",
            "gtk-rs https://gtk-rs.org",
            "GTK 3 https://www.gtk.org",
            "GLib / GIO",
            tr!("GtkSourceView 4 (cores de sintaxe)"),
            tr!("GStreamer (músicas)"),
            tr!("gdk-pixbuf · kamadak-exif (fotos e dados EXIF)"),
            tr!("zip · tar · flate2 · bzip2 · xz2 (comprimir/extrair)"),
            tr!("similar (comparar arquivos)"),
            tr!("regex (busca e renomear em lote)"),
        ],
    );
    if i18n::current() != Lang::PtBr {
        dialog.add_credit_section(tr!("Tradução para o inglês"), &["Fabricio Polito", "Claude"]);
    }

    // Sem ícone: o diálogo não tem logo, e a imagem vazia que o GTK
    // reserva para ele é escondida para não sobrar espaço no topo.
    dialog.set_logo(None::<&Pixbuf>);
    if let Some(image) = first_image(dialog.content_area().upcast_ref()) {
        image.hide();
        image.set_no_show_all(true);
    }

    dialog.connect_response(|d, _| d.close());
    dialog.show();
}

/// Primeira `gtk::Image` dentro do widget (no AboutDialog, é a do logo).
fn first_image(widget: &gtk::Widget) -> Option<gtk::Image> {
    if let Some(image) = widget.downcast_ref::<gtk::Image>() {
        return Some(image.clone());
    }
    widget
        .downcast_ref::<gtk::Container>()?
        .children()
        .iter()
        .find_map(first_image)
}
