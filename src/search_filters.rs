//! Barra de filtros da busca, no alto da aba:
//!
//! 🔍 Em “Documentos” e subpastas  [Tipo ▾] [Tamanho ▾] [Modificado ▾] [.*]   [Limpar] [✕]
//!
//! Cada filtro é um botão que mostra o valor escolhido ("Tamanho: maior
//! que 10 MB", em negrito quando ligado) e abre um menu com as opções.
//! Aparece ao entrar na busca (Ctrl+F ou clique no campo Buscar) e some ao
//! sair dela (Esc, ✕ ou ao abrir uma pasta), voltando os filtros ao padrão.
//!
//! Com algum filtro ligado, a busca funciona mesmo sem digitar nada: por
//! exemplo, todos os vídeos maiores que 1 GB.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::search::{Criteria, DateFilter, SizeCmp, SizeFilter, SizeUnit, TypeFilter};

/// Um botão-filtro: rótulo + seta, que abre um menu.
struct Chip {
    button: gtk::MenuButton,
    label: gtk::Label,
    /// Nome do filtro ("Tipo"), mostrado quando nada está escolhido.
    name: &'static str,
}

impl Chip {
    fn new(name: &'static str, content: &gtk::Box) -> Chip {
        let label = gtk::Label::new(Some(name));
        let arrow = gtk::Image::from_icon_name(Some("pan-down-symbolic"), gtk::IconSize::Menu);
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        inner.pack_start(&label, false, false, 0);
        inner.pack_start(&arrow, false, false, 0);
        let button = gtk::MenuButton::new();
        button.add(&inner);
        button.set_valign(gtk::Align::Center);
        content.set_margin_start(10);
        content.set_margin_end(10);
        content.set_margin_top(10);
        content.set_margin_bottom(10);
        content.show_all();
        let popover = gtk::Popover::new(Some(&button));
        popover.add(content);
        button.set_popover(Some(&popover));
        Chip { button, label, name }
    }

    /// `value`: o que está escolhido, ou `None` (filtro desligado).
    fn set_value(&self, value: Option<&str>) {
        match value {
            Some(v) => self
                .label
                .set_markup(&format!("<b>{}: {}</b>", self.name, glib::markup_escape_text(v))),
            None => self.label.set_text(self.name),
        }
    }
}

/// Título dentro de um menu ("Tamanho do arquivo").
fn heading(text: &str) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(text)));
    l.set_xalign(0.0);
    l.set_margin_bottom(4);
    l
}

/// Grupo de opções exclusivas (botões redondos), na vertical.
fn radios(labels: &[&str], into: &gtk::Box) -> Vec<gtk::RadioButton> {
    let mut out: Vec<gtk::RadioButton> = Vec::new();
    for label in labels {
        let r = match out.first() {
            Some(first) => gtk::RadioButton::with_label_from_widget(first, label),
            None => gtk::RadioButton::with_label(label),
        };
        into.pack_start(&r, false, false, 0);
        out.push(r);
    }
    out
}

fn selected(group: &[gtk::RadioButton]) -> usize {
    group.iter().position(|r| r.is_active()).unwrap_or(0)
}

pub struct FilterBar {
    pub widget: gtk::Revealer,
    scope: gtk::Label,
    kind_chip: Chip,
    kind: Vec<gtk::RadioButton>,
    size_chip: Chip,
    size_cmp: Vec<gtk::RadioButton>,
    size_amount: gtk::SpinButton,
    size_unit: gtk::ComboBoxText,
    size_row: gtk::Box,
    date_chip: Chip,
    /// Os presets e, por último, "Entre datas".
    date: Vec<gtk::RadioButton>,
    range_box: gtk::Box,
    from: gtk::Calendar,
    to: gtk::Calendar,
    regex: gtk::ToggleButton,
    clear: gtk::Button,
    /// Mudando por código (ao limpar): não avisa.
    quiet: Cell<bool>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
}

impl FilterBar {
    pub fn new() -> Rc<Self> {
        // Tipo
        let kind_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        kind_box.pack_start(&heading(tr!("Tipo")), false, false, 0);
        let kind_labels: Vec<&str> = TypeFilter::ALL.iter().map(|t| crate::i18n::tr(t.1)).collect();
        let kind = radios(&kind_labels, &kind_box);
        let kind_chip = Chip::new(tr!("Tipo"), &kind_box);

        // Tamanho
        let size_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        size_box.pack_start(&heading(tr!("Tamanho do arquivo")), false, false, 0);
        let size_cmp = radios(&[tr!("Qualquer tamanho"), tr!("Maior que"), tr!("Menor que")], &size_box);
        let size_amount = gtk::SpinButton::with_range(0.0, 999_999.0, 1.0);
        size_amount.set_digits(1);
        size_amount.set_value(10.0);
        size_amount.set_width_chars(7);
        size_amount.set_activates_default(false);
        let size_unit = gtk::ComboBoxText::new();
        for (i, (_, label)) in SizeUnit::ALL.iter().enumerate() {
            size_unit.append(Some(&i.to_string()), crate::i18n::tr(label));
        }
        size_unit.set_active(Some(1)); // MB
        let size_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        size_row.set_margin_top(6);
        size_row.set_margin_start(24);
        size_row.pack_start(&size_amount, false, false, 0);
        size_row.pack_start(&size_unit, false, false, 0);
        size_box.pack_start(&size_row, false, false, 0);
        let note = gtk::Label::new(Some(tr!("Vale só para arquivos: as pastas ficam de fora.")));
        note.style_context().add_class("dim-label");
        note.set_xalign(0.0);
        note.set_margin_top(8);
        size_box.pack_start(&note, false, false, 0);
        let size_chip = Chip::new(tr!("Tamanho"), &size_box);

        // Modificado
        let date_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        date_box.pack_start(&heading(tr!("Data de modificação")), false, false, 0);
        let mut date_labels: Vec<&str> = DateFilter::PRESETS.iter().map(|p| crate::i18n::tr(p.1)).collect();
        date_labels.push(tr!("Entre datas"));
        let date = radios(&date_labels, &date_box);
        let from = gtk::Calendar::new();
        let to = gtk::Calendar::new();
        if let Ok(month_ago) = glib::DateTime::now_local().and_then(|t| t.add_days(-30)) {
            from.select_month(month_ago.month() as u32 - 1, month_ago.year() as u32);
            from.select_day(month_ago.day_of_month() as u32);
        }
        let calendar = |title: &str, cal: &gtk::Calendar| {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let l = gtk::Label::new(Some(title));
            l.style_context().add_class("dim-label");
            l.set_xalign(0.0);
            b.pack_start(&l, false, false, 0);
            b.pack_start(cal, false, false, 0);
            b
        };
        let range_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        range_box.set_margin_top(6);
        range_box.set_margin_start(24);
        range_box.pack_start(&calendar(tr!("De"), &from), false, false, 0);
        range_box.pack_start(&calendar(tr!("Até (inclusive)"), &to), false, false, 0);
        date_box.pack_start(&range_box, false, false, 0);
        let date_chip = Chip::new(tr!("Modificado"), &date_box);

        // Nome como expressão regular
        let regex = gtk::ToggleButton::with_label(".*");
        regex.set_valign(gtk::Align::Center);
        regex.set_tooltip_text(Some(tr!(
            "Nome como expressão regular (regex)\n\n\
             Ex.: ^IMG_\\d+\\.jpe?g$ acha IMG_4821.jpg e IMG_7.jpeg\n\
             relat(ó|o)rio acha “relatório” e “relatorio”\n\
             Maiúsculas e minúsculas não fazem diferença."
        )));

        // Onde está buscando, à esquerda.
        let icon = gtk::Image::from_icon_name(Some("edit-find-symbolic"), gtk::IconSize::Menu);
        icon.style_context().add_class("dim-label");
        let scope = gtk::Label::new(None);
        scope.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        scope.set_max_width_chars(36);
        scope.style_context().add_class("dim-label");

        let clear = gtk::Button::with_label(tr!("Limpar"));
        clear.set_relief(gtk::ReliefStyle::None);
        clear.set_valign(gtk::Align::Center);
        clear.set_tooltip_text(Some(tr!("Volta todos os filtros ao padrão")));
        clear.set_no_show_all(true);
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_valign(gtk::Align::Center);
        close.set_tooltip_text(Some(tr!("Fechar a busca (Esc)")));
        close.set_action_name(Some("win.close-search"));

        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chips.pack_start(&kind_chip.button, false, false, 0);
        chips.pack_start(&size_chip.button, false, false, 0);
        chips.pack_start(&date_chip.button, false, false, 0);
        chips.pack_start(&regex, false, false, 0);

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_start(10);
        row.set_margin_end(6);
        row.set_margin_top(5);
        row.set_margin_bottom(5);
        row.pack_start(&icon, false, false, 0);
        row.pack_start(&scope, false, false, 0);
        row.pack_start(&chips, false, false, 6);
        row.pack_end(&close, false, false, 0);
        row.pack_end(&clear, false, false, 0);

        let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.pack_start(&row, false, false, 0);
        inner.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        revealer.set_transition_duration(150);
        revealer.add(&inner);
        inner.show_all();

        let bar = Rc::new(FilterBar {
            widget: revealer,
            scope,
            kind_chip,
            kind,
            size_chip,
            size_cmp,
            size_amount,
            size_unit,
            size_row,
            date_chip,
            date,
            range_box,
            from,
            to,
            regex,
            clear,
            quiet: Cell::new(false),
            changed: RefCell::new(None),
        });
        bar.connect_signals();
        bar.sync();
        bar
    }

    fn connect_signals(self: &Rc<Self>) {
        let notify: Rc<dyn Fn()> = {
            let weak = Rc::downgrade(self);
            Rc::new(move || {
                let Some(bar) = weak.upgrade() else { return };
                bar.sync();
                if bar.quiet.get() {
                    return;
                }
                let cb = bar.changed.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            })
        };
        // Grupos de opções: só a que ficou marcada avisa (senão seriam dois avisos).
        for r in self.kind.iter().chain(&self.size_cmp).chain(&self.date) {
            let n = notify.clone();
            r.connect_toggled(move |r| {
                if r.is_active() {
                    n();
                }
            });
        }
        // Valor, unidade e datas só importam com o filtro ligado.
        let weak = Rc::downgrade(self);
        let when = move |check: fn(&FilterBar) -> bool| {
            let weak = weak.clone();
            let n = notify.clone();
            move || {
                if weak.upgrade().is_some_and(|b| check(&b)) {
                    n();
                }
            }
        };
        let sized = |b: &FilterBar| selected(&b.size_cmp) != 0;
        let ranged = |b: &FilterBar| selected(&b.date) == DateFilter::PRESETS.len();
        let f = when(sized);
        self.size_amount.connect_value_changed(move |_| f());
        let f = when(sized);
        self.size_unit.connect_changed(move |_| f());
        let f = when(ranged);
        self.from.connect_day_selected(move |_| f());
        let f = when(ranged);
        self.to.connect_day_selected(move |_| f());
        let f = when(|_| true);
        self.regex.connect_toggled(move |_| f());

        let weak = Rc::downgrade(self);
        self.clear.connect_clicked(move |_| {
            if let Some(bar) = weak.upgrade() {
                bar.reset();
                let cb = bar.changed.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        });
    }

    /// Atualiza os rótulos dos botões e o que aparece em cada menu.
    fn sync(&self) {
        let c = self.criteria("");
        self.kind_chip.set_value((c.kind != TypeFilter::Any).then(|| c.kind.label()));
        let size = c.size.map(|s| s.describe());
        self.size_chip.set_value(size.as_deref());
        let date = match c.modified {
            DateFilter::Any => None,
            DateFilter::Range(a, b) => Some(tr!(
                "{} a {}",
                crate::i18n::format_range_start(a.0, a.1, a.2),
                crate::i18n::format_day(b.0, b.1, b.2)
            )),
            other => DateFilter::PRESETS.iter().find(|p| p.0 == other).map(|p| crate::i18n::lower_in_sentence(crate::i18n::tr(p.1))),
        };
        self.date_chip.set_value(date.as_deref());

        self.size_row.set_sensitive(selected(&self.size_cmp) != 0);
        let range = selected(&self.date) == DateFilter::PRESETS.len();
        self.range_box.set_sensitive(range);
        self.clear.set_visible(c.has_filters() || self.regex.is_active());
    }

    /// Chamado quando algum filtro muda.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.changed.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_visible(&self, visible: bool) {
        self.widget.set_reveal_child(visible);
    }

    /// Onde a busca acontece ("Documentos").
    pub fn set_scope(&self, folder: &str) {
        self.scope.set_text(&tr!("Em “{}” e subpastas", folder));
    }

    /// Volta tudo ao padrão (sem avisar).
    pub fn reset(&self) {
        self.quiet.set(true);
        self.kind[0].set_active(true);
        self.size_cmp[0].set_active(true);
        self.date[0].set_active(true);
        self.regex.set_active(false);
        self.quiet.set(false);
        self.sync();
    }

    /// Os critérios atuais, com `name` digitado no campo Buscar.
    pub fn criteria(&self, name: &str) -> Criteria {
        let kind = TypeFilter::ALL.get(selected(&self.kind)).map(|t| t.0).unwrap_or_default();
        let size = match selected(&self.size_cmp) {
            0 => None,
            i => Some(SizeFilter {
                cmp: if i == 1 { SizeCmp::Greater } else { SizeCmp::Less },
                amount: self.size_amount.value(),
                unit: self
                    .size_unit
                    .active()
                    .and_then(|i| SizeUnit::ALL.get(i as usize))
                    .map(|u| u.0)
                    .unwrap_or(SizeUnit::Mb),
            }),
        };
        let i = selected(&self.date);
        let modified = if i == DateFilter::PRESETS.len() {
            DateFilter::Range(calendar_date(&self.from), calendar_date(&self.to))
        } else {
            DateFilter::PRESETS.get(i).map(|p| p.0).unwrap_or_default()
        };
        Criteria { name: name.to_string(), regex: self.regex.is_active(), kind, size, modified }
    }
}

/// (ano, mês 1–12, dia)
fn calendar_date(c: &gtk::Calendar) -> (i32, i32, i32) {
    let (y, m, d) = c.date();
    (y as i32, m as i32 + 1, d as i32)
}
