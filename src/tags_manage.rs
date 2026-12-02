//! Janela "Gerenciar etiquetas": criar, renomear, trocar a cor, mudar a
//! ordem e excluir etiquetas. As mudanças valem na hora.
//!
//! - A ordem define os atalhos: as 7 primeiras usam Ctrl+Alt+1…7.
//! - Renomear e excluir também mudam os itens conhecidos (os do índice).
//!   Itens em discos desconectados ficam com o nome antigo e aparecem como
//!   etiqueta "achada em arquivos", que dá para pôr de volta na lista.
//! - Renomear para o nome de outra etiqueta junta as duas.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::tags::{self, Color, Tag};

/// Cor do contorno das etiquetas sem cor.
const OUTLINE: (f64, f64, f64) = (0.55, 0.55, 0.58);
/// Quantas etiquetas têm atalho (Ctrl+Alt+1…7).
const WITH_SHORTCUT: usize = 7;

thread_local! {
    /// A janela, se já estiver aberta (abre uma só).
    static OPEN: RefCell<Option<glib::WeakRef<gtk::Window>>> = const { RefCell::new(None) };
}

fn dot_image(color: Color, size: i32, scale: i32) -> gtk::Image {
    gtk::Image::from_surface(tags::dot_surface(color, size, scale, OUTLINE).as_ref())
}

/// Partes de uma linha que mudam ao renomear.
struct RowParts {
    label: gtk::Label,
    entry: gtk::Entry,
}

struct Manager {
    window: gtk::Window,
    list: gtk::ListBox,
    remove: gtk::Button,
    rename: gtk::Button,
    up: gtk::Button,
    down: gtk::Button,
    rows: RefCell<HashMap<String, RowParts>>,
    /// Nome da etiqueta sendo renomeada.
    editing: RefCell<Option<String>>,
}

/// Abre a janela (ou traz para a frente, se já estiver aberta).
pub fn show(parent: Option<&gtk::Window>) {
    if let Some(window) = OPEN.with(|o| o.borrow().as_ref().and_then(|w| w.upgrade())) {
        window.present();
        return;
    }
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(tr!("Gerenciar etiquetas"));
    window.set_transient_for(parent);
    window.set_type_hint(gdk::WindowTypeHint::Dialog);
    window.set_destroy_with_parent(true);
    window.set_default_size(440, 480);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(12);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);

    let intro = gtk::Label::new(Some(tr!(
        "A ordem define os atalhos: as 7 primeiras usam Ctrl+Alt+1 a 7. \
         Renomear ou excluir uma etiqueta muda também os itens que a têm."
    )));
    intro.style_context().add_class("dim-label");
    intro.set_line_wrap(true);
    intro.set_xalign(0.0);
    intro.set_max_width_chars(50);
    vbox.pack_start(&intro, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_shadow_type(gtk::ShadowType::In);
    scroller.set_vexpand(true);
    scroller.add(&list);
    vbox.pack_start(&scroller, true, true, 0);

    // Barra de botões embaixo da lista.
    let tool = |icon: &str, tip: &str| {
        let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
        b.set_tooltip_text(Some(tip));
        b
    };
    let add = tool("list-add-symbolic", tr!("Nova etiqueta"));
    let remove = tool("list-remove-symbolic", tr!("Excluir etiqueta… (Delete)"));
    let rename = tool("document-edit-symbolic", tr!("Renomear (F2)"));
    let up = tool("go-up-symbolic", tr!("Subir (Alt+↑)"));
    let down = tool("go-down-symbolic", tr!("Descer (Alt+↓)"));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    buttons.style_context().add_class("linked");
    for b in [&add, &remove, &rename, &up, &down] {
        buttons.pack_start(b, false, false, 0);
    }
    let close = gtk::Button::with_label(tr!("Fechar"));
    let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bottom.pack_start(&buttons, false, false, 0);
    bottom.pack_end(&close, false, false, 0);
    vbox.pack_start(&bottom, false, false, 0);
    window.add(&vbox);

    let this = Rc::new(Manager {
        window: window.clone(),
        list: list.clone(),
        remove: remove.clone(),
        rename: rename.clone(),
        up: up.clone(),
        down: down.clone(),
        rows: RefCell::new(HashMap::new()),
        editing: RefCell::new(None),
    });

    let w = Rc::downgrade(&this);
    add.connect_clicked(move |_| {
        if let Some(m) = w.upgrade() {
            m.add_new();
        }
    });
    let w = Rc::downgrade(&this);
    remove.connect_clicked(move |_| {
        if let Some((m, name)) = w.upgrade().and_then(|m| m.selected().map(|n| (m, n))) {
            m.confirm_remove(&name);
        }
    });
    let w = Rc::downgrade(&this);
    rename.connect_clicked(move |_| {
        if let Some((m, name)) = w.upgrade().and_then(|m| m.selected().map(|n| (m, n))) {
            m.start_rename(&name);
        }
    });
    for (button, delta) in [(&up, -1i32), (&down, 1)] {
        let w = Rc::downgrade(&this);
        button.connect_clicked(move |_| {
            if let Some((m, name)) = w.upgrade().and_then(|m| m.selected().map(|n| (m, n))) {
                m.move_by(&name, delta);
            }
        });
    }
    let w = Rc::downgrade(&this);
    list.connect_row_selected(move |_, _| {
        if let Some(m) = w.upgrade() {
            m.update_buttons();
        }
    });
    // Duplo clique (ou Enter) numa etiqueta: renomear.
    let w = Rc::downgrade(&this);
    list.connect_row_activated(move |_, row| {
        if let Some(m) = w.upgrade() {
            let name = row.widget_name().to_string();
            if tags::all().iter().any(|t| t.name == name) {
                m.start_rename(&name);
            }
        }
    });
    let w = Rc::downgrade(&this);
    list.connect_key_press_event(move |_, event| {
        use gdk::keys::constants as key;
        let Some(m) = w.upgrade() else { return glib::Propagation::Proceed };
        if m.editing.borrow().is_some() {
            return glib::Propagation::Proceed;
        }
        let Some(name) = m.selected() else { return glib::Propagation::Proceed };
        let alt = event.state().contains(gdk::ModifierType::MOD1_MASK);
        match event.keyval() {
            key::F2 => m.start_rename(&name),
            key::Delete | key::KP_Delete => m.confirm_remove(&name),
            key::Up if alt => m.move_by(&name, -1),
            key::Down if alt => m.move_by(&name, 1),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    let w = window.clone();
    close.connect_clicked(move |_| w.close());
    window.connect_key_press_event(|w, e| {
        if e.keyval() == gdk::keys::constants::Escape {
            w.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    // A janela guarda o gerenciador enquanto estiver aberta.
    let keep = RefCell::new(Some(this.clone()));
    window.connect_destroy(move |_| {
        keep.borrow_mut().take();
    });

    this.refresh(tags::all().first().map(|t| t.name.clone()).as_deref());
    window.show_all();
    OPEN.with(|o| *o.borrow_mut() = Some(window.downgrade()));
}

impl Manager {
    /// Refaz a lista e seleciona a etiqueta `select`.
    fn refresh(self: &Rc<Self>, select: Option<&str>) {
        for child in self.list.children() {
            self.list.remove(&child);
        }
        self.rows.borrow_mut().clear();
        let counts = tags::index_counts();
        let scale = self.window.scale_factor();

        for (i, tag) in tags::all().iter().enumerate() {
            let row = self.tag_row(i, tag, counts.get(&tag.name).copied().unwrap_or(0), scale);
            self.list.add(&row);
        }

        // Etiquetas achadas nos itens que não estão na lista.
        let unknown = tags::unknown_names();
        if !unknown.is_empty() {
            let header = gtk::Label::new(None);
            header.set_markup(&format!(
                "<small><b>{}</b></small>",
                glib::markup_escape_text(tr!("Achadas em arquivos, fora da lista"))
            ));
            header.style_context().add_class("dim-label");
            header.set_xalign(0.0);
            header.set_margin_top(10);
            header.set_margin_bottom(4);
            header.set_margin_start(8);
            let row = gtk::ListBoxRow::new();
            row.set_selectable(false);
            row.set_activatable(false);
            row.add(&header);
            self.list.add(&row);
            for name in unknown {
                let row = self.unknown_row(&name, counts.get(&name).copied().unwrap_or(0), scale);
                self.list.add(&row);
            }
        }
        self.list.show_all();
        // Os campos de renomear só aparecem ao renomear.
        for parts in self.rows.borrow().values() {
            parts.entry.hide();
        }

        let wanted = select.and_then(|name| {
            self.list.children().into_iter().find(|r| r.widget_name() == name)
        });
        if let Some(row) = wanted.and_then(|r| r.downcast::<gtk::ListBoxRow>().ok()) {
            self.list.select_row(Some(&row));
            row.grab_focus();
        }
        self.update_buttons();
    }

    fn tag_row(self: &Rc<Self>, index: usize, tag: &Tag, count: usize, scale: i32) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&tag.name);
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hbox.set_margin_top(3);
        hbox.set_margin_bottom(3);
        hbox.set_margin_start(4);
        hbox.set_margin_end(8);

        // Bolinha: clicar escolhe a cor.
        let color_button = gtk::MenuButton::new();
        color_button.set_relief(gtk::ReliefStyle::None);
        color_button.set_image(Some(&dot_image(tag.color, 16, scale)));
        color_button.set_tooltip_text(Some(tr!("Mudar a cor")));
        color_button.set_popover(Some(&self.color_popover(&color_button, &tag.name, tag.color, scale)));
        hbox.pack_start(&color_button, false, false, 0);

        let label = gtk::Label::new(Some(&tag.name));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        hbox.pack_start(&label, true, true, 0);
        let entry = gtk::Entry::new();
        entry.set_text(&tag.name);
        hbox.pack_start(&entry, true, true, 0);
        self.connect_entry(&entry, &tag.name);

        let count_label = gtk::Label::new(None);
        if count > 0 {
            count_label.set_text(&trn!("{} item", "{} itens", count));
        }
        count_label.style_context().add_class("dim-label");
        hbox.pack_start(&count_label, false, false, 0);

        // Atalho: as 7 primeiras.
        let shortcut = gtk::Label::new(None);
        if index < WITH_SHORTCUT {
            let (key, mods) = gtk::accelerator_parse(&format!("<Control><Alt>{}", index + 1));
            shortcut.set_text(&gtk::accelerator_get_label(key, mods).unwrap_or_default());
        }
        shortcut.style_context().add_class("dim-label");
        shortcut.set_width_chars(10);
        shortcut.set_xalign(1.0);
        hbox.pack_start(&shortcut, false, false, 0);

        row.add(&hbox);
        self.rows.borrow_mut().insert(tag.name.clone(), RowParts { label, entry });
        row
    }

    /// Linha de uma etiqueta que os itens têm mas não está na lista.
    fn unknown_row(self: &Rc<Self>, name: &str, count: usize, scale: i32) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hbox.set_margin_top(3);
        hbox.set_margin_bottom(3);
        hbox.set_margin_start(12);
        hbox.set_margin_end(8);
        hbox.pack_start(&dot_image(Color::None, 16, scale), false, false, 0);
        let label = gtk::Label::new(Some(name));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        hbox.pack_start(&label, true, true, 0);
        let count_label = gtk::Label::new(Some(&trn!("{} item", "{} itens", count)));
        count_label.style_context().add_class("dim-label");
        hbox.pack_start(&count_label, false, false, 0);
        let adopt = gtk::Button::with_label(tr!("Pôr na lista"));
        let w = Rc::downgrade(self);
        let name = name.to_string();
        adopt.connect_clicked(move |_| {
            let Some(m) = w.upgrade() else { return };
            tags::add_defs(&[Tag { name: name.clone(), color: tags::next_color(&[]) }]);
            m.refresh(Some(&name));
        });
        hbox.pack_start(&adopt, false, false, 0);
        row.add(&hbox);
        row
    }

    fn color_popover(self: &Rc<Self>, button: &gtk::MenuButton, name: &str, current: Color, scale: i32) -> gtk::Popover {
        let popover = gtk::Popover::new(Some(button));
        let grid = gtk::Grid::new();
        grid.set_column_spacing(2);
        grid.set_row_spacing(2);
        grid.set_margin_top(6);
        grid.set_margin_bottom(6);
        grid.set_margin_start(6);
        grid.set_margin_end(6);
        for (i, color) in Color::ALL.into_iter().enumerate() {
            let b = gtk::Button::new();
            b.set_image(Some(&dot_image(color, 20, scale)));
            b.set_relief(if color == current { gtk::ReliefStyle::Normal } else { gtk::ReliefStyle::None });
            b.set_tooltip_text(Some(color.label()));
            let w = Rc::downgrade(self);
            let name = name.to_string();
            let popover_ref = popover.downgrade();
            b.connect_clicked(move |_| {
                if let Some(p) = popover_ref.upgrade() {
                    p.popdown();
                }
                let Some(m) = w.upgrade() else { return };
                let mut defs = tags::all();
                if let Some(tag) = defs.iter_mut().find(|t| t.name == name) {
                    tag.color = color;
                }
                tags::set_defs(defs);
                m.refresh(Some(&name));
            });
            grid.attach(&b, (i % 5) as i32, (i / 5) as i32, 1, 1);
        }
        grid.show_all();
        popover.add(&grid);
        popover
    }

    fn selected(&self) -> Option<String> {
        let name = self.list.selected_row()?.widget_name().to_string();
        tags::all().iter().any(|t| t.name == name).then_some(name)
    }

    fn update_buttons(&self) {
        let defs = tags::all();
        let index = self.selected().and_then(|n| defs.iter().position(|t| t.name == n));
        self.remove.set_sensitive(index.is_some());
        self.rename.set_sensitive(index.is_some());
        self.up.set_sensitive(index.is_some_and(|i| i > 0));
        self.down.set_sensitive(index.is_some_and(|i| i + 1 < defs.len()));
    }

    fn add_new(self: &Rc<Self>) {
        let mut defs = tags::all();
        // "Nova etiqueta", "Nova etiqueta 2"…
        let base = tr!("Nova etiqueta");
        let name = (1..)
            .map(|n| if n == 1 { base.to_string() } else { format!("{base} {n}") })
            .find(|n| tags::find_similar(n).is_none())
            .unwrap_or_else(|| base.to_string());
        defs.push(Tag { name: name.clone(), color: tags::next_color(&[]) });
        tags::set_defs(defs);
        self.refresh(Some(&name));
        self.start_rename(&name);
    }

    fn move_by(self: &Rc<Self>, name: &str, delta: i32) {
        let mut defs = tags::all();
        let Some(i) = defs.iter().position(|t| t.name == name) else { return };
        let j = i as i32 + delta;
        if j < 0 || j as usize >= defs.len() {
            return;
        }
        defs.swap(i, j as usize);
        tags::set_defs(defs);
        self.refresh(Some(name));
    }

    // --------------------------------------------------------------
    // Renomear
    // --------------------------------------------------------------

    fn start_rename(&self, name: &str) {
        let rows = self.rows.borrow();
        let Some(parts) = rows.get(name) else { return };
        *self.editing.borrow_mut() = Some(name.to_string());
        parts.label.hide();
        parts.entry.set_text(name);
        parts.entry.show();
        parts.entry.grab_focus();
        parts.entry.select_region(0, -1);
    }

    fn connect_entry(self: &Rc<Self>, entry: &gtk::Entry, name: &str) {
        let w = Rc::downgrade(self);
        let old = name.to_string();
        entry.connect_activate(move |entry| {
            if let Some(m) = w.upgrade() {
                m.finish_rename(&old, Some(entry.text().to_string()));
            }
        });
        let w = Rc::downgrade(self);
        let old = name.to_string();
        entry.connect_key_press_event(move |_, event| {
            if event.keyval() == gdk::keys::constants::Escape {
                if let Some(m) = w.upgrade() {
                    m.finish_rename(&old, None);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        // Clicar fora também confirma (como renomear um arquivo).
        let w = Rc::downgrade(self);
        let old = name.to_string();
        entry.connect_focus_out_event(move |entry, _| {
            if let Some(m) = w.upgrade() {
                let text = entry.text().to_string();
                let old = old.clone();
                glib::idle_add_local_once(move || m.finish_rename(&old, Some(text)));
            }
            glib::Propagation::Proceed
        });
    }

    /// Termina de renomear: `None` cancela.
    fn finish_rename(self: &Rc<Self>, old: &str, text: Option<String>) {
        // Só uma vez (Enter seguido da perda do foco chegaria duas vezes).
        if self.editing.borrow().as_deref() != Some(old) {
            return;
        }
        *self.editing.borrow_mut() = None;
        let new = text.map(|t| tags::clean_name(&t)).unwrap_or_default();
        if new.is_empty() || new == old {
            self.refresh(Some(old));
            return;
        }
        let defs = tags::all();
        let other = defs
            .iter()
            .find(|t| t.name != old && t.name.to_lowercase() == new.to_lowercase())
            .cloned();
        match other {
            Some(existing) => self.confirm_merge(old, &existing.name),
            None => {
                let mut defs = defs;
                if let Some(tag) = defs.iter_mut().find(|t| t.name == old) {
                    tag.name = new.clone();
                }
                tags::set_defs(defs);
                let errors = tags::rename_everywhere(old, &new);
                self.refresh(Some(&new));
                tags::report_errors(Some(&self.window), &errors);
            }
        }
    }

    /// Renomear para o nome de outra etiqueta: junta as duas.
    fn confirm_merge(self: &Rc<Self>, old: &str, existing: &str) {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            &tr!("Juntar “{}” com “{}”?", old, existing),
        );
        dialog.set_secondary_text(Some(&tr!(
            "Já existe uma etiqueta “{}”. A etiqueta “{}” sai da lista, e os itens que a têm ficam com “{}”.",
            existing,
            old,
            existing
        )));
        dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
        dialog.add_button(tr!("Juntar"), gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        let w = Rc::downgrade(self);
        let (old, existing) = (old.to_string(), existing.to_string());
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            let Some(m) = w.upgrade() else { return };
            if response != gtk::ResponseType::Accept {
                m.refresh(Some(&old));
                return;
            }
            let mut defs = tags::all();
            defs.retain(|t| t.name != old);
            tags::set_defs(defs);
            let errors = tags::rename_everywhere(&old, &existing);
            m.refresh(Some(&existing));
            tags::report_errors(Some(&m.window), &errors);
        });
        dialog.show();
    }

    // --------------------------------------------------------------
    // Excluir
    // --------------------------------------------------------------

    fn confirm_remove(self: &Rc<Self>, name: &str) {
        let count = tags::index_counts().get(name).copied().unwrap_or(0);
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            &tr!("Excluir a etiqueta “{}”?", name),
        );
        let detail = if count > 0 {
            trn!(
                "Ela será tirada de {} item conhecido. Não dá para desfazer.",
                "Ela será tirada de {} itens conhecidos. Não dá para desfazer.",
                count
            )
        } else {
            tr!("Nenhum item conhecido tem esta etiqueta.").to_string()
        };
        dialog.set_secondary_text(Some(&detail));
        dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
        let delete = dialog.add_button(tr!("Excluir"), gtk::ResponseType::Accept);
        delete.style_context().add_class("destructive-action");
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let w = Rc::downgrade(self);
        let name = name.to_string();
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            if response != gtk::ResponseType::Accept {
                return;
            }
            let Some(m) = w.upgrade() else { return };
            let mut defs = tags::all();
            let index = defs.iter().position(|t| t.name == name).unwrap_or(0);
            defs.retain(|t| t.name != name);
            // Seleciona a vizinha, para dar para excluir várias seguidas.
            let next = defs.get(index.min(defs.len().saturating_sub(1))).map(|t| t.name.clone());
            tags::set_defs(defs);
            let errors = tags::remove_everywhere(&name);
            m.refresh(next.as_deref());
            tags::report_errors(Some(&m.window), &errors);
        });
        dialog.show();
    }
}
