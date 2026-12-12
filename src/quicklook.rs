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

/// Tamanho inicial da janela (texto, e por enquanto imagens, PDF e vídeo).
const DEFAULT_SIZE: (i32, i32) = (760, 560);
/// Tamanho para os demais itens (pastas e arquivos sem prévia própria).
const OTHER_SIZE: (i32, i32) = (460, 560);

/// Fração da área útil do monitor que uma imagem pode ocupar.
const SCREEN_FRACTION: f64 = 0.85;
/// Janela mínima para imagens pequenas (a imagem fica centralizada).
const MIN_IMAGE_WINDOW: (i32, i32) = (320, 240);

/// Encaixe de uma imagem `w`×`h` num monitor com área útil `aw`×`ah`:
/// devolve (tamanho da imagem, tamanho da janela). Reduz mantendo a
/// proporção, nunca amplia. `None` quando os números não fazem sentido
/// (quem chama mantém o comportamento padrão).
fn fit_image(w: i32, h: i32, aw: i32, ah: i32) -> Option<((i32, i32), (i32, i32))> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let max_w = (aw as f64 * SCREEN_FRACTION).floor();
    let max_h = (ah as f64 * SCREEN_FRACTION).floor();
    if max_w < MIN_IMAGE_WINDOW.0 as f64 || max_h < MIN_IMAGE_WINDOW.1 as f64 {
        return None;
    }
    let scale = (max_w / w as f64).min(max_h / h as f64).min(1.0);
    let iw = ((w as f64 * scale).floor() as i32).max(1);
    let ih = ((h as f64 * scale).floor() as i32).max(1);
    let window = (iw.max(MIN_IMAGE_WINDOW.0), ih.max(MIN_IMAGE_WINDOW.1));
    Some(((iw, ih), window))
}

/// A imagem no tamanho dela, centralizada, sobre fundo xadrez (como um
/// gtk::Image, mas com o xadrez atrás só da área da imagem).
fn checkered_image(pixbuf: &Pixbuf) -> gtk::DrawingArea {
    use gtk::gdk::prelude::GdkContextExt;
    let area = gtk::DrawingArea::new();
    area.set_size_request(pixbuf.width(), pixbuf.height());
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    let pixbuf = pixbuf.clone();
    area.connect_draw(move |_, cr| {
        let (w, h) = (pixbuf.width() as f64, pixbuf.height() as f64);
        preview::paint_checkerboard(cr, 0.0, 0.0, w, h);
        cr.set_source_pixbuf(&pixbuf, 0.0, 0.0);
        let _ = cr.paint();
        glib::Propagation::Stop
    });
    area
}

/// Posição (canto superior esquerdo) que centraliza uma janela `size` na área
/// útil `area` = (x, y, largura, altura). Se a janela for maior que a área,
/// fica presa ao canto da área, para a barra de título não sumir da tela.
fn center_in(area: (i32, i32, i32, i32), size: (i32, i32)) -> (i32, i32) {
    let (ax, ay, aw, ah) = area;
    let x = ax + ((aw - size.0) / 2).max(0);
    let y = ay + ((ah - size.1) / 2).max(0);
    (x, y)
}

/// Tipo de prévia: define o conteúdo e o tamanho pedido para a janela.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Image,
    Text,
    Thumbnail,
    Other,
}

fn kind_for(content_type: &str, is_dir: bool, has_path: bool) -> Kind {
    if is_dir {
        Kind::Other
    } else if content_type.starts_with("image/") && has_path {
        Kind::Image
    } else if gio::content_type_is_a(content_type, "text/plain") {
        Kind::Text
    } else if content_type == "application/pdf" || content_type.starts_with("video/") {
        Kind::Thumbnail
    } else {
        Kind::Other
    }
}

pub struct QuickLook {
    window: gtk::Window,
    container: gtk::Box,
    current: RefCell<Option<gio::File>>,
    generation: Cell<u64>,
    /// Tipo da última prévia mostrada (a janela só muda de tamanho quando o tipo muda).
    last_kind: Cell<Option<Kind>>,
    /// Tamanho que o usuário deixou para texto; só na memória, vale até sair do Colunas.
    text_size: Cell<(i32, i32)>,
    me: Weak<QuickLook>,
}

impl QuickLook {
    pub fn new(parent: &gtk::ApplicationWindow) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_transient_for(Some(parent));
        window.set_destroy_with_parent(true);
        window.set_type_hint(gdk::WindowTypeHint::Utility);
        window.set_default_size(DEFAULT_SIZE.0, DEFAULT_SIZE.1);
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
            last_kind: Cell::new(None),
            text_size: Cell::new(DEFAULT_SIZE),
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
        let content_type = util::content_type(&item.info).unwrap_or_default();
        let kind = kind_for(&content_type, item.is_dir(), item.file.path().is_some());
        self.apply_size(kind);
        if !self.window.is_visible() {
            self.window.show_all();
        }

        match kind {
            Kind::Image => self.load_image(item.clone(), generation),
            Kind::Text => self.load_text(item.clone(), generation),
            Kind::Thumbnail => self.load_thumbnail(item.clone(), generation),
            Kind::Other => self.set_content(&preview::build_readonly(&item.file, &item.info)),
        }
    }

    /// Pede o tamanho da janela para o tipo de prévia, só quando o tipo muda:
    /// percorrer itens do mesmo tipo não mexe na janela. Ao sair de um texto,
    /// guarda (na memória) o tamanho que o usuário deixou, para voltar a ele.
    fn apply_size(&self, kind: Kind) {
        let previous = self.last_kind.replace(Some(kind));
        if previous == Some(kind) {
            return;
        }
        if previous == Some(Kind::Text) {
            let (w, h) = self.window.size();
            if w > 0 && h > 0 {
                self.text_size.set((w, h));
            }
        }
        let (w, h) = match kind {
            Kind::Text => self.text_size.get(),
            Kind::Other => OTHER_SIZE,
            // Imagens: o tamanho é pedido depois de carregar (show_fitted),
            // para a janela não mudar duas vezes seguidas.
            Kind::Image | Kind::Thumbnail => return,
        };
        self.window.resize(w, h);
    }

    /// Área útil (sem painéis e dock) do monitor da janela principal:
    /// (x, y, largura, altura).
    fn workarea(&self) -> Option<(i32, i32, i32, i32)> {
        let parent = self.window.transient_for()?;
        let gdk_window = parent.window()?;
        let monitor = gdk_window.display().monitor_at_window(&gdk_window)?;
        let area = monitor.workarea();
        Some((area.x(), area.y(), area.width(), area.height()))
    }

    /// Mostra a imagem com a janela do tamanho dela, reduzida (sem ampliar)
    /// para caber no monitor. Sem a área do monitor, volta ao tamanho padrão.
    /// Com `center`, a janela vai para o meio da área útil (só quando o
    /// encaixe deu certo; no Wayland o pedido é ignorado sem erro).
    /// Com `checkered`, a imagem fica sobre fundo xadrez (SVG transparente).
    fn show_fitted(&self, pb: Pixbuf, center: bool, checkered: bool) {
        let (w, h) = (pb.width(), pb.height());
        let area = self.workarea();
        let fit = area.and_then(|(_, _, aw, ah)| fit_image(w, h, aw, ah));
        if let (true, Some(area), Some((_, window_size))) = (center, area, fit) {
            let (x, y) = center_in(area, window_size);
            self.window.move_(x, y);
        }
        let (image_size, window_size) = match fit {
            Some(fit) => fit,
            None => {
                let scale = (DEFAULT_SIZE.0 as f64 / w.max(1) as f64)
                    .min(DEFAULT_SIZE.1 as f64 / h.max(1) as f64)
                    .min(1.0);
                let image = (((w as f64 * scale) as i32).max(1), ((h as f64 * scale) as i32).max(1));
                (image, DEFAULT_SIZE)
            }
        };
        let pb = if image_size != (w, h) {
            pb.scale_simple(image_size.0, image_size.1, gtk::gdk_pixbuf::InterpType::Bilinear)
                .unwrap_or(pb)
        } else {
            pb
        };
        self.window.resize(window_size.0, window_size.1);
        self.show_pixbuf(&pb, checkered);
    }

    /// Sem prévia da imagem: painel de informações no tamanho padrão.
    fn show_fallback(&self, item: &Selected) {
        self.window.resize(DEFAULT_SIZE.0, DEFAULT_SIZE.1);
        self.set_content(&preview::build_readonly(&item.file, &item.info));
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

    fn show_pixbuf(&self, pixbuf: &Pixbuf, checkered: bool) {
        let image: gtk::Widget = if checkered {
            checkered_image(pixbuf).upcast()
        } else {
            gtk::Image::from_pixbuf(Some(pixbuf)).upcast()
        };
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
        let ct = crate::util::content_type(&item.info).unwrap_or_default();
        if crate::svg_preview::is_svg_type(&ct) {
            // SVG: processo filho seguro; recusado, o painel mostra o código.
            glib::MainContext::default().spawn_local(async move {
                let rendered = crate::svg_preview::render_file(&item.file, MAX_IMAGE, MAX_IMAGE, None).await;
                let Some(this) = weak.upgrade() else { return };
                if !this.still_current(generation) {
                    return;
                }
                match rendered {
                    Ok(r) => this.show_fitted(r.pixbuf, true, true),
                    Err(_) => this.show_fallback(&item),
                }
            });
            return;
        }
        // GIF animado: o primeiro quadro com conteúdo (gif_preview).
        let is_gif = crate::gif_preview::is_gif(&ct);
        glib::MainContext::default().spawn_local(async move {
            let raw = gio::spawn_blocking(move || {
                let (_, w, h) = Pixbuf::file_info(&path)?;
                let poster = if is_gif { crate::gif_preview::animated_poster_at(&path, MAX_IMAGE) } else { None };
                let pb = if let Some(poster) = poster {
                    poster
                } else if w > MAX_IMAGE || h > MAX_IMAGE {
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
                    this.show_fitted(pb, true, false);
                }
                None => this.show_fallback(&item),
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
                Some(pb) => this.show_fitted(pb, false, false),
                None => this.show_fallback(&item),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tipo_da_previa() {
        assert_eq!(kind_for("image/png", false, true), Kind::Image);
        // Imagem sem caminho local (ex.: rede) cai no painel de informações.
        assert_eq!(kind_for("image/png", false, false), Kind::Other);
        assert_eq!(kind_for("text/plain", false, true), Kind::Text);
        assert_eq!(kind_for("text/html", false, true), Kind::Text);
        assert_eq!(kind_for("application/x-shellscript", false, true), Kind::Text);
        assert_eq!(kind_for("application/pdf", false, true), Kind::Thumbnail);
        assert_eq!(kind_for("video/mp4", false, true), Kind::Thumbnail);
        assert_eq!(kind_for("application/zip", false, true), Kind::Other);
        assert_eq!(kind_for("inode/directory", true, true), Kind::Other);
    }

    // Monitor Full HD com painel: área útil 1920×1050 → até 1632×892.
    #[test]
    fn imagem_grande_reduz_mantendo_proporcao() {
        let ((iw, ih), win) = fit_image(4000, 3000, 1920, 1050).unwrap();
        assert!(iw <= 1632 && ih <= 892);
        assert_eq!(ih, 892);
        assert!((iw as f64 / ih as f64 - 4.0 / 3.0).abs() < 0.01);
        assert_eq!(win, (iw, ih));
    }

    #[test]
    fn imagem_retrato_limitada_pela_altura() {
        let ((iw, ih), _) = fit_image(1200, 1600, 1920, 1050).unwrap();
        assert_eq!(ih, 892);
        assert!(iw < ih);
    }

    #[test]
    fn imagem_que_cabe_fica_no_tamanho_real() {
        assert_eq!(fit_image(800, 600, 1920, 1050), Some(((800, 600), (800, 600))));
    }

    #[test]
    fn imagem_pequena_nao_amplia_e_janela_tem_minimo() {
        assert_eq!(fit_image(64, 64, 1920, 1050), Some(((64, 64), (320, 240))));
        // Faixa larga e baixa: só a altura da janela sobe para o mínimo.
        assert_eq!(fit_image(1000, 20, 1920, 1050), Some(((1000, 20), (1000, 240))));
    }

    #[test]
    fn monitor_pequeno_ou_dados_invalidos_mantem_padrao() {
        assert_eq!(fit_image(0, 100, 1920, 1050), None);
        assert_eq!(fit_image(100, -1, 1920, 1050), None);
        assert_eq!(fit_image(800, 600, 0, 0), None);
        assert_eq!(fit_image(800, 600, 300, 200), None);
    }

    #[test]
    fn centro_no_monitor_unico() {
        assert_eq!(center_in((0, 0, 1920, 1050), (800, 600)), (560, 225));
    }

    #[test]
    fn centro_no_segundo_monitor() {
        // Segundo monitor à direita, com painel em cima (área começa em y=30).
        assert_eq!(center_in((1920, 30, 1280, 994), (640, 480)), (2240, 287));
    }

    #[test]
    fn janela_maior_que_a_area_fica_no_canto() {
        assert_eq!(center_in((100, 50, 800, 600), (1000, 700)), (100, 50));
    }

    #[test]
    fn monitor_pequeno_valido() {
        // 1366×728 → até 1161×618.
        let ((iw, ih), _) = fit_image(1600, 1200, 1366, 728).unwrap();
        assert!(iw <= 1161 && ih <= 618);
    }
}
