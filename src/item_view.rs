//! Comportamentos comuns às visualizações (Colunas, Lista e Ícones):
//! teclas de operação, menu de contexto e renomear no próprio lugar.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::file_ops;
use crate::location::{Context, Op};
use crate::util;

/// Item selecionado numa visualização.
#[derive(Clone)]
pub struct Selected {
    /// O arquivo de verdade (em "Recentes", o arquivo para onde o item aponta).
    pub file: gio::File,
    pub info: gio::FileInfo,
    /// O item como aparece na lista. Igual a `file`, menos em "Recentes",
    /// onde é a entrada recent:///…: é por ele que se sabe de onde o item veio.
    pub listed: gio::File,
}

impl Selected {
    /// Item cujo endereço na lista é o próprio arquivo.
    pub fn new(file: gio::File, info: gio::FileInfo) -> Self {
        Selected { listed: file.clone(), file, info }
    }

    /// Item listado na pasta `dir` (em "Recentes", aponta para o arquivo verdadeiro).
    pub fn in_dir(dir: &gio::File, info: gio::FileInfo) -> Self {
        Selected { file: crate::listing::child_file(dir, &info), listed: dir.child(info.name()), info }
    }

    pub fn is_dir(&self) -> bool {
        self.info.file_type() == gio::FileType::Directory
    }
}

/// Teclas de operação tratadas dentro das listas (e não como atalhos da
/// janela, para não atrapalhar campos de texto): Enter, Delete,
/// Shift+Delete, Ctrl+Backspace, Ctrl+C/X/V e Espaço.
pub fn handle_operation_keys(widget: &impl IsA<gtk::Widget>, event: &gdk::EventKey) -> bool {
    use gdk::keys::constants as key;
    let keyval = event.keyval();
    let state = event.state() & gtk::accelerator_get_default_mod_mask();
    let ctrl = state == gdk::ModifierType::CONTROL_MASK;
    let plain = state.is_empty();
    let shift = state == gdk::ModifierType::SHIFT_MASK;

    let action = if plain && (keyval == key::Return || keyval == key::KP_Enter || keyval == key::ISO_Enter) {
        "rename"
    } else if plain && (keyval == key::Delete || keyval == key::KP_Delete) {
        "trash"
    } else if shift && (keyval == key::Delete || keyval == key::KP_Delete) {
        "delete"
    } else if ctrl && keyval == key::BackSpace {
        "trash"
    } else if ctrl && (keyval == key::c || keyval == key::C) {
        "copy"
    } else if ctrl && (keyval == key::x || keyval == key::X) {
        "cut"
    } else if ctrl && (keyval == key::v || keyval == key::V) {
        "paste"
    } else if plain && keyval == key::space {
        "quicklook"
    } else {
        return false;
    };
    util::activate_action(widget, action, None);
    true
}

thread_local! {
    /// Ligado em "Exibir › Ícones no menu de contexto".
    static MENU_ICONS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Liga ou desliga os ícones no menu de contexto (vale a partir do próximo
/// menu aberto).
pub fn set_menu_icons(on: bool) {
    MENU_ICONS.with(|m| m.set(on));
}

fn menu_icons() -> bool {
    MENU_ICONS.with(|m| m.get())
}

/// Põe o ícone na opção, se o usuário escolheu ver ícones no menu.
fn with_icon(item: gio::MenuItem, icon: &str) -> gio::MenuItem {
    if menu_icons() {
        item.set_icon(&gio::ThemedIcon::new(icon));
    }
    item
}

fn item(label: &str, action: &str, accel: Option<&str>, icon: &str) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), Some(action));
    if let Some(accel) = accel {
        item.set_attribute_value("accel", Some(&accel.to_variant()));
    }
    with_icon(item, icon)
}


/// Tira a margem esquerda que o GTK reserva para marcas de seleção.
/// Usado no menu de contexto e nos menus da barra de menus.
pub fn trim_left_margin(menu: &gtk::Menu) {
    thread_local! {
        static CSS_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !CSS_READY.with(|r| r.replace(true)) {
        let provider = gtk::CssProvider::new();
        let _ = provider.load_from_data(b"menu.colunas-context menuitem { padding-left: 14px; }");
        if let Some(screen) = gdk::Screen::default() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }
    // Menus com marcas de seleção (como "Exibir" e "Idioma") precisam do
    // espaço reservado; sem ele a marca fica por cima do texto.
    let has_indicator = menu.children().iter().any(|child| {
        child.downcast_ref::<gtk::MenuItem>().is_some_and(|i| {
            let mut size = 0;
            i.toggle_size_request(&mut size);
            size > 0
        })
    });
    if !has_indicator {
        menu.set_reserve_toggle_size(false);
        menu.style_context().add_class("colunas-context");
    }
    // Submenus (como "Abrir com") são menus separados: ajusta cada um também.
    for child in menu.children() {
        if let Some(sub) = child
            .downcast_ref::<gtk::MenuItem>()
            .and_then(|i| i.submenu())
            .and_then(|s| s.downcast::<gtk::Menu>().ok())
        {
            trim_left_margin(&sub);
        }
    }
}

/// Submenu "Ordenar por" (menu Exibir e menu de fundo). As opções valem
/// para a pasta ativa; "Pastas primeiro" vale para todas as pastas.
pub fn sort_submenu() -> gio::Menu {
    use crate::listing::SortBy;
    let options = gio::Menu::new();
    for (label, by) in [
        (tr!("Nome"), SortBy::Name),
        (tr!("Tipo"), SortBy::Type),
        (tr!("Tamanho (maiores primeiro)"), SortBy::Size),
        (tr!("Data de modificação (mais recentes primeiro)"), SortBy::MtimeNewest),
        (tr!("Data de modificação (mais antigos primeiro)"), SortBy::MtimeOldest),
    ] {
        options.append(Some(label), Some(&format!("win.sort-by::{}", by.id())));
    }
    let folders = gio::Menu::new();
    folders.append(Some(tr!("Pastas primeiro")), Some("win.folders-first"));
    let menu = gio::Menu::new();
    menu.append_section(None, &options);
    menu.append_section(None, &folders);
    menu
}

/// Seção do menu de fundo com o submenu "Ordenar por".
fn sort_section() -> gio::Menu {
    let section = gio::Menu::new();
    section.append_item(&with_icon(
        gio::MenuItem::new_submenu(Some(tr!("Ordenar por")), &sort_submenu()),
        "view-sort-ascending-symbolic",
    ));
    section
}

/// Mostra o menu de contexto. Com itens selecionados, mostra as ações
/// sobre eles; clicando no vazio, as ações da pasta.
pub fn popup_context_menu(
    widget: &impl IsA<gtk::Widget>,
    event: &gdk::Event,
    selection: &[Selected],
    location: Option<&gio::File>,
) {
    // Clique no vazio: o submenu "Ordenar por" mostra a ordem desta pasta.
    if selection.is_empty() {
        util::activate_action(widget, "sync-sort", None);
    }
    let menu = gio::Menu::new();
    // O que vale para estes itens e esta pasta (a mesma regra dos atalhos
    // e da paleta): só entra no menu o que pode ser feito aqui.
    let ctx = Context::new(selection, location);
    let can = |op: Op| ctx.allows(op);
    let in_trash = location.map(crate::trash::is_trash).unwrap_or(false)
        || selection.first().map(|s| crate::trash::is_trash(&s.file)).unwrap_or(false);

    if in_trash {
        // Na Lixeira: "Colocar de volta", copiar e "Esvaziar". Itens de dentro
        // de uma pasta da Lixeira não voltam nem são excluídos sozinhos.
        if !selection.is_empty() {
            let section = gio::Menu::new();
            if can(Op::Restore) {
                section.append_item(&item(tr!("Colocar de volta"), "win.restore", None, "edit-undo-symbolic"));
            }
            if can(Op::Delete) {
                section.append_item(&item(tr!("Excluir permanentemente…"), "win.delete", Some("<Shift>Delete"), "edit-delete-symbolic"));
            }
            menu.append_section(None, &section);
            let section = gio::Menu::new();
            if can(Op::Copy) {
                section.append_item(&item(tr!("Copiar"), "win.copy", Some("<Control>c"), "edit-copy-symbolic"));
            }
            let copy_path_label = if selection.len() > 1 { tr!("Copiar caminhos") } else { tr!("Copiar caminho") };
            section.append_item(&item(copy_path_label, "win.copy-path", None, "edit-copy-symbolic"));
            section.append_item(&item(tr!("Propriedades"), "win.properties", Some("<Control>i"), "document-properties-symbolic"));
            menu.append_section(None, &section);
        }
        let section = gio::Menu::new();
        section.append_item(&item(tr!("Esvaziar Lixeira…"), "win.empty-trash", Some("<Control><Shift>Delete"), "user-trash-full-symbolic"));
        menu.append_section(None, &section);
        if selection.is_empty() {
            menu.append_section(None, &sort_section());
        }
    } else if selection.is_empty() {
        let section = gio::Menu::new();
        if can(Op::NewFolder) {
            section.append_item(&item(tr!("Nova pasta"), "win.new-folder", Some("<Control><Shift>n"), "folder-new-symbolic"));
        }
        if can(Op::NewFile) {
            section.append_item(&item(tr!("Novo arquivo"), "win.new-file", None, "document-new-symbolic"));
        }
        menu.append_section(None, &section);
        let section = gio::Menu::new();
        if can(Op::Paste) {
            section.append_item(&item(tr!("Colar"), "win.paste", Some("<Control>v"), "edit-paste-symbolic"));
        }
        // Sem pasta aberta (busca, etiqueta), só sobra "Ordenar por".
        if can(Op::CopyPath) {
            section.append_item(&item(tr!("Copiar caminho"), "win.copy-path", None, "edit-copy-symbolic"));
        }
        menu.append_section(None, &section);
        menu.append_section(None, &sort_section());
        let section = gio::Menu::new();
        if can(Op::OpenTerminal) {
            section.append_item(&item(tr!("Abrir no terminal"), "win.open-terminal", None, "utilities-terminal-symbolic"));
        }
        if can(Op::Compare) {
            section.append_item(&item(tr!("Comparar esta pasta com…"), "win.compare-folders", None, "edit-find-replace-symbolic"));
            section.append_item(&item(tr!("Achar duplicados nesta pasta…"), "win.find-duplicates", None, "edit-copy-symbolic"));
        }
        if can(Op::Properties) {
            section.append_item(&item(tr!("Propriedades"), "win.properties", Some("<Control>i"), "document-properties-symbolic"));
        }
        menu.append_section(None, &section);
    } else {
        let section = gio::Menu::new();
        section.append_item(&item(tr!("Abrir"), "win.open", Some("<Control>Down"), "document-open-symbolic"));
        if let [one] = selection {
            if one.is_dir() {
                let entry = gio::MenuItem::new(Some(tr!("Abrir em nova aba")), None);
                entry.set_action_and_target_value(
                    Some("win.open-in-new-tab"),
                    Some(&one.file.uri().to_string().to_variant()),
                );
                section.append_item(&with_icon(entry, "tab-new-symbolic"));
            }
        }

        // "Abrir com": aplicativos para o tipo (se todos forem do mesmo tipo).
        let types: Vec<String> = selection
            .iter()
            .filter_map(|s| util::content_type(&s.info))
            .collect();
        let same_type = types.len() == selection.len()
            && types.windows(2).all(|w| w[0] == w[1]);
        let open_with = gio::Menu::new();
        if same_type && !types.is_empty() {
            for app in file_ops::apps_for_type(&types[0]).iter().take(12) {
                if let Some(id) = app.id() {
                    let entry = gio::MenuItem::new(Some(&app.display_name()), None);
                    entry.set_action_and_target_value(
                        Some("win.open-with"),
                        Some(&id.to_string().to_variant()),
                    );
                    entry.set_icon(&app.icon().unwrap_or_else(|| {
                        gio::ThemedIcon::new("application-x-executable").upcast()
                    }));
                    open_with.append_item(&entry);
                }
            }
        }
        let other = gio::Menu::new();
        other.append_item(&with_icon(
            gio::MenuItem::new(Some(tr!("Outro aplicativo…")), Some("win.open-with-other")),
            "application-x-executable-symbolic",
        ));
        open_with.append_section(None, &other);
        if can(Op::OpenWith) {
            section.append_item(&with_icon(
                gio::MenuItem::new_submenu(Some(tr!("Abrir com")), &open_with),
                "system-run-symbolic",
            ));
        }
        menu.append_section(None, &section);

        // Recentes: abrir a pasta do arquivo e tirar da lista.
        let section = gio::Menu::new();
        if selection.len() == 1 && can(Op::RevealLocation) {
            section.append_item(&item(tr!("Abrir local do item"), "win.open-item-location", None, "folder-open-symbolic"));
        }
        if can(Op::ForgetRecent) {
            section.append_item(&item(tr!("Remover da lista de recentes"), "win.forget-recent", None, "list-remove-symbolic"));
        }
        menu.append_section(None, &section);

        // Discos de computer:///: montar, desmontar, ejetar (o que o disco permitir).
        if let [one] = selection {
            use crate::mountable::{can as disk_can, DiskAction};
            let section = gio::Menu::new();
            if can(Op::Mount) && disk_can(&one.info, DiskAction::Mount) {
                section.append_item(&item(tr!("Montar"), "win.mount", None, "drive-harddisk-symbolic"));
            }
            if can(Op::Unmount) && disk_can(&one.info, DiskAction::Unmount) {
                section.append_item(&item(tr!("Desmontar"), "win.unmount", None, "media-eject-symbolic"));
            }
            if can(Op::Eject) && disk_can(&one.info, DiskAction::Eject) {
                section.append_item(&item(tr!("Ejetar"), "win.eject", None, "media-eject-symbolic"));
            }
            menu.append_section(None, &section);
        }

        let section = gio::Menu::new();
        let rename_label = if selection.len() > 1 {
            tr!("Renomear {} itens…", selection.len())
        } else {
            tr!("Renomear…").to_string()
        };
        if can(Op::Rename) {
            section.append_item(&item(&rename_label, "win.rename", Some("Return"), "document-edit-symbolic"));
        }
        if can(Op::Duplicate) {
            section.append_item(&item(tr!("Duplicar"), "win.duplicate", Some("<Control>d"), "edit-copy-symbolic"));
        }
        // "Extrair aqui" quando todos os selecionados são arquivos comprimidos.
        let all_archives = selection
            .iter()
            .all(|s| !s.is_dir() && crate::archive::is_archive_name(&util::file_name(&s.file)));
        if all_archives && can(Op::Extract) {
            section.append_item(&item(tr!("Extrair aqui"), "win.extract", None, "package-x-generic-symbolic"));
        }
        if can(Op::Compress) {
            section.append_item(&item(tr!("Comprimir em .zip"), "win.compress", None, "package-x-generic-symbolic"));
        }
        // Comparar e achar duplicados só leem, mas não fazem sentido em discos e locais virtuais.
        let dirs = if can(Op::Compare) { selection.iter().filter(|s| s.is_dir()).count() } else { usize::MAX };
        if dirs == selection.len() && dirs == 2 {
            section.append_item(&item(tr!("Comparar pastas"), "win.compare-folders", None, "edit-find-replace-symbolic"));
        } else if dirs == selection.len() && dirs == 1 {
            section.append_item(&item(tr!("Comparar com…"), "win.compare-folders", None, "edit-find-replace-symbolic"));
        }
        if dirs > 0 && dirs == selection.len() {
            section.append_item(&item(tr!("Achar duplicados…"), "win.find-duplicates", None, "edit-copy-symbolic"));
        }
        if dirs == 0 && selection.len() == 2 {
            section.append_item(&item(tr!("Comparar arquivos"), "win.compare-files", None, "edit-find-replace-symbolic"));
        } else if dirs == 0 && selection.len() == 1 {
            section.append_item(&item(tr!("Comparar com…"), "win.compare-files", None, "edit-find-replace-symbolic"));
        }
        menu.append_section(None, &section);

        let section = gio::Menu::new();
        if can(Op::Copy) {
            section.append_item(&item(tr!("Copiar"), "win.copy", Some("<Control>c"), "edit-copy-symbolic"));
        }
        if can(Op::Cut) {
            section.append_item(&item(tr!("Recortar"), "win.cut", Some("<Control>x"), "edit-cut-symbolic"));
        }
        if can(Op::Paste) {
            section.append_item(&item(tr!("Colar"), "win.paste", Some("<Control>v"), "edit-paste-symbolic"));
        }
        let copy_path_label = if selection.len() > 1 { tr!("Copiar caminhos") } else { tr!("Copiar caminho") };
        section.append_item(&item(copy_path_label, "win.copy-path", None, "edit-copy-symbolic"));
        if can(Op::Shelf) {
            section.append_item(&item(tr!("Adicionar à Prateleira"), "win.add-to-shelf", Some("<Control><Shift>b"), "user-bookmarks-symbolic"));
        }
        menu.append_section(None, &section);

        let section = gio::Menu::new();
        if can(Op::Trash) {
            section.append_item(&item(tr!("Mover para a lixeira"), "win.trash", Some("Delete"), "user-trash-symbolic"));
        }
        if can(Op::Delete) {
            section.append_item(&item(tr!("Excluir permanentemente…"), "win.delete", Some("<Shift>Delete"), "edit-delete-symbolic"));
        }
        // Ocultar com ".hidden" (só em pastas deste computador).
        let local = selection.iter().all(|s| s.file.is_native()) && can(Op::Hide);
        let hideable = selection
            .iter()
            .any(|s| !s.info.is_hidden() && !util::file_name(&s.file).starts_with('.'));
        let unhideable = selection
            .iter()
            .any(|s| s.info.is_hidden() && !util::file_name(&s.file).starts_with('.'));
        if local && hideable {
            section.append_item(&item(tr!("Ocultar"), "win.hide-items", None, "view-conceal-symbolic"));
        }
        if local && unhideable {
            section.append_item(&item(tr!("Deixar de ocultar"), "win.unhide-items", None, "view-reveal-symbolic"));
        }
        menu.append_section(None, &section);

        // Submenu "Novo": as opções de criar ficam agrupadas para não
        // encher o menu principal.
        let new_menu = gio::Menu::new();
        match selection {
            // Uma pasta: cria dentro dela, e o texto diz onde. Sem o atalho
            // ao lado, porque Ctrl+Shift+N cria na pasta aberta.
            [one] if one.is_dir() && !can(Op::NewInside) => {}
            [one] if one.is_dir() => {
                let name = one.info.display_name();
                let uri = one.file.uri().to_string().to_variant();
                let entry = gio::MenuItem::new(Some(&tr!("Nova pasta em “{}”", name)), None);
                entry.set_action_and_target_value(Some("win.new-folder-in"), Some(&uri));
                new_menu.append_item(&with_icon(entry, "folder-new-symbolic"));
                let entry = gio::MenuItem::new(Some(&tr!("Novo arquivo em “{}”", name)), None);
                entry.set_action_and_target_value(Some("win.new-file-in"), Some(&uri));
                new_menu.append_item(&with_icon(entry, "document-new-symbolic"));
            }
            _ => {
                if can(Op::NewFolder) {
                    new_menu.append_item(&item(tr!("Nova pasta"), "win.new-folder", Some("<Control><Shift>n"), "folder-new-symbolic"));
                }
                if can(Op::NewFile) {
                    new_menu.append_item(&item(tr!("Novo arquivo"), "win.new-file", None, "document-new-symbolic"));
                }
            }
        }
        if can(Op::MoveToNewFolder) {
            let grouped = gio::Menu::new();
            grouped.append_item(&item(
                &trn!("Nova pasta com seleção ({} item)", "Nova pasta com seleção ({} itens)", selection.len()),
                "win.new-folder-with-selection",
                Some("<Control><Alt>n"),
                "folder-new-symbolic",
            ));
            new_menu.append_section(None, &grouped);
        }

        let section = gio::Menu::new();
        if new_menu.n_items() > 0 {
            section.append_item(&with_icon(
                gio::MenuItem::new_submenu(Some(tr!("Novo")), &new_menu),
                "list-add-symbolic",
            ));
        }
        if can(Op::OpenTerminal) {
            section.append_item(&item(tr!("Abrir no terminal"), "win.open-terminal", None, "utilities-terminal-symbolic"));
        }
        section.append_item(&item(tr!("Propriedades"), "win.properties", Some("<Control>i"), "document-properties-symbolic"));
        menu.append_section(None, &section);
    }

    let popup = gtk::Menu::from_model(&menu);
    // Etiquetas: fileira de bolinhas no fim do menu.
    if !in_trash && can(Op::Tags) {
        if let Some(row) = crate::tags::menu_row(selection.to_vec()) {
            let separator = gtk::SeparatorMenuItem::new();
            separator.show();
            popup.append(&separator);
            popup.append(&row);
            // "Etiquetas…": todas as etiquetas e criar uma nova.
            let edit = gtk::MenuItem::with_label(tr!("Etiquetas…"));
            edit.set_sensitive(crate::tags::why_not(selection).is_none());
            let attach: gtk::Widget = widget.as_ref().clone();
            edit.connect_activate(move |_| util::activate_action(&attach, "edit-tags", None));
            edit.show();
            popup.append(&edit);
        }
    }
    trim_left_margin(&popup);
    popup.set_attach_widget(Some(widget.as_ref()));
    popup.popup_at_pointer(Some(event));
}

/// Prepara um CellRendererText para renomear no próprio lugar. Ao terminar,
/// chama `on_done(caminho da linha, novo nome)`.
/// `renaming_dir` diz se o item sendo renomeado é uma pasta (pastas não têm
/// extensão, então o nome inteiro fica selecionado).
pub fn setup_inline_rename(
    renderer: &gtk::CellRendererText,
    renaming_dir: std::rc::Rc<std::cell::Cell<bool>>,
    on_done: impl Fn(gtk::TreePath, String) + 'static,
) {
    renderer.connect_editing_started(move |_, editable, _| {
        if let Ok(entry) = editable.clone().downcast::<gtk::Entry>() {
            // Seleciona só o nome, sem a extensão.
            let name = entry.text().to_string();
            let count = util::stem_char_count(&name, renaming_dir.get());
            glib::idle_add_local_once(move || {
                entry.select_region(0, count);
            });
        }
    });
    renderer.connect_edited(move |r, path, new_text| {
        r.set_editable(false);
        on_done(path, new_text.to_string());
    });
    renderer.connect_editing_canceled(|r| r.set_editable(false));
}
