//! Atalhos do sistema: teclas que o ambiente gráfico pega antes do
//! programa. Uma tecla dessas não chega ao Colunas, então a janela de
//! atalhos recusa usá-la.
//!
//! Vem de uma lista fixa (comum a todos os ambientes) mais o que o ambiente
//! em uso tem configurado:
//! - GNOME (e derivados: Ubuntu, Zorin, Pop, Budgie), Cinnamon e MATE: pelo
//!   GSettings, conferindo antes se cada esquema existe (pedir um esquema
//!   que não existe fecha o programa);
//! - KDE Plasma: `~/.config/kglobalshortcutsrc`;
//! - XFCE: `xfce4-keyboard-shortcuts.xml` (o do usuário ou o do sistema).
//!
//! Ambiente desconhecido: só a lista fixa. Tudo é lido quando a janela de
//! atalhos abre; um erro de leitura só deixa a lista menor.

use gtk::gdk::ModifierType;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::keymap;

/// Uma tecla do sistema e o que ela faz.
pub struct SystemKey {
    pub key: (u32, ModifierType),
    pub what: String,
}

/// O que o sistema faz com esta combinação, se ele a usa.
pub fn find(list: &[SystemKey], accel: (u32, ModifierType)) -> Option<&str> {
    list.iter().find(|s| keymap::same(s.key, accel)).map(|s| s.what.as_str())
}

fn push(out: &mut Vec<SystemKey>, accel: &str, what: &str) {
    if let Some(key) = keymap::parse(accel) {
        out.push(SystemKey { key, what: what.to_string() });
    }
}

/// Lista fixa: teclas pegas pelo sistema em praticamente todo ambiente.
fn fixed(out: &mut Vec<SystemKey>) {
    push(out, "<Alt>Tab", tr!("alternar entre janelas"));
    push(out, "<Alt><Shift>Tab", tr!("alternar entre janelas"));
    push(out, "<Alt><Shift>ISO_Left_Tab", tr!("alternar entre janelas"));
    push(out, "<Alt>F4", tr!("fechar a janela"));
    push(out, "<Alt>space", tr!("menu da janela"));
    push(out, "<Control><Alt>Delete", tr!("sair ou desligar"));
    push(out, "<Control><Alt>BackSpace", tr!("reiniciar a sessão gráfica"));
    for n in 1..=12 {
        push(out, &format!("<Control><Alt>F{n}"), tr!("trocar de terminal virtual"));
    }
    push(out, "Print", tr!("capturar a tela"));
    push(out, "<Alt>Print", tr!("capturar a tela"));
    push(out, "<Shift>Print", tr!("capturar a tela"));
}

/// Ambientes, pelo XDG_CURRENT_DESKTOP ("ubuntu:GNOME", "X-Cinnamon"...).
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Desktop {
    Gnome,
    Cinnamon,
    Mate,
    Kde,
    Xfce,
}

fn desktops(current: &str) -> Vec<Desktop> {
    let mut out = Vec::new();
    for part in current.split(':').map(|p| p.trim().to_ascii_uppercase()) {
        let d = match part.as_str() {
            "GNOME" | "GNOME-CLASSIC" | "GNOME-FLASHBACK" | "UNITY" | "UBUNTU" | "ZORIN" | "POP" | "COSMIC"
            | "BUDGIE" => Desktop::Gnome,
            "X-CINNAMON" | "CINNAMON" => Desktop::Cinnamon,
            "MATE" => Desktop::Mate,
            "KDE" | "PLASMA" => Desktop::Kde,
            "XFCE" => Desktop::Xfce,
            _ => continue,
        };
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Tudo o que o sistema usa agora.
pub fn load() -> Vec<SystemKey> {
    let mut out = Vec::new();
    fixed(&mut out);
    let current = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    for desktop in desktops(&current) {
        match desktop {
            Desktop::Gnome => {
                for id in [
                    "org.gnome.desktop.wm.keybindings",
                    "org.gnome.shell.keybindings",
                    "org.gnome.mutter.keybindings",
                    "org.gnome.mutter.wayland.keybindings",
                    "org.gnome.settings-daemon.plugins.media-keys",
                ] {
                    read_schema(id, None, &mut out);
                }
                read_custom(
                    "org.gnome.settings-daemon.plugins.media-keys",
                    "custom-keybindings",
                    "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding",
                    |item| item.to_string(),
                    &mut out,
                );
            }
            Desktop::Cinnamon => {
                for id in [
                    "org.cinnamon.desktop.keybindings.wm",
                    "org.cinnamon.desktop.keybindings.media-keys",
                    "org.cinnamon.desktop.keybindings",
                    "org.cinnamon.muffin.keybindings",
                ] {
                    read_schema(id, None, &mut out);
                }
                read_custom(
                    "org.cinnamon.desktop.keybindings",
                    "custom-list",
                    "org.cinnamon.desktop.keybindings.custom-keybinding",
                    |item| format!("/org/cinnamon/desktop/keybindings/custom-keybindings/{item}/"),
                    &mut out,
                );
            }
            Desktop::Mate => {
                for id in [
                    "org.mate.Marco.global-keybindings",
                    "org.mate.Marco.window-keybindings",
                    "org.mate.SettingsDaemon.plugins.media-keys",
                ] {
                    read_schema(id, None, &mut out);
                }
            }
            Desktop::Kde => {
                let path = glib::user_config_dir().join("kglobalshortcutsrc");
                if let Ok(text) = std::fs::read_to_string(path) {
                    out.extend(parse_kde(&text));
                }
            }
            Desktop::Xfce => {
                let rel = "xfce4/xfconf/xfce-perchannel-xml/xfce4-keyboard-shortcuts.xml";
                let mut dirs = vec![glib::user_config_dir()];
                dirs.extend(glib::system_config_dirs());
                // O do usuário, se existir; senão, o padrão do sistema.
                if let Some(text) = dirs.iter().find_map(|d| std::fs::read_to_string(d.join(rel)).ok()) {
                    out.extend(parse_xfce(&text));
                }
            }
        }
    }
    out
}

fn schema(id: &str) -> Option<gio::SettingsSchema> {
    gio::SettingsSchemaSource::default()?.lookup(id, true)
}

/// Lê todas as teclas (chaves de texto ou lista de textos) de um esquema.
/// Chaves com nomes de comando, caminho ou lista de itens ficam de fora.
fn read_schema(id: &str, path: Option<&str>, out: &mut Vec<SystemKey>) {
    let Some(schema) = schema(id) else { return };
    if schema.path().is_none() && path.is_none() {
        return; // esquema sem caminho fixo: precisa de um caminho
    }
    let settings = gio::Settings::new_full(&schema, None::<&gio::SettingsBackend>, path);
    for name in schema.list_keys() {
        if ["custom-keybindings", "custom-list", "name", "command"].contains(&name.as_str()) {
            continue;
        }
        let key = schema.key(&name);
        let what = key.summary().map(|s| s.to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| name.to_string());
        for accel in strings(&settings.value(&name)) {
            push(out, &accel, &what);
        }
    }
}

/// Textos de um valor do GSettings ("s" ou "as").
fn strings(value: &glib::Variant) -> Vec<String> {
    if let Some(list) = value.get::<Vec<String>>() {
        list
    } else if let Some(s) = value.get::<String>() {
        vec![s]
    } else {
        Vec::new()
    }
}

/// Atalhos criados pelo usuário no ambiente (GNOME e Cinnamon): uma lista
/// de itens, cada um num caminho com "name" e "binding".
fn read_custom(
    list_schema: &str,
    list_key: &str,
    item_schema: &str,
    item_path: impl Fn(&str) -> String,
    out: &mut Vec<SystemKey>,
) {
    let Some(schema_list) = schema(list_schema) else { return };
    if !schema_list.has_key(list_key) || schema_list.path().is_none() {
        return;
    }
    let Some(item) = schema(item_schema) else { return };
    if !item.has_key("binding") {
        return;
    }
    let list = gio::Settings::new_full(&schema_list, None::<&gio::SettingsBackend>, None);
    for entry in strings(&list.value(list_key)) {
        let path = item_path(&entry);
        if !path.starts_with('/') || !path.ends_with('/') || path.contains("//") {
            continue; // caminho inválido derrubaria o programa
        }
        let settings = gio::Settings::new_full(&item, None::<&gio::SettingsBackend>, Some(&path));
        let name = if item.has_key("name") { settings.string("name").to_string() } else { String::new() };
        let what = if name.is_empty() { tr!("atalho personalizado").to_string() } else { name };
        for accel in strings(&settings.value("binding")) {
            push(out, &accel, &what);
        }
    }
}

/// Converte uma tecla no formato do Qt ("Ctrl+Alt+Del", "Meta+E") para o
/// do GTK.
fn qt_to_gtk(text: &str) -> Option<(u32, ModifierType)> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("none") {
        return None;
    }
    let (mods_part, key_part) = if text == "+" {
        ("", "+")
    } else if let Some(rest) = text.strip_suffix("++") {
        (rest, "+")
    } else {
        match text.rfind('+') {
            Some(i) => (&text[..i], &text[i + 1..]),
            None => ("", text),
        }
    };
    let mut mods = ModifierType::empty();
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        mods |= match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ModifierType::CONTROL_MASK,
            "alt" => ModifierType::MOD1_MASK,
            "shift" => ModifierType::SHIFT_MASK,
            "meta" | "super" => ModifierType::SUPER_MASK,
            "num" | "keypad" => ModifierType::empty(),
            _ => return None,
        };
    }
    let name = match key_part.to_ascii_lowercase().as_str() {
        "del" | "delete" => "Delete".to_string(),
        "esc" | "escape" => "Escape".to_string(),
        "backspace" => "BackSpace".to_string(),
        "return" | "enter" => "Return".to_string(),
        "ins" | "insert" => "Insert".to_string(),
        "pgup" | "pageup" => "Page_Up".to_string(),
        "pgdown" | "pagedown" => "Page_Down".to_string(),
        "space" => "space".to_string(),
        "tab" => "Tab".to_string(),
        "backtab" => "ISO_Left_Tab".to_string(),
        "print" | "sysreq" => "Print".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pause" => "Pause".to_string(),
        "menu" => "Menu".to_string(),
        _ => {
            let mut chars = key_part.chars();
            match (chars.next(), chars.next()) {
                // Um caractere só: o código da tecla vem do próprio caractere.
                (Some(c), None) => {
                    let lower = c.to_lowercase().next().unwrap_or(c);
                    // SAFETY: função pura do GDK.
                    let keyval = unsafe { gtk::gdk::ffi::gdk_unicode_to_keyval(lower as u32) };
                    return (keyval != 0).then_some((keyval, mods));
                }
                _ => key_part.to_string(), // F1, Home... pelo nome do GDK
            }
        }
    };
    keymap::parse(&name).map(|(k, _)| (k, mods))
}

/// Lê `kglobalshortcutsrc`: "ação=atual,padrão,descrição", com várias teclas
/// separadas por tab ("\t").
fn parse_kde(text: &str) -> Vec<SystemKey> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        if name.starts_with("_k_friendly_name") {
            continue;
        }
        // A descrição é o que vem depois da segunda vírgula. Uma tecla ","
        // aparece como "Ctrl+," e quebraria a conta: essas ficam de fora.
        let mut fields = value.splitn(3, ',');
        let current = fields.next().unwrap_or_default();
        let _default = fields.next();
        let what = fields.next().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(name).to_string();
        for one in current.split("\\t").flat_map(|s| s.split('\t')) {
            if let Some(key) = qt_to_gtk(one) {
                out.push(SystemKey { key, what: what.clone() });
            }
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(xml_unescape(&tag[start..end]))
}

/// Lê o xfce4-keyboard-shortcuts.xml: as teclas são os nomes das
/// propriedades de texto. Valem as da parte "custom" (a que o XFCE usa);
/// se o arquivo não tiver essa parte, as da "default".
fn parse_xfce(text: &str) -> Vec<SystemKey> {
    let mut custom = Vec::new();
    let mut default = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('<') {
        rest = &rest[i..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..=end];
        rest = &rest[end + 1..];
        if tag.starts_with("</property") {
            stack.pop();
            continue;
        }
        if !tag.starts_with("<property") {
            continue;
        }
        let name = xml_attr(tag, "name").unwrap_or_default();
        let closed = tag.ends_with("/>");
        if xml_attr(tag, "type").as_deref() == Some("string") {
            if let Some(key) = keymap::parse(&name) {
                let what = xml_attr(tag, "value").unwrap_or_default();
                let item = SystemKey { key, what };
                if stack.iter().any(|s| s == "custom") {
                    custom.push(item);
                } else if stack.iter().any(|s| s == "default") {
                    default.push(item);
                }
            }
        }
        if !closed {
            stack.push(name);
        }
    }
    if custom.is_empty() {
        default
    } else {
        custom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(accel: &str) -> (u32, ModifierType) {
        keymap::parse(accel).unwrap()
    }

    #[test]
    fn ambiente_pelo_xdg_current_desktop() {
        assert_eq!(desktops("ubuntu:GNOME"), [Desktop::Gnome]);
        assert_eq!(desktops("X-Cinnamon"), [Desktop::Cinnamon]);
        assert_eq!(desktops("KDE"), [Desktop::Kde]);
        assert_eq!(desktops("XFCE"), [Desktop::Xfce]);
        assert_eq!(desktops("MATE"), [Desktop::Mate]);
        assert_eq!(desktops("Hyprland"), []);
        assert_eq!(desktops(""), []);
    }

    #[test]
    fn teclas_do_kde() {
        let text = "[kwin]\n\
                    _k_friendly_name=KWin\n\
                    Walk Through Windows=Alt+Tab\\tMeta+Tab,Alt+Tab,Alternar janelas\n\
                    Lock Session=Meta+L\\tScreensaver,Meta+L\\tScreensaver,Bloquear\n\
                    Kill Window=Meta+Ctrl+Esc,Meta+Ctrl+Esc,Matar\n\
                    Nada=none,none,Nada\n\
                    [org.kde.konsole.desktop]\n\
                    _launch=Ctrl+Alt+T,Ctrl+Alt+T,Konsole\n\
                    Mais=Ctrl++,Ctrl++,Mais\n";
        let list = parse_kde(text);
        assert_eq!(find(&list, k("<Alt>Tab")), Some("Alternar janelas"));
        assert_eq!(find(&list, k("<Control><Alt>t")), Some("Konsole"));
        assert_eq!(find(&list, k("<Super>l")), Some("Bloquear"));
        assert_eq!(find(&list, k("<Control>plus")), Some("Mais"));
        assert!(find(&list, k("<Control>t")).is_none());
    }

    #[test]
    fn teclas_do_xfce() {
        let text = r#"<?xml version="1.0" encoding="UTF-8"?>
<channel name="xfce4-keyboard-shortcuts" version="1.0">
  <property name="commands" type="empty">
    <property name="default" type="empty">
      <property name="&lt;Alt&gt;F2" type="string" value="xfce4-appfinder"/>
    </property>
    <property name="custom" type="empty">
      <property name="&lt;Primary&gt;&lt;Alt&gt;l" type="string" value="xflock4"/>
      <property name="override" type="bool" value="true"/>
    </property>
  </property>
  <property name="xfwm4" type="empty">
    <property name="custom" type="empty">
      <property name="&lt;Alt&gt;F4" type="string" value="close_window_key"/>
    </property>
  </property>
</channel>"#;
        let list = parse_xfce(text);
        assert_eq!(find(&list, k("<Control><Alt>l")), Some("xflock4"));
        assert_eq!(find(&list, k("<Alt>F4")), Some("close_window_key"));
        // Com a parte "custom", a "default" não conta.
        assert!(find(&list, k("<Alt>F2")).is_none());
    }

    #[test]
    fn le_o_sistema_de_verdade_sem_travar() {
        // Lê o ambiente em uso (o que houver nesta máquina): não pode travar
        // nem perder a lista fixa.
        let list = load();
        assert!(find(&list, k("<Alt>Tab")).is_some());
        for s in &list {
            assert_ne!(s.key.0, 0);
        }
        eprintln!("{} teclas do sistema", list.len());
        for s in list.iter().filter(|s| s.key.1.contains(ModifierType::CONTROL_MASK)) {
            eprintln!("  {} — {}", keymap::key_label(s.key.0, s.key.1), s.what);
        }
    }

    #[test]
    fn lista_fixa() {
        let mut list = Vec::new();
        fixed(&mut list);
        assert!(find(&list, k("<Alt>Tab")).is_some());
        assert!(find(&list, k("<Control><Alt>F3")).is_some());
        assert!(find(&list, k("<Control><Alt>t")).is_none());
    }
}
