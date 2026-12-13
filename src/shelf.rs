//! Prateleira: uma bandeja à direita da janela onde você junta arquivos de
//! pastas diferentes enquanto navega, e depois arrasta tudo de uma vez para
//! o destino (ou usa "Copiar aqui" / "Mover aqui").
//!
//! - A Prateleira só guarda referências: pôr ou tirar algo dela nunca mexe
//!   nos arquivos.
//! - É a mesma em todas as janelas e continua lá depois de fechar o
//!   Colunas (`~/.config/colunas/prateleira.txt`).
//! - Itens que foram movidos ou apagados somem dela sozinhos.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::dnd;
use crate::file_ops::{self, TransferKind};
use crate::frecency;
use crate::util;

// ----------------------------------------------------------------------
// Conteúdo (compartilhado por todas as janelas)
// ----------------------------------------------------------------------

thread_local! {
    static ITEMS: RefCell<Option<Vec<gio::File>>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Box<dyn Fn() -> bool>>> = RefCell::new(Vec::new());
    /// Um arrasto que começou na própria Prateleira (para não soltar nela).
    static DRAGGING_FROM_SHELF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn store_path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("prateleira.txt")
}

fn with_items<R>(f: impl FnOnce(&mut Vec<gio::File>) -> R) -> R {
    ITEMS.with(|items| {
        let mut items = items.borrow_mut();
        let list = items.get_or_insert_with(|| {
            std::fs::read_to_string(store_path())
                .map(|text| {
                    text.lines()
                        .filter(|l| !l.is_empty())
                        .map(gio::File::for_uri)
                        .collect()
                })
                .unwrap_or_default()
        });
        f(list)
    })
}

/// Itens na Prateleira, na ordem em que foram postos.
pub fn items() -> Vec<gio::File> {
    with_items(|items| items.clone())
}

pub fn is_empty() -> bool {
    with_items(|items| items.is_empty())
}

/// Põe arquivos na Prateleira (os que já estão lá são ignorados). Itens da
/// Lixeira e de "Recentes" não entram: eles não são arquivos de verdade.
pub fn add(files: &[gio::File]) -> usize {
    let added = with_items(|items| {
        let mut added = 0;
        for f in files {
            let scheme = f.uri_scheme().map(|s| s.to_string()).unwrap_or_default();
            if scheme == "trash" || scheme == "recent" {
                continue;
            }
            if !items.iter().any(|i| i.equal(f)) {
                items.push(f.clone());
                added += 1;
            }
        }
        added
    });
    if added > 0 {
        changed();
    }
    added
}

/// Tira arquivos da Prateleira (os arquivos em si não mudam).
pub fn remove(files: &[gio::File]) {
    let before = with_items(|items| items.len());
    let after = with_items(|items| {
        items.retain(|i| !files.iter().any(|f| f.equal(i)));
        items.len()
    });
    if after != before {
        changed();
    }
}

pub fn clear() {
    if !is_empty() {
        with_items(|items| items.clear());
        changed();
    }
}

/// Avisa quando o conteúdo mudar. O retorno de `f` diz se o aviso deve
/// continuar (`false` quando a janela já foi fechada).
pub fn connect_changed(f: impl Fn() -> bool + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn changed() {
    save();
    // Tira a lista do lugar antes de chamar (um aviso pode mexer na
    // Prateleira de novo).
    let listeners = LISTENERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let alive: Vec<Box<dyn Fn() -> bool>> = listeners.into_iter().filter(|f| f()).collect();
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        let added_meanwhile = std::mem::take(&mut *l);
        *l = alive;
        l.extend(added_meanwhile);
    });
}

fn save() {
    let text: String = with_items(|items| items.iter().map(|f| format!("{}\n", f.uri())).collect());
    let p = store_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&p, text);
}

/// Confere numa thread se os itens ainda existem e tira os que sumiram
/// (movidos, renomeados ou apagados).
pub fn prune_missing() {
    let paths: Vec<(String, PathBuf)> = with_items(|items| {
        items
            .iter()
            .filter(|f| f.is_native())
            .filter_map(|f| f.path().map(|p| (f.uri().to_string(), p)))
            .collect()
    });
    if paths.is_empty() {
        return;
    }
    let (tx, rx) = mpsc::channel::<Vec<String>>();
    std::thread::spawn(move || {
        let missing = paths
            .into_iter()
            .filter(|(_, p)| std::fs::symlink_metadata(p).is_err())
            .map(|(uri, _)| uri)
            .collect();
        let _ = tx.send(missing);
    });
    glib::timeout_add_local(Duration::from_millis(100), move || match rx.try_recv() {
        Ok(missing) => {
            if !missing.is_empty() {
                let files: Vec<gio::File> = missing.iter().map(|u| gio::File::for_uri(u)).collect();
                remove(&files);
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(_) => glib::ControlFlow::Break,
    });
}

// ----------------------------------------------------------------------
// Painel
// ----------------------------------------------------------------------

/// Pasta atual da janela (destino de "Copiar aqui" / "Mover aqui").
type DirFn = Rc<dyn Fn() -> Option<gio::File>>;
/// Mostra um arquivo na aba atual (abre a pasta dele e seleciona).
type RevealFn = Rc<dyn Fn(&gio::File)>;

pub struct ShelfPanel {
    pub widget: gtk::Revealer,
    list: gtk::ListBox,
    stack: gtk::Stack,
    count: gtk::Label,
    copy_button: gtk::Button,
    move_button: gtk::Button,
    clear_button: gtk::Button,
    /// Parte de baixo do rodapé (sem a linha), para igualar a altura.
    footer_body: gtk::Box,
    /// Arquivo de cada linha, na ordem da lista.
    rows: RefCell<Vec<gio::File>>,
    current_dir: RefCell<Option<DirFn>>,
    reveal: RefCell<Option<RevealFn>>,
    me: Weak<ShelfPanel>,
}

impl ShelfPanel {
    pub fn new() -> Rc<Self> {
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        revealer.set_transition_duration(180);

        // Título: "Prateleira   3 itens   [x]"
        let title = gtk::Label::new(None);
        title.set_markup(tr!("<b>Prateleira</b>"));
        title.set_xalign(0.0);
        let count = gtk::Label::new(None);
        count.style_context().add_class("dim-label");
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        crate::keymap::bind_tooltip(&close, tr!("Esconder a Prateleira"), "win.show-shelf");
        close.set_action_name(Some("win.show-shelf"));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.set_margin_start(10);
        header.set_margin_end(4);
        header.set_margin_top(4);
        header.set_margin_bottom(4);
        header.pack_start(&title, false, false, 0);
        header.pack_start(&count, false, false, 0);
        header.pack_end(&close, false, false, 0);

        // Vazia: explica o que fazer.
        let empty_icon = gtk::Image::from_gicon(
            &gio::ThemedIcon::from_names(&["folder-drag-accept-symbolic", "insert-object-symbolic", "list-add-symbolic"]),
            gtk::IconSize::Dialog,
        );
        empty_icon.style_context().add_class("dim-label");
        let empty_text = gtk::Label::new(Some(tr!(
            "Arraste arquivos para cá para juntá-los enquanto navega.\n\n\
             Depois, arraste tudo para o destino ou use os botões abaixo."
        )));
        empty_text.set_line_wrap(true);
        empty_text.set_justify(gtk::Justification::Center);
        empty_text.set_max_width_chars(32);
        empty_text.style_context().add_class("dim-label");
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 12);
        empty.set_valign(gtk::Align::Center);
        empty.set_margin_start(12);
        empty.set_margin_end(12);
        empty.pack_start(&empty_icon, false, false, 0);
        empty.pack_start(&empty_text, false, false, 0);

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Multiple);
        list.set_activate_on_single_click(false);
        let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.add(&list);

        let stack = gtk::Stack::new();
        stack.add_named(&empty, "vazia");
        stack.add_named(&scroller, "lista");

        let copy_button = gtk::Button::with_label(tr!("Copiar aqui"));
        copy_button.set_tooltip_text(Some(tr!(
            "Copia os itens da Prateleira (ou só os selecionados) para a pasta aberta"
        )));
        let move_button = gtk::Button::with_label(tr!("Mover aqui"));
        move_button.set_tooltip_text(Some(tr!(
            "Move os itens da Prateleira (ou só os selecionados) para a pasta aberta"
        )));
        let clear_button = gtk::Button::from_icon_name(Some("edit-clear-all-symbolic"), gtk::IconSize::Button);
        clear_button.set_tooltip_text(Some(tr!("Limpar a Prateleira (os arquivos não são apagados)")));
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        buttons.style_context().add_class("linked");
        buttons.pack_start(&copy_button, true, true, 0);
        buttons.pack_start(&move_button, true, true, 0);
        // Rodapé sem fundo próprio: a linha de cima dele fica na mesma altura
        // da linha da barra de caminho (ver `set_footer_height`), e as duas
        // parecem uma barra só.
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.style_context().add_class("colunas-shelf-footer");
        actions.set_margin_start(8);
        actions.set_margin_end(8);
        buttons.set_valign(gtk::Align::Center);
        clear_button.set_valign(gtk::Align::Center);
        clear_button.set_relief(gtk::ReliefStyle::None);
        actions.pack_start(&buttons, true, true, 0);
        actions.pack_end(&clear_button, false, false, 0);
        let provider = gtk::CssProvider::new();
        let _ = provider.load_from_data(
            b".colunas-shelf-footer button { min-height: 22px; padding-top: 1px; padding-bottom: 1px; }",
        );
        for b in [&copy_button, &move_button, &clear_button] {
            b.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        footer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        footer.pack_start(&actions, true, true, 0);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.set_size_request(320, -1);
        column.pack_start(&header, false, false, 0);
        column.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        column.pack_start(&stack, true, true, 0);
        column.pack_start(&footer, false, false, 0);

        let outer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        outer.pack_start(&gtk::Separator::new(gtk::Orientation::Vertical), false, false, 0);
        outer.pack_start(&column, true, true, 0);
        revealer.add(&outer);
        // As páginas precisam estar visíveis para o Stack aceitar trocar
        // entre elas (senão, ao abrir o programa, ficava na página "vazia").
        outer.show_all();

        let panel = Rc::new_cyclic(|me| ShelfPanel {
            widget: revealer,
            list,
            stack,
            count,
            copy_button,
            move_button,
            clear_button,
            footer_body: actions,
            rows: RefCell::new(Vec::new()),
            current_dir: RefCell::new(None),
            reveal: RefCell::new(None),
            me: me.clone(),
        });
        panel.connect_signals(&column);
        panel.rebuild();

        let weak = Rc::downgrade(&panel);
        connect_changed(move || match weak.upgrade() {
            Some(p) => {
                p.rebuild();
                true
            }
            None => false,
        });
        panel
    }

    /// Liga o painel à janela.
    pub fn set_handlers(&self, current_dir: DirFn, reveal: RevealFn) {
        *self.current_dir.borrow_mut() = Some(current_dir);
        *self.reveal.borrow_mut() = Some(reveal);
    }

    /// Iguala o rodapé às barras de baixo da aba (`height` vai da linha de
    /// cima delas até o fim; 0 quando estão escondidas).
    pub fn set_footer_height(&self, height: i32) {
        let h = if height > 1 { height - 1 } else { -1 };
        if self.footer_body.size_request().1 != h {
            self.footer_body.set_size_request(-1, h);
        }
    }

    fn connect_signals(&self, drop_area: &gtk::Box) {
        // ---- Soltar arquivos na Prateleira ----
        // Só aceita "copiar": assim o programa de onde veio o arrasto nunca
        // apaga o original (a Prateleira guarda só a referência).
        let targets = vec![gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 0)];
        drop_area.drag_dest_set(gtk::DestDefaults::HIGHLIGHT, &targets, gdk::DragAction::COPY);
        drop_area.connect_drag_motion(|_, ctx, _, _, time| {
            if DRAGGING_FROM_SHELF.with(|d| d.get()) {
                ctx.drag_status(gdk::DragAction::empty(), time);
            } else {
                ctx.drag_status(gdk::DragAction::COPY, time);
            }
            true
        });
        drop_area.connect_drag_drop(|w, ctx, _, _, time| {
            if DRAGGING_FROM_SHELF.with(|d| d.get()) {
                return false;
            }
            w.drag_get_data(ctx, &gdk::Atom::intern("text/uri-list"), time);
            true
        });
        drop_area.connect_drag_data_received(|_, ctx, _, _, data, _, time| {
            let files: Vec<gio::File> = data.uris().iter().map(|u| gio::File::for_uri(u)).collect();
            // `false`: não pede para apagar o original.
            ctx.drag_finish(!files.is_empty(), false, time);
            add(&files);
        });

        // ---- Botões ----
        let weak = self.me.clone();
        self.copy_button.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                p.transfer_here(b, TransferKind::Copy);
            }
        });
        let weak = self.me.clone();
        self.move_button.connect_clicked(move |b| {
            if let Some(p) = weak.upgrade() {
                p.transfer_here(b, TransferKind::Move);
            }
        });
        self.clear_button.connect_clicked(|_| clear());

        // ---- Lista ----
        let weak = self.me.clone();
        self.list.connect_row_activated(move |_, row| {
            if let Some(p) = weak.upgrade() {
                if let Some(file) = p.file_at(row.index()) {
                    p.show_in_folder(&file);
                }
            }
        });
        let weak = self.me.clone();
        self.list.connect_key_press_event(move |_, event| {
            use gdk::keys::constants as key;
            let k = event.keyval();
            if k == key::Delete || k == key::KP_Delete || k == key::BackSpace {
                if let Some(p) = weak.upgrade() {
                    remove(&p.selected_files());
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let weak = self.me.clone();
        self.list.connect_button_press_event(move |list, event| {
            if event.button() != 3 || event.event_type() != gdk::EventType::ButtonPress {
                return glib::Propagation::Proceed;
            }
            let Some(p) = weak.upgrade() else { return glib::Propagation::Proceed };
            // A posição do clique vem relativa à caixa de eventos da linha,
            // não à lista: acha a linha pelo widget clicado.
            let mut ev: gdk::Event = (**event).clone();
            let row = gtk::event_widget(&mut ev)
                .and_then(|w| w.ancestor(gtk::ListBoxRow::static_type()))
                .and_then(|w| w.downcast::<gtk::ListBoxRow>().ok());
            let Some(row) = row else {
                return glib::Propagation::Proceed;
            };
            if !row.is_selected() {
                list.unselect_all();
                list.select_row(Some(&row));
            }
            p.popup_menu(event);
            glib::Propagation::Stop
        });
    }

    fn file_at(&self, index: i32) -> Option<gio::File> {
        self.rows.borrow().get(index.max(0) as usize).cloned()
    }

    fn selected_files(&self) -> Vec<gio::File> {
        self.list
            .selected_rows()
            .iter()
            .filter_map(|r| self.file_at(r.index()))
            .collect()
    }

    /// Selecionados, ou todos se nada estiver selecionado.
    fn files_for_action(&self) -> Vec<gio::File> {
        let selected = self.selected_files();
        if selected.is_empty() {
            items()
        } else {
            selected
        }
    }

    fn show_in_folder(&self, file: &gio::File) {
        let reveal = self.reveal.borrow().clone();
        if let Some(reveal) = reveal {
            reveal(file);
        }
    }

    fn transfer_here(&self, widget: &gtk::Button, kind: TransferKind) {
        let dir = self.current_dir.borrow().as_ref().and_then(|f| f());
        let Some(dir) = dir else { return };
        // Itens que já estão nesta pasta não precisam ir para ela.
        let files: Vec<gio::File> = self
            .files_for_action()
            .into_iter()
            .filter(|f| !f.parent().map(|p| p.equal(&dir)).unwrap_or(false))
            .collect();
        if files.is_empty() {
            return;
        }
        let reveal = self.reveal.borrow().clone();
        let originals = files.clone();
        file_ops::transfer(util::parent_window(widget), files, dir, kind, move |created| {
            if kind == TransferKind::Move {
                // Foram para outro lugar: saem da Prateleira.
                remove(&originals);
            }
            if let (Some(reveal), Some(first)) = (reveal, created.first()) {
                reveal(first);
            }
        });
    }

    fn popup_menu(&self, event: &gdk::EventButton) {
        let files = self.selected_files();
        if files.is_empty() {
            return;
        }
        let menu = gtk::Menu::new();
        let open = gtk::MenuItem::with_label(tr!("Abrir"));
        let reveal = gtk::MenuItem::with_label(tr!("Mostrar na pasta"));
        let take = gtk::MenuItem::with_label(tr!("Tirar da Prateleira"));
        reveal.set_sensitive(files.len() == 1);

        let weak = self.me.clone();
        let f = files.clone();
        open.connect_activate(move |_| {
            if let Some(p) = weak.upgrade() {
                for file in &f {
                    util::open_with_default_app(file, &p.list);
                }
            }
        });
        let weak = self.me.clone();
        let f = files.clone();
        reveal.connect_activate(move |_| {
            if let (Some(p), Some(file)) = (weak.upgrade(), f.first()) {
                p.show_in_folder(file);
            }
        });
        take.connect_activate(move |_| remove(&files));

        menu.append(&open);
        menu.append(&reveal);
        menu.append(&gtk::SeparatorMenuItem::new());
        menu.append(&take);
        menu.show_all();
        menu.set_attach_widget(Some(&self.list));
        menu.popup_at_pointer(Some(event));
    }

    /// Refaz a lista com o conteúdo atual da Prateleira.
    fn rebuild(&self) {
        let files = items();
        for child in self.list.children() {
            self.list.remove(&child);
        }
        for file in &files {
            let row = self.build_row(file);
            self.list.add(&row);
        }
        self.list.show_all();
        *self.rows.borrow_mut() = files.clone();

        let n = files.len();
        self.count.set_text(&match n {
            0 => String::new(),
            n => trn!("{} item", "{} itens", n),
        });
        self.stack.set_visible_child_name(if n == 0 { "vazia" } else { "lista" });
        self.copy_button.set_sensitive(n > 0);
        self.move_button.set_sensitive(n > 0);
        self.clear_button.set_sensitive(n > 0);
    }

    fn build_row(&self, file: &gio::File) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hbox.set_margin_start(8);
        hbox.set_margin_end(4);
        hbox.set_margin_top(3);
        hbox.set_margin_bottom(3);

        let image = gtk::Image::from_icon_name(Some("text-x-generic"), gtk::IconSize::Dnd);
        image.set_size_request(32, 32);
        hbox.pack_start(&image, false, false, 0);

        let name = util::file_name(file);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let name_label = gtk::Label::new(Some(&name));
        name_label.set_xalign(0.0);
        name_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        texts.pack_start(&name_label, false, false, 0);
        let parent_text = match file.parent().and_then(|p| p.path()) {
            Some(p) => frecency::display_path(&p),
            None => file.parent().map(|p| p.parse_name().to_string()).unwrap_or_default(),
        };
        let parent_label = gtk::Label::new(None);
        parent_label.set_markup(&format!("<small>{}</small>", glib::markup_escape_text(&parent_text)));
        parent_label.set_xalign(0.0);
        parent_label.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        parent_label.style_context().add_class("dim-label");
        texts.pack_start(&parent_label, false, false, 0);
        hbox.pack_start(&texts, true, true, 0);
        row.set_tooltip_text(Some(&file.parse_name()));

        let remove_button = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        remove_button.set_relief(gtk::ReliefStyle::None);
        remove_button.set_focus_on_click(false);
        remove_button.set_valign(gtk::Align::Center);
        remove_button.set_tooltip_text(Some(tr!("Tirar da Prateleira (o arquivo não é apagado)")));
        let f = file.clone();
        remove_button.connect_clicked(move |_| remove(&[f.clone()]));
        hbox.pack_end(&remove_button, false, false, 0);
        // A linha da lista não recebe cliques sozinha (não tem janela
        // própria no GTK3); a caixa de eventos recebe, e é dela que o
        // arrasto começa.
        let grip = gtk::EventBox::new();
        grip.set_visible_window(false);
        grip.add(&hbox);
        row.add(&grip);

        // Ícone e miniatura chegam depois, sem travar a tela.
        let f = file.clone();
        let img = image.clone();
        let grip_weak = grip.downgrade();
        glib::MainContext::default().spawn_local(async move {
            let Ok(info) = f
                .query_info_future(
                    "standard::icon,standard::content-type,standard::type,time::modified,thumbnail::path",
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::LOW,
                )
                .await
            else {
                return;
            };
            if let Some(icon) = info.icon() {
                img.set_from_gicon(&icon, gtk::IconSize::Dnd);
                if let Some(grip) = grip_weak.upgrade() {
                    grip.drag_source_set_icon_gicon(&icon);
                }
            }
            if let Some(pixbuf) = crate::thumbnails::preview_pixbuf(f, info, 32).await {
                img.set_from_pixbuf(Some(&pixbuf));
            }
        });

        // Arrastar da Prateleira: leva a linha (ou todas as selecionadas, se
        // ela estiver entre elas) para qualquer pasta ou programa.
        let weak = self.me.clone();
        let row_weak = row.downgrade();
        let f = file.clone();
        dnd::widget_source(grip.upcast_ref(), move || {
            let (Some(p), Some(row)) = (weak.upgrade(), row_weak.upgrade()) else {
                return vec![crate::item_view::Selected::new(f.clone(), gio::FileInfo::new())];
            };
            let files = if row.is_selected() { p.selected_files() } else { vec![f.clone()] };
            // Itens da Prateleira são arquivos de verdade: classificados pelo endereço.
            files.into_iter().map(|f| crate::item_view::Selected::new(f, gio::FileInfo::new())).collect::<Vec<_>>()
        });
        grip.connect_drag_begin(|_, _| DRAGGING_FROM_SHELF.with(|d| d.set(true)));
        grip.connect_drag_end(|_, _| {
            DRAGGING_FROM_SHELF.with(|d| d.set(false));
            // Se foram movidos para outra pasta, saem da Prateleira.
            glib::timeout_add_local_once(Duration::from_millis(1500), prune_missing);
        });
        row
    }
}
