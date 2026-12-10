//! Janela "Atalhos de teclado" (Ajuda → Atalhos de teclado, Ctrl+?).
//!
//! Usa a `GtkShortcutsWindow` do sistema, que segue o tema do usuário e já
//! tem busca. Os atalhos da janela vêm de `window::set_accels`; as teclas
//! tratadas dentro das listas (Ctrl+C, Delete, Espaço...) vêm de
//! `item_view::handle_operation_keys`. Ao mudar um atalho lá, mude aqui.

use gtk::prelude::*;

/// Grupos de atalhos: (título do grupo, [(descrição, teclas)]).
/// Teclas no formato do GTK; várias separadas por espaço e faixas com "...".
fn groups() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    vec![
        (
            tr!("Janelas e abas"),
            vec![
                (tr!("Nova janela"), "<Control>n"),
                (tr!("Nova aba"), "<Control>t"),
                (tr!("Fechar aba"), "<Control>w"),
                (tr!("Próxima aba"), "<Control>Page_Down <Control>Tab"),
                (tr!("Aba anterior"), "<Control>Page_Up <Control><Shift>Tab"),
            ],
        ),
        (
            tr!("Navegação"),
            vec![
                (tr!("Voltar"), "<Alt>Left <Control>bracketleft"),
                (tr!("Avançar"), "<Alt>Right <Control>bracketright"),
                (tr!("Pasta pessoal"), "<Control><Shift>h"),
                (tr!("Documentos"), "<Control><Shift>o"),
                (tr!("Downloads"), "<Control><Alt>l"),
                (tr!("Área de trabalho"), "<Control><Shift>d"),
                (tr!("Ir para pasta…"), "<Control>l <Control><Shift>g"),
                (tr!("Buscar"), "<Control>f"),
                (tr!("Paleta de comandos…"), "<Control>p"),
                (tr!("Conectar a servidor…"), "<Control>k"),
            ],
        ),
        (
            tr!("Arquivos"),
            vec![
                (tr!("Abrir"), "<Control>o"),
                (tr!("Renomear…"), "Return"),
                (tr!("Nova pasta"), "<Control><Shift>n"),
                (tr!("Nova pasta com seleção"), "<Control><Alt>n"),
                (tr!("Duplicar"), "<Control>d"),
                (tr!("Copiar"), "<Control>c"),
                (tr!("Recortar"), "<Control>x"),
                (tr!("Colar"), "<Control>v"),
                (tr!("Mover para a lixeira"), "Delete <Control>BackSpace"),
                (tr!("Excluir permanentemente…"), "<Shift>Delete"),
                (tr!("Esvaziar Lixeira…"), "<Control><Shift>Delete"),
                (tr!("Desfazer"), "<Control>z"),
                (tr!("Refazer"), "<Control><Shift>z <Control>y"),
                (tr!("Propriedades"), "<Control>i"),
                (tr!("Pré-visualização rápida"), "space"),
                (tr!("Adicionar à Prateleira"), "<Control><Shift>b"),
            ],
        ),
        (
            tr!("Exibição"),
            vec![
                (tr!("Atualizar a pasta"), "F5"),
                (tr!("Como ícones"), "<Control>1"),
                (tr!("Como lista"), "<Control>2"),
                (tr!("Como colunas"), "<Control>3"),
                (tr!("Como galeria"), "<Control>4"),
                (tr!("Aumentar zoom"), "<Control>plus <Control>equal"),
                (tr!("Reduzir zoom"), "<Control>minus"),
                (tr!("Tamanho normal"), "<Control>0"),
                (tr!("Arquivos ocultos"), "<Control>h <Control><Shift>period"),
                (tr!("Barra lateral"), "<Control><Alt>s"),
                (tr!("Barra de caminho"), "<Control><Alt>p"),
                (tr!("Barra de status"), "<Control>slash"),
                (tr!("Painel de pré-visualização"), "<Control><Shift>p"),
                (tr!("Prateleira"), "<Control><Alt>b"),
            ],
        ),
        (
            tr!("Terminal"),
            vec![
                (tr!("Mostrar ou ocultar o terminal"), "F4"),
                (tr!("Copiar no terminal"), "<Control><Shift>c"),
                (tr!("Colar no terminal"), "<Control><Shift>v"),
                (tr!("Nova aba de terminal"), "<Control><Shift>t"),
                (tr!("Fechar aba de terminal"), "<Control><Shift>w"),
                (tr!("Próxima aba de terminal"), "<Control>Page_Down"),
                (tr!("Aba de terminal anterior"), "<Control>Page_Up"),
                (tr!("Aumentar o texto do terminal"), "<Control>plus <Control>equal"),
                (tr!("Diminuir o texto do terminal"), "<Control>minus"),
                (tr!("Texto do terminal no tamanho normal"), "<Control>0"),
            ],
        ),
        (
            tr!("Etiquetas"),
            vec![
                (tr!("Pôr ou tirar as etiquetas 1 a 7"), "<Control><Alt>1...7"),
                (tr!("Tirar todas as etiquetas"), "<Control><Alt>0"),
            ],
        ),
        (
            tr!("Ajuda"),
            vec![(tr!("Atalhos de teclado"), "<Control>question <Control>F1")],
        ),
    ]
}

/// Escapa o texto para pôr dentro do XML do GtkBuilder.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn property(xml: &mut String, name: &str, value: &str) {
    xml.push_str(&format!("<property name=\"{name}\">{}</property>", escape(value)));
}

pub fn show(parent: &gtk::Window) {
    let mut xml = String::from("<interface><object class=\"GtkShortcutsWindow\" id=\"window\">");
    property(&mut xml, "modal", "1");
    xml.push_str("<child><object class=\"GtkShortcutsSection\">");
    property(&mut xml, "visible", "1");
    property(&mut xml, "section-name", "main");
    // Quantas linhas cabem numa coluna antes de passar para a próxima.
    property(&mut xml, "max-height", "16");
    for (title, items) in groups() {
        xml.push_str("<child><object class=\"GtkShortcutsGroup\">");
        property(&mut xml, "visible", "1");
        property(&mut xml, "title", title);
        for (label, keys) in items {
            xml.push_str("<child><object class=\"GtkShortcutsShortcut\">");
            property(&mut xml, "visible", "1");
            property(&mut xml, "title", label);
            property(&mut xml, "accelerator", keys);
            xml.push_str("</object></child>");
        }
        xml.push_str("</object></child>");
    }
    xml.push_str("</object></child></object></interface>");

    let builder = gtk::Builder::from_string(&xml);
    let Some(window) = builder.object::<gtk::Window>("window") else { return };
    window.set_title(tr!("Atalhos de teclado"));
    window.set_transient_for(Some(parent));
    // No meio da tela (e não sobre a janela do Colunas).
    window.set_position(gtk::WindowPosition::Center);
    window.show();
}
