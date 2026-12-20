//! Colunas — gerenciador de arquivos com visualização em colunas e a cara
//! do Linux Mint (GTK3, tema e ícones do sistema).

// Primeiro: as macros de tradução (tr!, trn!...) valem para os módulos abaixo.
#[macro_use]
mod i18n;

mod about;
mod admin;
mod archive;
mod archive_browse;
mod audio;
mod batch_rename;
mod column_view;
mod compare;
mod compress_dialog;
mod conflict;
mod connect_server;
mod dnd;
mod duplicates;
mod editor;
mod editor_window;
mod file_diff;
mod file_ops;
mod git;
mod git_lists;
mod git_panel;
mod git_windows;
mod item_view;
mod jobs;
mod keymap;
mod permissions;
mod properties;
mod provenance;
mod quicklook;
mod render;
mod search;
mod search_filters;
mod settings;
mod folder_view;
mod frecency;
mod gif_preview;
mod install_hint;
mod history;
mod listing;
mod location;
mod mountable;
mod oplog;
mod palette;
mod pathbar;
mod photo_info;
mod preview;
mod shelf;
mod shortcuts;
mod sidebar;
mod svg_preview;
mod system_thumbnailer;
mod system_keys;
mod sysinfo;
mod tab;
mod tags;
mod tags_dialog;
mod tags_manage;
mod terminal;
mod thumbnails;
mod transition;
mod trash;
mod undo;
mod update_check;
mod update_env;
mod update_install;
mod util;
mod window;
mod zoom;

use gtk::prelude::*;
use gtk::{gio, glib};

const APP_ID: &str = "org.colunas.Colunas";

fn main() -> glib::ExitCode {
    // `colunas --version`: usado pela atualização automática para conferir
    // que a versão nova abre neste sistema. Sai antes do GTK.
    // `colunas --install-kind`: o tipo gravado na compilação (deb, rpm, arch,
    // tarball ou source), para conferir os pacotes de um Release.
    match std::env::args_os().nth(1).as_deref().and_then(|a| a.to_str()) {
        Some("--version") => {
            println!("Colunas {}", env!("CARGO_PKG_VERSION"));
            return glib::ExitCode::SUCCESS;
        }
        Some("--install-kind") => {
            println!("{}", update_env::BUILD_KIND.unwrap_or("source"));
            return glib::ExitCode::SUCCESS;
        }
        _ => {}
    }
    // Processo filho que só desenha um SVG (ver svg_preview): sai antes de
    // qualquer coisa do GTK.
    if let Some(code) = svg_preview::child_main_if_requested() {
        std::process::exit(code);
    }
    // Processo filho que só lê o conteúdo de um arquivo comprimido (ver
    // archive_browse).
    if let Some(code) = archive_browse::child_main_if_requested() {
        std::process::exit(code);
    }
    // Processo filho que só lê um repositório Git (ver git).
    if let Some(code) = git::child_main_if_requested() {
        std::process::exit(code);
    }
    // Idioma escolhido (antes do GTK, para os textos dele seguirem a escolha).
    i18n::init();
    let app = gtk::Application::new(Some(APP_ID), gio::ApplicationFlags::HANDLES_OPEN);

    app.connect_startup(|app| {
        keymap::init(app);
        // Depois de mover, renomear ou apagar algo, a Prateleira confere
        // se os itens dela ainda estão no lugar.
        undo::connect_changed(shelf::prune_missing);
        // Trocou o idioma: as janelas se refazem com os textos novos.
        let app = app.clone();
        i18n::connect_changed(move || window::rebuild_all(&app));
    });

    // Abrir pelo menu, conforme Editar → Ao iniciar, abrir. Com "Última
    // sessão", na primeira vez reabre as janelas e abas da última vez; depois
    // (ex.: clicar de novo no menu), abre uma janela nova na pasta pessoal.
    // Com "Pasta pessoal" ou "Outra pasta", toda janela nova abre nela.
    let first = std::cell::Cell::new(true);
    app.connect_activate(move |app| {
        if first.replace(false)
            && settings::load_startup().0 == settings::Startup::Session
            && window::restore_session(app)
        {
            return;
        }
        window::build(app, Some(window::startup_folder())).present();
    });

    // Abrir com uma pasta: `colunas ~/Documentos`
    app.connect_open(|app, files, _hint| {
        for file in files {
            window::build(app, Some(file.clone())).present();
        }
    });

    app.run()
}
