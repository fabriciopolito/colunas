//! Atalhos de teclado: a fonte única de todos os atalhos que o usuário pode
//! mudar (Ajuda → Atalhos de teclado).
//!
//! Daqui saem:
//! - os atalhos registrados no GTK (`init`/`apply`), que os menus da barra
//!   mostram sozinhos;
//! - as teclas tratadas dentro das listas (`list_action`), usadas por
//!   `item_view::handle_operation_keys`;
//! - o texto dos atalhos nos menus de contexto, na barra de menus, na paleta,
//!   nas dicas dos botões e nas mensagens (`menu_accel`, `label`, `tooltip`,
//!   `hint`), refeitos quando um atalho muda (`watch`);
//! - a janela de atalhos (`shortcuts.rs`).
//!
//! Os atalhos mudados ficam em `[atalhos]` no colunas.ini (só os que diferem
//! do padrão). Ao carregar, uma linha inválida ou em conflito é ignorada e a
//! ação volta ao padrão.
//!
//! Ficam fixos (não estão aqui): as teclas do terminal embutido, as
//! etiquetas 1 a 7 (Ctrl+Alt+1…7), Ctrl+↑/↓ e as setas das listas, e as
//! teclas das janelas à parte (editor, diferenças, etiquetas).

use std::cell::RefCell;
use std::collections::HashMap;

use gtk::gdk::{self, ModifierType};
use gtk::glib;
use gtk::glib::translate::{FromGlibPtrFull, IntoGlib, ToGlibPtr};
use gtk::prelude::*;

/// Onde a tecla é tratada.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// Atalho da janela, registrado no GTK: vale em toda a janela, inclusive
    /// com o foco num campo de texto.
    Window,
    /// Tecla tratada dentro das listas (Enter, Delete, Ctrl+C...), para não
    /// atrapalhar os campos de texto.
    List,
}

/// Grupos da janela de atalhos, na ordem em que aparecem.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Windows,
    Navigation,
    Files,
    View,
    Terminal,
    Tags,
    Help,
}

impl Group {
    pub const ALL: [Group; 7] =
        [Group::Windows, Group::Navigation, Group::Files, Group::View, Group::Terminal, Group::Tags, Group::Help];

    pub fn title(self) -> &'static str {
        match self {
            Group::Windows => tr!("Janelas e abas"),
            Group::Navigation => tr!("Navegação"),
            Group::Files => tr!("Arquivos"),
            Group::View => tr!("Exibição"),
            Group::Terminal => tr!("Terminal"),
            Group::Tags => tr!("Etiquetas"),
            Group::Help => tr!("Ajuda"),
        }
    }
}

/// Uma ação com atalho que o usuário pode mudar.
pub struct Entry {
    /// Nome em `[atalhos]` no colunas.ini.
    pub id: &'static str,
    /// Ação do GTK ("win.copy", "win.view-mode::icons").
    pub action: &'static str,
    /// Nome mostrado (marcado com `n_!`; traduzido com `title()`).
    label: &'static str,
    pub group: Group,
    pub scope: Scope,
    /// Teclas padrão, no formato do GTK. A primeira aparece nos menus.
    keys: &'static [&'static str],
    /// Variantes que valem junto do padrão, mas não aparecem (teclado
    /// numérico, Shift+Tab como ISO_Left_Tab...).
    extra: &'static [&'static str],
}

impl Entry {
    pub fn title(&self) -> &'static str {
        crate::i18n::tr(self.label)
    }

    pub fn default_keys(&self) -> &'static [&'static str] {
        self.keys
    }
}

macro_rules! entry {
    ($id:literal, $action:literal, $label:expr, $group:ident, $scope:ident, [$($k:literal),*]) => {
        entry!($id, $action, $label, $group, $scope, [$($k),*], [])
    };
    ($id:literal, $action:literal, $label:expr, $group:ident, $scope:ident, [$($k:literal),*], [$($x:literal),*]) => {
        Entry {
            id: $id,
            action: $action,
            label: $label,
            group: Group::$group,
            scope: Scope::$scope,
            keys: &[$($k),*],
            extra: &[$($x),*],
        }
    };
}

/// Todos os atalhos que podem mudar, com os padrões do Colunas.
static ENTRIES: &[Entry] = &[
    // Janelas e abas
    entry!("new-window", "win.new-window", n_!("Nova janela"), Windows, Window, ["<Control>n"]),
    entry!("new-tab", "win.new-tab", n_!("Nova aba"), Windows, Window, ["<Control>t"]),
    entry!("close-tab", "win.close-tab", n_!("Fechar aba"), Windows, Window, ["<Control>w"]),
    entry!("next-tab", "win.next-tab", n_!("Próxima aba"), Windows, Window, ["<Control>Page_Down", "<Control>Tab"]),
    entry!(
        "prev-tab", "win.prev-tab", n_!("Aba anterior"), Windows, Window,
        ["<Control>Page_Up", "<Control><Shift>Tab"], ["<Control><Shift>ISO_Left_Tab"]
    ),
    // Navegação
    entry!("back", "win.back", n_!("Voltar"), Navigation, Window, ["<Alt>Left", "<Control>bracketleft"]),
    entry!("forward", "win.forward", n_!("Avançar"), Navigation, Window, ["<Alt>Right", "<Control>bracketright"]),
    entry!("go-home", "win.go-home", n_!("Pasta pessoal"), Navigation, Window, ["<Control><Shift>h"]),
    entry!("go-documents", "win.go-documents", n_!("Documentos"), Navigation, Window, ["<Control><Shift>o"]),
    entry!("go-downloads", "win.go-downloads", n_!("Downloads"), Navigation, Window, ["<Control><Alt>l"]),
    entry!("go-desktop", "win.go-desktop", n_!("Área de trabalho"), Navigation, Window, ["<Control><Shift>d"]),
    // "win.location" faz o mesmo que "win.go-to-folder": um atalho só.
    entry!("go-to-folder", "win.go-to-folder", n_!("Ir para pasta…"), Navigation, Window, ["<Control><Shift>g", "<Control>l"]),
    entry!("find", "win.find", n_!("Buscar"), Navigation, Window, ["<Control>f"]),
    entry!("palette", "win.palette", n_!("Paleta de comandos…"), Navigation, Window, ["<Control>p"]),
    entry!("connect-server", "win.connect-server", n_!("Conectar a servidor…"), Navigation, Window, ["<Control>k"]),
    // Arquivos
    entry!("open", "win.open", n_!("Abrir"), Files, Window, ["<Control>o"]),
    entry!("rename", "win.rename", n_!("Renomear…"), Files, List, ["Return"]),
    entry!("new-folder", "win.new-folder", n_!("Nova pasta"), Files, Window, ["<Control><Shift>n"]),
    entry!(
        "new-folder-with-selection", "win.new-folder-with-selection", n_!("Nova pasta com seleção"), Files, Window,
        ["<Control><Alt>n"]
    ),
    entry!("new-file", "win.new-file", n_!("Novo arquivo"), Files, Window, ["<Control><Alt><Shift>n"]),
    entry!("duplicate", "win.duplicate", n_!("Duplicar"), Files, Window, ["<Control>d"]),
    entry!("copy", "win.copy", n_!("Copiar"), Files, List, ["<Control>c"]),
    entry!("cut", "win.cut", n_!("Recortar"), Files, List, ["<Control>x"]),
    entry!("paste", "win.paste", n_!("Colar"), Files, List, ["<Control>v"]),
    entry!("trash", "win.trash", n_!("Mover para a lixeira"), Files, List, ["Delete", "<Control>BackSpace"]),
    entry!("delete", "win.delete", n_!("Excluir permanentemente…"), Files, List, ["<Shift>Delete"]),
    entry!("empty-trash", "win.empty-trash", n_!("Esvaziar Lixeira…"), Files, Window, ["<Control><Shift>Delete"]),
    entry!("undo", "win.undo", n_!("Desfazer"), Files, Window, ["<Control>z"]),
    entry!("redo", "win.redo", n_!("Refazer"), Files, Window, ["<Control><Shift>z", "<Control>y"]),
    entry!("properties", "win.properties", n_!("Propriedades"), Files, Window, ["<Control>i"]),
    entry!("quicklook", "win.quicklook", n_!("Pré-visualização rápida"), Files, List, ["space"]),
    entry!("add-to-shelf", "win.add-to-shelf", n_!("Adicionar à Prateleira"), Files, Window, ["<Control><Shift>b"]),
    // Exibição
    entry!("refresh", "win.refresh", n_!("Atualizar a pasta"), View, Window, ["F5"]),
    entry!("view-icons", "win.view-mode::icons", n_!("Como ícones"), View, Window, ["<Control>1"]),
    entry!("view-list", "win.view-mode::list", n_!("Como lista"), View, Window, ["<Control>2"]),
    entry!("view-columns", "win.view-mode::columns", n_!("Como colunas"), View, Window, ["<Control>3"]),
    entry!("view-gallery", "win.view-mode::gallery", n_!("Como galeria"), View, Window, ["<Control>4"]),
    entry!(
        "zoom-in", "win.zoom-in", n_!("Aumentar zoom"), View, Window,
        ["<Control>plus", "<Control>equal"], ["<Control>KP_Add"]
    ),
    entry!("zoom-out", "win.zoom-out", n_!("Reduzir zoom"), View, Window, ["<Control>minus"], ["<Control>KP_Subtract"]),
    entry!("zoom-reset", "win.zoom-reset", n_!("Tamanho normal"), View, Window, ["<Control>0"], ["<Control>KP_0"]),
    entry!(
        "show-hidden", "win.show-hidden", n_!("Arquivos ocultos"), View, Window,
        ["<Control><Shift>period", "<Control>h"], ["<Control><Shift>greater"]
    ),
    entry!("show-sidebar", "win.show-sidebar", n_!("Barra lateral"), View, Window, ["<Control><Alt>s"]),
    entry!("show-pathbar", "win.show-pathbar", n_!("Barra de caminho"), View, Window, ["<Control><Alt>p"]),
    entry!("show-statusbar", "win.show-statusbar", n_!("Barra de status"), View, Window, ["<Control>slash"]),
    entry!("show-preview", "win.show-preview", n_!("Painel de pré-visualização"), View, Window, ["<Control><Shift>p"]),
    entry!("show-shelf", "win.show-shelf", n_!("Prateleira"), View, Window, ["<Control><Alt>b"]),
    // Terminal (só o de mostrar/ocultar muda; os outros são do terminal)
    entry!("terminal", "win.terminal", n_!("Mostrar ou ocultar o terminal"), Terminal, Window, ["F4"]),
    // Etiquetas (as de 1 a 7 são fixas)
    entry!("clear-tags", "win.clear-tags", n_!("Tirar todas as etiquetas"), Tags, Window, ["<Control><Alt>0"], ["<Control><Alt>KP_0"]),
    // Ajuda
    entry!("shortcuts", "win.shortcuts", n_!("Atalhos de teclado"), Help, Window, ["<Control>question", "<Control>F1"]),
];

/// Linhas fixas da janela de atalhos: (grupo, nome com `n_!`, teclas).
/// As do terminal são tratadas em `terminal::handle_key`; ao mudar lá,
/// mude aqui.
pub static FIXED_ROWS: &[(Group, &str, &str)] = &[
    (Group::Terminal, n_!("Copiar no terminal"), "<Control><Shift>c"),
    (Group::Terminal, n_!("Colar no terminal"), "<Control><Shift>v"),
    (Group::Terminal, n_!("Nova aba de terminal"), "<Control><Shift>t"),
    (Group::Terminal, n_!("Fechar aba de terminal"), "<Control><Shift>w"),
    (Group::Terminal, n_!("Próxima aba de terminal"), "<Control>Page_Down"),
    (Group::Terminal, n_!("Aba de terminal anterior"), "<Control>Page_Up"),
    (Group::Terminal, n_!("Aumentar o texto do terminal"), "<Control>plus <Control>equal"),
    (Group::Terminal, n_!("Diminuir o texto do terminal"), "<Control>minus"),
    (Group::Terminal, n_!("Texto do terminal no tamanho normal"), "<Control>0"),
    (Group::Tags, n_!("Pôr ou tirar as etiquetas 1 a 7"), "<Control><Alt>1...7"),
];

pub fn entries() -> &'static [Entry] {
    ENTRIES
}

pub fn by_id(id: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.id == id)
}

/// Pela ação ("win.copy"; com alvo: "win.view-mode::icons").
pub fn by_action(action: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.action == action)
}

// ----------------------------------------------------------------------
// Teclas: ler, escrever, comparar (sem precisar do GTK iniciado)
// ----------------------------------------------------------------------

/// Modificadoras que contam num atalho.
const MODS: ModifierType = ModifierType::from_bits_truncate(
    ModifierType::CONTROL_MASK.bits()
        | ModifierType::SHIFT_MASK.bits()
        | ModifierType::MOD1_MASK.bits()
        | ModifierType::SUPER_MASK.bits()
        | ModifierType::HYPER_MASK.bits()
        | ModifierType::META_MASK.bits(),
);

/// Só as modificadoras que contam (a Super do X11 vem como MOD4).
pub fn norm_mods(state: ModifierType) -> ModifierType {
    let mut m = state;
    if m.contains(ModifierType::MOD4_MASK) {
        m |= ModifierType::SUPER_MASK;
    }
    m & MODS
}

fn key(name: &str) -> u32 {
    *gdk::keys::Key::from_name(name)
}

/// Lê um atalho no formato do GTK ("<Control>t"). `None` se não for uma tecla.
pub fn parse(accel: &str) -> Option<(u32, ModifierType)> {
    // "<Primary>" é Ctrl no Linux; o GTK só sabe disso depois de iniciado.
    let mut text = accel.to_string();
    while let Some(i) = text.to_ascii_lowercase().find("<primary>") {
        text.replace_range(i..i + "<primary>".len(), "<Control>");
    }
    let mut keyval = 0u32;
    let mut mods = 0u32;
    // SAFETY: função pura do GTK (não precisa do GTK iniciado).
    unsafe {
        gtk::ffi::gtk_accelerator_parse(text.to_glib_none().0, &mut keyval, &mut mods);
    }
    (keyval != 0).then(|| (keyval, norm_mods(ModifierType::from_bits_truncate(mods))))
}

/// É uma tecla que pode formar um atalho? (Não é modificadora, trava nem
/// tecla especial do X.) O `gtk_accelerator_valid` também recusa Tab e as
/// setas sem modificadora, mas Ctrl+Tab é atalho padrão do Colunas: essas
/// ficam para as regras de `check_rules`, que explicam o motivo.
pub fn valid(keyval: u32, mods: ModifierType) -> bool {
    if is_one_of(keyval, &["Tab", "ISO_Left_Tab", "KP_Tab"]) || is_one_of(keyval, ARROWS_ETC) {
        return true;
    }
    // SAFETY: função pura do GTK.
    unsafe { gtk::ffi::gtk_accelerator_valid(keyval, mods.into_glib()) != glib::ffi::GFALSE }
}

/// Atalho no formato do GTK ("<Control>t").
pub fn accel_name(keyval: u32, mods: ModifierType) -> String {
    // SAFETY: função pura do GTK; devolve uma string nova.
    unsafe { glib::GString::from_glib_full(gtk::ffi::gtk_accelerator_name(keyval, mods.into_glib())).to_string() }
}

/// Atalho como o usuário lê ("Ctrl+T").
pub fn key_label(keyval: u32, mods: ModifierType) -> String {
    // SAFETY: função pura do GTK; devolve uma string nova.
    unsafe {
        glib::GString::from_glib_full(gtk::ffi::gtk_accelerator_get_label(keyval, mods.into_glib())).to_string()
    }
}

/// Como `key_label`, a partir do texto do GTK. Vazio se não for uma tecla.
pub fn accel_label(accel: &str) -> String {
    parse(accel).map(|(k, m)| key_label(k, m)).unwrap_or_default()
}

/// Forma usada para comparar dois atalhos: minúscula, Enter e Delete do
/// teclado numérico iguais aos outros, Shift+Tab como Tab com Shift.
fn canonical(keyval: u32, mods: ModifierType) -> (u32, ModifierType) {
    let mut mods = norm_mods(mods);
    let lower = *gdk::keys::Key::from(keyval).to_lower();
    let k = if lower == key("KP_Enter") || lower == key("ISO_Enter") {
        key("Return")
    } else if lower == key("KP_Delete") {
        key("Delete")
    } else if lower == key("ISO_Left_Tab") {
        mods |= ModifierType::SHIFT_MASK;
        key("Tab")
    } else {
        lower
    };
    (k, mods)
}

/// Os dois atalhos são a mesma combinação?
pub fn same(a: (u32, ModifierType), b: (u32, ModifierType)) -> bool {
    canonical(a.0, a.1) == canonical(b.0, b.1)
}

fn keymap() -> Option<gdk::Keymap> {
    gdk::Display::default().and_then(|d| gdk::Keymap::for_display(&d))
}

/// A tecla pressionada aciona este atalho? Segue a regra do GTK: primeiro a
/// tecla produzida (sem contar o Shift que ela consumiu, como Ctrl+? =
/// Ctrl+Shift+/); depois a tecla física (Caps Lock, outros layouts).
pub fn event_matches(accel: (u32, ModifierType), event: &gdk::EventKey) -> bool {
    let (akey, amods) = (accel.0, norm_mods(accel.1));
    let mods = norm_mods(event.state());
    let same_key = |k: u32| {
        let pad = |k: u32| {
            if k == key("KP_Enter") || k == key("ISO_Enter") {
                key("Return")
            } else if k == key("KP_Delete") {
                key("Delete")
            } else {
                k
            }
        };
        pad(k) == pad(akey)
    };
    let map = keymap();
    let consumed = map
        .as_ref()
        .and_then(|m| m.translate_keyboard_state(event.hardware_keycode() as u32, event.state(), event.group() as i32))
        // Só conta o que está apertado: o GDK diz que o Shift é "consumido"
        // nas letras mesmo solto, e aí Ctrl+G pareceria Ctrl+Shift+G.
        .map(|(_, _, _, c)| norm_mods(c) & mods)
        .unwrap_or(ModifierType::empty());
    if same_key(*event.keyval()) && (mods & !consumed) == (amods & !consumed) {
        return true;
    }
    if mods != amods {
        return false;
    }
    // Só o símbolo principal da tecla física (no ABNT2, AltGr+Q dá "/", e
    // Ctrl+Q não pode virar Ctrl+/).
    map.map(|m| {
        m.entries_for_keyval(akey).iter().any(|e| e.level() == 0 && e.keycode() == event.hardware_keycode() as u32)
    })
        .unwrap_or(false)
}

/// O atalho que a tecla pressionada forma, como o GTK grava ("<Control>t").
/// `None` para uma modificadora sozinha (Ctrl, Shift...).
pub fn accel_from_event(event: &gdk::EventKey) -> Option<(u32, ModifierType)> {
    if event.is_modifier() {
        return None;
    }
    let raw = *event.keyval();
    let mut mods = norm_mods(event.state());
    let consumed = keymap()
        .and_then(|m| m.translate_keyboard_state(event.hardware_keycode() as u32, event.state(), event.group() as i32))
        .map(|(_, _, _, c)| norm_mods(c))
        .unwrap_or(ModifierType::empty());
    let k = gdk::keys::Key::from(raw);
    let lower = *k.to_lower();
    let keyval = if raw == key("ISO_Left_Tab") {
        mods |= ModifierType::SHIFT_MASK;
        key("Tab")
    } else if raw == key("KP_Enter") || raw == key("ISO_Enter") {
        key("Return")
    } else if raw == key("KP_Delete") {
        key("Delete")
    } else if lower != raw {
        // Letra: guarda a minúscula; o Shift fica se foi apertado.
        lower
    } else {
        // Símbolo feito com Shift ("?"): o Shift já está no símbolo.
        if consumed.contains(ModifierType::SHIFT_MASK)
            && *k.to_upper() == raw
            && k.to_unicode().is_some_and(|c| !c.is_control() && !c.is_whitespace())
        {
            mods.remove(ModifierType::SHIFT_MASK);
        }
        raw
    };
    Some((keyval, mods))
}

// ----------------------------------------------------------------------
// Estado: padrão + o que o usuário mudou
// ----------------------------------------------------------------------

thread_local! {
    /// Atalhos mudados pelo usuário (id → teclas; vazio = sem atalho).
    static CUSTOM: RefCell<HashMap<&'static str, Vec<String>>> = RefCell::new(HashMap::new());
    static APP: RefCell<Option<glib::WeakRef<gtk::Application>>> = const { RefCell::new(None) };
    /// Quem refaz textos quando um atalho muda (devolve `false` para sair).
    static WATCHERS: RefCell<Vec<Box<dyn Fn() -> bool>>> = RefCell::new(Vec::new());
}

/// As teclas da ação agora (as mostradas).
pub fn keys(e: &Entry) -> Vec<String> {
    CUSTOM.with(|c| c.borrow().get(e.id).cloned())
        .unwrap_or_else(|| e.keys.iter().map(|k| k.to_string()).collect())
}

pub fn is_custom(e: &Entry) -> bool {
    CUSTOM.with(|c| c.borrow().contains_key(e.id))
}

pub fn any_custom() -> bool {
    CUSTOM.with(|c| !c.borrow().is_empty())
}

/// Variantes que valem junto de um atalho escolhido pelo usuário.
fn variants(accel: &str) -> Vec<String> {
    let mut out = vec![accel.to_string()];
    if let Some((k, m)) = parse(accel) {
        if k == key("Tab") && m.contains(ModifierType::SHIFT_MASK) {
            out.push(accel_name(key("ISO_Left_Tab"), m));
        } else if k == key("Return") {
            out.push(accel_name(key("KP_Enter"), m));
        } else if k == key("Delete") {
            out.push(accel_name(key("KP_Delete"), m));
        }
    }
    out
}

/// Todas as teclas que acionam a ação (com as variantes escondidas).
fn active_keys(e: &Entry, custom: &HashMap<&'static str, Vec<String>>) -> Vec<String> {
    match custom.get(e.id) {
        Some(keys) => keys.iter().flat_map(|k| variants(k)).collect(),
        None => e.keys.iter().chain(e.extra).map(|k| k.to_string()).collect(),
    }
}

/// Liga os atalhos no início do programa (lê os que o usuário mudou).
pub fn init(app: &gtk::Application) {
    APP.with(|a| *a.borrow_mut() = Some(app.downgrade()));
    let custom = sanitize(&crate::settings::load_shortcuts());
    CUSTOM.with(|c| *c.borrow_mut() = custom);
    apply();
}

/// Passa os atalhos para o GTK (vale na hora, em todas as janelas).
fn apply() {
    let Some(app) = APP.with(|a| a.borrow().as_ref().and_then(|w| w.upgrade())) else { return };
    CUSTOM.with(|c| {
        let custom = c.borrow();
        for e in ENTRIES {
            let keys = match e.scope {
                Scope::Window => active_keys(e, &custom),
                // Tratadas dentro das listas: nunca como atalho da janela.
                Scope::List => Vec::new(),
            };
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            app.set_accels_for_action(e.action, &keys);
        }
    });
    // "win.location" faz o mesmo que Ir para pasta (que leva o Ctrl+L).
    app.set_accels_for_action("win.location", &[]);
    // Etiquetas: Ctrl+Alt+1…7 ligam/desligam as 7 primeiras da lista
    // (fixos; Ctrl+1…4 já trocam a visualização).
    for n in 1..=7 {
        let keys = [format!("<Control><Alt>{n}"), format!("<Control><Alt>KP_{n}")];
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        app.set_accels_for_action(&format!("win.tag-{n}"), &keys);
    }
}

fn changed() {
    let save: Vec<(String, String)> = CUSTOM.with(|c| {
        let mut list: Vec<(String, String)> =
            c.borrow().iter().map(|(id, keys)| (id.to_string(), keys.join(" "))).collect();
        list.sort();
        list
    });
    crate::settings::save_shortcuts(&save);
    apply();
    // Tira da lista quem já não existe (e roda os outros). Cada um roda fora
    // do empréstimo, para poder se inscrever de novo.
    let watchers = WATCHERS.with(|w| std::mem::take(&mut *w.borrow_mut()));
    let alive: Vec<_> = watchers.into_iter().filter(|f| f()).collect();
    WATCHERS.with(|w| {
        let mut list = w.borrow_mut();
        let added = std::mem::take(&mut *list);
        *list = alive;
        list.extend(added);
    });
}

/// Roda `f` sempre que um atalho mudar, enquanto ela devolver `true`.
pub fn watch(f: impl Fn() -> bool + 'static) {
    WATCHERS.with(|w| w.borrow_mut().push(Box::new(f)));
}

/// Troca as teclas da ação (vazio = sem atalho). Quem chama já validou.
pub fn set(e: &'static Entry, keys: Vec<String>) {
    CUSTOM.with(|c| {
        let mut custom = c.borrow_mut();
        let parsed = |list: &mut dyn Iterator<Item = &str>| list.map(parse).collect::<Vec<_>>();
        let mine = parsed(&mut keys.iter().map(String::as_str));
        let default = parsed(&mut e.keys.iter().copied());
        let is_default = mine.len() == default.len()
            && mine.iter().zip(&default).all(|(a, b)| matches!((a, b), (Some(a), Some(b)) if same(*a, *b)));
        if is_default {
            custom.remove(e.id);
        } else {
            custom.insert(e.id, keys);
        }
    });
    changed();
}

/// Volta a ação ao padrão. Recusa (com o motivo) se uma tecla do padrão
/// estiver agora em outra ação.
pub fn reset(e: &'static Entry) -> Result<(), String> {
    for k in e.keys.iter().chain(e.extra) {
        let Some(parsed) = parse(k) else { continue };
        if let Some(other) = owner(parsed, Some(e.id)) {
            return Err(tr!(
                "O atalho padrão {} está agora em “{}”. Mude aquele atalho antes.",
                key_label(parsed.0, parsed.1),
                other.title()
            ));
        }
    }
    CUSTOM.with(|c| c.borrow_mut().remove(e.id));
    changed();
    Ok(())
}

/// Volta todos os atalhos ao padrão.
pub fn reset_all() {
    CUSTOM.with(|c| c.borrow_mut().clear());
    changed();
}

/// Ação que já usa esta combinação (menos `except`).
fn owner(accel: (u32, ModifierType), except: Option<&str>) -> Option<&'static Entry> {
    CUSTOM.with(|c| {
        let custom = c.borrow();
        ENTRIES.iter().filter(|e| Some(e.id) != except).find(|e| {
            active_keys(e, &custom).iter().filter_map(|k| parse(k)).any(|k| same(k, accel))
        })
    })
}

/// Lê o que foi gravado: ignora ações desconhecidas, teclas inválidas e
/// conflitos (a ação em conflito volta ao padrão).
fn sanitize(saved: &[(String, String)]) -> HashMap<&'static str, Vec<String>> {
    let mut custom: HashMap<&'static str, Vec<String>> = HashMap::new();
    for (id, value) in saved {
        let Some(e) = by_id(id) else { continue };
        let mut keys = Vec::new();
        let mut ok = true;
        for k in value.split_whitespace() {
            match parse(k) {
                Some((kv, m)) if check_rules(e, kv, m).is_ok() => keys.push(accel_name(kv, m)),
                _ => ok = false,
            }
        }
        if ok {
            custom.insert(e.id, keys);
        }
    }
    // Conflitos: tira um atalho mudado por vez até não sobrar nenhum.
    loop {
        let mut culprit = None;
        'search: for (i, a) in ENTRIES.iter().enumerate() {
            for b in &ENTRIES[i + 1..] {
                let ka: Vec<_> = active_keys(a, &custom).iter().filter_map(|k| parse(k)).collect();
                let kb: Vec<_> = active_keys(b, &custom).iter().filter_map(|k| parse(k)).collect();
                if ka.iter().any(|x| kb.iter().any(|y| same(*x, *y))) {
                    culprit = [b, a].into_iter().find(|e| custom.contains_key(e.id)).map(|e| e.id);
                    break 'search;
                }
            }
        }
        match culprit {
            Some(id) => {
                custom.remove(id);
            }
            None => break,
        }
    }
    custom
}

// ----------------------------------------------------------------------
// Validação de uma tecla nova
// ----------------------------------------------------------------------

fn is_fkey(k: u32) -> bool {
    (key("F1")..=key("F35")).contains(&k)
}

fn is_one_of(k: u32, names: &[&str]) -> bool {
    names.iter().any(|n| key(n) == k)
}

const ARROWS_ETC: &[&str] = &[
    "Left", "Right", "Up", "Down", "Home", "End", "Page_Up", "Page_Down", "KP_Left", "KP_Right", "KP_Up",
    "KP_Down", "KP_Home", "KP_End", "KP_Page_Up", "KP_Page_Down",
];

/// Regras que valem para qualquer tecla nova desta ação (sem contar
/// conflitos com outras ações nem o sistema).
pub fn check_rules(e: &Entry, keyval: u32, mods: ModifierType) -> Result<(), String> {
    let (k, mods) = canonical(keyval, mods);
    let label = key_label(k, mods);
    if !valid(k, mods) {
        return Err(tr!("{} não pode ser usado como atalho.", label));
    }
    let super_like = ModifierType::SUPER_MASK | ModifierType::HYPER_MASK | ModifierType::META_MASK;
    if mods.intersects(super_like) {
        return Err(tr!("As combinações com a tecla Super são do ambiente gráfico.").to_string());
    }
    let ctrl = mods.contains(ModifierType::CONTROL_MASK);
    let alt = mods.contains(ModifierType::MOD1_MASK);
    let shift = mods.contains(ModifierType::SHIFT_MASK);

    // Teclas fixas do Colunas.
    if ctrl && !alt && is_one_of(k, &["Up", "Down", "KP_Up", "KP_Down"]) {
        return Err(tr!("{} abre o item ou sobe para a pasta de cima nas listas (atalho fixo).", label));
    }
    let digits: Vec<String> = (1..=7).flat_map(|n| [n.to_string(), format!("KP_{n}")]).collect();
    if ctrl && alt && !shift && digits.iter().any(|d| key(d) == k) {
        return Err(tr!("{} põe ou tira uma das etiquetas 1 a 7 (atalho fixo).", label));
    }
    if !ctrl && !alt && k == key("Tab") {
        return Err(tr!("Tab passa o foco de uma parte da janela para outra.").to_string());
    }
    if !ctrl && !alt && k == key("Escape") {
        return Err(tr!("Esc cancela e fecha; não pode ser atalho.").to_string());
    }
    if !ctrl && alt && gdk::keys::Key::from(k).to_unicode().is_some_and(|c| c.is_alphanumeric()) {
        return Err(tr!("Alt com uma letra ou número abre os menus da barra (Arquivo, Editar…).").to_string());
    }
    if !ctrl && !alt && (k == key("F10") || k == key("Menu")) {
        return Err(tr!("{} abre a barra de menus ou o menu de contexto.", label));
    }
    if ctrl && !alt && k == key("a") {
        return Err(tr!("{} seleciona tudo nas listas e nos campos de texto.", label));
    }
    if !alt && is_one_of(k, ARROWS_ETC) && (e.scope == Scope::List || !ctrl || !is_one_of(k, &["Page_Up", "Page_Down", "KP_Page_Up", "KP_Page_Down"])) {
        return Err(tr!("{} é usado para navegar nas listas e mover o cursor nos campos de texto.", label));
    }

    match e.scope {
        Scope::Window => {
            if !ctrl && !alt && !is_fkey(k) {
                return Err(tr!(
                    "Sem Ctrl ou Alt, só as teclas F1 a F12 podem ser atalho da janela: as outras servem para digitar."
                ).to_string());
            }
            if ctrl && !alt && !shift && is_one_of(k, &["c", "x", "v", "Insert", "BackSpace", "Delete"]) {
                return Err(tr!("{} é usado para editar o texto nos campos de texto.", label));
            }
            if ctrl && !alt && k == key("Return") {
                return Err(tr!("{} abre o resultado numa aba nova na paleta de comandos.", label));
            }
        }
        Scope::List => {
            if !ctrl && !alt {
                let allowed = is_fkey(k) || is_one_of(k, &["Return", "Delete", "Insert", "space"]);
                if k == key("BackSpace") && !shift {
                    return Err(tr!("Backspace sozinho deixa a ação sem atalho nesta janela.").to_string());
                }
                if !allowed && k != key("BackSpace") {
                    return Err(tr!(
                        "Letras, números e símbolos sem Ctrl ou Alt servem para achar itens pelo nome nas listas."
                    ).to_string());
                }
            }
        }
    }
    Ok(())
}

/// Confere uma tecla nova para a ação. Devolve o atalho no formato do GTK,
/// ou o motivo da recusa. `event` (a tecla de verdade) acha também
/// conflitos com outro símbolo da mesma tecla (Ctrl+> e Ctrl+Shift+.).
pub fn validate(
    e: &'static Entry,
    keyval: u32,
    mods: ModifierType,
    event: Option<&gdk::EventKey>,
    system: &[crate::system_keys::SystemKey],
) -> Result<String, String> {
    check_rules(e, keyval, mods)?;
    let label = key_label(keyval, mods);
    if let Some(other) = owner((keyval, mods), Some(e.id)) {
        return Err(tr!("{} já é de “{}”.", label, other.title()));
    }
    if let Some(event) = event {
        let other = CUSTOM.with(|c| {
            let custom = c.borrow();
            ENTRIES.iter().filter(|o| o.id != e.id).find(|o| {
                active_keys(o, &custom).iter().filter_map(|k| parse(k)).any(|k| event_matches(k, event))
            })
        });
        if let Some(other) = other {
            return Err(tr!("{} já é de “{}”.", label, other.title()));
        }
    }
    if let Some(sys) = crate::system_keys::find(system, (keyval, mods)) {
        return Err(tr!("{} é do sistema ({}): a tecla não chegaria ao Colunas.", label, sys));
    }
    Ok(accel_name(keyval, mods))
}

// ----------------------------------------------------------------------
// Para mostrar e usar
// ----------------------------------------------------------------------

/// Atalho principal da ação, no formato do GTK ("" se não tiver). Para o
/// atributo "accel" dos menus ("" esconde).
pub fn menu_accel(action: &str) -> String {
    by_action(action).and_then(|e| keys(e).into_iter().next()).unwrap_or_default()
}

/// Atalho principal da ação, como o usuário lê ("Ctrl+T"; "" se não tiver).
pub fn label(action: &str) -> String {
    accel_label(&menu_accel(action))
}

/// "Texto (Ctrl+T)", ou só o texto se a ação estiver sem atalho.
pub fn tooltip(text: &str, action: &str) -> String {
    let key = label(action);
    if key.is_empty() {
        text.to_string()
    } else {
        format!("{text} ({key})")
    }
}

/// " (Ctrl+Z)" para pôr depois do nome da ação numa mensagem, ou "".
pub fn hint(action: &str) -> String {
    let key = label(action);
    if key.is_empty() {
        String::new()
    } else {
        format!(" ({key})")
    }
}

/// Dica do widget com o atalho, refeita quando o atalho muda.
pub fn bind_tooltip(widget: &impl IsA<gtk::Widget>, text: &'static str, action: &'static str) {
    widget.set_tooltip_text(Some(&tooltip(text, action)));
    let weak = widget.as_ref().downgrade();
    watch(move || match weak.upgrade() {
        Some(w) => {
            w.set_tooltip_text(Some(&tooltip(text, action)));
            true
        }
        None => false,
    });
}

/// A tecla aciona a ação ("win.terminal")?
pub fn matches(action: &str, event: &gdk::EventKey) -> bool {
    let Some(e) = by_action(action) else { return false };
    let keys = CUSTOM.with(|c| active_keys(e, &c.borrow()));
    keys.iter().filter_map(|k| parse(k)).any(|k| event_matches(k, event))
}

/// A tecla é exatamente este atalho (mesma tecla e mesmas modificadoras)?
fn event_is_exactly(accel: (u32, ModifierType), event: &gdk::EventKey) -> bool {
    let k = *event.keyval();
    // Shift+Tab chega como ISO_Left_Tab; a letra com Shift, maiúscula.
    canonical(k, event.state()) == canonical(accel.0, accel.1)
}

/// Ação das listas ("copy", "trash"...) acionada por esta tecla. Primeiro
/// a combinação exata (para Shift+Delete nunca virar Delete, em layout
/// nenhum); depois a regra do GTK (Caps Lock, outros layouts).
pub fn list_action(event: &gdk::EventKey) -> Option<&'static str> {
    let list = || ENTRIES.iter().filter(|e| e.scope == Scope::List);
    let keys = |e: &Entry| CUSTOM.with(|c| active_keys(e, &c.borrow())).iter().filter_map(|k| parse(k)).collect::<Vec<_>>();
    list()
        .find(|e| keys(e).into_iter().any(|k| event_is_exactly(k, event)))
        .or_else(|| list().find(|e| matches(e.action, event)))
        .map(|e| e.action.trim_start_matches("win."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padroes_sao_validos_e_sem_conflito() {
        for e in ENTRIES {
            assert!(!e.keys.is_empty(), "{} sem padrão", e.id);
            for k in e.keys.iter().chain(e.extra) {
                let (kv, m) = parse(k).unwrap_or_else(|| panic!("{}: {k} não é tecla", e.id));
                if let Err(why) = check_rules(e, kv, m) {
                    panic!("{}: padrão {k} recusado: {why}", e.id);
                }
            }
        }
        let empty = HashMap::new();
        for (i, a) in ENTRIES.iter().enumerate() {
            for b in &ENTRIES[i + 1..] {
                for x in active_keys(a, &empty).iter().filter_map(|k| parse(k)) {
                    for y in active_keys(b, &empty).iter().filter_map(|k| parse(k)) {
                        assert!(!same(x, y), "{} e {} com a mesma tecla", a.id, b.id);
                    }
                }
            }
        }
    }

    #[test]
    fn ids_e_acoes_unicos() {
        for (i, a) in ENTRIES.iter().enumerate() {
            for b in &ENTRIES[i + 1..] {
                assert_ne!(a.id, b.id);
                assert_ne!(a.action, b.action);
            }
        }
    }

    #[test]
    fn mesmas_teclas_de_antes() {
        // Os atalhos registrados no GTK continuam os mesmos de antes da
        // personalização (Ctrl+L passou de "location" para "go-to-folder",
        // que faz o mesmo).
        let empty = HashMap::new();
        let keys = |id: &str| active_keys(by_id(id).unwrap(), &empty);
        assert_eq!(keys("go-to-folder"), ["<Control><Shift>g", "<Control>l"]);
        assert_eq!(keys("show-hidden"), ["<Control><Shift>period", "<Control>h", "<Control><Shift>greater"]);
        assert_eq!(keys("prev-tab"), ["<Control>Page_Up", "<Control><Shift>Tab", "<Control><Shift>ISO_Left_Tab"]);
        assert_eq!(keys("zoom-reset"), ["<Control>0", "<Control>KP_0"]);
        assert_eq!(keys("trash"), ["Delete", "<Control>BackSpace"]);
        // Novo arquivo ganhou tecla própria, ao lado de Nova pasta (Ctrl+Shift+N)
        // e Nova pasta com seleção (Ctrl+Alt+N).
        assert_eq!(keys("new-file"), ["<Control><Alt><Shift>n"]);
        assert_eq!(by_action("win.view-mode::list").unwrap().id, "view-list");
    }

    #[test]
    fn regras_recusam_teclas_ruins() {
        let new_tab = by_id("new-tab").unwrap();
        let copy = by_id("copy").unwrap();
        let rule = |e: &Entry, accel: &str| {
            let (k, m) = parse(accel).unwrap();
            check_rules(e, k, m)
        };
        // Janela: sem Ctrl/Alt só F1–F12.
        assert!(rule(new_tab, "a").is_err());
        assert!(rule(new_tab, "<Shift>a").is_err());
        assert!(rule(new_tab, "Delete").is_err());
        assert!(rule(new_tab, "space").is_err());
        assert!(rule(new_tab, "F9").is_ok());
        assert!(rule(new_tab, "<Control><Alt>t").is_ok());
        // Edição de texto nos campos.
        assert!(rule(new_tab, "<Control>c").is_err());
        assert!(rule(new_tab, "<Control>v").is_err());
        assert!(rule(new_tab, "<Control>a").is_err());
        assert!(rule(new_tab, "<Control>Left").is_err());
        assert!(rule(new_tab, "<Control><Shift>c").is_ok());
        // Fixos do Colunas.
        assert!(rule(new_tab, "<Control>Down").is_err());
        assert!(rule(new_tab, "<Control><Alt>3").is_err());
        assert!(rule(new_tab, "<Control><Alt>8").is_ok());
        assert!(rule(new_tab, "Tab").is_err());
        assert!(rule(new_tab, "Escape").is_err());
        assert!(rule(new_tab, "<Super>t").is_err());
        // Listas: letras sozinhas são a busca por nome; setas navegam.
        assert!(rule(copy, "c").is_err());
        assert!(rule(copy, "Down").is_err());
        assert!(rule(copy, "<Shift>Down").is_err());
        assert!(rule(copy, "BackSpace").is_err());
        assert!(rule(copy, "Insert").is_ok());
        assert!(rule(copy, "F7").is_ok());
        assert!(rule(copy, "<Control>Insert").is_ok());
        // Menus: Alt+letra (mnemônicos), F10, Shift+F10 e a tecla Menu.
        assert!(rule(new_tab, "<Alt>e").is_err());
        assert!(rule(new_tab, "<Alt>1").is_err());
        assert!(rule(new_tab, "<Alt>F3").is_ok());
        assert!(rule(new_tab, "<Control><Alt>e").is_ok());
        assert!(rule(new_tab, "F10").is_err());
        assert!(rule(copy, "<Shift>F10").is_err());
        assert!(rule(copy, "Menu").is_err());
        // Modificadora sozinha não é atalho.
        assert!(rule(new_tab, "<Control>Control_L").is_err());
    }

    #[test]
    fn comparacao_iguala_variantes() {
        let p = |s: &str| parse(s).unwrap();
        assert!(same(p("<Control>T"), p("<Control>t")));
        assert!(same(p("<Primary>t"), p("<Control>t")));
        assert!(same(p("<primary><Alt>t"), p("<Control><Alt>t")));
        assert!(same(p("<Ctrl>t"), p("<Control>t")));
        assert!(same(p("KP_Enter"), p("Return")));
        assert!(same(p("<Control><Shift>ISO_Left_Tab"), p("<Control><Shift>Tab")));
        assert!(!same(p("<Control>Tab"), p("<Control><Shift>Tab")));
        assert!(!same(p("<Control>c"), p("<Control><Shift>c")));
    }

    #[test]
    fn gravado_invalido_ou_em_conflito_volta_ao_padrao() {
        let saved = |list: &[(&str, &str)]| {
            sanitize(&list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>())
        };
        // Desconhecido, inválido e proibido: ignorados.
        let c = saved(&[("nao-existe", "<Control>q"), ("new-tab", "lixo<<"), ("copy", "c"), ("new-window", "<Control>a")]);
        assert!(c.is_empty(), "{c:?}");
        // Sem atalho (vazio) vale.
        let c = saved(&[("find", "")]);
        assert_eq!(c.get("find"), Some(&Vec::new()));
        // Troca válida e encadeada: Ctrl+T vai para Nova janela, Nova aba
        // vai para Ctrl+Alt+T.
        let c = saved(&[("new-tab", "<Control><Alt>t"), ("new-window", "<Control>t")]);
        let one = |id: &str| parse(&c.get(id).expect(id)[0]).unwrap();
        assert!(same(one("new-window"), parse("<Control>t").unwrap()));
        assert!(same(one("new-tab"), parse("<Control><Alt>t").unwrap()));
        // Conflito com um padrão (Ctrl+T ainda é de Nova aba): volta ao padrão.
        let c = saved(&[("new-window", "<Control>t")]);
        assert!(c.is_empty(), "{c:?}");
        // Dois mudados com a mesma tecla: só um fica.
        let c = saved(&[("new-window", "<Control><Alt>q"), ("new-tab", "<Control><Alt>q")]);
        assert_eq!(c.len(), 1, "{c:?}");
    }

    #[test]
    fn variantes_do_atalho_escolhido() {
        let keys = |accel: &str| variants(accel).iter().map(|k| parse(k).unwrap()).collect::<Vec<_>>();
        let tab = keys("<Shift><Control>Tab");
        assert_eq!(tab.len(), 2);
        assert_eq!(tab[1], (key("ISO_Left_Tab"), ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK));
        let enter = keys("<Control>Return");
        assert_eq!(enter[1], (key("KP_Enter"), ModifierType::CONTROL_MASK));
        assert_eq!(variants("<Control>t").len(), 1);
    }
}

/// Confere todas as ações com teclas pressionadas de verdade (eventos do
/// GDK montados pelo teclado desta máquina): padrões, todas trocadas de uma
/// vez, trocas seguidas e volta ao padrão. Mexe só no estado em memória
/// (nada é gravado no colunas.ini).
#[cfg(test)]
mod teclas_reais_por_acao {
    use super::*;
    use gtk::glib::translate::ToGlibPtrMut;

    /// Roda a verificação num processo separado: o GTK só pode ser iniciado
    /// numa thread, e outros testes também o iniciam. Sem tela, pula.
    #[test]
    fn todas_as_acoes_com_teclas_de_verdade() {
        let has_display = ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()));
        if !has_display {
            return; // sem tela (DISPLAY): não há teclado para montar os eventos
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "keymap::teclas_reais_por_acao::processo", "--ignored", "--test-threads=1", "--nocapture"])
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "a verificação falhou:\n{text}");
        // Garante que rodou de fato (e não foi filtrada sem querer).
        assert!(text.contains("1 passed"), "a verificação não rodou:\n{text}");
    }

    /// Tecla pressionada como o teclado desta máquina a produz.
    fn press(accel: &str) -> gdk::EventKey {
        let (k, mut m) = parse(accel).unwrap();
        let map = keymap().expect("teclado");
        let e = map
            .entries_for_keyval(k)
            .into_iter()
            .min_by_key(|e| (e.group(), e.level()))
            .unwrap_or_else(|| panic!("o teclado não tem {accel}"));
        if e.level() == 1 && accel.contains("KP_") {
            m |= ModifierType::MOD2_MASK; // Num Lock ligado
        } else if e.level() == 1 {
            m |= ModifierType::SHIFT_MASK; // "?" e "+" precisam de Shift em alguns layouts
        }
        let (produced, _, _, _) = map.translate_keyboard_state(e.keycode(), m, e.group()).unwrap();
        let mut ev = gdk::Event::new(gdk::EventType::KeyPress);
        // SAFETY: evento de tecla recém-criado; só preenche os campos dele.
        unsafe {
            let p = ToGlibPtrMut::<*mut gdk::ffi::GdkEvent>::to_glib_none_mut(&mut ev).0 as *mut gdk::ffi::GdkEventKey;
            (*p).keyval = produced;
            (*p).state = m.bits();
            (*p).hardware_keycode = e.keycode() as u16;
            (*p).group = e.group() as u8;
        }
        ev.downcast::<gdk::EventKey>().unwrap()
    }

    /// Ações que a tecla aciona.
    fn who(ev: &gdk::EventKey) -> Vec<&'static str> {
        ENTRIES.iter().filter(|e| matches(e.action, ev)).map(|e| e.id).collect()
    }

    /// Troca como a janela de atalhos faz (valida e guarda), sem gravar.
    fn put(e: &'static Entry, accel: &str) -> Result<(), String> {
        let (kv, m) = parse(accel).unwrap();
        let name = validate(e, kv, m, Some(&press(accel)), &[])?;
        CUSTOM.with(|c| c.borrow_mut().insert(e.id, vec![name]));
        Ok(())
    }

    #[test]
    #[ignore = "roda num processo separado, chamado por todas_as_acoes_com_teclas_de_verdade"]
    fn processo() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        CUSTOM.with(|c| c.borrow_mut().clear());

        // 1. Padrões: cada tecla aciona só a sua ação.
        for e in ENTRIES {
            for k in e.keys.iter().chain(e.extra) {
                let ev = press(k);
                assert_eq!(who(&ev), [e.id], "padrão {k} de {}", e.id);
                let expected = (e.scope == Scope::List).then(|| e.action.trim_start_matches("win."));
                assert_eq!(list_action(&ev), expected, "{k} nas listas");
            }
        }
        // Teclas fixas e de digitar não são de nenhuma ação.
        for k in ["<Control>Down", "<Control>Up", "<Control><Alt>1", "a", "<Shift>a", "<Control><Shift>c"] {
            let ev = press(k);
            assert!(who(&ev).is_empty(), "{k}: {:?}", who(&ev));
            assert_eq!(list_action(&ev), None, "{k}");
        }
        // Shift+Delete nunca vira Lixeira.
        assert_eq!(list_action(&press("<Shift>Delete")), Some("delete"));
        assert_eq!(list_action(&press("Delete")), Some("trash"));
        // Teclas livres não são recusadas por engano (Shift "consumido" nas
        // letras; símbolo do AltGr em outro layout).
        let refresh = by_id("refresh").unwrap();
        for k in ["<Control>b", "<Control>g", "<Control>q", "<Control>e", "<Control>j", "<Control>m", "<Control>r", "<Control>u"] {
            let (kv, m) = parse(k).unwrap();
            assert!(validate(refresh, kv, m, Some(&press(k)), &[]).is_ok(), "{k} está livre");
        }

        // 2. Todas trocadas de uma vez (como vem do colunas.ini).
        let mut pool: Vec<String> = ('a'..='z').map(|c| format!("<Control><Alt><Shift>{c}")).collect();
        pool.extend((1..=12).map(|n| format!("<Control><Shift>F{n}")));
        pool.extend((0..=9).map(|n| format!("<Control><Alt><Shift>{n}")));
        pool.extend((1..=12).map(|n| format!("<Alt><Shift>F{n}")));
        // Nenhuma tecla nova pode ser padrão de outra ação: a antiga precisa
        // ficar sem dono (Ctrl+Alt+Shift+N é o Novo arquivo).
        pool.retain(|k| {
            let k = parse(k).unwrap();
            !ENTRIES.iter().any(|e| e.keys.iter().chain(e.extra).any(|d| same(parse(d).unwrap(), k)))
        });
        assert!(pool.len() >= ENTRIES.len());
        let saved: Vec<(String, String)> =
            ENTRIES.iter().zip(&pool).map(|(e, k)| (e.id.to_string(), k.clone())).collect();
        let custom = sanitize(&saved);
        assert_eq!(custom.len(), ENTRIES.len(), "nenhuma troca pode ser descartada");
        CUSTOM.with(|c| *c.borrow_mut() = custom);
        for (e, k) in ENTRIES.iter().zip(&pool) {
            let ev = press(k);
            assert_eq!(who(&ev), [e.id], "nova {k} de {}", e.id);
            assert!(same(parse(&menu_accel(e.action)).unwrap(), parse(k).unwrap()), "menu de {}", e.id);
            if e.scope == Scope::List {
                assert_eq!(list_action(&ev), Some(e.action.trim_start_matches("win.")), "{k}");
            }
            for old in e.keys.iter().chain(e.extra) {
                let ev = press(old);
                assert!(who(&ev).is_empty(), "a antiga {old} de {} ainda vale: {:?}", e.id, who(&ev));
                assert_eq!(list_action(&ev), None, "a antiga {old}");
            }
        }

        // 3. Trocas seguidas: só a última vale.
        CUSTOM.with(|c| c.borrow_mut().clear());
        let copy = by_id("copy").unwrap();
        let new_tab = by_id("new-tab").unwrap();
        for (c, t) in [
            ("<Control><Alt><Shift>q", "<Control><Alt><Shift>a"),
            ("<Control><Shift>F9", "<Control><Alt><Shift>s"),
            ("Insert", "F7"),
            ("<Control><Shift>c", "<Control><Alt><Shift>d"),
        ] {
            put(copy, c).unwrap();
            put(new_tab, t).unwrap();
        }
        assert_eq!(list_action(&press("<Control><Shift>c")), Some("copy"));
        assert_eq!(who(&press("<Control><Alt><Shift>d")), ["new-tab"]);
        for k in ["<Control><Alt><Shift>q", "<Control><Shift>F9", "Insert", "<Control>c"] {
            assert_eq!(list_action(&press(k)), None, "{k} devia ter saído de Copiar");
        }
        for k in ["<Control><Alt><Shift>a", "<Control><Alt><Shift>s", "F7", "<Control>t"] {
            assert!(who(&press(k)).is_empty(), "{k} devia ter saído de Nova aba");
        }
        // A tecla de uma ação não pode ir para outra.
        assert!(put(new_tab, "<Control><Shift>c").is_err());
        assert!(put(copy, "<Control>t").is_ok(), "Ctrl+T ficou livre");
        assert!(put(new_tab, "<Control>t").is_err(), "Ctrl+T agora é de Copiar");

        // 4. Volta ao padrão: tudo como antes.
        CUSTOM.with(|c| c.borrow_mut().clear());
        for e in ENTRIES {
            for k in e.keys {
                assert_eq!(who(&press(k)), [e.id], "depois de restaurar: {k}");
            }
        }
    }
}
