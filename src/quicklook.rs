//! Pré-visualização rápida ("Quick Look"): a barra de espaço abre uma janela
//! flutuante com a prévia do item selecionado.
//!
//! A janela não "rouba" o teclado: as setas continuam mudando a seleção na
//! janela principal e a prévia acompanha. Espaço ou Esc fecham.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::item_view::Selected;
use crate::preview;
use crate::thumbnails;
use crate::util;

const TEXT_LIMIT: usize = 512 * 1024;
const MAX_IMAGE: i32 = 1600;

pub struct QuickLook {
    window: gtk::Window,
    container: gtk::Box,
    current: RefCell<Option<gio::File>>,
    generation: Cell<u64>,
    me: Weak<QuickLook>,
}

impl QuickLook {
    pub fn new(parent: &gtk::ApplicationWindow) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_transient_for(Some(parent));
        window.set_destroy_with_parent(true);
        window.set_type_hint(gdk::WindowTypeHint::Utility);
        window.set_default_size(760, 560);
        window.set_position(gtk::WindowPosition::CenterOnParent);
        window.set_skip_taskbar_hint(true);
        // O teclado continua na janela principal.
        window.set_accept_focus(false);
        window.set_focus_on_map(false);
        window.set_icon_name(Some("system-file-manager"));

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&container);

        let ql = Rc::new_cyclic(|me| QuickLook {
            window,
            container,
            current: RefCell::new(None),
            generation: Cell::new(0),
            me: me.clone(),
        });
        // Fechar pelo X apenas esconde (para abrir rápido da próxima vez).
        ql.window.connect_delete_event(|w, _| {
            w.hide();
            glib::Propagation::Stop
        });
        ql
    }

    pub fn is_open(&self) -> bool {
        self.window.is_visible()
    }

    pub fn close(&self) {
        self.window.hide();
        *self.current.borrow_mut() = None;
    }

    /// Mostra (ou troca) o item na janela.
    pub fn show_item(&self, item: &Selected) {
        if self
            .current
            .borrow()
            .as_ref()
            .map(|f| f.equal(&item.file))
            .unwrap_or(false)
            && self.is_open()
        {
            return;
        }
        *self.current.borrow_mut() = Some(item.file.clone());
        let generation = self.generation.get() + 1;
        self.generation.set(generation);

        self.window.set_title(item.info.display_name().as_str());
        for child in self.container.children() {
            self.container.remove(&child);
        }
        if !self.window.is_visible() {
            self.window.show_all();
        }

        let content_type = util::content_type(&item.info).unwrap_or_default();
        let is_dir = item.is_dir();
        if !is_dir && content_type.starts_with("image/") && item.file.path().is_some() {
            self.load_image(item.clone(), generation);
        } else if !is_dir && gio::content_type_is_a(&content_type, "text/plain") {
            self.load_text(item.clone(), generation);
        } else if !is_dir
            && (content_type == "application/pdf" || content_type.starts_with("video/"))
        {
            self.load_thumbnail(item.clone(), generation);
        } else {
            self.set_content(&preview::build_readonly(&item.file, &item.info));
        }
    }

    fn set_content(&self, widget: &impl IsA<gtk::Widget>) {
        for child in self.container.children() {
            self.container.remove(&child);
        }
        self.container.pack_start(widget, true, true, 0);
        self.container.show_all();
    }

    fn still_current(&self, generation: u64) -> bool {
        self.generation.get() == generation && self.is_open()
    }

    fn show_loading(&self) {
        let spinner = gtk::Spinner::new();
        spinner.start();
        spinner.set_size_request(32, 32);
        spinner.set_halign(gtk::Align::Center);
        spinner.set_valign(gtk::Align::Center);
        self.set_content(&spinner);
    }

    fn show_pixbuf(&self, pixbuf: &Pixbuf) {
        let image = gtk::Image::from_pixbuf(Some(pixbuf));
        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        scrolled.add(&image);
        self.set_content(&scrolled);
    }

    /// Imagem em tamanho grande, lida numa thread.
    fn load_image(&self, item: Selected, generation: u64) {
        self.show_loading();
        let Some(path) = item.file.path() else { return };
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let raw = gio::spawn_blocking(move || {
                let (_, w, h) = Pixbuf::file_info(&path)?;
                let pb = if w > MAX_IMAGE || h > MAX_IMAGE {
                    Pixbuf::from_file_at_scale(&path, MAX_IMAGE, MAX_IMAGE, true).ok()?
                } else {
                    Pixbuf::from_file(&path).ok()?
                };
                let pb = pb.apply_embedded_orientation().unwrap_or(pb);
                Some((pb.read_pixel_bytes(), pb.has_alpha(), pb.width(), pb.height(), pb.rowstride()))
            })
            .await
            .ok()
            .flatten();
            let Some(this) = weak.upgrade() else { return };
            if !this.still_current(generation) {
                return;
            }
            match raw {
                Some((bytes, alpha, w, h, stride)) => {
                    let pb = Pixbuf::from_bytes(&bytes, gtk::gdk_pixbuf::Colorspace::Rgb, alpha, 8, w, h, stride);
                    // Reduz para caber na janela, mantendo a proporção.
                    let (aw, ah) = (this.window.allocated_width().max(400), this.window.allocated_height().max(300));
                    let scale = (aw as f64 / w as f64).min(ah as f64 / h as f64).min(1.0);
                    let pb = if scale < 1.0 {
                        pb.scale_simple(
                            ((w as f64 * scale) as i32).max(1),
                            ((h as f64 * scale) as i32).max(1),
                            gtk::gdk_pixbuf::InterpType::Bilinear,
                        )
                        .unwrap_or(pb)
                    } else {
                        pb
                    };
                    this.show_pixbuf(&pb);
                }
                None => this.set_content(&preview::build_readonly(&item.file, &item.info)),
            }
        });
    }

    /// Texto e código, com fonte monoespaçada.
    fn load_text(&self, item: Selected, generation: u64) {
        self.show_loading();
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let text = async {
                let stream = item.file.read_future(glib::Priority::DEFAULT).await.ok()?;
                let bytes = stream.read_bytes_future(TEXT_LIMIT, glib::Priority::DEFAULT).await.ok()?;
                let _ = stream.close_future(glib::Priority::DEFAULT).await;
                let data: &[u8] = &bytes;
                let mut text = String::from_utf8_lossy(data).to_string();
                if data.len() >= TEXT_LIMIT {
                    text.push_str(tr!("\n\n… (arquivo grande: mostrando só o começo)"));
                }
                Some(text)
            }
            .await;
            let Some(this) = weak.upgrade() else { return };
            if !this.still_current(generation) {
                return;
            }
            let Some(text) = text else {
                this.set_content(&preview::build_readonly(&item.file, &item.info));
                return;
            };
            let view = gtk::TextView::new();
            view.set_editable(false);
            view.set_cursor_visible(false);
            view.set_monospace(true);
            view.set_wrap_mode(gtk::WrapMode::WordChar);
            view.set_left_margin(12);
            view.set_right_margin(12);
            view.set_top_margin(12);
            view.set_bottom_margin(12);
            if let Some(buffer) = view.buffer() {
                buffer.set_text(&text);
            }
            let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
            scrolled.add(&view);
            this.set_content(&scrolled);
        });
    }

    /// PDF e vídeo: usa a miniatura grande que o sistema já gerou.
    fn load_thumbnail(&self, item: Selected, generation: u64) {
        self.show_loading();
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let pb = thumbnails::preview_pixbuf(item.file.clone(), item.info.clone(), 512).await;
            let Some(this) = weak.upgrade() else { return };
            if !this.still_current(generation) {
                return;
            }
            match pb {
                Some(pb) => this.show_pixbuf(&pb),
                None => this.set_content(&preview::build_readonly(&item.file, &item.info)),
            }
        });
    }
}
