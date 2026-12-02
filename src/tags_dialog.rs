//! Janela "Etiquetas…" (todas as etiquetas, com caixas de marcar, e um
//! campo para buscar ou criar uma etiqueta nova) e as etiquetas de um item
//! como "chips" removíveis, usadas no painel de pré-visualização e em
//! Propriedades.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::item_view::Selected;
use crate::tags::{self, Color, Tag};
use crate::util;

/// Cor do contorno das etiquetas sem cor.
const OUTLINE: (f64, f64, f64) = (0.55, 0.55, 0.58);
/// Nome da linha "Criar etiqueta …" (as outras linhas usam o nome da etiqueta).
const CREATE_ROW: &str = "\u{1}criar";

/// Escala da tela (HiDPI), para as bolinhas saírem nítidas.
fn screen_scale() -> i32 {
    gtk::gdk::Display::default()
        .and_then(|d| d.primary_monitor())
        .map(|m| m.scale_factor())
        .unwrap_or(1)
}

fn dot_image(color: Color, size: i32) -> gtk::Image {
    let surface = tags::dot_surface(color, size, screen_scale(), OUTLINE);
    gtk::Image::from_surface(surface.as_ref())
}

/// Etiquetas de um item, lidas do disco (a listagem pode estar atrasada).
fn current_tags(item: &Selected) -> Vec<String> {
    item.file
        .path()
        .and_then(|p| tags::read(&p).ok())
        .unwrap_or_else(|| tags::of_info(&item.info))
}

/// Monta um `Selected` para um item avulso (chips, Propriedades).
fn selected_for(file: &gio::File) -> Selected {
    let info = file
        .query_info(tags::GIO_ATTR, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .unwrap_or_else(|_| gio::FileInfo::new());
    Selected { file: file.clone(), info }
}

// ----------------------------------------------------------------------
// Janela "Etiquetas…"
// ----------------------------------------------------------------------

/// Situação de uma etiqueta nos itens: todos têm, alguns têm, nenhum tem.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    All,
    Some,
    None,
}

struct TagsDialog {
    dialog: gtk::Dialog,
    entry: gtk::Entry,
    list: gtk::ListBox,
    create_label: gtk::Label,
    items: Vec<Selected>,
    /// "Gerenciar…": só com nada pendente (abrir fecha esta janela).
    manage: gtk::Button,
    /// Etiquetas mostradas: as da lista do usuário, as desconhecidas achadas
    /// nos itens e as criadas aqui.
    shown: RefCell<Vec<Tag>>,
    /// Criadas nesta janela (entram na lista do usuário ao aplicar).
    created: RefCell<Vec<Tag>>,
    original: HashMap<String, State>,
    state: RefCell<HashMap<String, State>>,
    checks: RefCell<HashMap<String, gtk::CheckButton>>,
    /// Evita tratar como clique a mudança feita por código na caixa de marcar.
    updating: Cell<bool>,
}

/// Abre a janela "Etiquetas…" para os itens. As mudanças só valem ao
/// clicar em "Aplicar" (e se desfazem juntas com Ctrl+Z).
pub fn show(parent: Option<&gtk::Window>, items: Vec<Selected>) {
    if items.is_empty() {
        return;
    }
    let per_item: Vec<Vec<String>> = items.iter().map(current_tags).collect();

    // Lista do usuário + etiquetas desconhecidas que os itens têm.
    let mut shown = tags::all();
    for name in per_item.iter().flatten() {
        if !shown.iter().any(|t| &t.name == name) {
            shown.push(Tag { name: name.clone(), color: Color::None });
        }
    }
    let original: HashMap<String, State> = shown
        .iter()
        .map(|t| {
            let count = per_item.iter().filter(|tags| tags.contains(&t.name)).count();
            let state = match count {
                0 => State::None,
                c if c == items.len() => State::All,
                _ => State::Some,
            };
            (t.name.clone(), state)
        })
        .collect();

    let dialog = gtk::Dialog::new();
    dialog.set_title(tr!("Etiquetas"));
    dialog.set_transient_for(parent);
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_default_size(340, 460);
    // "Gerenciar…" fica à esquerda (resposta Help = botão secundário).
    let manage = gtk::Button::with_label(tr!("Gerenciar…"));
    manage.set_tooltip_text(Some(tr!("Renomear, trocar a cor, mudar a ordem ou excluir etiquetas")));
    dialog.add_action_widget(&manage, gtk::ResponseType::Help);
    dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    dialog.add_button(tr!("Aplicar"), gtk::ResponseType::Apply);
    dialog.set_default_response(gtk::ResponseType::Apply);

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_margin_bottom(6);

    let heading = gtk::Label::new(None);
    let heading_text = match items.as_slice() {
        [one] => tr!("Etiquetas de “{}”", util::file_name(&one.file)),
        _ => trn!("Etiquetas de {} item", "Etiquetas de {} itens", items.len()),
    };
    heading.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&heading_text)));
    heading.set_xalign(0.0);
    heading.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    content.pack_start(&heading, false, false, 0);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some(tr!("Buscar ou criar etiqueta…")));
    entry.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some("edit-find-symbolic"));
    content.pack_start(&entry, false, false, 0);

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.set_activate_on_single_click(true);
    let placeholder = gtk::Label::new(Some(tr!("Digite o nome de uma etiqueta nova e aperte Enter.")));
    placeholder.style_context().add_class("dim-label");
    placeholder.set_line_wrap(true);
    placeholder.set_justify(gtk::Justification::Center);
    placeholder.set_margin_top(18);
    placeholder.set_margin_bottom(18);
    placeholder.show();
    list.set_placeholder(Some(&placeholder));
    let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_shadow_type(gtk::ShadowType::In);
    scroller.set_vexpand(true);
    scroller.add(&list);
    content.pack_start(&scroller, true, true, 0);

    let hint = gtk::Label::new(Some(tr!(
        "Enter cria a etiqueta digitada, ou marca a única que aparecer."
    )));
    hint.style_context().add_class("dim-label");
    hint.set_line_wrap(true);
    hint.set_xalign(0.0);
    content.pack_start(&hint, false, false, 0);

    // Primeira linha: "Criar etiqueta “…”" (só aparece com texto novo).
    let create_label = gtk::Label::new(None);
    create_label.set_xalign(0.0);
    let create_row = gtk::ListBoxRow::new();
    create_row.set_widget_name(CREATE_ROW);
    let create_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    create_box.set_margin_top(6);
    create_box.set_margin_bottom(6);
    create_box.set_margin_start(8);
    create_box.set_margin_end(8);
    create_box.pack_start(&gtk::Image::from_icon_name(Some("list-add-symbolic"), gtk::IconSize::Menu), false, false, 0);
    create_box.pack_start(&create_label, true, true, 0);
    create_row.add(&create_box);
    list.add(&create_row);

    let this = Rc::new(TagsDialog {
        dialog: dialog.clone(),
        entry: entry.clone(),
        list: list.clone(),
        create_label,
        items,
        manage,
        shown: RefCell::new(Vec::new()),
        created: RefCell::new(Vec::new()),
        state: RefCell::new(original.clone()),
        original,
        checks: RefCell::new(HashMap::new()),
        updating: Cell::new(false),
    });
    for tag in &shown {
        this.add_row(tag);
    }
    *this.shown.borrow_mut() = shown;

    // Filtro: o texto digitado esconde as etiquetas que não combinam.
    let weak = Rc::downgrade(&this);
    list.set_filter_func(Some(Box::new(move |row| {
        let Some(this) = weak.upgrade() else { return true };
        let query = util::fold_for_search(this.entry.text().trim());
        let name = row.widget_name();
        if name == CREATE_ROW {
            return this.creatable_name().is_some();
        }
        query.is_empty() || util::fold_for_search(&name).contains(&query)
    })));

    let weak = Rc::downgrade(&this);
    entry.connect_changed(move |_| {
        if let Some(this) = weak.upgrade() {
            if let Some(name) = this.creatable_name() {
                this.create_label.set_text(&tr!("Criar etiqueta “{}”", name));
            }
            this.list.invalidate_filter();
        }
    });
    let weak = Rc::downgrade(&this);
    entry.connect_activate(move |_| {
        if let Some(this) = weak.upgrade() {
            this.on_enter();
        }
    });
    let weak = Rc::downgrade(&this);
    list.connect_row_activated(move |_, row| {
        let Some(this) = weak.upgrade() else { return };
        let name = row.widget_name().to_string();
        if name == CREATE_ROW {
            this.create_from_entry();
        } else if let Some(check) = this.checks.borrow().get(&name).cloned() {
            check.set_active(!check.is_active());
        }
    });
    let keep = this.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Apply {
            keep.apply();
        }
        let parent = dialog.transient_for();
        dialog.close();
        if response == gtk::ResponseType::Help {
            crate::tags_manage::show(parent.as_ref());
        }
    });

    dialog.show_all();
    entry.grab_focus();
}

impl TagsDialog {
    fn add_row(self: &Rc<Self>, tag: &Tag) {
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&tag.name);
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hbox.set_margin_top(4);
        hbox.set_margin_bottom(4);
        hbox.set_margin_start(8);
        hbox.set_margin_end(8);
        let check = gtk::CheckButton::new();
        check.set_can_focus(false);
        self.show_state(&check, self.state.borrow().get(&tag.name).copied().unwrap_or(State::None));
        let weak = Rc::downgrade(self);
        let name = tag.name.clone();
        check.connect_toggled(move |check| {
            let Some(this) = weak.upgrade() else { return };
            if this.updating.get() {
                return;
            }
            // Alguns → todos → nenhum → todos…
            let next = match this.state.borrow().get(&name).copied().unwrap_or(State::None) {
                State::All => State::None,
                State::Some | State::None => State::All,
            };
            this.state.borrow_mut().insert(name.clone(), next);
            this.show_state(check, next);
        });
        hbox.pack_start(&check, false, false, 0);
        hbox.pack_start(&dot_image(tag.color, 16), false, false, 0);
        let label = gtk::Label::new(Some(&tag.name));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        hbox.pack_start(&label, true, true, 0);
        row.add(&hbox);
        row.show_all();
        self.list.add(&row);
        self.checks.borrow_mut().insert(tag.name.clone(), check);
    }

    fn show_state(&self, check: &gtk::CheckButton, state: State) {
        self.updating.set(true);
        check.set_inconsistent(state == State::Some);
        check.set_active(state == State::All);
        self.updating.set(false);
        self.update_manage();
    }

    /// "Gerenciar…" fecha esta janela: só com nada para aplicar.
    fn update_manage(&self) {
        let pending = !self.created.borrow().is_empty()
            || self.state.borrow().iter().any(|(n, s)| self.original.get(n) != Some(s));
        self.manage.set_sensitive(!pending);
        self.manage.set_tooltip_text(Some(if pending {
            tr!("Aplique ou cancele as mudanças antes de gerenciar as etiquetas")
        } else {
            tr!("Renomear, trocar a cor, mudar a ordem ou excluir etiquetas")
        }));
    }

    /// Nome digitado, se ele ainda não for uma etiqueta (sem diferenciar
    /// maiúsculas).
    fn creatable_name(&self) -> Option<String> {
        let name = tags::clean_name(&self.entry.text());
        if name.is_empty() {
            return None;
        }
        let lower = name.to_lowercase();
        let exists = self.shown.borrow().iter().any(|t| t.name.to_lowercase() == lower);
        (!exists).then_some(name)
    }

    fn set_state(&self, name: &str, state: State) {
        self.state.borrow_mut().insert(name.to_string(), state);
        if let Some(check) = self.checks.borrow().get(name) {
            self.show_state(check, state);
        }
    }

    fn create_from_entry(self: &Rc<Self>) {
        let Some(name) = self.creatable_name() else { return };
        // Na lista do usuário com outra grafia? Usa a que já existe.
        let tag = match tags::find_similar(&name) {
            Some(existing) => existing,
            None => {
                let tag = Tag { name, color: tags::next_color(&self.created.borrow()) };
                self.created.borrow_mut().push(tag.clone());
                tag
            }
        };
        self.shown.borrow_mut().push(tag.clone());
        self.state.borrow_mut().insert(tag.name.clone(), State::All);
        self.add_row(&tag);
        self.entry.set_text("");
    }

    /// Enter no campo: campo vazio aplica; texto novo cria a etiqueta; se só
    /// uma etiqueta aparece (ou o texto é o nome de uma), liga/desliga ela.
    fn on_enter(self: &Rc<Self>) {
        let text = self.entry.text().trim().to_string();
        if text.is_empty() {
            self.dialog.response(gtk::ResponseType::Apply);
            return;
        }
        if self.creatable_name().is_some() {
            self.create_from_entry();
            return;
        }
        let lower = text.to_lowercase();
        let query = util::fold_for_search(&text);
        let shown = self.shown.borrow().clone();
        let exact = shown.iter().find(|t| t.name.to_lowercase() == lower);
        let matches: Vec<&Tag> = shown
            .iter()
            .filter(|t| util::fold_for_search(&t.name).contains(&query))
            .collect();
        let target = exact.or(if matches.len() == 1 { Some(matches[0]) } else { None });
        if let Some(tag) = target {
            let next = match self.state.borrow().get(&tag.name).copied().unwrap_or(State::None) {
                State::All => State::None,
                _ => State::All,
            };
            self.set_state(&tag.name, next);
            self.entry.set_text("");
        }
    }

    fn apply(&self) {
        let state = self.state.borrow();
        let changed = |name: &String, wanted: State| {
            state.get(name) == Some(&wanted) && self.original.get(name) != Some(&wanted)
        };
        let add: Vec<String> = state.keys().filter(|n| changed(n, State::All)).cloned().collect();
        let remove: Vec<String> = state.keys().filter(|n| changed(n, State::None)).cloned().collect();
        // Etiquetas criadas aqui entram na lista só se ficaram marcadas.
        let created: Vec<Tag> =
            self.created.borrow().iter().filter(|t| add.contains(&t.name)).cloned().collect();
        tags::add_defs(&created);
        if add.is_empty() && remove.is_empty() {
            return;
        }
        // Ordem da lista do usuário ao acrescentar.
        let order: Vec<String> = tags::all().into_iter().map(|t| t.name).collect();
        let mut add = add;
        add.sort_by_key(|n| order.iter().position(|o| o == n).unwrap_or(usize::MAX));
        let parent: Option<gtk::Window> = self.dialog.transient_for();
        tags::change_all(parent.as_ref(), &self.items, |tags| {
            tags.retain(|t| !remove.contains(t));
            for name in &add {
                if !tags.contains(name) {
                    tags.push(name.clone());
                }
            }
        });
    }
}

/// Abre "Etiquetas…" para os itens, explicando se o local não aceita.
pub fn edit(parent: Option<&gtk::Window>, items: Vec<Selected>) {
    if tags::check_or_explain(parent, &items) {
        show(parent, items);
    }
}

// ----------------------------------------------------------------------
// Linha "Etiquetas" nas informações
// ----------------------------------------------------------------------

/// O item ganha a linha "Etiquetas" nas informações? Sim se o local aceita
/// etiquetas ou se ele já tem alguma. (Servidores e outros locais fora do
/// disco não: ler o atributo por uma montagem de rede seria lento.)
pub fn wants_row(file: &gio::File) -> bool {
    if !file.is_native() {
        return false;
    }
    tags::why_not_file(file).is_none()
        || file.path().and_then(|p| tags::read(&p).ok()).is_some_and(|t| !t.is_empty())
}

/// Texto das etiquetas: bolinha colorida + nome, em texto corrido
/// ("● Urgente   ● Azul"), quebrando linha como as outras informações.
fn tags_markup(names: &[String]) -> String {
    if names.is_empty() {
        return "—".to_string();
    }
    tags::ordered(names)
        .into_iter()
        .map(|(name, color)| {
            let dot = match color.rgb() {
                Some((r, g, b)) => format!(
                    "<span foreground=\"#{:02x}{:02x}{:02x}\">●</span>",
                    (r * 255.0).round() as u8,
                    (g * 255.0).round() as u8,
                    (b * 255.0).round() as u8
                ),
                None => "<span foreground=\"#8c8c94\">○</span>".to_string(),
            };
            // Espaço que não quebra entre a bolinha e o nome.
            format!("{dot}\u{a0}{}", glib::markup_escape_text(&name))
        })
        .collect::<Vec<_>>()
        .join("   ")
}

/// Preenche a linha "Etiquetas" de uma grade de informações: `value` é o
/// rótulo da coluna de valores, na linha `row`; o link "Editar…" (ou
/// "Adicionar…") vai na linha de baixo, fora da coluna de nomes, para não
/// entrar no texto do botão de copiar informações. Acompanha as mudanças
/// feitas pelo Colunas.
pub fn attach_row(grid: &gtk::Grid, row: i32, value: &gtk::Label, file: &gio::File) {
    let editable = tags::why_not_file(file).is_none();
    let link = gtk::Label::new(None);
    link.set_xalign(0.0);
    if editable {
        let file = file.clone();
        link.connect_activate_link(move |label, _| {
            let parent = label.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
            edit(parent.as_ref(), vec![selected_for(&file)]);
            glib::Propagation::Stop
        });
        grid.attach(&link, 1, row + 1, 1, 1);
        link.show();
    }

    let update = {
        let (value, link) = (value.clone(), link.clone());
        move |names: &[String]| {
            value.set_markup(&tags_markup(names));
            let text = if names.is_empty() { tr!("Adicionar…") } else { tr!("Editar…") };
            link.set_markup(&format!("<a href=\"etiquetas\">{}</a>", glib::markup_escape_text(text)));
        }
    };
    update(&file.path().and_then(|p| tags::read(&p).ok()).unwrap_or_default());

    let weak = value.downgrade();
    let file = file.clone();
    tags::connect_changed(move |changed, names| {
        if weak.upgrade().is_none() {
            return false;
        }
        if changed.equal(&file) {
            update(names);
        }
        true
    });
}
