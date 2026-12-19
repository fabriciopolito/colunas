//! Uma aba do navegador de arquivos: as três visualizações (Ícones, Lista,
//! Colunas), a lista de resultados da busca, a barra de caminho, a barra de
//! status e o histórico de navegação (Voltar/Avançar).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::column_view::ColumnView;
use crate::file_ops;
use crate::folder_view::{FolderView, Mode};
use crate::item_view::Selected;
use crate::pathbar::PathBar;
use crate::preview;
use crate::search;
use crate::search_filters::FilterBar;
use crate::transition::{Direction, Slide};
use crate::util;

/// Resultados de busca mostrados por vez (a cada 60 ms).
const RESULTS_PER_TICK: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Icons,
    List,
    Columns,
    Gallery,
}

impl ViewMode {
    pub fn id(self) -> &'static str {
        match self {
            ViewMode::Icons => "icons",
            ViewMode::List => "list",
            ViewMode::Columns => "columns",
            ViewMode::Gallery => "gallery",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "icons" => Some(ViewMode::Icons),
            "list" => Some(ViewMode::List),
            "columns" => Some(ViewMode::Columns),
            "gallery" => Some(ViewMode::Gallery),
            _ => None,
        }
    }
}

/// Na visualização em colunas, onde começar as colunas ao ir para uma pasta.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ColumnStart {
    /// Mantém a primeira coluna se a pasta está dentro dela (Voltar,
    /// barra de caminho, Ctrl+L...); senão, começa na pasta.
    Auto,
    /// Começa na pasta (ex.: clique na barra lateral).
    Here,
    /// Desde a base da pasta, com cada passo selecionado (ex.: aberta pelo
    /// terminal ou reaberta da última sessão).
    Reveal,
}

pub struct Tab {
    /// Conteúdo da aba (vai dentro do Notebook da janela).
    pub widget: gtk::Box,
    stack: gtk::Stack,
    pub columns: Rc<ColumnView>,
    list: Rc<FolderView>,
    icons: Rc<FolderView>,
    gallery: Rc<FolderView>,
    pathbar: Rc<PathBar>,
    /// Alterna entre a barra de caminho e o campo "digitar caminho" (Ctrl+L).
    path_stack: gtk::Stack,
    /// Linha da barra de caminho: o caminho e, à direita, o selo do projeto Git.
    path_row: gtk::Box,
    git_badge: crate::git_panel::Badge,
    /// Projeto Git da pasta aberta (achado fora da interface).
    git: RefCell<Option<crate::git::Repo>>,
    /// Conta as procuras: uma procura antiga não muda o selo.
    git_gen: Cell<u64>,
    location_entry: gtk::Entry,
    status: gtk::Label,
    /// Texto da orelha da aba.
    pub label: gtk::Label,
    preview_holder: gtk::Box,
    show_preview: Cell<bool>,
    preview_pending: Cell<bool>,
    path_separator: gtk::Separator,
    status_separator: gtk::Separator,
    trash_bar: gtk::InfoBar,
    slide: Rc<Slide>,
    /// Há um deslizar esperando a pasta nova ficar pronta.
    slide_pending: Cell<bool>,
    /// Direção imposta por Voltar/Avançar.
    forced_direction: Cell<Option<Direction>>,

    search_view: Rc<FolderView>,
    search: RefCell<Option<search::Search>>,
    search_query: RefCell<String>,
    searching: Cell<bool>,
    /// Barra de filtros da busca (tipo, tamanho, data, regex).
    filters: Rc<FilterBar>,
    /// Conta as buscas: uma busca antiga para de entregar resultados.
    search_gen: Cell<u64>,
    /// Mostrando os itens de uma etiqueta (clicada na barra lateral). Usa a
    /// mesma lista dos resultados da busca.
    tag_view: RefCell<Option<String>>,
    tag_refresh_scheduled: Cell<bool>,

    mode: Cell<ViewMode>,
    show_hidden: Cell<bool>,
    /// Pasta atual (a que aparece na barra de caminho).
    current: RefCell<Option<gio::File>>,
    back: RefCell<Vec<gio::File>>,
    forward: RefCell<Vec<gio::File>>,
    /// Destino de uma navegação em andamento. Enquanto ela não termina, as
    /// pastas intermediárias não entram no histórico.
    expected: RefCell<Option<gio::File>>,

    state_changed: RefCell<Option<Rc<dyn Fn()>>>,
    selection_changed: RefCell<Option<Rc<dyn Fn()>>>,
    me: Weak<Tab>,
}

impl Tab {
    pub fn new(mode: ViewMode, show_hidden: bool, column_width: i32) -> Rc<Self> {
        let columns = ColumnView::new();
        columns.set_default_width(column_width);
        let list = FolderView::new(Mode::List);
        let icons = FolderView::new(Mode::Icons);
        let gallery = FolderView::new(Mode::Gallery);
        let search_view = FolderView::new(Mode::Search);
        let pathbar = PathBar::new();

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::None);
        // Mede só a visualização visível. (Por padrão o GTK mede todas, e uma
        // visualização escondida com milhares de ícones deixava tudo lento.)
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);
        stack.add_named(&icons.widget, ViewMode::Icons.id());
        stack.add_named(&list.widget, ViewMode::List.id());
        stack.add_named(&columns.widget, ViewMode::Columns.id());
        stack.add_named(&gallery.widget, ViewMode::Gallery.id());
        stack.add_named(&search_view.widget, "search");

        // Campo para digitar um caminho (Ctrl+L), no lugar da barra de caminho.
        let location_entry = gtk::Entry::new();
        location_entry.set_placeholder_text(Some(tr!("Digite um caminho, ex.: ~/Documentos")));
        location_entry.set_margin_start(6);
        location_entry.set_margin_end(6);
        location_entry.set_margin_top(3);
        location_entry.set_margin_bottom(3);
        let path_stack = gtk::Stack::new();
        path_stack.add_named(&pathbar.widget, "bar");
        path_stack.add_named(&location_entry, "entry");
        path_stack.set_vhomogeneous(false);
        let git_badge = crate::git_panel::Badge::new();
        let path_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        path_row.pack_start(&path_stack, true, true, 0);
        path_row.pack_end(&git_badge.widget, false, false, 0);

        // Barra de status: "12 itens, 35,2 GB livres"
        let status = gtk::Label::new(None);
        status.set_margin_top(3);
        status.set_margin_bottom(3);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.style_context().add_class("dim-label");

        // Painel de pré-visualização à direita (Ícones e Lista, Ctrl+Shift+P).
        let preview_holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        preview_holder.set_size_request(280, -1);
        let content_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        // Efeito de deslizar ao entrar/voltar de pastas (por cima da pilha).
        let (slide, slide_overlay) = Slide::new(&stack);
        content_paned.pack1(&slide_overlay, true, false);
        content_paned.pack2(&preview_holder, false, false);

        let path_separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        let status_separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        // Faixa da Lixeira: Colocar de volta / Esvaziar.
        let trash_bar = gtk::InfoBar::new();
        trash_bar.set_message_type(gtk::MessageType::Other);
        let trash_label = gtk::Label::new(None);
        trash_label.set_markup(tr!("<b>Lixeira</b>"));
        trash_label.set_xalign(0.0);
        trash_bar.content_area().add(&trash_label);
        let restore_button = gtk::Button::with_label(tr!("Colocar de volta"));
        restore_button.set_action_name(Some("win.restore"));
        trash_bar.add_action_widget(&restore_button, gtk::ResponseType::None);
        let empty_button = gtk::Button::with_label(tr!("Esvaziar Lixeira…"));
        empty_button.set_action_name(Some("win.empty-trash"));
        trash_bar.add_action_widget(&empty_button, gtk::ResponseType::None);

        let filters = FilterBar::new();

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 0);
        widget.pack_start(&trash_bar, false, false, 0);
        widget.pack_start(&filters.widget, false, false, 0);
        widget.pack_start(&content_paned, true, true, 0);
        widget.pack_start(&path_separator, false, false, 0);
        widget.pack_start(&path_row, false, false, 0);
        widget.pack_start(&status_separator, false, false, 0);
        widget.pack_start(&status, false, false, 0);

        let tab = Rc::new_cyclic(|me| Tab {
            widget,
            stack,
            columns,
            list,
            icons,
            gallery,
            pathbar,
            path_stack,
            path_row,
            git_badge,
            git: RefCell::new(None),
            git_gen: Cell::new(0),
            location_entry,
            status,
            label: gtk::Label::new(None),
            preview_holder,
            show_preview: Cell::new(false),
            preview_pending: Cell::new(false),
            path_separator,
            status_separator,
            trash_bar,
            slide,
            slide_pending: Cell::new(false),
            forced_direction: Cell::new(None),
            search_view,
            search: RefCell::new(None),
            search_query: RefCell::new(String::new()),
            searching: Cell::new(false),
            filters,
            search_gen: Cell::new(0),
            tag_view: RefCell::new(None),
            tag_refresh_scheduled: Cell::new(false),
            mode: Cell::new(mode),
            show_hidden: Cell::new(show_hidden),
            current: RefCell::new(None),
            back: RefCell::new(Vec::new()),
            forward: RefCell::new(Vec::new()),
            expected: RefCell::new(None),
            state_changed: RefCell::new(None),
            selection_changed: RefCell::new(None),
            me: me.clone(),
        });
        tab.columns.set_show_hidden(show_hidden);
        tab.list.set_show_hidden(show_hidden);
        tab.icons.set_show_hidden(show_hidden);
        tab.gallery.set_show_hidden(show_hidden);
        tab.connect_views();
        tab.setup_location_entry();
        tab.widget.show_all();
        tab.stack.set_visible_child_name(mode.id());
        tab.path_stack.set_visible_child_name("bar");
        tab.preview_holder.set_no_show_all(true);
        tab.preview_holder.hide();
        tab.trash_bar.set_no_show_all(true);
        tab.trash_bar.hide();
        // Mostrando uma etiqueta: um item que ganhou ou perdeu essa etiqueta
        // entra ou sai da lista.
        let weak = tab.me.clone();
        crate::tags::connect_changed(move |_, _| {
            let Some(this) = weak.upgrade() else { return false };
            if this.tag_view.borrow().is_some() && !this.tag_refresh_scheduled.replace(true) {
                let weak = this.me.clone();
                glib::idle_add_local_once(move || {
                    let Some(this) = weak.upgrade() else { return };
                    this.tag_refresh_scheduled.set(false);
                    let name = this.tag_view.borrow().clone();
                    if let Some(name) = name {
                        this.show_tag(&name);
                    }
                });
            }
            true
        });
        tab
    }

    /// Chamado quando muda algo que a janela mostra (título, Voltar...).
    pub fn connect_state_changed<F: Fn() + 'static>(&self, f: F) {
        *self.state_changed.borrow_mut() = Some(Rc::new(f));
    }

    pub fn connect_selection_changed<F: Fn() + 'static>(&self, f: F) {
        *self.selection_changed.borrow_mut() = Some(Rc::new(f));
    }

    fn emit_state_changed(&self) {
        let cb = self.state_changed.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn emit_selection_changed(&self) {
        self.schedule_preview();
        let cb = self.selection_changed.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn current(&self) -> Option<gio::File> {
        self.current.borrow().clone()
    }

    pub fn title(&self) -> String {
        if let Some(name) = self.tag_view.borrow().as_ref() {
            return tr!("Etiqueta: {}", name);
        }
        self.current()
            .map(|d| util::friendly_dir_name(&d))
            .unwrap_or_else(|| "Colunas".to_string())
    }

    pub fn can_go_back(&self) -> bool {
        // Mostrando uma etiqueta, Voltar volta para a pasta.
        self.tag_view.borrow().is_some() || !self.back.borrow().is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.borrow().is_empty()
    }

    pub fn mode(&self) -> ViewMode {
        self.mode.get()
    }

    fn connect_views(&self) {
        // Ctrl+roda em qualquer visualização: o mesmo caminho do Ctrl+mais/menos.
        for view in [&self.list, &self.icons, &self.search_view] {
            let weak = self.me.clone();
            view.connect_zoom_requested(move |step| {
                if let Some(this) = weak.upgrade() {
                    this.zoom(step);
                }
            });
        }
        let weak = self.me.clone();
        self.columns.connect_zoom_requested(move |step| {
            if let Some(this) = weak.upgrade() {
                this.zoom(step);
            }
        });

        // Barra de caminho
        let weak = self.me.clone();
        self.pathbar.connect_clicked(move |file| {
            if let Some(this) = weak.upgrade() {
                this.navigate_to(file, None, true, false);
            }
        });

        // Colunas: a pasta atual muda conforme o usuário seleciona pastas.
        let weak = self.me.clone();
        self.columns.connect_location_changed(move |dir, count| {
            if let Some(this) = weak.upgrade() {
                this.on_view_location(ViewMode::Columns, dir, count);
            }
        });
        let weak = self.me.clone();
        self.columns.connect_rename_requested(move |file, name| {
            if let Some(this) = weak.upgrade() {
                this.rename(file, name);
            }
        });
        let weak = self.me.clone();
        self.columns.connect_selection_changed(move || {
            if let Some(this) = weak.upgrade() {
                this.emit_selection_changed();
            }
        });

        // Um filtro da busca mudou: refaz a busca.
        let weak = self.me.clone();
        self.filters.connect_changed(move || {
            if let Some(this) = weak.upgrade() {
                this.refilter();
            }
        });

        // Resultados da busca: abrir uma pasta sai da busca e vai até ela.
        let weak = self.me.clone();
        self.search_view.connect_navigate(move |dir, select| {
            if let Some(this) = weak.upgrade() {
                this.navigate_to(dir, select, true, false);
            }
        });
        let weak = self.me.clone();
        self.search_view.connect_rename_requested(move |file, name| {
            if let Some(this) = weak.upgrade() {
                this.rename(file, name);
            }
        });
        let weak = self.me.clone();
        self.search_view.connect_selection_changed(move || {
            if let Some(this) = weak.upgrade() {
                this.emit_selection_changed();
            }
        });

        // Lista e Ícones
        for (view, mode) in [
            (&self.list, ViewMode::List),
            (&self.icons, ViewMode::Icons),
            (&self.gallery, ViewMode::Gallery),
        ] {
            let weak = self.me.clone();
            view.connect_loaded(move |dir, count| {
                if let Some(this) = weak.upgrade() {
                    this.on_view_location(mode, dir, count);
                }
            });
            let weak = self.me.clone();
            view.connect_navigate(move |dir, select| {
                if let Some(this) = weak.upgrade() {
                    this.navigate_to(dir, select, true, false);
                }
            });
            let weak = self.me.clone();
            view.connect_rename_requested(move |file, name| {
                if let Some(this) = weak.upgrade() {
                    this.rename(file, name);
                }
            });
            let weak = self.me.clone();
            view.connect_selection_changed(move || {
                if let Some(this) = weak.upgrade() {
                    this.emit_selection_changed();
                }
            });
        }
    }

    fn folder_view(&self, mode: ViewMode) -> Option<&Rc<FolderView>> {
        match mode {
            ViewMode::List => Some(&self.list),
            ViewMode::Icons => Some(&self.icons),
            ViewMode::Gallery => Some(&self.gallery),
            ViewMode::Columns => None,
        }
    }

    // ------------------------------------------------------------------
    // Navegação e histórico
    // ------------------------------------------------------------------

    /// Vai para uma pasta.
    /// - `select`: item a selecionar ao chegar (ex.: ao subir com Ctrl+↑);
    /// - `record`: guarda a pasta atual no histórico (Voltar);
    /// - `new_root`: na visualização em colunas, começa as colunas nela.
    pub fn navigate_to(&self, dir: gio::File, select: Option<String>, record: bool, new_root: bool) {
        let start = if new_root { ColumnStart::Here } else { ColumnStart::Auto };
        self.navigate(dir, select, record, start);
    }

    /// Vai para uma pasta vinda de fora (terminal, sessão, "Mostrar na
    /// pasta"...): na visualização em colunas, mostra as colunas desde a
    /// base dela (Pasta pessoal, disco ou Sistema de arquivos), com cada
    /// passo selecionado. `select` e `record` como em `navigate_to`.
    pub fn reveal_to(&self, dir: gio::File, select: Option<String>, record: bool) {
        self.navigate(dir, select, record, ColumnStart::Reveal);
    }

    fn navigate(&self, dir: gio::File, select: Option<String>, record: bool, start: ColumnStart) {
        // Deslizar: para dentro de uma pasta vem da direita; para cima, da
        // esquerda. Saltos sem relação (ex.: pela barra lateral) não animam.
        let forced = self.forced_direction.take();
        let direction = forced.or_else(|| {
            let old = self.current()?;
            if dir.has_prefix(&old) {
                Some(Direction::Forward)
            } else if old.has_prefix(&dir) {
                Some(Direction::Back)
            } else {
                None
            }
        });
        let next_mode = crate::settings::folder_view(&dir.uri())
            .and_then(|m| ViewMode::from_id(&m))
            .unwrap_or(self.mode.get());
        let animate = !self.searching.get()
            && self.mode.get() != ViewMode::Columns
            && next_mode != ViewMode::Columns
            && self.current().map(|c| !c.equal(&dir)).unwrap_or(false);
        if let (Some(direction), true) = (direction, animate) {
            self.slide.begin(direction);
            self.slide_pending.set(true);
        }

        self.end_search();
        if record {
            let current = self.current();
            if let Some(cur) = current {
                if !cur.equal(&dir) {
                    self.back.borrow_mut().push(cur);
                    self.forward.borrow_mut().clear();
                }
            }
        }
        // A pasta tem uma visualização própria (escolhida antes)? Usa ela.
        let saved = crate::settings::folder_view(&dir.uri()).and_then(|m| ViewMode::from_id(&m));
        // "Recentes" abre em Lista (ordenada pela data).
        let saved = saved.or_else(|| crate::listing::is_recent(&dir).then_some(ViewMode::List));
        if let Some(saved) = saved {
            if saved != self.mode.get() {
                self.mode.set(saved);
                self.stack.set_visible_child_name(saved.id());
            }
        }
        *self.expected.borrow_mut() = Some(dir.clone());
        self.set_current(&dir);
        self.show_in_view(&dir, select, start);
    }

    pub fn go_back(&self) {
        if self.tag_view.borrow().is_some() {
            self.end_search();
            self.focus();
            return;
        }
        let Some(previous) = self.back.borrow_mut().pop() else { return };
        self.forced_direction.set(Some(Direction::Back));
        if let Some(cur) = self.current() {
            self.forward.borrow_mut().push(cur);
        }
        self.navigate_to(previous, None, false, false);
    }

    pub fn go_forward(&self) {
        let Some(next) = self.forward.borrow_mut().pop() else { return };
        self.forced_direction.set(Some(Direction::Forward));
        if let Some(cur) = self.current() {
            self.back.borrow_mut().push(cur);
        }
        self.navigate_to(next, None, false, false);
    }

    /// Mostra a pasta na visualização ativa.
    fn show_in_view(&self, dir: &gio::File, select: Option<String>, start: ColumnStart) {
        let new_root = start == ColumnStart::Here;
        match self.mode.get() {
            ViewMode::Columns if start == ColumnStart::Reveal => {
                self.columns.reveal_location(dir, select);
            }
            ViewMode::Columns => {
                let already_there = !new_root
                    && self.columns.current_dir().map(|d| d.equal(dir)).unwrap_or(false);
                if already_there {
                    self.columns.emit_location_changed();
                } else if let (true, Some(name)) = (new_root, select) {
                    self.columns.set_root_select_name(dir.clone(), name);
                } else {
                    self.columns.show_location(dir, new_root);
                }
            }
            mode => {
                let view = self.folder_view(mode).expect("lista ou ícones");
                view.ensure_location(dir, select);
            }
        }
    }

    /// Recebe das visualizações a pasta que está sendo mostrada.
    fn on_view_location(&self, mode: ViewMode, dir: &gio::File, count: usize) {
        if mode != self.mode.get() {
            return; // veio de uma visualização escondida
        }
        let expected = self.expected.borrow().clone();
        match expected {
            Some(target) if target.equal(dir) => {
                *self.expected.borrow_mut() = None;
                // A pasta nova está na tela: hora de deslizar.
                if self.slide_pending.replace(false) {
                    self.slide.finish();
                }
            }
            Some(target) if target.has_prefix(dir) => {
                return; // passo intermediário a caminho do destino
            }
            _ => {
                // O próprio usuário mudou de pasta (ex.: clicou numa coluna).
                *self.expected.borrow_mut() = None;
                let current = self.current();
                let changed = current.as_ref().map(|c| !c.equal(dir)).unwrap_or(true);
                if changed {
                    if let Some(cur) = current {
                        self.back.borrow_mut().push(cur);
                        self.forward.borrow_mut().clear();
                    }
                    self.set_current(dir);
                }
            }
        }
        update_status(&self.status, dir, count);
    }

    fn set_current(&self, dir: &gio::File) {
        *self.current.borrow_mut() = Some(dir.clone());
        // Memória de pastas da paleta (Ctrl+P).
        crate::frecency::visited(dir);
        self.pathbar.set_location(dir);
        self.detect_git(dir);
        self.label.set_text(&self.title());
        let in_trash = crate::trash::is_trash(dir);
        self.trash_bar.set_no_show_all(!in_trash);
        if in_trash {
            self.trash_bar.show_all();
        } else {
            self.trash_bar.hide();
        }
        self.schedule_preview();
        self.emit_state_changed();
    }

    // ------------------------------------------------------------------
    // Painel de pré-visualização e barras
    // ------------------------------------------------------------------

    pub fn set_show_preview(&self, show: bool) {
        self.show_preview.set(show);
        self.columns.set_show_preview(show);
        self.schedule_preview();
    }

    /// Mostra ou esconde a barra de caminho e a barra de status.
    pub fn set_bars_visible(&self, pathbar: bool, statusbar: bool) {
        self.path_separator.set_visible(pathbar);
        self.path_row.set_visible(pathbar);
        self.status_separator.set_visible(statusbar);
        self.status.set_visible(statusbar);
    }

    /// Altura das barras de baixo (caminho e status), da linha de cima delas
    /// até o fim da aba; 0 se as duas estiverem escondidas.
    pub fn bottom_bars_height(&self) -> i32 {
        let top = [&self.path_separator, &self.status_separator]
            .into_iter()
            .filter(|s| s.is_visible())
            .find_map(|s| s.translate_coordinates(&self.widget, 0, 0));
        match top {
            Some((_, y)) => (self.widget.allocated_height() - y).max(0),
            None => 0,
        }
    }

    /// Atualiza o painel depois que a seleção "assenta" (ao segurar uma seta,
    /// não refaz o painel a cada linha).
    fn schedule_preview(&self) {
        if self.preview_pending.replace(true) {
            return;
        }
        let weak = self.me.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
            if let Some(this) = weak.upgrade() {
                this.preview_pending.set(false);
                this.update_preview();
            }
        });
    }

    fn update_preview(&self) {
        // Nas Colunas o painel é a última coluna; aqui é só para Ícones/Lista.
        let wanted = self.show_preview.get() && (self.searching.get() || self.mode.get() != ViewMode::Columns);
        if !wanted {
            self.preview_holder.hide();
            return;
        }
        for child in self.preview_holder.children() {
            self.preview_holder.remove(&child);
        }
        self.preview_holder.show();
        let sel = self.selection();
        match sel.len() {
            0 => {
                // Nada selecionado numa etiqueta: painel vazio (a pasta
                // guardada para Voltar não é o que está na tela).
                if self.tag_view.borrow().is_some() {
                    return;
                }
                // Nada selecionado: mostra a própria pasta.
                let Some(dir) = self.current() else { return };
                let holder = self.preview_holder.clone();
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(info) = dir
                        .query_info_future(crate::util::PREVIEW_ATTRS, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
                        .await
                    {
                        if holder.children().is_empty() {
                            let panel = preview::build(&dir, &info);
                            holder.pack_start(&panel, true, true, 0);
                            panel.show_all();
                        }
                    }
                });
            }
            1 => {
                let panel = preview::build(&sel[0].file, &sel[0].info);
                self.preview_holder.pack_start(&panel, true, true, 0);
                panel.show_all();
            }
            _ => {
                let panel = preview::build_multi(&sel);
                self.preview_holder.pack_start(&panel, true, true, 0);
                panel.show_all();
            }
        }
    }

    // ------------------------------------------------------------------
    // Visualizações e arquivos ocultos
    // ------------------------------------------------------------------

    pub fn set_mode(&self, mode: ViewMode) {
        let was_searching = self.searching.get();
        self.end_search();
        if self.mode.get() == mode {
            if was_searching {
                self.focus();
                self.emit_state_changed();
            }
            return;
        }
        self.mode.set(mode);
        self.stack.set_visible_child_name(mode.id());
        self.schedule_preview();
        // Esta pasta passa a abrir sempre nesta visualização.
        if let Some(dir) = self.current() {
            crate::settings::set_folder_view(&dir.uri(), mode.id());
        }
        if let Some(dir) = self.current() {
            *self.expected.borrow_mut() = Some(dir.clone());
            self.show_in_view(&dir, None, ColumnStart::Auto);
        }
        self.focus();
        self.emit_state_changed();
    }

    /// Zoom da visualização mostrada (Ctrl+mais/menos/0, Ctrl+roda). Um
    /// nível por visualização, o mesmo em todas as pastas; a Galeria não tem.
    pub fn zoom(&self, step: crate::zoom::Step) {
        // Renomeando um item ou digitando num campo: nada muda (como o F5).
        let typing = self
            .widget
            .toplevel()
            .and_then(|t| t.downcast::<gtk::Window>().ok())
            .and_then(|w| w.focused_widget())
            .is_some_and(|f| f.is::<gtk::Editable>());
        if typing {
            return;
        }
        let Some(kind) = self.zoom_kind() else { return };
        crate::zoom::request(kind, step);
    }

    /// Zoom da visualização mostrada (`None` na Galeria, que não tem zoom).
    pub fn zoom_kind(&self) -> Option<crate::zoom::Kind> {
        use crate::zoom::Kind;
        if self.searching.get() || self.tag_view.borrow().is_some() {
            return Some(Kind::List);
        }
        match self.mode.get() {
            ViewMode::List => Some(Kind::List),
            ViewMode::Columns => Some(Kind::Columns),
            ViewMode::Icons => Some(Kind::Icons),
            ViewMode::Gallery => None,
        }
    }

    pub fn set_show_hidden(&self, show: bool) {
        if self.show_hidden.replace(show) == show {
            return;
        }
        *self.expected.borrow_mut() = self.current();
        self.columns.set_show_hidden(show);
        self.list.set_show_hidden(show);
        self.icons.set_show_hidden(show);
        self.gallery.set_show_hidden(show);
        // A visualização visível é recarregada já; as outras, ao serem abertas.
        if let Some(view) = self.folder_view(self.mode.get()) {
            view.reload();
        }
    }

    /// F5: lê de novo o que a aba mostra (a pasta, a busca ou a etiqueta).
    /// Útil onde o aviso de mudanças do sistema não chega (pastas de rede).
    pub fn refresh(&self) {
        // O branch pode ter mudado (ex.: checkout no terminal).
        if let Some(dir) = self.current() {
            self.detect_git(&dir);
        }
        let tag = self.tag_view.borrow().clone();
        if let Some(name) = tag {
            self.show_tag(&name);
            return;
        }
        if self.searching.get() {
            self.refilter();
            return;
        }
        *self.expected.borrow_mut() = self.current();
        match self.folder_view(self.mode.get()) {
            Some(view) => {
                view.reload();
                // O painel lateral de computer:/// mostra dados que mudam
                // (tempo ligado, memória, discos): F5 refaz. Só ali: refazer
                // o painel em outras pastas pararia, por exemplo, uma música
                // tocando no preview.
                if self.current().is_some_and(|d| d.uri() == "computer:///") {
                    self.schedule_preview();
                }
            }
            None => self.columns.reload(),
        }
    }

    // ------------------------------------------------------------------
    // Ordenação
    // ------------------------------------------------------------------

    /// Ordem da pasta ativa, para o submenu "Ordenar por". `None`: não há
    /// pasta (busca, etiqueta) e o submenu fica desativado. `Some(None)`:
    /// ordem só do cabeçalho ("Origem"), nenhuma opção marcada.
    pub fn sort_choice(&self) -> Option<Option<crate::listing::SortBy>> {
        if self.searching.get() || self.tag_view.borrow().is_some() {
            return None;
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.sort_choice(),
            None => self.columns.active_dir().map(|dir| Some(crate::listing::saved_sort(&dir))),
        }
    }

    /// Ordem escolhida no submenu, para a pasta ativa.
    pub fn set_sort(&self, by: crate::listing::SortBy) {
        if self.sort_choice().is_none() {
            return;
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.choose_sort(by),
            None => self.columns.set_active_sort(by),
        }
    }

    /// "Pastas primeiro" vale em todos os modos (e na busca).
    pub fn set_folders_first(&self, on: bool) {
        self.columns.set_folders_first(on);
        for view in [&self.list, &self.icons, &self.gallery, &self.search_view] {
            view.set_folders_first(on);
        }
    }

    /// Calcular o tamanho das pastas na Lista.
    pub fn set_folder_sizes(&self, on: bool) {
        self.list.set_compute_sizes(on);
    }

    pub fn set_column_width(&self, width: i32) {
        self.columns.set_default_width(width);
    }

    pub fn focus(&self) {
        if self.searching.get() {
            self.search_view.grab_focus();
            return;
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.grab_focus(),
            None => self.columns.grab_focus(),
        }
    }

    // ------------------------------------------------------------------
    // Informações para as operações de arquivo
    // ------------------------------------------------------------------

    /// Pasta onde colar / criar pasta / abrir terminal.
    pub fn active_dir(&self) -> Option<gio::File> {
        if self.searching.get() {
            return None; // nos resultados da busca não há "pasta atual"
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.location(),
            None => self.columns.active_dir(),
        }
    }

    /// Itens selecionados na visualização ativa.
    pub fn selection(&self) -> Vec<Selected> {
        if self.searching.get() {
            return self.search_view.selection();
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.selection(),
            None => self.columns.selection(),
        }
    }

    pub fn start_rename(&self, file: &gio::File) {
        if self.searching.get() {
            self.search_view.start_rename(file);
            return;
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.start_rename(file),
            None => self.columns.start_rename(file),
        }
    }

    /// Atualiza a pasta `dir` e seleciona `names` (ex.: itens colados).
    pub fn reveal(&self, dir: &gio::File, names: Vec<String>, then_rename: bool) {
        let tag = self.tag_view.borrow().clone();
        if let Some(name) = tag {
            self.show_tag(&name);
            return;
        }
        if self.searching.get() {
            // Atualiza os resultados (ex.: depois de renomear).
            let query = self.search_query.borrow().clone();
            self.search(&query);
            return;
        }
        match self.folder_view(self.mode.get()) {
            Some(view) => view.reveal(dir, names, then_rename),
            None => self.columns.reveal(dir, names, then_rename),
        }
    }

    /// Mostra os itens que acabaram de ser criados (se estiverem todos na
    /// mesma pasta).
    pub fn reveal_files(&self, files: &[gio::File], then_rename: bool) {
        let Some(dir) = files.first().and_then(|f| f.parent()) else { return };
        if files.iter().all(|f| f.parent().map(|p| p.equal(&dir)).unwrap_or(false)) {
            let names = files.iter().map(util::file_name).collect();
            self.reveal(&dir, names, then_rename);
        }
    }

    /// Mostra e começa a renomear um item recém-criado que pode estar numa
    /// pasta que não está na tela (ex.: "Nova pasta em “Projetos”" na Lista):
    /// nesse caso, entra na pasta primeiro.
    pub fn reveal_created(&self, file: &gio::File) {
        let Some(dir) = file.parent() else { return };
        let shown = !self.searching.get()
            && match self.folder_view(self.mode.get()) {
                Some(view) => view.location().is_some_and(|d| d.equal(&dir)),
                None => self.columns.shows(&dir),
            };
        if !shown {
            self.navigate_to(dir, Some(util::file_name(file)), true, false);
        }
        self.reveal_files(std::slice::from_ref(file), true);
    }

    // ------------------------------------------------------------------
    // Busca
    // ------------------------------------------------------------------

    pub fn is_searching(&self) -> bool {
        self.searching.get()
    }

    pub fn search_query(&self) -> String {
        self.search_query.borrow().clone()
    }

    /// Mostra a barra de filtros (ao entrar no campo Buscar).
    pub fn show_filters(&self) {
        if let Some(dir) = self.current() {
            self.filters.set_scope(&util::friendly_dir_name(&dir));
        }
        self.filters.set_visible(true);
    }

    /// Um filtro mudou: refaz a busca com o mesmo texto.
    fn refilter(&self) {
        let query = self.search_query.borrow().clone();
        self.search(&query);
    }

    /// Busca na pasta atual e em todas as subpastas: `query` no nome e os
    /// filtros da barra. Só com filtros (sem texto) também busca.
    pub fn search(&self, query: &str) {
        // Buscar sai da etiqueta (a busca é na pasta atual).
        self.leave_tag();
        let query = query.trim().to_string();
        let criteria = self.filters.criteria(&query);
        if criteria.is_empty() {
            self.stop_search();
            return;
        }
        let Some(root) = self.current() else { return };
        self.show_filters();
        *self.search_query.borrow_mut() = query.clone();
        self.searching.set(true);
        let generation = self.search_gen.get() + 1;
        self.search_gen.set(generation);
        self.stack.set_visible_child_name("search");
        self.search_view.begin_results();
        let folder = util::friendly_dir_name(&root);

        // "“relatório” (Documento, maior que 1 MB)" ou só os filtros.
        let filters = criteria.describe_filters();
        let what = match (query.is_empty(), filters.is_empty()) {
            (false, true) => tr!("“{}”", query),
            (false, false) => tr!("“{}” ({})", query, filters),
            _ => filters,
        };

        let Some(root_path) = root.path() else {
            *self.search.borrow_mut() = None;
            self.search_view.finish_results(tr!("A busca só funciona em pastas deste computador."));
            self.status.set_text("");
            self.emit_state_changed();
            return;
        };
        let matcher = match criteria.matcher() {
            Ok(m) => m,
            Err(message) => {
                *self.search.borrow_mut() = None;
                self.search_view.finish_results(&message);
                self.status.set_text(&message);
                self.emit_state_changed();
                return;
            }
        };
        self.status.set_text(&tr!("Buscando {} em “{}”…", what, folder));
        *self.search.borrow_mut() = Some(search::start(&root_path, matcher, self.show_hidden.get()));
        self.emit_state_changed();

        // Recolhe os resultados aos poucos, sem travar a interface.
        let weak = self.me.clone();
        let waiting: RefCell<std::collections::VecDeque<search::Hit>> = RefCell::new(Default::default());
        glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            if this.search_gen.get() != generation {
                return glib::ControlFlow::Break; // outra busca começou
            }
            let mut search = this.search.borrow_mut();
            let Some(job) = search.as_mut() else { return glib::ControlFlow::Break };
            let finished = job.is_finished();
            // Junta o que a busca achou, mas mostra no máximo um lote por vez
            // para a tela continuar respondendo (mesmo com milhares de itens).
            while let Ok(batch) = job.receiver.try_recv() {
                waiting.borrow_mut().extend(batch);
            }
            drop(search);
            let take = waiting.borrow().len().min(RESULTS_PER_TICK);
            let items: Vec<(gio::File, gio::FileInfo)> = waiting
                .borrow_mut()
                .drain(..take)
                .map(search::Hit::into_item)
                .collect();
            let finished = finished && waiting.borrow().is_empty();
            this.search_view.append_results(&items);
            let n = this.search_view.result_count();
            let count = match n {
                0 => tr!("Nenhum resultado").to_string(),
                n => trn!("{} resultado", "{} resultados", n),
            };
            if finished {
                this.search_view.finish_results(tr!("Nenhum resultado"));
                this.status.set_text(&tr!("{} para {} em “{}” e subpastas", count, what, folder));
                *this.search.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            this.status.set_text(&tr!("Buscando… {}", count));
            glib::ControlFlow::Continue
        });
    }

    /// A etiqueta mostrada agora (clicada na barra lateral), se houver.
    pub fn tag_view(&self) -> Option<String> {
        self.tag_view.borrow().clone()
    }

    /// Mostra todos os itens conhecidos com a etiqueta `name`, na lista dos
    /// resultados da busca. Os itens vêm do índice de etiquetas e são
    /// conferidos no disco (numa thread) antes de aparecer.
    pub fn show_tag(&self, name: &str) {
        // Sai de uma busca em andamento, sem voltar para a pasta.
        *self.search.borrow_mut() = None;
        self.search_query.borrow_mut().clear();
        self.filters.set_visible(false);
        self.filters.reset();
        *self.tag_view.borrow_mut() = Some(name.to_string());
        self.searching.set(true);
        let generation = self.search_gen.get() + 1;
        self.search_gen.set(generation);
        self.stack.set_visible_child_name("search");
        self.search_view.begin_results();
        self.label.set_text(&self.title());
        self.show_tag_in_pathbar(name);
        // O painel não mostra mais a pasta anterior (ver `update_preview`).
        self.schedule_preview();
        self.status.set_text(&tr!("Procurando itens com a etiqueta “{}”…", name));
        self.emit_state_changed();

        let paths = crate::tags::indexed_with(name);
        let wanted = name.to_string();
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let check = wanted.clone();
            let result = gio::spawn_blocking(move || {
                let mut hits = Vec::new();
                // Itens cujo índice estava atrasado: (caminho, etiquetas reais).
                let mut fixes = Vec::new();
                for path in paths {
                    match crate::tags::read(&path) {
                        Ok(tags) if tags.contains(&check) => {
                            if let Some(hit) = search::Hit::from_path(&path) {
                                hits.push(hit);
                            }
                        }
                        Ok(tags) => fixes.push((path, tags)),
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => fixes.push((path, Vec::new())),
                        // Disco desconectado ou sem permissão: fica no índice.
                        Err(_) => {}
                    }
                }
                (hits, fixes)
            })
            .await;
            let Some(this) = weak.upgrade() else { return };
            if this.search_gen.get() != generation {
                return; // saiu da etiqueta ou abriu outra
            }
            let Ok((hits, fixes)) = result else { return };
            for (path, tags) in fixes {
                crate::tags::index_note(&path, &tags);
            }
            let items: Vec<(gio::File, gio::FileInfo)> = hits.into_iter().map(search::Hit::into_item).collect();
            this.search_view.append_results(&items);
            this.search_view.finish_results(tr!(
                "Nenhum item com esta etiqueta.\nO Colunas encontra as etiquetas nas pastas que você abre e nas buscas."
            ));
            let n = items.len();
            this.status.set_text(&trn!(
                "{} item com a etiqueta “{}”",
                "{} itens com a etiqueta “{}”",
                n,
                wanted
            ));
        });
    }

    /// Sai da busca: volta para a pasta, esconde a barra de filtros e
    /// volta os filtros ao padrão.
    pub fn end_search(&self) {
        self.filters.set_visible(false);
        self.filters.reset();
        self.stop_search();
    }

    /// Sai da etiqueta, se estiver numa: a orelha, a barra de caminho e o
    /// painel voltam a mostrar a pasta.
    fn leave_tag(&self) {
        if self.tag_view.borrow_mut().take().is_none() {
            return;
        }
        self.label.set_text(&self.title());
        if let Some(dir) = self.current() {
            self.pathbar.set_location(&dir);
        }
        self.git_badge.set_repo(self.git.borrow().as_ref());
        self.schedule_preview();
    }

    /// Barra de caminho na etiqueta: o nome dela, com a cor (não é uma pasta,
    /// então não há caminho nem onde clicar). Voltar volta para a pasta.
    fn show_tag_in_pathbar(&self, name: &str) {
        let scale = self.widget.scale_factor();
        let color = crate::tags::all().into_iter().find(|t| t.name == name).map(|t| t.color);
        let icon = match color.and_then(|c| crate::tags::dot_surface(c, 16, scale, (0.55, 0.55, 0.58))) {
            Some(dot) => gtk::Image::from_surface(Some(&dot)),
            None => gtk::Image::from_icon_name(Some("folder-saved-search-symbolic"), gtk::IconSize::Menu),
        };
        self.pathbar.set_label(&icon, &self.title());
        // A etiqueta não é uma pasta: sem selo do projeto.
        self.git_badge.set_repo(None);
    }

    /// Para de mostrar resultados (a barra de filtros continua como está).
    fn stop_search(&self) {
        self.search_gen.set(self.search_gen.get() + 1);
        self.leave_tag();
        if !self.searching.replace(false) {
            return;
        }
        *self.search.borrow_mut() = None;
        self.search_query.borrow_mut().clear();
        self.stack.set_visible_child_name(self.mode.get().id());
        if let Some(dir) = self.current() {
            *self.expected.borrow_mut() = Some(dir.clone());
            self.show_in_view(&dir, None, ColumnStart::Auto);
        }
        self.emit_state_changed();
    }

    // ------------------------------------------------------------------
    // Digitar um caminho (Ctrl+L)
    // ------------------------------------------------------------------

    pub fn show_location_entry(&self) {
        let text = self
            .current()
            .map(|d| {
                let name = d.parse_name().to_string();
                // Mostra a pasta pessoal como "~" (mais curto).
                let home = glib::home_dir().to_string_lossy().to_string();
                match name.strip_prefix(&home) {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
                    _ => name,
                }
            })
            .unwrap_or_default();
        self.location_entry.set_text(&text);
        self.location_entry.style_context().remove_class("error");
        self.location_entry.set_tooltip_text(None);
        self.path_stack.set_visible_child_name("entry");
        self.location_entry.grab_focus();
        self.location_entry.select_region(0, -1);
    }

    /// O endereço digitado não abriu: a barra fica vermelha (de volta à vista,
    /// se a janela de senha a tiver escondido) e o motivo vai na dica.
    fn location_failed(&self, message: &str) {
        self.path_stack.set_visible_child_name("entry");
        self.location_entry.style_context().add_class("error");
        self.location_entry.set_tooltip_text(Some(message));
        self.location_entry.grab_focus();
    }

    fn hide_location_entry(&self) {
        if self.path_stack.visible_child_name().as_deref() == Some("entry") {
            self.path_stack.set_visible_child_name("bar");
        }
    }

    fn setup_location_entry(&self) {
        // Completa nomes de pastas enquanto digita.
        let completion = gtk::EntryCompletion::new();
        let model = gtk::ListStore::new(&[glib::Type::STRING]);
        completion.set_model(Some(&model));
        completion.set_text_column(0);
        completion.set_minimum_key_length(1);
        completion.set_popup_single_match(false);
        self.location_entry.set_completion(Some(&completion));
        self.location_entry.connect_changed(move |entry| {
            fill_completion(&model, &entry.text());
        });

        let weak = self.me.clone();
        // Consulta o endereço sem travar a interface (um servidor lento não
        // congela a janela) e monta o local antes, se preciso (admin://,
        // smb://, sftp://...). Um Enter por vez.
        let pending = Rc::new(Cell::new(false));
        self.location_entry.connect_activate(move |entry| {
            if pending.replace(true) {
                return;
            }
            let text = entry.text().to_string();
            let file = parse_location(&text);
            entry.style_context().remove_class("error");
            entry.set_tooltip_text(None);
            let (weak, entry, pending) = (weak.clone(), entry.clone(), pending.clone());
            glib::MainContext::default().spawn_local(async move {
                let result = crate::mountable::query_location(&file, entry.upcast_ref()).await;
                // Caminho com parte oculta (ex.: ~/.config): com os ocultos
                // desligados ela não apareceria, e o caminho pararia antes.
                let hidden = result.is_ok() && has_hidden_part(&file).await;
                pending.set(false);
                let Some(this) = weak.upgrade() else { return };
                // Digitou outro endereço enquanto esperava: este não vale mais.
                if entry.text() != text {
                    return;
                }
                use crate::mountable::LocationError;
                if hidden {
                    // Pela ação da janela: menu, abas e preferência juntos.
                    util::turn_on_toggle_action(&this.widget, "show-hidden");
                }
                match result {
                    Ok(gio::FileType::Directory) => {
                        this.hide_location_entry();
                        this.navigate_to(file, None, true, false);
                        this.focus();
                    }
                    Ok(_) => {
                        // Um arquivo: abre a pasta dele com ele selecionado.
                        if let Some(parent) = file.parent() {
                            this.hide_location_entry();
                            this.navigate_to(parent, Some(util::file_name(&file)), true, false);
                            this.focus();
                        }
                    }
                    Err(LocationError::Cancelled) => {}
                    Err(LocationError::NotFound(message)) => this.location_failed(&message),
                    Err(LocationError::Other(message)) => {
                        this.location_failed(&message);
                        util::show_error(
                            util::parent_window(&this.widget).as_ref(),
                            &tr!("Não foi possível abrir “{}”", text.trim()),
                            &message,
                        );
                    }
                }
            });
        });
        let weak = self.me.clone();
        self.location_entry.connect_key_press_event(move |_, event| {
            if event.keyval() == gtk::gdk::keys::constants::Escape {
                if let Some(this) = weak.upgrade() {
                    this.hide_location_entry();
                    this.focus();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak = self.me.clone();
        self.location_entry.connect_focus_out_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                // Espera um instante: o clique pode ter sido na lista de sugestões.
                let weak = this.me.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                    if let Some(this) = weak.upgrade() {
                        if !this.location_entry.has_focus() {
                            this.hide_location_entry();
                        }
                    }
                });
            }
            glib::Propagation::Proceed
        });
    }

    /// Procura (fora da interface) o projeto Git da pasta. Só pastas locais:
    /// servidores vistos pelo GVfs ficam de fora (cada pasta subida seria
    /// uma ida à rede).
    fn detect_git(&self, dir: &gio::File) {
        let gen = self.git_gen.get() + 1;
        self.git_gen.set(gen);
        let path = dir.path().filter(|_| dir.is_native());
        // Saiu do projeto: o selo some na hora, sem esperar a procura.
        let outside = match (&path, self.git.borrow().as_ref()) {
            (Some(p), Some(repo)) => !p.starts_with(&repo.root),
            (None, Some(_)) => true,
            _ => false,
        };
        if outside {
            self.set_git(None);
        }
        let Some(path) = path else { return };
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let found = gio::spawn_blocking(move || {
                if crate::git::on_gvfs(&path, &crate::location::current_mounts()) {
                    None
                } else {
                    crate::git::find_repo(&path)
                }
            })
            .await
            .ok()
            .flatten();
            let Some(this) = weak.upgrade() else { return };
            if this.git_gen.get() == gen {
                this.set_git(found);
            }
        });
    }

    fn set_git(&self, repo: Option<crate::git::Repo>) {
        if *self.git.borrow() == repo {
            return;
        }
        if self.tag_view.borrow().is_none() {
            self.git_badge.set_repo(repo.as_ref());
        }
        *self.git.borrow_mut() = repo;
        self.emit_state_changed();
    }

    /// Projeto Git da pasta aberta (nenhum mostrando uma etiqueta).
    pub fn git_repo(&self) -> Option<crate::git::Repo> {
        if self.tag_view.borrow().is_some() {
            return None;
        }
        self.git.borrow().clone()
    }

    fn rename(&self, file: gio::File, new_name: String) {
        let weak = self.me.clone();
        file_ops::rename(util::parent_window(&self.widget), file, new_name, move |renamed| {
            if let Some(this) = weak.upgrade() {
                this.reveal_files(&[renamed], false);
                this.focus();
            }
        });
    }
}

fn update_status(label: &gtk::Label, dir: &gio::File, count: usize) {
    let items = match count {
        0 => tr!("Nenhum item").to_string(),
        n => trn!("{} item", "{} itens", n),
    };
    label.set_text(&items);

    let label = label.clone();
    let dir = dir.clone();
    glib::MainContext::default().spawn_local(async move {
        if let Ok(info) = dir
            .query_filesystem_info_future("filesystem::free", glib::Priority::DEFAULT)
            .await
        {
            if info.has_attribute("filesystem::free") {
                let free = info.attribute_uint64("filesystem::free");
                // Só atualiza se o texto ainda for o desta pasta.
                if label.text() == items {
                    label.set_text(&tr!("{}, {} livres", items, util::format_size(free)));
                }
            }
        }
    });
}

/// "~/Documentos", "/etc", "sftp://servidor/pasta" → gio::File
/// O endereço tem alguma parte que a listagem esconde? Local: nomes e
/// ".hidden" de cada pasta, lidos fora da interface (um disco de rede
/// montado não trava a janela). Remoto: só pelos nomes.
async fn has_hidden_part(file: &gio::File) -> bool {
    match file.path().filter(|_| file.is_native()) {
        Some(path) => gio::spawn_blocking(move || crate::listing::path_has_hidden_part(&path))
            .await
            .unwrap_or(false),
        None => crate::listing::names_have_hidden_part(file),
    }
}

fn parse_location(text: &str) -> gio::File {
    let text = text.trim();
    let expanded = if text == "~" {
        glib::home_dir().to_string_lossy().to_string()
    } else if let Some(rest) = text.strip_prefix("~/") {
        glib::home_dir().join(rest).to_string_lossy().to_string()
    } else {
        text.to_string()
    };
    gio::File::for_parse_name(&expanded)
}

/// Sugestões de pastas para o que já foi digitado (só pastas locais).
fn fill_completion(model: &gtk::ListStore, text: &str) {
    model.clear();
    let Some(slash) = text.rfind('/') else { return };
    let typed_dir = &text[..=slash];
    let dir = parse_location(typed_dir);
    let Some(path) = dir.path() else { return };
    let Ok(entries) = std::fs::read_dir(path) else { return };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort_by(|a, b| util::natural_cmp(a, b));
    for name in names.into_iter().take(200) {
        model.insert_with_values(None, &[(0, &format!("{typed_dir}{name}/"))]);
    }
}
