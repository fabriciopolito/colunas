//! Janela principal: barra de ferramentas, barra lateral e as abas.
//! Aqui ficam as ações da janela ("win.copy", "win.paste"...) e os atalhos.
//!
//! Usa a barra de título tradicional e uma barra de ferramentas
//! "primary-toolbar", como o Nemo e as XApps.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::file_ops::{self, TransferKind};
use crate::location::{self, Op};
use crate::palette::Palette;
use crate::shelf::{self, ShelfPanel};
use crate::properties;
use crate::quicklook::QuickLook;
use crate::settings::{self, Settings};
use crate::sidebar::Sidebar;
use crate::tab::{Tab, ViewMode};
use crate::trash;
use crate::undo;
use crate::util;

pub struct ColunasWindow {
    window: gtk::ApplicationWindow,
    notebook: gtk::Notebook,
    paned: gtk::Paned,
    sidebar: Rc<Sidebar>,
    shelf: Rc<ShelfPanel>,
    /// Painel "Projeto Git", ao lado da Prateleira.
    git_panel: Rc<crate::git_panel::GitPanel>,
    /// Terminal embutido, embaixo ou à direita das abas (F4).
    terminal: Rc<crate::terminal::TerminalPanel>,
    palette: Rc<Palette>,
    search_entry: gtk::SearchEntry,
    /// Evita laço ao atualizar o campo de busca por código.
    syncing_search: Cell<bool>,
    quicklook: Rc<QuickLook>,
    settings: RefCell<Settings>,
    tabs: RefCell<Vec<Rc<Tab>>>,
    show_hidden: Cell<bool>,
    column_width: Cell<i32>,
    back_action: gio::SimpleAction,
    forward_action: gio::SimpleAction,
    view_mode_action: gio::SimpleAction,
    /// Ações que dependem do tipo do item/pasta (ver `location`), com a operação de cada uma.
    gated: RefCell<Vec<(String, Op)>>,
    me: Weak<ColunasWindow>,
}

thread_local! {
    /// Janelas abertas (para salvar a sessão ao fechar).
    static WINDOWS: RefCell<Vec<Weak<ColunasWindow>>> = const { RefCell::new(Vec::new()) };
    static SESSION_SAVE_PENDING: Cell<bool> = const { Cell::new(false) };
    /// Seção de cada janela, em Editar → Ao iniciar, abrir, que mostra a
    /// pasta escolhida (refeita quando a escolha muda).
    static STARTUP_INFO: RefCell<Vec<glib::WeakRef<gio::Menu>>> = const { RefCell::new(Vec::new()) };
}

/// Pasta das janelas abertas pelo ícone do programa: a escolhida em
/// "Ao iniciar, abrir", se ainda for uma pasta local que existe; senão,
/// a pasta pessoal.
pub fn startup_folder() -> gio::File {
    let (mode, folder) = settings::load_startup();
    if mode == settings::Startup::Folder {
        if let Some(file) = folder.map(|uri| gio::File::for_uri(&uri)) {
            let kind = file.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE);
            if file.is_native() && kind == gio::FileType::Directory {
                return file;
            }
        }
    }
    gio::File::for_path(glib::home_dir())
}

/// Mostra a pasta escolhida abaixo das opções (só no modo "Outra pasta");
/// clicar nela abre a pasta.
fn fill_startup_info(info: &gio::Menu) {
    info.remove_all();
    let (mode, folder) = settings::load_startup();
    let Some(uri) = folder.filter(|_| mode == settings::Startup::Folder) else { return };
    // "_" no rótulo do menu vira atalho de teclado: dobrado, aparece como está.
    let label = gio::File::for_uri(&uri).parse_name().replace('_', "__");
    let item = gio::MenuItem::new(Some(&label), None);
    item.set_action_and_target_value(Some("win.go-to-uri"), Some(&uri.to_variant()));
    info.append_item(&item);
}

/// Grava a escolha e atualiza o menu de todas as janelas.
fn set_startup(mode: settings::Startup, folder: Option<&str>) {
    settings::save_startup(mode, folder);
    WINDOWS.with(|list| {
        for w in list.borrow().iter().filter_map(|w| w.upgrade()) {
            if let Some(action) = w.window.lookup_action("startup").and_downcast::<gio::SimpleAction>() {
                action.set_state(&mode.id().to_variant());
            }
        }
    });
    STARTUP_INFO.with(|list| {
        list.borrow_mut().retain(|m| m.upgrade().is_some());
        for menu in list.borrow().iter().filter_map(|m| m.upgrade()) {
            fill_startup_info(&menu);
        }
    });
}

/// Salva a sessão um segundo depois da última mudança (assim ela sobrevive
/// mesmo se o programa for encerrado à força).
fn schedule_session_save() {
    if SESSION_SAVE_PENDING.with(|p| p.replace(true)) {
        return;
    }
    glib::timeout_add_local_once(std::time::Duration::from_secs(1), || {
        SESSION_SAVE_PENDING.with(|p| p.set(false));
        let windows: Vec<settings::SavedWindow> = WINDOWS.with(|w| {
            w.borrow()
                .iter()
                .filter_map(|x| x.upgrade())
                .map(|x| x.snapshot())
                .filter(|s| !s.tabs.is_empty())
                .collect()
        });
        if !windows.is_empty() {
            settings::save_session(&windows);
        }
    });
}

/// Reabre as janelas e abas da última vez. Retorna `false` se não havia
/// nada salvo.
pub fn restore_session(app: &gtk::Application) -> bool {
    let mut opened = false;
    for saved in settings::load_session() {
        let tabs: Vec<(gio::File, Option<ViewMode>)> = saved
            .tabs
            .iter()
            .map(|(uri, mode)| (gio::File::for_uri(uri), ViewMode::from_id(mode)))
            // Só reabre locais que ainda existem (pendrive removido, etc.).
            .filter(|(f, _)| trash::is_trash(f) || (f.is_native() && f.query_exists(gio::Cancellable::NONE)))
            .collect();
        if tabs.is_empty() {
            continue;
        }
        let active = saved.active.min(tabs.len() - 1);
        build_with_tabs(app, tabs, active).present();
        opened = true;
    }
    opened
}

/// Refaz as janelas depois da troca de idioma: cada janela é trocada por
/// uma nova, com as mesmas abas, já com os textos no idioma novo.
pub fn rebuild_all(app: &gtk::Application) {
    let old: Vec<Rc<ColunasWindow>> = WINDOWS.with(|w| w.borrow().iter().filter_map(|x| x.upgrade()).collect());
    let focused = old.iter().position(|w| w.window.is_active());
    let mut new_windows = Vec::new();
    for w in &old {
        w.save_settings();
        let saved = w.snapshot();
        let tabs: Vec<(gio::File, Option<ViewMode>)> = saved
            .tabs
            .iter()
            .map(|(uri, mode)| (gio::File::for_uri(uri), ViewMode::from_id(mode)))
            .collect();
        let new = if tabs.is_empty() {
            build(app, None)
        } else {
            let active = saved.active.min(tabs.len() - 1);
            build_with_tabs(app, tabs, active)
        };
        new_windows.push(new);
    }
    for w in &old {
        w.quicklook.close();
        WINDOWS.with(|l| l.borrow_mut().retain(|x| x.upgrade().map(|x| x.window != w.window).unwrap_or(false)));
        unsafe { w.window.destroy() };
    }
    for (i, w) in new_windows.iter().enumerate() {
        if Some(i) != focused {
            w.present();
        }
    }
    if let Some(w) = focused.and_then(|i| new_windows.get(i)) {
        w.present();
    }
    crate::jobs::relabel();
    crate::history::relabel();
    schedule_session_save();
}

/// O que impede fechar o Colunas agora para reiniciar: operações em
/// andamento, textos por salvar e programas no terminal embutido.
pub fn restart_blockers() -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for title in crate::jobs::pending_titles() {
        list.push(tr!("Operação em andamento: {}", title));
    }
    for name in crate::editor_window::unsaved_names() {
        list.push(tr!("Alterações não salvas em “{}”", name));
    }
    let windows: Vec<Rc<ColunasWindow>> = WINDOWS.with(|w| w.borrow().iter().filter_map(|x| x.upgrade()).collect());
    for w in &windows {
        for program in w.terminal.running_programs() {
            list.push(if program.is_empty() {
                tr!("Um programa rodando no terminal").to_string()
            } else {
                tr!("“{}” rodando no terminal", program)
            });
        }
    }
    list
}

/// Fecha todas as janelas (guardando a sessão com todas elas, como estão) e
/// abre `exe` de novo assim que este processo terminar. Chamar só depois de
/// `restart_blockers` vir vazio.
pub fn restart(app: &gtk::Application, exe: &std::path::Path) -> std::io::Result<()> {
    let windows: Vec<Rc<ColunasWindow>> = WINDOWS.with(|w| w.borrow().iter().filter_map(|x| x.upgrade()).collect());
    for w in &windows {
        w.save_settings();
    }
    let saved: Vec<settings::SavedWindow> = windows.iter().map(|w| w.snapshot()).filter(|s| !s.tabs.is_empty()).collect();
    if !saved.is_empty() {
        settings::save_session(&saved);
    }
    crate::update_install::spawn_relaunch(exe)?;
    for w in &windows {
        w.quicklook.close();
    }
    WINDOWS.with(|w| w.borrow_mut().clear());
    for window in app.windows() {
        unsafe { window.destroy() };
    }
    app.quit();
    Ok(())
}

pub fn build(app: &gtk::Application, initial: Option<gio::File>) -> gtk::ApplicationWindow {
    let (start, select) = match initial {
        Some(file) => start_location(file),
        None => (gio::File::for_path(glib::home_dir()), None),
    };
    build_window(app, vec![(start, None)], 0, select)
}

/// Onde abrir um caminho vindo de fora (ex.: "Mostrar na pasta" do
/// navegador, `colunas ~/Downloads/x.pdf`): um arquivo abre a pasta dele
/// com ele selecionado; pasta, caminho que não existe ou tipos especiais
/// do GIO (ex.: compartilhamentos em network://) ficam como estão.
fn start_location(file: gio::File) -> (gio::File, Option<String>) {
    let kind = file.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE);
    if matches!(kind, gio::FileType::Regular | gio::FileType::SymbolicLink | gio::FileType::Special) {
        if let Some(parent) = file.parent() {
            return (parent, Some(util::file_name(&file)));
        }
    }
    (file, None)
}

pub fn build_with_tabs(
    app: &gtk::Application,
    tabs: Vec<(gio::File, Option<ViewMode>)>,
    active: usize,
) -> gtk::ApplicationWindow {
    build_window(app, tabs, active, None)
}

/// `select`: item a selecionar ao abrir a primeira aba.
fn build_window(
    app: &gtk::Application,
    tabs: Vec<(gio::File, Option<ViewMode>)>,
    active: usize,
    mut select: Option<String>,
) -> gtk::ApplicationWindow {
    let prefs = settings::load();
    let window = gtk::ApplicationWindow::new(app);
    window.set_title("Colunas");
    window.set_icon_name(Some("system-file-manager"));
    window.set_default_size(prefs.width, prefs.height);
    if prefs.maximized {
        window.maximize();
    }

    let sidebar = Sidebar::new();
    let notebook = gtk::Notebook::new();
    notebook.set_show_border(false);
    notebook.set_show_tabs(false);
    notebook.set_scrollable(true);

    // Terminal embutido (F4): divide o espaço das abas com elas.
    let terminal = crate::terminal::TerminalPanel::new(
        &notebook,
        crate::terminal::Side::from_id(&prefs.terminal_side),
        prefs.terminal_height,
        prefs.terminal_width,
    );

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.pack1(&sidebar.widget, false, false);
    paned.pack2(&terminal.paned, true, false);
    paned.set_position(prefs.sidebar_width);

    // Prateleira à direita (Ctrl+Alt+B).
    let shelf_panel = ShelfPanel::new();
    // Painel do projeto Git, também à direita (Exibir › Painel do projeto Git).
    let git_panel = crate::git_panel::GitPanel::new();
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    body.pack_start(&paned, true, true, 0);
    body.pack_start(&git_panel.widget, false, false, 0);
    body.pack_start(&shelf_panel.widget, false, false, 0);

    let (toolbar, search_entry, undo_section, menubar) = build_toolbar();
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.pack_start(&toolbar, false, false, 0);
    outer.pack_start(&body, true, true, 0);
    window.add(&outer);
    // Paleta de comandos (Ctrl+P), saindo do alto do conteúdo.
    let palette = Palette::new(&window, &notebook);

    let back_action = gio::SimpleAction::new("back", None);
    let forward_action = gio::SimpleAction::new("forward", None);
    let view_mode_action = gio::SimpleAction::new_stateful(
        "view-mode",
        Some(glib::VariantTy::STRING),
        &prefs.view_mode.to_variant(),
    );
    let quicklook = QuickLook::new(&window);

    let this = Rc::new_cyclic(|me| ColunasWindow {
        window: window.clone(),
        notebook,
        paned,
        sidebar: sidebar.clone(),
        shelf: shelf_panel,
        git_panel,
        terminal,
        palette,
        search_entry,
        syncing_search: Cell::new(false),
        quicklook,
        settings: RefCell::new(prefs.clone()),
        tabs: RefCell::new(Vec::new()),
        show_hidden: Cell::new(prefs.show_hidden),
        column_width: Cell::new(prefs.column_width),
        back_action,
        forward_action,
        view_mode_action,
        gated: RefCell::new(Vec::new()),
        me: me.clone(),
    });

    this.setup_actions();
    this.setup_shelf();

    // Barra lateral: abre o local na aba atual, começando as colunas nele.
    let weak = this.me.clone();
    sidebar.connect_open(move |file| {
        if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
            tab.navigate_to(file, None, true, true);
            tab.focus();
        }
    });

    // Etiqueta na barra lateral: mostra os itens que a têm.
    let weak = this.me.clone();
    sidebar.connect_tag(move |name| {
        if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
            tab.show_tag(&name);
            tab.focus();
        }
    });

    let weak = this.me.clone();
    this.notebook.connect_switch_page(move |_, _, _| {
        if let Some(this) = weak.upgrade() {
            // O Notebook troca de página logo depois deste sinal.
            let weak = this.me.clone();
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.sync_toolbar();
                    this.sync_shelf_footer();
                    this.sync_git_panel();
                }
            });
        }
    });

    this.setup_search();
    this.setup_window_events();

    // Disco, pendrive ou servidor desconectado: abas que estavam nele voltam
    // para a pasta pessoal.
    let weak = this.me.clone();
    gio::VolumeMonitor::get().connect_mount_removed(move |_, mount| {
        let Some(this) = weak.upgrade() else { return };
        let root = mount.root();
        for tab in this.tabs.borrow().iter() {
            if let Some(dir) = tab.current() {
                if dir.equal(&root) || dir.has_prefix(&root) {
                    tab.navigate_to(gio::File::for_path(glib::home_dir()), None, false, true);
                }
            }
        }
    });
    this.setup_undo(undo_section);
    this.setup_menubar(&menubar);

    window.show_all();
    this.sidebar.widget.set_visible(prefs.show_sidebar);
    this.shelf.widget.set_reveal_child(prefs.show_shelf);
    crate::audio::set_autoplay(prefs.autoplay);
    crate::item_view::set_menu_icons(prefs.menu_icons);
    let default_mode = ViewMode::from_id(&prefs.view_mode).unwrap_or(ViewMode::Columns);
    for (location, mode) in tabs {
        this.new_tab(location, mode.unwrap_or(default_mode), select.take());
    }
    this.notebook.set_current_page(Some(active as u32));
    if let Some(tab) = this.current_tab() {
        tab.focus();
    }
    WINDOWS.with(|w| w.borrow_mut().push(this.me.clone()));

    // Mantém o estado da janela vivo enquanto ela existir.
    let keep = (this.clone(), sidebar);
    window.connect_destroy(move |_| {
        let _ = &keep;
    });
    window
}

/// Barra de ferramentas: [◀][▶] Arquivo Editar Exibir… ........ [Ícones|Lista|Colunas] [Buscar]
/// Largura do campo Buscar (em caracteres): normal e quando está em uso.
const SEARCH_NARROW: i32 = 22;
const SEARCH_WIDE: i32 = 40;

/// Muda a largura do campo aos poucos (≈ 150 ms), se as animações do
/// sistema estiverem ligadas; senão, de uma vez.
fn animate_width(entry: &gtk::SearchEntry, target: i32) {
    let animations = gtk::Settings::default().map(|s| s.is_gtk_enable_animations()).unwrap_or(true);
    if !animations {
        entry.set_width_chars(target);
        return;
    }
    // Só a animação mais recente deste campo continua (entrar e sair rápido
    // do campo não deixa duas brigando pela largura).
    const KEY: &str = "colunas-largura-animacao";
    let generation = unsafe { entry.data::<u64>(KEY).map(|p| *p.as_ptr()).unwrap_or(0) } + 1;
    unsafe { entry.set_data(KEY, generation) };
    let entry = entry.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(12), move || {
        if unsafe { entry.data::<u64>(KEY).map(|p| *p.as_ptr()) } != Some(generation) {
            return glib::ControlFlow::Break;
        }
        let now = entry.width_chars();
        if now == target {
            return glib::ControlFlow::Break;
        }
        let step = (target - now).signum() * ((target - now).abs().min(2));
        entry.set_width_chars(now + step);
        glib::ControlFlow::Continue
    });
}

fn build_toolbar() -> (gtk::Toolbar, gtk::SearchEntry, gio::Menu, gtk::MenuBar) {
    let toolbar = gtk::Toolbar::new();
    toolbar.style_context().add_class("primary-toolbar");
    toolbar.set_icon_size(gtk::IconSize::SmallToolbar);

    // Voltar / Avançar
    let nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    nav.style_context().add_class("linked");
    for (action, icon, tip) in [
        ("win.back", "go-previous-symbolic", tr!("Voltar")),
        ("win.forward", "go-next-symbolic", tr!("Avançar")),
    ] {
        let button = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::SmallToolbar);
        button.set_action_name(Some(action));
        crate::keymap::bind_tooltip(&button, tip, action);
        nav.pack_start(&button, false, false, 0);
    }
    let item = gtk::ToolItem::new();
    item.add(&nav);
    toolbar.insert(&item, -1);

    // Barra de menus, ao lado de Voltar/Avançar.
    let (menubar_model, undo_section) = build_menubar_model();
    install_menubar_css();
    let menubar = gtk::MenuBar::from_model(&menubar_model);
    menubar.style_context().add_class("colunas-menubar");
    menubar.set_valign(gtk::Align::Center);
    menubar.set_margin_start(6);
    let item = gtk::ToolItem::new();
    item.add(&menubar);
    toolbar.insert(&item, -1);

    let spacer = gtk::SeparatorToolItem::new();
    spacer.set_draw(false);
    ToolItemExt::set_expand(&spacer, true);
    toolbar.insert(&spacer, -1);

    // Indicador de operações em andamento (só aparece quando há alguma).
    toolbar.insert(&crate::jobs::indicator(), -1);

    // Seletor de visualização. O ícone de colunas não existe em todos os
    // temas, então damos alternativas: o GTK usa a primeira que encontrar.
    let views = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    views.style_context().add_class("linked");
    let options: [(ViewMode, &[&str], &'static str, &'static str); 4] = [
        (ViewMode::Icons, &["view-grid-symbolic"], tr!("Ícones"), "win.view-mode::icons"),
        (ViewMode::List, &["view-list-symbolic"], tr!("Lista"), "win.view-mode::list"),
        (
            ViewMode::Columns,
            &["view-column-symbolic", "xsi-view-column-symbolic", "view-dual-symbolic"],
            trc!("modo-de-exibicao", "Colunas"),
            "win.view-mode::columns",
        ),
        (
            ViewMode::Gallery,
            &["view-paged-symbolic", "xsi-view-paged-symbolic", "image-x-generic-symbolic"],
            tr!("Galeria"),
            "win.view-mode::gallery",
        ),
    ];
    for (mode, icon_names, tip, accel_action) in options {
        let button = gtk::ToggleButton::new();
        let icon = gio::ThemedIcon::from_names(icon_names);
        button.set_image(Some(&gtk::Image::from_gicon(&icon, gtk::IconSize::SmallToolbar)));
        button.set_action_name(Some("win.view-mode"));
        button.set_action_target_value(Some(&mode.id().to_variant()));
        crate::keymap::bind_tooltip(&button, tip, accel_action);
        views.pack_start(&button, false, false, 0);
    }
    let item = gtk::ToolItem::new();
    item.add(&views);
    toolbar.insert(&item, -1);

    // Campo de busca (Ctrl+F)
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some(tr!("Buscar")));
    search_entry.set_width_chars(SEARCH_NARROW);
    crate::keymap::bind_tooltip(&search_entry, tr!("Buscar nesta pasta e nas subpastas"), "win.find");
    search_entry.set_margin_start(6);
    let item = gtk::ToolItem::new();
    item.add(&search_entry);
    toolbar.insert(&item, -1);

    (toolbar, search_entry, undo_section, menubar)
}

/// Seção de menu com os itens dados: (rótulo, ação, atalho só para mostrar).
/// Os atalhos da janela aparecem sozinhos (o GTK acompanha as mudanças). As
/// teclas tratadas dentro das listas (Ctrl+C, Delete...) não são atalhos do
/// GTK: o texto delas vem de `keymap` e é refeito quando o usuário as muda.
/// `Some("")` esconde o atalho.
fn menu_section(items: &[(&'static str, &'static str, Option<&str>)]) -> gio::Menu {
    let section = gio::Menu::new();
    for (index, (label, action, accel)) in items.iter().enumerate() {
        let list_key = accel.is_none()
            && crate::keymap::by_action(action).is_some_and(|e| e.scope == crate::keymap::Scope::List);
        let item = gio::MenuItem::new(Some(label), Some(action));
        if list_key {
            set_list_accel(&item, action);
            let weak = section.downgrade();
            let (label, action, index) = (*label, *action, index as i32);
            crate::keymap::watch(move || {
                let Some(section) = weak.upgrade() else { return false };
                let item = gio::MenuItem::new(Some(label), Some(action));
                set_list_accel(&item, action);
                section.remove(index);
                section.insert_item(index, &item);
                true
            });
        } else if let Some(accel) = accel {
            item.set_attribute_value("accel", Some(&accel.to_variant()));
        }
        section.append_item(&item);
    }
    section
}

fn set_list_accel(item: &gio::MenuItem, action: &str) {
    item.set_attribute_value("accel", Some(&crate::keymap::menu_accel(action).to_variant()));
}

/// Barra de menus em texto (Arquivo, Editar, Exibir...), como a do Nemo.
/// Devolve o modelo e a seção de Desfazer/Refazer, cujos rótulos mudam
/// ("Desfazer Renomear"...).
fn build_menubar_model() -> (gio::Menu, gio::Menu) {
    let bar = gio::Menu::new();

    // Arquivo
    let file_menu = gio::Menu::new();
    file_menu.append_section(None, &menu_section(&[
        (tr!("Nova janela"), "win.new-window", None),
        (tr!("Nova aba"), "win.new-tab", None),
    ]));
    file_menu.append_section(None, &menu_section(&[
        (tr!("Nova pasta"), "win.new-folder", None),
        (tr!("Novo arquivo"), "win.new-file", None),
        (tr!("Nova pasta com seleção"), "win.new-folder-with-selection", None),
    ]));
    file_menu.append_section(None, &menu_section(&[
        (tr!("Abrir"), "win.open", None),
        (tr!("Abrir no terminal"), "win.open-terminal", None),
        (tr!("Conectar a servidor…"), "win.connect-server", None),
    ]));
    file_menu.append_section(None, &menu_section(&[
        (tr!("Propriedades"), "win.properties", None),
    ]));
    file_menu.append_section(None, &menu_section(&[
        (tr!("Esvaziar Lixeira…"), "win.empty-trash", None),
    ]));
    file_menu.append_section(None, &menu_section(&[
        (tr!("Fechar aba"), "win.close-tab", None),
    ]));
    bar.append_submenu(Some(tr!("_Arquivo")), &file_menu);

    // Editar
    let edit_menu = gio::Menu::new();
    let undo_section = gio::Menu::new();
    edit_menu.append_section(None, &undo_section);
    edit_menu.append_section(None, &menu_section(&[
        (tr!("Recortar"), "win.cut", None),
        (tr!("Copiar"), "win.copy", None),
        (tr!("Colar"), "win.paste", None),
    ]));
    edit_menu.append_section(None, &menu_section(&[
        (tr!("Duplicar"), "win.duplicate", None),
        (tr!("Renomear…"), "win.rename", None),
        (tr!("Copiar caminho"), "win.copy-path", None),
    ]));
    edit_menu.append_section(None, &menu_section(&[
        (tr!("Mover para a lixeira"), "win.trash", None),
        (tr!("Excluir permanentemente…"), "win.delete", None),
    ]));
    let tags_menu = menu_section(&[
        (tr!("Etiquetas…"), "win.edit-tags", None),
        (tr!("Tirar todas as etiquetas"), "win.clear-tags", None),
    ]);
    tags_menu.append_section(None, &menu_section(&[
        (tr!("Gerenciar etiquetas…"), "win.manage-tags", None),
    ]));
    let section = menu_section(&[(tr!("Adicionar à Prateleira"), "win.add-to-shelf", None)]);
    section.append_submenu(Some(tr!("Etiquetas")), &tags_menu);
    edit_menu.append_section(None, &section);
    // Idioma da interface (os nomes dos idiomas não se traduzem).
    let language_menu = gio::Menu::new();
    for lang in crate::i18n::Lang::ALL {
        language_menu.append(Some(lang.native_name()), Some(&format!("win.language::{}", lang.code())));
    }
    let section = gio::Menu::new();
    section.append_submenu(Some(tr!("Idioma")), &language_menu);
    // O que abrir ao iniciar o programa.
    let startup_menu = gio::Menu::new();
    let choices = gio::Menu::new();
    for (label, mode) in [
        (tr!("Última sessão"), settings::Startup::Session),
        (tr!("Pasta pessoal"), settings::Startup::Home),
        (tr!("Outra pasta…"), settings::Startup::Folder),
    ] {
        choices.append(Some(label), Some(&format!("win.startup::{}", mode.id())));
    }
    startup_menu.append_section(None, &choices);
    let info = gio::Menu::new();
    fill_startup_info(&info);
    STARTUP_INFO.with(|list| list.borrow_mut().push(info.downgrade()));
    startup_menu.append_section(None, &info);
    section.append_submenu(Some(tr!("Ao iniciar, abrir")), &startup_menu);
    edit_menu.append_section(None, &section);
    bar.append_submenu(Some(tr!("_Editar")), &edit_menu);

    // Exibir
    let view_menu = gio::Menu::new();
    let view_section = gio::Menu::new();
    view_section.append(Some(tr!("Como ícones")), Some("win.view-mode::icons"));
    view_section.append(Some(tr!("Como lista")), Some("win.view-mode::list"));
    view_section.append(Some(tr!("Como colunas")), Some("win.view-mode::columns"));
    view_section.append(Some(tr!("Como galeria")), Some("win.view-mode::gallery"));
    view_menu.append_section(None, &view_section);
    // Zoom do modo mostrado (os atalhos aparecem sozinhos ao lado).
    let zoom_section = gio::Menu::new();
    zoom_section.append(Some(tr!("Aumentar zoom")), Some("win.zoom-in"));
    zoom_section.append(Some(tr!("Reduzir zoom")), Some("win.zoom-out"));
    zoom_section.append(Some(tr!("Tamanho normal")), Some("win.zoom-reset"));
    view_menu.append_section(None, &zoom_section);
    let panels = gio::Menu::new();
    panels.append(Some(tr!("Barra lateral")), Some("win.show-sidebar"));
    panels.append(Some(tr!("Barra de caminho")), Some("win.show-pathbar"));
    panels.append(Some(tr!("Barra de status")), Some("win.show-statusbar"));
    panels.append(Some(tr!("Painel de pré-visualização")), Some("win.show-preview"));
    panels.append(Some(tr!("Prateleira")), Some("win.show-shelf"));
    panels.append(Some(tr!("Painel do projeto Git")), Some("win.show-git-panel"));
    panels.append(Some(tr!("Terminal")), Some("win.terminal"));
    panels.append(Some(tr!("Tocar músicas ao selecionar")), Some("win.autoplay"));
    view_menu.append_section(None, &panels);
    let options_section = gio::Menu::new();
    options_section.append_submenu(Some(tr!("Ordenar por")), &crate::item_view::sort_submenu());
    options_section.append(Some(tr!("Arquivos ocultos")), Some("win.show-hidden"));
    options_section.append(Some(tr!("Calcular tamanho das pastas")), Some("win.folder-sizes"));
    options_section.append(Some(tr!("Ícones no menu de contexto")), Some("win.menu-icons"));
    view_menu.append_section(None, &options_section);
    bar.append_submenu(Some(tr!("E_xibir")), &view_menu);

    // Ir
    let go_menu = gio::Menu::new();
    go_menu.append_section(None, &menu_section(&[
        (tr!("Voltar"), "win.back", None),
        (tr!("Avançar"), "win.forward", None),
    ]));
    let places = menu_section(&[
        (tr!("Pasta pessoal"), "win.go-home", None),
        (tr!("Documentos"), "win.go-documents", None),
        (tr!("Downloads"), "win.go-downloads", None),
        (tr!("Área de trabalho"), "win.go-desktop", None),
    ]);
    // Computador (computer:///) antes da Pasta pessoal, com o mesmo nome da
    // barra lateral: a mesma ação de Recentes e Lixeira (go-to-uri).
    let computer = gio::MenuItem::new(Some(tr!("Computador")), None);
    computer.set_action_and_target_value(Some("win.go-to-uri"), Some(&"computer:///".to_variant()));
    places.prepend_item(&computer);
    go_menu.append_section(None, &places);
    let section = gio::Menu::new();
    for (label, uri) in [(tr!("Recentes"), "recent:///"), (tr!("Lixeira"), "trash:///")] {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.go-to-uri"), Some(&uri.to_variant()));
        section.append_item(&item);
    }
    go_menu.append_section(None, &section);
    go_menu.append_section(None, &menu_section(&[
        (tr!("Ir para pasta…"), "win.go-to-folder", None),
        (tr!("Buscar"), "win.find", None),
        (tr!("Paleta de comandos…"), "win.palette", None),
    ]));
    bar.append_submenu(Some(tr!("_Ir")), &go_menu);

    // Ferramentas
    let tools_menu = gio::Menu::new();
    tools_menu.append_section(None, &menu_section(&[
        (tr!("Comparar pastas…"), "win.compare-folders", None),
        (tr!("Comparar arquivos…"), "win.compare-files", None),
        (tr!("Achar arquivos duplicados…"), "win.find-duplicates", None),
    ]));
    tools_menu.append_section(None, &menu_section(&[
        (tr!("Operações de arquivo"), "win.show-operations", None),
        (tr!("Histórico de operações"), "win.show-history", None),
    ]));
    bar.append_submenu(Some(tr!("_Ferramentas")), &tools_menu);

    // Ajuda
    // Atalho vazio: não mostra "Ctrl+?" ao lado (o atalho continua valendo).
    let help_menu = menu_section(&[(tr!("Atalhos de teclado"), "win.shortcuts", Some(""))]);
    help_menu.append_section(None, &menu_section(&[
        (tr!("Verificar por atualizações…"), "win.check-updates", None),
        (tr!("Sobre o Colunas"), "win.about", None),
    ]));
    bar.append_submenu(Some(tr!("Aj_uda")), &help_menu);

    (bar, undo_section)
}

/// Deixa a barra de menus sem fundo nem borda, para ela se misturar à barra
/// de ferramentas, e põe uma linha embaixo da barra de ferramentas: temas como
/// Adwaita e Yaru não desenham nenhuma. `currentColor` segue o tema (claro ou
/// escuro), e `border-bottom` substitui a borda do tema em vez de somar.
fn install_menubar_css() {
    thread_local! {
        static CSS_READY: Cell<bool> = const { Cell::new(false) };
    }
    if CSS_READY.with(|r| r.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(
        b"menubar.colunas-menubar { background: none; border: none; box-shadow: none; padding: 0; }\n\
          toolbar.primary-toolbar { border-bottom: 1px solid alpha(currentColor, 0.12); }",
    );
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(&screen, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

impl ColunasWindow {
    /// Exibir → Terminal (F4). O estado do item no menu segue o painel; o
    /// painel não reabre sozinho na próxima sessão (nenhum shell é iniciado
    /// sem pedido).
    fn setup_terminal(&self) {
        let action = gio::SimpleAction::new_stateful("terminal", None, &false.to_variant());
        let weak = self.me.clone();
        action.connect_activate(move |_, _| {
            let Some(this) = weak.upgrade() else { return };
            let dir = this
                .current_tab()
                .and_then(|t| t.active_dir())
                .unwrap_or_else(|| gio::File::for_path(glib::home_dir()));
            this.terminal.toggle(&dir, this.parent());
        });
        self.window.add_action(&action);
        self.terminal.connect_visible(move |shown| action.set_state(&shown.to_variant()));
        let weak = self.me.clone();
        self.terminal.connect_leave(move || {
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.focus();
            }
        });
    }

    fn parent(&self) -> Option<gtk::Window> {
        Some(self.window.clone().upcast())
    }

    /// Deixa a linha do rodapé da Prateleira na altura da linha da barra
    /// de caminho da aba atual.
    fn sync_shelf_footer(&self) {
        if let Some(tab) = self.current_tab() {
            self.shelf.set_footer_height(tab.bottom_bars_height());
            self.git_panel.set_footer_height(tab.bottom_bars_height());
        }
    }

    /// O painel do projeto Git mostra o projeto da aba atual.
    fn sync_git_panel(&self) {
        self.git_panel.set_repo(self.current_tab().and_then(|t| t.git_repo()));
    }

    pub fn current_tab(&self) -> Option<Rc<Tab>> {
        let page = self.notebook.current_page()?;
        let widget = self.notebook.nth_page(Some(page))?;
        self.tabs.borrow().iter().find(|t| t.widget == widget).cloned()
    }

    // ------------------------------------------------------------------
    // Abas
    // ------------------------------------------------------------------

    /// `select`: item a selecionar ao abrir a aba.
    fn new_tab(&self, location: gio::File, mode: ViewMode, select: Option<String>) -> Rc<Tab> {
        let tab = Tab::new(mode, self.show_hidden.get(), self.column_width.get());
        {
            let prefs = self.settings.borrow();
            tab.set_show_preview(prefs.show_preview);
            tab.set_bars_visible(prefs.show_pathbar, prefs.show_statusbar);
            tab.set_folder_sizes(prefs.folder_sizes);
            tab.set_folders_first(prefs.folders_first);
        }

        // O rodapé da Prateleira acompanha a altura das barras de baixo.
        let weak = self.me.clone();
        tab.widget.connect_size_allocate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.sync_shelf_footer();
            }
        });

        let weak = self.me.clone();
        tab.connect_state_changed(move || {
            if let Some(this) = weak.upgrade() {
                this.sync_toolbar();
                this.sync_git_panel();
            }
        });
        let weak = self.me.clone();
        tab.columns.connect_width_changed(move |width| {
            if let Some(this) = weak.upgrade() {
                this.column_width.set(width);
                for t in this.tabs.borrow().iter() {
                    t.set_column_width(width);
                }
                this.save_settings();
            }
        });

        let weak = self.me.clone();
        let weak_tab = Rc::downgrade(&tab);
        tab.connect_selection_changed(move || {
            let (Some(this), Some(tab)) = (weak.upgrade(), weak_tab.upgrade()) else { return };
            let is_current = this.current_tab().map(|t| Rc::ptr_eq(&t, &tab)).unwrap_or(false);
            if is_current && this.quicklook.is_open() {
                if let Some(item) = tab.selection().into_iter().next() {
                    this.quicklook.show_item(&item);
                }
            }
        });

        // Orelha da aba: nome da pasta + botão de fechar. Clique do meio fecha.
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_focus_on_click(false);
        crate::keymap::bind_tooltip(&close, tr!("Fechar aba"), "win.close-tab");
        let weak = self.me.clone();
        let weak_tab = Rc::downgrade(&tab);
        close.connect_clicked(move |_| {
            if let (Some(this), Some(tab)) = (weak.upgrade(), weak_tab.upgrade()) {
                this.close_tab(&tab);
            }
        });
        tab.label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        tab.label.set_width_chars(12);
        tab.label.set_max_width_chars(24);
        let label_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        label_box.pack_start(&tab.label, true, true, 0);
        label_box.pack_start(&close, false, false, 0);
        let event_box = gtk::EventBox::new();
        event_box.set_visible_window(false);
        event_box.add(&label_box);
        let weak = self.me.clone();
        let weak_tab = Rc::downgrade(&tab);
        event_box.connect_button_press_event(move |_, event| {
            if event.button() == 2 {
                if let (Some(this), Some(tab)) = (weak.upgrade(), weak_tab.upgrade()) {
                    this.close_tab(&tab);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        event_box.show_all();

        let index = self.notebook.append_page(&tab.widget, Some(&event_box));
        self.notebook.set_tab_reorderable(&tab.widget, true);
        self.tabs.borrow_mut().push(tab.clone());
        self.notebook.set_show_tabs(self.tabs.borrow().len() > 1);
        // Aba nova (terminal, última sessão, "Abrir em nova aba"...): nas
        // colunas, mostra o caminho desde a base, não só a pasta.
        tab.reveal_to(location, select, false);
        self.notebook.set_current_page(Some(index));
        tab.focus();
        tab
    }

    fn close_tab(&self, tab: &Rc<Tab>) {
        if self.tabs.borrow().len() <= 1 {
            self.window.close();
            return;
        }
        if let Some(page) = self.notebook.page_num(&tab.widget) {
            self.notebook.remove_page(Some(page));
        }
        self.tabs.borrow_mut().retain(|t| !Rc::ptr_eq(t, tab));
        self.notebook.set_show_tabs(self.tabs.borrow().len() > 1);
        if let Some(current) = self.current_tab() {
            current.focus();
        }
        self.sync_toolbar();
    }

    /// Atualiza título, Voltar/Avançar e o seletor de visualização com os
    /// dados da aba atual.
    fn sync_toolbar(&self) {
        let Some(tab) = self.current_tab() else { return };
        self.window.set_title(&tab.title());
        if let Some(name) = tab.tag_view() {
            self.sidebar.select_tag(&name);
        } else if let Some(location) = tab.current() {
            self.sidebar.set_location(&location);
        }
        schedule_session_save();
        self.back_action.set_enabled(tab.can_go_back());
        self.forward_action.set_enabled(tab.can_go_forward());
        self.view_mode_action.set_state(&tab.mode().id().to_variant());
        self.sync_zoom_actions();
        // O campo de busca mostra a busca da aba atual.
        let query = tab.search_query();
        // Compara sem espaços nas pontas: assim um espaço recém-digitado
        // ("nota fiscal") não é apagado.
        if self.search_entry.text().trim() != query.trim() {
            self.syncing_search.set(true);
            self.search_entry.set_text(&query);
            self.syncing_search.set(false);
        }
    }

    /// Aumentar/Reduzir zoom e Tamanho normal ficam apagados quando não
    /// mudariam nada: no maior/menor nível, já no normal, ou na Galeria.
    fn sync_zoom_actions(&self) {
        use crate::zoom::Step;
        let kind = self.current_tab().and_then(|t| t.zoom_kind());
        for (name, step) in [("zoom-in", Step::In), ("zoom-out", Step::Out), ("zoom-reset", Step::Reset)] {
            if let Some(action) = self.window.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
                action.set_enabled(kind.is_some_and(|k| crate::zoom::can_step(k, step)));
            }
        }
    }

    // ------------------------------------------------------------------
    // Busca, Quick Look e preferências
    // ------------------------------------------------------------------

    fn setup_search(&self) {
        let weak = self.me.clone();
        self.search_entry.connect_search_changed(move |entry| {
            let Some(this) = weak.upgrade() else { return };
            if this.syncing_search.get() {
                return;
            }
            if let Some(tab) = this.current_tab() {
                tab.search(&entry.text());
            }
        });
        // Entrar no campo (Ctrl+F ou clique): alarga o campo e mostra os
        // filtros da busca. Ao sair dele, volta à largura normal.
        let weak = self.me.clone();
        self.search_entry.connect_focus_in_event(move |entry, _| {
            animate_width(entry, SEARCH_WIDE);
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.show_filters();
            }
            glib::Propagation::Proceed
        });
        self.search_entry.connect_focus_out_event(|entry, _| {
            animate_width(entry, SEARCH_NARROW);
            glib::Propagation::Proceed
        });
        // Botão ✕ da barra de filtros: fecha a busca (como o Esc).
        self.add_action("close-search", |w| {
            w.syncing_search.set(true);
            w.search_entry.set_text("");
            w.syncing_search.set(false);
            if let Some(tab) = w.current_tab() {
                tab.end_search();
                tab.focus();
            }
        });
        // Esc no campo: limpa a busca e volta para a pasta.
        let weak = self.me.clone();
        self.search_entry.connect_stop_search(move |entry| {
            entry.set_text("");
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.end_search();
                tab.focus();
            }
        });
        // Enter ou seta ↓ no campo: vai para os resultados.
        let weak = self.me.clone();
        self.search_entry.connect_key_press_event(move |_, event| {
            use gtk::gdk::keys::constants as key;
            let k = event.keyval();
            if k == key::Down || k == key::Return || k == key::KP_Enter {
                if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                    if tab.is_searching() {
                        tab.focus();
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });
    }

    fn toggle_quicklook(&self) {
        if self.quicklook.is_open() {
            self.quicklook.close();
            return;
        }
        let Some(tab) = self.current_tab() else { return };
        if let Some(item) = tab.selection().into_iter().next() {
            self.quicklook.show_item(&item);
        }
    }

    fn setup_window_events(&self) {
        // Com o foco no terminal embutido, as teclas são dele: Ctrl+Z,
        // Ctrl+D, Ctrl+W... não podem virar Desfazer, Duplicar, Fechar aba.
        // (Este sinal roda antes dos atalhos da janela.)
        let weak = self.me.clone();
        self.window.connect_key_press_event(move |win, event| {
            weak.upgrade()
                .and_then(|this| this.terminal.handle_key(win.upcast_ref(), event))
                .unwrap_or(glib::Propagation::Proceed)
        });

        // Esc fecha o Quick Look (o teclado fica na janela principal).
        let weak = self.me.clone();
        self.window.connect_key_press_event(move |_, event| {
            if event.keyval() == gtk::gdk::keys::constants::Escape {
                if let Some(this) = weak.upgrade() {
                    if this.quicklook.is_open() {
                        this.quicklook.close();
                        return glib::Propagation::Stop;
                    }
                }
            }
            glib::Propagation::Proceed
        });

        // Ao voltar para a janela, a Prateleira confere se os itens dela
        // ainda existem (podem ter sido movidos por outro programa).
        self.window.connect_focus_in_event(|_, _| {
            shelf::prune_missing();
            glib::Propagation::Proceed
        });

        // Guarda tamanho e preferências ao fechar.
        let weak = self.me.clone();
        self.window.connect_delete_event(move |win, _| {
            // Última janela com operações em andamento: fechar o app as
            // interromperia no meio. Pergunta antes.
            // Conta só as janelas do gerenciador (não as de edição).
            let last = win
                .application()
                .map(|a| a.windows().iter().filter(|w| w.is::<gtk::ApplicationWindow>()).count() <= 1)
                .unwrap_or(true);
            if last && !crate::jobs::closing_in_background() {
                let pending = crate::jobs::pending_titles();
                if !pending.is_empty() {
                    crate::jobs::confirm_close(win, pending);
                    return glib::Propagation::Stop;
                }
            }
            // Um programa rodando no terminal embutido morreria junto. Vem
            // depois das operações: a confirmação do terminal vale só para
            // este fechamento e não pode ser gasta antes da outra pergunta.
            if weak.upgrade().map(|this| this.terminal.ask_before_close(win)).unwrap_or(false) {
                return glib::Propagation::Stop;
            }
            if let Some(this) = weak.upgrade() {
                this.quicklook.close();
                this.save_settings();
                this.save_session_on_close();
            }
            glib::Propagation::Proceed
        });
    }

    /// Como esta janela está agora (abas e aba ativa).
    fn snapshot(&self) -> settings::SavedWindow {
        let mut tabs = Vec::new();
        let mut active = 0;
        let current = self.current_tab();
        for page in 0..self.notebook.n_pages() {
            let Some(widget) = self.notebook.nth_page(Some(page)) else { continue };
            let tab = self.tabs.borrow().iter().find(|t| t.widget == widget).cloned();
            if let Some(tab) = tab {
                if let Some(dir) = tab.current() {
                    if current.as_ref().map(|c| Rc::ptr_eq(c, &tab)).unwrap_or(false) {
                        active = tabs.len();
                    }
                    tabs.push((dir.uri().to_string(), tab.mode().id().to_string()));
                }
            }
        }
        settings::SavedWindow { tabs, active }
    }

    /// Ao fechar: se é a última janela, salva ela; senão, salva as outras
    /// (assim a sessão guarda o que estava aberto quando o app foi fechado).
    fn save_session_on_close(&self) {
        let others: Vec<Rc<ColunasWindow>> = WINDOWS.with(|w| {
            let mut list = w.borrow_mut();
            list.retain(|x| x.upgrade().is_some());
            list.iter()
                .filter_map(|x| x.upgrade())
                .filter(|x| x.window != self.window)
                .collect()
        });
        let windows: Vec<settings::SavedWindow> = if others.is_empty() {
            vec![self.snapshot()]
        } else {
            others.iter().map(|w| w.snapshot()).collect()
        };
        settings::save_session(&windows);
        WINDOWS.with(|w| w.borrow_mut().retain(|x| x.upgrade().map(|x| x.window != self.window).unwrap_or(false)));
    }

    fn save_settings(&self) {
        let mut s = self.settings.borrow_mut();
        s.maximized = self.window.is_maximized();
        if !s.maximized {
            let (w, h) = self.window.size();
            s.width = w;
            s.height = h;
        }
        s.sidebar_width = self.paned.position();
        let (term_height, term_width) = self.terminal.sizes();
        s.terminal_side = self.terminal.side().id().to_string();
        s.terminal_height = term_height;
        s.terminal_width = term_width;
        if let Some(tab) = self.current_tab() {
            s.view_mode = tab.mode().id().to_string();
        }
        s.show_hidden = self.show_hidden.get();
        s.column_width = self.column_width.get();
        settings::save(&s);
    }

    // ------------------------------------------------------------------
    // Ações
    // ------------------------------------------------------------------

    /// A pasta aberta, se for uma pasta de verdade que pode virar marcador
    /// (não vale para busca, etiqueta, Lixeira e Recentes).
    fn bookmarkable_dir(&self) -> Option<gio::File> {
        let tab = self.current_tab()?;
        if tab.tag_view().is_some() {
            return None;
        }
        let dir = tab.active_dir()?;
        let scheme = dir.uri_scheme().map(|s| s.to_string()).unwrap_or_default();
        (!matches!(scheme.as_str(), "trash" | "recent")).then_some(dir)
    }

    /// Liga só a ação de marcador que vale para a pasta aberta agora
    /// ("Adicionar" se ela não está nos marcadores, "Remover" se está).
    fn sync_bookmark_actions(&self) {
        let mark = self.bookmarkable_dir().map(|f| crate::sidebar::mark_of(&f));
        let set = |name: &str, on: bool| {
            if let Some(a) = self.window.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
                a.set_enabled(on);
            }
        };
        set("add-bookmark", matches!(mark, Some(crate::sidebar::Mark::NotMarked)));
        set("remove-bookmark", matches!(mark, Some(crate::sidebar::Mark::Marked(_))));
    }

    /// A cada vez que um menu da barra de menus abre, aplica a mesma margem
    /// do menu de contexto (os itens são recriados a partir do modelo e
    /// mudam com Desfazer/Idioma).
    fn setup_menubar(&self, menubar: &gtk::MenuBar) {
        for child in menubar.children() {
            if let Some(menu) = child
                .downcast_ref::<gtk::MenuItem>()
                .and_then(|i| i.submenu())
                .and_then(|s| s.downcast::<gtk::Menu>().ok())
            {
                let weak = self.me.clone();
                menu.connect_show(move |m| {
                    crate::item_view::trim_left_margin(m);
                    // Enquanto o menu está aberto, o que não vale aqui fica cinza.
                    if let Some(this) = weak.upgrade() {
                        this.sync_sort_action();
                        this.sync_gated(true);
                    }
                });
                let weak = self.me.clone();
                menu.connect_hide(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.sync_gated(false);
                    }
                });
            }
        }
    }

    /// Confere pela regra única de `location` se a operação vale para a
    /// seleção e a pasta da aba atual. Se não valer, explica por quê e
    /// devolve `false`. Vale para menu, atalhos, barra de menus e paleta,
    /// que passam todos por aqui.
    fn permit(&self, op: Op) -> bool {
        let Some(tab) = self.current_tab() else { return false };
        let ctx = location::Context::new(&tab.selection(), tab.active_dir().as_ref());
        match ctx.refusal(op) {
            None => true,
            Some(refusal) => {
                util::show_info(
                    self.parent().as_ref(),
                    tr!("Esta operação não está disponível aqui"),
                    &location::reason_for(refusal, op),
                );
                false
            }
        }
    }

    /// Ação que só roda se a regra de `location` permitir `op` agora.
    fn add_gated(&self, name: &str, op: Op, f: impl Fn(&ColunasWindow) + 'static) {
        self.gated.borrow_mut().push((name.to_string(), op));
        self.add_action(name, move |w| {
            if w.permit(op) {
                f(w);
            }
        });
    }

    /// Marca no submenu "Ordenar por" a ordem da pasta ativa (nenhuma, numa
    /// ordem só do cabeçalho) e o desativa onde não há pasta (busca).
    fn sync_sort_action(&self) {
        let Some(action) = self
            .window
            .lookup_action("sort-by")
            .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
        else {
            return;
        };
        let choice = self.current_tab().and_then(|tab| tab.sort_choice());
        action.set_enabled(choice.is_some());
        let id = choice.flatten().map(|by| by.id()).unwrap_or("");
        action.set_state(&id.to_variant());
    }

    /// Liga só as ações que valem agora (`true`, enquanto um menu da barra
    /// ou a paleta está aberto) ou volta a ligar todas (`false`). Fora
    /// desses momentos ficam ligadas: a seleção muda o tempo todo, e a
    /// conferência de verdade é feita em `permit`, na hora de agir.
    fn sync_gated(&self, restrict: bool) {
        let ctx = restrict
            .then(|| self.current_tab())
            .flatten()
            .map(|tab| location::Context::new(&tab.selection(), tab.active_dir().as_ref()));
        for (name, op) in self.gated.borrow().iter() {
            if let Some(action) = self.window.lookup_action(name).and_then(|a| a.downcast::<gio::SimpleAction>().ok()) {
                action.set_enabled(ctx.as_ref().map(|c| c.allows(*op)).unwrap_or(true));
            }
        }
    }

    fn add_action(&self, name: &str, f: impl Fn(&ColunasWindow) + 'static) {
        let action = gio::SimpleAction::new(name, None);
        let weak = self.me.clone();
        action.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                f(&this);
            }
        });
        self.window.add_action(&action);
    }

    /// Ação liga/desliga guardada nas preferências.
    fn add_toggle(
        &self,
        name: &str,
        field: fn(&mut Settings) -> &mut bool,
        apply: impl Fn(&ColunasWindow, bool) + 'static,
    ) {
        let initial = *field(&mut self.settings.borrow_mut());
        let action = gio::SimpleAction::new_stateful(name, None, &initial.to_variant());
        let weak = self.me.clone();
        action.connect_activate(move |action, _| {
            let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            action.set_state(&on.to_variant());
            if let Some(this) = weak.upgrade() {
                *field(&mut this.settings.borrow_mut()) = on;
                apply(&this, on);
                this.save_settings();
            }
        });
        self.window.add_action(&action);
    }

    fn apply_bars(&self) {
        let (path, status) = {
            let s = self.settings.borrow();
            (s.show_pathbar, s.show_statusbar)
        };
        for tab in self.tabs.borrow().iter() {
            tab.set_bars_visible(path, status);
        }
    }

    fn setup_actions(&self) {
        self.setup_phase4_actions();
        let weak = self.me.clone();
        self.back_action.connect_activate(move |_, _| {
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.go_back();
            }
        });
        self.window.add_action(&self.back_action);

        let weak = self.me.clone();
        self.forward_action.connect_activate(move |_, _| {
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.go_forward();
            }
        });
        self.window.add_action(&self.forward_action);

        let weak = self.me.clone();
        self.view_mode_action.connect_activate(move |action, param| {
            let Some(id) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
            let Some(mode) = ViewMode::from_id(&id) else { return };
            action.set_state(&id.to_variant());
            if let Some(this) = weak.upgrade() {
                if let Some(tab) = this.current_tab() {
                    tab.set_mode(mode);
                }
                this.save_settings();
            }
        });
        self.window.add_action(&self.view_mode_action);

        let show_hidden =
            gio::SimpleAction::new_stateful("show-hidden", None, &self.show_hidden.get().to_variant());
        let weak = self.me.clone();
        show_hidden.connect_activate(move |action, _| {
            let new_state = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            action.set_state(&new_state.to_variant());
            if let Some(this) = weak.upgrade() {
                this.show_hidden.set(new_state);
                for tab in this.tabs.borrow().iter() {
                    tab.set_show_hidden(new_state);
                }
                this.save_settings();
            }
        });
        self.window.add_action(&show_hidden);

        // ---- Ordenar por (pasta ativa) e Pastas primeiro (todas) ----
        let sort_by = gio::SimpleAction::new_stateful(
            "sort-by",
            Some(glib::VariantTy::STRING),
            &crate::listing::SortBy::Name.id().to_variant(),
        );
        let weak = self.me.clone();
        sort_by.connect_activate(move |action, param| {
            let Some(id) = param.and_then(|p| p.get::<String>()) else { return };
            let Some(by) = crate::listing::SortBy::from_id(&id) else { return };
            action.set_state(&id.to_variant());
            if let Some(tab) = weak.upgrade().and_then(|this| this.current_tab()) {
                tab.set_sort(by);
            }
        });
        self.window.add_action(&sort_by);
        // Chamada pelo menu de fundo antes de abrir (ver `sync_sort_action`).
        self.add_action("sync-sort", |w| w.sync_sort_action());
        self.add_toggle("folders-first", |s| &mut s.folders_first, |w, on| {
            for tab in w.tabs.borrow().iter() {
                tab.set_folders_first(on);
            }
        });

        // ---- Menu Exibir: painéis e barras ----
        self.add_toggle("show-preview", |s| &mut s.show_preview, |w, on| {
            for tab in w.tabs.borrow().iter() {
                tab.set_show_preview(on);
            }
        });
        self.add_toggle("show-sidebar", |s| &mut s.show_sidebar, |w, on| {
            w.sidebar.widget.set_visible(on);
        });
        self.add_toggle("show-pathbar", |s| &mut s.show_pathbar, |w, _| w.apply_bars());
        self.setup_terminal();
        self.add_toggle("show-statusbar", |s| &mut s.show_statusbar, |w, _| w.apply_bars());
        self.add_toggle("folder-sizes", |s| &mut s.folder_sizes, |w, on| {
            for tab in w.tabs.borrow().iter() {
                tab.set_folder_sizes(on);
            }
        });

        // ---- Operações de arquivo ----
        self.add_gated("open", Op::Open, |w| w.open_selection());
        // Recentes: tirar da lista (o arquivo fica onde está) e abrir a
        // pasta onde o arquivo verdadeiro está.
        self.add_gated("forget-recent", Op::ForgetRecent, |w| {
            let Some(tab) = w.current_tab() else { return };
            let errors = crate::listing::forget_recent(&tab.selection());
            if let Some(first) = errors.first() {
                util::show_error(w.parent().as_ref(), tr!("Não foi possível remover da lista de recentes"), first);
            }
        });
        self.add_gated("open-item-location", Op::RevealLocation, |w| {
            let Some(tab) = w.current_tab() else { return };
            let Some(item) = tab.selection().into_iter().next() else { return };
            let Some(parent) = item.file.parent() else { return };
            tab.reveal_to(parent, Some(util::file_name(&item.file)), true);
            tab.focus();
        });
        // Montar, desmontar e ejetar discos (computer:///). Cada item é
        // conferido de novo na hora (o estado pode ter mudado).
        for (name, op, action) in [
            ("mount", Op::Mount, crate::mountable::DiskAction::Mount),
            ("unmount", Op::Unmount, crate::mountable::DiskAction::Unmount),
            ("eject", Op::Eject, crate::mountable::DiskAction::Eject),
        ] {
            self.add_gated(name, op, move |w| {
                let Some(tab) = w.current_tab() else { return };
                for item in tab.selection().iter().filter(|s| crate::mountable::is_virtual(&s.info)) {
                    crate::mountable::run(action, item, &w.window);
                }
            });
        }
        self.add_gated("rename", Op::Rename, |w| {
            let Some(tab) = w.current_tab() else { return };
            let sel = tab.selection();
            if sel.len() == 1 {
                tab.start_rename(&sel[0].file);
            } else if sel.len() > 1 {
                // Vários itens: renomear em lote a partir de um exemplo.
                let in_trash = sel.iter().any(|s| trash::is_trash(&s.file));
                if in_trash {
                    return;
                }
                let weak = Rc::downgrade(&tab);
                crate::batch_rename::show(w.parent().as_ref(), sel, move |renamed| {
                    if let Some(tab) = weak.upgrade() {
                        tab.reveal_files(&renamed, false);
                    }
                });
            }
        });
        self.add_gated("copy", Op::Copy, |w| w.to_clipboard(false));
        self.add_gated("cut", Op::Cut, |w| w.to_clipboard(true));
        self.add_gated("paste", Op::Paste, |w| w.paste());
        self.add_gated("trash", Op::Trash, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab
                .selection()
                .into_iter()
                .map(|s| s.file)
                .filter(|f| !trash::is_trash(f)) // já está na Lixeira
                .collect();
            file_ops::trash(w.parent(), files, |_| {});
        });
        self.add_gated("delete", Op::Delete, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            file_ops::delete_permanently(w.parent(), files, |_| {});
        });
        self.add_gated("duplicate", Op::Duplicate, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            let weak = Rc::downgrade(&tab);
            file_ops::duplicate(w.parent(), files, move |created| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&created, false);
                }
            });
        });
        self.add_gated("new-folder", Op::NewFolder, |w| {
            let Some(tab) = w.current_tab() else { return };
            let Some(dir) = tab.active_dir() else { return };
            let weak = Rc::downgrade(&tab);
            file_ops::new_folder(w.parent(), dir, move |folder| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&[folder], true);
                }
            });
        });
        self.add_gated("new-file", Op::NewFile, |w| {
            let Some(tab) = w.current_tab() else { return };
            let Some(dir) = tab.active_dir() else { return };
            let weak = Rc::downgrade(&tab);
            file_ops::new_file(w.parent(), dir, move |file| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&[file], true);
                }
            });
        });
        // Copiar caminho: dos itens selecionados ou, sem seleção, da pasta aberta.
        self.add_gated("copy-path", Op::CopyPath, |w| {
            let Some(tab) = w.current_tab() else { return };
            let mut files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            if files.is_empty() {
                files.extend(tab.active_dir());
            }
            file_ops::copy_paths(&files);
        });
        self.add_gated("compress", Op::Compress, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            let Some(dir) = files.first().and_then(|f| f.parent()) else { return };
            let weak = Rc::downgrade(&tab);
            file_ops::compress(w.parent(), dir, files, move |created| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&created, false);
                }
            });
        });
        // Extrair aqui: cada arquivo comprimido selecionado, na pasta dele.
        self.add_gated("extract", Op::Extract, |w| {
            let Some(tab) = w.current_tab() else { return };
            let archives: Vec<gio::File> = tab
                .selection()
                .into_iter()
                .filter(|s| !s.is_dir() && crate::archive::is_archive_name(&util::file_name(&s.file)))
                .map(|s| s.file)
                .collect();
            if archives.is_empty() {
                return;
            }
            let weak = Rc::downgrade(&tab);
            file_ops::extract(w.parent(), archives, move |created| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&created, false);
                }
            });
        });
        self.add_gated("open-terminal", Op::OpenTerminal, |w| {
            let Some(tab) = w.current_tab() else { return };
            let sel = tab.selection();
            let dir = match sel.as_slice() {
                [one] if one.is_dir() => Some(one.file.clone()),
                _ => tab.active_dir(),
            };
            if let Some(dir) = dir {
                w.terminal.open_at(&dir, w.parent());
            }
        });
        self.add_gated("properties", Op::Properties, |w| {
            let Some(tab) = w.current_tab() else { return };
            let sel = tab.selection();
            // Nenhum item: a pasta aberta. Um: a janela completa. Vários: uma janela só, com os totais.
            match sel.as_slice() {
                [] => {
                    if let Some(dir) = tab.active_dir() {
                        properties::show(w.parent().as_ref(), &dir);
                    }
                }
                [one] if crate::mountable::is_virtual(&one.info) => {
                    properties::show_disk(w.parent().as_ref(), one)
                }
                [one] => properties::show(w.parent().as_ref(), &one.file),
                many => properties::show_many(w.parent().as_ref(), many),
            }
        });

        // "Abrir com" um aplicativo da lista (o parâmetro é o id do app).
        let open_with = gio::SimpleAction::new("open-with", Some(glib::VariantTy::STRING));
        let weak = self.me.clone();
        open_with.connect_activate(move |_, param| {
            let Some(id) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
            let Some(this) = weak.upgrade() else { return };
            if !this.permit(Op::OpenWith) {
                return;
            }
            let Some(tab) = this.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            if let Some(app) = gio::AppInfo::all().into_iter().find(|a| a.id().as_deref() == Some(id.as_str())) {
                file_ops::open_with_app(&this.window, &app, &files);
            }
        });
        self.window.add_action(&open_with);
        self.gated.borrow_mut().push(("open-with".into(), Op::OpenWith));

        self.add_gated("open-with-other", Op::OpenWith, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            let Some(first) = files.first() else { return };
            let dialog = gtk::AppChooserDialog::new(
                w.parent().as_ref(),
                gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                first,
            );
            let window = w.window.clone();
            dialog.connect_response(move |d, response| {
                if response == gtk::ResponseType::Ok {
                    if let Some(app) = d.app_info() {
                        file_ops::open_with_app(&window, &app, &files);
                    }
                }
                d.close();
            });
            dialog.show();
        });
    }

    /// Prateleira e paleta de comandos.
    fn setup_shelf(&self) {
        let weak = self.me.clone();
        let current_dir = Rc::new(move || weak.upgrade().and_then(|w| w.current_tab()).and_then(|t| t.active_dir()));
        let weak = self.me.clone();
        let reveal = Rc::new(move |file: &gio::File| {
            // Se esta janela já foi fechada (ou refeita na troca de idioma),
            // mostra numa das janelas abertas.
            let window = weak.upgrade().or_else(|| WINDOWS.with(|w| w.borrow().iter().find_map(|x| x.upgrade())));
            let Some(tab) = window.and_then(|w| w.current_tab()) else { return };
            let Some(parent) = file.parent() else { return };
            tab.reveal_to(parent, Some(util::file_name(file)), true);
            tab.focus();
        });
        self.shelf.set_handlers(current_dir, reveal.clone());
        // Histórico de operações: "Mostrar na pasta" abre nesta janela.
        let r = reveal.clone();
        self.add_action("show-history", move |w| crate::history::show(w.parent(), r.clone()));
        // Achar duplicados: nas pastas selecionadas ou, sem seleção, na
        // pasta aberta. Duplo clique numa cópia mostra ela nesta janela.
        self.add_gated("find-duplicates", Op::Compare, move |w| {
            let Some(tab) = w.current_tab() else { return };
            let mut roots: Vec<gio::File> = tab.selection().into_iter().filter(|s| s.is_dir()).map(|s| s.file).collect();
            if roots.is_empty() {
                roots.extend(tab.active_dir().or_else(|| tab.current()));
            }
            if roots.is_empty() {
                return;
            }
            crate::duplicates::show(w.parent().as_ref(), roots, reveal.clone());
        });

        // Tocar músicas ao selecionar (vale a partir da próxima música).
        self.add_toggle("autoplay", |s| &mut s.autoplay, |_, on| crate::audio::set_autoplay(on));
        // Ícones no menu de contexto (vale a partir do próximo menu aberto).
        self.add_toggle("menu-icons", |s| &mut s.menu_icons, |_, on| crate::item_view::set_menu_icons(on));
        self.add_toggle("show-shelf", |s| &mut s.show_shelf, |w, on| {
            w.shelf.widget.set_reveal_child(on);
        });
        // Painel do projeto Git: abre e fecha só pelo menu e pelo selo da
        // barra de caminho; não é guardado nas preferências.
        let action = gio::SimpleAction::new_stateful("show-git-panel", None, &false.to_variant());
        let weak = self.me.clone();
        action.connect_activate(move |action, _| {
            let on = !action.state().and_then(|s| s.get::<bool>()).unwrap_or(false);
            action.set_state(&on.to_variant());
            if let Some(w) = weak.upgrade() {
                w.git_panel.widget.set_reveal_child(on);
                w.git_panel.set_shown(on);
            }
        });
        self.window.add_action(&action);
        self.add_gated("add-to-shelf", Op::Shelf, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            if files.is_empty() {
                return;
            }
            shelf::add(&files);
            // Mostra a Prateleira, se estiver escondida.
            if !w.shelf.widget.reveals_child() {
                if let Some(action) = w.window.lookup_action("show-shelf") {
                    action.activate(None);
                }
            }
        });
        // Marcadores da barra lateral, para a pasta aberta (pela paleta).
        self.add_action("add-bookmark", |w| {
            if let Some(folder) = w.bookmarkable_dir() {
                if matches!(crate::sidebar::mark_of(&folder), crate::sidebar::Mark::NotMarked) {
                    w.sidebar.add_folder(&folder);
                }
            }
        });
        self.add_action("remove-bookmark", |w| {
            if let Some(folder) = w.bookmarkable_dir() {
                if let crate::sidebar::Mark::Marked(uri) = crate::sidebar::mark_of(&folder) {
                    w.sidebar.remove_bookmark(&uri);
                }
            }
        });
        self.add_action("palette", |w| {
            // Só aparece na paleta o comando de marcador que vale para a
            // pasta aberta agora.
            w.sync_bookmark_actions();
            w.sync_gated(true);
            w.palette.show();
        });
        let weak = self.me.clone();
        self.palette.connect_closed(move || {
            if let Some(w) = weak.upgrade() {
                w.sync_gated(false);
            }
        });

        // Idioma da interface. A troca fica para depois do menu fechar,
        // porque as janelas são refeitas.
        let language = gio::SimpleAction::new_stateful(
            "language",
            Some(glib::VariantTy::STRING),
            &crate::i18n::current().code().to_variant(),
        );
        language.connect_activate(|_, param| {
            let Some(lang) = param.and_then(|p| p.str()).and_then(crate::i18n::Lang::from_code) else { return };
            glib::idle_add_local_once(move || crate::i18n::set_language(lang));
        });
        self.window.add_action(&language);

        // Ao iniciar, abrir: última sessão, pasta pessoal ou uma pasta
        // escolhida (sempre pelo seletor, mesmo já marcada, para trocar).
        let startup = gio::SimpleAction::new_stateful(
            "startup",
            Some(glib::VariantTy::STRING),
            &settings::load_startup().0.id().to_variant(),
        );
        let parent = self.window.clone();
        startup.connect_activate(move |_, param| {
            let Some(mode) = param.and_then(|p| p.str()).and_then(settings::Startup::from_id) else { return };
            if mode != settings::Startup::Folder {
                set_startup(mode, None);
                return;
            }
            let chooser = gtk::FileChooserDialog::with_buttons(
                Some(&tr!("Pasta ao iniciar")),
                Some(&parent),
                gtk::FileChooserAction::SelectFolder,
                &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Escolher"), gtk::ResponseType::Accept)],
            );
            chooser.set_local_only(true);
            let _ = chooser.set_current_folder_file(&startup_folder());
            chooser.connect_response(|c, response| {
                let chosen = c.file();
                c.close();
                if response != gtk::ResponseType::Accept {
                    return;
                }
                // Só pasta local: é o que dá para conferir ao iniciar.
                let Some(file) = chosen.filter(|f| f.is_native()) else { return };
                set_startup(settings::Startup::Folder, Some(&file.uri()));
            });
            chooser.show();
        });
        self.window.add_action(&startup);

        // Comparar pastas: duas selecionadas → compara; uma (ou nenhuma,
        // usando a pasta aberta) → pergunta com qual comparar.
        self.add_gated("compare-folders", Op::Compare, |w| {
            let Some(tab) = w.current_tab() else { return };
            let dirs: Vec<gio::File> = tab
                .selection()
                .into_iter()
                .filter(|s| s.is_dir())
                .map(|s| s.file)
                .collect();
            match dirs.as_slice() {
                [a, b] => crate::compare::show(w.parent().as_ref(), a, b),
                [one] => crate::compare::choose_and_show(w.parent().as_ref(), one.clone()),
                _ => {
                    if let Some(dir) = tab.active_dir() {
                        crate::compare::choose_and_show(w.parent().as_ref(), dir);
                    }
                }
            }
        });

        // Comparar arquivos: dois selecionados → compara; um → pergunta com
        // qual comparar.
        self.add_gated("compare-files", Op::Compare, |w| {
            let Some(tab) = w.current_tab() else { return };
            let files: Vec<gio::File> = tab
                .selection()
                .into_iter()
                .filter(|s| !s.is_dir())
                .map(|s| s.file)
                .collect();
            match files.as_slice() {
                [a, b] => crate::file_diff::show(w.parent().as_ref(), a, b),
                [one] => crate::file_diff::choose_and_show(w.parent().as_ref(), one.clone()),
                _ => util::show_error(
                    w.parent().as_ref(),
                    tr!("Selecione um ou dois arquivos"),
                    tr!("Com dois arquivos selecionados, eles são comparados; com um, você escolhe o outro."),
                ),
            }
        });

        // Ir para um endereço na aba atual (usado pela paleta).
        let go = gio::SimpleAction::new("go-to-uri", Some(glib::VariantTy::STRING));
        let weak = self.me.clone();
        go.connect_activate(move |_, param| {
            let Some(uri) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
            if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                tab.reveal_to(gio::File::for_uri(&uri), None, true);
                tab.focus();
            }
        });
        self.window.add_action(&go);
    }

    fn go_to(&self, dir: Option<std::path::PathBuf>) {
        let Some(dir) = dir.filter(|d| d.is_dir()) else { return };
        if let Some(tab) = self.current_tab() {
            tab.navigate_to(gio::File::for_path(dir), None, true, true);
            tab.focus();
        }
    }

    fn setup_phase4_actions(&self) {
        // Abrir uma pasta numa aba nova (clique do meio ou menu de contexto).
        let open_tab = gio::SimpleAction::new("open-in-new-tab", Some(glib::VariantTy::STRING));
        let weak = self.me.clone();
        open_tab.connect_activate(move |_, param| {
            let Some(uri) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
            if let Some(this) = weak.upgrade() {
                let mode = this.current_tab().map(|t| t.mode()).unwrap_or(ViewMode::Columns);
                this.new_tab(gio::File::for_uri(&uri), mode, None);
            }
        });
        self.window.add_action(&open_tab);

        // Nova pasta / Novo arquivo dentro da pasta clicada (o parâmetro é o
        // endereço dela). Mostra o item criado, entrando na pasta se preciso.
        for (name, folder) in [("new-folder-in", true), ("new-file-in", false)] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = self.me.clone();
            action.connect_activate(move |_, param| {
                let Some(uri) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
                let Some(this) = weak.upgrade() else { return };
                if !this.permit(Op::NewInside) {
                    return;
                }
                let Some(tab) = this.current_tab() else { return };
                let dir = gio::File::for_uri(&uri);
                let weak = Rc::downgrade(&tab);
                let on_done = move |created: gio::File| {
                    if let Some(tab) = weak.upgrade() {
                        tab.reveal_created(&created);
                    }
                };
                if folder {
                    file_ops::new_folder(this.parent(), dir, on_done);
                } else {
                    file_ops::new_file(this.parent(), dir, on_done);
                }
            });
            self.window.add_action(&action);
            self.gated.borrow_mut().push((name.into(), Op::NewInside));
        }

        // Etiquetas pelo teclado e pela paleta (Ctrl+P).
        for n in 1..=7usize {
            self.add_gated(&format!("tag-{n}"), Op::Tags, move |w| {
                let Some(tab) = w.current_tab() else { return };
                let Some(name) = crate::tags::nth_name(n) else { return };
                let items = tab.selection();
                let parent = w.parent();
                if crate::tags::check_or_explain(parent.as_ref(), &items) {
                    crate::tags::toggle(parent.as_ref(), &items, &name);
                }
            });
        }
        self.add_gated("edit-tags", Op::Tags, |w| {
            let Some(tab) = w.current_tab() else { return };
            crate::tags_dialog::edit(w.parent().as_ref(), tab.selection());
        });
        self.add_action("manage-tags", |w| crate::tags_manage::show(w.parent().as_ref()));
        self.add_gated("clear-tags", Op::Tags, |w| {
            let Some(tab) = w.current_tab() else { return };
            let items = tab.selection();
            let parent = w.parent();
            if crate::tags::check_or_explain(parent.as_ref(), &items) {
                crate::tags::clear(parent.as_ref(), &items);
            }
        });
        let toggle_tag = gio::SimpleAction::new("toggle-tag", Some(glib::VariantTy::STRING));
        let weak = self.me.clone();
        toggle_tag.connect_activate(move |_, param| {
            let Some(name) = param.and_then(|p| p.str().map(str::to_owned)) else { return };
            let Some(this) = weak.upgrade() else { return };
            if !this.permit(Op::Tags) {
                return;
            }
            let Some(tab) = this.current_tab() else { return };
            let items = tab.selection();
            let parent = this.parent();
            if crate::tags::check_or_explain(parent.as_ref(), &items) {
                crate::tags::toggle(parent.as_ref(), &items, &name);
            }
        });
        self.window.add_action(&toggle_tag);
        self.gated.borrow_mut().push(("toggle-tag".into(), Op::Tags));

        for (name, hide) in [("hide-items", true), ("unhide-items", false)] {
            self.add_gated(name, Op::Hide, move |w| {
                let Some(tab) = w.current_tab() else { return };
                let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
                file_ops::set_hidden(w.parent(), &files, hide);
                // Lê a pasta de novo para o item sumir (ou ficar normal).
                tab.reveal_files(&files, false);
            });
        }
        self.add_action("go-home", |w| w.go_to(Some(glib::home_dir())));
        self.add_action("go-documents", |w| w.go_to(glib::user_special_dir(glib::UserDirectory::Documents)));
        self.add_action("go-downloads", |w| w.go_to(glib::user_special_dir(glib::UserDirectory::Downloads)));
        self.add_action("go-desktop", |w| w.go_to(glib::user_special_dir(glib::UserDirectory::Desktop)));
        self.add_action("connect-server", |w| {
            let weak = w.me.clone();
            crate::connect_server::show(&w.window, move |folder| {
                if let Some(tab) = weak.upgrade().and_then(|w| w.current_tab()) {
                    tab.navigate_to(folder, None, true, true);
                    tab.focus();
                }
            });
        });
        self.add_action("go-to-folder", |w| {
            if let Some(tab) = w.current_tab() {
                tab.show_location_entry();
            }
        });
        self.add_action("about", |w| crate::about::show(w.window.upcast_ref()));
        self.add_action("check-updates", |w| crate::update_check::show(w.window.upcast_ref()));
        self.add_action("shortcuts", |w| crate::shortcuts::show(w.window.upcast_ref()));
        self.add_action("quicklook", |w| w.toggle_quicklook());
        self.add_action("find", |w| {
            w.search_entry.grab_focus();
            w.search_entry.select_region(0, -1);
        });
        self.add_action("location", |w| {
            if let Some(tab) = w.current_tab() {
                tab.show_location_entry();
            }
        });
        self.add_action("new-tab", |w| {
            let (location, mode) = match w.current_tab() {
                Some(tab) => (tab.current(), tab.mode()),
                None => (None, ViewMode::Columns),
            };
            let location = location.unwrap_or_else(|| gio::File::for_path(glib::home_dir()));
            w.new_tab(location, mode, None);
        });
        self.add_action("close-tab", |w| {
            if let Some(tab) = w.current_tab() {
                w.close_tab(&tab);
            }
        });
        self.add_action("next-tab", |w| {
            let n = w.notebook.n_pages();
            if let Some(page) = w.notebook.current_page() {
                w.notebook.set_current_page(Some((page + 1) % n.max(1)));
            }
        });
        self.add_action("prev-tab", |w| {
            let n = w.notebook.n_pages();
            if let Some(page) = w.notebook.current_page() {
                w.notebook.set_current_page(Some((page + n.max(1) - 1) % n.max(1)));
            }
        });
        self.add_action("new-window", |w| {
            if let Some(app) = w.window.application() {
                let location = w.current_tab().and_then(|t| t.current());
                w.save_settings();
                build(&app, location).present();
            }
        });
    }

    fn setup_undo(&self, section: gio::Menu) {
        let undo_action = gio::SimpleAction::new("undo", None);
        let redo_action = gio::SimpleAction::new("redo", None);
        let weak = self.me.clone();
        undo_action.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                // Num campo de texto, Ctrl+Z não mexe nos arquivos.
                if this.window.focused_widget().map(|f| f.is::<gtk::Entry>()).unwrap_or(false) {
                    return;
                }
                undo::undo(this.parent());
            }
        });
        let weak = self.me.clone();
        redo_action.connect_activate(move |_, _| {
            if let Some(this) = weak.upgrade() {
                if this.window.focused_widget().map(|f| f.is::<gtk::Entry>()).unwrap_or(false) {
                    return;
                }
                undo::redo(this.parent());
            }
        });
        self.window.add_action(&undo_action);
        self.window.add_action(&redo_action);

        let update = {
            let (u, r) = (undo_action.downgrade(), redo_action.downgrade());
            move || {
                if let (Some(u), Some(r)) = (u.upgrade(), r.upgrade()) {
                    u.set_enabled(undo::can_undo());
                    r.set_enabled(undo::can_redo());
                }
                let (undo_label, redo_label) = undo::menu_labels();
                section.remove_all();
                section.append(Some(&undo_label), Some("win.undo"));
                section.append(Some(&redo_label), Some("win.redo"));
            }
        };
        update();
        undo::connect_changed(update);

        // Lixeira
        self.add_gated("restore", Op::Restore, |w| {
            let Some(tab) = w.current_tab() else { return };
            let items: Vec<gio::File> = tab
                .selection()
                .into_iter()
                .map(|s| s.file)
                .filter(trash::is_trash)
                .collect();
            file_ops::restore_from_trash(w.parent(), items, |_| {});
        });
        self.add_action("empty-trash", |w| file_ops::empty_trash(w.parent()));
        self.add_action("show-operations", |w| crate::jobs::show_window(w.parent()));
        for (name, step) in [
            ("zoom-in", crate::zoom::Step::In),
            ("zoom-out", crate::zoom::Step::Out),
            ("zoom-reset", crate::zoom::Step::Reset),
        ] {
            self.add_action(name, move |w| {
                if let Some(tab) = w.current_tab() {
                    tab.zoom(step);
                }
            });
        }
        // Nível mudou (nesta ou em outra janela): acende/apaga os itens.
        let weak = self.me.clone();
        crate::zoom::connect_changed(move |_| {
            let Some(this) = weak.upgrade() else { return false };
            this.sync_zoom_actions();
            true
        });
        // F5: recarrega a aba. Com o foco num campo de texto (renomeando um
        // item, digitando um caminho), não faz nada: recarregar a lista
        // desfaria a edição.
        self.add_action("refresh", |w| {
            let typing = w.window.focused_widget().map_or(false, |f| f.is::<gtk::Editable>());
            if !typing {
                if let Some(tab) = w.current_tab() {
                    tab.refresh();
                }
                w.git_panel.reload();
            }
        });

        self.add_gated("new-folder-with-selection", Op::MoveToNewFolder, |w| {
            let Some(tab) = w.current_tab() else { return };
            let Some(dir) = tab.active_dir() else { return };
            let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
            let weak = Rc::downgrade(&tab);
            file_ops::new_folder_with(w.parent(), dir, files, move |folder| {
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&[folder], true);
                }
            });
        });
    }

    fn open_selection(&self) {
        let Some(tab) = self.current_tab() else { return };
        let sel = tab.selection();
        let mut folder = None;
        for item in &sel {
            if item.is_dir() {
                folder.get_or_insert_with(|| item.file.clone());
            } else if crate::mountable::is_virtual(&item.info) {
                // Disco, volume ou atalho: vai até ele (montando se preciso).
                crate::mountable::open(item, &self.window);
            } else {
                util::open_with_default_app(&item.file, &self.window);
            }
        }
        if let Some(folder) = folder {
            tab.navigate_to(folder, None, true, false);
        }
    }

    fn to_clipboard(&self, cut: bool) {
        let Some(tab) = self.current_tab() else { return };
        let files: Vec<gio::File> = tab.selection().into_iter().map(|s| s.file).collect();
        file_ops::copy_to_clipboard(&files, cut);
    }

    fn paste(&self) {
        let Some(tab) = self.current_tab() else { return };
        let Some(dir) = tab.active_dir() else { return };
        let parent = self.parent();
        let weak = Rc::downgrade(&tab);
        file_ops::read_clipboard(move |files, cut| {
            if files.is_empty() {
                return;
            }
            let kind = if cut { TransferKind::Move } else { TransferKind::Copy };
            file_ops::transfer(parent, files, dir, kind, move |created| {
                if cut {
                    file_ops::clear_clipboard();
                }
                if let Some(tab) = weak.upgrade() {
                    tab.reveal_files(&created, false);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_location_selects_files_in_their_folder() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-inicio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pasta")).unwrap();
        std::fs::write(dir.join("pacote(1).deb"), b"x").unwrap();

        // Arquivo: abre a pasta dele, com ele selecionado.
        let (at, select) = start_location(gio::File::for_path(dir.join("pacote(1).deb")));
        assert_eq!(at.path().unwrap(), dir);
        assert_eq!(select.as_deref(), Some("pacote(1).deb"));

        // Pasta: abre ela mesma.
        let (at, select) = start_location(gio::File::for_path(dir.join("pasta")));
        assert_eq!(at.path().unwrap(), dir.join("pasta"));
        assert_eq!(select, None);

        // Não existe: fica como está (a aba mostra o erro).
        let (at, select) = start_location(gio::File::for_path(dir.join("sumiu")));
        assert_eq!(at.path().unwrap(), dir.join("sumiu"));
        assert_eq!(select, None);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
