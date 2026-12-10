//! Barra de caminho na parte de baixo da janela:
//! Pasta pessoal › Documentos › Projetos. Cada parte é clicável.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::util;

pub struct PathBar {
    pub widget: gtk::ScrolledWindow,
    hbox: gtk::Box,
    volume_monitor: gio::VolumeMonitor,
    on_click: RefCell<Option<Rc<dyn Fn(gio::File)>>>,
    me: std::rc::Weak<PathBar>,
}

struct Segment {
    file: gio::File,
    label: String,
    icon: gio::Icon,
}

fn themed(name: &str) -> gio::Icon {
    gio::ThemedIcon::new(name).upcast()
}

impl PathBar {
    pub fn new() -> Rc<Self> {
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        hbox.set_margin_start(6);
        hbox.set_margin_end(6);

        let widget = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        // Sem barra de rolagem visível; rola sozinho para mostrar o fim.
        widget.set_policy(gtk::PolicyType::External, gtk::PolicyType::Never);
        widget.set_shadow_type(gtk::ShadowType::None);
        // Duplo clique fora dos botões: campo para digitar o caminho (o mesmo
        // de Ctrl+Shift+G). Os botões barram o duplo clique, então só chega
        // aqui o que foi no espaço vazio ou nas setas.
        let events = gtk::EventBox::new();
        events.set_visible_window(false);
        events.add(&hbox);
        events.connect_button_press_event(|e, event| {
            if event.button() == 1 && event.event_type() == gdk::EventType::DoubleButtonPress {
                util::activate_action(e, "go-to-folder", None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        widget.add(&events);
        widget.hadjustment().connect_changed(|adj| {
            adj.set_value(adj.upper() - adj.page_size());
        });

        Rc::new_cyclic(|me| Self {
            widget,
            hbox,
            volume_monitor: gio::VolumeMonitor::get(),
            on_click: RefCell::new(None),
            me: me.clone(),
        })
    }

    pub fn connect_clicked<F: Fn(gio::File) + 'static>(&self, f: F) {
        *self.on_click.borrow_mut() = Some(Rc::new(f));
    }

    /// Monta a lista de partes do caminho, da base até a pasta atual. A base
    /// é a Pasta pessoal, um disco/pendrive, a Lixeira ou o Sistema de arquivos.
    fn segments(&self, location: &gio::File) -> Vec<Segment> {
        let home = gio::File::for_path(glib::home_dir());
        let mounts: Vec<gio::Mount> = self
            .volume_monitor
            .mounts()
            .into_iter()
            .filter(|m| !m.is_shadowed())
            .collect();

        let mut out = Vec::new();
        let mut current = Some(location.clone());
        while let Some(file) = current {
            if file.equal(&home) {
                out.push(Segment { file, label: tr!("Pasta pessoal").into(), icon: themed("user-home") });
                break;
            }
            if let Some(mount) = mounts.iter().find(|m| m.root().equal(&file)) {
                out.push(Segment { file, label: mount.name().to_string(), icon: mount.icon() });
                break;
            }
            if let Some((label, icon)) = util::special_place(&file.uri()) {
                out.push(Segment { file, label: label.into(), icon: themed(icon) });
                break;
            }
            match file.parent() {
                None => {
                    let label = if file.path().is_some() {
                        tr!("Sistema de arquivos").to_string()
                    } else {
                        file.uri().to_string()
                    };
                    out.push(Segment { file, label, icon: themed("drive-harddisk") });
                    break;
                }
                Some(parent) => {
                    let label = util::friendly_dir_name(&file);
                    out.push(Segment { file, label, icon: themed("folder") });
                    current = Some(parent);
                }
            }
        }
        out.reverse();
        out
    }

    /// Mostra um texto só, sem caminho e sem clique (ex.: "Etiqueta: Fotos",
    /// que não é uma pasta). `set_location` volta ao caminho.
    pub fn set_label(&self, icon: &gtk::Image, text: &str) {
        for child in self.hbox.children() {
            self.hbox.remove(&child);
        }
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        // Mesmo recuo do texto dentro dos botões do caminho.
        content.set_margin_start(8);
        content.set_margin_end(8);
        content.set_margin_top(4);
        content.set_margin_bottom(4);
        content.pack_start(icon, false, false, 0);
        let label = gtk::Label::new(None);
        label.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(text)));
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_max_width_chars(40);
        content.pack_start(&label, false, false, 0);
        self.hbox.pack_start(&content, false, false, 0);
        self.hbox.show_all();
    }

    pub fn set_location(&self, location: &gio::File) {
        for child in self.hbox.children() {
            self.hbox.remove(&child);
        }
        let segments = self.segments(location);
        let last = segments.len().saturating_sub(1);
        for (i, seg) in segments.into_iter().enumerate() {
            if i > 0 {
                let arrow = gtk::Image::from_icon_name(Some("go-next-symbolic"), gtk::IconSize::Menu);
                arrow.set_pixel_size(12);
                arrow.style_context().add_class("dim-label");
                self.hbox.pack_start(&arrow, false, false, 0);
            }

            let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            content.pack_start(&gtk::Image::from_gicon(&seg.icon, gtk::IconSize::Menu), false, false, 0);
            let label = gtk::Label::new(Some(&seg.label));
            label.set_ellipsize(pango::EllipsizeMode::Middle);
            label.set_max_width_chars(28);
            if i == last {
                label.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&seg.label)));
            }
            content.pack_start(&label, false, false, 0);

            let button = gtk::Button::new();
            button.set_relief(gtk::ReliefStyle::None);
            button.set_focus_on_click(false);
            button.set_tooltip_text(seg.file.parse_name().as_str().into());
            button.add(&content);
            let weak = self.me.clone();
            let file = seg.file.clone();
            button.connect_clicked(move |_| {
                let cb = weak.upgrade().and_then(|p| p.on_click.borrow().clone());
                if let Some(cb) = cb {
                    // Navega depois que o clique termina: a navegação recria
                    // os botões, e este ainda está processando o clique.
                    let file = file.clone();
                    glib::idle_add_local_once(move || cb(file));
                }
            });
            // Clique do meio: abre numa aba nova.
            let file = seg.file.clone();
            button.connect_button_press_event(move |b, event| {
                if event.button() == 2 {
                    util::activate_action(b, "open-in-new-tab", Some(&file.uri().to_string().to_variant()));
                    return glib::Propagation::Stop;
                }
                // Duplo clique num caminho não abre o campo de digitar.
                if event.event_type() == gdk::EventType::DoubleButtonPress {
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            self.hbox.pack_start(&button, false, false, 0);
        }
        self.hbox.show_all();
    }
}
