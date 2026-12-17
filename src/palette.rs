//! Paleta de comandos (Ctrl+P): digite parte do nome de uma pasta ou de um
//! comando e aperte Enter.
//!
//! - Pastas vêm da memória de pastas (`frecency`): as mais usadas e
//!   recentes primeiro, e também as que estão na pasta pessoal mesmo que
//!   nunca tenham sido abertas.
//! - Comandos são as ações da janela ("Nova pasta", "Mostrar ocultos"...).
//! - Enter abre na aba atual; Ctrl+Enter abre numa aba nova.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::frecency;
use crate::util;

/// Um comando da paleta: rótulo, ação da janela, parâmetro, ícone e
/// palavras extras para a busca.
struct Command {
    label: &'static str,
    action: &'static str,
    target: Option<&'static str>,
    icon: &'static str,
    keywords: &'static str,
}

const COMMANDS: &[Command] = &[
    Command { label: n_!("Nova pasta"), action: "new-folder", target: None, icon: "folder-new-symbolic", keywords: n_!("criar diretorio") },
    Command { label: n_!("Nova pasta com seleção"), action: "new-folder-with-selection", target: None, icon: "folder-new-symbolic", keywords: n_!("agrupar juntar") },
    Command { label: n_!("Novo arquivo"), action: "new-file", target: None, icon: "document-new-symbolic", keywords: n_!("criar documento vazio texto") },
    Command { label: n_!("Copiar caminho"), action: "copy-path", target: None, icon: "edit-copy-symbolic", keywords: n_!("endereco absoluto completo") },
    Command { label: n_!("Nova aba"), action: "new-tab", target: None, icon: "tab-new-symbolic", keywords: "" },
    Command { label: n_!("Nova janela"), action: "new-window", target: None, icon: "window-new-symbolic", keywords: "" },
    Command { label: n_!("Fechar aba"), action: "close-tab", target: None, icon: "window-close-symbolic", keywords: "" },
    Command { label: n_!("Adicionar à Prateleira"), action: "add-to-shelf", target: None, icon: "list-add-symbolic", keywords: n_!("bandeja guardar juntar shelf") },
    Command { label: n_!("Adicionar pasta aos marcadores"), action: "add-bookmark", target: None, icon: "user-bookmarks-symbolic", keywords: n_!("marcador favorito favoritos barra lateral fixar atalho bookmark") },
    Command { label: n_!("Remover pasta dos marcadores"), action: "remove-bookmark", target: None, icon: "user-bookmarks-symbolic", keywords: n_!("marcador favorito favoritos barra lateral tirar desfixar bookmark") },
    Command { label: n_!("Prateleira"), action: "show-shelf", target: None, icon: "user-bookmarks-symbolic", keywords: n_!("mostrar ocultar painel bandeja shelf") },
    Command { label: n_!("Tocar músicas ao selecionar"), action: "autoplay", target: None, icon: "audio-x-generic-symbolic", keywords: n_!("reproducao automatica mp3 audio som player") },
    Command { label: n_!("Arquivos ocultos"), action: "show-hidden", target: None, icon: "view-reveal-symbolic", keywords: n_!("mostrar ocultar escondidos ponto") },
    Command { label: n_!("Painel de pré-visualização"), action: "show-preview", target: None, icon: "view-dual-symbolic", keywords: n_!("mostrar ocultar previa detalhes") },
    Command { label: n_!("Barra lateral"), action: "show-sidebar", target: None, icon: "view-left-pane-symbolic", keywords: n_!("mostrar ocultar") },
    Command { label: n_!("Barra de caminho"), action: "show-pathbar", target: None, icon: "view-continuous-symbolic", keywords: n_!("mostrar ocultar") },
    Command { label: n_!("Barra de status"), action: "show-statusbar", target: None, icon: "view-continuous-symbolic", keywords: n_!("mostrar ocultar") },
    Command { label: n_!("Ícones no menu de contexto"), action: "menu-icons", target: None, icon: "view-list-symbolic", keywords: n_!("icones menu contexto botao direito") },
    Command { label: n_!("Calcular tamanho das pastas"), action: "folder-sizes", target: None, icon: "drive-harddisk-symbolic", keywords: n_!("espaco") },
    Command { label: n_!("Ver como ícones"), action: "view-mode", target: Some("icons"), icon: "view-grid-symbolic", keywords: n_!("visualizacao exibir") },
    Command { label: n_!("Ver como lista"), action: "view-mode", target: Some("list"), icon: "view-list-symbolic", keywords: n_!("visualizacao exibir") },
    Command { label: n_!("Ver como colunas"), action: "view-mode", target: Some("columns"), icon: "view-column-symbolic", keywords: n_!("visualizacao exibir") },
    Command { label: n_!("Ver como galeria"), action: "view-mode", target: Some("gallery"), icon: "view-paged-symbolic", keywords: n_!("visualizacao exibir fotos") },
    Command { label: n_!("Buscar nesta pasta"), action: "find", target: None, icon: "edit-find-symbolic", keywords: n_!("procurar pesquisar") },
    Command { label: n_!("Ir para pasta…"), action: "go-to-folder", target: None, icon: "go-jump-symbolic", keywords: n_!("caminho digitar") },
    Command { label: n_!("Sobre o Colunas"), action: "about", target: None, icon: "help-about-symbolic", keywords: n_!("versao creditos licenca autor") },
    Command { label: n_!("Conectar a servidor…"), action: "connect-server", target: None, icon: "network-server-symbolic", keywords: n_!("rede smb sftp ftp webdav ssh windows") },
    Command { label: n_!("Abrir no terminal"), action: "open-terminal", target: None, icon: "utilities-terminal-symbolic", keywords: n_!("console shell") },
    Command { label: n_!("Renomear…"), action: "rename", target: None, icon: "document-edit-symbolic", keywords: n_!("nome lote varios") },
    Command { label: n_!("Duplicar"), action: "duplicate", target: None, icon: "edit-copy-symbolic", keywords: n_!("copia") },
    Command { label: n_!("Comparar pastas…"), action: "compare-folders", target: None, icon: "edit-find-replace-symbolic", keywords: n_!("diferenca diferencas sincronizar backup pendrive copia igual") },
    Command { label: n_!("Comparar arquivos…"), action: "compare-files", target: None, icon: "edit-find-replace-symbolic", keywords: n_!("diff diferenca diferencas linhas texto codigo meld") },
    Command { label: n_!("Achar arquivos duplicados…"), action: "find-duplicates", target: None, icon: "edit-copy-symbolic", keywords: n_!("duplicados repetidos copias iguais liberar espaco limpar") },
    Command { label: n_!("Comprimir em…"), action: "compress", target: None, icon: "package-x-generic-symbolic", keywords: n_!("compactar zip tar gz bz2 xz") },
    Command { label: n_!("Extrair aqui"), action: "extract", target: None, icon: "package-x-generic-symbolic", keywords: n_!("descompactar descomprimir unzip zip tar gz rar 7z") },
    Command { label: n_!("Copiar"), action: "copy", target: None, icon: "edit-copy-symbolic", keywords: "" },
    Command { label: n_!("Recortar"), action: "cut", target: None, icon: "edit-cut-symbolic", keywords: n_!("mover") },
    Command { label: n_!("Colar"), action: "paste", target: None, icon: "edit-paste-symbolic", keywords: "" },
    Command { label: n_!("Mover para a lixeira"), action: "trash", target: None, icon: "user-trash-symbolic", keywords: n_!("apagar excluir deletar remover") },
    Command { label: n_!("Excluir permanentemente…"), action: "delete", target: None, icon: "edit-delete-symbolic", keywords: n_!("apagar excluir deletar remover definitivo shift") },
    Command { label: n_!("Esvaziar Lixeira…"), action: "empty-trash", target: None, icon: "user-trash-full-symbolic", keywords: n_!("apagar limpar") },
    Command { label: n_!("Operações de arquivo"), action: "show-operations", target: None, icon: "emblem-synchronizing-symbolic", keywords: n_!("fila progresso copias pausar velocidade transferencias") },
    Command { label: n_!("Histórico de operações"), action: "show-history", target: None, icon: "document-open-recent-symbolic", keywords: n_!("log registro historico operacoes copias feito") },
    Command { label: n_!("Etiquetas…"), action: "edit-tags", target: None, icon: "tag-symbolic", keywords: n_!("etiquetas tags cores marcar criar nova") },
    Command { label: n_!("Gerenciar etiquetas…"), action: "manage-tags", target: None, icon: "preferences-system-symbolic", keywords: n_!("etiquetas tags cores renomear excluir ordem atalhos criar") },
    Command { label: n_!("Tirar todas as etiquetas"), action: "clear-tags", target: None, icon: "edit-clear-symbolic", keywords: n_!("etiquetas tags cores remover limpar marcacao") },
    Command { label: n_!("Propriedades"), action: "properties", target: None, icon: "document-properties-symbolic", keywords: n_!("informacoes detalhes permissoes") },
    Command { label: n_!("Desfazer"), action: "undo", target: None, icon: "edit-undo-symbolic", keywords: n_!("voltar") },
    Command { label: n_!("Refazer"), action: "redo", target: None, icon: "edit-redo-symbolic", keywords: "" },
    Command { label: n_!("Pasta pessoal"), action: "go-home", target: None, icon: "user-home-symbolic", keywords: n_!("inicio home casa") },
    Command { label: n_!("Lixeira"), action: "go-to-uri", target: Some("trash:///"), icon: "user-trash-symbolic", keywords: n_!("abrir") },
    Command { label: n_!("Recentes"), action: "go-to-uri", target: Some("recent:///"), icon: "document-open-recent-symbolic", keywords: n_!("abrir ultimos usados") },
];

/// O que cada linha da lista faz.
enum Entry {
    Folder(PathBuf),
    /// Caminho digitado ("~/Documentos/x" ou "/etc").
    Typed(String),
    Command(usize),
    /// Ligar/desligar uma etiqueta nos itens selecionados.
    Tag(String),
}

pub struct Palette {
    popover: gtk::Popover,
    entry: gtk::SearchEntry,
    list: gtk::ListBox,
    entries: RefCell<Vec<Entry>>,
    window: gtk::ApplicationWindow,
    me: Weak<Palette>,
}

impl Palette {
    /// `anchor`: widget de onde a paleta "sai" (o conteúdo da janela).
    pub fn new(window: &gtk::ApplicationWindow, anchor: &impl IsA<gtk::Widget>) -> Rc<Self> {
        let popover = gtk::Popover::new(Some(anchor));
        popover.set_position(gtk::PositionType::Bottom);

        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some(tr!("Pasta ou comando…")));
        entry.set_width_chars(48);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Browse);
        list.set_activate_on_single_click(true);
        let placeholder = gtk::Label::new(Some(tr!(
            "Digite parte do nome de uma pasta ou de um comando.\n\
             Enter abre aqui; Ctrl+Enter abre numa aba nova."
        )));
        placeholder.style_context().add_class("dim-label");
        placeholder.set_justify(gtk::Justification::Center);
        placeholder.set_margin_top(18);
        placeholder.set_margin_bottom(18);
        placeholder.show();
        list.set_placeholder(Some(&placeholder));
        list.set_header_func(Some(Box::new(|row, before| {
            let kind = row.widget_name();
            let previous = before.map(|b| b.widget_name());
            if previous.as_deref() == Some(kind.as_str()) {
                row.set_header(None::<&gtk::Widget>);
                return;
            }
            let title = match kind.as_str() {
                "pasta" => tr!("Pastas"),
                "comando" => tr!("Comandos"),
                _ => "",
            };
            let label = gtk::Label::new(None);
            label.set_markup(&format!("<small><b>{title}</b></small>"));
            label.set_xalign(0.0);
            label.set_margin_start(10);
            label.set_margin_top(if before.is_some() { 8 } else { 4 });
            label.set_margin_bottom(2);
            label.style_context().add_class("dim-label");
            label.show();
            row.set_header(Some(&label));
        })));

        let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(420);
        scroller.set_min_content_height(60);
        scroller.add(&list);
        list.set_adjustment(Some(&scroller.vadjustment()));

        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.set_margin_start(6);
        content.set_margin_end(6);
        content.set_margin_top(6);
        content.set_margin_bottom(6);
        content.pack_start(&entry, false, false, 0);
        content.pack_start(&scroller, true, true, 0);
        content.show_all();
        popover.add(&content);

        let palette = Rc::new_cyclic(|me| Palette {
            popover,
            entry,
            list,
            entries: RefCell::new(Vec::new()),
            window: window.clone(),
            me: me.clone(),
        });
        palette.connect_signals();
        palette
    }

    fn connect_signals(&self) {
        let weak = self.me.clone();
        self.entry.connect_search_changed(move |_| {
            if let Some(p) = weak.upgrade() {
                p.refresh();
            }
        });
        let weak = self.me.clone();
        self.entry.connect_stop_search(move |_| {
            if let Some(p) = weak.upgrade() {
                p.popover.popdown();
            }
        });
        // Setas mudam a linha escolhida sem tirar o cursor do campo.
        let weak = self.me.clone();
        self.entry.connect_key_press_event(move |_, event| {
            use gdk::keys::constants as key;
            let Some(p) = weak.upgrade() else { return glib::Propagation::Proceed };
            let k = event.keyval();
            let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
            if k == key::Down || k == key::Up || k == key::Page_Down || k == key::Page_Up {
                let step = match k {
                    key::Down => 1,
                    key::Up => -1,
                    key::Page_Down => 6,
                    _ => -6,
                };
                p.move_selection(step);
                return glib::Propagation::Stop;
            }
            if k == key::Return || k == key::KP_Enter || k == key::ISO_Enter {
                if let Some(row) = p.list.selected_row() {
                    p.activate(row.index(), ctrl);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak = self.me.clone();
        self.list.connect_row_activated(move |_, row| {
            if let Some(p) = weak.upgrade() {
                let ctrl = gtk::current_event_state()
                    .map(|s| s.contains(gdk::ModifierType::CONTROL_MASK))
                    .unwrap_or(false);
                p.activate(row.index(), ctrl);
            }
        });
    }

    /// Chamado quando a paleta fecha (antes de o comando escolhido rodar).
    pub fn connect_closed(&self, f: impl Fn() + 'static) {
        self.popover.connect_closed(move |_| f());
    }

    pub fn show(&self) {
        // Aponta para o centro da parte de cima do conteúdo.
        if let Some(anchor) = self.popover.relative_to() {
            let width = anchor.allocated_width();
            self.popover
                .set_pointing_to(&gdk::Rectangle::new(width / 2, 0, 1, 1));
        }
        self.entry.set_text("");
        self.refresh();
        self.popover.popup();
        self.entry.grab_focus();
        // O índice da pasta pessoal fica pronto numa thread; quando chegar,
        // atualiza a lista (se a paleta ainda estiver aberta).
        let weak = self.me.clone();
        frecency::refresh_index(move || {
            if let Some(p) = weak.upgrade() {
                if p.popover.is_visible() {
                    p.refresh();
                }
            }
        });
    }

    fn move_selection(&self, step: i32) {
        let count = self.entries.borrow().len() as i32;
        if count == 0 {
            return;
        }
        let current = self.list.selected_row().map(|r| r.index()).unwrap_or(0);
        let next = (current + step).clamp(0, count - 1);
        if let Some(row) = self.list.row_at_index(next) {
            self.list.select_row(Some(&row));
            // Rola a lista até a linha escolhida.
            if let Some(adj) = self.list.adjustment() {
                let alloc = row.allocation();
                let top = alloc.y() as f64;
                let bottom = (alloc.y() + alloc.height()) as f64;
                if top < adj.value() {
                    adj.set_value(top);
                } else if bottom > adj.value() + adj.page_size() {
                    adj.set_value(bottom - adj.page_size());
                }
            }
        }
    }

    /// Refaz a lista de resultados com o texto atual.
    fn refresh(&self) {
        for child in self.list.children() {
            self.list.remove(&child);
        }
        let query = self.entry.text().to_string();
        let trimmed = query.trim();
        let mut entries = Vec::new();

        // Caminho digitado: oferece ir direto para ele.
        if trimmed.starts_with('/') || trimmed.starts_with('~') {
            entries.push(Entry::Typed(trimmed.to_string()));
        }

        let folder_limit = if trimmed.is_empty() { 10 } else { 8 };
        for c in frecency::find(trimmed, folder_limit) {
            entries.push(Entry::Folder(c.path));
        }
        if !trimmed.is_empty() {
            for index in self.matching_commands(trimmed).into_iter().take(6) {
                entries.push(Entry::Command(index));
            }
            for name in matching_tags(trimmed) {
                entries.push(Entry::Tag(name));
            }
        }

        for e in &entries {
            let row = self.build_row(e);
            self.list.add(&row);
        }
        self.list.show_all();
        if let Some(first) = self.list.row_at_index(0) {
            self.list.select_row(Some(&first));
        }
        *self.entries.borrow_mut() = entries;
    }

    /// Comandos que combinam com o texto, melhores primeiro. Só aparecem os
    /// que podem ser usados agora (ex.: "Refazer" só se houver o que refazer).
    fn matching_commands(&self, query: &str) -> Vec<usize> {
        let terms: Vec<String> = util::fold_for_search(query)
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (i, cmd) in COMMANDS.iter().enumerate() {
            let enabled = self
                .window
                .lookup_action(cmd.action)
                .map(|a| a.is_enabled())
                .unwrap_or(false);
            if !enabled {
                continue;
            }
            let label = util::fold_for_search(crate::i18n::tr(cmd.label));
            let haystack = format!("{label} {}", util::fold_for_search(crate::i18n::tr(cmd.keywords)));
            if !terms.iter().all(|t| haystack.contains(t.as_str())) {
                continue;
            }
            let first = terms.first().map(String::as_str).unwrap_or("");
            let score = if label.starts_with(first) {
                3
            } else if label.split_whitespace().any(|w| w.starts_with(first)) {
                2
            } else {
                1
            };
            scored.push((score, i));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).collect()
    }

    fn build_row(&self, entry: &Entry) -> gtk::ListBoxRow {
        // Etiquetas têm uma bolinha colorida no lugar do ícone.
        let mut dot: Option<gtk::cairo::Surface> = None;
        let (kind, icon, title, subtitle, accel) = match entry {
            Entry::Folder(path) if *path == glib::home_dir() => (
                "pasta",
                folder_icon(path),
                tr!("Pasta pessoal").to_string(),
                "~".to_string(),
                String::new(),
            ),
            Entry::Folder(path) => (
                "pasta",
                folder_icon(path),
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| frecency::display_path(path)),
                path.parent().map(frecency::display_path).unwrap_or_default(),
                String::new(),
            ),
            Entry::Typed(text) => (
                "pasta",
                "go-jump-symbolic".to_string(),
                tr!("Ir para {}", text),
                tr!("Caminho digitado").to_string(),
                String::new(),
            ),
            Entry::Command(i) => {
                let cmd = &COMMANDS[*i];
                (
                    "comando",
                    cmd.icon.to_string(),
                    crate::i18n::tr(cmd.label).to_string(),
                    self.command_state(cmd),
                    self.accel_label(cmd),
                )
            }
            Entry::Tag(name) => {
                let tags = crate::tags::all();
                let position = tags.iter().position(|t| &t.name == name);
                let color = position.map(|i| tags[i].color).unwrap_or(crate::tags::Color::None);
                dot = crate::tags::dot_surface(color, 24, self.window.scale_factor(), (0.55, 0.55, 0.58));
                let accel = match position {
                    Some(i) if i < 7 => self.accel_for(&format!("win.tag-{}", i + 1)),
                    _ => String::new(),
                };
                (
                    "comando",
                    String::new(),
                    tr!("Etiqueta: {}", name),
                    tr!("Pôr ou tirar nos itens selecionados").to_string(),
                    accel,
                )
            }
        };

        let row = gtk::ListBoxRow::new();
        row.set_widget_name(kind);
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hbox.set_margin_start(10);
        hbox.set_margin_end(10);
        hbox.set_margin_top(4);
        hbox.set_margin_bottom(4);

        // Nem todo tema tem todos os ícones: o GTK usa o primeiro que achar.
        let fallback = if kind == "pasta" { "folder" } else { "system-run-symbolic" };
        let image = match &dot {
            Some(surface) => gtk::Image::from_surface(Some(surface)),
            None => {
                let icon = gio::ThemedIcon::from_names(&[icon.as_str(), fallback]);
                gtk::Image::from_gicon(&icon, gtk::IconSize::LargeToolbar)
            }
        };
        hbox.pack_start(&image, false, false, 0);

        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let title_label = gtk::Label::new(Some(&title));
        title_label.set_xalign(0.0);
        title_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        texts.pack_start(&title_label, false, false, 0);
        if !subtitle.is_empty() {
            let sub = gtk::Label::new(None);
            sub.set_markup(&format!("<small>{}</small>", glib::markup_escape_text(&subtitle)));
            sub.set_xalign(0.0);
            sub.set_ellipsize(gtk::pango::EllipsizeMode::Start);
            sub.style_context().add_class("dim-label");
            texts.pack_start(&sub, false, false, 0);
        }
        hbox.pack_start(&texts, true, true, 0);

        if !accel.is_empty() {
            let accel_label = gtk::Label::new(Some(&accel));
            accel_label.style_context().add_class("dim-label");
            hbox.pack_end(&accel_label, false, false, 0);
        }
        row.add(&hbox);
        row
    }

    /// "Ligado"/"Desligado" para comandos que ligam e desligam algo.
    fn command_state(&self, cmd: &Command) -> String {
        if cmd.target.is_some() {
            return String::new();
        }
        let state = self
            .window
            .lookup_action(cmd.action)
            .and_then(|a| a.state())
            .and_then(|s| s.get::<bool>());
        match state {
            Some(true) => tr!("Ligado").to_string(),
            Some(false) => tr!("Desligado").to_string(),
            None => String::new(),
        }
    }

    /// Atalho de teclado do comando, do jeito que o GTK mostra ("Ctrl+T").
    fn accel_label(&self, cmd: &Command) -> String {
        let detailed = match cmd.target {
            Some(t) => format!("win.{}::{t}", cmd.action),
            None => format!("win.{}", cmd.action),
        };
        self.accel_for(&detailed)
    }

    fn accel_for(&self, detailed: &str) -> String {
        // Os que o usuário pode mudar (inclusive os das listas, como Ctrl+C).
        if crate::keymap::by_action(detailed).is_some() {
            return crate::keymap::label(detailed);
        }
        let Some(app) = self.window.application() else { return String::new() };
        let accels = app.accels_for_action(detailed);
        let Some(first) = accels.first() else { return String::new() };
        let (key, mods) = gtk::accelerator_parse(first);
        gtk::accelerator_get_label(key, mods)
            .map(|s| s.to_string())
            .unwrap_or_default()
    }

    fn activate(&self, index: i32, new_tab: bool) {
        let target = {
            let entries = self.entries.borrow();
            match entries.get(index.max(0) as usize) {
                Some(Entry::Folder(path)) => Target::Folder(gio::File::for_path(path)),
                Some(Entry::Typed(text)) => Target::Folder(gio::File::for_path(expand_tilde(text))),
                Some(Entry::Command(i)) => Target::Command(*i),
                Some(Entry::Tag(name)) => Target::Tag(name.clone()),
                None => return,
            }
        };
        match target {
            Target::Folder(file) => {
                // A pasta pode ter sido apagada ou renomeada desde a visita.
                if let Some(path) = file.path() {
                    if !path.is_dir() {
                        frecency::forget(&path);
                        self.refresh();
                        return;
                    }
                }
                self.popover.popdown();
                let uri = file.uri().to_string().to_variant();
                let action = if new_tab { "open-in-new-tab" } else { "go-to-uri" };
                util::activate_action(&self.window, action, Some(&uri));
            }
            Target::Command(i) => {
                self.popover.popdown();
                let cmd = &COMMANDS[i];
                let window = self.window.clone();
                // Depois que a paleta fecha, para o foco voltar às listas
                // (comandos como "Renomear" dependem dele).
                glib::idle_add_local_once(move || {
                    let param = cmd.target.map(|t| t.to_variant());
                    util::activate_action(&window, cmd.action, param.as_ref());
                });
            }
            Target::Tag(name) => {
                self.popover.popdown();
                let window = self.window.clone();
                glib::idle_add_local_once(move || {
                    util::activate_action(&window, "toggle-tag", Some(&name.to_variant()));
                });
            }
        }
    }
}

enum Target {
    Folder(gio::File),
    Command(usize),
    Tag(String),
}

/// Etiquetas que combinam com o texto ("etiq", "verm", "etiqueta azul"...),
/// na ordem da lista.
fn matching_tags(query: &str) -> Vec<String> {
    let terms: Vec<String> = util::fold_for_search(query)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let keywords = util::fold_for_search(tr!("etiqueta etiquetas tag marcar cor"));
    crate::tags::all()
        .into_iter()
        .filter(|tag| {
            let name = util::fold_for_search(&tag.name);
            // Pelo nome vale qualquer pedaço; pelas palavras-chave, só o começo
            // de uma palavra com 3 letras ou mais (senão "a" traria todas).
            terms.iter().all(|t| {
                name.contains(t.as_str())
                    || (t.chars().count() >= 3 && keywords.split_whitespace().any(|w| w.starts_with(t.as_str())))
            })
        })
        .map(|tag| tag.name)
        .collect()
}

fn expand_tilde(text: &str) -> PathBuf {
    if text == "~" {
        return glib::home_dir();
    }
    match text.strip_prefix("~/") {
        Some(rest) => glib::home_dir().join(rest),
        None => PathBuf::from(text),
    }
}

/// Ícone da pasta: as pastas especiais (Documentos, Downloads...) têm o seu.
fn folder_icon(path: &std::path::Path) -> String {
    if path == glib::home_dir() {
        return "user-home".to_string();
    }
    let specials = [
        (glib::UserDirectory::Desktop, "user-desktop"),
        (glib::UserDirectory::Documents, "folder-documents"),
        (glib::UserDirectory::Downloads, "folder-download"),
        (glib::UserDirectory::Music, "folder-music"),
        (glib::UserDirectory::Pictures, "folder-pictures"),
        (glib::UserDirectory::Videos, "folder-videos"),
        (glib::UserDirectory::Templates, "folder-templates"),
        (glib::UserDirectory::PublicShare, "folder-publicshare"),
    ];
    for (dir, icon) in specials {
        if glib::user_special_dir(dir).as_deref() == Some(path) {
            return icon.to_string();
        }
    }
    "folder".to_string()
}
