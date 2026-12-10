//! Visualização em colunas.
//!
//! Cada coluna mostra o conteúdo de uma pasta. Selecionar uma pasta abre o
//! conteúdo dela na coluna à direita; selecionar um arquivo mostra o painel de
//! pré-visualização. As colunas ficam lado a lado dentro de uma área com
//! rolagem horizontal suave.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::dnd;
use crate::item_view::{self, Selected};
use crate::listing;
use crate::preview;
use crate::render::{self, Palette};
use crate::thumbnails;
use crate::util;
use crate::zoom;

// Colunas do modelo (ListStore) de cada coluna.
const COL_NAME: u32 = 0; // nome exibido
const COL_ICON: u32 = 1; // ícone (GIcon)
const COL_ARROW: u32 = 2; // nome do ícone da seta ">" (só pastas)
const COL_IS_DIR: u32 = 3; // é pasta?
const COL_INFO: u32 = 4; // gio::FileInfo completo
const COL_THUMB: u32 = 5; // miniatura pequena (fotos, vídeos, PDFs)

const MAX_ROW_THUMBNAILS: usize = 1000;

const DEFAULT_COLUMN_WIDTH: i32 = 230;
const MIN_COLUMN_WIDTH: i32 = 120;
const MAX_AUTO_WIDTH: i32 = 640;
const TYPEAHEAD_TIMEOUT_US: i64 = 1_000_000; // 1 segundo
const SCROLL_ANIMATION_US: i64 = 220_000;

/// Lê um valor de uma linha do modelo.
fn get_value<T: for<'a> glib::value::FromValue<'a> + 'static>(
    model: &impl IsA<gtk::TreeModel>,
    iter: &gtk::TreeIter,
    column: u32,
) -> T {
    model
        .value(iter, column as i32)
        .get::<T>()
        .expect("tipo de coluna inesperado")
}

/// O que selecionar quando a coluna terminar de carregar.
#[derive(Clone)]
enum PendingSelect {
    First,
    Name(String),
}

/// Uma coluna (uma pasta).
struct Column {
    depth: usize,
    dir: gio::File,
    store: gtk::ListStore,
    view: gtk::TreeView,
    /// Caixa externa: [lista com rolagem | divisória arrastável]
    container: gtk::Box,
    scrolled: gtk::ScrolledWindow,
    message: gtk::Label,
    width: Cell<i32>,
    loaded: Cell<bool>,
    item_count: Cell<usize>,
    pending_select: RefCell<Option<PendingSelect>>,
    typeahead: RefCell<String>,
    typeahead_time: Cell<i64>,
    tree_column: gtk::TreeViewColumn,
    /// Ícone ou miniatura de cada linha.
    icon_renderer: gtk::CellRendererPixbuf,
    /// Tamanho (px) do ícone/miniatura nesta coluna (zoom).
    zoom_px: Cell<i32>,
    text_renderer: gtk::CellRendererText,
    /// Bolinhas das etiquetas (largura fixa, igual em todas as linhas).
    dots_renderer: gtk::CellRendererPixbuf,
    renaming_dir: Rc<Cell<bool>>,
    /// Ignora mudanças de seleção enquanto a lista é recarregada.
    suppress: Cell<bool>,
    /// Vigia a pasta para atualizar sozinho quando algo muda.
    monitor: RefCell<Option<gio::FileMonitor>>,
    refresh_scheduled: Cell<bool>,
    /// Número da leitura mais recente (descarta leituras antigas).
    generation: Cell<u64>,
    /// Coluna com o foco: a seleção dela usa a cor de destaque; nas outras
    /// a seleção fica cinza, mostrando o caminho.
    active: Cell<bool>,
    /// Seleção "guardada" de uma coluna inativa. O GTK não deixa pintar por
    /// cima da seleção real, então nas colunas inativas a seleção vira esta
    /// marca, desenhada em cinza, e volta a ser seleção ao reativar.
    marked: RefCell<Vec<gtk::TreeRowReference>>,
}

impl Column {
    /// Tamanho do ícone e altura da linha.
    fn set_zoom_sizes(&self, px: i32) {
        self.zoom_px.set(px);
        self.icon_renderer.set_property("stock-size", zoom::stock_size(px));
        self.icon_renderer.set_fixed_size(px + 12, px + 8);
    }

    fn marked_paths(&self) -> Vec<gtk::TreePath> {
        self.marked.borrow().iter().filter_map(|r| r.path()).collect()
    }

    fn is_marked(&self, path: &gtk::TreePath) -> bool {
        self.marked.borrow().iter().any(|r| r.path().as_ref() == Some(path))
    }

    /// Tira a seleção (a real e a marca cinza).
    fn clear_selection(&self) {
        let had_marks = !self.marked.borrow().is_empty();
        self.marked.borrow_mut().clear();
        self.view.selection().unselect_all();
        if had_marks {
            self.view.queue_draw();
        }
    }

    /// Coluna ficou inativa: a seleção vira a marca cinza.
    fn deactivate(&self) {
        let Some(model) = self.view.model() else { return };
        let (paths, _) = self.view.selection().selected_rows();
        if paths.is_empty() {
            return;
        }
        *self.marked.borrow_mut() = paths
            .iter()
            .filter_map(|p| gtk::TreeRowReference::new(&model, p))
            .collect();
        self.suppress.set(true);
        self.view.selection().unselect_all();
        self.suppress.set(false);
        self.view.queue_draw();
    }

    /// Coluna voltou a ser a ativa: a marca cinza volta a ser seleção.
    fn reactivate(&self) {
        let paths = self.marked_paths();
        self.marked.borrow_mut().clear();
        if paths.is_empty() {
            return;
        }
        self.suppress.set(true);
        for p in &paths {
            self.view.selection().select_path(p);
        }
        self.suppress.set(false);
        self.view.queue_draw();
    }

    fn selected(&self) -> Vec<(gio::FileInfo, bool)> {
        // Durante o preenchimento a lista fica sem modelo por um instante.
        if self.view.model().is_none() {
            return Vec::new();
        }
        let (mut paths, model) = self.view.selection().selected_rows();
        if paths.is_empty() {
            paths = self.marked_paths();
        }
        paths
            .iter()
            .filter_map(|p| model.iter(p))
            .map(|iter| {
                let info = get_value::<gio::FileInfo>(&model, &iter, COL_INFO);
                let is_dir = get_value::<bool>(&model, &iter, COL_IS_DIR);
                (info, is_dir)
            })
            .collect()
    }

    fn selected_items(&self) -> Vec<Selected> {
        self.selected()
            .into_iter()
            .map(|(info, _)| Selected::in_dir(&self.dir, info))
            .collect()
    }

    fn selected_names(&self) -> Vec<String> {
        self.selected()
            .iter()
            .map(|(info, _)| info.name().to_string_lossy().to_string())
            .collect()
    }

    fn find_path(&self, name: &str) -> Option<gtk::TreePath> {
        let iter = self.store.iter_first()?;
        loop {
            let info = get_value::<gio::FileInfo>(&self.store, &iter, COL_INFO);
            if info.name().to_string_lossy() == name {
                return self.store.path(&iter);
            }
            if !self.store.iter_next(&iter) {
                return None;
            }
        }
    }

    /// Seleciona vários nomes (o primeiro recebe o cursor).
    fn select_names(&self, names: &[String]) -> bool {
        let paths: Vec<gtk::TreePath> = names.iter().filter_map(|n| self.find_path(n)).collect();
        let Some(first) = paths.first() else {
            return false;
        };
        self.select_path(first);
        for p in &paths[1..] {
            self.view.selection().select_path(p);
        }
        true
    }

    /// Retorna o único item selecionado (ou nenhum, se 0 ou vários).
    fn single_selected(&self) -> Option<(gio::FileInfo, bool)> {
        let mut sel = self.selected();
        if sel.len() == 1 {
            sel.pop()
        } else {
            None
        }
    }

    fn select_path(&self, path: &gtk::TreePath) {
        self.view
            .set_cursor(path, None::<&gtk::TreeViewColumn>, false);
        self.view
            .scroll_to_cell(Some(path), None::<&gtk::TreeViewColumn>, false, 0.0, 0.0);
    }

    fn select_first(&self) -> bool {
        if self.store.iter_first().is_some() {
            self.select_path(&gtk::TreePath::new_first());
            true
        } else {
            false
        }
    }

    fn select_name(&self, name: &str) -> bool {
        let Some(iter) = self.store.iter_first() else {
            return false;
        };
        loop {
            let info = get_value::<gio::FileInfo>(&self.store, &iter, COL_INFO);
            if info.name().to_string_lossy() == name {
                if let Some(path) = self.store.path(&iter) {
                    self.select_path(&path);
                }
                return true;
            }
            if !self.store.iter_next(&iter) {
                return false;
            }
        }
    }

    /// Seleciona o primeiro item cujo nome começa com `prefix`.
    fn select_prefix(&self, prefix: &str) {
        let prefix = prefix.to_lowercase();
        let Some(iter) = self.store.iter_first() else {
            return;
        };
        loop {
            let name = get_value::<String>(&self.store, &iter, COL_NAME);
            if name.to_lowercase().starts_with(&prefix) {
                if let Some(path) = self.store.path(&iter) {
                    self.select_path(&path);
                }
                return;
            }
            if !self.store.iter_next(&iter) {
                return;
            }
        }
    }

    fn set_width(&self, width: i32) {
        let width = width.max(MIN_COLUMN_WIDTH);
        self.width.set(width);
        self.scrolled.set_size_request(width, -1);
    }

    /// Ajusta a largura ao nome mais longo (duplo clique na divisória).
    fn autosize(&self) {
        let mut max_text = 0;
        if let Some(iter) = self.store.iter_first() {
            loop {
                let name = get_value::<String>(&self.store, &iter, COL_NAME);
                let layout = self.view.create_pango_layout(Some(&name));
                max_text = max_text.max(layout.pixel_size().0);
                if !self.store.iter_next(&iter) {
                    break;
                }
            }
        }
        // ícone + seta + espaçamentos internos
        let width = (max_text + self.zoom_px.get() + 16 + 44).clamp(MIN_COLUMN_WIDTH, MAX_AUTO_WIDTH);
        self.set_width(width);
    }

    fn show_message(&self, text: &str) {
        self.message.set_text(text);
        self.message.show();
    }
}

type LocationCallback = Rc<dyn Fn(&gio::File, usize)>;
type RenameCallback = Rc<dyn Fn(gio::File, String)>;

pub struct ColumnView {
    /// Widget principal, para pôr na janela.
    pub widget: gtk::ScrolledWindow,
    hbox: gtk::Box,
    columns: RefCell<Vec<Rc<Column>>>,
    /// Último elemento à direita: painel de pré-visualização ou espaço vazio.
    tail: RefCell<Option<gtk::Widget>>,
    show_hidden: Cell<bool>,
    /// Pastas antes dos arquivos (preferência geral).
    folders_first: Cell<bool>,
    scroll_generation: Cell<u64>,
    location_changed: RefCell<Option<LocationCallback>>,
    /// Nomes a selecionar, um por coluna nova, para reconstruir um caminho
    /// (usado por Voltar/Avançar, barra de caminho e recarregar).
    pending_path: RefCell<VecDeque<String>>,
    /// Ao terminar de reconstruir o caminho, foca a coluna final.
    focus_after_path: Cell<bool>,
    /// Pasta sendo revelada com as colunas desde a base (ex.: aberta pelo
    /// terminal). Enquanto houver, um passo do caminho que não aparece na
    /// coluna (oculto, sem permissão) faz as colunas recomeçarem nele.
    reveal_target: RefCell<Option<gio::File>>,
    /// Coluna com o foco do teclado (onde colar, criar pasta etc.).
    active_depth: Cell<usize>,
    /// Arquivo mostrado no painel de pré-visualização.
    preview_file: RefCell<Option<gio::File>>,
    default_width: Cell<i32>,
    rename_requested: RefCell<Option<RenameCallback>>,
    selection_changed: RefCell<Option<Rc<dyn Fn()>>>,
    width_changed: RefCell<Option<Rc<dyn Fn(i32)>>>,
    /// Cores e setas tiradas do tema (recalculadas se o tema mudar).
    palette: RefCell<Option<Rc<Palette>>>,
    /// Mostrar o painel de pré-visualização (Ctrl+Shift+P).
    show_preview: Cell<bool>,
    zoom_requested: RefCell<Option<zoom::StepCallback>>,
    me: Weak<ColumnView>,
}

impl ColumnView {
    pub fn new() -> Rc<Self> {
        let widget = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        widget.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        widget.set_shadow_type(gtk::ShadowType::None);
        widget.set_hexpand(true);
        widget.set_vexpand(true);

        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let viewport = gtk::Viewport::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        viewport.set_shadow_type(gtk::ShadowType::None);
        viewport.add(&hbox);
        widget.add(&viewport);

        let view = Rc::new_cyclic(|me| Self {
            widget,
            hbox,
            columns: RefCell::new(Vec::new()),
            tail: RefCell::new(None),
            show_hidden: Cell::new(false),
            folders_first: Cell::new(true),
            scroll_generation: Cell::new(0),
            location_changed: RefCell::new(None),
            pending_path: RefCell::new(VecDeque::new()),
            focus_after_path: Cell::new(false),
            reveal_target: RefCell::new(None),
            active_depth: Cell::new(0),
            preview_file: RefCell::new(None),
            default_width: Cell::new(DEFAULT_COLUMN_WIDTH),
            rename_requested: RefCell::new(None),
            selection_changed: RefCell::new(None),
            width_changed: RefCell::new(None),
            palette: RefCell::new(None),
            show_preview: Cell::new(true),
            zoom_requested: RefCell::new(None),
            me: me.clone(),
        });
        // Tema trocado (ex.: modo escuro): recalcula as cores.
        let weak = view.me.clone();
        view.widget.connect_style_updated(move |_| {
            if let Some(this) = weak.upgrade() {
                *this.palette.borrow_mut() = None;
                for col in this.columns.borrow().iter() {
                    col.view.queue_draw();
                }
            }
        });
        // Etiquetas mudadas pelo Colunas: atualiza a linha na hora.
        let weak = view.me.clone();
        crate::tags::connect_changed(move |file, tags| {
            let Some(this) = weak.upgrade() else { return false };
            let parent = file.parent();
            for col in this.columns.borrow().iter() {
                if parent.as_ref().is_some_and(|p| p.equal(&col.dir)) {
                    set_row_tags(col, file, tags);
                }
            }
            true
        });
        // Zoom mudou: todas as colunas juntas.
        let weak = view.me.clone();
        zoom::connect_changed(move |kind| {
            let Some(this) = weak.upgrade() else { return false };
            if kind == zoom::Kind::Columns {
                this.apply_zoom();
            }
            true
        });
        view
    }

    /// Ctrl+roda numa coluna (a janela decide e pede o zoom).
    pub fn connect_zoom_requested<F: Fn(zoom::Step) + 'static>(&self, f: F) {
        *self.zoom_requested.borrow_mut() = Some(Rc::new(f));
    }

    /// Redesenha as colunas no tamanho novo, sem ler as pastas de novo.
    /// Seleção e cursor ficam; o item do topo de cada coluna continua no topo.
    fn apply_zoom(&self) {
        let px = zoom::level(zoom::Kind::Columns);
        let columns = self.columns.borrow().clone();
        for col in columns {
            if col.zoom_px.get() == px {
                continue;
            }
            let top = col.view.visible_range().map(|(start, _)| start);
            col.set_zoom_sizes(px);
            // "Altura fixa" (rápida em pastas enormes): o GTK só mede de novo
            // a altura das linhas quando o estilo muda.
            col.view.emit_by_name::<()>("style-updated", &[]);
            if let Some(path) = top {
                col.view.scroll_to_cell(Some(&path), None::<&gtk::TreeViewColumn>, true, 0.0, 0.0);
            }
            load_row_thumbnails(&col);
        }
    }

    fn palette(&self) -> Rc<Palette> {
        if let Some(p) = self.palette.borrow().as_ref() {
            return p.clone();
        }
        let p = Rc::new(Palette::for_widget(&self.widget));
        *self.palette.borrow_mut() = Some(p.clone());
        p
    }

    /// Liga/desliga o painel de pré-visualização (Ctrl+Shift+P).
    pub fn set_show_preview(&self, show: bool) {
        if self.show_preview.replace(show) != show {
            if let Some(col) = self.active_column() {
                self.on_selection_changed(col.depth);
            }
        }
    }

    /// Marca qual coluna está ativa e redesenha as outras.
    fn set_active_depth(&self, depth: usize) {
        self.active_depth.set(depth);
        let cols = self.columns.borrow().clone();
        for col in cols {
            let active = col.depth == depth;
            if col.active.replace(active) != active {
                if active {
                    col.reactivate();
                } else {
                    col.deactivate();
                }
            }
        }
    }

    /// Chamado sempre que a pasta "atual" (a mais à direita) muda.
    pub fn connect_location_changed<F: Fn(&gio::File, usize) + 'static>(&self, f: F) {
        *self.location_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Chamado quando o usuário termina de renomear um item no lugar.
    pub fn connect_rename_requested<F: Fn(gio::File, String) + 'static>(&self, f: F) {
        *self.rename_requested.borrow_mut() = Some(Rc::new(f));
    }

    /// Chamado sempre que a seleção muda (usado pelo Quick Look).
    pub fn connect_selection_changed<F: Fn() + 'static>(&self, f: F) {
        *self.selection_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Chamado quando o usuário redimensiona uma coluna (para lembrar).
    pub fn connect_width_changed<F: Fn(i32) + 'static>(&self, f: F) {
        *self.width_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Largura das colunas novas.
    pub fn set_default_width(&self, width: i32) {
        self.default_width.set(width.max(MIN_COLUMN_WIDTH));
    }

    fn emit_selection_changed(&self) {
        let cb = self.selection_changed.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn active_column(&self) -> Option<Rc<Column>> {
        let cols = self.columns.borrow();
        cols.get(self.active_depth.get()).or(cols.last()).cloned()
    }

    /// Pasta onde as operações acontecem (colar, nova pasta...): a da coluna
    /// ativa.
    pub fn active_dir(&self) -> Option<gio::File> {
        self.active_column().map(|c| c.dir.clone())
    }

    /// Itens selecionados na coluna ativa.
    pub fn selection(&self) -> Vec<Selected> {
        self.active_column().map(|c| c.selected_items()).unwrap_or_default()
    }

    /// Começa a renomear um item da coluna ativa, no próprio lugar.
    pub fn start_rename(&self, file: &gio::File) {
        let Some(col) = self
            .columns
            .borrow()
            .iter()
            .rev()
            .find(|c| file.parent().map(|p| p.equal(&c.dir)).unwrap_or(false))
            .cloned()
        else {
            return;
        };
        let name = util::file_name(file);
        let Some(path) = col.find_path(&name) else { return };
        let is_dir = col
            .store
            .iter(&path)
            .map(|it| get_value::<bool>(&col.store, &it, COL_IS_DIR))
            .unwrap_or(false);
        col.renaming_dir.set(is_dir);
        col.text_renderer.set_editable(true);
        col.view.grab_focus();
        col.view.set_cursor_on_cell(
            &path,
            Some(&col.tree_column),
            Some(&col.text_renderer),
            true,
        );
    }

    /// Lê de novo a pasta `dir` (se estiver numa coluna) e seleciona `names`.
    /// Usado depois de colar, renomear, criar pasta etc.
    pub fn reveal(&self, dir: &gio::File, names: Vec<String>, then_rename: bool) {
        let col = self.columns.borrow().iter().find(|c| c.dir.equal(dir)).cloned();
        if let Some(col) = col {
            col.view.grab_focus();
            self.refresh_column(&col, Some(names), then_rename);
        }
    }

    /// Avisa a janela qual é a pasta atual e quantos itens ela tem.
    pub fn emit_location_changed(&self) {
        let last = self.columns.borrow().last().cloned();
        let cb = self.location_changed.borrow().clone();
        if let (Some(col), Some(cb)) = (last, cb) {
            cb(&col.dir, col.item_count.get());
        }
    }

    /// Começa a navegação numa nova pasta (ex.: clique na barra lateral).
    pub fn set_root(&self, dir: gio::File) {
        self.cancel_reveal();
        self.pending_path.borrow_mut().clear();
        self.focus_after_path.set(false);
        self.set_root_selecting(dir, None);
    }

    /// Começa a navegação em `dir` e, quando a pasta carregar, seleciona
    /// `name` (ex.: "Mostrar na pasta" de um arquivo).
    pub fn set_root_select_name(&self, dir: gio::File, name: String) {
        self.cancel_reveal();
        self.pending_path.borrow_mut().clear();
        self.focus_after_path.set(false);
        self.set_root_selecting(dir, Some(PendingSelect::Name(name)));
    }

    fn set_root_selecting(&self, dir: gio::File, select: Option<PendingSelect>) {
        self.truncate_after(None);
        self.set_active_depth(0);
        let col = self.append_column(dir);
        if select.is_some() {
            *col.pending_select.borrow_mut() = select;
        }
        self.set_tail(None);
        col.view.grab_focus();
        self.emit_location_changed();
    }

    /// Abre `root` e vai selecionando `names`, um em cada coluna, até chegar
    /// ao destino (ex.: Documentos → Projetos → site).
    fn set_root_with_path(&self, root: gio::File, names: Vec<String>) {
        *self.pending_path.borrow_mut() = names.into();
        self.focus_after_path.set(true);
        self.set_root_selecting(root, None);
    }

    /// Mostra `dir` com as colunas desde a base dele (Pasta pessoal, disco
    /// ou Sistema de arquivos), cada passo selecionado, como o Finder ao
    /// revelar um item. Com `select`, seleciona esse item dentro de `dir`.
    /// Endereços remotos ou especiais começam as colunas no próprio local.
    pub fn reveal_location(&self, dir: &gio::File, select: Option<String>) {
        let home = gio::File::for_path(glib::home_dir());
        let mounts: Vec<gio::File> = gio::VolumeMonitor::get()
            .mounts()
            .into_iter()
            .filter(|m| !m.is_shadowed())
            .map(|m| m.root())
            .collect();
        let Some((root, mut names)) = util::reveal_chain(dir, &home, &mounts) else {
            match select {
                Some(name) => self.set_root_select_name(dir.clone(), name),
                None => self.set_root(dir.clone()),
            }
            return;
        };
        names.extend(select);
        // Antes de criar as colunas: a primeira já confere o caminho.
        *self.reveal_target.borrow_mut() = Some(dir.clone());
        self.set_root_with_path(root, names);
    }

    /// Esquece a pasta sendo revelada (outra navegação tomou o lugar).
    fn cancel_reveal(&self) {
        *self.reveal_target.borrow_mut() = None;
    }

    /// Revelando uma pasta, o próximo passo do caminho (`name`) não apareceu
    /// em `col`: está oculto, a pasta não pôde ser lida etc. Recomeça as
    /// colunas nesse passo, com o resto do caminho (`rest`). Retorna `false`
    /// se não é o caso: sem revelação, ou `name` é o item a selecionar
    /// dentro da própria pasta revelada (aí fica sem seleção, como antes).
    fn reanchor_reveal(&self, col: &Column, name: &str, rest: Vec<String>) -> bool {
        let target = self.reveal_target.borrow().clone();
        let Some(target) = target else { return false };
        // A igualdade vem antes: para o GIO, "/" é prefixo de si mesmo.
        if col.dir.equal(&target) || !target.has_prefix(&col.dir) {
            self.cancel_reveal();
            return false;
        }
        // O passo seguinte sai do próprio destino (não do nome em texto),
        // para servir também a nomes com caracteres fora do UTF-8.
        let mut next = target.clone();
        while let Some(parent) = next.parent() {
            if parent.equal(&col.dir) {
                break;
            }
            next = parent;
        }
        if util::file_name(&next) != name {
            self.cancel_reveal();
            return false;
        }
        self.set_root_with_path(next, rest);
        true
    }

    /// Diz se alguma coluna mostra a pasta `dir`.
    pub fn shows(&self, dir: &gio::File) -> bool {
        self.columns.borrow().iter().any(|c| c.dir.equal(dir))
    }

    /// Pasta exibida na coluna mais à direita (a "pasta atual").
    pub fn current_dir(&self) -> Option<gio::File> {
        self.columns.borrow().last().map(|c| c.dir.clone())
    }

    /// Item mais à direita selecionado (pasta ou arquivo), se houver um só.
    fn selection_chain(&self) -> Vec<String> {
        let mut names = Vec::new();
        for col in self.columns.borrow().iter() {
            match col.single_selected() {
                Some((info, _)) => names.push(info.name().to_string_lossy().to_string()),
                None => break,
            }
        }
        names
    }

    /// Mostra uma pasta. Se ela já aparece numa coluna, volta até ela; se
    /// está dentro da pasta inicial, reconstrói as colunas até ela; senão,
    /// começa as colunas nela. Com `new_root`, sempre começa nela.
    pub fn show_location(&self, dir: &gio::File, new_root: bool) {
        self.cancel_reveal();
        if new_root {
            self.set_root(dir.clone());
            return;
        }
        let existing = self
            .columns
            .borrow()
            .iter()
            .find(|c| c.dir.equal(dir))
            .cloned();
        if let Some(col) = existing {
            self.pending_path.borrow_mut().clear();
            col.clear_selection();
            self.truncate_after(Some(col.depth));
            self.set_tail(None);
            col.view.grab_focus();
            self.scroll_to_widget(col.container.clone().upcast());
            self.emit_location_changed();
            return;
        }
        let root = self.columns.borrow().first().map(|c| c.dir.clone());
        if let Some(root) = root {
            if let Some(rel) = root.relative_path(dir) {
                let names: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().to_string())
                    .collect();
                if !names.is_empty() {
                    self.set_root_with_path(root, names);
                    return;
                }
            }
        }
        self.set_root(dir.clone());
    }

    /// Mostrar ou não arquivos ocultos. Recarrega mantendo as seleções.
    pub fn set_show_hidden(&self, show: bool) {
        if self.show_hidden.replace(show) != show {
            self.reload();
        }
    }

    /// Ordem escolhida para a pasta da coluna ativa: gravada e aplicada só
    /// nela (as outras colunas são outras pastas).
    pub fn set_active_sort(&self, by: listing::SortBy) {
        let Some(col) = self.active_column() else { return };
        listing::remember_sort(&col.dir, by);
        self.resort_column(&col);
    }

    /// "Pastas primeiro" vale para todas as colunas.
    pub fn set_folders_first(&self, on: bool) {
        if self.folders_first.replace(on) == on {
            return;
        }
        let columns: Vec<Rc<Column>> = self.columns.borrow().clone();
        for col in &columns {
            // Só colunas que ainda estão abertas (por segurança: reordenar
            // uma coluna não deveria fechar as seguintes, mas se fechar, as
            // que saíram ficam de fora).
            if self.columns.borrow().iter().any(|c| Rc::ptr_eq(c, col)) {
                self.resort_column(col);
            }
        }
    }

    /// Reordena uma coluna sem ler a pasta de novo (os itens já estão na
    /// memória: rápido também em pastas de rede), mantendo a seleção e a
    /// rolagem, como ao atualizar a coluna.
    fn resort_column(&self, col: &Rc<Column>) {
        // Carregando: a ordem certa vale quando terminar. Renomeando: vale
        // na atualização que vem depois de renomear.
        if !col.loaded.get() || col.text_renderer.is_editable() {
            return;
        }
        let mut entries: Vec<gio::FileInfo> = Vec::new();
        col.store.foreach(|model, _, iter| {
            if let Ok(info) = model.value(iter, COL_INFO as i32).get::<gio::FileInfo>() {
                entries.push(info);
            }
            false
        });
        if entries.is_empty() {
            return; // pasta vazia ou com erro: nada a ordenar
        }
        let keep = col.selected_names();
        let scroll = col.scrolled.vadjustment().value();
        listing::sort_entries(&mut entries, listing::saved_sort(&col.dir), self.folders_first.get());
        col.suppress.set(true);
        populate(col, &entries);
        load_row_thumbnails(col);
        let found = col.select_names(&keep);
        if !found {
            col.scrolled.vadjustment().set_value(scroll);
        }
        col.suppress.set(false);
        self.on_selection_changed(col.depth);
    }

    /// Lê de novo todas as colunas, mantendo o caminho selecionado.
    pub fn reload(&self) {
        let root = self.columns.borrow().first().map(|c| c.dir.clone());
        if let Some(root) = root {
            self.cancel_reveal();
            let names = self.selection_chain();
            self.set_root_with_path(root, names);
        }
    }

    /// Dá o foco do teclado à coluna mais à direita.
    pub fn grab_focus(&self) {
        let last = self.columns.borrow().last().cloned();
        if let Some(col) = last {
            col.view.grab_focus();
        }
    }

    // ------------------------------------------------------------------
    // Criação e remoção de colunas
    // ------------------------------------------------------------------

    /// Remove todas as colunas depois de `depth` (ou todas, se `None`).
    fn truncate_after(&self, depth: Option<usize>) {
        let keep = depth.map(|d| d + 1).unwrap_or(0);
        let removed: Vec<Rc<Column>> = {
            let mut cols = self.columns.borrow_mut();
            if cols.len() > keep {
                cols.drain(keep..).collect()
            } else {
                Vec::new()
            }
        };
        for col in removed {
            self.hbox.remove(&col.container);
        }
    }

    /// Troca o elemento final (pré-visualização ou espaço vazio).
    fn set_tail(&self, widget: Option<gtk::Widget>) {
        if widget.is_none() {
            *self.preview_file.borrow_mut() = None;
        }
        if let Some(old) = self.tail.borrow_mut().take() {
            self.hbox.remove(&old);
        }
        let widget = widget.or_else(|| self.system_info_tail()).unwrap_or_else(|| {
            // Espaço vazio com o mesmo fundo das listas.
            let filler = gtk::Box::new(gtk::Orientation::Vertical, 0);
            filler.style_context().add_class("view");
            filler.set_hexpand(true);
            filler.upcast()
        });
        self.hbox.pack_start(&widget, true, true, 0);
        widget.show_all();
        *self.tail.borrow_mut() = Some(widget);
    }

    /// Painel de `computer:///` (informações do computador) no lugar do
    /// espaço vazio: só com ela na última coluna, sem seleção, e com o
    /// painel de pré-visualização ligado (Ctrl+Shift+P desliga os dois).
    /// Igual ao que Ícones/Lista/Galeria mostram com nada selecionado.
    fn system_info_tail(&self) -> Option<gtk::Widget> {
        if !self.show_preview.get() {
            return None;
        }
        let cols = self.columns.borrow();
        let last = cols.last()?;
        let is_computer = last.dir.uri() == "computer:///";
        (is_computer && last.view.selection().count_selected_rows() == 0)
            .then(preview::build_computer_root)
    }

    fn append_column(&self, dir: gio::File) -> Rc<Column> {
        // Revelando uma pasta e o usuário abriu outra fora do caminho:
        // desiste da revelação, para os nomes dela não serem procurados na
        // pasta errada nem o foco pular para longe do clique.
        let off_path = self
            .reveal_target
            .borrow()
            .as_ref()
            .is_some_and(|t| !t.equal(&dir) && !t.has_prefix(&dir));
        if off_path {
            self.cancel_reveal();
            self.pending_path.borrow_mut().clear();
            self.focus_after_path.set(false);
        }

        let depth = self.columns.borrow().len();

        // Inherited width: novas colunas usam a largura da coluna anterior,
        // assim o usuário só precisa ajustar uma vez.
        let width = self
            .columns
            .borrow()
            .last()
            .map(|c| c.width.get())
            .unwrap_or(self.default_width.get());

        let store = gtk::ListStore::new(&[
            glib::Type::STRING,
            gio::Icon::static_type(),
            glib::Type::STRING,
            glib::Type::BOOL,
            gio::FileInfo::static_type(),
            gtk::gdk_pixbuf::Pixbuf::static_type(),
        ]);

        let view = gtk::TreeView::with_model(&store);
        view.set_headers_visible(false);
        view.set_enable_search(false); // usamos nosso type-to-select
        view.set_fixed_height_mode(true); // rápido com pastas enormes
        view.set_activate_on_single_click(false);
        view.selection().set_mode(gtk::SelectionMode::Multiple);

        let column = gtk::TreeViewColumn::new();
        column.set_sizing(gtk::TreeViewColumnSizing::Fixed);
        column.set_expand(true);

        // Linhas um pouco mais altas.
        let icon_renderer = gtk::CellRendererPixbuf::new();
        icon_renderer.set_padding(6, 4);
        CellLayoutExt::pack_start(&column, &icon_renderer, false);

        let text_renderer = gtk::CellRendererText::new();
        text_renderer.set_property("ellipsize", pango::EllipsizeMode::Middle);
        CellLayoutExt::pack_start(&column, &text_renderer, true);
        CellLayoutExt::add_attribute(&column, &text_renderer, "text", COL_NAME as i32);

        let arrow_renderer = gtk::CellRendererPixbuf::new();
        arrow_renderer.set_padding(6, 0);
        CellLayoutExt::pack_end(&column, &arrow_renderer, false);

        // Bolinhas das etiquetas, entre o nome e a seta.
        let dots_renderer = crate::tags::dots_renderer(true);
        CellLayoutExt::pack_end(&column, &dots_renderer, false);

        view.append_column(&column);
        let active_flag: Rc<Cell<bool>> = Rc::new(Cell::new(depth == self.active_depth.get()));
        self.setup_row_drawing(&view, &column, &icon_renderer, &text_renderer, &arrow_renderer, &dots_renderer);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_shadow_type(gtk::ShadowType::None);
        scrolled.set_vexpand(true);
        scrolled.add(&view);
        // Ctrl+roda dá zoom; a roda sozinha continua rolando.
        scrolled.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
        let weak = self.me.clone();
        scrolled.connect_scroll_event(move |_, event| {
            let Some(step) = zoom::wheel_step(event) else {
                return glib::Propagation::Proceed;
            };
            if let (Some(step), Some(this)) = (step, weak.upgrade()) {
                let cb = this.zoom_requested.borrow().clone();
                if let Some(cb) = cb {
                    cb(step);
                }
            }
            glib::Propagation::Stop
        });

        // Mensagem para pastas vazias ou sem permissão.
        let message = gtk::Label::new(None);
        message.style_context().add_class("dim-label");
        message.set_line_wrap(true);
        message.set_justify(gtk::Justification::Center);
        message.set_margin_top(24);
        message.set_margin_start(12);
        message.set_margin_end(12);
        message.set_no_show_all(true);

        let overlay = gtk::Overlay::new();
        overlay.add(&scrolled);
        message.set_valign(gtk::Align::Start);
        message.set_halign(gtk::Align::Center);
        overlay.add_overlay(&message);
        overlay.set_overlay_pass_through(&message, true);

        let handle = self.make_resize_handle(depth);

        let container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        container.pack_start(&overlay, false, false, 0);
        container.pack_start(&handle, false, false, 0);

        let col = Rc::new(Column {
            depth,
            dir: dir.clone(),
            store,
            view,
            container,
            scrolled,
            message,
            width: Cell::new(width),
            loaded: Cell::new(false),
            item_count: Cell::new(0),
            pending_select: RefCell::new(None),
            typeahead: RefCell::new(String::new()),
            typeahead_time: Cell::new(0),
            tree_column: column,
            icon_renderer,
            zoom_px: Cell::new(0),
            text_renderer,
            dots_renderer,
            renaming_dir: Rc::new(Cell::new(false)),
            suppress: Cell::new(false),
            monitor: RefCell::new(None),
            refresh_scheduled: Cell::new(false),
            generation: Cell::new(0),
            active: Cell::new(active_flag.get()),
            marked: RefCell::new(Vec::new()),
        });
        col.set_width(width);
        col.set_zoom_sizes(zoom::level(zoom::Kind::Columns));
        if let Some(name) = self.pending_path.borrow_mut().pop_front() {
            *col.pending_select.borrow_mut() = Some(PendingSelect::Name(name));
        }

        self.connect_column_signals(&col);
        self.watch_column(&col);

        // Insere antes do elemento final.
        self.hbox.pack_start(&col.container, false, false, 0);
        self.hbox.reorder_child(&col.container, depth as i32);
        col.container.show_all();

        self.columns.borrow_mut().push(col.clone());
        self.load_column(&col);
        col
    }

    /// Divisória arrastável à direita de cada coluna.
    fn make_resize_handle(&self, depth: usize) -> gtk::EventBox {
        let handle = gtk::EventBox::new();
        handle.set_visible_window(true);
        handle.style_context().add_class("view");
        handle.set_size_request(6, -1);
        handle.add_events(
            gdk::EventMask::BUTTON_PRESS_MASK
                | gdk::EventMask::BUTTON_RELEASE_MASK
                | gdk::EventMask::POINTER_MOTION_MASK,
        );
        let sep = gtk::Separator::new(gtk::Orientation::Vertical);
        sep.set_halign(gtk::Align::End);
        handle.add(&sep);

        handle.connect_realize(|h| {
            if let Some(win) = h.window() {
                let cursor = gdk::Cursor::from_name(&h.display(), "col-resize");
                win.set_cursor(cursor.as_ref());
            }
        });

        // (x inicial do ponteiro, largura inicial)
        let drag: Rc<Cell<Option<(f64, i32)>>> = Rc::new(Cell::new(None));

        let weak = self.me.clone();
        let d = drag.clone();
        handle.connect_button_press_event(move |_, event| {
            if event.button() != 1 {
                return glib::Propagation::Proceed;
            }
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let col = this.columns.borrow().get(depth).cloned();
            let Some(col) = col else {
                return glib::Propagation::Proceed;
            };
            if event.event_type() == gdk::EventType::DoubleButtonPress {
                d.set(None);
                col.autosize();
                this.notify_width(col.width.get());
            } else if event.event_type() == gdk::EventType::ButtonPress {
                d.set(Some((event.root().0, col.width.get())));
            }
            glib::Propagation::Stop
        });

        let weak = self.me.clone();
        let d = drag.clone();
        handle.connect_motion_notify_event(move |_, event| {
            let Some((start_x, start_w)) = d.get() else {
                return glib::Propagation::Proceed;
            };
            if let Some(this) = weak.upgrade() {
                let col = this.columns.borrow().get(depth).cloned();
                if let Some(col) = col {
                    let delta = (event.root().0 - start_x).round() as i32;
                    col.set_width(start_w + delta);
                }
            }
            glib::Propagation::Stop
        });

        let d = drag;
        let weak = self.me.clone();
        handle.connect_button_release_event(move |_, _| {
            if d.take().is_some() {
                if let Some(this) = weak.upgrade() {
                    if let Some(col) = this.column(depth) {
                        this.notify_width(col.width.get());
                    }
                }
            }
            glib::Propagation::Stop
        });

        handle
    }

    fn connect_column_signals(&self, col: &Rc<Column>) {
        let depth = col.depth;

        // Mudança de seleção: abre a próxima coluna ou a pré-visualização.
        let weak = self.me.clone();
        col.view.selection().connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.on_selection_changed(depth);
            }
        });

        // Duplo clique: abre arquivos no aplicativo padrão.
        let weak = self.me.clone();
        col.view.connect_row_activated(move |_, _, _| {
            if let Some(this) = weak.upgrade() {
                this.open_selected(depth);
            }
        });

        // Teclado.
        let weak = self.me.clone();
        col.view.connect_key_press_event(move |_, event| {
            match weak.upgrade() {
                Some(this) => this.on_key_press(depth, event),
                None => glib::Propagation::Proceed,
            }
        });

        // A coluna com foco é a "ativa" (onde colar, criar pasta...).
        let weak = self.me.clone();
        col.view.connect_focus_in_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.set_active_depth(depth);
            }
            glib::Propagation::Proceed
        });

        // Botão direito: menu de contexto.
        let weak = self.me.clone();
        col.view.connect_button_press_event(move |view, event| {
            // Clique do meio numa pasta: abre numa aba nova.
            if event.button() == 2 {
                let (x, y) = event.position();
                if let (Some(this), Some((Some(path), _, _, _))) = (weak.upgrade(), view.path_at_pos(x as i32, y as i32)) {
                    if let Some(col) = this.column(depth) {
                        if let Some(iter) = col.store.iter(&path) {
                            if get_value::<bool>(&col.store, &iter, COL_IS_DIR) {
                                let info = get_value::<gio::FileInfo>(&col.store, &iter, COL_INFO);
                                let uri = listing::child_file(&col.dir, &info).uri().to_string();
                                util::activate_action(view, "open-in-new-tab", Some(&uri.to_variant()));
                            }
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if event.button() != 3 || event.event_type() != gdk::EventType::ButtonPress {
                return glib::Propagation::Proceed;
            }
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(col) = this.column(depth) else {
                return glib::Propagation::Proceed;
            };
            let (x, y) = event.position();
            view.grab_focus();
            this.set_active_depth(depth);
            match view.path_at_pos(x as i32, y as i32) {
                Some((Some(path), _, _, _)) => {
                    if !view.selection().path_is_selected(&path) {
                        col.select_path(&path);
                    }
                }
                _ => view.selection().unselect_all(),
            }
            item_view::popup_context_menu(view, event, &col.selected_items(), Some(&col.dir));
            glib::Propagation::Stop
        });

        // Renomear no próprio lugar.
        let weak = self.me.clone();
        let weak_col = Rc::downgrade(col);
        item_view::setup_inline_rename(&col.text_renderer, col.renaming_dir.clone(), move |path, new_name| {
            let (Some(this), Some(col)) = (weak.upgrade(), weak_col.upgrade()) else { return };
            let Some(iter) = col.store.iter(&path) else { return };
            let info = get_value::<gio::FileInfo>(&col.store, &iter, COL_INFO);
            let cb = this.rename_requested.borrow().clone();
            if let Some(cb) = cb {
                cb(listing::child_file(&col.dir, &info), new_name);
            }
        });

        // Arrastar e soltar.
        let weak_col = Rc::downgrade(col);
        dnd::tree_source(&col.view, move || weak_col.upgrade().map(|c| c.selected_items()).unwrap_or_default());
        let weak_col = Rc::downgrade(col);
        let weak_col2 = Rc::downgrade(col);
        dnd::tree_dest(
            &col.view,
            move || weak_col.upgrade().map(|c| c.dir.clone()),
            move |path| {
                let col = weak_col2.upgrade()?;
                let iter = col.store.iter(path)?;
                // Em Recentes, a linha é uma referência: não se solta "dentro" dela.
                if get_value::<bool>(&col.store, &iter, COL_IS_DIR) && !listing::is_recent(&col.dir) {
                    let info = get_value::<gio::FileInfo>(&col.store, &iter, COL_INFO);
                    Some(listing::child_file(&col.dir, &info))
                } else {
                    None
                }
            },
        );
    }

    /// Desenho das linhas: miniatura ou ícone, seta ">" discreta e o cinza
    /// da seleção quando a coluna não está ativa.
    fn setup_row_drawing(
        &self,
        view: &gtk::TreeView,
        column: &gtk::TreeViewColumn,
        icon: &gtk::CellRendererPixbuf,
        text: &gtk::CellRendererText,
        arrow: &gtk::CellRendererPixbuf,
        dots: &gtk::CellRendererPixbuf,
    ) {
        // Diz se a linha está selecionada numa coluna inativa.
        let state = {
            let weak = self.me.clone();
            let view = view.downgrade();
            move |iter: &gtk::TreeIter| -> Option<(Rc<Palette>, bool, bool, i32)> {
                let this = weak.upgrade()?;
                let view = view.upgrade()?;
                let col = this.columns.borrow().iter().find(|c| c.view == view).cloned();
                let (selected, active) = match col {
                    Some(col) if !col.active.get() => {
                        let marked = view.model().and_then(|m| m.path(iter)).map(|p| col.is_marked(&p)).unwrap_or(false);
                        (marked, false)
                    }
                    _ => (view.selection().iter_is_selected(iter), true),
                };
                Some((this.palette(), selected, active, view.scale_factor()))
            }
        };
        let state = Rc::new(state);

        let st = state.clone();
        CellLayoutExt::set_cell_data_func(
            column,
            icon,
            Some(Box::new(move |_, cell, model, iter| {
                let Some((palette, selected, active, scale)) = st(iter) else { return };
                let thumb = model
                    .value(iter, COL_THUMB as i32)
                    .get::<Option<gtk::gdk_pixbuf::Pixbuf>>()
                    .ok()
                    .flatten();
                let icon: gio::Icon = get_value(model, iter, COL_ICON);
                render::set_cell_image(cell, scale, thumb, &icon);
                render::set_inactive_selection(cell, &palette, selected && !active);
                cell.set_property("sensitive", !is_hidden_row(model, iter));
            })),
        );
        let st = state.clone();
        CellLayoutExt::set_cell_data_func(
            column,
            text,
            Some(Box::new(move |_, cell, model, iter| {
                let Some((palette, selected, active, _)) = st(iter) else { return };
                render::set_inactive_selection(cell, &palette, selected && !active);
                // Itens ocultos aparecem esmaecidos.
                cell.set_property("sensitive", !is_hidden_row(model, iter));
            })),
        );
        let st = state.clone();
        CellLayoutExt::set_cell_data_func(
            column,
            dots,
            Some(Box::new(move |_, cell, model, iter| {
                let Some((palette, selected, active, scale)) = st(iter) else { return };
                let info: gio::FileInfo = get_value(model, iter, COL_INFO);
                crate::tags::set_cell_dots(cell, Some(&info), scale);
                render::set_inactive_selection(cell, &palette, selected && !active);
            })),
        );
        let st = state;
        CellLayoutExt::set_cell_data_func(
            column,
            arrow,
            Some(Box::new(move |_, cell, model, iter| {
                let Some((palette, selected, active, _)) = st(iter) else { return };
                let is_dir: bool = get_value(model, iter, COL_IS_DIR);
                let surface = if !is_dir {
                    None
                } else if selected && active {
                    palette.arrow_selected.clone()
                } else if selected {
                    palette.arrow_inactive.clone()
                } else {
                    palette.arrow_normal.clone()
                };
                cell.set_property("surface", surface.as_ref());
                render::set_inactive_selection(cell, &palette, selected && !active);
                cell.set_property("sensitive", !is_hidden_row(model, iter));
            })),
        );
    }

    fn notify_width(&self, width: i32) {
        self.default_width.set(width);
        let cb = self.width_changed.borrow().clone();
        if let Some(cb) = cb {
            cb(width);
        }
    }

    // ------------------------------------------------------------------
    // Atualização automática (quando a pasta muda no disco)
    // ------------------------------------------------------------------

    fn watch_column(&self, col: &Rc<Column>) {
        let Ok(monitor) = col
            .dir
            .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        else {
            return;
        };
        let weak = self.me.clone();
        let weak_col = Rc::downgrade(col);
        let virtual_dir = listing::refresh_on_change(&col.dir);
        monitor.connect_changed(move |_, file, _, event| {
            use gio::FileMonitorEvent as E;
            if event == E::AttributeChanged && !virtual_dir {
                // Etiquetas mudadas (aqui ou em outro programa): atualiza só
                // aquela linha, sem ler a pasta de novo.
                if let Some(col) = weak_col.upgrade() {
                    refresh_row_tags(&col, file);
                }
                return;
            }
            let mounted_or_unmounted = virtual_dir && matches!(event, E::Changed | E::AttributeChanged);
            if !mounted_or_unmounted
                && !matches!(
                    event,
                    E::Created | E::Deleted | E::MovedIn | E::MovedOut | E::Renamed | E::Moved
                )
            {
                return;
            }
            let (Some(this), Some(col)) = (weak.upgrade(), weak_col.upgrade()) else { return };
            if col.refresh_scheduled.replace(true) {
                return; // já tem uma atualização marcada
            }
            // Junta várias mudanças seguidas numa atualização só.
            let weak = Rc::downgrade(&this);
            let weak_col = Rc::downgrade(&col);
            glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
                let (Some(this), Some(col)) = (weak.upgrade(), weak_col.upgrade()) else { return };
                col.refresh_scheduled.set(false);
                // Não atrapalha quem está renomeando.
                if col.text_renderer.is_editable() {
                    return;
                }
                this.refresh_column(&col, None, false);
            });
        });
        *col.monitor.borrow_mut() = Some(monitor);
    }

    /// Lê de novo uma coluna mantendo a seleção (ou selecionando `select`).
    fn refresh_column(&self, col: &Rc<Column>, select: Option<Vec<String>>, then_rename: bool) {
        let keep = select.unwrap_or_else(|| col.selected_names());
        let generation = col.generation.get() + 1;
        col.generation.set(generation);
        let weak_col = Rc::downgrade(col);
        let weak_self = self.me.clone();
        let dir = col.dir.clone();
        let show_hidden = self.show_hidden.get();
        let scroll = col.scrolled.vadjustment().value();

        glib::MainContext::default().spawn_local(async move {
            let alive = weak_col.clone();
            let result = listing::list_directory(&dir, show_hidden, move || {
                alive.upgrade().map(|c| c.generation.get() == generation).unwrap_or(false)
            })
            .await;
            let (Some(col), Some(this)) = (weak_col.upgrade(), weak_self.upgrade()) else { return };
            if col.generation.get() != generation {
                return;
            }
            col.suppress.set(true);
            match result {
                Ok(mut entries) => {
                    // A ordem é lida agora (pode ter mudado durante a leitura).
                    listing::sort_entries(&mut entries, listing::saved_sort(&dir), this.folders_first.get());
                    populate(&col, &entries);
                    load_row_thumbnails(&col);
                }
                Err(err) => {
                    col.store.clear();
                    col.item_count.set(0);
                    col.show_message(&listing::error_message(&err));
                }
            }
            let found = col.select_names(&keep);
            if !found {
                col.scrolled.vadjustment().set_value(scroll);
            }
            col.suppress.set(false);
            this.on_selection_changed(col.depth);
            this.emit_location_changed();
            if then_rename {
                if let Some(name) = keep.first() {
                    this.start_rename(&col.dir.child(name));
                }
            }
        });
    }

    // ------------------------------------------------------------------
    // Carregamento assíncrono das pastas
    // ------------------------------------------------------------------

    fn load_column(&self, col: &Rc<Column>) {
        let weak_col = Rc::downgrade(col);
        let weak_self = self.me.clone();
        let dir = col.dir.clone();
        let show_hidden = self.show_hidden.get();

        glib::MainContext::default().spawn_local(async move {
            let alive = weak_col.clone();
            let result =
                listing::list_directory(&dir, show_hidden, move || alive.strong_count() > 0).await;
            let Some(col) = weak_col.upgrade() else {
                return; // coluna foi fechada enquanto carregava
            };
            match result {
                Ok(mut entries) => {
                    // A ordem é lida agora (pode ter mudado durante a leitura).
                    let folders_first = weak_self.upgrade().map(|t| t.folders_first.get()).unwrap_or(true);
                    listing::sort_entries(&mut entries, listing::saved_sort(&dir), folders_first);
                    col.suppress.set(true);
                    populate(&col, &entries);
                    col.suppress.set(false);
                    load_row_thumbnails(&col);
                }
                Err(err) => col.show_message(&listing::error_message(&err)),
            }
            col.loaded.set(true);

            if let Some(this) = weak_self.upgrade() {
                this.on_column_loaded(&col);
            }
        });
    }

    fn on_column_loaded(&self, col: &Rc<Column>) {
        let pending = col.pending_select.borrow_mut().take();
        let had_pending = pending.is_some();
        match pending {
            Some(PendingSelect::First) => {
                col.select_first();
            }
            Some(PendingSelect::Name(name)) => {
                if !col.select_name(&name) {
                    // O item não existe mais (ou ficou oculto): para aqui.
                    let rest: Vec<String> = self.pending_path.borrow_mut().drain(..).collect();
                    // Revelando uma pasta: recomeça as colunas nesse passo.
                    // As colunas antigas saíram; nada mais a fazer com `col`.
                    if self.reanchor_reveal(col, &name, rest) {
                        return;
                    }
                }
            }
            None => {}
        }
        // Chegou à pasta revelada: terminou.
        if self.reveal_target.borrow().as_ref().is_some_and(|t| t.equal(&col.dir)) {
            self.cancel_reveal();
        }

        // Fim da reconstrução de um caminho: foca a coluna certa.
        if self.focus_after_path.get() && self.pending_path.borrow().is_empty() {
            let selected_dir = col.single_selected().map(|(_, d)| d).unwrap_or(false);
            if !(had_pending && selected_dir) {
                self.focus_after_path.set(false);
                col.view.grab_focus();
                self.scroll_to_widget(col.container.clone().upcast());
            }
        }

        let is_last = self
            .columns
            .borrow()
            .last()
            .map(|c| Rc::ptr_eq(c, col))
            .unwrap_or(false);
        if is_last {
            self.emit_location_changed();
        }
    }

    // ------------------------------------------------------------------
    // Seleção, abertura e navegação
    // ------------------------------------------------------------------

    fn column(&self, depth: usize) -> Option<Rc<Column>> {
        self.columns.borrow().get(depth).cloned()
    }

    fn on_selection_changed(&self, depth: usize) {
        let Some(col) = self.column(depth) else {
            return;
        };
        if col.view.model().is_none() || col.suppress.get() {
            return; // lista sendo preenchida
        }
        self.emit_selection_changed();
        let selection = col.selected();

        // Se a coluna seguinte já mostra a pasta selecionada, não faz nada.
        if selection.len() == 1 && selection[0].1 {
            let child = listing::child_file(&col.dir, &selection[0].0);
            if let Some(next) = self.column(depth + 1) {
                if next.dir.equal(&child) {
                    if !col.active.get() && col.view.selection().count_selected_rows() > 0 {
                        col.deactivate();
                    }
                    return;
                }
            }
        }

        self.truncate_after(Some(depth));

        if selection.len() == 1 {
            let (info, is_dir) = &selection[0];
            let file = listing::child_file(&col.dir, info);
            if *is_dir {
                let new_col = self.append_column(file);
                self.set_tail(None);
                self.scroll_to_widget(new_col.container.clone().upcast());
            } else if !self.show_preview.get() {
                self.set_tail(None);
            } else {
                let same = self
                    .preview_file
                    .borrow()
                    .as_ref()
                    .map(|f| f.equal(&file))
                    .unwrap_or(false);
                let panel = preview::build(&file, info);
                self.set_tail(Some(panel.clone()));
                *self.preview_file.borrow_mut() = Some(file);
                if !same {
                    self.scroll_to_widget(panel);
                }
            }
        } else if selection.len() > 1 && self.show_preview.get() {
            // Vários itens: ícones empilhados e o total.
            let panel = preview::build_multi(&col.selected_items());
            self.set_tail(Some(panel.clone()));
            self.scroll_to_widget(panel);
        } else {
            self.set_tail(None);
        }
        // Seleção feita por código numa coluna sem foco: vira marca cinza.
        if !col.active.get() && col.view.selection().count_selected_rows() > 0 {
            col.deactivate();
        }
        self.emit_location_changed();
    }

    /// Duplo clique ou Ctrl+↓: abre arquivos; em pastas, entra na coluna.
    fn open_selected(&self, depth: usize) {
        let Some(col) = self.column(depth) else {
            return;
        };
        for (info, is_dir) in col.selected() {
            if is_dir {
                self.enter_next_column(depth);
            } else if crate::mountable::is_virtual(&info) {
                crate::mountable::open(&crate::item_view::Selected::in_dir(&col.dir, info), &col.view);
            } else {
                util::open_with_default_app(&listing::child_file(&col.dir, &info), &col.view);
            }
        }
    }

    /// Seta → : move o foco para a coluna da pasta selecionada.
    fn enter_next_column(&self, depth: usize) {
        let Some(col) = self.column(depth) else {
            return;
        };
        match col.single_selected() {
            Some((_, true)) => {}
            _ => return,
        }
        if let Some(next) = self.column(depth + 1) {
            if next.loaded.get() {
                next.select_first();
            } else {
                *next.pending_select.borrow_mut() = Some(PendingSelect::First);
            }
            next.view.grab_focus();
            self.scroll_to_widget(next.container.clone().upcast());
        }
    }

    /// Seta ← : volta para a coluna anterior.
    fn back_to_previous_column(&self, depth: usize) {
        if depth == 0 {
            return;
        }
        let (Some(col), Some(prev)) = (self.column(depth), self.column(depth - 1)) else {
            return;
        };
        col.clear_selection();
        prev.view.grab_focus();
        self.scroll_to_widget(prev.container.clone().upcast());
    }

    /// Ctrl+↑ : vai para a pasta pai.
    fn go_to_parent(&self, depth: usize) {
        if depth > 0 {
            self.back_to_previous_column(depth);
            return;
        }
        let Some(col) = self.column(0) else {
            return;
        };
        if let Some(parent) = col.dir.parent() {
            let name = col
                .dir
                .basename()
                .map(|b| b.to_string_lossy().to_string())
                .unwrap_or_default();
            self.cancel_reveal();
            self.pending_path.borrow_mut().clear();
            self.set_root_selecting(parent, Some(PendingSelect::Name(name)));
        }
    }

    fn on_key_press(&self, depth: usize, event: &gdk::EventKey) -> glib::Propagation {
        use gdk::keys::constants as key;

        let Some(col) = self.column(depth) else {
            return glib::Propagation::Proceed;
        };
        let keyval = event.keyval();
        let state = event.state() & gtk::accelerator_get_default_mod_mask();
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = state.contains(gdk::ModifierType::MOD1_MASK);
        let plain = state.is_empty();

        if ctrl && (keyval == key::Down || keyval == key::KP_Down) {
            self.open_selected(depth);
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == key::Up || keyval == key::KP_Up) {
            self.go_to_parent(depth);
            return glib::Propagation::Stop;
        }
        if plain && (keyval == key::Right || keyval == key::KP_Right) {
            self.enter_next_column(depth);
            return glib::Propagation::Stop;
        }
        if plain && (keyval == key::Left || keyval == key::KP_Left) {
            self.back_to_previous_column(depth);
            return glib::Propagation::Stop;
        }
        // Espaço logo depois de digitar letras continua a busca por nome.
        let typing = !col.typeahead.borrow().is_empty()
            && glib::monotonic_time() - col.typeahead_time.get() <= TYPEAHEAD_TIMEOUT_US;
        // Enter (renomear), Delete, Ctrl+C/X/V, Espaço (Quick Look)...
        if !(typing && keyval == key::space) && item_view::handle_operation_keys(&col.view, event) {
            return glib::Propagation::Stop;
        }

        // Type-to-select: digitar letras seleciona o primeiro item que começa
        // com elas. As letras se acumulam por 1 segundo.
        if !ctrl && !alt {
            if let Some(ch) = keyval.to_unicode() {
                if !ch.is_control() {
                    let now = glib::monotonic_time();
                    let mut buffer = col.typeahead.borrow_mut();
                    if now - col.typeahead_time.get() > TYPEAHEAD_TIMEOUT_US {
                        buffer.clear();
                    }
                    col.typeahead_time.set(now);
                    buffer.push(ch);
                    let prefix = buffer.clone();
                    drop(buffer);
                    col.select_prefix(&prefix);
                    return glib::Propagation::Stop;
                }
            }
        }

        glib::Propagation::Proceed
    }

    // ------------------------------------------------------------------
    // Rolagem horizontal suave
    // ------------------------------------------------------------------

    /// Rola suavemente até o widget ficar visível. Recalcula o destino a cada
    /// quadro, então funciona mesmo antes de o GTK posicionar a nova coluna.
    fn scroll_to_widget(&self, target: gtk::Widget) {
        let generation = self.scroll_generation.get() + 1;
        self.scroll_generation.set(generation);

        let hadj = self.widget.hadjustment();
        let start_value = hadj.value();
        let start_time: Rc<Cell<Option<i64>>> = Rc::new(Cell::new(None));
        let weak = self.me.clone();
        let hbox = self.hbox.clone();

        self.widget.add_tick_callback(move |_, clock| {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if this.scroll_generation.get() != generation || target.parent().is_none() {
                return glib::ControlFlow::Break;
            }
            let now = clock.frame_time();
            let t0 = match start_time.get() {
                Some(t) => t,
                None => {
                    start_time.set(Some(now));
                    now
                }
            };

            // Posição do alvo dentro da faixa de colunas.
            let Some((x, _)) = target.translate_coordinates(&hbox, 0, 0) else {
                return glib::ControlFlow::Continue;
            };
            let w = target.allocated_width().min(hadj.page_size() as i32);
            let page = hadj.page_size();
            let (x, w) = (x as f64, w as f64);
            let destination = if x + w > start_value + page {
                x + w - page
            } else if x < start_value {
                x
            } else {
                start_value
            };
            let destination = destination.clamp(0.0, (hadj.upper() - page).max(0.0));

            let t = ((now - t0) as f64 / SCROLL_ANIMATION_US as f64).min(1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            hadj.set_value(start_value + (destination - start_value) * eased);

            if t >= 1.0 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }
}

/// Preenche o modelo de uma coluna (com a lista desconectada, para ser rápido).
fn populate(col: &Column, entries: &[gio::FileInfo]) {
    col.view.set_model(None::<&gtk::ListStore>);
    col.store.clear();
    let mut dots = 0;
    for info in entries {
        dots = dots.max(crate::tags::dots_width(info));
        let is_dir = info.file_type() == gio::FileType::Directory;
        let icon = util::item_icon(info);
        let arrow: Option<&str> = if is_dir { Some("go-next-symbolic") } else { None };
        col.store.insert_with_values(
            None,
            &[
                (COL_NAME, &info.display_name().to_string()),
                (COL_ICON, &icon),
                (COL_ARROW, &arrow),
                (COL_IS_DIR, &is_dir),
                (COL_INFO, info),
            ],
        );
    }
    // Antes de devolver o modelo, para as linhas já serem medidas certo.
    crate::tags::set_dots_width(&col.dots_renderer, dots);
    col.view.set_model(Some(&col.store));
    col.item_count.set(entries.len());
    if entries.is_empty() {
        col.show_message(tr!("Pasta vazia"));
    } else {
        col.message.hide();
    }
}

/// Guarda as etiquetas novas na linha do item e avisa o GTK que ela mudou.
fn set_row_tags(col: &Column, file: &gio::File, tags: &[String]) {
    let Some(name) = file.basename().map(|b| b.to_string_lossy().to_string()) else { return };
    let Some(path) = col.find_path(&name) else { return };
    let Some(iter) = col.store.iter(&path) else { return };
    let info: gio::FileInfo = get_value(&col.store, &iter, COL_INFO);
    crate::tags::set_on_info(&info, tags);
    // A largura das bolinhas é a mesma em todas as linhas: a do item com
    // mais etiquetas. Se mudou, o GTK precisa medir a coluna de novo.
    let mut dots = 0;
    col.store.foreach(|model, _, iter| {
        dots = dots.max(crate::tags::dots_width(&get_value(model, iter, COL_INFO)));
        false
    });
    if crate::tags::set_dots_width(&col.dots_renderer, dots) {
        col.tree_column.queue_resize();
    }
    col.store.row_changed(&path, &iter);
}

/// Lê de novo as etiquetas de um item (mudadas por outro programa).
fn refresh_row_tags(col: &Rc<Column>, file: &gio::File) {
    let file = file.clone();
    let weak_col = Rc::downgrade(col);
    glib::MainContext::default().spawn_local(async move {
        let fresh = file
            .query_info_future(crate::tags::GIO_ATTR, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
            .await;
        let (Ok(fresh), Some(col)) = (fresh, weak_col.upgrade()) else { return };
        let tags = crate::tags::of_info(&fresh);
        // Só mexe na linha se mudou (evita trabalho a cada "touch" ou chmod).
        let Some(path) = file.basename().and_then(|b| col.find_path(&b.to_string_lossy())) else { return };
        let Some(iter) = col.store.iter(&path) else { return };
        let info: gio::FileInfo = get_value(&col.store, &iter, COL_INFO);
        if crate::tags::of_info(&info) != tags {
            set_row_tags(&col, &file, &tags);
        }
    });
}

/// Carrega miniaturas pequenas (fotos, vídeos, PDFs) para as linhas da
/// coluna, uma por vez, sem travar a interface.
fn load_row_thumbnails(col: &Rc<Column>) {
    let generation = col.generation.get();
    let scale = col.view.scale_factor();
    let px = col.zoom_px.get();
    let max_thumbs = zoom::max_thumbnails(MAX_ROW_THUMBNAILS, px);
    let mut jobs = Vec::new();
    if let Some(iter) = col.store.iter_first() {
        loop {
            let info: gio::FileInfo = get_value(&col.store, &iter, COL_INFO);
            let ct = util::content_type(&info).unwrap_or_default();
            let wanted = ct.starts_with("image/") || ct.starts_with("video/") || ct == "application/pdf";
            if wanted && info.file_type() != gio::FileType::Directory {
                if let Some(rowref) = col.store.path(&iter).and_then(|p| gtk::TreeRowReference::new(&col.store, &p)) {
                    jobs.push((rowref, info));
                }
            }
            if jobs.len() >= max_thumbs || !col.store.iter_next(&iter) {
                break;
            }
        }
    }
    if jobs.is_empty() {
        return;
    }
    let weak = Rc::downgrade(col);
    let dir = col.dir.clone();
    glib::MainContext::default().spawn_local(async move {
        for (rowref, info) in jobs {
            let file = listing::child_file(&dir, &info);
            let pb = thumbnails::preview_pixbuf(file, info, px * scale).await;
            let Some(col) = weak.upgrade() else { return };
            // Pasta lida de novo ou zoom mudado: outra leitura já começou.
            if col.generation.get() != generation || col.zoom_px.get() != px {
                return;
            }
            if let (Some(pb), Some(path)) = (pb, rowref.path()) {
                if let Some(iter) = col.store.iter(&path) {
                    col.store.set_value(&iter, COL_THUMB, &pb.to_value());
                }
            }
        }
    });
}

/// O item é oculto (nome com ponto, listado no ".hidden" ou cópia de
/// segurança "~")?
fn is_hidden_row(model: &gtk::TreeModel, iter: &gtk::TreeIter) -> bool {
    let info: gio::FileInfo = get_value(model, iter, COL_INFO);
    info.is_hidden() || info.is_backup()
}
