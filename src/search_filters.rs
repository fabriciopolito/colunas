//! Barra de filtros da busca, no alto da aba: tipo, tamanho, data de
//! modificação e "nome como expressão regular". Aparece ao entrar na busca
//! (Ctrl+F ou clique no campo Buscar) e some ao sair dela (Esc ou ao abrir
//! uma pasta), voltando os filtros ao padrão.
//!
//! Com algum filtro ligado, a busca funciona mesmo sem digitar nada: por
//! exemplo, todos os vídeos maiores que 1 GB.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::search::{Criteria, DateFilter, SizeCmp, SizeFilter, SizeUnit, TypeFilter};

pub struct FilterBar {
    pub widget: gtk::Revealer,
    kind: gtk::ComboBoxText,
    size_cmp: gtk::ComboBoxText,
    size_amount: gtk::SpinButton,
    size_unit: gtk::ComboBoxText,
    date: gtk::ComboBoxText,
    range_box: gtk::Box,
    from: DateButton,
    to: DateButton,
    regex: gtk::CheckButton,
    clear: gtk::Button,
    /// Mudando por código (ao limpar): não avisa.
    quiet: Cell<bool>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
}

/// Rótulo antes de um grupo de controles ("Tipo:").
fn caption(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.style_context().add_class("dim-label");
    l
}

impl FilterBar {
    pub fn new() -> Rc<Self> {
        let kind = gtk::ComboBoxText::new();
        for (i, (_, label)) in TypeFilter::ALL.iter().enumerate() {
            kind.append(Some(&i.to_string()), label);
        }
        kind.set_active(Some(0));

        let size_cmp = gtk::ComboBoxText::new();
        size_cmp.append(Some("qualquer"), "Qualquer tamanho");
        size_cmp.append(Some("maior"), "Maior que");
        size_cmp.append(Some("menor"), "Menor que");
        size_cmp.set_active(Some(0));
        let size_amount = gtk::SpinButton::with_range(0.0, 999_999.0, 1.0);
        size_amount.set_digits(1);
        size_amount.set_value(10.0);
        size_amount.set_width_chars(6);
        let size_unit = gtk::ComboBoxText::new();
        for (i, (_, label)) in SizeUnit::ALL.iter().enumerate() {
            size_unit.append(Some(&i.to_string()), label);
        }
        size_unit.set_active(Some(1)); // MB
        size_amount.set_sensitive(false);
        size_unit.set_sensitive(false);
        size_cmp.set_tooltip_text(Some("O tamanho vale só para arquivos (pastas ficam de fora)"));

        let date = gtk::ComboBoxText::new();
        for (i, (_, label)) in DateFilter::PRESETS.iter().enumerate() {
            date.append(Some(&i.to_string()), label);
        }
        date.append(Some("intervalo"), "Entre datas…");
        date.set_active(Some(0));
        let today = glib::DateTime::now_local().ok();
        let month_ago = today.as_ref().and_then(|t| t.add_days(-30).ok());
        let from = DateButton::new(month_ago.as_ref());
        let to = DateButton::new(today.as_ref());
        let range_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        range_box.pack_start(&from.button, false, false, 0);
        range_box.pack_start(&caption("e"), false, false, 0);
        range_box.pack_start(&to.button, false, false, 0);
        range_box.set_no_show_all(true);

        let regex = gtk::CheckButton::with_label("Nome como expressão regular");
        regex.set_tooltip_text(Some(
            "Ex.: ^IMG_\\d+\\.jpe?g$ acha IMG_4821.jpg e IMG_7.jpeg\n\
             relat(ó|o)rio acha “relatório” e “relatorio”\n\
             Maiúsculas e minúsculas não fazem diferença.",
        ));

        let clear = gtk::Button::with_label("Limpar filtros");
        clear.set_relief(gtk::ReliefStyle::None);

        // Grupos que quebram linha se a janela for estreita.
        let flow = gtk::FlowBox::new();
        flow.set_selection_mode(gtk::SelectionMode::None);
        flow.set_homogeneous(false);
        flow.set_column_spacing(14);
        flow.set_row_spacing(4);
        flow.set_max_children_per_line(10);
        let group = |widgets: &[&gtk::Widget]| {
            let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            for w in widgets {
                b.pack_start(*w, false, false, 0);
            }
            flow.add(&b);
        };
        group(&[caption("Tipo:").upcast_ref(), kind.upcast_ref()]);
        group(&[caption("Tamanho:").upcast_ref(), size_cmp.upcast_ref(), size_amount.upcast_ref(), size_unit.upcast_ref()]);
        group(&[caption("Modificado:").upcast_ref(), date.upcast_ref(), range_box.upcast_ref()]);
        group(&[regex.upcast_ref()]);
        group(&[clear.upcast_ref()]);
        for child in flow.children() {
            // Sem destaque ao passar o mouse (não são itens selecionáveis).
            if let Ok(c) = child.downcast::<gtk::FlowBoxChild>() {
                c.set_can_focus(false);
            }
        }

        let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
        flow.set_margin_start(8);
        flow.set_margin_end(8);
        flow.set_margin_top(4);
        flow.set_margin_bottom(4);
        inner.pack_start(&flow, false, false, 0);
        inner.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        revealer.set_transition_duration(150);
        revealer.add(&inner);
        inner.show_all();

        let bar = Rc::new(FilterBar {
            widget: revealer,
            kind,
            size_cmp,
            size_amount,
            size_unit,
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
        bar
    }

    fn connect_signals(self: &Rc<Self>) {
        let notify = {
            let weak = Rc::downgrade(self);
            move || {
                let Some(bar) = weak.upgrade() else { return };
                bar.sync_sensitivity();
                if bar.quiet.get() {
                    return;
                }
                let cb = bar.changed.borrow().clone();
                if let Some(cb) = cb {
                    cb();
                }
            }
        };
        for combo in [&self.kind, &self.size_cmp, &self.size_unit, &self.date] {
            let n = notify.clone();
            combo.connect_changed(move |_| n());
        }
        let n = notify.clone();
        self.size_amount.connect_value_changed(move |_| n());
        let n = notify.clone();
        self.regex.connect_toggled(move |_| n());
        let n = notify.clone();
        self.from.connect_changed(n);
        let n = notify;
        self.to.connect_changed(n);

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

    fn sync_sensitivity(&self) {
        let sized = self.size_cmp.active() != Some(0);
        self.size_amount.set_sensitive(sized);
        self.size_unit.set_sensitive(sized);
        let range = self.date.active_id().as_deref() == Some("intervalo");
        if range != self.range_box.is_visible() {
            self.range_box.set_visible(range);
            if range {
                self.range_box.show_all();
            }
        }
        self.clear.set_sensitive(self.criteria("").has_filters() || self.regex.is_active());
    }

    /// Chamado quando algum filtro muda.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.changed.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_visible(&self, visible: bool) {
        self.widget.set_reveal_child(visible);
    }

    /// Volta tudo ao padrão (sem avisar).
    pub fn reset(&self) {
        self.quiet.set(true);
        self.kind.set_active(Some(0));
        self.size_cmp.set_active(Some(0));
        self.date.set_active(Some(0));
        self.regex.set_active(false);
        self.quiet.set(false);
        self.sync_sensitivity();
    }

    /// Os critérios atuais, com `name` digitado no campo Buscar.
    pub fn criteria(&self, name: &str) -> Criteria {
        let kind = self
            .kind
            .active()
            .and_then(|i| TypeFilter::ALL.get(i as usize))
            .map(|t| t.0)
            .unwrap_or_default();
        let size = match self.size_cmp.active() {
            Some(1) | Some(2) => Some(SizeFilter {
                cmp: if self.size_cmp.active() == Some(1) { SizeCmp::Greater } else { SizeCmp::Less },
                amount: self.size_amount.value(),
                unit: self
                    .size_unit
                    .active()
                    .and_then(|i| SizeUnit::ALL.get(i as usize))
                    .map(|u| u.0)
                    .unwrap_or(SizeUnit::Mb),
            }),
            _ => None,
        };
        let modified = match self.date.active_id().as_deref() {
            Some("intervalo") => DateFilter::Range(self.from.date(), self.to.date()),
            Some(id) => id
                .parse::<usize>()
                .ok()
                .and_then(|i| DateFilter::PRESETS.get(i))
                .map(|p| p.0)
                .unwrap_or_default(),
            None => DateFilter::Any,
        };
        Criteria { name: name.to_string(), regex: self.regex.is_active(), kind, size, modified }
    }
}

/// Botão com uma data ("01/11/2026") que abre um calendário.
struct DateButton {
    button: gtk::MenuButton,
    calendar: gtk::Calendar,
}

impl DateButton {
    fn new(initial: Option<&glib::DateTime>) -> Self {
        let calendar = gtk::Calendar::new();
        if let Some(dt) = initial {
            calendar.select_month(dt.month() as u32 - 1, dt.year() as u32);
            calendar.select_day(dt.day_of_month() as u32);
        }
        calendar.set_margin_start(6);
        calendar.set_margin_end(6);
        calendar.set_margin_top(6);
        calendar.set_margin_bottom(6);
        calendar.show();
        let popover = gtk::Popover::new(gtk::Widget::NONE);
        popover.add(&calendar);
        let button = gtk::MenuButton::new();
        button.set_popover(Some(&popover));
        let this = DateButton { button, calendar };
        this.update_label();
        let (b, c) = (this.button.clone(), this.calendar.clone());
        this.calendar.connect_day_selected(move |_| b.set_label(&label_for(&c)));
        // Clique duplo num dia: escolhe e fecha.
        let p = popover.clone();
        this.calendar.connect_day_selected_double_click(move |_| p.popdown());
        this
    }

    fn update_label(&self) {
        self.button.set_label(&label_for(&self.calendar));
    }

    /// (ano, mês 1–12, dia)
    fn date(&self) -> (i32, i32, i32) {
        let (y, m, d) = self.calendar.date();
        (y as i32, m as i32 + 1, d as i32)
    }

    fn connect_changed(&self, f: impl Fn() + 'static) {
        self.calendar.connect_day_selected(move |_| f());
    }
}

fn label_for(calendar: &gtk::Calendar) -> String {
    let (y, m, d) = calendar.date();
    format!("{d:02}/{:02}/{y}", m + 1)
}
