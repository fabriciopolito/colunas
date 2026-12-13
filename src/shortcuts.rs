//! Janela "Atalhos de teclado" (Ajuda → Atalhos de teclado, Ctrl+?):
//! mostra os atalhos e deixa mudá-los.
//!
//! Clicar numa linha (ou Enter) espera as teclas novas: Esc cancela e
//! Backspace deixa a ação sem atalho. Uma tecla recusada (inválida, já usada
//! por outra ação ou pelo sistema) mostra o motivo e a janela continua
//! esperando. Cada linha mudada tem um botão para voltar ao padrão dela; o
//! botão "Restaurar padrões" volta todas.
//!
//! Os atalhos vêm de `keymap` (a fonte única); as linhas fixas (terminal,
//! etiquetas 1 a 7) só aparecem.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::keymap::{self, Entry, Group};
use crate::system_keys::{self, SystemKey};

thread_local! {
    /// A janela, se já estiver aberta (abre uma só).
    static OPEN: RefCell<Option<glib::WeakRef<gtk::Window>>> = const { RefCell::new(None) };
}

/// Uma linha que pode mudar.
struct Row {
    entry: &'static Entry,
    row: gtk::ListBoxRow,
    keys: gtk::ShortcutLabel,
    prompt: gtk::Label,
    warn: gtk::Image,
    reset: gtk::Button,
}

/// Uma linha qualquer, para a busca: (linha, texto para buscar).
struct Searchable {
    row: gtk::ListBoxRow,
    text: RefCell<String>,
}

struct Editor {
    window: gtk::Window,
    rows: Vec<Row>,
    /// Cada grupo: a caixa, a lista e as linhas (para a busca esconder
    /// grupos vazios).
    groups: Vec<(gtk::Box, gtk::ListBox, Vec<Rc<Searchable>>)>,
    search: gtk::SearchEntry,
    message: gtk::InfoBar,
    message_label: gtk::Label,
    restore_all: gtk::Button,
    /// Linha (índice em `rows`) esperando as teclas novas.
    capturing: Cell<Option<usize>>,
    /// Teclas que o sistema usa (lidas ao abrir a janela).
    system: Vec<SystemKey>,
}

pub fn show(parent: &gtk::Window) {
    if let Some(window) = OPEN.with(|o| o.borrow().as_ref().and_then(|w| w.upgrade())) {
        window.present();
        return;
    }
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(tr!("Atalhos de teclado"));
    window.set_transient_for(Some(parent));
    window.set_modal(true);
    window.set_type_hint(gdk::WindowTypeHint::Dialog);
    // No meio da tela (e não sobre a janela do Colunas).
    window.set_position(gtk::WindowPosition::Center);
    window.set_default_size(620, 640);

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    outer.set_margin_start(12);
    outer.set_margin_end(12);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some(tr!("Buscar atalho")));
    search.set_hexpand(true);
    top.pack_start(&search, true, true, 0);
    let restore_all = gtk::Button::with_label(tr!("Restaurar padrões"));
    restore_all.set_tooltip_text(Some(tr!("Volta todos os atalhos aos originais do Colunas")));
    top.pack_end(&restore_all, false, false, 0);
    outer.pack_start(&top, false, false, 0);

    let hint = gtk::Label::new(Some(tr!(
        "Clique num atalho para trocá-lo e pressione as teclas novas. Esc cancela; Backspace deixa a ação sem atalho."
    )));
    hint.set_xalign(0.0);
    hint.set_line_wrap(true);
    hint.style_context().add_class("dim-label");
    outer.pack_start(&hint, false, false, 0);

    let message = gtk::InfoBar::new();
    let message_label = gtk::Label::new(None);
    message_label.set_xalign(0.0);
    message_label.set_line_wrap(true);
    message.content_area().add(&message_label);
    message.set_show_close_button(true);
    message.connect_response(|bar, _| bar.hide());
    message.set_no_show_all(true);
    message_label.show();
    outer.pack_start(&message, false, false, 0);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_end(6);
    let mut rows = Vec::new();
    let mut groups = Vec::new();
    for group in Group::ALL {
        let group_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let title = gtk::Label::new(None);
        title.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(group.title())));
        title.set_xalign(0.0);
        title.set_margin_top(10);
        group_box.pack_start(&title, false, false, 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        let frame = gtk::Frame::new(None);
        frame.add(&list);
        group_box.pack_start(&frame, false, false, 0);

        let mut searchable = Vec::new();
        let add_editable = |rows: &mut Vec<Row>, searchable: &mut Vec<Rc<Searchable>>| {
            for e in keymap::entries().iter().filter(|e| e.group == group) {
                let row = editable_row(e);
                list.add(&row.row);
                searchable.push(Rc::new(Searchable { row: row.row.clone(), text: RefCell::new(String::new()) }));
                rows.push(row);
            }
        };
        let add_fixed = |searchable: &mut Vec<Rc<Searchable>>| {
            for (g, label, accel) in keymap::FIXED_ROWS {
                if *g != group {
                    continue;
                }
                let title = crate::i18n::tr(label);
                let row = fixed_row(title, accel);
                list.add(&row);
                let text = format!("{} {}", title, accel_text(accel)).to_lowercase();
                searchable.push(Rc::new(Searchable { row, text: RefCell::new(text) }));
            }
        };
        // Mesma ordem da janela antiga: em Etiquetas, as fixas vêm antes.
        if group == Group::Tags {
            add_fixed(&mut searchable);
            add_editable(&mut rows, &mut searchable);
        } else {
            add_editable(&mut rows, &mut searchable);
            add_fixed(&mut searchable);
        }
        content.pack_start(&group_box, false, false, 0);
        groups.push((group_box, list, searchable));
    }
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.add(&content);
    outer.pack_start(&scrolled, true, true, 0);

    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let close = gtk::Button::with_label(tr!("Fechar"));
    bottom.pack_end(&close, false, false, 0);
    outer.pack_start(&bottom, false, false, 0);
    window.add(&outer);

    let editor = Rc::new(Editor {
        window: window.clone(),
        rows,
        groups,
        search: search.clone(),
        message,
        message_label,
        restore_all: restore_all.clone(),
        capturing: Cell::new(None),
        system: system_keys::load(),
    });
    editor.connect();
    editor.refresh();

    let w = window.clone();
    close.connect_clicked(move |_| w.close());
    // A janela guarda o editor enquanto estiver aberta.
    let keep = RefCell::new(Some(editor.clone()));
    window.connect_destroy(move |_| {
        keep.borrow_mut().take();
    });
    window.show_all();
    OPEN.with(|o| *o.borrow_mut() = Some(window.downgrade()));
}

/// Texto de um atalho do GTK como o usuário lê (várias teclas, separadas).
fn accel_text(accels: &str) -> String {
    accels
        .split_whitespace()
        .map(|a| match a.split_once("...") {
            // Faixa ("<Control><Alt>1...7").
            Some((first, last)) => format!("{}…{last}", keymap::accel_label(first)),
            None => keymap::accel_label(a),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn row_box() -> gtk::Box {
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hbox.set_margin_top(6);
    hbox.set_margin_bottom(6);
    hbox.set_margin_start(10);
    hbox.set_margin_end(8);
    hbox
}

fn title_label(title: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label
}

fn editable_row(e: &'static Entry) -> Row {
    let hbox = row_box();
    hbox.pack_start(&title_label(e.title()), true, true, 0);
    let warn = gtk::Image::from_icon_name(Some("dialog-warning-symbolic"), gtk::IconSize::Menu);
    warn.set_no_show_all(true);
    hbox.pack_start(&warn, false, false, 0);
    let keys = gtk::ShortcutLabel::new("");
    keys.set_disabled_text(tr!("Sem atalho"));
    hbox.pack_start(&keys, false, false, 0);
    let prompt = gtk::Label::new(Some(tr!("Pressione as teclas novas…")));
    prompt.style_context().add_class("dim-label");
    prompt.set_no_show_all(true);
    hbox.pack_start(&prompt, false, false, 0);
    let reset = gtk::Button::from_icon_name(Some("edit-undo-symbolic"), gtk::IconSize::Menu);
    reset.set_relief(gtk::ReliefStyle::None);
    reset.set_focus_on_click(false);
    reset.set_valign(gtk::Align::Center);
    reset.set_no_show_all(true);
    hbox.pack_start(&reset, false, false, 0);
    let row = gtk::ListBoxRow::new();
    row.add(&hbox);
    row.set_tooltip_text(Some(tr!("Clique para trocar o atalho")));
    Row { entry: e, row, keys, prompt, warn, reset }
}

fn fixed_row(title: &str, accel: &str) -> gtk::ListBoxRow {
    let hbox = row_box();
    hbox.pack_start(&title_label(title), true, true, 0);
    let fixed = gtk::Label::new(Some(tr!("fixo")));
    fixed.style_context().add_class("dim-label");
    hbox.pack_start(&fixed, false, false, 0);
    hbox.pack_start(&gtk::ShortcutLabel::new(accel), false, false, 0);
    let row = gtk::ListBoxRow::new();
    row.add(&hbox);
    row.set_activatable(false);
    row.set_tooltip_text(Some(tr!("Este atalho é fixo e não pode ser mudado.")));
    row
}

impl Editor {
    fn connect(self: &Rc<Self>) {
        for (_, list, _) in &self.groups {
            let weak = Rc::downgrade(self);
            list.connect_row_activated(move |_, activated| {
                let Some(this) = weak.upgrade() else { return };
                if let Some(index) = this.rows.iter().position(|r| &r.row == activated) {
                    this.toggle_capture(index);
                }
            });
        }
        for (index, row) in self.rows.iter().enumerate() {
            let weak = Rc::downgrade(self);
            row.reset.connect_clicked(move |_| {
                let Some(this) = weak.upgrade() else { return };
                this.stop_capture();
                let e = this.rows[index].entry;
                match keymap::reset(e) {
                    Ok(()) => this.hide_message(),
                    Err(why) => this.show_message(&why, gtk::MessageType::Error),
                }
            });
        }
        // As teclas passam primeiro por aqui (antes da busca e da lista).
        let weak = Rc::downgrade(self);
        self.window.connect_key_press_event(move |window, event| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            if let Some(index) = this.capturing.get() {
                this.capture_key(index, event);
                return glib::Propagation::Stop;
            }
            if event.keyval() == gdk::keys::constants::Escape {
                window.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        // Saiu da janela (Alt+Tab, clique fora): desiste da troca.
        let weak = Rc::downgrade(self);
        self.window.connect_focus_out_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.stop_capture();
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.search.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.filter();
            }
        });

        let weak = Rc::downgrade(self);
        self.restore_all.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.confirm_restore_all();
            }
        });

        // Atalho mudado (aqui ou em outro lugar): refaz as linhas.
        let weak = Rc::downgrade(self);
        keymap::watch(move || match weak.upgrade() {
            Some(this) => {
                this.refresh();
                true
            }
            None => false,
        });
    }

    /// Mostra as teclas de cada linha como estão agora.
    fn refresh(&self) {
        for (i, row) in self.rows.iter().enumerate() {
            let e = row.entry;
            let keys = keymap::keys(e);
            row.keys.set_accelerator(&keys.join(" "));
            let custom = keymap::is_custom(e);
            row.reset.set_visible(custom);
            if custom {
                let default = accel_text(&e.default_keys().join(" "));
                row.reset.set_tooltip_text(Some(&tr!("Voltar ao padrão ({})", default)));
            }
            // Tecla atual que o sistema também usa (um padrão antigo, ou o
            // sistema mudou depois): avisa sem mexer.
            let taken = keys.iter().filter_map(|k| keymap::parse(k)).find_map(|k| {
                system_keys::find(&self.system, k).map(|what| (keymap::key_label(k.0, k.1), what.to_string()))
            });
            row.warn.set_visible(taken.is_some());
            if let Some((label, what)) = taken {
                row.warn.set_tooltip_text(Some(&tr!(
                    "{} também é usado pelo sistema ({}) e pode não chegar ao Colunas.",
                    label,
                    what
                )));
            }
            let capturing = self.capturing.get() == Some(i);
            row.keys.set_visible(!capturing);
            row.prompt.set_visible(capturing);
        }
        for (_, _, searchable) in &self.groups {
            for s in searchable {
                if let Some(row) = self.rows.iter().find(|r| r.row == s.row) {
                    let keys = accel_text(&keymap::keys(row.entry).join(" "));
                    *s.text.borrow_mut() = format!("{} {}", row.entry.title(), keys).to_lowercase();
                }
            }
        }
        self.restore_all.set_sensitive(keymap::any_custom());
        self.filter();
    }

    fn filter(&self) {
        let query = self.search.text().to_lowercase();
        let query = query.trim();
        for (group_box, _, searchable) in &self.groups {
            let mut any = false;
            for s in searchable {
                let show = query.is_empty() || s.text.borrow().contains(query);
                s.row.set_visible(show);
                any |= show;
            }
            group_box.set_visible(any);
        }
    }

    fn toggle_capture(&self, index: usize) {
        if self.capturing.get() == Some(index) {
            self.stop_capture();
            return;
        }
        self.capturing.set(Some(index));
        self.hide_message();
        self.refresh();
        self.rows[index].row.grab_focus();
    }

    fn stop_capture(&self) {
        if self.capturing.replace(None).is_some() {
            self.refresh();
        }
    }

    fn capture_key(&self, index: usize, event: &gdk::EventKey) {
        use gdk::keys::constants as key;
        let e = self.rows[index].entry;
        let plain = keymap::norm_mods(event.state()).is_empty();
        if plain && event.keyval() == key::Escape {
            self.stop_capture();
            self.hide_message();
            return;
        }
        if plain && event.keyval() == key::BackSpace {
            self.capturing.set(None);
            keymap::set(e, Vec::new());
            self.show_message(&tr!("“{}” ficou sem atalho.", e.title()), gtk::MessageType::Info);
            return;
        }
        // Modificadora sozinha: continua esperando a tecla.
        let Some((keyval, mods)) = keymap::accel_from_event(event) else { return };
        match keymap::validate(e, keyval, mods, Some(event), &self.system) {
            Ok(accel) => {
                self.capturing.set(None);
                self.hide_message();
                keymap::set(e, vec![accel]);
            }
            // Continua esperando outra tecla.
            Err(why) => self.show_message(&why, gtk::MessageType::Error),
        }
    }

    fn show_message(&self, text: &str, kind: gtk::MessageType) {
        self.message_label.set_text(text);
        self.message.set_message_type(kind);
        self.message.show();
    }

    fn hide_message(&self) {
        self.message.hide();
    }

    fn confirm_restore_all(self: &Rc<Self>) {
        self.stop_capture();
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            tr!("Restaurar todos os atalhos?"),
        );
        dialog.set_secondary_text(Some(tr!("Os atalhos que você mudou voltam a ser os originais do Colunas.")));
        dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
        dialog.add_button(tr!("Restaurar padrões"), gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let weak = Rc::downgrade(self);
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response != gtk::ResponseType::Accept {
                return;
            }
            if let Some(this) = weak.upgrade() {
                keymap::reset_all();
                this.show_message(tr!("Os atalhos voltaram ao padrão."), gtk::MessageType::Info);
            }
        });
        dialog.show();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_das_teclas() {
        assert_eq!(accel_text(""), "");
        assert!(accel_text("<Control>t <Control>F1").contains(" / "));
        assert!(accel_text("<Control><Alt>1...7").ends_with("…7"));
    }
}
