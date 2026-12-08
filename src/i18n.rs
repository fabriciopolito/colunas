//! Idiomas da interface: Português (Brasil) e English. Na primeira execução
//! vale o idioma do sistema (português em qualquer variante → Português;
//! outro idioma ou desconhecido → English); depois, a escolha guardada.
//!
//! Os textos ficam no código em português e passam pelas macros abaixo, no
//! estilo do gettext (o texto em português é a chave da tradução):
//!
//! - `tr!("Copiar")` — texto simples (`&'static str`);
//! - `tr!("Copiando “{}” para “{}”", nome, pasta)` — com valores (`String`);
//!   `{}` pega os valores em ordem e `{0}`, `{1}`... deixam a tradução
//!   mudar a ordem deles;
//! - `trn!("{} item", "{} itens", n)` — singular/plural (`String`; sem
//!   valores extras, o `{}` recebe o próprio `n`);
//! - `n_!("Texto")` — só marca um texto guardado numa constante; ele é
//!   traduzido onde é mostrado, com `i18n::tr(texto)`.
//!
//! As traduções ficam em `po/en.po` (formato gettext, editável no Poedit),
//! embutido no programa na compilação: nada é traduzido automaticamente e o
//! programa continua sendo um arquivo só. O teste `todos_os_textos_tem_traducao`
//! confere que todo texto marcado no código tem tradução.
//!
//! Datas, horas, números e tamanhos também seguem o idioma escolhido
//! (`format_date`, `format_number`, `format_size`...).
//!
//! A troca de idioma vale na hora: `set_language` guarda a escolha e avisa
//! quem se inscreveu em `connect_changed` (as janelas se refazem no idioma
//! novo, mantendo as abas abertas).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::{Display, Write as _};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use gtk::prelude::*;
use gtk::{gio, glib};

/// Texto traduzido. Veja a documentação do módulo.
macro_rules! tr {
    ($s:literal $(,)?) => {
        $crate::i18n::tr($s)
    };
    ($s:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($s), &[$(&$arg as &dyn ::std::fmt::Display),+])
    };
}

/// Texto traduzido com singular e plural, conforme `n`.
macro_rules! trn {
    ($one:literal, $other:literal, $n:expr $(,)?) => {{
        let n = $n;
        $crate::i18n::fill($crate::i18n::trn($one, $other, n as u64), &[&n as &dyn ::std::fmt::Display])
    }};
    ($one:literal, $other:literal, $n:expr, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::trn($one, $other, ($n) as u64),
            &[$(&$arg as &dyn ::std::fmt::Display),+],
        )
    };
}

/// Texto traduzido conforme o contexto (`msgctxt` no .po), para o mesmo
/// texto em português ter traduções diferentes ("Voltar" no aviso de
/// alterações não salvas é "Keep Editing", não "Back").
macro_rules! trc {
    ($ctx:literal, $s:literal $(,)?) => {
        $crate::i18n::trc($ctx, $s)
    };
}

/// Marca um texto para tradução sem traduzir ainda (para constantes).
macro_rules! n_ {
    ($s:literal) => {
        $s
    };
}

// ----------------------------------------------------------------------
// Idioma atual
// ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lang {
    PtBr,
    En,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::PtBr, Lang::En];

    /// Código guardado nas preferências.
    pub fn code(self) -> &'static str {
        match self {
            Lang::PtBr => "pt-BR",
            Lang::En => "en",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code().eq_ignore_ascii_case(code))
    }

    /// Nome do idioma nele mesmo (não se traduz).
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::PtBr => "Português (Brasil)",
            Lang::En => "English",
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// Nos testes, cada um escolhe o idioma só para a própria thread.
    static TEST_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

/// Idioma em uso (pode ser lido de qualquer thread).
pub fn current() -> Lang {
    #[cfg(test)]
    if let Some(lang) = TEST_LANG.with(|l| l.get()) {
        return lang;
    }
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::PtBr,
    }
}

fn store(lang: Lang) {
    CURRENT.store(if lang == Lang::En { 1 } else { 0 }, Ordering::Relaxed);
}

thread_local! {
    static LISTENERS: RefCell<Vec<Box<dyn Fn()>>> = RefCell::new(Vec::new());
}

/// Lê o idioma guardado. Chamado no começo do `main`, antes do GTK.
/// Na primeira execução (nada guardado), usa o idioma do sistema e guarda.
pub fn init() {
    let _ = ORIGINAL_LANGUAGE.set(std::env::var_os("LANGUAGE"));
    let lang = match crate::settings::load_language().and_then(|c| Lang::from_code(&c)) {
        Some(lang) => lang,
        None => {
            let lang = detect_system_language();
            crate::settings::save_language(lang.code());
            lang
        }
    };
    store(lang);
    apply_to_toolkit(lang, false);
}

// ----------------------------------------------------------------------
// Idioma do sistema (primeira execução)
// ----------------------------------------------------------------------

/// Variáveis de locale, na ordem de prioridade do gettext/glibc.
const LOCALE_VARS: [&str; 4] = ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"];

/// Arquivos onde as distribuições guardam o locale do sistema:
/// systemd (Arch, Fedora, openSUSE, Debian/Ubuntu novos), Debian/Ubuntu,
/// RHEL/CentOS antigos, Gentoo e Void.
const LOCALE_FILES: [&str; 5] = [
    "/etc/locale.conf",
    "/etc/default/locale",
    "/etc/sysconfig/i18n",
    "/etc/env.d/02locale",
    "/etc/locale",
];

/// Português (qualquer variante) se o sistema pede português; senão, ou se
/// não der para saber, inglês.
fn detect_system_language() -> Lang {
    let env = |name: &str| std::env::var(name).ok();
    let mut files: Vec<String> = Vec::new();
    // Locale do usuário (systemd) antes do locale do sistema.
    if let Some(dir) = env("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .or_else(|| env("HOME").map(|h| format!("{h}/.config")))
    {
        files.push(format!("{dir}/locale.conf"));
    }
    files.extend(LOCALE_FILES.iter().map(|f| f.to_string()));
    language_from_sources(env, files.iter().filter_map(|f| std::fs::read_to_string(f).ok()))
}

/// Decide o idioma pelas variáveis de ambiente (`env`) e, se nenhuma
/// disser o idioma, pelo conteúdo dos arquivos de locale, em ordem.
fn language_from_sources(env: impl Fn(&str) -> Option<String>, files: impl IntoIterator<Item = String>) -> Lang {
    let from_env = LOCALE_VARS.iter().find_map(|v| env(v).and_then(|value| locale_language(&value)));
    let found = from_env.or_else(|| {
        files.into_iter().find_map(|text| {
            let vars = parse_locale_file(&text);
            LOCALE_VARS.iter().find_map(|v| {
                vars.iter().find(|(k, _)| k == v).and_then(|(_, value)| locale_language(value))
            })
        })
    });
    match found.as_deref() {
        Some("pt") => Lang::PtBr,
        _ => Lang::En,
    }
}

/// Código do idioma de um valor de locale: "pt_BR.UTF-8" → "pt",
/// "pt_PT:en" (lista do LANGUAGE) → "pt". `None` para vazio, "C" e "POSIX",
/// que não dizem idioma nenhum.
fn locale_language(value: &str) -> Option<String> {
    value.split(':').find_map(|entry| {
        let code = entry.trim().split(['_', '-', '.', '@']).next()?.to_ascii_lowercase();
        let known = !code.is_empty() && code != "c" && code != "posix" && code.chars().all(|c| c.is_ascii_alphabetic());
        known.then_some(code)
    })
}

/// Pares NOME=valor de um arquivo de locale (aceita `export`, aspas e
/// comentários).
fn parse_locale_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
            let (key, value) = line.split_once('=')?;
            let value = value.split('#').next().unwrap_or("").trim();
            let value = value.trim_matches(|c| c == '"' || c == '\'');
            Some((key.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Troca o idioma da interface, guarda a escolha e avisa as janelas.
pub fn set_language(lang: Lang) {
    if lang == current() {
        return;
    }
    store(lang);
    crate::settings::save_language(lang.code());
    apply_to_toolkit(lang, true);
    LISTENERS.with(|l| {
        for f in l.borrow().iter() {
            f();
        }
    });
}

/// `f` roda sempre que o idioma mudar.
pub fn connect_changed(f: impl Fn() + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

// ----------------------------------------------------------------------
// Textos do próprio GTK/GLib ("Cancelar" do seletor de arquivos, menus
// dos campos de texto, mensagens de erro do sistema...)
// ----------------------------------------------------------------------

/// Valor de LANGUAGE quando o programa abriu (devolvido aos programas que
/// o Colunas abre, para eles seguirem o idioma do sistema).
static ORIGINAL_LANGUAGE: OnceLock<Option<OsString>> = OnceLock::new();

/// O LANGUAGE de quando o Colunas abriu (o que os programas abertos por
/// ele devem receber).
pub fn original_language() -> Option<OsString> {
    ORIGINAL_LANGUAGE.get().cloned().flatten()
}

/// Faz as traduções do GTK e do GLib seguirem o idioma escolhido, pela
/// variável LANGUAGE do gettext.
fn apply_to_toolkit(lang: Lang, running: bool) {
    let value: OsString = match (lang, original_language()) {
        // O sistema já pede português: fica como está.
        (Lang::PtBr, Some(orig)) if orig.to_string_lossy().starts_with("pt") => orig,
        (Lang::PtBr, _) => "pt_BR:pt".into(),
        (Lang::En, _) => "en_US:en".into(),
    };
    // Feito na thread da interface, no começo ou na troca pelo menu.
    std::env::set_var("LANGUAGE", value);
    if running {
        // Refazer o LC_MESSAGES faz o gettext esquecer as traduções já
        // buscadas e reler a variável LANGUAGE.
        unsafe {
            libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
        }
    }
}

/// Programas abertos pelo Colunas seguem o idioma do sistema, não o do Colunas.
pub fn prepare_launcher(launcher: &gio::SubprocessLauncher) {
    match original_language() {
        Some(v) => launcher.setenv("LANGUAGE", v, true),
        None => launcher.unsetenv("LANGUAGE"),
    }
}

pub fn prepare_launch_context(ctx: &impl IsA<gio::AppLaunchContext>) {
    match original_language() {
        Some(v) => ctx.setenv("LANGUAGE", v),
        None => ctx.unsetenv("LANGUAGE"),
    }
}

pub fn prepare_command(cmd: &mut std::process::Command) {
    match original_language() {
        Some(v) => cmd.env("LANGUAGE", v),
        None => cmd.env_remove("LANGUAGE"),
    };
}

// ----------------------------------------------------------------------
// Catálogo de traduções (po/en.po)
// ----------------------------------------------------------------------

const EN_PO: &str = include_str!("../po/en.po");

/// Separa o contexto do texto na chave (como no gettext).
const CTX_SEP: char = '\u{4}';

struct Translation {
    one: &'static str,
    other: Option<&'static str>,
}

fn english() -> &'static HashMap<String, Translation> {
    static EN: OnceLock<HashMap<String, Translation>> = OnceLock::new();
    EN.get_or_init(|| {
        parse_po(EN_PO)
            .into_iter()
            .filter(|e| !e.msgstr.is_empty() && !e.msgstr[0].is_empty())
            .map(|e| {
                let key = match e.msgctxt {
                    Some(ctx) => format!("{ctx}{CTX_SEP}{}", e.msgid),
                    None => e.msgid,
                };
                let mut forms = e.msgstr.into_iter().map(|s| &*Box::leak(s.into_boxed_str()));
                let one = forms.next().unwrap_or_default();
                (key, Translation { one, other: forms.next() })
            })
            .collect()
    })
}

/// Um registro do arquivo .po.
#[derive(Default, Debug)]
pub(crate) struct PoEntry {
    pub msgctxt: Option<String>,
    pub msgid: String,
    pub msgid_plural: Option<String>,
    pub msgstr: Vec<String>,
}

/// Lê o formato .po (o suficiente para o que o Colunas usa: msgctxt,
/// msgid, msgid_plural, msgstr e msgstr[n], com textos em várias linhas).
pub(crate) fn parse_po(text: &str) -> Vec<PoEntry> {
    #[derive(PartialEq)]
    enum Field {
        None,
        Ctxt,
        Id,
        Plural,
        Str(usize),
    }
    let mut out = Vec::new();
    let mut cur = PoEntry::default();
    let mut field = Field::None;
    let mut started = false;
    let finish = |cur: &mut PoEntry, out: &mut Vec<PoEntry>, started: &mut bool| {
        if *started && !cur.msgid.is_empty() {
            out.push(std::mem::take(cur));
        }
        *cur = PoEntry::default();
        *started = false;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (keyword, rest) = match line.find(' ') {
            Some(i) if !line.starts_with('"') => (&line[..i], line[i..].trim()),
            _ => ("", line),
        };
        let value = unquote(rest);
        match keyword {
            "msgctxt" => {
                finish(&mut cur, &mut out, &mut started);
                started = true;
                cur.msgctxt = Some(value);
                field = Field::Ctxt;
            }
            "msgid" => {
                if field != Field::Ctxt {
                    finish(&mut cur, &mut out, &mut started);
                }
                started = true;
                cur.msgid = value;
                field = Field::Id;
            }
            "msgid_plural" => {
                cur.msgid_plural = Some(value);
                field = Field::Plural;
            }
            k if k.starts_with("msgstr") => {
                let n = k
                    .strip_prefix("msgstr[")
                    .and_then(|r| r.strip_suffix(']'))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                if cur.msgstr.len() <= n {
                    cur.msgstr.resize(n + 1, String::new());
                }
                cur.msgstr[n] = value;
                field = Field::Str(n);
            }
            "" => match field {
                Field::Ctxt => cur.msgctxt.get_or_insert_with(String::new).push_str(&value),
                Field::Id => cur.msgid.push_str(&value),
                Field::Plural => cur.msgid_plural.get_or_insert_with(String::new).push_str(&value),
                Field::Str(n) => cur.msgstr[n].push_str(&value),
                Field::None => {}
            },
            _ => {}
        }
    }
    finish(&mut cur, &mut out, &mut started);
    out
}

/// `"texto \"entre aspas\"\n"` → texto "entre aspas" + quebra de linha.
fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

// ----------------------------------------------------------------------
// Tradução
// ----------------------------------------------------------------------

/// Tradução de um texto (o próprio texto em português, ou se faltar a
/// tradução).
pub fn tr<'a>(msgid: &'a str) -> &'a str {
    if current() == Lang::PtBr {
        return msgid;
    }
    english().get(msgid).map(|t| t.one).unwrap_or(msgid)
}

/// Tradução de um texto num contexto (`msgctxt`).
pub fn trc<'a>(ctx: &str, msgid: &'a str) -> &'a str {
    if current() == Lang::PtBr {
        return msgid;
    }
    english().get(&format!("{ctx}{CTX_SEP}{msgid}")).map(|t| t.one).unwrap_or(msgid)
}

/// Singular (`n == 1`) ou plural, traduzido.
pub fn trn<'a>(one: &'a str, other: &'a str, n: u64) -> &'a str {
    if current() == Lang::PtBr {
        return if n == 1 { one } else { other };
    }
    match english().get(one) {
        Some(t) if n == 1 => t.one,
        Some(t) => t.other.unwrap_or(t.one),
        None if n == 1 => one,
        None => other,
    }
}

/// Troca `{}` (em ordem) e `{0}`, `{1}`... pelos valores. `{{` e `}}`
/// viram `{` e `}`.
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut next = 0;
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if tail.starts_with('{') {
            if let Some(end) = tail.find('}') {
                let inner = &tail[1..end];
                let index = if inner.is_empty() {
                    next += 1;
                    Some(next - 1)
                } else {
                    inner.parse::<usize>().ok()
                };
                if let Some(arg) = index.and_then(|k| args.get(k)) {
                    let _ = write!(out, "{arg}");
                    rest = &tail[end + 1..];
                    continue;
                }
            }
        }
        out.push_str(&tail[..1]);
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

// ----------------------------------------------------------------------
// Números, tamanhos, datas e horas
// ----------------------------------------------------------------------

/// Separador decimal do idioma ("," ou ".").
pub fn decimal_separator() -> char {
    match current() {
        Lang::PtBr => ',',
        Lang::En => '.',
    }
}

fn thousands_separator() -> char {
    match current() {
        Lang::PtBr => '.',
        Lang::En => ',',
    }
}

/// Número inteiro com separador de milhar: "12.345" ou "12,345".
pub fn format_number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(thousands_separator());
        }
        out.push(c);
    }
    out
}

/// Número com casas decimais: "2,5" ou "2.5".
pub fn format_decimal(value: f64, decimals: usize) -> String {
    let s = format!("{value:.decimals$}");
    if decimal_separator() == '.' {
        s
    } else {
        s.replace('.', ",")
    }
}

/// Tamanho legível ("2,3 MB" / "2.3 MB"), com as mesmas unidades do GLib
/// (múltiplos de 1000).
pub fn format_size(size: u64) -> String {
    const UNITS: [&str; 6] = ["kB", "MB", "GB", "TB", "PB", "EB"];
    if size < 1000 {
        return trn!("{} byte", "{} bytes", size);
    }
    let mut value = size as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{} {}", format_decimal(value, 1), UNITS[unit])
}

/// Hora: "14:05" ou "2:05 PM".
pub fn format_time(dt: &glib::DateTime) -> String {
    format_hm(dt.hour(), dt.minute())
}

/// Hora e minuto: "14:05" ou "2:05 PM".
pub fn format_hm(hour: i32, minute: i32) -> String {
    match current() {
        Lang::PtBr => format!("{hour:02}:{minute:02}"),
        Lang::En => {
            let h12 = if hour % 12 == 0 { 12 } else { hour % 12 };
            format!("{h12}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" })
        }
    }
}

const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Dia, mês e ano: "21/11/2026" ou "Nov 21, 2026".
pub fn format_day(year: i32, month: i32, day: i32) -> String {
    match current() {
        Lang::PtBr => format!("{day:02}/{month:02}/{year}"),
        Lang::En => {
            let m = MONTHS_EN.get((month - 1).clamp(0, 11) as usize).copied().unwrap_or("");
            format!("{m} {day}, {year}")
        }
    }
}

/// Dia e mês, sem o ano: "21/11" ou "Nov 21".
pub fn format_day_month(month: i32, day: i32) -> String {
    match current() {
        Lang::PtBr => format!("{day:02}/{month:02}"),
        Lang::En => {
            let m = MONTHS_EN.get((month - 1).clamp(0, 11) as usize).copied().unwrap_or("");
            format!("{m} {day}")
        }
    }
}

/// Data de um `DateTime` (no fuso em que ele está).
pub fn format_date_only(dt: &glib::DateTime) -> String {
    format_day(dt.year(), dt.month(), dt.day_of_month())
}

/// Data e hora: "21/11/2026 às 14:05" ou "Nov 21, 2026 at 2:05 PM".
pub fn format_date_time(dt: &glib::DateTime) -> String {
    tr!("{} às {}", format_date_only(dt), format_time(dt))
}

/// Descrição de um tipo de arquivo no idioma escolhido ("Imagem PNG" /
/// "PNG image"), lida do banco de tipos do sistema (shared-mime-info).
/// `None` se o tipo não estiver lá.
pub fn mime_description(content_type: &str) -> Option<String> {
    if content_type.contains("..") || !content_type.contains('/') {
        return None;
    }
    let wanted: &[&str] = match current() {
        Lang::PtBr => &["pt_BR", "pt"],
        Lang::En => &["en_US", "en", ""],
    };
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for dir in dirs {
        let Ok(xml) = std::fs::read_to_string(dir.join("mime").join(format!("{content_type}.xml"))) else {
            continue;
        };
        let comments = mime_comments(&xml);
        for lang in wanted {
            if let Some((_, text)) = comments.iter().find(|(l, _)| l == lang) {
                return Some(text.clone());
            }
        }
        return None;
    }
    None
}

/// Pares (idioma, texto) das tags <comment> de um arquivo de tipo do
/// shared-mime-info. Sem idioma = inglês.
fn mime_comments(xml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<comment") {
        rest = &rest[start + 8..];
        let Some(close) = rest.find('>') else { break };
        let attrs = &rest[..close];
        let Some(end) = rest.find("</comment>") else { break };
        let text = &rest[close + 1..end];
        rest = &rest[end..];
        let lang = attrs
            .split("xml:lang=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or("")
            .to_string();
        let text = text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&");
        out.push((lang, text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preenche_valores() {
        assert_eq!(fill("{} de {}", &[&1, &"dois"]), "1 de dois");
        assert_eq!(fill("{1} before {0}", &[&"a", &"b"]), "b before a");
        assert_eq!(fill("{{literal}} {}", &[&3]), "{literal} 3");
        assert_eq!(fill("sem valores", &[]), "sem valores");
        assert_eq!(fill("{} e {}", &[&1]), "1 e {}");
    }

    #[test]
    fn le_po() {
        let po = "# comentário\nmsgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain\\n\"\n\n\
                  msgid \"Copiar\"\nmsgstr \"Copy\"\n\n\
                  msgctxt \"menu\"\nmsgid \"Ir\"\nmsgstr \"Go\"\n\n\
                  msgid \"{} item\"\nmsgid_plural \"{} itens\"\nmsgstr[0] \"{} item\"\nmsgstr[1] \"{} items\"\n\n\
                  msgid \"\"\n\"Linha 1\\n\"\n\"Linha \\\"2\\\"\"\nmsgstr \"Line 1\\nLine \\\"2\\\"\"\n";
        let e = parse_po(po);
        assert_eq!(e.len(), 4);
        assert_eq!((e[0].msgid.as_str(), e[0].msgstr[0].as_str()), ("Copiar", "Copy"));
        assert_eq!(e[1].msgctxt.as_deref(), Some("menu"));
        assert_eq!(e[2].msgstr, vec!["{} item".to_string(), "{} items".to_string()]);
        assert_eq!(e[3].msgid, "Linha 1\nLinha \"2\"");
        assert_eq!(e[3].msgstr[0], "Line 1\nLine \"2\"");
    }

    fn detect(vars: &[(&str, &str)], files: &[&str]) -> Lang {
        let env = |name: &str| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
        language_from_sources(env, files.iter().map(|f| f.to_string()))
    }

    #[test]
    fn idioma_do_sistema_pelas_variaveis() {
        assert_eq!(detect(&[("LANG", "pt_BR.UTF-8")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LANG", "pt_PT.UTF-8")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LANG", "pt_AO.utf8")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LANG", "pt")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LANG", "de_DE.UTF-8")], &[]), Lang::En);
        assert_eq!(detect(&[("LANG", "es_ES@euro")], &[]), Lang::En);
        // Ordem do gettext: LANGUAGE > LC_ALL > LC_MESSAGES > LANG.
        assert_eq!(detect(&[("LANGUAGE", "pt_BR:en"), ("LANG", "en_US.UTF-8")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LC_ALL", "fr_FR.UTF-8"), ("LANG", "pt_BR.UTF-8")], &[]), Lang::En);
        assert_eq!(detect(&[("LC_MESSAGES", "pt_BR.UTF-8"), ("LANG", "en_US.UTF-8")], &[]), Lang::PtBr);
        // C/POSIX e vazio não dizem idioma: passa para a próxima.
        assert_eq!(detect(&[("LANGUAGE", ""), ("LC_ALL", "C.UTF-8"), ("LANG", "pt_BR.UTF-8")], &[]), Lang::PtBr);
        // Nada definido: inglês.
        assert_eq!(detect(&[], &[]), Lang::En);
        assert_eq!(detect(&[("LANG", "C")], &[]), Lang::En);
    }

    #[test]
    fn idioma_do_sistema_pelos_arquivos() {
        // /etc/locale.conf (systemd)
        assert_eq!(detect(&[], &["LANG=pt_BR.UTF-8\n"]), Lang::PtBr);
        // /etc/default/locale (Debian/Ubuntu), com aspas e comentários
        assert_eq!(detect(&[], &["#  File generated by update-locale\nLANG=\"pt_PT.UTF-8\"\nLANGUAGE=\"pt_PT:pt\"\n"]), Lang::PtBr);
        // /etc/env.d/02locale (Gentoo) e export
        assert_eq!(detect(&[], &["export LC_MESSAGES='pt_BR.utf8' # mensagens\n"]), Lang::PtBr);
        assert_eq!(detect(&[], &["LANG=en_GB.UTF-8\n"]), Lang::En);
        // Arquivo sem idioma: vale o próximo.
        assert_eq!(detect(&[], &["KEYMAP=br-abnt2\n", "LANG=pt_BR.UTF-8\n"]), Lang::PtBr);
        // As variáveis de ambiente vêm antes dos arquivos.
        assert_eq!(detect(&[("LANG", "en_US.UTF-8")], &["LANG=pt_BR.UTF-8\n"]), Lang::En);
        assert_eq!(detect(&[("LANG", "C.UTF-8")], &["LANG=pt_BR.UTF-8\n"]), Lang::PtBr);
    }

    #[test]
    fn comentarios_do_tipo() {
        let xml = "<comment>PNG image</comment>\n<comment xml:lang=\"pt_BR\">Imagem PNG</comment>";
        let c = mime_comments(xml);
        assert_eq!(c[0], ("".to_string(), "PNG image".to_string()));
        assert_eq!(c[1], ("pt_BR".to_string(), "Imagem PNG".to_string()));
    }

    /// Lê os textos literais marcados com tr!, trn! e n_! no código.
    fn marked_strings() -> Vec<(String, Option<String>, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let file = path.file_name().unwrap().to_string_lossy().to_string();
            // Só o código antes dos testes de cada arquivo.
            let code: String = src
                .split("\n#[cfg(test)]")
                .next()
                .unwrap()
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .map(|l| format!("{l}\n"))
                .collect();
            let code = code.as_str();
            for macro_name in ["tr!(", "trn!(", "n_!(", "trc!("] {
                let mut rest = code;
                while let Some(i) = rest.find(macro_name) {
                    let before = rest[..i].chars().last();
                    rest = &rest[i + macro_name.len()..];
                    if before.map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false) {
                        continue;
                    }
                    let mut lits = Vec::new();
                    let mut r = rest.trim_start();
                    for _ in 0..2 {
                        let Some((lit, after)) = rust_literal(r) else { break };
                        lits.push(lit);
                        r = after.trim_start();
                        if !r.starts_with(',') {
                            break;
                        }
                        r = r[1..].trim_start();
                    }
                    if lits.is_empty() {
                        continue;
                    }
                    if macro_name == "trc!(" {
                        // trc!("contexto", "texto")
                        if let [ctx, msgid] = &lits[..] {
                            out.push((msgid.clone(), Some(ctx.clone()), file.clone()));
                        }
                        continue;
                    }
                    out.push((lits[0].clone(), None, file.clone()));
                }
            }
        }
        out
    }

    /// Lê um literal de texto do Rust no começo de `s`.
    fn rust_literal(s: &str) -> Option<(String, &str)> {
        let body = s.strip_prefix('"')?;
        let mut out = String::new();
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Some((out, &body[i + 1..])),
                '\\' => match chars.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '0' => out.push('\0'),
                    '\n' => {
                        // Continuação de linha: pula os espaços seguintes.
                        let rest = &body[i + 2..];
                        let skip = rest.len() - rest.trim_start().len();
                        for _ in 0..rest[..skip].chars().count() {
                            chars.next();
                        }
                    }
                    'u' => {
                        let rest = &body[i + 2..];
                        let end = rest.find('}')?;
                        let code = u32::from_str_radix(&rest[1..end], 16).ok()?;
                        out.push(char::from_u32(code)?);
                        for _ in 0..=end {
                            chars.next();
                        }
                    }
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        None
    }

    fn in_english<R>(f: impl FnOnce() -> R) -> R {
        TEST_LANG.with(|l| l.set(Some(Lang::En)));
        let r = f();
        TEST_LANG.with(|l| l.set(None));
        r
    }

    #[test]
    fn ingles_e_portugues() {
        TEST_LANG.with(|l| l.set(Some(Lang::PtBr)));
        assert_eq!(tr!("Copiar"), "Copiar");
        assert_eq!(trn!("{} item", "{} itens", 3), "3 itens");
        assert_eq!(format_size(2_345_678), "2,3 MB");
        assert_eq!(format_size(1), "1 byte");
        assert_eq!(format_number(1_234_567), "1.234.567");
        assert_eq!(format_day(2026, 11, 5), "05/11/2026");
        assert_eq!(format_hm(14, 5), "14:05");
        TEST_LANG.with(|l| l.set(None));

        in_english(|| {
            assert_eq!(tr!("Copiar"), "Copy");
            assert_eq!(tr!("Copiando {} para “{}”", "3 items", "Docs"), "Copying 3 items to “Docs”");
            assert_eq!(trn!("{} item", "{} itens", 1), "1 item");
            assert_eq!(trn!("{} item", "{} itens", 3), "3 items");
            assert_eq!(format_size(2_345_678), "2.3 MB");
            assert_eq!(format_size(500), "500 bytes");
            assert_eq!(format_number(1_234_567), "1,234,567");
            assert_eq!(format_day(2026, 11, 5), "Nov 5, 2026");
            assert_eq!(format_hm(14, 5), "2:05 PM");
            assert_eq!(format_hm(0, 30), "12:30 AM");
            // Texto sem tradução continua aparecendo (em português).
            assert_eq!(tr("texto sem tradução"), "texto sem tradução");
        });
    }

    #[test]
    fn todos_os_textos_tem_traducao() {
        let po = parse_po(EN_PO);
        let mut missing = Vec::new();
        for (msgid, ctx, file) in marked_strings() {
            let found = po.iter().any(|e| {
                e.msgid == msgid && e.msgctxt == ctx && e.msgstr.first().map(|s| !s.is_empty()).unwrap_or(false)
            });
            if !found {
                missing.push(format!("{file}: {msgid:?}"));
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "Textos sem tradução em po/en.po:\n{}", missing.join("\n"));
    }

    #[test]
    fn plurais_tem_as_duas_formas() {
        for e in parse_po(EN_PO) {
            if e.msgid_plural.is_some() {
                assert!(e.msgstr.len() == 2 && e.msgstr.iter().all(|s| !s.is_empty()), "{:?}", e.msgid);
            }
        }
    }

    #[test]
    fn traducoes_tem_os_mesmos_valores() {
        // A tradução precisa ter a mesma quantidade de {} que o original.
        let count = |s: &str| s.matches('{').count() - 2 * s.matches("{{").count();
        for e in parse_po(EN_PO) {
            for (i, s) in e.msgstr.iter().enumerate() {
                let original = if i == 0 { &e.msgid } else { e.msgid_plural.as_ref().unwrap_or(&e.msgid) };
                assert_eq!(count(original), count(s), "valores diferentes em {:?}", e.msgid);
            }
        }
    }
}
