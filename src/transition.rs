//! Efeito de deslizar ao trocar de pasta (Ícones, Lista e Galeria) e no
//! Voltar/Avançar: entrando numa pasta, o conteúdo novo vem
//! da direita empurrando o antigo; voltando, vem da esquerda.
//!
//! Como funciona: tiramos uma "foto" do conteúdo atual e a deixamos por
//! cima enquanto a pasta nova carrega (assim nada pisca vazio). Quando a
//! nova está pronta, tiramos outra foto e animamos as duas lado a lado.
//! Respeita a opção "Ativar animações" do sistema.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::cairo;
use gtk::prelude::*;
use gtk::glib;

const DURATION_US: f64 = 250_000.0;
/// Se a pasta nova demorar demais para carregar, segue sem esperar.
const MAX_WAIT_MS: u64 = 800;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    /// Entrando numa pasta: o novo conteúdo vem da direita.
    Forward,
    /// Voltando: o novo conteúdo vem da esquerda.
    Back,
}

pub struct Slide {
    /// Camada por cima do conteúdo, onde a animação é desenhada.
    cover: gtk::DrawingArea,
    /// O que é fotografado (a pilha de visualizações da aba).
    source: gtk::Widget,
    old: RefCell<Option<cairo::ImageSurface>>,
    new: RefCell<Option<cairo::ImageSurface>>,
    direction: Cell<Direction>,
    /// 0 = só a foto antiga; 1 = só a nova.
    progress: Cell<f64>,
    waiting: Cell<bool>,
    generation: Cell<u64>,
    me: Weak<Slide>,
}

impl Slide {
    /// Cria o efeito para `source` e devolve o widget que deve ocupar o
    /// lugar dele na janela (o próprio `source` com a camada por cima).
    pub fn new(source: &impl IsA<gtk::Widget>) -> (Rc<Self>, gtk::Overlay) {
        let overlay = gtk::Overlay::new();
        overlay.add(source);
        let cover = gtk::DrawingArea::new();
        cover.set_no_show_all(true);
        overlay.add_overlay(&cover);

        let slide = Rc::new_cyclic(|me| Slide {
            cover,
            source: source.clone().upcast(),
            old: RefCell::new(None),
            new: RefCell::new(None),
            direction: Cell::new(Direction::Forward),
            progress: Cell::new(0.0),
            waiting: Cell::new(false),
            generation: Cell::new(0),
            me: me.clone(),
        });

        let weak = slide.me.clone();
        slide.cover.connect_draw(move |area, cr| {
            if let Some(this) = weak.upgrade() {
                this.draw(area, cr);
            }
            glib::Propagation::Stop
        });
        (slide, overlay)
    }

    fn animations_enabled() -> bool {
        gtk::Settings::default()
            .map(|s| s.is_gtk_enable_animations())
            .unwrap_or(true)
    }

    /// Fotografa o widget no tamanho em que está na tela.
    fn snapshot(&self) -> Option<cairo::ImageSurface> {
        let (w, h) = (self.source.allocated_width(), self.source.allocated_height());
        if w < 2 || h < 2 || !self.source.is_mapped() {
            return None;
        }
        let scale = self.source.scale_factor();
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w * scale, h * scale).ok()?;
        surface.set_device_scale(scale as f64, scale as f64);
        {
            let cr = cairo::Context::new(&surface).ok()?;
            self.source.draw(&cr);
        }
        Some(surface)
    }

    /// Chame logo antes de trocar o conteúdo: guarda a foto do que está na
    /// tela e a mantém por cima enquanto a pasta nova carrega.
    pub fn begin(&self, direction: Direction) {
        if !Self::animations_enabled() {
            return;
        }
        let Some(old) = self.snapshot() else { return };
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        *self.old.borrow_mut() = Some(old);
        *self.new.borrow_mut() = None;
        self.direction.set(direction);
        self.progress.set(0.0);
        self.waiting.set(true);
        self.cover.show();
        self.cover.queue_draw();

        // Não espera para sempre por uma pasta lenta.
        let weak = self.me.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(MAX_WAIT_MS), move || {
            if let Some(this) = weak.upgrade() {
                if this.waiting.get() && this.generation.get() == generation {
                    this.finish();
                }
            }
        });
    }

    /// Chame quando a pasta nova já estiver na tela: anima a troca.
    pub fn finish(&self) {
        if !self.waiting.replace(false) {
            return;
        }
        let generation = self.generation.get();
        let weak = self.me.clone();
        let frames = Cell::new(0u32);
        let start: Cell<Option<i64>> = Cell::new(None);
        self.cover.add_tick_callback(move |_, clock| {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            if this.generation.get() != generation {
                return glib::ControlFlow::Break; // outra troca começou
            }
            // Espera um quadro para o GTK posicionar o conteúdo novo.
            let n = frames.get();
            frames.set(n + 1);
            if n == 0 {
                return glib::ControlFlow::Continue;
            }
            if this.new.borrow().is_none() {
                *this.new.borrow_mut() = this.snapshot();
                if this.new.borrow().is_none() {
                    this.stop();
                    return glib::ControlFlow::Break;
                }
            }
            let now = clock.frame_time();
            let t0 = *start.get().get_or_insert(now);
            start.set(Some(t0));
            let t = ((now - t0) as f64 / DURATION_US).min(1.0);
            this.progress.set(1.0 - (1.0 - t).powi(3)); // começa rápido, termina suave
            this.cover.queue_draw();
            if t >= 1.0 {
                this.stop();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    fn stop(&self) {
        self.cover.hide();
        *self.old.borrow_mut() = None;
        *self.new.borrow_mut() = None;
    }

    fn draw(&self, area: &gtk::DrawingArea, cr: &cairo::Context) {
        let w = area.allocated_width() as f64;
        let e = self.progress.get();
        let sign = match self.direction.get() {
            Direction::Forward => 1.0,
            Direction::Back => -1.0,
        };
        let paint = |surface: &cairo::ImageSurface, x: f64| {
            let _ = cr.set_source_surface(surface, x, 0.0);
            let _ = cr.paint();
        };
        if let Some(old) = self.old.borrow().as_ref() {
            paint(old, -sign * w * e);
        }
        if let Some(new) = self.new.borrow().as_ref() {
            paint(new, sign * w * (1.0 - e));
        }
    }
}
