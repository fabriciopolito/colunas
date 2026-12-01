//! Proveniência: de onde veio um arquivo e com quais programas ele já foi
//! aberto.
//!
//! - Navegadores baseados no Chromium (Chrome, Chromium, Brave, Edge...), o
//!   `wget --xattr` e o `curl --xattr` gravam o endereço de onde o arquivo
//!   foi baixado nos "atributos estendidos" do arquivo
//!   (`user.xdg.origin.url` e `user.xdg.referrer.url`). O GIO lê esses
//!   atributos como `xattr::xdg.origin.url`. O Firefox nem sempre grava.
//! - O histórico de "aberto com" vem da lista de arquivos recentes do
//!   sistema (`~/.local/share/recently-used.xbel`), a mesma de "Recentes".

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::util;

pub const ORIGIN_ATTR: &str = "xattr::xdg.origin.url";
pub const REFERRER_ATTR: &str = "xattr::xdg.referrer.url";

/// Endereço de onde o arquivo foi baixado, se o programa que baixou gravou.
pub fn origin_url(info: &gio::FileInfo) -> Option<String> {
    attr(info, ORIGIN_ATTR)
}

fn attr(info: &gio::FileInfo, name: &str) -> Option<String> {
    if !info.has_attribute(name) {
        return None;
    }
    // O GIO entrega o valor "escapado" (\x.. para bytes especiais).
    let raw = info.attribute_as_string(name)?.to_string();
    let value = unescape(&raw);
    let value = value.trim().trim_end_matches('\0').to_string();
    (!value.is_empty()).then_some(value)
}

/// Desfaz o escape do GIO ("\x20" → " ").
fn unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Ok(b) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                out.push(b);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Nome do site: "https://www.banco.com.br/extrato?x=1" → "banco.com.br".
pub fn site(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next()?;
    // Tira usuário/senha e porta.
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?;
    let host = host.strip_prefix("www.").unwrap_or(host).to_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Site de origem para a coluna "Origem" da Lista ("" se não houver).
pub fn site_of(info: &gio::FileInfo) -> String {
    origin_url(info).and_then(|u| site(&u)).unwrap_or_default()
}

/// Linhas para o painel de pré-visualização: "Baixado de", "Endereço",
/// "Página" e "Aberto com". Vazio se não houver nada a mostrar.
pub fn rows(file: &gio::File, info: &gio::FileInfo) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(url) = origin_url(info) {
        if let Some(site) = site(&url) {
            rows.push((tr!("Baixado de").to_string(), site));
        }
        if !url.starts_with("data:") && !url.starts_with("blob:") {
            rows.push((tr!("Endereço").to_string(), shorten(&url)));
        }
    }
    if let Some(page) = attr(info, REFERRER_ATTR) {
        rows.push((tr!("Página").to_string(), shorten(&page)));
    }
    rows.extend(opened_with(file));
    rows
}

/// Endereços enormes (com códigos de rastreio) ficam com no máximo 160
/// caracteres no painel.
fn shorten(url: &str) -> String {
    if url.chars().count() <= 160 {
        return url.to_string();
    }
    let cut: String = url.chars().take(160).collect();
    format!("{cut}…")
}

/// "Aberto com": programas que abriram o arquivo, quantas vezes e quando
/// foi a última.
fn opened_with(file: &gio::File) -> Vec<(String, String)> {
    let uri = file.uri();
    let Some(manager) = gtk::RecentManager::default() else { return Vec::new() };
    let Ok(Some(info)) = manager.lookup_item(&uri) else {
        return Vec::new();
    };
    let mut apps: Vec<(String, u32, Option<glib::DateTime>)> = info
        .applications()
        .iter()
        .filter_map(|name| {
            let (_, count, when) = info.application_info(name)?;
            // O GTK3 entrega a data como segundos desde 1970.
            Some((name.to_string(), count, glib::DateTime::from_unix_local(when).ok()))
        })
        .collect();
    // Mais recente primeiro.
    apps.sort_by_key(|(_, _, when)| std::cmp::Reverse(when.as_ref().map(|w| w.to_unix()).unwrap_or(0)));
    apps.iter()
        .take(5)
        .enumerate()
        .map(|(i, (name, count, when))| {
            let times = match count {
                0 | 1 => String::new(),
                n => tr!(", {} vezes", n),
            };
            let last = when
                .as_ref()
                .filter(|w| w.to_unix() > 0)
                .map(|w| tr!(" — última em {}", util::format_date(w)))
                .unwrap_or_default();
            let key = if i == 0 { tr!("Aberto com") } else { "" };
            (key.to_string(), format!("{name}{times}{last}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nome_do_site() {
        assert_eq!(site("https://www.banco.com.br/extrato?x=1").as_deref(), Some("banco.com.br"));
        assert_eq!(site("http://user:pw@exemplo.org:8080/a").as_deref(), Some("exemplo.org"));
        assert_eq!(site("https://GitHub.com").as_deref(), Some("github.com"));
        assert_eq!(unescape("a\\x20b"), "a b");
    }
}
