//! Visualizações "Lista" e "Ícones". As duas mostram uma pasta só e
//! compartilham o mesmo código de leitura, ordenação, teclado, menu de
//! contexto, arrastar e soltar e renomear no lugar.
//!
//! A Lista também é usada para mostrar os resultados da busca (com uma
//! coluna extra "Local").

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::dnd;
use crate::item_view::{self, Selected};
use crate::listing;
use crate::render;
use crate::thumbnails;
use crate::zoom;
use crate::util;

// Colunas do modelo.
const COL_NAME: u32 = 0;
const COL_ICON: u32 = 1;
const COL_IS_DIR: u32 = 2;
const COL_INFO: u32 = 3;
const COL_MTIME: u32 = 4; // segundos (para ordenar)
const COL_MTIME_TEXT: u32 = 5;
const COL_SIZE: u32 = 6; // bytes (para ordenar; pastas = -1)
const COL_SIZE_TEXT: u32 = 7;
const COL_TYPE_TEXT: u32 = 8;
const COL_THUMB: u32 = 9; // miniatura (só na visualização Ícones)
const COL_FILE: u32 = 10; // o arquivo (gio::File)
const COL_LOCATION: u32 = 11; // pasta onde está (resultados da busca)
const COL_SENSITIVE: u32 = 12; // falso para itens ocultos (aparecem esmaecidos)
const COL_DUMMY: u32 = 13; // linha provisória "Carregando…" dentro de pastas fechadas
const COL_SORTKEY: u32 = 14; // chave de ordenação natural pré-calculada (rápida)

/// Em COL_MTIME e COL_SIZE: valor que não pôde ser lido (vai para o fim).
const NO_VALUE: i64 = i64::MIN;

const TYPEAHEAD_TIMEOUT_US: i64 = 1_000_000;
const ICON_THUMB_SIZE: i32 = 64;
const ROW_ICON_SIZE: i32 = 16;
const MAX_THUMBNAILS: usize = 2000;
/// A partir daqui, mostrar a pasta (ou mudar o zoom nos Ícones) leva tempo
/// perceptível (Ícones: ~0,4 s com 5.000 itens; 1,7 s com 20.000): antes,
/// um aviso aparece na tela, para a área nunca ficar vazia sem explicação
/// (parecendo que os arquivos sumiram). Abaixo disso o aviso só piscaria.
const BUSY_NOTICE_ITEMS: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    List,
    Icons,
    /// Lista de resultados da busca.
    Search,
    /// Galeria: imagem grande em cima, tira de miniaturas embaixo (Ctrl+4).
    Gallery,
}

/// Algo calculado em segundo plano para uma linha.
#[derive(Default)]
struct RowUpdate {
    thumb: Option<gtk::gdk_pixbuf::Pixbuf>,
    size: Option<u64>,
}

/// Partes da Galeria.
struct Gallery {
    area: gtk::DrawingArea,
    title: gtk::Label,
    detail: gtk::Label,
    image: RefCell<Option<gtk::gdk_pixbuf::Pixbuf>>,
    /// Ícones do tema não são ampliados além do tamanho natural.
    is_icon: Cell<bool>,
    showing: RefCell<Option<gio::File>>,
    generation: Cell<u64>,
}

/// Ordem atual de uma visualização: uma das ordens do menu (gravada por
/// pasta) ou uma ordem só do cabeçalho, que não é gravada ("Origem" em
/// Downloads, "Local" na busca).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ViewSort {
    By(listing::SortBy),
    Origin,
    Location,
}

/// Colunas clicáveis do cabeçalho da Lista.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Header {
    Name,
    Location,
    Mtime,
    Size,
    Type,
    Origin,
}

/// Lido pela função de ordenação do modelo a cada comparação.
struct SortState {
    by: Cell<ViewSort>,
    folders_first: Cell<bool>,
}

type LoadedCallback = Rc<dyn Fn(&gio::File, usize)>;
type NavigateCallback = Rc<dyn Fn(gio::File, Option<String>)>;
type RenameCallback = Rc<dyn Fn(gio::File, String)>;

pub struct FolderView {
    /// Widget principal, para pôr na janela.
    pub widget: gtk::Overlay,
    mode: Mode,
    /// Árvore: na Lista, pastas podem ser abertas no lugar (triângulos).
    store: gtk::TreeStore,
    tree: Option<gtk::TreeView>,
    icons: Option<gtk::IconView>,
    name_column: Option<gtk::TreeViewColumn>,
    /// Colunas clicáveis do cabeçalho (só na Lista e na busca).
    headers: Vec<(gtk::TreeViewColumn, Header)>,
    sort: Rc<SortState>,
    /// Bolinhas das etiquetas na Lista (largura fixa, igual em todas as linhas).
    list_dots: Option<gtk::CellRendererPixbuf>,
    /// Bolinhas nos Ícones e na Galeria: tamanho fixo, igual em todos os
    /// itens (altura zero se nenhum item da pasta tem etiqueta).
    grid_dots: Option<gtk::CellRendererPixbuf>,
    text_renderer: gtk::CellRendererText,
    renaming_dir: Rc<Cell<bool>>,
    message: gtk::Label,
    scrolled: gtk::ScrolledWindow,
    dir: RefCell<Option<gio::File>>,
    generation: Cell<u64>,
    show_hidden: Cell<bool>,
    /// Precisa recarregar (ex.: mudou a opção de arquivos ocultos).
    stale: Cell<bool>,
    count: Cell<usize>,
    typeahead: RefCell<String>,
    typeahead_time: Cell<i64>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    refresh_scheduled: Cell<bool>,
    loaded: RefCell<Option<LoadedCallback>>,
    navigate: RefCell<Option<NavigateCallback>>,
    rename_requested: RefCell<Option<RenameCallback>>,
    selection_changed: RefCell<Option<Rc<dyn Fn()>>>,
    /// Pastas abertas na Lista (triângulo) e quem vigia cada uma.
    expanded_monitors: RefCell<HashMap<String, gio::FileMonitor>>,
    /// Pastas a reabrir depois de uma atualização.
    pending_expand: RefCell<HashSet<String>>,
    /// Itens selecionados dentro de pastas abertas, a selecionar de novo.
    pending_reselect: RefCell<HashSet<String>>,
    /// Calcular o tamanho das pastas (Lista).
    compute_sizes: Cell<bool>,
    size_cancel: RefCell<Arc<AtomicBool>>,
    /// Ignora "pasta fechada" enquanto trocamos o conteúdo por código.
    replacing_children: Cell<bool>,
    /// Ordem a aplicar quando a busca terminar (durante a busca os
    /// resultados chegam na ordem em que são achados: os mais próximos antes).
    deferred_sort: Cell<Option<(gtk::SortColumn, gtk::SortType)>>,
    /// Miniaturas e tamanhos prontos, esperando para entrar na lista
    /// (aplicados em lote numa passada só: endereço → atualização).
    pending_updates: RefCell<HashMap<String, RowUpdate>>,
    updates_scheduled: Cell<bool>,
    gallery: Option<Gallery>,
    /// Ícone/miniatura de cada item (Lista, busca e Ícones; a Galeria não tem zoom).
    image_renderer: Option<gtk::CellRendererPixbuf>,
    /// Aviso de trabalho demorado, por cima da lista.
    busy: gtk::Box,
    busy_label: gtk::Label,
    /// Conta os zooms adiados (pasta grande): só o último é aplicado.
    zoom_job: Cell<u64>,
    /// Zoom aplicado (px do ícone).
    zoom_px: Cell<i32>,
    zoom_requested: RefCell<Option<zoom::StepCallback>>,
    me: Weak<FolderView>,
}

thread_local! {
    /// Tamanhos de pastas já calculados (endereço → bytes, quando).
    static SIZE_CACHE: RefCell<HashMap<String, (u64, std::time::Instant)>> = RefCell::new(HashMap::new());
}
const SIZE_CACHE_SECS: u64 = 30;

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

impl FolderView {
    pub fn new(mode: Mode) -> Rc<Self> {
        let store = gtk::TreeStore::new(&[
            glib::Type::STRING,
            gio::Icon::static_type(),
            glib::Type::BOOL,
            gio::FileInfo::static_type(),
            glib::Type::I64,
            glib::Type::STRING,
            glib::Type::I64,
            glib::Type::STRING,
            glib::Type::STRING,
            gtk::gdk_pixbuf::Pixbuf::static_type(),
            gio::File::static_type(),
            glib::Type::STRING,
            glib::Type::BOOL,
            glib::Type::BOOL,
            glib::Type::STRING,
        ]);
        let sort = Rc::new(SortState {
            by: Cell::new(ViewSort::By(listing::SortBy::Name)),
            folders_first: Cell::new(true),
        });
        install_sort_func(&store, sort.clone());
        // Sempre esta coluna, sempre crescente: a ordem de verdade está em `sort`.
        store.set_sort_column_id(gtk::SortColumn::Index(COL_NAME), gtk::SortType::Ascending);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_shadow_type(gtk::ShadowType::None);
        scrolled.set_hexpand(true);
        scrolled.set_vexpand(true);

        // Ícones: nome em até 3 linhas, com tamanho fixo (o GTK não precisa
        // medir o texto de cada item; pastas enormes abrem rápido).
        let text_renderer = if mode == Mode::Icons {
            render::lines_text_renderer()
        } else {
            gtk::CellRendererText::new()
        };
        let mut headers = Vec::new();
        let mut grid_dots = None;
        let (tree, icons, name_column, list_dots, image_renderer) = match mode {
            Mode::List | Mode::Search => {
                scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
                let (tree, name_column, icon, dots, cols) = build_list(&store, &text_renderer, mode == Mode::Search);
                headers = cols;
                scrolled.add(&tree);
                (Some(tree), None, Some(name_column), Some(dots), Some(icon))
            }
            Mode::Icons => {
                scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
                let (icons, pixbuf, dots) = build_icons(&text_renderer);
                grid_dots = Some(dots);
                scrolled.add(&icons);
                (None, Some(icons), None, None, Some(pixbuf))
            }
            Mode::Gallery => {
                // A tira rola na horizontal.
                scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
                scrolled.set_vexpand(false);
                let (strip, dots) = build_strip();
                grid_dots = Some(dots);
                scrolled.add(&strip);
                (None, Some(strip), None, None, None)
            }
        };

        // Galeria: área da imagem grande + legenda, acima da tira.
        let (gallery, main_child): (Option<Gallery>, gtk::Widget) = if mode == Mode::Gallery {
            let area = gtk::DrawingArea::new();
            area.set_vexpand(true);
            area.set_hexpand(true);
            let title = gtk::Label::new(None);
            title.set_ellipsize(pango::EllipsizeMode::Middle);
            let detail = gtk::Label::new(None);
            detail.style_context().add_class("dim-label");
            let top = gtk::Box::new(gtk::Orientation::Vertical, 2);
            top.style_context().add_class("view");
            top.pack_start(&area, true, true, 0);
            top.pack_start(&title, false, false, 0);
            top.pack_start(&detail, false, false, 0);
            detail.set_margin_bottom(10);
            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
            vbox.pack_start(&top, true, true, 0);
            vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
            vbox.pack_start(&scrolled, false, false, 0);
            (
                Some(Gallery {
                    area,
                    title,
                    detail,
                    image: RefCell::new(None),
                    is_icon: Cell::new(false),
                    showing: RefCell::new(None),
                    generation: Cell::new(0),
                }),
                vbox.upcast(),
            )
        } else {
            (None, scrolled.clone().upcast())
        };

        let message = gtk::Label::new(None);
        message.style_context().add_class("dim-label");
        message.set_line_wrap(true);
        message.set_justify(gtk::Justification::Center);
        message.set_valign(gtk::Align::Center);
        message.set_halign(gtk::Align::Center);
        message.set_no_show_all(true);

        let widget = gtk::Overlay::new();
        widget.add(&main_child);
        widget.add_overlay(&message);
        widget.set_overlay_pass_through(&message, true);

        // Aviso de trabalho demorado ("Exibindo 50.000 itens…"), no estilo de
        // notificação do tema (com fundo: fica legível por cima dos itens).
        let busy_label = gtk::Label::new(None);
        let busy = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        busy.style_context().add_class("app-notification");
        busy.add(&busy_label);
        busy.set_valign(gtk::Align::Center);
        busy.set_halign(gtk::Align::Center);
        busy_label.show();
        busy.set_no_show_all(true);
        widget.add_overlay(&busy);
        widget.set_overlay_pass_through(&busy, true);

        let view = Rc::new_cyclic(|me| Self {
            widget,
            mode,
            store,
            tree,
            icons,
            name_column,
            headers,
            sort,
            list_dots,
            grid_dots,
            text_renderer,
            renaming_dir: Rc::new(Cell::new(false)),
            message,
            scrolled,
            dir: RefCell::new(None),
            generation: Cell::new(0),
            show_hidden: Cell::new(false),
            stale: Cell::new(false),
            count: Cell::new(0),
            typeahead: RefCell::new(String::new()),
            typeahead_time: Cell::new(0),
            monitor: RefCell::new(None),
            refresh_scheduled: Cell::new(false),
            loaded: RefCell::new(None),
            navigate: RefCell::new(None),
            rename_requested: RefCell::new(None),
            selection_changed: RefCell::new(None),
            expanded_monitors: RefCell::new(HashMap::new()),
            pending_expand: RefCell::new(HashSet::new()),
            pending_reselect: RefCell::new(HashSet::new()),
            compute_sizes: Cell::new(true),
            size_cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
            replacing_children: Cell::new(false),
            deferred_sort: Cell::new(None),
            pending_updates: RefCell::new(HashMap::new()),
            updates_scheduled: Cell::new(false),
            gallery,
            image_renderer,
            busy,
            busy_label,
            zoom_job: Cell::new(0),
            zoom_px: Cell::new(0),
            zoom_requested: RefCell::new(None),
            me: me.clone(),
        });
        view.set_model_attached(true);
        view.set_dots_width(0);
        view.connect_signals();
        view.setup_zoom();
        for (column, header) in &view.headers {
            let weak = view.me.clone();
            let header = *header;
            column.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_header_clicked(header);
                }
            });
        }
        view.update_sort_indicators();
        // Etiquetas mudadas pelo Colunas: atualiza a linha na hora e ajusta o
        // espaço das bolinhas (a primeira etiqueta da pasta cria a fileira).
        let weak = view.me.clone();
        crate::tags::connect_changed(move |file, tags| {
            let Some(this) = weak.upgrade() else { return false };
            if let Some(path) = this.find_file(file) {
                if let Some(iter) = this.store.iter(&path) {
                    let info: gio::FileInfo = get_value(&this.store, &iter, COL_INFO);
                    crate::tags::set_on_info(&info, tags);
                    this.fit_dots();
                    this.store.row_changed(&path, &iter);
                }
            }
            true
        });
        view.setup_gallery();
        view
    }

    // ------------------------------------------------------------------
    // Galeria
    // ------------------------------------------------------------------

    fn setup_gallery(&self) {
        let Some(g) = &self.gallery else { return };
        // A roda sozinha anda a tira para os lados, igual a Shift+roda (a
        // tira não tem barra vertical). Só existe na Galeria.
        self.scrolled.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
        self.scrolled.connect_scroll_event(|scrolled, event| {
            let Some(dx) = strip_wheel_dx(event.state(), event.direction(), event.delta()) else {
                return glib::Propagation::Proceed;
            };
            let adj = scrolled.hadjustment();
            // Mesmo passo que o GTK usa na roda.
            let unit = adj.page_size().powf(2.0 / 3.0);
            let max = (adj.upper() - adj.page_size()).max(adj.lower());
            adj.set_value((adj.value() + dx * unit).clamp(adj.lower(), max));
            glib::Propagation::Stop
        });
        let weak = self.me.clone();
        g.area.connect_draw(move |area, cr| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            let Some(g) = &this.gallery else { return glib::Propagation::Proceed };
            let Some(pb) = g.image.borrow().clone() else { return glib::Propagation::Proceed };
            let margin = 24.0;
            let (w, h) = (area.allocated_width() as f64, area.allocated_height() as f64);
            let factor = area.scale_factor() as f64;
            // Tamanho "lógico" da imagem (a miniatura pode ter mais pixels em HiDPI).
            let (pw, ph) = (pb.width() as f64 / factor, pb.height() as f64 / factor);
            let mut scale = ((w - 2.0 * margin) / pw).min((h - 2.0 * margin) / ph);
            if g.is_icon.get() {
                scale = scale.min(1.0);
            }
            if scale <= 0.0 {
                return glib::Propagation::Proceed;
            }
            let (dw, dh) = (pw * scale, ph * scale);
            cr.translate((w - dw) / 2.0, (h - dh) / 2.0);
            cr.scale(scale / factor, scale / factor);
            use gtk::gdk::prelude::GdkContextExt;
            cr.set_source_pixbuf(&pb, 0.0, 0.0);
            let _ = cr.paint();
            glib::Propagation::Proceed
        });
    }

    /// Mostra em tamanho grande o item selecionado na tira.
    fn update_gallery(&self) {
        let Some(g) = &self.gallery else { return };
        let sel = self.selection();
        let Some(item) = sel.into_iter().next() else {
            // Nada selecionado: seleciona o primeiro.
            if let Some(first) = self.store.iter_first().and_then(|it| self.store.path(&it)) {
                self.select_path(&first);
            } else {
                *g.image.borrow_mut() = None;
                *g.showing.borrow_mut() = None;
                g.title.set_text("");
                g.detail.set_text("");
                g.area.queue_draw();
            }
            return;
        };
        if g.showing.borrow().as_ref().map(|f| f.equal(&item.file)).unwrap_or(false) {
            return;
        }
        *g.showing.borrow_mut() = Some(item.file.clone());
        let generation = g.generation.get() + 1;
        g.generation.set(generation);

        g.title.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(item.info.display_name().as_str())));
        let kind = util::type_description(&item.info);
        g.detail.set_text(&if item.is_dir() {
            kind
        } else {
            format!("{kind} — {}", util::format_size(item.info.size().max(0) as u64))
        });

        // Primeiro o ícone (na hora); depois a imagem de verdade.
        let factor = g.area.scale_factor();
        let icon = util::item_icon(&item.info);
        let icon_pb = gtk::IconTheme::default()
            .and_then(|t| t.lookup_by_gicon_for_scale(&icon, 256, factor, gtk::IconLookupFlags::FORCE_SIZE))
            .and_then(|i| i.load_icon().ok());
        *g.image.borrow_mut() = icon_pb;
        g.is_icon.set(true);
        g.area.queue_draw();

        let ct = util::content_type(&item.info).unwrap_or_default();
        let wants_image = ct.starts_with("image/") || ct.starts_with("video/") || ct == "application/pdf";
        if item.is_dir() || !wants_image {
            return;
        }
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let pb = if crate::svg_preview::is_svg_type(&ct) {
                // SVG: desenhado no processo filho seguro, na resolução da tela.
                crate::svg_preview::render_file(&item.file, 2048, 2048, None).await.ok().map(|r| r.pixbuf)
            } else if ct.starts_with("image/") && item.file.path().is_some() {
                thumbnails::load_large(item.file.path().unwrap(), 2048, crate::gif_preview::is_gif(&ct)).await
            } else {
                thumbnails::preview_pixbuf(item.file.clone(), item.info.clone(), 512 * factor).await
            };
            let Some(this) = weak.upgrade() else { return };
            let Some(g) = &this.gallery else { return };
            if g.generation.get() != generation {
                return;
            }
            if let Some(pb) = pb {
                *g.image.borrow_mut() = Some(pb);
                g.is_icon.set(false);
                g.area.queue_draw();
            }
        });
    }

    /// Chamado quando a pasta termina de carregar (pasta, nº de itens).
    pub fn connect_loaded<F: Fn(&gio::File, usize) + 'static>(&self, f: F) {
        *self.loaded.borrow_mut() = Some(Rc::new(f));
    }

    /// Chamado quando o usuário quer entrar numa pasta (duplo clique,
    /// Ctrl+↓) ou subir (Ctrl+↑). O segundo valor é o item a selecionar.
    pub fn connect_navigate<F: Fn(gio::File, Option<String>) + 'static>(&self, f: F) {
        *self.navigate.borrow_mut() = Some(Rc::new(f));
    }

    pub fn connect_rename_requested<F: Fn(gio::File, String) + 'static>(&self, f: F) {
        *self.rename_requested.borrow_mut() = Some(Rc::new(f));
    }

    pub fn connect_selection_changed<F: Fn() + 'static>(&self, f: F) {
        *self.selection_changed.borrow_mut() = Some(Rc::new(f));
    }

    pub fn location(&self) -> Option<gio::File> {
        self.dir.borrow().clone()
    }

    /// Mostrar ou não arquivos ocultos (vale na próxima leitura da pasta).
    pub fn set_show_hidden(&self, show: bool) {
        if self.show_hidden.replace(show) != show {
            self.stale.set(true);
        }
    }

    /// Mostra a pasta, só lendo de novo se for preciso.
    pub fn ensure_location(&self, dir: &gio::File, select: Option<String>) {
        let same = self.location().map(|d| d.equal(dir)).unwrap_or(false);
        if same && !self.stale.get() && select.is_none() {
            // A ordem pode ter sido trocada em outro modo desde a última vez.
            self.adopt_saved_sort(dir, true);
            let cb = self.loaded.borrow().clone();
            if let Some(cb) = cb {
                cb(dir, self.count.get());
            }
        } else {
            self.set_location(dir, select);
        }
    }

    pub fn grab_focus(&self) {
        self.view_widget().grab_focus();
    }

    /// Widget da lista/ícones (para o Quick Look repassar as setas).
    pub fn view_widget(&self) -> gtk::Widget {
        match (&self.tree, &self.icons) {
            (Some(t), _) => t.clone().upcast(),
            (_, Some(i)) => i.clone().upcast(),
            _ => unreachable!(),
        }
    }

    fn set_model_attached(&self, attached: bool) {
        let model = attached.then_some(&self.store);
        if let Some(t) = &self.tree {
            t.set_model(model);
        }
        self.set_grid_attached(attached);
    }

    /// Grade (Ícones e Galeria). O GTK procura cada item da grade pela
    /// posição, e o TreeStore acha a posição N percorrendo a lista desde o
    /// começo: em pastas grandes o custo crescia com o quadrado dos itens
    /// (20 000 itens: 42 s). O TreeModelFilter (sem filtrar nada) guarda as
    /// posições; itens, ordem e posições continuam os mesmos do TreeStore.
    fn set_grid_attached(&self, attached: bool) {
        let Some(grid) = &self.icons else { return };
        if attached {
            grid.set_model(Some(&grid_index(&self.store)));
        } else {
            // A grade solta o índice e ele é destruído (deixa de receber os
            // avisos do TreeStore: inserir e remover linhas fica barato).
            grid.set_model(None::<&gtk::TreeModel>);
        }
    }

    /// Faz a grade medir os itens de novo (o GTK não percebe sozinho quando
    /// muda o tamanho fixo de um desenhista). Só pela API pública: mudar o
    /// espaçamento interno faz a grade esquecer os tamanhos medidos.
    fn relayout_grid(&self) {
        if let Some(grid) = &self.icons {
            let padding = grid.item_padding();
            grid.set_item_padding(padding + 1);
            grid.set_item_padding(padding);
        }
    }

    /// Mostra uma pasta. `select` é o nome do item a selecionar no fim.
    pub fn set_location(&self, dir: &gio::File, select: Option<String>) {
        // Outra pasta: vale a ordem lembrada dela (a ordem por "Origem", só
        // do cabeçalho, fica para trás). As linhas antigas saem logo abaixo.
        let same = self.location().is_some_and(|d| d.equal(dir));
        if !same {
            self.sort.by.set(ViewSort::By(listing::saved_sort(dir)));
            self.update_sort_indicators();
        }
        // Coluna "Origem": só em Downloads.
        let downloads = is_downloads(dir);
        for (column, header) in &self.headers {
            if *header == Header::Origin {
                column.set_visible(downloads);
            }
        }
        *self.dir.borrow_mut() = Some(dir.clone());
        // A grade removeria os itens um a um (custo quadrático em pastas
        // grandes); desligada, não vê a remoção. É ligada de novo em `load`.
        self.set_grid_attached(false);
        self.store.clear();
        self.set_dots_width(0);
        self.count.set(0);
        self.message.hide();
        self.watch(dir);
        self.load(select.map(|s| vec![s]), false, false);
    }

    /// Lê a pasta de novo, mantendo a seleção (se possível).
    pub fn reload(&self) {
        self.load(None, true, false);
    }

    /// Lê de novo a pasta e seleciona `names` (depois de colar, renomear...).
    pub fn reveal(&self, dir: &gio::File, names: Vec<String>, then_rename: bool) {
        if self.location().map(|d| d.equal(dir)).unwrap_or(false) {
            self.load(Some(names), true, then_rename);
            return;
        }
        // Pasta aberta com o triângulo dentro da Lista.
        if let (Some(tree), Some(path)) = (&self.tree, self.find_file(dir)) {
            if tree.row_expanded(&path) {
                if let Some(rowref) = gtk::TreeRowReference::new(&self.store, &path) {
                    self.load_children(rowref, dir.clone(), Some(names), then_rename);
                }
            }
        }
    }

    /// Calcular ou não o tamanho das pastas na Lista.
    pub fn set_compute_sizes(&self, on: bool) {
        if self.compute_sizes.replace(on) != on && self.mode == Mode::List && self.location().is_some() {
            self.reload();
        }
    }

    fn load(&self, select: Option<Vec<String>>, keep_selection: bool, then_rename: bool) {
        let Some(dir) = self.location() else { return };
        // Ao ler de novo (F5, mudança no disco), adota a ordem gravada, que
        // pode ter sido trocada em outra aba. As linhas novas já entram nela.
        self.adopt_saved_sort(&dir, false);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.stale.set(false);
        let select = select.or_else(|| keep_selection.then(|| self.selected_names()));
        let scroll = self.scrolled.vadjustment().value();
        // Lembra as pastas abertas (triângulos) para reabrir depois.
        if keep_selection {
            let expanded = self.expanded_uris();
            self.pending_expand.borrow_mut().extend(expanded);
            let inner: Vec<String> = self
                .selection()
                .iter()
                .filter(|s| !s.file.parent().map(|p| p.equal(&dir)).unwrap_or(true))
                .map(|s| s.file.uri().to_string())
                .collect();
            self.pending_reselect.borrow_mut().extend(inner);
        } else {
            self.pending_expand.borrow_mut().clear();
            self.pending_reselect.borrow_mut().clear();
        }
        self.expanded_monitors.borrow_mut().clear();
        self.size_cancel.borrow().store(true, Ordering::Relaxed);
        *self.size_cancel.borrow_mut() = Arc::new(AtomicBool::new(false));

        let weak = self.me.clone();
        let show_hidden = self.show_hidden.get();
        glib::MainContext::default().spawn_local(async move {
            let alive = {
                let weak = weak.clone();
                move || {
                    weak.upgrade()
                        .map(|v| v.generation.get() == generation)
                        .unwrap_or(false)
                }
            };
            let result = listing::list_directory(&dir, show_hidden, &alive).await;
            if !alive() {
                return;
            }
            let total = result.as_ref().map(|e| e.len()).unwrap_or(0);
            if total >= BUSY_NOTICE_ITEMS {
                let Some(this) = weak.upgrade() else { return };
                this.show_busy(&trn!(
                    "Exibindo {} item…",
                    "Exibindo {} itens…",
                    total,
                    crate::i18n::format_number(total as u64)
                ));
                let shown: gtk::Widget = this.widget.clone().upcast();
                drop(this);
                wait_painted(&shown).await;
                if !alive() {
                    return; // outra leitura começou; ela tira o aviso
                }
            }
            let Some(this) = weak.upgrade() else { return };
            // Desligada da tela, a lista não processa linha a linha a
            // remoção e a inserção.
            this.set_model_attached(false);
            this.store.clear();
            this.set_dots_width(0);
            match result {
                Ok(entries) => {
                    let items: Vec<(gio::File, gio::FileInfo)> =
                        entries.into_iter().map(|i| (listing::child_file(&dir, &i), i)).collect();
                    this.insert_rows(None, &items);
                    if items.is_empty() {
                        this.show_message(tr!("Pasta vazia"));
                    } else {
                        this.message.hide();
                    }
                }
                Err(err) => this.show_message(&listing::error_message(&err)),
            }
            this.set_model_attached(true);
            // Some no mesmo quadro em que os itens aparecem.
            this.hide_busy();
            this.count.set(this.store.iter_n_children(None) as usize);
            if this.mode == Mode::Gallery {
                // Uma linha só: tantas colunas quanto itens.
                if let Some(strip) = &this.icons {
                    strip.set_columns(this.count.get().max(1) as i32);
                }
                if let Some(g) = &this.gallery {
                    *g.showing.borrow_mut() = None;
                }
            }
            let selected = select.as_ref().map(|names| this.select_names(names)).unwrap_or(false);
            if this.mode == Mode::Gallery && !selected {
                this.update_gallery();
            }
            if keep_selection && !selected {
                this.scrolled.vadjustment().set_value(scroll);
            }
            let cb = this.loaded.borrow().clone();
            if let Some(cb) = cb {
                cb(&dir, this.count.get());
            }
            if then_rename {
                if let Some(name) = select.as_ref().and_then(|n| n.first()) {
                    this.start_rename(&dir.child(name));
                }
            }
            this.load_extras(generation, None);
            this.expand_pending(None);
        });
    }

    /// Largura das bolinhas das etiquetas na Lista. Ela é fixa e igual em
    /// todas as linhas: a Lista usa "altura fixa" (rápida em pastas enormes)
    /// e por isso o GTK não mede de novo uma linha que mudou. Ao mudar a
    /// largura, pede para medir a coluna Nome de novo.
    fn set_dots_width(&self, width: i32) {
        if let (Some(dots), Some(column)) = (&self.list_dots, &self.name_column) {
            if crate::tags::set_dots_width(dots, width) {
                column.queue_resize();
            }
        }
        // Grade: o tamanho fixo poupa medir cada item. Sem etiquetas na
        // pasta, altura zero (como antes); com alguma, todos reservam a fileira.
        if let Some(dots) = &self.grid_dots {
            let size = (width, if width > 0 { crate::tags::DOTS_HEIGHT } else { 0 });
            if dots.fixed_size() != size {
                dots.set_fixed_size(size.0, size.1);
                self.relayout_grid();
            }
        }
    }

    /// Bolinhas com tamanho fixo desta visão (Lista ou grade).
    fn fixed_dots(&self) -> Option<&gtk::CellRendererPixbuf> {
        self.list_dots.as_ref().or(self.grid_dots.as_ref())
    }

    /// Recalcula a largura das bolinhas pelo item com mais etiquetas.
    fn fit_dots(&self) {
        if self.fixed_dots().is_none() {
            return;
        }
        let mut width = 0;
        self.store.foreach(|model, _, iter| {
            if let Ok(info) = model.value(iter, COL_INFO as i32).get::<gio::FileInfo>() {
                width = width.max(crate::tags::dots_width(&info));
            }
            false
        });
        self.set_dots_width(width);
    }

    fn show_busy(&self, text: &str) {
        self.busy_label.set_text(text);
        self.busy.show();
    }

    fn hide_busy(&self) {
        self.busy.hide();
    }

    fn show_message(&self, text: &str) {
        self.message.set_text(text);
        self.message.show();
    }

    /// Insere linhas (no topo ou dentro de uma pasta aberta). Na Lista,
    /// cada pasta ganha uma linha provisória para mostrar o triângulo.
    fn insert_rows(&self, parent: Option<&gtk::TreeIter>, items: &[(gio::File, gio::FileInfo)]) {
        // Ordenar a cada linha inserida custa caro (o GTK reordena tudo a
        // cada inserção). Suspende a ordem, insere tudo e ordena uma vez só.
        let saved_sort = self.store.sort_column_id();
        if saved_sort.is_some() && items.len() > 1 {
            self.store.set_unsorted();
        }
        self.insert_rows_unsorted(parent, items);
        if let Some((column, order)) = saved_sort {
            if items.len() > 1 {
                self.store.set_sort_column_id(column, order);
            }
        }
    }

    fn insert_rows_unsorted(&self, parent: Option<&gtk::TreeIter>, items: &[(gio::File, gio::FileInfo)]) {
        // O TreeStore acha a posição de uma linha contando os irmãos desde o
        // começo, e o GTK pede essa posição a cada linha inserida. Nível
        // vazio (abrir uma pasta): cada linha entra na posição 0, de trás
        // para a frente, já com os valores (um aviso só por linha, posição
        // achada na hora). A ordem final é a mesma.
        let n = self.store.iter_n_children(parent);
        let at_front = n == 0;
        let mut last: Option<gtk::TreeIter> = if n > 0 { self.store.iter_nth_child(parent, n - 1) } else { None };
        let sizes = self.compute_sizes.get() && self.mode == Mode::List;
        // Itens novos com mais etiquetas alargam o espaço das bolinhas.
        let dots = items.iter().map(|(_, info)| crate::tags::dots_width(info)).max().unwrap_or(0);
        if dots > self.fixed_dots().map(|c| c.fixed_size().0).unwrap_or(0) {
            self.set_dots_width(dots);
        }
        let ordered: Box<dyn Iterator<Item = &(gio::File, gio::FileInfo)>> =
            if at_front { Box::new(items.iter().rev()) } else { Box::new(items.iter()) };
        for (file, info) in ordered {
            let is_dir = listing::is_dir(info);
            let icon = util::item_icon(info);
            let mtime_dt = info.modification_date_time();
            let mtime = mtime_dt.as_ref().map(|d| d.to_unix()).unwrap_or(NO_VALUE);
            let mtime_text = mtime_dt
                .as_ref()
                .map(util::format_date_short)
                .unwrap_or_else(|| "—".to_string());
            let (size, size_text) = if is_dir {
                let cached = sizes.then(|| cached_size(file)).flatten();
                match cached {
                    Some(bytes) => (bytes as i64, util::format_size(bytes)),
                    None if sizes => (-1i64, tr!("Calculando…").to_string()),
                    None => (-1i64, "—".to_string()),
                }
            } else {
                let size = listing::info_size(info).unwrap_or(NO_VALUE);
                (size, util::format_size(info.size().max(0) as u64))
            };
            let type_text = util::type_description(info);
            let location = file
                .parent()
                .map(|p| p.parse_name().to_string())
                .unwrap_or_default();
            let values: &[(u32, &dyn ToValue)] = &[
                    (COL_NAME, &info.display_name().to_string()),
                    (COL_ICON, &icon),
                    (COL_IS_DIR, &is_dir),
                    (COL_INFO, info),
                    (COL_MTIME, &mtime),
                    (COL_MTIME_TEXT, &mtime_text),
                    (COL_SIZE, &size),
                    (COL_SIZE_TEXT, &size_text),
                    (COL_TYPE_TEXT, &type_text),
                    (COL_FILE, file),
                    (COL_LOCATION, &location),
                    (COL_SENSITIVE, &!(info.is_hidden() || info.is_backup())),
                    (COL_DUMMY, &false),
                    (COL_SORTKEY, &util::natural_key(info.display_name().as_str())),
                ];
            let iter = if at_front {
                self.store.insert_with_values(parent, Some(0), values)
            } else {
                let iter = match &last {
                    Some(prev) => self.store.insert_after(parent, Some(prev)),
                    None => self.store.append(parent),
                };
                last = Some(iter);
                self.store.set(&iter, values);
                iter
            };
            if is_dir && self.mode == Mode::List {
                self.insert_dummy(&iter, file);
            }
        }
    }

    fn insert_dummy(&self, parent: &gtk::TreeIter, file: &gio::File) {
        let icon: gio::Icon = gio::ThemedIcon::new("content-loading-symbolic").upcast();
        self.store.insert_with_values(
            Some(parent),
            None,
            &[
                (COL_NAME, &tr!("Carregando…").to_string()),
                (COL_ICON, &icon),
                (COL_IS_DIR, &false),
                (COL_INFO, &gio::FileInfo::new()),
                (COL_MTIME, &0i64),
                (COL_MTIME_TEXT, &String::new()),
                (COL_SIZE, &-2i64),
                (COL_SIZE_TEXT, &String::new()),
                (COL_TYPE_TEXT, &String::new()),
                (COL_FILE, file),
                (COL_LOCATION, &String::new()),
                (COL_SENSITIVE, &false),
                (COL_DUMMY, &true),
                (COL_SORTKEY, &String::new()),
            ],
        );
    }

    /// Percorre os filhos diretos de `parent` (ou o topo) sem usar posições
    /// (procurar pela posição é lento numa árvore grande).
    fn for_each_child(&self, parent: Option<&gtk::TreeIter>, mut f: impl FnMut(&gtk::TreeIter)) {
        if let Some(iter) = self.store.iter_children(parent) {
            loop {
                if !self.is_dummy(&iter) {
                    f(&iter);
                }
                if !self.store.iter_next(&iter) {
                    break;
                }
            }
        }
    }

    fn is_dummy(&self, iter: &gtk::TreeIter) -> bool {
        get_value::<bool>(&self.store, iter, COL_DUMMY)
    }

    /// Referências às linhas filhas de `parent` (ou do topo).
    fn child_rows(&self, parent: Option<&gtk::TreeIter>) -> Vec<gtk::TreeRowReference> {
        let mut rows = Vec::new();
        if let Some(iter) = self.store.iter_children(parent) {
            loop {
                if !self.is_dummy(&iter) {
                    if let Some(r) = self.store.path(&iter).and_then(|p| gtk::TreeRowReference::new(&self.store, &p)) {
                        rows.push(r);
                    }
                }
                if !self.store.iter_next(&iter) {
                    break;
                }
            }
        }
        rows
    }

    // ------------------------------------------------------------------
    // Triângulos (abrir pastas dentro da Lista)
    // ------------------------------------------------------------------

    fn expanded_uris(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            let store = self.store.clone();
            tree.map_expanded_rows(|_, path| {
                if let Some(iter) = store.iter(path) {
                    let file: gio::File = get_value(&store, &iter, COL_FILE);
                    out.push(file.uri().to_string());
                }
            });
        }
        out
    }

    /// Reabre as pastas que estavam abertas antes de uma atualização.
    fn expand_pending(&self, parent: Option<&gtk::TreeIter>) {
        let Some(tree) = &self.tree else { return };
        if self.pending_expand.borrow().is_empty() {
            return;
        }
        let mut to_expand = Vec::new();
        self.for_each_child(parent, |iter| {
            let file: gio::File = get_value(&self.store, iter, COL_FILE);
            if self.pending_expand.borrow_mut().remove(file.uri().as_str()) {
                if let Some(path) = self.store.path(iter) {
                    to_expand.push(path);
                }
            }
        });
        for path in to_expand {
            tree.expand_row(&path, false);
        }
    }

    /// Ao abrir o triângulo: lê o conteúdo da pasta (só na primeira vez).
    fn on_test_expand(&self, iter: &gtk::TreeIter) {
        let Some(child) = self.store.iter_children(Some(iter)) else { return };
        if !self.is_dummy(&child) {
            return;
        }
        let Some(path) = self.store.path(iter) else { return };
        let Some(rowref) = gtk::TreeRowReference::new(&self.store, &path) else { return };
        let file: gio::File = get_value(&self.store, iter, COL_FILE);
        self.load_children(rowref, file, None, false);
    }

    /// Ao fechar: esquece o conteúdo (será lido de novo ao reabrir).
    fn on_collapsed(&self, iter: &gtk::TreeIter) {
        if self.replacing_children.get() {
            return;
        }
        let file: gio::File = get_value(&self.store, iter, COL_FILE);
        self.expanded_monitors.borrow_mut().remove(file.uri().as_str());
        while let Some(child) = self.store.iter_children(Some(iter)) {
            self.store.remove(&child);
        }
        self.insert_dummy(iter, &file);
    }

    fn load_children(&self, rowref: gtk::TreeRowReference, dir: gio::File, select: Option<Vec<String>>, then_rename: bool) {
        let generation = self.generation.get();
        let weak = self.me.clone();
        let show_hidden = self.show_hidden.get();
        // Mantém selecionados os itens já selecionados dentro desta pasta.
        let select = select.or_else(|| {
            let names: Vec<String> = self
                .selection()
                .iter()
                .filter(|s| s.file.parent().map(|p| p.equal(&dir)).unwrap_or(false))
                .map(|s| util::file_name(&s.file))
                .collect();
            (!names.is_empty()).then_some(names)
        });
        glib::MainContext::default().spawn_local(async move {
            let alive = {
                let weak = weak.clone();
                move || weak.upgrade().map(|v| v.generation.get() == generation).unwrap_or(false)
            };
            let result = listing::list_directory(&dir, show_hidden, &alive).await;
            if !alive() {
                return;
            }
            let Some(this) = weak.upgrade() else { return };
            let Some(path) = rowref.path() else { return };
            let Some(parent) = this.store.iter(&path) else { return };
            this.replacing_children.set(true);
            // Insere o novo conteúdo antes de tirar o antigo, para a pasta
            // nunca ficar vazia (o GTK a fecharia).
            let old = this.store.iter_children(Some(&parent)).map(|first| {
                let mut v = vec![first.clone()];
                let it = first;
                while this.store.iter_next(&it) {
                    v.push(it.clone());
                }
                v
            }).unwrap_or_default();
            let old_refs: Vec<gtk::TreeRowReference> = old
                .iter()
                .filter_map(|it| this.store.path(it))
                .filter_map(|p| gtk::TreeRowReference::new(&this.store, &p))
                .collect();
            if let Ok(entries) = result {
                let items: Vec<(gio::File, gio::FileInfo)> =
                    entries.into_iter().map(|i| (listing::child_file(&dir, &i), i)).collect();
                this.insert_rows(Some(&parent), &items);
            }
            for r in old_refs {
                if let Some(it) = r.path().and_then(|p| this.store.iter(&p)) {
                    this.store.remove(&it);
                }
            }
            let parent = this.store.iter(&path).unwrap_or(parent);
            if let Some(tree) = &this.tree {
                tree.expand_row(&path, false);
            }
            this.replacing_children.set(false);
            this.watch_expanded(&dir);
            if let Some(names) = select {
                let paths: Vec<gtk::TreePath> = this
                    .child_rows(Some(&parent))
                    .iter()
                    .filter_map(|r| r.path())
                    .filter(|p| {
                        this.store
                            .iter(p)
                            .map(|it| names.contains(&util::file_name(&get_value::<gio::File>(&this.store, &it, COL_FILE))))
                            .unwrap_or(false)
                    })
                    .collect();
                if let Some(first) = paths.first() {
                    this.select_path(first);
                    for p in &paths[1..] {
                        this.add_to_selection(p);
                    }
                    if then_rename {
                        if let Some(it) = this.store.iter(first) {
                            let f: gio::File = get_value(&this.store, &it, COL_FILE);
                            this.start_rename(&f);
                        }
                    }
                }
            }
            // Seleção que existia antes de uma atualização da pasta principal.
            let mut reselect = Vec::new();
            this.for_each_child(Some(&parent), |it| {
                let f: gio::File = get_value(&this.store, it, COL_FILE);
                if this.pending_reselect.borrow_mut().remove(f.uri().as_str()) {
                    if let Some(p) = this.store.path(it) {
                        reselect.push(p);
                    }
                }
            });
            for p in reselect {
                this.add_to_selection(&p);
            }
            this.load_extras(generation, Some(&parent));
            this.expand_pending(Some(&parent));
        });
    }

    /// Vigia uma pasta aberta com o triângulo.
    fn watch_expanded(&self, dir: &gio::File) {
        let uri = dir.uri().to_string();
        if self.expanded_monitors.borrow().contains_key(&uri) {
            return;
        }
        let Ok(monitor) = dir.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) else {
            return;
        };
        let weak = self.me.clone();
        let dir = dir.clone();
        let scheduled = Rc::new(Cell::new(false));
        monitor.connect_changed(move |_, _, _, event| {
            use gio::FileMonitorEvent as E;
            if !matches!(event, E::Created | E::Deleted | E::MovedIn | E::MovedOut | E::Renamed | E::Moved | E::ChangesDoneHint) {
                return;
            }
            if scheduled.replace(true) {
                return;
            }
            let weak = weak.clone();
            let dir = dir.clone();
            let scheduled = scheduled.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                scheduled.set(false);
                let Some(this) = weak.upgrade() else { return };
                if this.text_renderer.is_editable() {
                    return;
                }
                let (Some(tree), Some(path)) = (&this.tree, this.find_file(&dir)) else { return };
                if tree.row_expanded(&path) {
                    if let Some(rowref) = gtk::TreeRowReference::new(&this.store, &path) {
                        this.load_children(rowref, dir.clone(), None, false);
                    }
                }
            });
        });
        self.expanded_monitors.borrow_mut().insert(uri, monitor);
    }

    // ------------------------------------------------------------------
    // Ordenação
    // ------------------------------------------------------------------

    /// Clique no cabeçalho da Lista: as mesmas ordens do menu, gravadas
    /// por pasta. "Modificado em" alterna entre recentes e antigos.
    fn on_header_clicked(&self, header: Header) {
        use listing::SortBy;
        let current = self.sort.by.get();
        let sort = match header {
            Header::Name => ViewSort::By(SortBy::Name),
            Header::Type => ViewSort::By(SortBy::Type),
            Header::Size => ViewSort::By(SortBy::Size),
            Header::Mtime if current == ViewSort::By(SortBy::MtimeNewest) => ViewSort::By(SortBy::MtimeOldest),
            Header::Mtime => ViewSort::By(SortBy::MtimeNewest),
            Header::Origin => ViewSort::Origin,
            Header::Location => ViewSort::Location,
        };
        self.set_sort(sort, true);
    }

    /// Ordem atual, para o submenu "Ordenar por": `None` sem pasta aberta;
    /// `Some(None)` numa ordem só do cabeçalho (nenhuma opção marcada).
    pub fn sort_choice(&self) -> Option<Option<listing::SortBy>> {
        self.location()?;
        Some(match self.sort.by.get() {
            ViewSort::By(by) => Some(by),
            ViewSort::Origin | ViewSort::Location => None,
        })
    }

    /// Ordem escolhida no submenu "Ordenar por" (gravada para a pasta).
    pub fn choose_sort(&self, by: listing::SortBy) {
        if self.location().is_some() {
            self.set_sort(ViewSort::By(by), true);
        }
    }

    /// "Pastas primeiro" (preferência geral): reordena na hora.
    pub fn set_folders_first(&self, on: bool) {
        if self.sort.folders_first.replace(on) != on {
            self.resort();
        }
    }

    /// Troca a ordem e reordena na hora. `remember`: grava a escolha da
    /// pasta (nunca na busca, nem para as ordens só do cabeçalho).
    fn set_sort(&self, sort: ViewSort, remember: bool) {
        if self.sort.by.replace(sort) != sort {
            self.update_sort_indicators();
            self.resort();
        }
        if remember && self.mode != Mode::Search {
            if let (ViewSort::By(by), Some(dir)) = (sort, self.location()) {
                listing::remember_sort(&dir, by);
            }
        }
    }

    /// Passa a usar a ordem gravada da pasta, a menos que esteja numa
    /// ordem só do cabeçalho ("Origem"), que vale até sair da pasta.
    fn adopt_saved_sort(&self, dir: &gio::File, resort: bool) {
        if !matches!(self.sort.by.get(), ViewSort::By(_)) {
            return;
        }
        let sort = ViewSort::By(listing::saved_sort(dir));
        if resort {
            self.set_sort(sort, false);
        } else if self.sort.by.replace(sort) != sort {
            self.update_sort_indicators();
        }
    }

    /// Reordena as linhas que já estão na tela, mantendo a seleção (o GTK
    /// a acompanha) e a rolagem: com algo selecionado, ele continua à vista.
    fn resort(&self) {
        // Durante a busca a ordem está suspensa: vale quando ela terminar.
        let Some((column, order)) = self.store.sort_column_id() else { return };
        let scroll = self.scrolled.vadjustment().value();
        self.store.set_unsorted();
        self.store.set_sort_column_id(column, order);
        match self.selected_paths().first() {
            Some(path) => {
                if let Some(t) = &self.tree {
                    t.scroll_to_cell(Some(path), None::<&gtk::TreeViewColumn>, false, 0.0, 0.0);
                }
                if let Some(i) = &self.icons {
                    i.scroll_to_path(path, false, 0.0, 0.0);
                }
            }
            None => self.scrolled.vadjustment().set_value(scroll),
        }
    }

    /// Setinha no cabeçalho da coluna que dá a ordem atual.
    fn update_sort_indicators(&self) {
        use gtk::SortType::{Ascending, Descending};
        use listing::SortBy;
        let current = self.sort.by.get();
        for (column, header) in &self.headers {
            let order = match (header, current) {
                (Header::Name, ViewSort::By(SortBy::Name)) => Some(Ascending),
                (Header::Type, ViewSort::By(SortBy::Type)) => Some(Ascending),
                (Header::Size, ViewSort::By(SortBy::Size)) => Some(Descending),
                (Header::Mtime, ViewSort::By(SortBy::MtimeNewest)) => Some(Descending),
                (Header::Mtime, ViewSort::By(SortBy::MtimeOldest)) => Some(Ascending),
                (Header::Origin, ViewSort::Origin) | (Header::Location, ViewSort::Location) => Some(Ascending),
                _ => None,
            };
            column.set_sort_indicator(order.is_some());
            if let Some(order) = order {
                column.set_sort_order(order);
            }
        }
    }

    // ------------------------------------------------------------------
    // Resultados de busca
    // ------------------------------------------------------------------

    /// Começa uma nova lista de resultados (só no modo de busca).
    pub fn begin_results(&self) {
        // Durante a busca, sem ordenar (resultados na ordem em que aparecem).
        if let Some(sort) = self.store.sort_column_id().or(self.deferred_sort.get()) {
            self.deferred_sort.set(Some(sort));
        }
        self.store.set_unsorted();
        self.generation.set(self.generation.get() + 1);
        *self.dir.borrow_mut() = None;
        *self.monitor.borrow_mut() = None;
        self.store.clear();
        self.set_dots_width(0);
        self.count.set(0);
        self.show_message(tr!("Buscando…"));
    }

    pub fn append_results(&self, items: &[(gio::File, gio::FileInfo)]) {
        if items.is_empty() {
            return;
        }
        self.message.hide();
        // Sem desconectar o modelo, para não perder a posição da rolagem.
        self.insert_rows(None, items);
        self.count.set(self.store.iter_n_children(None) as usize);
    }

    pub fn finish_results(&self, message_if_empty: &str) {
        // Busca terminada: ordena tudo de uma vez.
        if self.store.sort_column_id().is_none() {
            if let Some((column, order)) = self.deferred_sort.take() {
                self.store.set_sort_column_id(column, order);
            }
        }
        if self.count.get() == 0 {
            self.show_message(message_if_empty);
        }
    }

    pub fn result_count(&self) -> usize {
        self.count.get()
    }

    // ------------------------------------------------------------------
    // Atualização automática
    // ------------------------------------------------------------------

    fn watch(&self, dir: &gio::File) {
        *self.monitor.borrow_mut() = None;
        let Ok(monitor) = dir.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) else {
            return;
        };
        let weak = self.me.clone();
        let virtual_dir = crate::listing::refresh_on_change(dir);
        monitor.connect_changed(move |_, _, _, event| {
            use gio::FileMonitorEvent as E;
            let mounted_or_unmounted = virtual_dir && event == E::Changed;
            if !mounted_or_unmounted
                && !matches!(
                    event,
                    E::Created | E::Deleted | E::MovedIn | E::MovedOut | E::Renamed | E::Moved
                        | E::ChangesDoneHint | E::AttributeChanged
                )
            {
                return;
            }
            let Some(this) = weak.upgrade() else { return };
            if this.refresh_scheduled.replace(true) {
                return;
            }
            let weak = this.me.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                let Some(this) = weak.upgrade() else { return };
                this.refresh_scheduled.set(false);
                if !this.text_renderer.is_editable() {
                    this.reload();
                }
            });
        });
        *self.monitor.borrow_mut() = Some(monitor);
    }

    /// Depois de mostrar as linhas: miniaturas (fotos, vídeos, PDFs) e, na
    /// Lista, o tamanho das pastas. Tudo aos poucos, em segundo plano.
    fn load_extras(&self, generation: u64, parent: Option<&gtk::TreeIter>) {
        let mut thumbs = Vec::new();
        let mut folders = Vec::new();
        let sizes = self.compute_sizes.get() && self.mode == Mode::List;
        let max_thumbs = zoom::max_thumbnails(MAX_THUMBNAILS, self.thumb_px());
        self.for_each_child(parent, |iter| {
            let is_dir: bool = get_value(&self.store, iter, COL_IS_DIR);
            if is_dir {
                if sizes && get_value::<i64>(&self.store, iter, COL_SIZE) < 0 {
                    folders.push(get_value::<gio::File>(&self.store, iter, COL_FILE));
                }
                return;
            }
            if thumbs.len() >= max_thumbs {
                return;
            }
            let info: gio::FileInfo = get_value(&self.store, iter, COL_INFO);
            if wants_thumbnail(&info) {
                thumbs.push((get_value::<gio::File>(&self.store, iter, COL_FILE), info));
            }
        });
        self.load_thumbnails(generation, thumbs);

        if !folders.is_empty() {
            let weak = self.me.clone();
            let cancel = self.size_cancel.borrow().clone();
            glib::MainContext::default().spawn_local(async move {
                for file in folders {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let bytes = match cached_size(&file) {
                        Some(b) => b,
                        None => {
                            let (f, c) = (file.clone(), cancel.clone());
                            let Ok((b, _)) = gio::spawn_blocking(move || listing::folder_size(&f, &c)).await else {
                                continue;
                            };
                            if cancel.load(Ordering::Relaxed) {
                                return;
                            }
                            SIZE_CACHE.with(|c| {
                                c.borrow_mut().insert(file.uri().to_string(), (b, std::time::Instant::now()))
                            });
                            b
                        }
                    };
                    let Some(this) = weak.upgrade() else { return };
                    this.pending_updates.borrow_mut().entry(file.uri().to_string()).or_default().size = Some(bytes);
                    this.schedule_updates(generation);
                }
            });
        }
    }

    /// Lê as miniaturas, uma por vez, no tamanho do zoom atual. Para se a
    /// pasta for lida de novo ou se o zoom mudar (outra leitura começa).
    fn load_thumbnails(&self, generation: u64, thumbs: Vec<(gio::File, gio::FileInfo)>) {
        if thumbs.is_empty() {
            return;
        }
        let weak = self.me.clone();
        let size = self.thumb_px();
        glib::MainContext::default().spawn_local(async move {
            for (file, info) in thumbs {
                let Some(this) = weak.upgrade() else { return };
                if this.generation.get() != generation || this.thumb_px() != size {
                    return;
                }
                let max = size * this.view_widget().scale_factor();
                drop(this);
                let uri = file.uri().to_string();
                let Some(pixbuf) = thumbnails::preview_pixbuf(file, info, max).await else {
                    continue;
                };
                let Some(this) = weak.upgrade() else { return };
                if this.generation.get() != generation || this.thumb_px() != size {
                    return;
                }
                this.pending_updates.borrow_mut().entry(uri).or_default().thumb = Some(pixbuf);
                this.schedule_updates(generation);
            }
        });
    }

    // ------------------------------------------------------------------
    // Zoom
    // ------------------------------------------------------------------

    fn zoom_kind(&self) -> Option<zoom::Kind> {
        match self.mode {
            Mode::List | Mode::Search => Some(zoom::Kind::List),
            Mode::Icons => Some(zoom::Kind::Icons),
            Mode::Gallery => None,
        }
    }

    /// Lado (px) das miniaturas nesta visão.
    fn thumb_px(&self) -> i32 {
        match self.mode {
            Mode::Gallery => ICON_THUMB_SIZE,
            Mode::Icons => zoom::icon_cell(self.zoom_px.get()),
            Mode::List | Mode::Search => self.zoom_px.get(),
        }
    }

    /// Ctrl+roda nesta visão (a janela decide se pode e pede o zoom).
    pub fn connect_zoom_requested<F: Fn(zoom::Step) + 'static>(&self, f: F) {
        *self.zoom_requested.borrow_mut() = Some(Rc::new(f));
    }

    fn setup_zoom(&self) {
        let Some(kind) = self.zoom_kind() else { return };
        self.set_zoom_sizes(zoom::level(kind));
        let weak = self.me.clone();
        zoom::connect_changed(move |changed| {
            let Some(this) = weak.upgrade() else { return false };
            if Some(changed) == this.zoom_kind() {
                this.apply_zoom();
            }
            true
        });
        if let (Mode::Icons, Some(icons)) = (self.mode, &self.icons) {
            // Fonte do sistema trocada: a altura das 3 linhas muda.
            let weak = self.me.clone();
            icons.connect_style_updated(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_zoom_sizes(this.zoom_px.get());
                }
            });
            // Nome cortado com "…": passar o mouse mostra o nome inteiro.
            icons.set_has_tooltip(true);
            let text = self.text_renderer.clone();
            icons.connect_query_tooltip(move |icons, x, y, keyboard, tooltip| {
                let (mut x, mut y) = (x, y);
                let Some((model, path, iter)) = icons.tooltip_context(&mut x, &mut y, keyboard) else {
                    return false;
                };
                let name: String = get_value(&model, &iter, COL_NAME);
                let (width, _) = text.fixed_size();
                let (xpad, _) = text.padding();
                if !render::name_layout(icons.upcast_ref(), &name, width - 2 * xpad).is_ellipsized() {
                    return false;
                }
                tooltip.set_text(Some(&name));
                icons.set_tooltip_item(tooltip, &path);
                true
            });
        }
        // Ctrl+roda dá zoom; a roda sozinha continua rolando.
        self.scrolled.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
        let weak = self.me.clone();
        self.scrolled.connect_scroll_event(move |_, event| {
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
    }

    /// Tamanho do ícone, da célula e (nos Ícones) da largura dos itens.
    fn set_zoom_sizes(&self, px: i32) {
        self.zoom_px.set(px);
        let Some(cell) = &self.image_renderer else { return };
        cell.set_property("stock-size", zoom::stock_size(px));
        if self.mode == Mode::Icons {
            let side = zoom::icon_cell(px);
            cell.set_fixed_size(side, side);
            let width = zoom::icon_item_width(px);
            if let Some(icons) = &self.icons {
                let (_, ypad) = self.text_renderer.padding();
                let height = render::name_height(icons.upcast_ref()) + 2 * ypad;
                self.text_renderer.set_fixed_size(width, height);
                icons.set_item_width(width);
            }
            self.relayout_grid();
        } else {
            cell.set_fixed_size(px + 8, px + 6);
        }
    }

    /// Nível mudou: redesenha no tamanho novo, sem ler a pasta de novo.
    /// Seleção e cursor ficam; o item do topo continua no topo.
    fn apply_zoom(&self) {
        let job = self.zoom_job.get() + 1;
        self.zoom_job.set(job);
        // Ícones com muitos itens: a grade mede todos de novo (~1 s com
        // 20.000). Primeiro o aviso aparece na tela, depois o zoom é aplicado.
        // (Na Lista o zoom é imediato em qualquer tamanho.)
        let n = self.count.get();
        let changes = self.zoom_kind().is_some_and(|k| zoom::level(k) != self.zoom_px.get());
        if changes && self.mode == Mode::Icons && n >= BUSY_NOTICE_ITEMS && self.widget.is_mapped() {
            self.show_busy(&trn!(
                "Ajustando {} item ao novo tamanho…",
                "Ajustando {} itens ao novo tamanho…",
                n,
                crate::i18n::format_number(n as u64)
            ));
            let weak = self.me.clone();
            let shown: gtk::Widget = self.widget.clone().upcast();
            glib::MainContext::default().spawn_local(async move {
                wait_painted(&shown).await;
                let Some(this) = weak.upgrade() else { return };
                if this.zoom_job.get() == job {
                    this.apply_zoom_now();
                    this.hide_busy();
                }
            });
            return;
        }
        self.apply_zoom_now();
    }

    fn apply_zoom_now(&self) {
        let Some(kind) = self.zoom_kind() else { return };
        let px = zoom::level(kind);
        if px == self.zoom_px.get() {
            return;
        }
        let top = match (&self.tree, &self.icons) {
            (Some(t), _) => t.visible_range().map(|(start, _)| start),
            (_, Some(i)) => i.visible_range().map(|(start, _)| start),
            _ => None,
        };
        self.set_zoom_sizes(px);
        if let Some(tree) = &self.tree {
            // A Lista usa "altura fixa" (rápida em pastas enormes): o GTK só
            // mede de novo a altura das linhas quando o estilo muda.
            tree.emit_by_name::<()>("style-updated", &[]);
            if let Some(path) = &top {
                tree.scroll_to_cell(Some(path), None::<&gtk::TreeViewColumn>, true, 0.0, 0.0);
            }
        }
        if let (Some(icons), Some(path)) = (&self.icons, &top) {
            icons.scroll_to_path(path, true, 0.0, 0.0);
        }
        self.reload_thumbnails();
    }

    /// Miniaturas no tamanho novo, lidas de novo do cache (não regeradas).
    /// Até chegarem, as atuais continuam na tela (reduzidas se não couberem).
    fn reload_thumbnails(&self) {
        let max = zoom::max_thumbnails(MAX_THUMBNAILS, self.thumb_px());
        let mut thumbs = Vec::new();
        self.store.foreach(|model, _, iter| {
            if get_value::<bool>(model, iter, COL_DUMMY) || get_value::<bool>(model, iter, COL_IS_DIR) {
                return false;
            }
            let info: gio::FileInfo = get_value(model, iter, COL_INFO);
            if wants_thumbnail(&info) {
                thumbs.push((get_value::<gio::File>(model, iter, COL_FILE), info));
            }
            thumbs.len() >= max
        });
        self.load_thumbnails(self.generation.get(), thumbs);
    }

    /// Junta as atualizações prontas e aplica todas numa passada pela lista.
    fn schedule_updates(&self, generation: u64) {
        if self.updates_scheduled.replace(true) {
            return;
        }
        let weak = self.me.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(80), move || {
            let Some(this) = weak.upgrade() else { return };
            this.updates_scheduled.set(false);
            let updates = std::mem::take(&mut *this.pending_updates.borrow_mut());
            if this.generation.get() != generation || updates.is_empty() {
                return;
            }
            // 1ª fase: acha as linhas (sem mexer em nada durante a passada).
            let mut found: Vec<(gtk::TreeRowReference, String)> = Vec::new();
            this.store.foreach(|model, path, iter| {
                if get_value::<bool>(model, iter, COL_DUMMY) {
                    return false;
                }
                let file: gio::File = get_value(model, iter, COL_FILE);
                let uri = file.uri().to_string();
                if updates.contains_key(&uri) {
                    if let Some(r) = gtk::TreeRowReference::new(model, path) {
                        found.push((r, uri));
                    }
                }
                found.len() == updates.len() // para quando achou todas
            });
            // 2ª fase: aplica (com a lista ordenada por tamanho, a linha
            // pode mudar de lugar; a referência acompanha).
            for (rowref, uri) in found {
                let (Some(update), Some(iter)) = (updates.get(&uri), rowref.path().and_then(|p| this.store.iter(&p))) else {
                    continue;
                };
                if let Some(pb) = &update.thumb {
                    this.store.set_value(&iter, COL_THUMB, &pb.to_value());
                }
                if let Some(bytes) = update.size {
                    this.store.set_value(&iter, COL_SIZE, &(bytes as i64).to_value());
                    this.store.set_value(&iter, COL_SIZE_TEXT, &util::format_size(bytes).to_value());
                }
            }
        });
    }

    // ------------------------------------------------------------------
    // Seleção
    // ------------------------------------------------------------------

    fn selected_paths(&self) -> Vec<gtk::TreePath> {
        match (&self.tree, &self.icons) {
            (Some(t), _) => {
                if t.model().is_none() {
                    return Vec::new();
                }
                t.selection().selected_rows().0
            }
            (_, Some(i)) => i.selected_items(),
            _ => Vec::new(),
        }
    }

    /// Itens selecionados.
    pub fn selection(&self) -> Vec<Selected> {
        // Em "Recentes", os itens de primeiro nível são entradas da lista
        // (recent:///…) que apontam para os arquivos verdadeiros.
        let recent = self.location().filter(listing::is_recent);
        self.selected_paths()
            .iter()
            .filter_map(|p| self.store.iter(p))
            .filter(|iter| !self.is_dummy(iter))
            .map(|iter| {
                let file = get_value::<gio::File>(&self.store, &iter, COL_FILE);
                let info = get_value::<gio::FileInfo>(&self.store, &iter, COL_INFO);
                let listed = match &recent {
                    Some(dir) if self.store.iter_parent(&iter).is_none() => dir.child(info.name()),
                    _ => file.clone(),
                };
                Selected { file, info, listed }
            })
            .collect()
    }

    fn selected_names(&self) -> Vec<String> {
        self.selection().iter().map(|s| util::file_name(&s.file)).collect()
    }

    fn select_path(&self, path: &gtk::TreePath) {
        if let Some(t) = &self.tree {
            t.set_cursor(path, None::<&gtk::TreeViewColumn>, false);
            t.scroll_to_cell(Some(path), None::<&gtk::TreeViewColumn>, false, 0.0, 0.0);
        }
        if let Some(i) = &self.icons {
            i.unselect_all();
            i.select_path(path);
            i.set_cursor(path, None::<&gtk::CellRenderer>, false);
            i.scroll_to_path(path, false, 0.0, 0.0);
        }
    }

    fn add_to_selection(&self, path: &gtk::TreePath) {
        if let Some(t) = &self.tree {
            t.selection().select_path(path);
        }
        if let Some(i) = &self.icons {
            i.select_path(path);
        }
    }

    /// Procura uma linha (também dentro de pastas abertas na Lista).
    fn find_row(&self, pred: impl Fn(&gtk::TreeIter) -> bool) -> Option<gtk::TreePath> {
        let mut found = None;
        self.store.foreach(|_, path, iter| {
            if !get_value::<bool>(&self.store, iter, COL_DUMMY) && pred(iter) {
                found = Some(path.clone());
                return true;
            }
            false
        });
        found
    }

    fn find_file(&self, file: &gio::File) -> Option<gtk::TreePath> {
        self.find_row(|iter| get_value::<gio::File>(&self.store, iter, COL_FILE).equal(file))
    }

    fn select_names(&self, names: &[String]) -> bool {
        let paths: Vec<gtk::TreePath> = names
            .iter()
            .filter_map(|name| {
                self.find_row(|iter| {
                    let file: gio::File = get_value(&self.store, iter, COL_FILE);
                    util::file_name(&file) == *name
                })
            })
            .collect();
        let Some(first) = paths.first() else { return false };
        self.select_path(first);
        for p in &paths[1..] {
            self.add_to_selection(p);
        }
        true
    }

    fn select_prefix(&self, prefix: &str) {
        let prefix = prefix.to_lowercase();
        let found = self.find_row(|iter| {
            let name: String = get_value(&self.store, iter, COL_NAME);
            name.to_lowercase().starts_with(&prefix)
        });
        if let Some(path) = found {
            self.select_path(&path);
        }
    }

    /// Começa a renomear um item no próprio lugar.
    pub fn start_rename(&self, file: &gio::File) {
        let Some(path) = self.find_file(file) else { return };
        let is_dir = self
            .store
            .iter(&path)
            .map(|it| get_value::<bool>(&self.store, &it, COL_IS_DIR))
            .unwrap_or(false);
        self.renaming_dir.set(is_dir);
        if let (Some(t), Some(col)) = (&self.tree, &self.name_column) {
            self.text_renderer.set_editable(true);
            t.grab_focus();
            t.set_cursor_on_cell(&path, Some(col), Some(&self.text_renderer), true);
        }
        if let Some(i) = &self.icons {
            // O GTK3 desenha o campo de edição do IconView com 1 pixel quando
            // o nome quebra em várias linhas; usamos um balão logo abaixo.
            self.select_path(&path);
            self.rename_popover(i, &path, file.clone(), is_dir);
        }
    }

    fn rename_popover(&self, icons: &gtk::IconView, path: &gtk::TreePath, file: gio::File, is_dir: bool) {
        let popover = gtk::Popover::new(Some(icons));
        if let Some(rect) = icons.cell_rect(path, None::<&gtk::CellRenderer>) {
            popover.set_pointing_to(&rect);
        }
        popover.set_position(gtk::PositionType::Bottom);
        let entry = gtk::Entry::new();
        let name = util::file_name(&file);
        entry.set_text(&name);
        entry.set_width_chars(28);
        entry.set_margin_top(6);
        entry.set_margin_bottom(6);
        entry.set_margin_start(6);
        entry.set_margin_end(6);
        popover.add(&entry);

        let weak = self.me.clone();
        let p = popover.clone();
        entry.connect_activate(move |e| {
            let new_name = e.text().to_string();
            p.popdown();
            if let Some(this) = weak.upgrade() {
                let cb = this.rename_requested.borrow().clone();
                if let Some(cb) = cb {
                    cb(file.clone(), new_name);
                }
                this.grab_focus();
            }
        });
        let weak = self.me.clone();
        popover.connect_closed(move |p| {
            if let Some(this) = weak.upgrade() {
                this.grab_focus();
            }
            // Destrói depois que o balão some.
            let p = p.clone();
            glib::idle_add_local_once(move || unsafe { p.destroy() });
        });
        popover.show_all();
        popover.popup();
        entry.grab_focus();
        let count = util::stem_char_count(&name, is_dir);
        glib::idle_add_local_once(move || entry.select_region(0, count));
    }

    // ------------------------------------------------------------------
    // Abrir e navegar
    // ------------------------------------------------------------------

    fn emit_navigate(&self, dir: gio::File, select: Option<String>) {
        let cb = self.navigate.borrow().clone();
        if let Some(cb) = cb {
            // Depois do evento atual (duplo clique/tecla) terminar.
            glib::idle_add_local_once(move || cb(dir, select));
        }
    }

    /// Abre os itens selecionados: arquivos no app padrão; pasta: entra nela.
    pub fn open_selected(&self) {
        let mut folder_to_enter = None;
        for item in self.selection() {
            if item.is_dir() {
                if folder_to_enter.is_none() {
                    folder_to_enter = Some(item.file);
                }
            } else if crate::mountable::is_virtual(&item.info) {
                crate::mountable::open(&item, &self.view_widget());
            } else {
                util::open_with_default_app(&item.file, &self.view_widget());
            }
        }
        if let Some(folder) = folder_to_enter {
            self.emit_navigate(folder, None);
        }
    }

    fn go_to_parent(&self) {
        let Some(dir) = self.location() else { return };
        if let Some(parent) = dir.parent() {
            let name = dir.basename().map(|b| b.to_string_lossy().to_string());
            self.emit_navigate(parent, name);
        }
    }

    fn connect_signals(&self) {
        if let Some(tree) = &self.tree {
            // Triângulos: abrir lê a pasta; fechar esquece o conteúdo.
            let weak = self.me.clone();
            tree.connect_test_expand_row(move |_, iter, _| {
                if let Some(this) = weak.upgrade() {
                    this.on_test_expand(iter);
                }
                glib::Propagation::Proceed
            });
            let weak = self.me.clone();
            tree.connect_row_collapsed(move |_, iter, _| {
                if let Some(this) = weak.upgrade() {
                    this.on_collapsed(iter);
                }
            });
            let weak = self.me.clone();
            tree.connect_row_activated(move |_, _, _| {
                if let Some(this) = weak.upgrade() {
                    this.open_selected();
                }
            });
            let weak = self.me.clone();
            tree.selection().connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.emit_selection_changed();
                }
            });
        }
        if let Some(icons) = &self.icons {
            let weak = self.me.clone();
            icons.connect_item_activated(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.open_selected();
                }
            });
            let weak = self.me.clone();
            icons.connect_selection_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.update_gallery();
                    this.emit_selection_changed();
                }
            });
        }
        let widget = self.view_widget();
        let weak = self.me.clone();
        widget.connect_key_press_event(move |_, event| match weak.upgrade() {
            Some(this) => this.on_key_press(event),
            None => glib::Propagation::Proceed,
        });

        // Botão direito: menu de contexto.
        let weak = self.me.clone();
        widget.connect_button_press_event(move |w, event| {
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            // Clique do meio numa pasta: abre numa aba nova.
            if event.button() == 2 {
                let (x, y) = event.position();
                if let Some(path) = this.path_at(x as i32, y as i32) {
                    if let Some(iter) = this.store.iter(&path) {
                        if get_value::<bool>(&this.store, &iter, COL_IS_DIR) {
                            let file: gio::File = get_value(&this.store, &iter, COL_FILE);
                            util::activate_action(w, "open-in-new-tab", Some(&file.uri().to_string().to_variant()));
                        }
                    }
                }
                return glib::Propagation::Stop;
            }
            if event.button() != 3 || event.event_type() != gdk::EventType::ButtonPress {
                return glib::Propagation::Proceed;
            }
            w.grab_focus();
            let (x, y) = event.position();
            let path = this.path_at(x as i32, y as i32);
            match path {
                Some(path) => {
                    let selected = this.selected_paths().contains(&path);
                    if !selected {
                        this.select_path(&path);
                    }
                }
                None => {
                    if let Some(t) = &this.tree {
                        t.selection().unselect_all();
                    }
                    if let Some(i) = &this.icons {
                        i.unselect_all();
                    }
                }
            }
            item_view::popup_context_menu(w, event, &this.selection(), this.location().as_ref());
            glib::Propagation::Stop
        });

        // Renomear no próprio lugar.
        let weak = self.me.clone();
        item_view::setup_inline_rename(&self.text_renderer, self.renaming_dir.clone(), move |path, new_name| {
            let Some(this) = weak.upgrade() else { return };
            let Some(iter) = this.store.iter(&path) else { return };
            let file = get_value::<gio::File>(&this.store, &iter, COL_FILE);
            let cb = this.rename_requested.borrow().clone();
            if let Some(cb) = cb {
                cb(file, new_name);
            }
        });

        // Arrastar e soltar.
        let weak = self.me.clone();
        let selected = move || {
            weak.upgrade().map(|v| v.selection()).unwrap_or_default()
        };
        let weak = self.me.clone();
        let base_dir = move || weak.upgrade().and_then(|v| v.location());
        let weak = self.me.clone();
        let folder_at = move |path: &gtk::TreePath| {
            let this = weak.upgrade()?;
            // Em Recentes, a linha é uma referência: não se solta "dentro" dela.
            if this.location().is_some_and(|d| listing::is_recent(&d)) {
                return None;
            }
            let iter = this.store.iter(path)?;
            get_value::<bool>(&this.store, &iter, COL_IS_DIR)
                .then(|| get_value::<gio::File>(&this.store, &iter, COL_FILE))
        };
        if let Some(tree) = &self.tree {
            dnd::tree_source(tree, selected);
            dnd::tree_dest(tree, base_dir, folder_at);
        } else if let Some(icons) = &self.icons {
            dnd::icon_source(icons, selected);
            dnd::icon_dest(icons, base_dir, folder_at);
        }
    }

    fn path_at(&self, x: i32, y: i32) -> Option<gtk::TreePath> {
        match (&self.tree, &self.icons) {
            (Some(t), _) => t.path_at_pos(x, y).and_then(|r| r.0),
            (_, Some(i)) => i.path_at_pos(x, y),
            _ => None,
        }
    }

    fn emit_selection_changed(&self) {
        let cb = self.selection_changed.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn on_key_press(&self, event: &gdk::EventKey) -> glib::Propagation {
        use gdk::keys::constants as key;

        let keyval = event.keyval();
        let state = event.state() & gtk::accelerator_get_default_mod_mask();
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let alt = state.contains(gdk::ModifierType::MOD1_MASK);

        if ctrl && (keyval == key::Down || keyval == key::KP_Down) {
            self.open_selected();
            return glib::Propagation::Stop;
        }
        if ctrl && (keyval == key::Up || keyval == key::KP_Up) {
            self.go_to_parent();
            return glib::Propagation::Stop;
        }
        // Lista: → abre a pasta no lugar, ← fecha (ou volta para a pasta de cima).
        if let (Mode::List, Some(tree)) = (self.mode, &self.tree) {
            let plain = state.is_empty();
            let right = keyval == key::Right || keyval == key::KP_Right;
            let left = keyval == key::Left || keyval == key::KP_Left;
            if plain && (right || left) {
                // Depois de uma atualização pode haver seleção sem cursor.
                let current = tree.cursor().0.or_else(|| self.selected_paths().into_iter().next());
                if let Some(path) = current {
                    let is_dir = self
                        .store
                        .iter(&path)
                        .map(|it| get_value::<bool>(&self.store, &it, COL_IS_DIR))
                        .unwrap_or(false);
                    if right && is_dir && !tree.row_expanded(&path) {
                        tree.expand_row(&path, false);
                    } else if left && tree.row_expanded(&path) {
                        tree.collapse_row(&path);
                    } else if left && path.depth() > 1 {
                        let mut parent = path.clone();
                        parent.up();
                        self.select_path(&parent);
                    }
                }
                return glib::Propagation::Stop;
            }
        }
        let typing = !self.typeahead.borrow().is_empty()
            && glib::monotonic_time() - self.typeahead_time.get() <= TYPEAHEAD_TIMEOUT_US;
        if !(typing && keyval == key::space)
            && item_view::handle_operation_keys(&self.view_widget(), event)
        {
            return glib::Propagation::Stop;
        }
        if !ctrl && !alt {
            if let Some(ch) = keyval.to_unicode() {
                if !ch.is_control() {
                    let now = glib::monotonic_time();
                    let mut buffer = self.typeahead.borrow_mut();
                    if now - self.typeahead_time.get() > TYPEAHEAD_TIMEOUT_US {
                        buffer.clear();
                    }
                    self.typeahead_time.set(now);
                    buffer.push(ch);
                    let prefix = buffer.clone();
                    drop(buffer);
                    self.select_prefix(&prefix);
                    return glib::Propagation::Stop;
                }
            }
        }
        glib::Propagation::Proceed
    }
}

/// A função de ordenação do modelo: usa a ordem atual da visualização e a
/// comparação única de `listing::compare` (a mesma do modo Colunas).
fn install_sort_func(store: &gtk::TreeStore, state: Rc<SortState>) {
    store.set_sort_func(gtk::SortColumn::Index(COL_NAME), move |model, a, b| {
        let folders_first = state.folders_first.get();
        let by_name = || compare_rows(model, a, b, listing::SortBy::Name, folders_first);
        let folders = || {
            let a_dir: bool = get_value(model, a, COL_IS_DIR);
            let b_dir: bool = get_value(model, b, COL_IS_DIR);
            if folders_first { b_dir.cmp(&a_dir) } else { std::cmp::Ordering::Equal }
        };
        match state.by.get() {
            ViewSort::By(by) => compare_rows(model, a, b, by, folders_first),
            ViewSort::Origin => {
                let x = origin_of(model, a);
                let y = origin_of(model, b);
                // Sem origem vai para o fim.
                folders()
                    .then_with(|| x.is_empty().cmp(&y.is_empty()))
                    .then_with(|| x.cmp(&y))
                    .then_with(by_name)
            }
            ViewSort::Location => {
                let x: String = get_value(model, a, COL_LOCATION);
                let y: String = get_value(model, b, COL_LOCATION);
                folders().then_with(|| util::natural_cmp(&x, &y)).then_with(by_name)
            }
        }
    });
}

/// Valores de uma linha usados na comparação.
struct RowSort {
    is_dir: bool,
    key: glib::Value,
    name: glib::Value,
    size: i64,
    mtime: i64,
    kind: Option<glib::Value>,
}

impl RowSort {
    fn read(model: &gtk::TreeModel, iter: &gtk::TreeIter, with_kind: bool) -> Self {
        Self {
            is_dir: get_value(model, iter, COL_IS_DIR),
            key: model.value(iter, COL_SORTKEY as i32),
            name: model.value(iter, COL_NAME as i32),
            size: model.value(iter, COL_SIZE as i32).get().unwrap_or(NO_VALUE),
            mtime: model.value(iter, COL_MTIME as i32).get().unwrap_or(NO_VALUE),
            kind: with_kind.then(|| model.value(iter, COL_TYPE_TEXT as i32)),
        }
    }

    fn fields(&self) -> listing::SortFields<'_> {
        listing::SortFields {
            is_dir: self.is_dir,
            key: self.key.get().unwrap_or(""),
            name: self.name.get().unwrap_or(""),
            size: (self.size != NO_VALUE).then_some(self.size),
            mtime: (self.mtime != NO_VALUE).then_some(self.mtime),
            kind: self.kind.as_ref().and_then(|v| v.get().ok()).unwrap_or(""),
        }
    }
}

fn compare_rows(
    model: &gtk::TreeModel,
    a: &gtk::TreeIter,
    b: &gtk::TreeIter,
    by: listing::SortBy,
    folders_first: bool,
) -> std::cmp::Ordering {
    let with_kind = by == listing::SortBy::Type;
    let (ra, rb) = (RowSort::read(model, a, with_kind), RowSort::read(model, b, with_kind));
    listing::compare(&ra.fields(), &rb.fields(), by, folders_first)
}

/// Site de origem da linha (lido do FileInfo; "" se não houver).
fn origin_of(model: &gtk::TreeModel, iter: &gtk::TreeIter) -> String {
    model
        .value(iter, COL_INFO as i32)
        .get::<gio::FileInfo>()
        .map(|info| crate::provenance::site_of(&info))
        .unwrap_or_default()
}

/// A coluna "Origem" aparece só na pasta Downloads (e nas pastas dentro
/// dela): ordenando por ela, os downloads ficam agrupados por site.
fn is_downloads(dir: &gio::File) -> bool {
    let Some(downloads) = glib::user_special_dir(glib::UserDirectory::Downloads) else { return false };
    let downloads = gio::File::for_path(downloads);
    dir.equal(&downloads) || dir.has_prefix(&downloads)
}

/// Coluna de texto. O clique no título é tratado por `on_header_clicked`
/// (não pela ordenação automática do GTK).
fn text_column(title: &str, text_col: u32, width: i32, xalign: f32) -> gtk::TreeViewColumn {
    let column = gtk::TreeViewColumn::new();
    column.set_title(title);
    column.set_sizing(gtk::TreeViewColumnSizing::Fixed);
    column.set_fixed_width(width);
    column.set_resizable(true);
    column.set_clickable(true);
    let renderer = gtk::CellRendererText::new();
    renderer.set_property("ellipsize", pango::EllipsizeMode::End);
    renderer.set_xalign(xalign);
    renderer.set_padding(6, 0);
    CellLayoutExt::pack_start(&column, &renderer, true);
    CellLayoutExt::add_attribute(&column, &renderer, "text", text_col as i32);
    CellLayoutExt::add_attribute(&column, &renderer, "sensitive", COL_SENSITIVE as i32);
    column
}

fn build_list(
    store: &gtk::TreeStore,
    text: &gtk::CellRendererText,
    with_location: bool,
) -> (
    gtk::TreeView,
    gtk::TreeViewColumn,
    gtk::CellRendererPixbuf,
    gtk::CellRendererPixbuf,
    Vec<(gtk::TreeViewColumn, Header)>,
) {
    let tree = gtk::TreeView::with_model(store);
    tree.set_headers_visible(true);
    tree.set_headers_clickable(true);
    tree.set_enable_search(false);
    tree.set_fixed_height_mode(true);
    tree.set_rubber_banding(true);
    tree.selection().set_mode(gtk::SelectionMode::Multiple);

    // Nome: ícone + texto
    let name = gtk::TreeViewColumn::new();
    name.set_title(tr!("Nome"));
    name.set_sizing(gtk::TreeViewColumnSizing::Fixed);
    name.set_fixed_width(320);
    name.set_expand(true);
    name.set_resizable(true);
    name.set_clickable(true);
    let icon = gtk::CellRendererPixbuf::new();
    icon.set_padding(4, 3);
    icon.set_fixed_size(ROW_ICON_SIZE + 8, ROW_ICON_SIZE + 6);
    CellLayoutExt::pack_start(&name, &icon, false);
    CellLayoutExt::set_cell_data_func(&name, &icon, Some(Box::new(image_data_func)));
    text.set_property("ellipsize", pango::EllipsizeMode::Middle);
    CellLayoutExt::pack_start(&name, text, true);
    CellLayoutExt::add_attribute(&name, text, "text", COL_NAME as i32);
    CellLayoutExt::add_attribute(&name, text, "sensitive", COL_SENSITIVE as i32);
    let dots = crate::tags::dots_renderer(true);
    CellLayoutExt::pack_start(&name, &dots, false);
    CellLayoutExt::set_cell_data_func(&name, &dots, Some(Box::new(dots_data_func)));
    tree.append_column(&name);

    let mut headers = vec![(name.clone(), Header::Name)];
    if with_location {
        let location = text_column(tr!("Local"), COL_LOCATION, 240, 0.0);
        tree.append_column(&location);
        headers.push((location, Header::Location));
    }
    for (title, col, width, xalign, header) in [
        (tr!("Modificado em"), COL_MTIME_TEXT, 160, 0.0, Header::Mtime),
        (tr!("Tamanho"), COL_SIZE_TEXT, 100, 1.0, Header::Size),
        (tr!("Tipo"), COL_TYPE_TEXT, 180, 0.0, Header::Type),
    ] {
        let column = text_column(title, col, width, xalign);
        tree.append_column(&column);
        headers.push((column, header));
    }

    // Origem: site de onde o arquivo foi baixado (só em Downloads).
    let origin = gtk::TreeViewColumn::new();
    origin.set_title(tr!("Origem"));
    origin.set_sizing(gtk::TreeViewColumnSizing::Fixed);
    origin.set_fixed_width(170);
    origin.set_resizable(true);
    origin.set_clickable(true);
    let renderer = gtk::CellRendererText::new();
    renderer.set_property("ellipsize", pango::EllipsizeMode::End);
    renderer.set_padding(6, 0);
    CellLayoutExt::pack_start(&origin, &renderer, true);
    CellLayoutExt::add_attribute(&origin, &renderer, "sensitive", COL_SENSITIVE as i32);
    CellLayoutExt::set_cell_data_func(
        &origin,
        &renderer,
        Some(Box::new(|_, cell, model, iter| {
            let site = model
                .value(iter, COL_INFO as i32)
                .get::<gio::FileInfo>()
                .map(|info| crate::provenance::site_of(&info))
                .unwrap_or_default();
            cell.set_property("text", site);
        })),
    );
    origin.set_visible(false);
    // Logo depois do Nome: em Downloads é a informação mais útil.
    tree.insert_column(&origin, 1);
    headers.push((origin, Header::Origin));
    (tree, name, icon, dots, headers)
}

fn build_icons(text: &gtk::CellRendererText) -> (gtk::IconView, gtk::CellRendererPixbuf, gtk::CellRendererPixbuf) {
    let icons = gtk::IconView::new();
    icons.set_selection_mode(gtk::SelectionMode::Multiple);
    icons.set_item_orientation(gtk::Orientation::Vertical);
    icons.set_item_width(96);
    icons.set_item_padding(6);
    icons.set_column_spacing(6);
    icons.set_row_spacing(6);
    IconViewExt::set_margin(&icons, 12);
    icons.set_activate_on_single_click(false);

    // Ícone grande, ou a miniatura quando ela estiver pronta.
    let pixbuf = gtk::CellRendererPixbuf::new();
    pixbuf.set_property("stock-size", gtk::IconSize::Dialog.into_glib() as u32);
    pixbuf.set_fixed_size(ICON_THUMB_SIZE, ICON_THUMB_SIZE);
    CellLayoutExt::pack_start(&icons, &pixbuf, false);
    CellLayoutExt::set_cell_data_func(&icons, &pixbuf, Some(Box::new(image_data_func)));

    // Quebra, "…" e centralização ficam no desenhista (render::name_layout).
    text.set_xalign(0.5);
    text.set_yalign(0.0);
    CellLayoutExt::pack_start(&icons, text, false);
    CellLayoutExt::add_attribute(&icons, text, "text", COL_NAME as i32);
    CellLayoutExt::add_attribute(&icons, text, "sensitive", COL_SENSITIVE as i32);
    // Bolinhas das etiquetas, embaixo do nome.
    let dots = crate::tags::dots_renderer(false);
    dots.set_xalign(0.5);
    CellLayoutExt::pack_start(&icons, &dots, false);
    CellLayoutExt::set_cell_data_func(&icons, &dots, Some(Box::new(dots_data_func)));
    (icons, pixbuf, dots)
}

/// Escala da tela (HiDPI) de uma lista ou grade.
fn layout_scale(layout: &gtk::CellLayout) -> i32 {
    if let Some(col) = layout.downcast_ref::<gtk::TreeViewColumn>() {
        col.tree_view().map(|t| t.scale_factor()).unwrap_or(1)
    } else if let Some(widget) = layout.downcast_ref::<gtk::IconView>() {
        widget.scale_factor()
    } else {
        1
    }
}

/// Bolinhas das etiquetas do item.
fn dots_data_func(layout: &gtk::CellLayout, cell: &gtk::CellRenderer, model: &gtk::TreeModel, iter: &gtk::TreeIter) {
    let info = model.value(iter, COL_INFO as i32).get::<gio::FileInfo>().ok();
    crate::tags::set_cell_dots(cell, info.as_ref(), layout_scale(layout));
    cell.set_property("sensitive", get_value::<bool>(model, iter, COL_SENSITIVE));
}

/// Miniatura (se já carregou) ou ícone do tema, nítidos em telas HiDPI.
fn image_data_func(layout: &gtk::CellLayout, cell: &gtk::CellRenderer, model: &gtk::TreeModel, iter: &gtk::TreeIter) {
    let scale = layout_scale(layout);
    let thumb = model
        .value(iter, COL_THUMB as i32)
        .get::<Option<gtk::gdk_pixbuf::Pixbuf>>()
        .ok()
        .flatten();
    let icon: gio::Icon = get_value(model, iter, COL_ICON);
    render::set_cell_image(cell, scale, thumb, &icon);
    cell.set_property("sensitive", get_value::<bool>(model, iter, COL_SENSITIVE));
}

/// Índice de posições (TreeModelFilter sem filtro) por cima do TreeStore.
/// Criado direto pelo GTK: o `TreeModelFilter::new` do gtk-rs 0.18 guarda
/// uma referência a mais (`from_glib_none` numa função que já devolve a
/// referência), e o índice nunca seria destruído: continuaria recebendo
/// cada linha inserida no TreeStore (custo quadrático, acumulando a cada
/// pasta aberta).
fn grid_index(store: &gtk::TreeStore) -> gtk::TreeModel {
    use glib::translate::{FromGlibPtrFull, ToGlibPtr};
    // SAFETY: `gtk_tree_model_filter_new` devolve uma referência nova (transfer
    // full), assumida aqui uma única vez; `store` é um GtkTreeModel válido.
    unsafe {
        gtk::TreeModel::from_glib_full(gtk::ffi::gtk_tree_model_filter_new(
            store.upcast_ref::<gtk::TreeModel>().to_glib_none().0,
            std::ptr::null_mut(),
        ))
    }
}

#[cfg(test)]
#[test]
fn indice_da_grade_nao_vaza() {
    if gtk::init().is_err() {
        return; // sem tela (DISPLAY): não há como criar objetos do GTK
    }
    let store = gtk::TreeStore::new(&[glib::Type::STRING]);
    let index = grid_index(&store);
    assert_eq!(index.ref_count(), 1, "só a nossa referência");
    let weak = index.downgrade();
    drop(index);
    assert!(weak.upgrade().is_none(), "destruído ao soltar");
}

/// Espera o widget ser desenhado na tela (até 200 ms), para um aviso
/// aparecer antes de um trabalho que segura a janela. Fora da tela (aba
/// escondida), não espera.
async fn wait_painted(widget: &gtk::Widget) {
    if !widget.is_mapped() {
        return;
    }
    let Some(clock) = widget.frame_clock() else { return };
    let painted = Rc::new(Cell::new(false));
    let flag = painted.clone();
    let id = clock.connect_after_paint(move |_| flag.set(true));
    widget.queue_draw();
    for _ in 0..20 {
        if painted.get() {
            break;
        }
        glib::timeout_future(std::time::Duration::from_millis(10)).await;
    }
    clock.disconnect(id);
    // Um respiro para o quadro chegar à tela.
    glib::timeout_future(std::time::Duration::from_millis(10)).await;
}

/// Fotos, vídeos e PDFs ganham miniatura.
fn wants_thumbnail(info: &gio::FileInfo) -> bool {
    let ct = util::content_type(info).unwrap_or_default();
    ct.starts_with("image/") || ct.starts_with("video/") || ct == "application/pdf"
}

/// Tamanho já calculado há pouco (evita recalcular a cada atualização).
fn cached_size(file: &gio::File) -> Option<u64> {
    SIZE_CACHE.with(|c| {
        c.borrow()
            .get(file.uri().as_str())
            .filter(|(_, when)| when.elapsed().as_secs() < SIZE_CACHE_SECS)
            .map(|(b, _)| *b)
    })
}

/// Roda sem modificadores sobre a tira da Galeria: quanto andar na
/// horizontal (em passos de roda; negativo = para a esquerda). `None` deixa
/// o GTK tratar como sempre (Shift+roda, Ctrl+roda, rolagem lateral do
/// touchpad).
fn strip_wheel_dx(state: gdk::ModifierType, direction: gdk::ScrollDirection, delta: (f64, f64)) -> Option<f64> {
    let mods = state
        & (gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::MOD1_MASK
            | gdk::ModifierType::SUPER_MASK);
    if !mods.is_empty() {
        return None;
    }
    match direction {
        gdk::ScrollDirection::Up => Some(-1.0),
        gdk::ScrollDirection::Down => Some(1.0),
        gdk::ScrollDirection::Smooth if delta.0 == 0.0 && delta.1 != 0.0 => Some(delta.1),
        _ => None,
    }
}

/// Tira de miniaturas da Galeria (sem nomes, numa linha só).
fn build_strip() -> (gtk::IconView, gtk::CellRendererPixbuf) {
    let strip = gtk::IconView::new();
    strip.set_selection_mode(gtk::SelectionMode::Multiple);
    strip.set_item_orientation(gtk::Orientation::Vertical);
    strip.set_item_width(ICON_THUMB_SIZE + 8);
    strip.set_item_padding(4);
    strip.set_column_spacing(4);
    strip.set_row_spacing(0);
    IconViewExt::set_margin(&strip, 8);
    strip.set_activate_on_single_click(false);
    strip.set_tooltip_column(COL_NAME as i32);
    let pixbuf = gtk::CellRendererPixbuf::new();
    pixbuf.set_property("stock-size", gtk::IconSize::Dialog.into_glib() as u32);
    pixbuf.set_fixed_size(ICON_THUMB_SIZE, ICON_THUMB_SIZE);
    CellLayoutExt::pack_start(&strip, &pixbuf, false);
    CellLayoutExt::set_cell_data_func(&strip, &pixbuf, Some(Box::new(image_data_func)));
    let dots = crate::tags::dots_renderer(false);
    dots.set_xalign(0.5);
    CellLayoutExt::pack_start(&strip, &dots, false);
    CellLayoutExt::set_cell_data_func(&strip, &dots, Some(Box::new(dots_data_func)));
    (strip, dots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Galeria: a roda sozinha anda a tira; com modificadores ou rolagem
    /// lateral, fica com o GTK como antes.
    #[test]
    fn roda_na_tira_da_galeria() {
        use gdk::ModifierType as M;
        use gdk::ScrollDirection as D;
        assert_eq!(strip_wheel_dx(M::empty(), D::Down, (0.0, 0.0)), Some(1.0));
        assert_eq!(strip_wheel_dx(M::empty(), D::Up, (0.0, 0.0)), Some(-1.0));
        assert_eq!(strip_wheel_dx(M::empty(), D::Smooth, (0.0, 0.5)), Some(0.5));
        assert_eq!(strip_wheel_dx(M::empty(), D::Smooth, (0.3, 0.0)), None);
        assert_eq!(strip_wheel_dx(M::empty(), D::Smooth, (0.3, 0.2)), None);
        assert_eq!(strip_wheel_dx(M::empty(), D::Left, (0.0, 0.0)), None);
        assert_eq!(strip_wheel_dx(M::SHIFT_MASK, D::Down, (0.0, 0.0)), None);
        assert_eq!(strip_wheel_dx(M::CONTROL_MASK, D::Smooth, (0.0, 1.0)), None);
        // Botões do mouse apertados não contam como modificador.
        assert_eq!(strip_wheel_dx(M::BUTTON1_MASK, D::Down, (0.0, 0.0)), Some(1.0));
    }

    /// Galeria de verdade (precisa de tela; janela fora da tela): um giro da
    /// roda, sem teclas, anda a tira para a direita e o contrário volta.
    /// `cargo test galeria_roda_anda_a_tira -- --ignored`
    #[test]
    #[ignore = "precisa de display"]
    fn galeria_roda_anda_a_tira() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let dir = std::env::temp_dir().join(format!("colunas-galeria-roda-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..60 {
            std::fs::write(dir.join(format!("arquivo {i:02}.txt")), b"").unwrap();
        }
        let view = FolderView::new(Mode::Gallery);
        let win = gtk::OffscreenWindow::new();
        win.set_size_request(500, 400);
        win.add(&view.widget);
        win.show_all();
        view.set_location(&gio::File::for_path(&dir), None);
        let start = Instant::now();
        while view.count.get() < 60 && start.elapsed() < Duration::from_secs(10) {
            gtk::main_iteration_do(false);
        }
        settle();

        let wheel = |direction: gdk::ffi::GdkScrollDirection| {
            let mut ev = gdk::Event::new(gdk::EventType::Scroll);
            unsafe {
                let p = glib::translate::ToGlibPtrMut::<*mut gdk::ffi::GdkEvent>::to_glib_none_mut(&mut ev).0
                    as *mut gdk::ffi::GdkEventScroll;
                (*p).direction = direction;
            }
            view.scrolled.emit_by_name::<bool>("scroll-event", &[&ev])
        };
        let adj = view.scrolled.hadjustment();
        assert!(adj.upper() > adj.page_size(), "a tira precisa ter o que rolar");
        assert_eq!(adj.value(), 0.0);
        assert!(wheel(gdk::ffi::GDK_SCROLL_DOWN), "a Galeria trata a roda");
        let moved = adj.value();
        assert!(moved > 0.0, "a roda para baixo anda a tira para a direita");
        assert!(wheel(gdk::ffi::GDK_SCROLL_UP));
        assert_eq!(adj.value(), 0.0, "a roda para cima volta");

        unsafe { win.destroy() };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Roda o laço do GTK até ficar 45 ms sem nada pendente.
    fn settle() {
        let mut quiet = 0;
        while quiet < 15 {
            if gtk::events_pending() {
                gtk::main_iteration_do(false);
                quiet = 0;
            } else {
                quiet += 1;
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    }

    /// Medição (precisa de tela): abrir uma pasta existente, como o usuário.
    /// `PASTA=/tmp/z20000 MODO=icones|lista|galeria cargo test --release abrir_pasta_grande -- --ignored --nocapture`
    #[test]
    #[ignore = "medição; precisa de display"]
    fn abrir_pasta_grande() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let dir = std::path::PathBuf::from(std::env::var("PASTA").expect("PASTA=/caminho"));
        let n = std::fs::read_dir(&dir).unwrap().count();
        let mode = match std::env::var("MODO").as_deref() {
            Ok("lista") => Mode::List,
            Ok("galeria") => Mode::Gallery,
            _ => Mode::Icons,
        };
        let view = FolderView::new(mode);
        let win = gtk::OffscreenWindow::new();
        win.set_size_request(1000, 700);
        win.add(&view.widget);
        win.show_all();
        settle();
        let start = Instant::now();
        view.set_location(&gio::File::for_path(&dir), None);
        while view.count.get() < n && start.elapsed() < Duration::from_secs(300) {
            gtk::main_iteration_do(false);
        }
        win.queue_draw();
        settle();
        println!("ATUAL {:?} {n} itens: abrir {:?}", mode, start.elapsed().saturating_sub(Duration::from_millis(45)));
        unsafe { win.destroy() };
    }

    /// Medição (precisa de tela): a grade de Ícones de verdade, numa janela
    /// fora da tela, com uma pasta de nomes longos. Não grava preferências.
    /// `COLUNAS_ITENS=50000 cargo test --release icones_pasta_grande -- --ignored --nocapture`
    #[test]
    #[ignore = "medição; precisa de display"]
    fn icones_pasta_grande() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let n: usize = std::env::var("COLUNAS_ITENS").ok().and_then(|v| v.parse().ok()).unwrap_or(6000);
        let dir = std::env::temp_dir().join(format!("colunas-icones-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..n {
            let name = format!("relatório financeiro trimestral versão final revisada {i}.txt");
            std::fs::write(dir.join(name), b"").unwrap();
        }

        let view = FolderView::new(Mode::Icons);
        let win = gtk::OffscreenWindow::new();
        win.set_size_request(1000, 700);
        win.add(&view.widget);
        win.show_all();
        settle();

        // O aviso "Exibindo N itens…" tem de aparecer na tela (pastas grandes).
        let notice_painted = Rc::new(Cell::new(false));
        {
            let (flag, busy) = (notice_painted.clone(), view.busy.clone());
            view.busy.connect_draw(move |_, _| {
                if busy.is_visible() {
                    flag.set(true);
                }
                glib::Propagation::Proceed
            });
        }
        let start = Instant::now();
        view.set_location(&gio::File::for_path(&dir), None);
        while view.count.get() < n && start.elapsed() < Duration::from_secs(120) {
            gtk::main_iteration_do(false);
        }
        win.queue_draw();
        settle();
        let open = start.elapsed().saturating_sub(Duration::from_millis(45));

        let mut steps = Vec::new();
        for px in [128, 48] {
            let t = Instant::now();
            view.set_zoom_sizes(px);
            win.queue_draw();
            settle();
            steps.push((px, t.elapsed().saturating_sub(Duration::from_millis(45))));
        }
        println!("Ícones, {n} itens: abrir {open:?}; passos de zoom {steps:?}");
        assert_eq!(view.count.get(), n, "todos os itens na grade");
        if n >= BUSY_NOTICE_ITEMS {
            assert!(notice_painted.get(), "o aviso foi desenhado antes de inserir os itens");
        }
        assert!(!view.busy.is_visible(), "o aviso some quando os itens aparecem");
        // Todos os nomes com a mesma altura (3 linhas), em qualquer nível.
        let (_, h) = view.text_renderer.fixed_size();
        assert!(h > 0);

        unsafe { win.destroy() };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
