//! Player de música no painel de pré-visualização (MP3 e outros formatos
//! de áudio que o sistema toca), com o GStreamer, o motor de som do Mint.
//!
//! - Tocar/pausar, parar (volta ao início), linha do tempo para avançar ou
//!   voltar, tempo atual e duração.
//! - Capa do álbum (quando vem dentro do arquivo) no lugar do ícone, e a
//!   seção "Música" com título, artista, álbum, ano e gênero.
//! - Com "Tocar músicas ao selecionar" ligado, começa a tocar sozinho.
//! - Só uma música toca por vez; trocar de arquivo para a anterior.
//! - O GStreamer trabalha nas threads dele: a interface nunca espera.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gstreamer as gst;
use gst::prelude::*;
use gtk::prelude::*;
use gtk::{gdk_pixbuf, gio, glib};

thread_local! {
    /// Ligado em "Exibir › Tocar músicas ao selecionar".
    static AUTOPLAY: Cell<bool> = const { Cell::new(false) };
    /// O GStreamer foi iniciado? (None = ainda não tentou.)
    static GST_OK: Cell<Option<bool>> = const { Cell::new(None) };
    /// Player tocando agora (só um por vez).
    static PLAYING: RefCell<Option<Weak<Player>>> = const { RefCell::new(None) };
}

pub fn set_autoplay(on: bool) {
    AUTOPLAY.with(|a| a.set(on));
}

fn gst_ready() -> bool {
    GST_OK.with(|ok| {
        if ok.get().is_none() {
            ok.set(Some(gst::init().is_ok()));
        }
        ok.get().unwrap_or(false)
    })
}

/// É um arquivo de áudio que o player deve mostrar?
pub fn is_audio(content_type: &str) -> bool {
    content_type.starts_with("audio/") && !content_type.contains("x-mpegurl") && !content_type.contains("scpls")
}

struct Player {
    playbin: gst::Element,
    play_button: gtk::Button,
    play_icon: gtk::Image,
    scale: gtk::Scale,
    position: gtk::Label,
    duration: gtk::Label,
    message: gtk::Label,
    cover: gtk::Image,
    content: glib::WeakRef<gtk::Box>,
    /// O usuário está arrastando a linha do tempo (o relógio não mexe nela).
    dragging: Cell<bool>,
    /// Etiquetas da música (título, artista...), mostradas uma vez.
    tags: RefCell<Vec<(String, String)>>,
    tags_shown: Cell<bool>,
    cover_set: Cell<bool>,
    _bus_watch: RefCell<Option<gst::bus::BusWatchGuard>>,
}

/// Põe o player no painel, logo abaixo da capa/ícone (`cover`).
/// `cover_size` é o tamanho máximo da capa do álbum.
pub fn attach(content: &gtk::Box, cover: &gtk::Image, file: &gio::File, cover_size: i32) {
    // --- Linha do tempo ---
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 1.0);
    scale.set_draw_value(false);
    scale.set_sensitive(false);
    scale.set_hexpand(true);

    // --- Tempo atual · botões · duração ---
    let position = gtk::Label::new(Some("0:00"));
    position.style_context().add_class("dim-label");
    position.set_width_chars(5);
    position.set_xalign(0.0);
    let duration = gtk::Label::new(Some("–:––"));
    duration.style_context().add_class("dim-label");
    duration.set_width_chars(5);
    duration.set_xalign(1.0);

    let play_icon = gtk::Image::from_icon_name(Some("media-playback-start-symbolic"), gtk::IconSize::Button);
    let play_button = gtk::Button::new();
    play_button.set_image(Some(&play_icon));
    play_button.set_tooltip_text(Some(tr!("Tocar")));
    play_button.set_sensitive(false);
    let stop_button = gtk::Button::from_icon_name(Some("media-playback-stop-symbolic"), gtk::IconSize::Button);
    stop_button.set_tooltip_text(Some(tr!("Parar")));
    stop_button.set_sensitive(false);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    buttons.style_context().add_class("linked");
    buttons.pack_start(&play_button, false, false, 0);
    buttons.pack_start(&stop_button, false, false, 0);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.pack_start(&position, false, false, 0);
    row.set_center_widget(Some(&buttons));
    row.pack_end(&duration, false, false, 0);

    let message = gtk::Label::new(None);
    message.style_context().add_class("dim-label");
    message.set_line_wrap(true);
    message.set_no_show_all(true);

    let player_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    player_box.set_margin_top(6);
    player_box.pack_start(&scale, false, false, 0);
    player_box.pack_start(&row, false, false, 0);
    player_box.pack_start(&message, false, false, 0);
    content.pack_start(&player_box, false, false, 0);
    // Logo depois da capa/ícone.
    content.reorder_child(&player_box, 1);
    player_box.show_all();

    if !gst_ready() {
        show_message(&message, tr!("Não foi possível iniciar o som (GStreamer)."));
        return;
    }

    // Espera um instante antes de abrir o arquivo: passando rápido pelas
    // músicas com as setas, só a que ficar selecionada é aberta.
    let file = file.clone();
    let weak_box = player_box.downgrade();
    let content = content.downgrade();
    let cover = cover.clone();
    glib::timeout_add_local_once(Duration::from_millis(150), move || {
        let Some(player_box) = weak_box.upgrade() else { return };
        let playbin = match gst::ElementFactory::make("playbin").property("uri", file.uri().as_str()).build() {
            Ok(p) => p,
            Err(_) => {
                show_message(&message, tr!("Falta o componente de reprodução do GStreamer (playbin)."));
                return;
            }
        };
        // Sem janela de vídeo (arquivos de áudio com capa às vezes pedem uma).
        if let Ok(fake) = gst::ElementFactory::make("fakesink").build() {
            playbin.set_property("video-sink", &fake);
        }
        let player = Rc::new(Player {
            playbin,
            play_button: play_button.clone(),
            play_icon,
            scale: scale.clone(),
            position,
            duration,
            message,
            cover,
            content,
            dragging: Cell::new(false),
            tags: RefCell::new(Vec::new()),
            tags_shown: Cell::new(false),
            cover_set: Cell::new(false),
            _bus_watch: RefCell::new(None),
        });
        player.connect(&stop_button, &player_box, cover_size);
        let autoplay = AUTOPLAY.with(|a| a.get());
        if autoplay {
            player.play();
        } else {
            // Pausado: carrega a duração e as etiquetas, sem som.
            let _ = player.playbin.set_state(gst::State::Paused);
        }
    });
}

fn show_message(label: &gtk::Label, text: &str) {
    label.set_text(text);
    label.set_no_show_all(false);
    label.show();
}

/// 0:42, 3:07, 1:02:03
fn format_time(t: gst::ClockTime) -> String {
    let s = t.seconds();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl Player {
    fn connect(self: &Rc<Self>, stop_button: &gtk::Button, player_box: &gtk::Box, cover_size: i32) {
        let weak = Rc::downgrade(self);
        self.play_button.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                if p.is_playing() {
                    p.pause();
                } else {
                    p.play();
                }
            }
        });
        let weak = Rc::downgrade(self);
        stop_button.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.stop();
            }
        });

        // Linha do tempo: arrastar ou clicar leva a música para aquele ponto.
        let weak = Rc::downgrade(self);
        self.scale.connect_button_press_event(move |_, _| {
            if let Some(p) = weak.upgrade() {
                p.dragging.set(true);
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        self.scale.connect_button_release_event(move |_, _| {
            if let Some(p) = weak.upgrade() {
                p.dragging.set(false);
            }
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        self.scale.connect_change_value(move |_, _, value| {
            if let Some(p) = weak.upgrade() {
                let target = gst::ClockTime::from_mseconds((value.max(0.0) * 1000.0) as u64);
                let _ = p
                    .playbin
                    .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, target);
                p.position.set_text(&format_time(target));
            }
            glib::Propagation::Proceed
        });

        // Mensagens do GStreamer (fim da música, erro, etiquetas...).
        if let Some(bus) = self.playbin.bus() {
            let weak = Rc::downgrade(self);
            let guard = bus.add_watch_local(move |_, msg| {
                if let Some(p) = weak.upgrade() {
                    p.on_message(msg, cover_size);
                }
                glib::ControlFlow::Continue
            });
            *self._bus_watch.borrow_mut() = guard.ok();
        }

        // Relógio: atualiza o tempo e a linha do tempo 5 vezes por segundo.
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(200), move || match weak.upgrade() {
            Some(p) => {
                p.tick();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });

        // Saiu do painel (outro arquivo selecionado, janela fechada): para.
        let keep = RefCell::new(Some(self.clone()));
        player_box.connect_destroy(move |_| {
            if let Some(p) = keep.borrow_mut().take() {
                let _ = p.playbin.set_state(gst::State::Null);
                p._bus_watch.borrow_mut().take();
            }
        });
    }

    fn is_playing(&self) -> bool {
        self.playbin.current_state() == gst::State::Playing
            || self.playbin.pending_state() == gst::State::Playing
    }

    fn play(self: &Rc<Self>) {
        // Só uma música por vez: pausa a que estiver tocando.
        let previous = PLAYING.with(|p| p.borrow_mut().replace(Rc::downgrade(self)));
        if let Some(other) = previous.and_then(|w| w.upgrade()) {
            if !Rc::ptr_eq(&other, self) {
                other.pause();
            }
        }
        if self.playbin.set_state(gst::State::Playing).is_ok() {
            self.set_playing_ui(true);
        }
    }

    fn pause(&self) {
        let _ = self.playbin.set_state(gst::State::Paused);
        self.set_playing_ui(false);
    }

    /// Parar: pausa e volta para o começo.
    fn stop(&self) {
        let _ = self.playbin.set_state(gst::State::Paused);
        let _ = self
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, gst::ClockTime::ZERO);
        self.scale.set_value(0.0);
        self.position.set_text("0:00");
        self.set_playing_ui(false);
    }

    fn set_playing_ui(&self, playing: bool) {
        let (icon, tip) = if playing {
            ("media-playback-pause-symbolic", tr!("Pausar"))
        } else {
            ("media-playback-start-symbolic", tr!("Tocar"))
        };
        self.play_icon.set_from_icon_name(Some(icon), gtk::IconSize::Button);
        self.play_button.set_tooltip_text(Some(tip));
    }

    fn tick(&self) {
        if let Some(duration) = self.playbin.query_duration::<gst::ClockTime>() {
            let secs = duration.mseconds() as f64 / 1000.0;
            if secs > 0.0 && (self.scale.adjustment().upper() - secs).abs() > 0.5 {
                self.scale.set_range(0.0, secs);
                self.duration.set_text(&format_time(duration));
                self.scale.set_sensitive(true);
                self.play_button.set_sensitive(true);
                if let Some(stop) = self.play_button.parent().and_then(|b| b.downcast::<gtk::Box>().ok()) {
                    for child in stop.children() {
                        child.set_sensitive(true);
                    }
                }
            }
        }
        if self.dragging.get() {
            return;
        }
        if let Some(position) = self.playbin.query_position::<gst::ClockTime>() {
            self.scale.set_value(position.mseconds() as f64 / 1000.0);
            self.position.set_text(&format_time(position));
        }
    }

    fn on_message(&self, msg: &gst::Message, cover_size: i32) {
        use gst::MessageView;
        match msg.view() {
            MessageView::Eos(_) => self.stop(),
            MessageView::Error(err) => {
                let _ = self.playbin.set_state(gst::State::Null);
                self.set_playing_ui(false);
                self.play_button.set_sensitive(false);
                self.scale.set_sensitive(false);
                let missing = err.error().matches(gst::CoreError::MissingPlugin)
                    || err.error().matches(gst::StreamError::CodecNotFound);
                show_message(
                    &self.message,
                    if missing {
                        tr!("Não foi possível tocar: falta o decodificador deste formato.\n\
                         Instale com: sudo apt install gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly")
                    } else {
                        tr!("Não foi possível tocar este arquivo.")
                    },
                );
            }
            MessageView::Tag(tag) => self.collect_tags(&tag.tags(), cover_size),
            MessageView::AsyncDone(_) => {
                // Pronto para tocar: mostra as etiquetas que chegaram.
                self.tick();
                self.show_tags();
            }
            _ => {}
        }
    }

    fn collect_tags(&self, tags: &gst::TagList, cover_size: i32) {
        let mut rows = self.tags.borrow_mut();
        let mut put = |key: &str, value: String| {
            let value = value.trim().to_string();
            if !value.is_empty() && !rows.iter().any(|(k, _)| k == key) {
                rows.push((key.to_string(), value));
            }
        };
        if let Some(v) = tags.get::<gst::tags::Title>() {
            put(tr!("Título"), v.get().to_string());
        }
        if let Some(v) = tags.get::<gst::tags::Artist>() {
            put(tr!("Artista"), v.get().to_string());
        }
        if let Some(v) = tags.get::<gst::tags::Album>() {
            put(tr!("Álbum"), v.get().to_string());
        }
        if let Some(v) = tags.get::<gst::tags::DateTime>() {
            put(tr!("Ano"), v.get().year().to_string());
        }
        if let Some(v) = tags.get::<gst::tags::Genre>() {
            put(tr!("Gênero"), v.get().to_string());
        }
        if let Some(v) = tags.get::<gst::tags::Bitrate>() {
            put(tr!("Qualidade"), format!("{} kbps", v.get() / 1000));
        }
        drop(rows);

        // Capa do álbum dentro do arquivo: vai no lugar do ícone.
        if !self.cover_set.get() {
            let sample = tags.get::<gst::tags::Image>().map(|v| v.get().clone())
                .or_else(|| tags.get::<gst::tags::PreviewImage>().map(|v| v.get().clone()));
            if let Some(pixbuf) = sample.and_then(|s| cover_pixbuf(&s, cover_size)) {
                self.cover.set_from_pixbuf(Some(&pixbuf));
                self.cover.set_size_request(-1, -1);
                self.cover_set.set(true);
            }
        }
    }

    fn show_tags(&self) {
        if self.tags_shown.get() {
            return;
        }
        let rows = self.tags.borrow().clone();
        let Some(content) = self.content.upgrade() else { return };
        if rows.is_empty() {
            return;
        }
        self.tags_shown.set(true);
        crate::preview::add_section(&content, tr!("Música"), &rows);
    }
}

/// Imagem da capa (bytes JPEG/PNG dentro da etiqueta) em tamanho de painel.
fn cover_pixbuf(sample: &gst::Sample, size: i32) -> Option<gdk_pixbuf::Pixbuf> {
    let buffer = sample.buffer()?;
    let map = buffer.map_readable().ok()?;
    let loader = gdk_pixbuf::PixbufLoader::new();
    loader.write(map.as_slice()).ok()?;
    loader.close().ok()?;
    let pixbuf = loader.pixbuf()?;
    let (w, h) = (pixbuf.width(), pixbuf.height());
    if w <= 0 || h <= 0 {
        return None;
    }
    let scale = (size as f64 / w.max(h) as f64).min(1.0);
    pixbuf.scale_simple(
        ((w as f64 * scale).round() as i32).max(1),
        ((h as f64 * scale).round() as i32).max(1),
        gdk_pixbuf::InterpType::Bilinear,
    )
}
