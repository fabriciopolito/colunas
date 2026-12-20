//! Terminal embutido (F4, "Abrir no terminal"): um painel embaixo ou à
//! direita das abas, com o shell do usuário rodando no mesmo motor do
//! terminal do sistema (VTE, o widget do GNOME Terminal), com a fonte e as
//! cores do perfil padrão dele.
//!
//! Segurança e estabilidade:
//! - A VTE é carregada (dlopen) só quando o terminal é aberto. Sem ela, o
//!   Colunas abre normalmente e "Abrir no terminal" usa a janela de terminal
//!   do sistema, como antes.
//! - Com o foco no terminal, todas as teclas vão para ele: Ctrl+Z, Ctrl+D,
//!   Ctrl+W... são do shell e não desfazem, duplicam ou fecham nada no
//!   Colunas. Exceções: Ctrl+Shift+C / Ctrl+Shift+V (copiar e colar) e F4
//!   (ocultar), este só com o shell parado no prompt (o F4 do `mc` continua
//!   funcionando).
//! - Nenhum comando é montado como texto: o shell é iniciado com argv e a
//!   pasta vai como diretório de trabalho do processo. "Abrir no terminal"
//!   nunca digita nada; volta para uma aba parada no prompt que já esteja na
//!   pasta, ou abre uma aba nova nela.
//! - Plano B: shell que não pode ser executado, shell que morre ao começar,
//!   ou falha da VTE (PTY, início travado por mais de 10 s) fecham a aba e
//!   abrem o terminal do sistema na mesma pasta, uma vez só. Pasta que não
//!   existe ou sem permissão de entrar: aviso, sem terminal nenhum.
//! - Soltar arquivos digita os caminhos entre aspas, sem Enter, só nos shells
//!   em que isso foi provado num PTY de verdade (bash, dash, sh).
//! - Abas (Ctrl+Shift+T, Ctrl+Shift+W, Ctrl+PageUp/PageDown), como no GNOME
//!   Terminal.
//! - Ocultar o painel não encerra os shells. Fechar uma aba ou a janela com
//!   um programa rodando pergunta antes.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use glib::translate::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::{file_ops, util};

// ----------------------------------------------------------------------
// VTE (carregada em tempo de execução)
// ----------------------------------------------------------------------

type SpawnDone = unsafe extern "C" fn(*mut c_void, c_int, *mut glib::ffi::GError, *mut c_void);

/// As funções da libvte-2.91 (GTK3) que o painel usa.
struct Vte {
    terminal_new: unsafe extern "C" fn() -> *mut gtk::ffi::GtkWidget,
    #[allow(clippy::type_complexity)]
    spawn_async: unsafe extern "C" fn(
        *mut c_void,           // terminal
        c_int,                 // VtePtyFlags
        *const c_char,         // pasta inicial
        *mut *mut c_char,      // argv
        *mut *mut c_char,      // envv
        c_uint,                // GSpawnFlags
        *mut c_void,           // child_setup
        *mut c_void,           // child_setup_data
        *mut c_void,           // child_setup_data_destroy
        c_int,                 // timeout
        *mut c_void,           // cancellable
        Option<SpawnDone>,     // callback
        *mut c_void,           // user_data
    ),
    copy_clipboard_format: unsafe extern "C" fn(*mut c_void, c_int),
    paste_clipboard: unsafe extern "C" fn(*mut c_void),
    select_all: unsafe extern "C" fn(*mut c_void),
    get_has_selection: unsafe extern "C" fn(*mut c_void) -> glib::ffi::gboolean,
    set_scrollback_lines: unsafe extern "C" fn(*mut c_void, c_long),
    set_font: unsafe extern "C" fn(*mut c_void, *const pango::ffi::PangoFontDescription),
    set_colors: unsafe extern "C" fn(
        *mut c_void,
        *const gdk::ffi::GdkRGBA,
        *const gdk::ffi::GdkRGBA,
        *const gdk::ffi::GdkRGBA,
        usize,
    ),
    set_audible_bell: unsafe extern "C" fn(*mut c_void, glib::ffi::gboolean),
    feed_child: unsafe extern "C" fn(*mut c_void, *const c_char, isize),
    get_pty: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pty_get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    get_user_shell: unsafe extern "C" fn() -> *mut c_char,
    set_font_scale: unsafe extern "C" fn(*mut c_void, f64),
}

/// VTE_FORMAT_TEXT
const FORMAT_TEXT: c_int = 1;

/// A VTE, se estiver instalada (só a primeira chamada tenta carregar).
fn vte() -> Option<&'static Vte> {
    static VTE: OnceLock<Option<Vte>> = OnceLock::new();
    VTE.get_or_init(load_vte).as_ref()
}

// O tipo de cada transmute é o do campo da struct que recebe o símbolo.
#[allow(clippy::missing_transmute_annotations)]
fn load_vte() -> Option<Vte> {
    // SAFETY: dlopen/dlsym recebem textos terminados em \0. Cada símbolo é
    // convertido para a assinatura publicada no cabeçalho da VTE 2.91 (todas
    // existem desde a 0.50); faltando qualquer um, nada é usado. A biblioteca
    // nunca é descarregada, então os ponteiros valem até o fim do programa.
    unsafe {
        let lib = libc::dlopen(c"libvte-2.91.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if lib.is_null() {
            return None;
        }
        macro_rules! sym {
            ($name:literal) => {{
                let p = libc::dlsym(lib, concat!($name, "\0").as_ptr().cast());
                if p.is_null() {
                    return None;
                }
                std::mem::transmute::<*mut c_void, _>(p)
            }};
        }
        Some(Vte {
            terminal_new: sym!("vte_terminal_new"),
            spawn_async: sym!("vte_terminal_spawn_async"),
            copy_clipboard_format: sym!("vte_terminal_copy_clipboard_format"),
            paste_clipboard: sym!("vte_terminal_paste_clipboard"),
            select_all: sym!("vte_terminal_select_all"),
            get_has_selection: sym!("vte_terminal_get_has_selection"),
            set_scrollback_lines: sym!("vte_terminal_set_scrollback_lines"),
            set_font: sym!("vte_terminal_set_font"),
            set_colors: sym!("vte_terminal_set_colors"),
            set_audible_bell: sym!("vte_terminal_set_audible_bell"),
            feed_child: sym!("vte_terminal_feed_child"),
            get_pty: sym!("vte_terminal_get_pty"),
            pty_get_fd: sym!("vte_pty_get_fd"),
            get_user_shell: sym!("vte_get_user_shell"),
            set_font_scale: sym!("vte_terminal_set_font_scale"),
        })
    }
}

/// O shell do usuário (o do /etc/passwd, como o GNOME Terminal; senão o
/// $SHELL). `None` se nenhum dos dois puder ser executado: aí o painel não é
/// usado e abre o terminal do sistema.
fn user_shell(vte: &Vte) -> Option<PathBuf> {
    // SAFETY: devolve um texto alocado pela GLib (ou NULL), liberado aqui.
    let from_vte = unsafe {
        let p = (vte.get_user_shell)();
        if p.is_null() {
            None
        } else {
            let s = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(p).to_bytes()));
            glib::ffi::g_free(p.cast());
            Some(s)
        }
    };
    from_vte
        .filter(|p| shell_usable(p))
        .or_else(|| std::env::var_os("SHELL").map(PathBuf::from).filter(|p| shell_usable(p)))
}

/// O shell pode ser executado: caminho absoluto, arquivo comum (seguindo
/// links) e com permissão de execução para este usuário.
fn shell_usable(path: &Path) -> bool {
    if !path.is_absolute() || !path.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return false;
    }
    let c = cstring(path.as_os_str());
    // SAFETY: texto terminado em \0; access só consulta permissões.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// O processo pode entrar na pasta (`chdir`): sem isso a VTE abre o shell em
/// outra pasta sem avisar, e o terminal do sistema também não abriria nela.
fn dir_enterable(path: &Path) -> bool {
    if !path.is_dir() {
        return false;
    }
    let c = cstring(path.as_os_str());
    // SAFETY: texto terminado em \0; access só consulta permissões.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Shells em que soltar arquivos foi provado seguro (aspas simples POSIX,
/// testadas num PTY de verdade em `soltar_no_shell_interativo_nao_executa_nada`).
/// Nos outros (fish, zsh, tcsh...) soltar arquivos fica desligado.
fn drop_supported(shell: &Path) -> bool {
    matches!(shell.file_name().and_then(|n| n.to_str()), Some("bash" | "sh" | "dash"))
}

/// O shell terminou cedo demais e com erro: conta como falha ao abrir.
fn died_at_start(elapsed: std::time::Duration, status: i32) -> bool {
    elapsed < std::time::Duration::from_secs(2) && status != 0
}

// ----------------------------------------------------------------------
// Partes que não dependem da interface (testadas abaixo)
// ----------------------------------------------------------------------

/// Texto digitado ao soltar arquivos no terminal: os caminhos entre aspas,
/// separados por espaço, com um espaço no fim (como no GNOME Terminal).
/// Nunca termina com Enter: nada é executado. Devolve também quantos
/// caminhos foram deixados de fora (ver `quote_path`).
pub fn drop_text(paths: &[PathBuf]) -> (String, usize) {
    let mut text = String::new();
    let mut skipped = 0;
    for path in paths {
        match quote_path(path) {
            Some(q) => {
                text.push_str(&q);
                text.push(' ');
            }
            None => skipped += 1,
        }
    }
    (text, skipped)
}

/// O caminho entre aspas simples, para o shell ler como um argumento só.
/// `None` se não for absoluto, não for UTF-8 ou tiver caracteres de
/// controle: uma quebra de linha dentro do nome executaria o que vem antes.
fn quote_path(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if !s.starts_with('/') || s.chars().any(char::is_control) {
        return None;
    }
    let mut quoted = String::with_capacity(s.len() + 2);
    quoted.push('\'');
    for c in s.chars() {
        match c {
            // Fecha as aspas, põe a aspa escapada e reabre (POSIX).
            '\'' => quoted.push_str("'\\''"),
            _ => quoted.push(c),
        }
    }
    quoted.push('\'');
    Some(quoted)
}

/// O id do perfil do GNOME Terminal vira parte de um caminho do dconf: só
/// aceita o formato de UUID.
fn valid_profile_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Linhas guardadas para rolar para cima. "Ilimitado" no perfil vira um
/// teto, para um comando que despeja saída sem parar não encher o disco.
fn scrollback_lines(lines: i32, unlimited: bool) -> c_long {
    const MAX: c_long = 100_000;
    if unlimited {
        MAX
    } else {
        (lines.max(0) as c_long).min(MAX)
    }
}

/// Degraus do zoom do texto, os mesmos do GNOME Terminal (1,2× cada).
const ZOOM_LEVELS: [f64; 10] = [0.5787037, 0.6944444, 0.8333333, 1.0, 1.2, 1.44, 1.728, 2.0736, 2.48832, 2.985984];

/// O próximo degrau de zoom acima (`up`) ou abaixo do atual; nas pontas,
/// fica onde está.
pub fn zoom_step(current: f64, up: bool) -> f64 {
    const EPS: f64 = 1e-3;
    if up {
        ZOOM_LEVELS.iter().copied().find(|&z| z > current + EPS).unwrap_or(ZOOM_LEVELS[ZOOM_LEVELS.len() - 1])
    } else {
        ZOOM_LEVELS.iter().rev().copied().find(|&z| z < current - EPS).unwrap_or(ZOOM_LEVELS[0])
    }
}

/// Tamanho do painel guardado nas preferências, dentro de limites sãos.
pub fn clamp_size(size: i32) -> i32 {
    size.clamp(80, 4000)
}

// ----------------------------------------------------------------------
// Aparência: a do perfil padrão do GNOME Terminal
// ----------------------------------------------------------------------

fn settings_if(schema: &str, path: Option<&str>) -> Option<gio::Settings> {
    // gio::Settings::new aborta o programa se o esquema não existir.
    gio::SettingsSchemaSource::default()?.lookup(schema, true)?;
    Some(match path {
        Some(p) => gio::Settings::with_path(schema, p),
        None => gio::Settings::new(schema),
    })
}

fn default_profile() -> Option<gio::Settings> {
    let list = settings_if("org.gnome.Terminal.ProfilesList", None)?;
    let id = list.string("default").to_string();
    if !valid_profile_id(&id) {
        return None;
    }
    let path = format!("/org/gnome/terminal/legacy/profiles:/:{id}/");
    settings_if("org.gnome.Terminal.Legacy.Profile", Some(&path))
}

fn system_monospace() -> pango::FontDescription {
    let name = settings_if("org.gnome.desktop.interface", None)
        .map(|s| s.string("monospace-font-name").to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Monospace 10".to_string());
    pango::FontDescription::from_string(&name)
}

fn apply_look(vte: &Vte, term: &gtk::Widget, theme_source: &gtk::Widget) {
    let profile = default_profile();
    let get_bool = |key: &str, default: bool| profile.as_ref().map(|p| p.boolean(key)).unwrap_or(default);
    let get_str = |key: &str| profile.as_ref().map(|p| p.string(key).to_string()).unwrap_or_default();

    let font = if get_bool("use-system-font", true) || get_str("font").is_empty() {
        system_monospace()
    } else {
        pango::FontDescription::from_string(&get_str("font"))
    };

    let style = theme_source.style_context();
    let (fg, bg) = if get_bool("use-theme-colors", true) {
        (style.lookup_color("theme_text_color"), style.lookup_color("theme_base_color"))
    } else {
        (get_str("foreground-color").parse::<gdk::RGBA>().ok(), get_str("background-color").parse::<gdk::RGBA>().ok())
    };
    let palette: Vec<gdk::RGBA> = profile
        .as_ref()
        .map(|p| p.strv("palette").iter().filter_map(|c| c.as_str().parse::<gdk::RGBA>().ok()).collect())
        .unwrap_or_default();
    // A VTE só aceita paletas de 8, 16, 232 ou 256 cores.
    let palette = if [8, 16, 232, 256].contains(&palette.len()) { palette } else { Vec::new() };
    let lines = profile
        .as_ref()
        .map(|p| scrollback_lines(p.int("scrollback-lines"), p.boolean("scrollback-unlimited")))
        .unwrap_or(10_000);
    let bell = get_bool("audible-bell", false);

    let raw = term_ptr(term);
    let fg_ptr: Option<*const gdk::ffi::GdkRGBA> = fg.as_ref().map(|c| c.to_glib_none().0);
    let bg_ptr: Option<*const gdk::ffi::GdkRGBA> = bg.as_ref().map(|c| c.to_glib_none().0);
    let pal: Vec<gdk::ffi::GdkRGBA> = palette
        .iter()
        .map(|c| gdk::ffi::GdkRGBA { red: c.red(), green: c.green(), blue: c.blue(), alpha: c.alpha() })
        .collect();
    // SAFETY: `raw` é um VteTerminal vivo; os ponteiros apontam para valores
    // que vivem até o fim deste bloco, e a VTE copia o que recebe.
    unsafe {
        (vte.set_font)(raw, font.to_glib_none().0);
        (vte.set_colors)(
            raw,
            fg_ptr.unwrap_or(std::ptr::null()),
            bg_ptr.unwrap_or(std::ptr::null()),
            if pal.is_empty() { std::ptr::null() } else { pal.as_ptr() },
            pal.len(),
        );
        (vte.set_scrollback_lines)(raw, lines);
        (vte.set_audible_bell)(raw, bell.into_glib());
    }
}

fn term_ptr(term: &gtk::Widget) -> *mut c_void {
    let p: *mut gtk::ffi::GtkWidget = term.to_glib_none().0;
    p.cast()
}

// ----------------------------------------------------------------------
// O painel
// ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Bottom,
    Right,
}

impl Side {
    pub fn id(self) -> &'static str {
        match self {
            Side::Bottom => "baixo",
            Side::Right => "direita",
        }
    }
    pub fn from_id(id: &str) -> Side {
        if id == "direita" { Side::Right } else { Side::Bottom }
    }
}

type VisibleFn = Box<dyn Fn(bool)>;
/// Abre o terminal do sistema na pasta (o plano B do painel).
type FallbackFn = Box<dyn Fn(Option<gtk::Window>, &gio::File)>;
/// Mostra uma falha ao usuário.
type FailureFn = Box<dyn Fn(Option<gtk::Window>, &str)>;

/// Um shell rodando numa aba do painel.
struct Session {
    id: u64,
    term: gtk::Widget,
    /// Terminal + barra de rolagem (a página da aba).
    page: gtk::Box,
    /// Nome da pasta, no rótulo da aba.
    label: gtk::Label,
    /// PID do shell (0 enquanto ele ainda está sendo iniciado).
    pid: Cell<i32>,
    /// Pasta e hora em que o shell foi iniciado (para o plano B).
    start_dir: PathBuf,
    started_at: std::time::Instant,
    /// Atualização do nome da pasta já agendada.
    place_pending: Cell<bool>,
}

impl Session {
    /// Grupo de processos que está em primeiro plano no terminal, se não for
    /// o próprio shell (ou seja: um programa rodando).
    fn foreground_job(&self, vte: &Vte) -> Option<i32> {
        let pid = self.pid.get();
        if pid <= 0 {
            return None;
        }
        // SAFETY: o terminal está vivo; tcgetpgrp só lê o descritor do pty.
        let pgrp = unsafe {
            let pty = (vte.get_pty)(term_ptr(&self.term));
            if pty.is_null() {
                return None;
            }
            let fd = (vte.pty_get_fd)(pty);
            if fd < 0 {
                return None;
            }
            libc::tcgetpgrp(fd)
        };
        (pgrp > 0 && pgrp != pid).then_some(pgrp)
    }

    /// Nome do programa rodando em primeiro plano, se houver um.
    fn running_program(&self, vte: &Vte) -> Option<String> {
        let job = self.foreground_job(vte)?;
        Some(
            std::fs::read_to_string(format!("/proc/{job}/comm"))
                .map(|n| n.trim().to_string())
                .unwrap_or_default(),
        )
    }

    fn cwd(&self) -> Option<PathBuf> {
        let pid = self.pid.get();
        (pid > 0).then(|| std::fs::read_link(format!("/proc/{pid}/cwd")).ok()).flatten()
    }
}

pub struct TerminalPanel {
    /// Divide as abas de arquivos (primeira parte) e o terminal (segunda).
    pub paned: gtk::Paned,
    frame: gtk::Box,
    /// As abas de terminal (a barra só aparece com mais de uma).
    tabs: gtk::Notebook,
    header_separator: gtk::Separator,
    place_label: gtk::Label,
    note_label: gtk::Label,
    side_button: gtk::Button,
    sessions: RefCell<Vec<Rc<Session>>>,
    next_id: Cell<u64>,
    side: Cell<Side>,
    bottom_size: Cell<i32>,
    right_size: Cell<i32>,
    /// O painel acabou de aparecer ou mudar de lado: falta pôr o divisor.
    placing: Cell<bool>,
    /// Geração do aviso no cabeçalho (só o mais recente se apaga).
    note_gen: Cell<u64>,
    /// Zoom do texto (Ctrl+±, Ctrl+0); vale para todas as abas da janela.
    font_scale: Cell<f64>,
    /// "Fechar mesmo assim" já foi respondido para esta janela.
    close_confirmed: Cell<bool>,
    on_visible: RefCell<Option<VisibleFn>>,
    on_leave: RefCell<Option<Box<dyn Fn()>>>,
    /// Trocáveis só nos testes (em uso: terminal do sistema e janela de erro).
    fallback: RefCell<FallbackFn>,
    show_failure: RefCell<FailureFn>,
    /// Shell a usar no lugar do do usuário (só nos testes).
    shell_override: RefCell<Option<PathBuf>>,
    me: Weak<TerminalPanel>,
}

impl TerminalPanel {
    pub fn new(content: &impl IsA<gtk::Widget>, side: Side, bottom_size: i32, right_size: i32) -> Rc<Self> {
        let paned = gtk::Paned::new(orientation(side));

        let frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        frame.set_no_show_all(true);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.set_margin_start(8);
        header.set_margin_end(4);
        header.set_margin_top(2);
        header.set_margin_bottom(2);
        let icon = gtk::Image::from_icon_name(Some("utilities-terminal-symbolic"), gtk::IconSize::Menu);
        let title = gtk::Label::new(Some(tr!("Terminal")));
        title.style_context().add_class("dim-label");
        let place_label = gtk::Label::new(None);
        place_label.set_ellipsize(pango::EllipsizeMode::Middle);
        place_label.set_xalign(0.0);
        let note_label = gtk::Label::new(None);
        note_label.set_ellipsize(pango::EllipsizeMode::End);
        note_label.set_xalign(1.0);
        note_label.set_hexpand(true);
        note_label.style_context().add_class("dim-label");
        let new_tab = flat_button("tab-new-symbolic", tr!("Nova aba de terminal (Ctrl+Shift+T)"));
        let side_button = flat_button("go-last-symbolic", "");
        let external = flat_button("window-new-symbolic", tr!("Abrir em janela separada"));
        let hide = flat_button("window-close-symbolic", tr!("Ocultar terminal"));
        crate::keymap::bind_tooltip(&hide, tr!("Ocultar terminal"), "win.terminal");
        header.pack_start(&icon, false, false, 0);
        header.pack_start(&title, false, false, 0);
        header.pack_start(&place_label, false, true, 0);
        header.pack_start(&note_label, true, true, 0);
        header.pack_end(&hide, false, false, 0);
        header.pack_end(&external, false, false, 0);
        header.pack_end(&side_button, false, false, 0);
        header.pack_end(&new_tab, false, false, 0);
        header.show_all();

        let tabs = gtk::Notebook::new();
        tabs.set_show_border(false);
        tabs.set_show_tabs(false);
        tabs.set_scrollable(true);
        tabs.show();
        // Linha entre o título e o texto (como no cabeçalho da Prateleira).
        let header_separator = gtk::Separator::new(gtk::Orientation::Horizontal);
        frame.pack_start(&header, false, false, 0);
        frame.pack_start(&header_separator, false, false, 0);
        frame.pack_start(&tabs, true, true, 0);

        paned.pack1(content, true, false);
        paned.pack2(&frame, false, false);

        let this = Rc::new_cyclic(|me| TerminalPanel {
            paned,
            frame,
            tabs,
            header_separator,
            place_label,
            note_label,
            side_button,
            sessions: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            side: Cell::new(side),
            bottom_size: Cell::new(clamp_size(bottom_size)),
            right_size: Cell::new(clamp_size(right_size)),
            placing: Cell::new(false),
            note_gen: Cell::new(0),
            font_scale: Cell::new(1.0),
            close_confirmed: Cell::new(false),
            on_visible: RefCell::new(None),
            on_leave: RefCell::new(None),
            fallback: RefCell::new(Box::new(file_ops::open_terminal)),
            show_failure: RefCell::new(Box::new(|parent, message| {
                util::show_error(parent.as_ref(), tr!("Não foi possível abrir o terminal"), message)
            })),
            shell_override: RefCell::new(None),
            me: me.clone(),
        });
        this.update_side_button();
        this.update_borders();

        let weak = this.me.clone();
        new_tab.connect_clicked(move |b| {
            if let Some(this) = weak.upgrade() {
                let parent = b.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
                this.new_tab(parent);
            }
        });
        let weak = this.me.clone();
        this.side_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                let other = if this.side.get() == Side::Bottom { Side::Right } else { Side::Bottom };
                this.set_side(other);
            }
        });
        let weak = this.me.clone();
        external.connect_clicked(move |b| {
            let Some(this) = weak.upgrade() else { return };
            let dir = this.current_session().and_then(|s| s.cwd()).unwrap_or_else(glib::home_dir);
            let parent = b.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
            (this.fallback.borrow())(parent, &gio::File::for_path(dir));
        });
        let weak = this.me.clone();
        hide.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.hide();
            }
        });

        // Trocar de aba: o cabeçalho mostra a pasta dela e o foco vai junto.
        let weak = this.me.clone();
        this.tabs.connect_switch_page(move |_, _, _| {
            let weak = weak.clone();
            // O Notebook troca de página logo depois deste sinal.
            glib::idle_add_local_once(move || {
                let Some(this) = weak.upgrade() else { return };
                if let Some(s) = this.current_session() {
                    this.place_label.set_text(&s.label.text());
                    this.place_label.set_tooltip_text(s.label.tooltip_text().as_deref());
                    if this.frame.is_visible() {
                        s.term.grab_focus();
                    }
                }
            });
        });

        // Põe o divisor quando o painel aparece; depois, guarda o tamanho
        // que o usuário escolher arrastando.
        let weak = this.me.clone();
        this.paned.connect_size_allocate(move |_, _| {
            let Some(this) = weak.upgrade() else { return };
            if this.placing.get() && this.frame.is_visible() {
                let weak = this.me.clone();
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade() {
                        this.place_divider();
                    }
                });
            }
        });
        let weak = this.me.clone();
        this.paned.connect_position_notify(move |p| {
            let Some(this) = weak.upgrade() else { return };
            if this.placing.get() || !this.frame.is_visible() {
                return;
            }
            let total = this.total();
            if total > 0 {
                let size = clamp_size(total - p.position());
                match this.side.get() {
                    Side::Bottom => this.bottom_size.set(size),
                    Side::Right => this.right_size.set(size),
                }
            }
        });

        // Trocar de tema troca as cores dos terminais junto.
        if let Some(settings) = gtk::Settings::default() {
            let weak = this.me.clone();
            settings.connect_gtk_theme_name_notify(move |_| {
                let Some(this) = weak.upgrade() else { return };
                let weak = this.me.clone();
                // O estilo novo só vale depois que o GTK o recarrega.
                glib::idle_add_local_once(move || {
                    if let (Some(this), Some(vte)) = (weak.upgrade(), vte()) {
                        for s in this.sessions.borrow().iter() {
                            apply_look(vte, &s.term, this.paned.upcast_ref());
                        }
                    }
                });
            });
        }
        this
    }

    pub fn connect_visible(&self, f: impl Fn(bool) + 'static) {
        *self.on_visible.borrow_mut() = Some(Box::new(f));
    }

    /// Chamado quando o foco deve voltar para os arquivos.
    pub fn connect_leave(&self, f: impl Fn() + 'static) {
        *self.on_leave.borrow_mut() = Some(Box::new(f));
    }

    pub fn side(&self) -> Side {
        self.side.get()
    }

    pub fn sizes(&self) -> (i32, i32) {
        (self.bottom_size.get(), self.right_size.get())
    }

    pub fn is_shown(&self) -> bool {
        self.frame.is_visible()
    }

    /// A aba de terminal que está à vista.
    fn current_session(&self) -> Option<Rc<Session>> {
        let page = self.tabs.current_page().and_then(|n| self.tabs.nth_page(Some(n)))?;
        self.sessions.borrow().iter().find(|s| s.page.upcast_ref::<gtk::Widget>() == &page).cloned()
    }

    fn session(&self, id: u64) -> Option<Rc<Session>> {
        self.sessions.borrow().iter().find(|s| s.id == id).cloned()
    }

    fn has_focus(&self) -> bool {
        self.current_session().map(|s| s.term.is_focus()).unwrap_or(false)
    }

    /// F4 / Exibir → Terminal: mostra (começando um shell em `dir`, se ainda
    /// não houver nenhum) ou oculta. Sem VTE, abre a janela de terminal.
    pub fn toggle(&self, dir: &gio::File, parent: Option<gtk::Window>) {
        if self.is_shown() {
            self.hide();
            return;
        }
        let Some(vte) = vte() else {
            (self.fallback.borrow())(parent, dir);
            return;
        };
        if self.sessions.borrow().is_empty() {
            let path = dir.path().filter(|p| dir_enterable(p)).unwrap_or_else(glib::home_dir);
            if !self.start(vte, &path, parent) {
                return;
            }
        }
        self.reveal();
    }

    /// "Abrir no terminal": mostra o painel em `dir`. Nada é digitado em
    /// shell nenhum: volta para uma aba parada no prompt que já esteja nessa
    /// pasta, ou abre uma aba nova já nela.
    pub fn open_at(&self, dir: &gio::File, parent: Option<gtk::Window>) {
        let Some(vte) = vte() else {
            (self.fallback.borrow())(parent, dir);
            return;
        };
        let Some(path) = dir.path() else {
            (self.show_failure.borrow())(parent, tr!("Esta pasta não é local."));
            return;
        };
        if !path.is_dir() {
            (self.show_failure.borrow())(parent, tr!("Esta pasta não existe mais."));
            return;
        }
        if !dir_enterable(&path) {
            (self.show_failure.borrow())(parent, tr!("Você não tem permissão para ver o conteúdo desta pasta."));
            return;
        }
        let same = self
            .sessions
            .borrow()
            .iter()
            .find(|s| s.pid.get() > 0 && s.foreground_job(vte).is_none() && s.cwd().as_deref() == Some(path.as_path()))
            .cloned();
        match same {
            Some(s) => {
                if let Some(n) = self.tabs.page_num(&s.page) {
                    self.tabs.set_current_page(Some(n));
                }
            }
            None => {
                if !self.start(vte, &path, parent) {
                    return;
                }
            }
        }
        self.reveal();
    }

    /// Nova aba de terminal, na pasta da aba atual.
    fn new_tab(&self, parent: Option<gtk::Window>) {
        let Some(vte) = vte() else { return };
        let dir = self.current_session().and_then(|s| s.cwd()).filter(|d| dir_enterable(d)).unwrap_or_else(glib::home_dir);
        if self.start(vte, &dir, parent) {
            self.reveal();
        }
    }

    fn reveal(&self) {
        if !self.frame.is_visible() {
            self.placing.set(true);
            self.frame.show();
            if let Some(f) = self.on_visible.borrow().as_ref() {
                f(true);
            }
        }
        if let Some(s) = self.current_session() {
            s.term.grab_focus();
        }
    }

    pub fn hide(&self) {
        if !self.frame.is_visible() {
            return;
        }
        let had_focus = self.has_focus();
        self.frame.hide();
        if let Some(f) = self.on_visible.borrow().as_ref() {
            f(false);
        }
        if had_focus {
            self.leave();
        }
    }

    fn leave(&self) {
        if let Some(f) = self.on_leave.borrow().as_ref() {
            f();
        }
    }

    fn set_side(&self, side: Side) {
        if self.side.get() == side {
            return;
        }
        let had_focus = self.has_focus();
        self.side.set(side);
        self.placing.set(true);
        self.paned.set_orientation(orientation(side));
        self.update_side_button();
        self.update_borders();
        self.paned.queue_resize();
        if had_focus {
            if let Some(s) = self.current_session() {
                s.term.grab_focus();
            }
        }
    }

    /// Bordas como no resto do Colunas. Embaixo: divisória fina no topo
    /// (a mesma linha de 1 px da barra lateral) e uma linha entre o título e
    /// o texto. À direita: divisória larga e sem a linha.
    fn update_borders(&self) {
        let bottom = self.side.get() == Side::Bottom;
        self.paned.set_wide_handle(!bottom);
        self.header_separator.set_visible(bottom);
    }

    fn update_side_button(&self) {
        let (icon, tip) = match self.side.get() {
            Side::Bottom => ("go-last-symbolic", tr!("Mover para a direita")),
            Side::Right => ("go-bottom-symbolic", tr!("Mover para baixo")),
        };
        self.side_button.set_image(Some(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Menu)));
        self.side_button.set_tooltip_text(Some(tip));
    }

    fn total(&self) -> i32 {
        match self.side.get() {
            Side::Bottom => self.paned.allocated_height(),
            Side::Right => self.paned.allocated_width(),
        }
    }

    fn place_divider(&self) {
        if !self.placing.get() {
            return;
        }
        let total = self.total();
        if total <= 1 {
            return;
        }
        self.placing.set(false);
        let wanted = match self.side.get() {
            Side::Bottom => self.bottom_size.get(),
            Side::Right => self.right_size.get(),
        };
        // Deixa pelo menos 120 px para os arquivos.
        let size = wanted.min(total - 120).max(60);
        self.paned.set_position(total - size);
    }

    /// Pasta de uma aba: no rótulo dela e, se for a atual, no cabeçalho.
    fn set_place(&self, s: &Session, dir: &Path) {
        let shown = util::file_name(&gio::File::for_path(dir));
        let full = dir.to_string_lossy();
        s.label.set_text(&shown);
        s.label.set_tooltip_text(Some(&full));
        if self.current_session().map(|c| c.id == s.id).unwrap_or(false) {
            self.place_label.set_text(&shown);
            self.place_label.set_tooltip_text(Some(&full));
        }
    }

    /// Aviso curto no cabeçalho, que some sozinho.
    fn note(&self, text: &str) {
        let generation = self.note_gen.get() + 1;
        self.note_gen.set(generation);
        self.note_label.set_text(text);
        self.note_label.set_tooltip_text(Some(text));
        let weak = self.me.clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(6), move || {
            if let Some(this) = weak.upgrade() {
                if this.note_gen.get() == generation {
                    this.note_label.set_text("");
                    this.note_label.set_tooltip_text(None);
                }
            }
        });
    }

    /// Começa um shell em `dir`, numa aba nova, e mostra essa aba. Sem um
    /// shell que possa ser executado, abre o terminal do sistema e devolve
    /// `false` (nenhuma aba é criada).
    fn start(&self, vte: &'static Vte, dir: &Path, parent: Option<gtk::Window>) -> bool {
        let shell = match self.shell_override.borrow().clone() {
            Some(s) => Some(s).filter(|s| shell_usable(s)),
            None => user_shell(vte),
        };
        let Some(shell) = shell else {
            (self.fallback.borrow())(parent, &gio::File::for_path(dir));
            return false;
        };

        // SAFETY: vte_terminal_new devolve um widget novo (referência
        // flutuante, que o from_glib_none assume).
        let term: gtk::Widget = unsafe { from_glib_none((vte.terminal_new)()) };
        term.set_hexpand(true);
        term.set_vexpand(true);
        term.set_can_focus(true);
        apply_look(vte, &term, self.paned.upcast_ref());
        // SAFETY: terminal vivo.
        unsafe { (vte.set_font_scale)(term_ptr(&term), self.font_scale.get()) };

        let scrollbar = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&term.property::<gtk::Adjustment>("vadjustment")));
        let page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        page.pack_start(&term, true, true, 0);
        page.pack_start(&scrollbar, false, false, 0);
        page.show_all();

        let drop_ok = drop_supported(&shell);
        let id = self.next_id.get();
        self.next_id.set(id + 1);

        // Rótulo da aba: nome da pasta e ×.
        let label = gtk::Label::new(None);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_width_chars(8);
        label.set_max_width_chars(20);
        let close = flat_button("window-close-symbolic", tr!("Fechar aba (Ctrl+Shift+W)"));
        let tab_label = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tab_label.pack_start(&label, true, true, 0);
        tab_label.pack_start(&close, false, false, 0);
        tab_label.show_all();
        let weak = self.me.clone();
        close.connect_clicked(move |b| {
            if let Some(this) = weak.upgrade() {
                let parent = b.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
                this.close_tab(id, parent);
            }
        });

        let session = Rc::new(Session {
            id,
            term: term.clone(),
            page: page.clone(),
            label,
            pid: Cell::new(0),
            start_dir: dir.to_path_buf(),
            started_at: std::time::Instant::now(),
            place_pending: Cell::new(false),
        });
        self.sessions.borrow_mut().push(session.clone());
        let after = self.tabs.current_page().map(|n| n + 1);
        let n = self.tabs.insert_page(&page, Some(&tab_label), after);
        self.tabs.set_tab_reorderable(&page, true);
        self.tabs.set_show_tabs(self.sessions.borrow().len() > 1);
        self.tabs.set_current_page(Some(n));
        self.close_confirmed.set(false);
        self.set_place(&session, dir);

        // O shell terminou (exit, Ctrl+D): a aba fecha. Se ele morreu logo ao
        // começar e com erro, abre o terminal do sistema na mesma pasta.
        let weak = self.me.clone();
        term.connect_local("child-exited", false, move |args| {
            let status = args.get(1).and_then(|v| v.get::<i32>().ok()).unwrap_or(0);
            let weak = weak.clone();
            // Fora do sinal: o widget que o emitiu vai ser destruído.
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade() {
                    this.child_exited(id, status);
                }
            });
            None
        });

        // `cd` digitado à mão: a aba e o cabeçalho acompanham (lido do
        // /proc, no máximo a cada 400 ms, só quando a tela do terminal muda).
        let weak = self.me.clone();
        term.connect_local("contents-changed", false, move |_| {
            let this = weak.upgrade()?;
            let s = this.session(id)?;
            if !s.place_pending.replace(true) {
                let weak = this.me.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                    let Some(this) = weak.upgrade() else { return };
                    let Some(s) = this.session(id) else { return };
                    s.place_pending.set(false);
                    if let Some(dir) = s.cwd() {
                        this.set_place(&s, &dir);
                    }
                });
            }
            None
        });

        // Soltar arquivos: digita os caminhos (sem Enter). Só "copiar" é
        // aceito: com "mover", a origem do arraste trataria os arquivos
        // como levados para cá.
        term.drag_dest_set(
            gtk::DestDefaults::ALL,
            &[gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 0)],
            gdk::DragAction::COPY,
        );
        let weak = self.me.clone();
        term.connect_drag_data_received(move |term, _, _, _, data, _, _| {
            let Some(this) = weak.upgrade() else { return };
            // Locais sem caminho no disco (ex.: servidor sem GVfs-FUSE) contam como recusados.
            let uris = data.uris();
            let paths: Vec<PathBuf> = uris.iter().filter_map(|u| gio::File::for_uri(u).path()).collect();
            if !drop_ok {
                this.note(tr!("Soltar arquivos no terminal só funciona com bash ou sh."));
                return;
            }
            let (text, mut skipped) = drop_text(&paths);
            skipped += uris.len() - paths.len();
            if !text.is_empty() {
                // SAFETY: terminal vivo; a VTE copia o texto.
                unsafe { (vte.feed_child)(term_ptr(term), text.as_ptr().cast(), text.len() as isize) };
                term.grab_focus();
            }
            if skipped > 0 {
                this.note(&trn!(
                    "{} item não foi inserido (nome com caracteres que o terminal não aceita com segurança ou local sem caminho).",
                    "{} itens não foram inseridos (nomes com caracteres que o terminal não aceita com segurança ou locais sem caminho).",
                    skipped
                ));
            }
        });

        // Botão direito: Copiar, Colar, Selecionar tudo, Nova aba, Fechar aba.
        let weak = self.me.clone();
        term.connect_button_press_event(move |term, event| {
            if event.event_type() != gdk::EventType::ButtonPress || event.button() != 3 {
                return glib::Propagation::Proceed;
            }
            if let Some(this) = weak.upgrade() {
                term.grab_focus();
                this.context_menu(vte, term, id, event);
            }
            glib::Propagation::Stop
        });

        // Comando: o shell, pelo /usr/bin/env, para os programas do
        // terminal receberem o idioma do sistema (e não o escolhido no
        // Colunas, que muda a variável LANGUAGE deste processo).
        let mut argv: Vec<CString> = Vec::new();
        let env = Path::new("/usr/bin/env");
        if env.exists() {
            argv.push(cstring(env.as_os_str()));
            match crate::i18n::original_language() {
                Some(v) => {
                    let mut arg = std::ffi::OsString::from("LANGUAGE=");
                    arg.push(v);
                    argv.push(cstring(&arg));
                }
                None => {
                    argv.push(cstring(OsStr::new("-u")));
                    argv.push(cstring(OsStr::new("LANGUAGE")));
                }
            }
        }
        argv.push(cstring(shell.as_os_str()));
        let mut argv_ptrs: Vec<*mut c_char> = argv.iter().map(|a| a.as_ptr() as *mut c_char).collect();
        argv_ptrs.push(std::ptr::null_mut());
        let cwd = cstring(dir.as_os_str());

        let data = Box::into_raw(Box::new((self.me.clone(), id, parent)));
        // SAFETY: a VTE copia argv e a pasta antes de voltar; `data` é
        // devolvido em `spawned`, chamado uma única vez (também em erro).
        unsafe {
            (vte.spawn_async)(
                term_ptr(&term),
                0,
                cwd.as_ptr(),
                argv_ptrs.as_mut_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                10_000, // ms: um início travado vira falha (e plano B)
                std::ptr::null_mut(),
                Some(spawned),
                data.cast(),
            );
        }
        true
    }

    fn context_menu(&self, vte: &'static Vte, term: &gtk::Widget, id: u64, event: &gdk::EventButton) {
        let menu = gtk::Menu::new();
        let raw = term_ptr(term);
        // SAFETY: terminal vivo.
        let has_selection = unsafe { (vte.get_has_selection)(raw) } != glib::ffi::GFALSE;
        let add = |label: &str, sensitive: bool, f: Box<dyn Fn()>| {
            let item = gtk::MenuItem::with_label(label);
            item.set_sensitive(sensitive);
            item.connect_activate(move |_| f());
            menu.append(&item);
        };
        let t = term.clone();
        add(tr!("Copiar"), has_selection, Box::new(move || unsafe { (vte.copy_clipboard_format)(term_ptr(&t), FORMAT_TEXT) }));
        let t = term.clone();
        add(tr!("Colar"), true, Box::new(move || unsafe { (vte.paste_clipboard)(term_ptr(&t)) }));
        menu.append(&gtk::SeparatorMenuItem::new());
        let t = term.clone();
        add(tr!("Selecionar tudo"), true, Box::new(move || unsafe { (vte.select_all)(term_ptr(&t)) }));
        menu.append(&gtk::SeparatorMenuItem::new());
        let parent = term.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
        let (weak, p) = (self.me.clone(), parent.clone());
        add(tr!("Nova aba"), true, Box::new(move || {
            if let Some(this) = weak.upgrade() {
                this.new_tab(p.clone());
            }
        }));
        let weak = self.me.clone();
        add(tr!("Fechar aba"), true, Box::new(move || {
            if let Some(this) = weak.upgrade() {
                this.close_tab(id, parent.clone());
            }
        }));
        menu.show_all();
        menu.set_attach_widget(Some(term));
        menu.popup_at_pointer(Some(event));
    }

    /// Fecha uma aba pelo × / Ctrl+Shift+W / menu. Com um programa rodando
    /// nela, pergunta antes.
    fn close_tab(&self, id: u64, parent: Option<gtk::Window>) {
        let Some(s) = self.session(id) else { return };
        let Some(program) = vte().and_then(|vte| s.running_program(vte)) else {
            self.end_session(id);
            return;
        };
        let primary = if program.is_empty() {
            tr!("Um programa ainda está rodando no terminal").to_string()
        } else {
            tr!("O terminal ainda está rodando “{}”", program)
        };
        let dialog = gtk::MessageDialog::new(
            util::live_parent(parent.as_ref()),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            &primary,
        );
        dialog.set_secondary_text(Some(tr!("Fechar a aba encerra esse programa.")));
        let close = dialog.add_button(tr!("Fechar a aba"), gtk::ResponseType::Accept);
        close.style_context().add_class("destructive-action");
        dialog.add_button(tr!("Não fechar"), gtk::ResponseType::Cancel);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let weak = self.me.clone();
        dialog.connect_response(move |d, response| {
            // destroy (e não close): fechar pelo X também chega aqui.
            unsafe { d.destroy() };
            if response == gtk::ResponseType::Accept {
                if let Some(this) = weak.upgrade() {
                    this.end_session(id);
                }
            }
        });
        dialog.show();
    }

    /// Tira a aba (o shell, se ainda estiver vivo, recebe SIGHUP quando o
    /// terminal é destruído). Sem abas, o painel some.
    fn end_session(&self, id: u64) {
        let Some(s) = self.session(id) else { return };
        let had_focus = self.has_focus();
        self.sessions.borrow_mut().retain(|x| x.id != id);
        if let Some(n) = self.tabs.page_num(&s.page) {
            self.tabs.remove_page(Some(n));
        }
        // SAFETY: a página saiu do Notebook e não é mais usada.
        unsafe { s.page.destroy() };
        let left = self.sessions.borrow().len();
        self.tabs.set_show_tabs(left > 1);
        if left > 0 {
            if had_focus {
                if let Some(c) = self.current_session() {
                    c.term.grab_focus();
                }
            }
            return;
        }
        self.place_label.set_text("");
        self.place_label.set_tooltip_text(None);
        if self.frame.is_visible() {
            self.frame.hide();
            if let Some(f) = self.on_visible.borrow().as_ref() {
                f(false);
            }
        }
        if had_focus {
            self.leave();
        }
    }

    fn spawn_finished(&self, id: u64, result: Result<i32, String>, parent: Option<gtk::Window>) {
        let Some(s) = self.session(id) else { return };
        match result {
            Ok(pid) => s.pid.set(pid),
            Err(_) => {
                // O integrado falhou (PTY, pasta...): terminal do sistema na
                // mesma pasta, uma vez só. A aba que falhou sai antes.
                self.end_session(id);
                (self.fallback.borrow())(parent, &gio::File::for_path(&s.start_dir));
            }
        }
    }

    fn child_exited(&self, id: u64, status: i32) {
        let Some(s) = self.session(id) else { return };
        let failed = died_at_start(s.started_at.elapsed(), status);
        self.end_session(id);
        if failed {
            let parent = self.paned.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
            (self.fallback.borrow())(parent, &gio::File::for_path(&s.start_dir));
        }
    }

    /// Teclas com o foco no terminal. `Some` quando o terminal cuidou delas
    /// (os atalhos da janela não rodam).
    pub fn handle_key(&self, window: &gtk::Window, event: &gdk::EventKey) -> Option<glib::Propagation> {
        use gdk::keys::constants as key;
        let s = self.current_session().filter(|s| s.term.is_focus())?;
        let vte = vte()?;
        let mods = event.state()
            & (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::MOD1_MASK | gdk::ModifierType::SUPER_MASK);
        let k = event.keyval();
        let ctrl = gdk::ModifierType::CONTROL_MASK;
        let ctrl_shift = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let raw = term_ptr(&s.term);
        if mods == ctrl_shift && matches!(k, key::C | key::c) {
            // SAFETY: terminal vivo.
            unsafe {
                if (vte.get_has_selection)(raw) != glib::ffi::GFALSE {
                    (vte.copy_clipboard_format)(raw, FORMAT_TEXT);
                }
            }
            return Some(glib::Propagation::Stop);
        }
        if mods == ctrl_shift && matches!(k, key::V | key::v) {
            // SAFETY: terminal vivo.
            unsafe { (vte.paste_clipboard)(raw) };
            return Some(glib::Propagation::Stop);
        }
        // Abas, com as teclas do GNOME Terminal.
        if mods == ctrl_shift && matches!(k, key::T | key::t) {
            self.new_tab(Some(window.clone()));
            return Some(glib::Propagation::Stop);
        }
        if mods == ctrl_shift && matches!(k, key::W | key::w) {
            self.close_tab(s.id, Some(window.clone()));
            return Some(glib::Propagation::Stop);
        }
        // Com uma aba só, Ctrl+PageUp/PageDown continuam indo para o programa.
        let n = self.tabs.n_pages();
        if mods == ctrl && n > 1 && matches!(k, key::Page_Up | key::Page_Down) {
            let current = self.tabs.current_page().unwrap_or(0);
            let next = if k == key::Page_Down { (current + 1) % n } else { (current + n - 1) % n };
            self.tabs.set_current_page(Some(next));
            return Some(glib::Propagation::Stop);
        }
        // Zoom do texto, como no GNOME Terminal. Ctrl+Shift+_ (desfazer do
        // shell) continua indo para o terminal.
        let zoom = if (mods == ctrl || mods == ctrl_shift) && matches!(k, key::plus | key::KP_Add)
            || mods == ctrl && k == key::equal
        {
            Some(zoom_step(self.font_scale.get(), true))
        } else if mods == ctrl && matches!(k, key::minus | key::KP_Subtract) {
            Some(zoom_step(self.font_scale.get(), false))
        } else if mods == ctrl && matches!(k, key::_0 | key::KP_0) {
            Some(1.0)
        } else {
            None
        };
        if let Some(scale) = zoom {
            self.font_scale.set(scale);
            for t in self.sessions.borrow().iter() {
                // SAFETY: terminais vivos.
                unsafe { (vte.set_font_scale)(term_ptr(&t.term), scale) };
            }
            self.note(&tr!("Texto em {}%", (scale * 100.0).round() as i64));
            return Some(glib::Propagation::Stop);
        }
        // A tecla de mostrar/ocultar o terminal (F4, ou a que o usuário escolheu).
        if crate::keymap::matches("win.terminal", event) && s.pid.get() > 0 && s.foreground_job(vte).is_none() {
            self.hide();
            return Some(glib::Propagation::Stop);
        }
        // Todo o resto vai direto para o terminal, sem passar pelos atalhos
        // da janela.
        window.propagate_key_event(event);
        Some(glib::Propagation::Stop)
    }

    /// Fechar a janela: se há programas rodando em alguma aba de terminal,
    /// pergunta. `true` = a pergunta foi feita (não fechar agora).
    /// Programas rodando nas abas do terminal (nome vazio se não souber).
    pub fn running_programs(&self) -> Vec<String> {
        let Some(vte) = vte() else { return Vec::new() };
        self.sessions.borrow().iter().filter_map(|s| s.running_program(vte)).collect()
    }

    pub fn ask_before_close(&self, window: &gtk::ApplicationWindow) -> bool {
        // Vale só para o fechamento que foi confirmado.
        if self.close_confirmed.replace(false) {
            return false;
        }
        let programs = self.running_programs();
        let primary = match programs.as_slice() {
            [] => return false,
            [one] if one.is_empty() => tr!("Um programa ainda está rodando no terminal").to_string(),
            [one] => tr!("O terminal ainda está rodando “{}”", one),
            many => trn!(
                "{} programa ainda está rodando nas abas do terminal",
                "{} programas ainda estão rodando nas abas do terminal",
                many.len()
            ),
        };
        let mut secondary = String::new();
        if programs.len() > 1 {
            let names: Vec<String> = programs.iter().filter(|p| !p.is_empty()).take(5).map(|p| format!("• {p}")).collect();
            if !names.is_empty() {
                secondary.push_str(&names.join("\n"));
                secondary.push_str("\n\n");
            }
        }
        secondary.push_str(tr!("Fechar a janela encerra esse programa."));
        let dialog = gtk::MessageDialog::new(
            Some(window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            &primary,
        );
        dialog.set_secondary_text(Some(&secondary));
        let close = dialog.add_button(tr!("Fechar mesmo assim"), gtk::ResponseType::Accept);
        close.style_context().add_class("destructive-action");
        dialog.add_button(tr!("Não fechar"), gtk::ResponseType::Cancel);
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let window = window.clone();
        let weak = self.me.clone();
        dialog.connect_response(move |d, response| {
            // destroy (e não close): fechar pelo X também chega aqui.
            unsafe { d.destroy() };
            if response == gtk::ResponseType::Accept {
                if let Some(this) = weak.upgrade() {
                    this.close_confirmed.set(true);
                }
                window.close();
            }
        });
        dialog.show();
        true
    }
}

fn flat_button(icon: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Menu);
    b.set_relief(gtk::ReliefStyle::None);
    if !tip.is_empty() {
        b.set_tooltip_text(Some(tip));
    }
    b.set_focus_on_click(false);
    b
}

unsafe extern "C" fn spawned(_term: *mut c_void, pid: c_int, error: *mut glib::ffi::GError, data: *mut c_void) {
    // SAFETY: `data` veio de Box::into_raw em `start` e só chega aqui uma vez.
    let data = unsafe { Box::from_raw(data as *mut (Weak<TerminalPanel>, u64, Option<gtk::Window>)) };
    let (weak, id, parent) = *data;
    let result = if error.is_null() {
        Ok(pid)
    } else {
        // SAFETY: o GError é da VTE e vale durante a chamada.
        let message = unsafe {
            let m = (*error).message;
            if m.is_null() { String::new() } else { CStr::from_ptr(m).to_string_lossy().into_owned() }
        };
        Err(message)
    };
    if let Some(this) = weak.upgrade() {
        this.spawn_finished(id, result, parent);
    }
}

fn orientation(side: Side) -> gtk::Orientation {
    match side {
        Side::Bottom => gtk::Orientation::Vertical,
        Side::Right => gtk::Orientation::Horizontal,
    }
}

fn cstring(s: &OsStr) -> CString {
    // Caminhos e argumentos do sistema não têm \0 no meio; se tiverem, o
    // texto é cortado ali (nunca passa um ponteiro inválido).
    let bytes = s.as_bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspas_simples() {
        assert_eq!(quote_path(Path::new("/home/ana/Documentos")).unwrap(), "'/home/ana/Documentos'");
        assert_eq!(quote_path(Path::new("/tmp/a b;rm -rf ~ $(x) `y` &")).unwrap(), "'/tmp/a b;rm -rf ~ $(x) `y` &'");
        assert_eq!(quote_path(Path::new("/tmp/it's")).unwrap(), r"'/tmp/it'\''s'");
        assert_eq!(quote_path(Path::new(r"/tmp/a\b")).unwrap(), r"'/tmp/a\b'");
    }

    #[test]
    fn aspas_recusam_controle_relativo_e_nao_utf8() {
        assert!(quote_path(Path::new("/tmp/a\nrm -rf ~")).is_none());
        assert!(quote_path(Path::new("/tmp/a\rb")).is_none());
        assert!(quote_path(Path::new("/tmp/a\u{1b}[2J")).is_none());
        assert!(quote_path(Path::new("/tmp/a\u{7f}")).is_none());
        assert!(quote_path(Path::new("/tmp/a\u{9b}")).is_none()); // C1
        assert!(quote_path(Path::new("-P")).is_none());
        assert!(quote_path(Path::new("pasta")).is_none());
        assert!(quote_path(Path::new(OsStr::from_bytes(b"/tmp/\xff"))).is_none());
    }

    #[test]
    fn shell_precisa_ser_executavel() {
        let dir = scratch("shell");
        let script = dir.join("meu-shell");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!shell_usable(&script), "arquivo sem permissão de execução");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(shell_usable(&script));
        assert!(!shell_usable(&dir), "pasta não é shell");
        assert!(!shell_usable(&dir.join("nao-existe")));
        assert!(!shell_usable(Path::new("bash")), "caminho relativo");
        assert!(shell_usable(Path::new("/bin/bash")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn soltar_so_em_shells_provados() {
        for ok in ["/bin/bash", "/usr/bin/bash", "/bin/sh", "/bin/dash"] {
            assert!(drop_supported(Path::new(ok)), "{ok}");
        }
        for no in ["/usr/bin/fish", "/bin/zsh", "/bin/tcsh", "/bin/csh", "/usr/bin/nu", "/bin/bash-x"] {
            assert!(!drop_supported(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn morrer_ao_comecar_e_falha() {
        use std::time::Duration;
        assert!(died_at_start(Duration::from_millis(100), 1 << 8));
        assert!(died_at_start(Duration::from_millis(100), 127 << 8));
        assert!(!died_at_start(Duration::from_millis(100), 0), "exit 0 logo no início é normal");
        assert!(!died_at_start(Duration::from_secs(30), 1 << 8), "exit 1 depois de usar é normal");
    }

    #[test]
    fn soltar_varios_caminhos() {
        let paths = vec![PathBuf::from("/home/ana/foto 1.jpg"), PathBuf::from("/tmp/it's;rm -rf ~")];
        let (text, skipped) = drop_text(&paths);
        assert_eq!(text, r"'/home/ana/foto 1.jpg' '/tmp/it'\''s;rm -rf ~' ");
        assert_eq!(skipped, 0);
    }

    #[test]
    fn soltar_nunca_executa() {
        // Quebra de linha no nome executaria o comando: o caminho fica de fora.
        let paths = vec![PathBuf::from("/tmp/a\nrm -rf ~"), PathBuf::from("/tmp/ok")];
        let (text, skipped) = drop_text(&paths);
        assert_eq!(text, "'/tmp/ok' ");
        assert_eq!(skipped, 1);
        assert!(!text.contains('\n') && !text.contains('\r'));
        assert_eq!(drop_text(&[]), (String::new(), 0));
    }

    #[test]
    fn zoom_em_degraus() {
        assert_eq!(zoom_step(1.0, true), 1.2);
        assert_eq!(zoom_step(1.2, false), 1.0);
        assert_eq!(zoom_step(1.0, false), 0.8333333);
        // Nas pontas, fica onde está.
        assert_eq!(zoom_step(2.985984, true), 2.985984);
        assert_eq!(zoom_step(0.5787037, false), 0.5787037);
        // Volta e meia não acumula erro: 5 para cima e 5 para baixo = 1,0.
        let mut z = 1.0;
        for _ in 0..5 { z = zoom_step(z, true); }
        for _ in 0..5 { z = zoom_step(z, false); }
        assert_eq!(z, 1.0);
    }

    #[test]
    fn id_do_perfil() {
        assert!(valid_profile_id("b1dcc9dd-5262-4d8d-a863-c897e6d979b9"));
        assert!(!valid_profile_id(""));
        assert!(!valid_profile_id("../x"));
        assert!(!valid_profile_id("abc/def"));
    }

    #[test]
    fn historico_tem_teto() {
        assert_eq!(scrollback_lines(10_000, false), 10_000);
        assert_eq!(scrollback_lines(10_000, true), 100_000);
        assert_eq!(scrollback_lines(5_000_000, false), 100_000);
        assert_eq!(scrollback_lines(-1, false), 0);
    }

    #[test]
    fn lado_ida_e_volta() {
        assert_eq!(Side::from_id(Side::Right.id()), Side::Right);
        assert_eq!(Side::from_id(Side::Bottom.id()), Side::Bottom);
        assert_eq!(Side::from_id("qualquer"), Side::Bottom);
    }

    #[test]
    fn cstring_corta_no_nulo() {
        assert_eq!(cstring(OsStr::from_bytes(b"/bin/sh")).as_bytes(), b"/bin/sh");
        assert_eq!(cstring(OsStr::from_bytes(b"/bin\0/sh")).as_bytes(), b"/bin");
    }

    // ------------------------------------------------------------------
    // Testes com processos de verdade (shell, PTY, VTE)
    // ------------------------------------------------------------------

    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Nomes que executariam algo se o shell os lesse sem aspas. Cada um,
    /// se executado, cria um arquivo-sentinela em `dir`.
    fn hostile_names(dir: &Path) -> Vec<PathBuf> {
        let c = |n: &str| dir.join(n).to_string_lossy().into_owned();
        vec![
            dir.join(format!("a b;touch {}", c("S1"))),
            dir.join(format!("$(touch {})", c("S2"))),
            dir.join(format!("`touch {}`", c("S3"))),
            dir.join(format!("it's'; touch {} #", c("S4"))),
            dir.join(format!("\"; touch {}; echo \"", c("S5"))),
            dir.join("x !! !-1 \\ * ? ~ & | > < {a,b} %"),
            dir.join("ação ünïcode ☃"),
        ]
    }

    fn sentinels(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|r| r.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('S') && n.len() == 2).collect())
            .unwrap_or_default()
    }

    /// Roda `shell` interativo num PTY, digita `typed` e devolve a saída.
    fn run_in_pty(shell: &str, args: &[&str], typed: &str) -> String {
        let prog = CString::new(shell).unwrap();
        let cargs: Vec<CString> = std::iter::once(shell).chain(args.iter().copied()).map(|a| CString::new(a).unwrap()).collect();
        let mut argv: Vec<*const c_char> = cargs.iter().map(|a| a.as_ptr()).collect();
        argv.push(std::ptr::null());
        let env_ps1 = CString::new("PS1=$ ").unwrap();
        let env_path = CString::new("PATH=/usr/bin:/bin").unwrap();
        let env_lang = CString::new("LANG=C.UTF-8").unwrap();
        let envp: [*const c_char; 4] = [env_ps1.as_ptr(), env_path.as_ptr(), env_lang.as_ptr(), std::ptr::null()];
        let mut master: c_int = -1;
        // SAFETY: tudo o que o filho usa foi preparado antes do fork; ele só
        // chama execve (ou _exit).
        let pid = unsafe { libc::forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
        assert!(pid >= 0, "forkpty falhou");
        if pid == 0 {
            unsafe {
                libc::execve(prog.as_ptr(), argv.as_ptr(), envp.as_ptr());
                libc::_exit(127);
            }
        }
        let bytes = typed.as_bytes();
        let mut written = 0;
        while written < bytes.len() {
            let n = unsafe { libc::write(master, bytes[written..].as_ptr().cast(), bytes.len() - written) };
            assert!(n > 0, "escrever no PTY falhou");
            written += n as usize;
        }
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut fds = libc::pollfd { fd: master, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut fds, 1, 200) };
            if r > 0 {
                let mut buf = [0u8; 4096];
                let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break; // o shell saiu (EIO no mestre)
                }
                out.extend_from_slice(&buf[..n as usize]);
            }
            assert!(Instant::now() < deadline, "o shell não terminou: {}", String::from_utf8_lossy(&out));
        }
        let mut status = 0;
        unsafe {
            libc::waitpid(pid, &mut status, 0);
            libc::close(master);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn soltar_no_shell_interativo_nao_executa_nada() {
        let dir = scratch("soltar");
        let paths = hostile_names(&dir);
        for (shell, args) in [("/bin/bash", vec!["--norc", "--noprofile", "-i"]), ("/bin/dash", vec!["-i"])] {
            assert!(Path::new(shell).exists(), "{shell} não está instalado");
            let (text, skipped) = drop_text(&paths);
            assert_eq!(skipped, 0);
            // O que o usuário faria: digitar o comando, soltar os arquivos, Enter.
            let typed = format!("printf '<%s>\\n' {text}\nexit\n");
            let out = run_in_pty(shell, &args, &typed);
            for p in &paths {
                let expected = format!("<{}>", p.display());
                assert!(out.contains(&expected), "{shell}: {expected:?} não chegou como um argumento só:\n{out}");
            }
            assert!(sentinels(&dir).is_empty(), "{shell} executou algo: {:?}", sentinels(&dir));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Estado do processo em /proc (R, S, Z...), `None` se ele não existe mais.
    fn proc_state(pid: i32) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?.1.trim_start().chars().next()
    }

    /// Terminou e foi recolhido (nem vivo, nem zumbi).
    fn gone(pid: i32) -> bool {
        proc_state(pid).is_none()
    }

    fn pump_until(mut cond: impl FnMut() -> bool, secs: u64) -> bool {
        let ctx = glib::MainContext::default();
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            while ctx.iteration(false) {}
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        while ctx.iteration(false) {}
        cond()
    }

    fn pids(panel: &TerminalPanel) -> Vec<i32> {
        panel.sessions.borrow().iter().map(|s| s.pid.get()).collect()
    }

    fn started(panel: &TerminalPanel) -> bool {
        let p = pids(panel);
        !p.is_empty() && p.iter().all(|&x| x > 0)
    }

    /// Roda `integracao_vte_shell_pty_processo` num processo só dele: o GTK
    /// é de uma thread só e o passo 8b baixa o limite de arquivos abertos do
    /// processo, o que atrapalharia os testes que rodam em paralelo.
    #[test]
    fn integracao_vte_shell_pty() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "terminal::tests::integracao_vte_shell_pty_processo", "--ignored", "--test-threads=1", "--nocapture"])
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "a integração falhou:\n{text}");
        // Garante que o teste rodou de fato (e não foi filtrado sem querer).
        assert!(text.contains("1 passed"), "a integração não rodou:\n{text}");
    }

    /// Tudo que usa GTK, VTE, shell e PTY de verdade. Janela fora da tela:
    /// nada aparece no desktop. Não roda sozinho na suíte (é chamado por
    /// `integracao_vte_shell_pty`, num processo separado).
    #[test]
    #[ignore = "roda num processo separado, chamado por integracao_vte_shell_pty"]
    fn integracao_vte_shell_pty_processo() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let vte = vte().expect("este teste precisa da libvte-2.91");
        let tmp = scratch("vte");

        let content = gtk::Label::new(None);
        let panel = TerminalPanel::new(&content, Side::Bottom, 200, 400);
        let window = gtk::OffscreenWindow::new();
        window.set_default_size(900, 700);
        window.add(&panel.paned);
        window.show_all();
        let fallbacks: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
        let failures: Rc<RefCell<Vec<String>>> = Rc::default();
        let f = fallbacks.clone();
        *panel.fallback.borrow_mut() = Box::new(move |_, dir| f.borrow_mut().push(dir.path().unwrap()));
        let f = failures.clone();
        *panel.show_failure.borrow_mut() = Box::new(move |_, m| f.borrow_mut().push(m.to_string()));
        let bash = PathBuf::from("/bin/bash");
        *panel.shell_override.borrow_mut() = Some(bash.clone());

        // 1. Pasta com nome hostil: o shell começa nela e nada é executado.
        let hostile = hostile_names(&tmp).remove(0);
        std::fs::create_dir_all(&hostile).unwrap();
        panel.open_at(&gio::File::for_path(&hostile), None);
        assert!(pump_until(|| started(&panel), 10), "o shell não começou");
        let first = panel.current_session().unwrap();
        assert!(pump_until(|| first.cwd().as_deref() == Some(hostile.as_path()), 5), "cwd errado: {:?}", first.cwd());
        assert!(sentinels(&tmp).is_empty(), "algo foi executado: {:?}", sentinels(&tmp));
        assert!(fallbacks.borrow().is_empty() && failures.borrow().is_empty());

        // 2. "Abrir no terminal" em outra pasta com o shell ocioso: nada é
        //    digitado no shell que já existe; abre uma aba nova na pasta.
        let other = tmp.join("outra");
        std::fs::create_dir_all(&other).unwrap();
        pump_until(|| false, 1); // deixa o bash chegar ao prompt
        panel.open_at(&gio::File::for_path(&other), None);
        assert!(pump_until(|| started(&panel) && panel.sessions.borrow().len() == 2, 10), "não abriu aba nova");
        pump_until(|| false, 1);
        assert_eq!(first.cwd().as_deref(), Some(hostile.as_path()), "algo foi digitado no shell existente");
        let second = panel.current_session().unwrap();
        assert_eq!(second.cwd().as_deref(), Some(other.as_path()));

        // 3. Mesma pasta de uma aba existente: volta para ela, sem aba nova.
        panel.open_at(&gio::File::for_path(&hostile), None);
        pump_until(|| false, 1);
        assert_eq!(panel.sessions.borrow().len(), 2);
        assert_eq!(panel.current_session().unwrap().id, first.id);

        // 4. Mudar de lado, ocultar e mostrar não perdem as sessões.
        let before = pids(&panel);
        panel.set_side(Side::Right);
        pump_until(|| false, 1);
        panel.hide();
        pump_until(|| false, 1);
        panel.toggle(&gio::File::for_path(&tmp), None);
        pump_until(|| false, 1);
        panel.set_side(Side::Bottom);
        pump_until(|| false, 1);
        assert_eq!(pids(&panel), before);
        assert!(before.iter().all(|&p| proc_state(p).is_some_and(|s| s != 'Z')), "um shell morreu");

        // 5. Fechar uma aba com um programa rodando: o shell e o programa
        //    terminam e são recolhidos (sem órfãos nem zumbis).
        let text = "sleep 1000\r";
        unsafe { (vte.feed_child)(term_ptr(&second.term), text.as_ptr().cast(), text.len() as isize) };
        assert!(pump_until(|| second.foreground_job(vte).is_some(), 5), "o sleep não começou");
        let sleep_pid = second.foreground_job(vte).unwrap();
        let shell_pid = second.pid.get();
        panel.end_session(second.id);
        drop(second);
        assert!(pump_until(|| gone(shell_pid) && gone(sleep_pid), 10),
            "sobrou processo: shell {:?}, sleep {:?}", proc_state(shell_pid), proc_state(sleep_pid));

        // 6. Shell inválido (arquivo sem permissão de execução): terminal do
        //    sistema na mesma pasta, uma vez só, sem aba sobrando.
        let not_exec = tmp.join("nao-executavel");
        std::fs::write(&not_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&not_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        *panel.shell_override.borrow_mut() = Some(not_exec);
        let target = tmp.join("alvo");
        std::fs::create_dir_all(&target).unwrap();
        let n = panel.sessions.borrow().len();
        panel.open_at(&gio::File::for_path(&target), None);
        pump_until(|| false, 3);
        assert_eq!(*fallbacks.borrow(), vec![target.clone()], "shell inválido devia abrir o terminal do sistema");
        assert_eq!(panel.sessions.borrow().len(), n, "ficou aba do shell inválido");

        // 7. Shell que morre logo ao começar (/bin/false): idem.
        fallbacks.borrow_mut().clear();
        *panel.shell_override.borrow_mut() = Some(PathBuf::from("/bin/false"));
        panel.open_at(&gio::File::for_path(&target), None);
        pump_until(|| false, 3);
        assert_eq!(*fallbacks.borrow(), vec![target.clone()], "shell que morre na hora devia abrir o terminal do sistema");
        assert_eq!(panel.sessions.borrow().len(), n);

        // 8a. Pasta sem permissão de entrar: avisa, sem terminal nenhum (a VTE
        //     abriria o shell em outra pasta sem avisar).
        fallbacks.borrow_mut().clear();
        *panel.shell_override.borrow_mut() = Some(bash.clone());
        let locked = tmp.join("trancada");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        panel.open_at(&gio::File::for_path(&locked), None);
        pump_until(|| false, 2);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(fallbacks.borrow().is_empty(), "o terminal do sistema também não entraria na pasta");
        assert_eq!(failures.borrow().len(), 1, "devia avisar");
        assert_eq!(panel.sessions.borrow().len(), n, "abriu um shell em outra pasta");
        failures.borrow_mut().clear();

        // 8b. PTY indisponível (sem descritores livres para abrir /dev/ptmx):
        //     terminal do sistema na mesma pasta, uma vez só, sem erro junto.
        let open_fds = std::fs::read_dir("/proc/self/fd").unwrap().count() as u64;
        let mut old = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut old) };
        let highest = std::fs::read_dir("/proc/self/fd").unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u64>().ok()).max().unwrap();
        let tight = libc::rlimit { rlim_cur: highest.max(open_fds) + 1, rlim_max: old.rlim_max };
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &tight) };
        // O limite só barra descritores acima do maior aberto. Se uma thread
        // do GLib fechou um descritor mais baixo, sobra um buraco e o
        // /dev/ptmx abriria nele. Ocupamos todos os livres até o limite
        // (o teste falhava às vezes na suíte completa por causa disso).
        let mut fillers = Vec::new();
        while fillers.len() < 100_000 {
            match std::fs::File::open("/dev/null") {
                Ok(f) => fillers.push(f),
                Err(_) => break,
            }
        }
        panel.open_at(&gio::File::for_path(&target), None);
        drop(fillers);
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &old) };
        pump_until(|| !fallbacks.borrow().is_empty(), 5);
        pump_until(|| false, 1);
        assert_eq!(*fallbacks.borrow(), vec![target.clone()], "PTY indisponível devia abrir o terminal do sistema");
        assert_eq!(panel.sessions.borrow().len(), n, "ficou aba sem PTY");
        assert!(failures.borrow().is_empty(), "não devia mostrar erro e abrir o terminal do sistema juntos");

        // 9. Pasta que não existe: avisa, sem terminal nenhum (o do sistema
        //    também não abriria nela).
        fallbacks.borrow_mut().clear();
        panel.open_at(&gio::File::for_path(tmp.join("nao-existe")), None);
        pump_until(|| false, 2);
        assert!(fallbacks.borrow().is_empty());
        assert_eq!(failures.borrow().len(), 1);
        assert_eq!(panel.sessions.borrow().len(), n);

        // 10. Fechar a janela (o app): todos os shells terminam e são recolhidos.
        let remaining = pids(&panel);
        assert!(!remaining.is_empty());
        unsafe { window.destroy() };
        drop(first);
        drop(panel);
        assert!(pump_until(|| remaining.iter().all(|&p| gone(p)), 10),
            "sobrou shell: {:?}", remaining.iter().map(|&p| (p, proc_state(p))).collect::<Vec<_>>());

        let _ = std::fs::remove_dir_all(&tmp);
    }

}
