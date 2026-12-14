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
//! - Volume: botão ao lado de Parar que abre um balão com mudo e barra.
//!   Começa baixo na primeira vez (com um aviso até o usuário abrir o
//!   balão), vale para todas as músicas e fica lembrado em colunas.ini.
//!   Nunca passa de 100% (o playbin aceitaria amplificar até 10×).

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
    /// Volume (posição da barra, 0..1) e mudo. None = ainda não lido do disco.
    static VOLUME: Cell<Option<(f64, bool)>> = const { Cell::new(None) };
    /// Gravação do volume agendada (espera o usuário parar de arrastar).
    static SAVE_PENDING: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// Aviso "o volume começa baixo" já cumpriu o papel? None = não lido.
    static VOLUME_HINT_SEEN: Cell<Option<bool>> = const { Cell::new(None) };
}

pub fn set_autoplay(on: bool) {
    AUTOPLAY.with(|a| a.set(on));
}

fn volume_state() -> (f64, bool) {
    VOLUME.with(|v| match v.get() {
        Some(state) => state,
        None => {
            let state = crate::settings::load_music_volume();
            v.set(Some(state));
            state
        }
    })
}

/// Muda o volume/mudo de todas as músicas e agenda a gravação.
fn set_volume_state(volume: f64, muted: bool) {
    let state = (volume.clamp(0.0, 1.0), muted);
    if volume_state() == state {
        return;
    }
    VOLUME.with(|v| v.set(Some(state)));
    SAVE_PENDING.with(|s| {
        if let Some(id) = s.borrow_mut().take() {
            id.remove();
        }
        let id = glib::timeout_add_local_once(Duration::from_millis(500), || {
            // Já disparou: só esquece o id (não pode remover de novo).
            SAVE_PENDING.with(|s| s.borrow_mut().take());
            let (volume, muted) = volume_state();
            crate::settings::save_music_volume(volume, muted);
        });
        *s.borrow_mut() = Some(id);
    });
}

/// Grava agora o volume que estava esperando (o player vai sumir).
fn flush_volume_save() {
    if let Some(id) = SAVE_PENDING.with(|s| s.borrow_mut().take()) {
        id.remove();
        let (volume, muted) = volume_state();
        crate::settings::save_music_volume(volume, muted);
    }
}

/// Posição da barra (0..1) → volume do GStreamer (amplitude, 0..1).
/// Escala cúbica, como a do sistema: a barra acompanha o que o ouvido
/// percebe. Limitada a 1.0: nunca amplifica além do original.
fn slider_to_amplitude(position: f64) -> f64 {
    let p = if position.is_finite() { position.clamp(0.0, 1.0) } else { 0.0 };
    p * p * p
}

fn volume_icon(volume: f64, muted: bool) -> &'static str {
    if muted || volume <= 0.0 {
        "audio-volume-muted-symbolic"
    } else if volume < 0.34 {
        "audio-volume-low-symbolic"
    } else if volume < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

fn apply_volume(playbin: &gst::Element) {
    let (volume, muted) = volume_state();
    playbin.set_property("volume", slider_to_amplitude(volume));
    playbin.set_property("mute", muted);
}

/// O usuário já abriu o controle de volume alguma vez? (None = não lido.)
fn volume_hint_seen() -> bool {
    VOLUME_HINT_SEEN.with(|s| match s.get() {
        Some(seen) => seen,
        None => {
            let seen = crate::settings::load_music_volume_hint_seen();
            s.set(Some(seen));
            seen
        }
    })
}

fn mark_volume_hint_seen() {
    if !volume_hint_seen() {
        VOLUME_HINT_SEEN.with(|s| s.set(Some(true)));
        crate::settings::save_music_volume_hint_seen();
    }
}

/// Controle de volume: um botão ao lado de Parar que abre um balão com o
/// botão de mudo e a barra.
#[derive(Clone)]
struct VolumeControls {
    /// Botão ao lado de Parar (o ícone mostra o nível).
    button: gtk::MenuButton,
    icon: gtk::Image,
    popover: gtk::Popover,
    mute_button: gtk::ToggleButton,
    scale: gtk::Scale,
    /// O programa está atualizando os controles (não foi o usuário).
    syncing: Rc<Cell<bool>>,
}

impl VolumeControls {
    fn new() -> Self {
        let icon = gtk::Image::new();
        let button = gtk::MenuButton::new();
        // Troca a seta padrão do MenuButton pelo ícone do volume.
        button.add(&icon);
        button.set_tooltip_text(Some(tr!("Volume")));

        let mute_button = gtk::ToggleButton::new();
        mute_button.set_image(Some(&gtk::Image::from_icon_name(
            Some("audio-volume-muted-symbolic"),
            gtk::IconSize::Button,
        )));
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.05);
        scale.set_size_request(160, -1);
        scale.set_value_pos(gtk::PositionType::Right);
        scale.adjustment().set_page_increment(0.1);
        scale.connect_format_value(|_, v| format!("{}%", (v * 100.0).round() as i32));

        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        inner.set_border_width(6);
        inner.pack_start(&mute_button, false, false, 0);
        inner.pack_start(&scale, true, true, 0);
        inner.show_all();
        let popover = gtk::Popover::new(Some(&button));
        popover.add(&inner);
        button.set_popover(Some(&popover));

        let controls = Self {
            button,
            icon,
            popover,
            mute_button,
            scale,
            syncing: Rc::new(Cell::new(false)),
        };
        controls.sync();
        controls
    }

    /// Mostra o estado atual (pode ter mudado em outra janela).
    fn sync(&self) {
        let (volume, muted) = volume_state();
        self.syncing.set(true);
        self.scale.set_value(volume);
        self.mute_button.set_active(muted);
        self.syncing.set(false);
        self.icon
            .set_from_icon_name(Some(volume_icon(volume, muted)), gtk::IconSize::Button);
        self.mute_button
            .set_tooltip_text(Some(if muted { tr!("Ativar o som") } else { tr!("Silenciar") }));
    }

    /// Liga os controles ao player (`playbin` aparece depois, quando abre).
    /// `hint` é o aviso da primeira vez: some quando o balão abre.
    fn connect(&self, playbin: Rc<glib::WeakRef<gst::Element>>, hint: &gtk::Label) {
        let scale = self.scale.clone();
        let hint = hint.downgrade();
        self.popover.connect_show(move |_| {
            // Já pelo teclado: setas mudam o volume na hora.
            scale.grab_focus();
            mark_volume_hint_seen();
            if let Some(hint) = hint.upgrade() {
                hint.hide();
            }
        });
        let controls = self.clone();
        let pb = playbin.clone();
        self.scale.connect_value_changed(move |scale| {
            if controls.syncing.get() {
                return;
            }
            // Mexer no volume tira o mudo (senão arrastaria sem ouvir nada).
            set_volume_state(scale.value(), false);
            if let Some(p) = pb.upgrade() {
                apply_volume(&p);
            }
            controls.sync();
        });
        let controls = self.clone();
        self.mute_button.connect_toggled(move |button| {
            if controls.syncing.get() {
                return;
            }
            set_volume_state(volume_state().0, button.is_active());
            if let Some(p) = playbin.upgrade() {
                apply_volume(&p);
            }
            controls.sync();
        });
    }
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
    volume: VolumeControls,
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
    /// O que o GStreamer avisou que falta ("Windows Media Audio 8 decoder"...),
    /// mostrado junto com o erro.
    missing: RefCell<Vec<String>>,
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
    // Volume: logo à direita de Parar.
    let volume = VolumeControls::new();
    buttons.pack_start(&volume.button, false, false, 0);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.pack_start(&position, false, false, 0);
    row.set_center_widget(Some(&buttons));
    row.pack_end(&duration, false, false, 0);

    // Primeira vez: explica o volume baixo e onde ajustar.
    let hint = gtk::Label::new(Some(tr!(
        "O volume começa baixo para proteger seus ouvidos. Ajuste no botão de volume, ao lado de Parar."
    )));
    hint.style_context().add_class("dim-label");
    hint.set_line_wrap(true);
    hint.set_justify(gtk::Justification::Center);
    hint.set_no_show_all(true);
    hint.set_visible(!volume_hint_seen());

    // O playbin só existe depois; até lá o controle só guarda a escolha.
    let playbin_ref = Rc::new(glib::WeakRef::<gst::Element>::new());
    volume.connect(playbin_ref.clone(), &hint);

    let message = gtk::Label::new(None);
    message.style_context().add_class("dim-label");
    message.set_line_wrap(true);
    message.set_no_show_all(true);

    let player_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    player_box.set_margin_top(6);
    player_box.pack_start(&scale, false, false, 0);
    player_box.pack_start(&row, false, false, 0);
    player_box.pack_start(&hint, false, false, 0);
    player_box.pack_start(&message, false, false, 0);
    // Um ajuste feito logo antes de trocar de arquivo ou fechar não se perde.
    player_box.connect_destroy(|_| flush_volume_save());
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
        // Volume antes de qualquer som sair.
        apply_volume(&playbin);
        playbin_ref.set(Some(&playbin));
        let player = Rc::new(Player {
            playbin,
            volume,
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
            missing: RefCell::new(Vec::new()),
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

/// Erro de plugin faltando: o que falta (quando o GStreamer diz) e como
/// instalar. `command` é `None` numa distribuição não testada.
fn missing_plugin_text(parts: &[String], command: Option<String>) -> String {
    let first = if parts.is_empty() {
        tr!("Não foi possível tocar: falta o decodificador deste formato.").to_string()
    } else {
        tr!("Não foi possível tocar: falta {}.", parts.join(", "))
    };
    let second = match command {
        Some(cmd) => tr!("Instale com: {}", cmd),
        None => tr!(
            "Instale os plugins do GStreamer (base, good, ugly e libav) \
             pelo gerenciador de pacotes do sistema."
        )
        .to_string(),
    };
    format!("{first}\n{second}")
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
        // O volume pode ter mudado no player de outra janela.
        apply_volume(&self.playbin);
        self.volume.sync();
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
                // Quem decide é o tipo do erro, como antes; a lista só dá nome ao
                // que falta (um aviso de plugin de um fluxo secundário não
                // transforma outro erro em "falta decodificador").
                let missing = err.error().matches(gst::CoreError::MissingPlugin)
                    || err.error().matches(gst::StreamError::CodecNotFound);
                let text = if missing {
                    let parts = self.missing.borrow();
                    missing_plugin_text(&parts, crate::install_hint::command(crate::install_hint::Need::Audio))
                } else {
                    tr!("Não foi possível tocar este arquivo.").to_string()
                };
                show_message(&self.message, &text);
            }
            // Antes do erro, o GStreamer diz o que falta ("missing-plugin").
            MessageView::Element(el) => {
                if let Some(s) = el.structure().filter(|s| s.name() == "missing-plugin") {
                    let what = s.get::<String>("name").or_else(|_| s.get::<String>("detail"));
                    if let Ok(what) = what {
                        let mut parts = self.missing.borrow_mut();
                        if !what.is_empty() && !parts.contains(&what) {
                            parts.push(what);
                        }
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texto_de_plugin_faltando() {
        let parts = vec!["Windows Media Audio 8 decoder".to_string()];
        assert_eq!(
            missing_plugin_text(&parts, Some("sudo zypper install x".into())),
            "Não foi possível tocar: falta Windows Media Audio 8 decoder.\nInstale com: sudo zypper install x"
        );
        // Sem o nome do componente: o texto de antes.
        assert!(missing_plugin_text(&[], Some("cmd".into()))
            .starts_with("Não foi possível tocar: falta o decodificador deste formato.\n"));
        // Distribuição não testada: sem comando.
        let generic = missing_plugin_text(&parts, None);
        assert!(!generic.contains("sudo"), "{generic}");
        assert_eq!(generic.lines().count(), 2);
    }

    #[test]
    fn volume_nunca_amplifica() {
        assert_eq!(slider_to_amplitude(0.0), 0.0);
        assert_eq!(slider_to_amplitude(1.0), 1.0);
        assert_eq!(slider_to_amplitude(5.0), 1.0);
        assert_eq!(slider_to_amplitude(-1.0), 0.0);
        assert_eq!(slider_to_amplitude(f64::NAN), 0.0);
        assert_eq!(slider_to_amplitude(f64::INFINITY), 0.0);
    }

    #[test]
    fn volume_inicial_e_baixo() {
        // 30% na barra ≈ 2,7% da amplitude (cerca de -31 dB).
        let a = slider_to_amplitude(crate::settings::DEFAULT_MUSIC_VOLUME);
        assert!(a > 0.0 && a < 0.05, "{a}");
    }

    #[test]
    fn icone_do_volume() {
        assert_eq!(volume_icon(0.8, true), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(0.0, false), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon(0.3, false), "audio-volume-low-symbolic");
        assert_eq!(volume_icon(0.5, false), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon(1.0, false), "audio-volume-high-symbolic");
    }
}
