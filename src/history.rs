//! Janela "Histórico de operações" (menu ≡ ou paleta de comandos): o que
//! já foi feito, do mais recente para o mais antigo (`oplog.rs`), com
//! "Mostrar na pasta" e a lista de erros, quando houve.
//!
//! É uma janela só para o aplicativo todo; abrir de novo traz ela para a
//! frente. Ela se atualiza sozinha quando uma operação termina.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::oplog::{self, Entry, Status};
use crate::util;

/// Quantas linhas aparecem (as mais recentes).
const SHOW_MAX: usize = 300;

/// Como mostrar um item na pasta (dado pela janela que abriu o histórico).
pub type RevealFn = Rc<dyn Fn(&gio::File)>;

struct HistoryWindow {
    window: gtk::Window,
    list: gtk::ListBox,
    clear_button: gtk::Button,
}

thread_local! {
    static WINDOW: RefCell<Option<Rc<HistoryWindow>>> = const { RefCell::new(None) };
    /// Compartilhado com os botões "Mostrar": vale a última janela que abriu.
    static REVEAL: Rc<RefCell<Option<RevealFn>>> = Rc::new(RefCell::new(None));
}

/// Abre (ou traz para a frente) a janela do histórico.
pub fn show(parent: Option<gtk::Window>, reveal: RevealFn) {
    REVEAL.with(|r| *r.borrow_mut() = Some(reveal));
    let existing = WINDOW.with(|w| w.borrow().clone());
    let win = existing.unwrap_or_else(|| {
        let w = HistoryWindow::new();
        WINDOW.with(|slot| *slot.borrow_mut() = Some(w.clone()));
        w
    });
    win.window.set_transient_for(parent.as_ref());
    win.window.present();
}

/// Refaz a janela, se estiver aberta, com os textos no idioma novo.
pub fn relabel() {
    let Some(old) = WINDOW.with(|w| w.borrow_mut().take()) else { return };
    let parent = old.window.transient_for();
    unsafe { old.window.destroy() };
    let w = HistoryWindow::new();
    WINDOW.with(|slot| *slot.borrow_mut() = Some(w.clone()));
    // A janela de antes pode ter sido refeita também: fica sem "pai".
    w.window.set_transient_for(parent.filter(|p| p.is_visible()).as_ref());
    w.window.present();
}

impl HistoryWindow {
    fn new() -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(tr!("Histórico de operações"));
        window.set_type_hint(gdk::WindowTypeHint::Dialog);
        window.set_default_size(540, 520);
        window.set_icon_name(Some("system-file-manager"));
        window.connect_destroy(|_| WINDOW.with(|w| *w.borrow_mut() = None));

        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        let empty = gtk::Label::new(Some(tr!(
            "Nenhuma operação registrada ainda.\n\nCópias, movimentos, renomeações, idas para a Lixeira e outras operações aparecem aqui."
        )));
        empty.set_justify(gtk::Justification::Center);
        empty.set_line_wrap(true);
        empty.style_context().add_class("dim-label");
        empty.set_margin_top(32);
        empty.set_margin_start(24);
        empty.set_margin_end(24);
        empty.show();
        list.set_placeholder(Some(&empty));
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.add(&list);

        let clear_button = gtk::Button::with_label(tr!("Limpar histórico"));
        clear_button.set_tooltip_text(Some(tr!("Apaga só o histórico; nenhum arquivo é mexido")));
        clear_button.connect_clicked(|_| oplog::clear());
        let close = gtk::Button::with_label(tr!("Fechar"));
        let w = window.clone();
        close.connect_clicked(move |_| w.close());
        let actions = gtk::ActionBar::new();
        actions.pack_start(&clear_button);
        actions.pack_end(&close);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vbox.pack_start(&scroll, true, true, 0);
        vbox.pack_start(&actions, false, false, 0);
        window.add(&vbox);
        window.show_all();

        let this = Rc::new(HistoryWindow { window, list, clear_button });
        this.rebuild();
        let weak = Rc::downgrade(&this);
        oplog::connect_changed(move || match weak.upgrade() {
            Some(w) => {
                w.rebuild();
                true
            }
            None => false,
        });
        this
    }

    fn rebuild(&self) {
        for child in self.list.children() {
            self.list.remove(&child);
        }
        let entries = oplog::entries();
        self.clear_button.set_sensitive(!entries.is_empty());
        for entry in entries.into_iter().take(SHOW_MAX) {
            self.list.add(&row(entry));
        }
        self.list.show_all();
    }
}

fn row(entry: Entry) -> gtk::ListBoxRow {
    let icon = gtk::Image::from_icon_name(Some(entry.kind.icon()), gtk::IconSize::Button);
    icon.set_valign(gtk::Align::Start);
    icon.set_margin_top(2);
    icon.style_context().add_class("dim-label");

    let title_text = entry.display_title();
    let title = gtk::Label::new(Some(&title_text));
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

    // "Hoje às 14:05 · 1,2 GB · 35 s · Cancelada"
    let mut parts = vec![glib::markup_escape_text(&entry.when()).to_string()];
    if entry.bytes > 0 {
        parts.push(util::format_size(entry.bytes));
    }
    if entry.duration_ms >= 1000 {
        parts.push(oplog::format_duration(entry.duration_ms));
    }
    match entry.status {
        Status::Done => {}
        Status::Cancelled => parts.push(tr!("<b>Cancelada</b>").to_string()),
        Status::Errors => parts.push(trn!("<b>{} erro</b>", "<b>{} erros</b>", entry.errors.len())),
    }
    let detail = gtk::Label::new(None);
    detail.set_markup(&parts.join(" · "));
    detail.set_xalign(0.0);
    detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
    detail.style_context().add_class("dim-label");

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.pack_start(&title, false, false, 0);
    text.pack_start(&detail, false, false, 0);
    let mut tooltip = title_text.clone();
    if !entry.errors.is_empty() {
        tooltip.push_str("\n\n");
        tooltip.push_str(&entry.errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    }
    text.set_tooltip_text(Some(&tooltip));

    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    hbox.set_margin_top(6);
    hbox.set_margin_bottom(6);
    hbox.set_margin_start(12);
    hbox.set_margin_end(6);
    hbox.pack_start(&icon, false, false, 0);
    hbox.pack_start(&text, true, true, 0);

    if !entry.errors.is_empty() {
        let errors = icon_button("dialog-warning-symbolic", tr!("Ver os erros"));
        let (title, list) = (title_text.clone(), entry.errors.clone());
        errors.connect_clicked(move |b| {
            let mut text = list.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
            if list.len() > 20 {
                text.push_str(&tr!("\n… e mais {}.", list.len() - 20));
            }
            util::show_error(util::parent_window(b).as_ref(), &title, &text);
        });
        hbox.pack_start(&errors, false, false, 0);
    }

    if entry.dest.is_some() && !entry.items.is_empty() {
        let show = icon_button("folder-open-symbolic", tr!("Mostrar na pasta"));
        show.connect_clicked(move |b| {
            let Some(reveal) = REVEAL.with(|r| r.borrow().clone()) else { return };
            // O primeiro item que ainda existe; se nenhum existir, a pasta.
            let files = entry.files();
            if let Some(file) = files.iter().find(|f| f.query_exists(gio::Cancellable::NONE)) {
                reveal(file);
                return;
            }
            let dest = entry.dest.as_deref().map(gio::File::for_uri);
            match dest.filter(|d| d.query_exists(gio::Cancellable::NONE)) {
                Some(dest) => reveal(&dest),
                None => util::show_error(
                    util::parent_window(b).as_ref(),
                    tr!("Os itens não estão mais lá"),
                    tr!("Eles foram movidos, renomeados ou apagados depois desta operação."),
                ),
            }
        });
        hbox.pack_start(&show, false, false, 0);
    }

    let row = gtk::ListBoxRow::new();
    row.set_activatable(false);
    row.add(&hbox);
    row
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    b.set_tooltip_text(Some(tooltip));
    b.set_relief(gtk::ReliefStyle::None);
    b.set_valign(gtk::Align::Center);
    b
}
