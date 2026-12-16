//! Idiomas da interface (`Lang`): Português (Brasil), English, Español,
//! Deutsch, Français, Italiano, Русский, 简体中文 e 日本語. Na primeira
//! execução vale o idioma do sistema, em qualquer variante regional (chinês
//! só o simplificado; idioma sem tradução ou desconhecido → English); depois,
//! a escolha guardada.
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
//! As traduções ficam em `po/<idioma>.po` (formato gettext, editável no
//! Poedit), embutidas no programa na compilação: nada é traduzido
//! automaticamente e o programa continua sendo um arquivo só. Cada arquivo só
//! é lido quando o idioma dele é usado. Se faltar um texto num idioma, aparece
//! o inglês e, se também faltar, o português. O teste
//! `todos_os_textos_tem_traducao` confere que nada falta.
//!
//! Para acrescentar um idioma: `po/xx.po`, uma linha em `Lang` e as respostas
//! que o compilador pedir (nome, código, plural, formatos).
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
    Es,
    De,
    Fr,
    It,
    Ru,
    ZhCn,
    Ja,
}

impl Lang {
    /// Todos, na ordem do menu (a mesma do `enum`: `store` e `current`
    /// guardam a posição).
    pub const ALL: [Lang; 9] =
        [Lang::PtBr, Lang::En, Lang::Es, Lang::De, Lang::Fr, Lang::It, Lang::Ru, Lang::ZhCn, Lang::Ja];

    /// Código guardado nas preferências.
    pub fn code(self) -> &'static str {
        match self {
            Lang::PtBr => "pt-BR",
            Lang::En => "en",
            Lang::Es => "es",
            Lang::De => "de",
            Lang::Fr => "fr",
            Lang::It => "it",
            Lang::Ru => "ru",
            Lang::ZhCn => "zh_CN",
            Lang::Ja => "ja",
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
            Lang::Es => "Español",
            Lang::De => "Deutsch",
            Lang::Fr => "Français",
            Lang::It => "Italiano",
            Lang::Ru => "Русский",
            Lang::ZhCn => "简体中文",
            Lang::Ja => "日本語",
        }
    }

    /// Arquivo de traduções (`None` no português, que é o texto do código).
    fn po(self) -> Option<&'static str> {
        match self {
            Lang::PtBr => None,
            Lang::En => Some(include_str!("../po/en.po")),
            Lang::Es => Some(include_str!("../po/es.po")),
            Lang::De => Some(include_str!("../po/de.po")),
            Lang::Fr => Some(include_str!("../po/fr.po")),
            Lang::It => Some(include_str!("../po/it.po")),
            Lang::Ru => Some(include_str!("../po/ru.po")),
            Lang::ZhCn => Some(include_str!("../po/zh_CN.po")),
            Lang::Ja => Some(include_str!("../po/ja.po")),
        }
    }

    /// Quantas formas de plural o idioma tem (`nplurals` do .po).
    fn plural_forms(self) -> usize {
        match self {
            Lang::ZhCn | Lang::Ja => 1,
            Lang::Ru => 3,
            _ => 2,
        }
    }

    /// Qual forma usar para `n` (`plural` do .po).
    fn plural_index(self, n: u64) -> usize {
        match self {
            Lang::ZhCn | Lang::Ja => 0,
            Lang::Fr => (n > 1) as usize,
            // 1, 21, 31... / 2 a 4, 22 a 24... / 0, 5 a 20, 25 a 30...
            Lang::Ru => match (n % 10, n % 100) {
                (1, teens) if teens != 11 => 0,
                (2..=4, teens) if !(12..=14).contains(&teens) => 1,
                _ => 2,
            },
            _ => (n != 1) as usize,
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
    Lang::ALL.get(CURRENT.load(Ordering::Relaxed) as usize).copied().unwrap_or(Lang::PtBr)
}

fn store(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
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

/// O idioma que o sistema pede, se o Colunas o tiver; senão, ou se não der
/// para saber, inglês.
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
    found.unwrap_or(Lang::En)
}

/// Idioma da interface para um valor de locale: "pt_BR.UTF-8" → português,
/// "de_AT:de" (lista do LANGUAGE) → alemão, "nl_NL" (sem tradução) → inglês.
/// `None` para vazio, "C" e "POSIX", que não dizem idioma nenhum.
fn locale_language(value: &str) -> Option<Lang> {
    value.split(':').find_map(|entry| {
        // idioma[_REGIÃO][.codificação][@variante]
        let name = entry.trim().split(['.', '@']).next()?.to_ascii_lowercase();
        let mut parts = name.split(['_', '-']);
        let code = parts.next()?;
        if code.is_empty() || code == "c" || code == "posix" || !code.chars().all(|c| c.is_ascii_alphabetic()) {
            return None;
        }
        Some(match code {
            "pt" => Lang::PtBr,
            "es" => Lang::Es,
            "de" => Lang::De,
            "fr" => Lang::Fr,
            "it" => Lang::It,
            "ru" => Lang::Ru,
            "ja" => Lang::Ja,
            "zh" if is_simplified_chinese(parts) => Lang::ZhCn,
            _ => Lang::En,
        })
    })
}

/// Chinês simplificado ou tradicional, pela escrita ("Hans"/"Hant") ou, sem
/// ela, pela região. Só "zh" é o simplificado.
fn is_simplified_chinese<'a>(parts: impl Iterator<Item = &'a str>) -> bool {
    let parts: Vec<&str> = parts.collect();
    if parts.contains(&"hans") {
        return true;
    }
    !parts.iter().any(|p| ["hant", "tw", "hk", "mo"].contains(p))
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

/// Valor da variável LANGUAGE para o GTK falar `lang`. `original` é o
/// LANGUAGE do sistema.
fn toolkit_language(lang: Lang, original: Option<OsString>) -> OsString {
    let value = match lang {
        Lang::PtBr => "pt_BR:pt",
        // O inglês não aproveita o do sistema: numa lista como "en:pt_BR", o
        // gettext não acha catálogo "en" e cairia no português.
        Lang::En => return "en_US:en".into(),
        // O sistema pode pedir "zh" ou "zh_SG", que o GTK não tem.
        Lang::ZhCn => return "zh_CN:zh".into(),
        Lang::Es | Lang::De | Lang::Fr | Lang::It | Lang::Ru | Lang::Ja => lang.code(),
    };
    match original {
        // O sistema já pede este idioma (talvez numa variante regional, como
        // "es_MX:es"): fica como está.
        Some(orig) if locale_language(&orig.to_string_lossy()) == Some(lang) => orig,
        _ => value.into(),
    }
}

/// Faz as traduções do GTK e do GLib seguirem o idioma escolhido, pela
/// variável LANGUAGE do gettext.
fn apply_to_toolkit(lang: Lang, running: bool) {
    let value = toolkit_language(lang, original_language());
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
// Catálogos de traduções (po/*.po)
// ----------------------------------------------------------------------

/// Separa o contexto do texto na chave (como no gettext).
const CTX_SEP: char = '\u{4}';

/// Texto em português (com o contexto, se houver) → formas da tradução: uma
/// só, ou uma para cada plural do idioma.
type Catalog = HashMap<String, Vec<&'static str>>;

/// Traduções de um idioma, lidas na primeira vez em que ele é usado.
fn catalog(lang: Lang) -> Option<&'static Catalog> {
    static CATALOGS: [OnceLock<Catalog>; Lang::ALL.len()] = [const { OnceLock::new() }; Lang::ALL.len()];
    let po = lang.po()?;
    Some(CATALOGS[lang as usize].get_or_init(|| build_catalog(lang, po)))
}

fn build_catalog(lang: Lang, po: &str) -> Catalog {
    parse_po(po)
        .into_iter()
        // Tradução ausente ou pela metade não entra: vale a do inglês.
        .filter(|e| {
            let forms = if e.msgid_plural.is_some() { lang.plural_forms() } else { 1 };
            e.msgstr.len() == forms && e.msgstr.iter().all(|s| !s.is_empty())
        })
        .map(|e| {
            let key = match e.msgctxt {
                Some(ctx) => format!("{ctx}{CTX_SEP}{}", e.msgid),
                None => e.msgid,
            };
            (key, e.msgstr.into_iter().map(|s| &*Box::leak(s.into_boxed_str())).collect())
        })
        .collect()
}

/// Formas da tradução de `key` no idioma atual ou, se faltar nele, em inglês,
/// com o idioma em que foi achada. `None` = fica o português.
fn lookup(key: &str) -> Option<(Lang, &'static [&'static str])> {
    let lang = current();
    if lang == Lang::PtBr {
        return None;
    }
    [lang, Lang::En].into_iter().find_map(|l| catalog(l)?.get(key).map(|forms| (l, forms.as_slice())))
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
    lookup(msgid).map(|(_, forms)| forms[0]).unwrap_or(msgid)
}

/// Tradução de um texto num contexto (`msgctxt`).
pub fn trc<'a>(ctx: &str, msgid: &'a str) -> &'a str {
    lookup(&format!("{ctx}{CTX_SEP}{msgid}")).map(|(_, forms)| forms[0]).unwrap_or(msgid)
}

/// Singular ou plural, traduzido, na forma que o idioma usa para `n`.
pub fn trn<'a>(one: &'a str, other: &'a str, n: u64) -> &'a str {
    match lookup(one) {
        // A conta é a do idioma em que a tradução foi achada.
        Some((lang, forms)) => forms[lang.plural_index(n).min(forms.len() - 1)],
        None => [one, other][Lang::PtBr.plural_index(n)],
    }
}

/// `text` é (ou termina com) `msgid` em algum dos idiomas? Para textos
/// guardados quando o idioma era outro.
pub fn ends_with_any_language(text: &str, msgid: &str) -> bool {
    text.ends_with(msgid)
        || Lang::ALL.into_iter().filter_map(catalog).any(|c| c.get(msgid).is_some_and(|t| text.ends_with(t[0])))
}

/// Rótulo usado no meio de uma frase ("Hoje" → "hoje"). Fora do português e
/// do inglês só a primeira letra muda, e no alemão os substantivos mantêm a
/// maiúscula.
pub fn lower_in_sentence(label: &str) -> String {
    match current() {
        Lang::PtBr | Lang::En => label.to_lowercase(),
        _ => {
            let mut chars = label.chars();
            chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// Primeira letra em maiúscula, para começar uma frase.
pub fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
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
        Lang::En | Lang::ZhCn | Lang::Ja => '.',
        Lang::PtBr | Lang::Es | Lang::De | Lang::Fr | Lang::It | Lang::Ru => ',',
    }
}

fn thousands_separator() -> char {
    match current() {
        Lang::En | Lang::ZhCn | Lang::Ja => ',',
        Lang::PtBr | Lang::Es | Lang::De | Lang::It => '.',
        // Espaços que não quebram a linha (o do francês é o estreito).
        Lang::Fr => '\u{202f}',
        Lang::Ru => '\u{a0}',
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
    // Traduzidas: "Mo" em francês, "МБ" em russo.
    const UNITS: [&str; 6] = [n_!("kB"), n_!("MB"), n_!("GB"), n_!("TB"), n_!("PB"), n_!("EB")];
    if size < 1000 {
        return trn!("{} byte", "{} bytes", size);
    }
    let mut value = size as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{} {}", format_decimal(value, 1), tr(UNITS[unit]))
}

/// Hora: "14:05" ou "2:05 PM".
pub fn format_time(dt: &glib::DateTime) -> String {
    format_hm(dt.hour(), dt.minute())
}

/// Hora e minuto: "2:05 PM" em inglês, "14:05" nos outros idiomas.
pub fn format_hm(hour: i32, minute: i32) -> String {
    if current() != Lang::En {
        return format!("{hour:02}:{minute:02}");
    }
    let h12 = if hour % 12 == 0 { 12 } else { hour % 12 };
    format!("{h12}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" })
}

const MONTHS_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn month_en(month: i32) -> &'static str {
    MONTHS_EN[(month - 1).clamp(0, 11) as usize]
}

/// Dia, mês e ano: "21/11/2026", "Nov 21, 2026", "21.11.2026" (alemão e
/// russo) ou "2026/11/21" (chinês e japonês).
pub fn format_day(year: i32, month: i32, day: i32) -> String {
    match current() {
        Lang::PtBr | Lang::Es | Lang::Fr | Lang::It => format!("{day:02}/{month:02}/{year}"),
        Lang::En => format!("{} {day}, {year}", month_en(month)),
        Lang::De | Lang::Ru => format!("{day:02}.{month:02}.{year}"),
        Lang::ZhCn | Lang::Ja => format!("{year}/{month:02}/{day:02}"),
    }
}

/// Primeira data de um intervalo: sem o ano ("21/11", "Nov 21"), que já
/// aparece na segunda; em chinês e japonês, onde ele vem na frente, completa.
pub fn format_range_start(year: i32, month: i32, day: i32) -> String {
    match current() {
        Lang::PtBr | Lang::Es | Lang::Fr | Lang::It => format!("{day:02}/{month:02}"),
        Lang::En => format!("{} {day}", month_en(month)),
        Lang::De => format!("{day:02}.{month:02}."),
        Lang::Ru => format!("{day:02}.{month:02}"),
        Lang::ZhCn | Lang::Ja => format_day(year, month, day),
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
/// Se não houver nesse idioma, em inglês. `None` se o tipo não estiver lá.
pub fn mime_description(content_type: &str) -> Option<String> {
    if content_type.contains("..") || !content_type.contains('/') {
        return None;
    }
    let own: &[&str] = match current() {
        Lang::PtBr => &["pt_BR", "pt"],
        Lang::En => &[],
        Lang::ZhCn => &["zh_CN", "zh_Hans", "zh"],
        other => &[other.code()],
    };
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    for dir in dirs {
        let Ok(xml) = std::fs::read_to_string(dir.join("mime").join(format!("{content_type}.xml"))) else {
            continue;
        };
        let comments = mime_comments(&xml);
        for lang in own.iter().chain(&["en_US", "en", ""]) {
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
        assert_eq!(detect(&[("LANG", "de_DE.UTF-8")], &[]), Lang::De);
        assert_eq!(detect(&[("LANG", "es_ES@euro")], &[]), Lang::Es);
        // Ordem do gettext: LANGUAGE > LC_ALL > LC_MESSAGES > LANG.
        assert_eq!(detect(&[("LANGUAGE", "pt_BR:en"), ("LANG", "en_US.UTF-8")], &[]), Lang::PtBr);
        assert_eq!(detect(&[("LC_ALL", "fr_FR.UTF-8"), ("LANG", "pt_BR.UTF-8")], &[]), Lang::Fr);
        assert_eq!(detect(&[("LC_MESSAGES", "pt_BR.UTF-8"), ("LANG", "en_US.UTF-8")], &[]), Lang::PtBr);
        // C/POSIX e vazio não dizem idioma: passa para a próxima.
        assert_eq!(detect(&[("LANGUAGE", ""), ("LC_ALL", "C.UTF-8"), ("LANG", "pt_BR.UTF-8")], &[]), Lang::PtBr);
        // Nada definido: inglês.
        assert_eq!(detect(&[], &[]), Lang::En);
        assert_eq!(detect(&[("LANG", "C")], &[]), Lang::En);
    }

    #[test]
    fn idioma_do_sistema_variantes() {
        let cases = [
            // Variante regional usa o idioma base.
            ("es_MX.UTF-8", Lang::Es),
            ("es_419", Lang::Es),
            ("de_AT.UTF-8", Lang::De),
            ("de_CH:de", Lang::De),
            ("fr_CA.UTF-8", Lang::Fr),
            ("fr_BE@euro", Lang::Fr),
            ("it_CH.UTF-8", Lang::It),
            ("ru_UA.UTF-8", Lang::Ru),
            ("ru_RU.KOI8-R", Lang::Ru),
            ("ja_JP.eucJP", Lang::Ja),
            ("ja", Lang::Ja),
            // Chinês simplificado.
            ("zh", Lang::ZhCn),
            ("zh_CN.UTF-8", Lang::ZhCn),
            ("zh_CN.GB18030", Lang::ZhCn),
            ("zh_SG.UTF-8", Lang::ZhCn),
            ("zh_Hans", Lang::ZhCn),
            ("zh-Hans-HK", Lang::ZhCn),
            // O tradicional não tem tradução.
            ("zh_TW.UTF-8", Lang::En),
            ("zh_HK.UTF-8", Lang::En),
            ("zh_MO", Lang::En),
            ("zh_Hant", Lang::En),
            ("zh_Hant_CN", Lang::En),
            ("zh_TW:zh", Lang::En),
            // Idiomas sem tradução.
            ("nl_NL.UTF-8", Lang::En),
            ("pl_PL.UTF-8", Lang::En),
            ("ko_KR.UTF-8", Lang::En),
            ("en_GB.UTF-8", Lang::En),
            // Códigos parecidos, de três letras, não se confundem.
            ("est_EE", Lang::En),
            ("fry_NL", Lang::En),
        ];
        for (value, lang) in cases {
            assert_eq!(detect(&[("LANG", value)], &[]), lang, "LANG={value}");
            assert_eq!(detect(&[], &[&format!("LANG=\"{value}\"\n")]), lang, "arquivo com {value}");
        }
    }

    #[test]
    fn codigos_guardados() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
            // `store` e `current` dependem da ordem de `ALL`.
            assert_eq!(Lang::ALL[lang as usize], lang);
            // O código guardado também é reconhecido como locale.
            assert_eq!(locale_language(lang.code()), Some(lang));
        }
        // Os que as versões anteriores guardavam continuam valendo.
        assert_eq!(Lang::from_code("pt-BR"), Some(Lang::PtBr));
        assert_eq!(Lang::from_code("en"), Some(Lang::En));
        assert_eq!(Lang::from_code("xx"), None);
    }

    #[test]
    fn idioma_do_gtk() {
        let gtk = |lang, original: Option<&str>| toolkit_language(lang, original.map(OsString::from)).into_string().unwrap();
        assert_eq!(gtk(Lang::PtBr, None), "pt_BR:pt");
        assert_eq!(gtk(Lang::En, Some("en:pt_BR")), "en_US:en");
        assert_eq!(gtk(Lang::De, None), "de");
        assert_eq!(gtk(Lang::De, Some("pt_BR:pt")), "de");
        // O sistema já pede o idioma: a variante regional fica.
        assert_eq!(gtk(Lang::Es, Some("es_MX:es")), "es_MX:es");
        assert_eq!(gtk(Lang::ZhCn, Some("zh_SG")), "zh_CN:zh");
        for lang in Lang::ALL {
            assert_eq!(locale_language(&gtk(lang, None)), Some(lang));
        }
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

    /// Um texto marcado no código.
    struct Marked {
        msgid: String,
        plural: Option<String>,
        ctx: Option<String>,
        file: String,
    }

    /// Lê os textos literais marcados com tr!, trn!, trc! e n_! no código.
    fn marked_strings() -> Vec<Marked> {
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
                .split("\n#[cfg(test)]\nmod ")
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
                            out.push(Marked {
                                msgid: msgid.clone(),
                                plural: None,
                                ctx: Some(ctx.clone()),
                                file: file.clone(),
                            });
                        }
                        continue;
                    }
                    let plural = if macro_name == "trn!(" { lits.get(1).cloned() } else { None };
                    out.push(Marked { msgid: lits[0].clone(), plural, ctx: None, file: file.clone() });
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

    fn in_lang<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
        TEST_LANG.with(|l| l.set(Some(lang)));
        let r = f();
        TEST_LANG.with(|l| l.set(None));
        r
    }

    fn in_english<R>(f: impl FnOnce() -> R) -> R {
        in_lang(Lang::En, f)
    }

    /// Idiomas que têm arquivo de tradução.
    fn translated() -> impl Iterator<Item = (Lang, Vec<PoEntry>)> {
        Lang::ALL.into_iter().filter_map(|l| l.po().map(|po| (l, parse_po(po))))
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
        let marked = marked_strings();
        let mut problems = Vec::new();
        for (lang, po) in translated() {
            let code = lang.code();
            let mut entries = HashMap::new();
            for e in &po {
                if entries.insert((e.msgctxt.as_deref(), e.msgid.as_str()), e).is_some() {
                    problems.push(format!("{code}: repetido {:?}", e.msgid));
                }
                // Nenhuma forma vazia e nenhum texto que o código não usa mais.
                if e.msgstr.is_empty() || e.msgstr.iter().any(|s| s.trim().is_empty()) {
                    problems.push(format!("{code}: vazio {:?}", e.msgid));
                }
                if !marked.iter().any(|m| m.msgid == e.msgid && m.ctx == e.msgctxt) {
                    problems.push(format!("{code}: sobrando {:?}", e.msgid));
                }
            }
            for m in &marked {
                match entries.get(&(m.ctx.as_deref(), m.msgid.as_str())) {
                    None => problems.push(format!("{code}: falta {:?} ({})", m.msgid, m.file)),
                    Some(e) if m.plural.is_some() && e.msgid_plural != m.plural => {
                        problems.push(format!("{code}: plural diferente do código em {:?} ({})", m.msgid, m.file))
                    }
                    _ => {}
                }
            }
        }
        problems.sort();
        problems.dedup();
        assert!(problems.is_empty(), "Problemas em po/*.po:\n{}", problems.join("\n"));
    }

    #[test]
    fn plurais_tem_todas_as_formas() {
        for (lang, po) in translated() {
            let header = format!("nplurals={};", lang.plural_forms());
            assert!(lang.po().unwrap().contains(&header), "{lang:?}: cabeçalho sem {header}");
            for e in po {
                let forms = if e.msgid_plural.is_some() { lang.plural_forms() } else { 1 };
                assert_eq!(e.msgstr.len(), forms, "{lang:?}: {:?}", e.msgid);
            }
        }
    }

    #[test]
    fn forma_certa_do_plural() {
        let forms = |lang: Lang, ns: &[u64]| ns.iter().map(|n| lang.plural_index(*n)).collect::<Vec<_>>();
        for lang in [Lang::PtBr, Lang::En, Lang::Es, Lang::De, Lang::It] {
            assert_eq!(forms(lang, &[0, 1, 2, 11, 21]), [1, 0, 1, 1, 1], "{lang:?}");
        }
        assert_eq!(forms(Lang::Fr, &[0, 1, 2, 11, 21]), [0, 0, 1, 1, 1]);
        assert_eq!(forms(Lang::Ru, &[0, 1, 2, 5, 11, 21, 22, 25]), [2, 0, 1, 2, 2, 0, 1, 2]);
        assert_eq!(forms(Lang::Ru, &[4, 12, 14, 20, 101, 111, 112, 122, 1001]), [1, 2, 2, 2, 0, 2, 2, 1, 0]);
        for lang in [Lang::ZhCn, Lang::Ja] {
            assert_eq!(forms(lang, &[0, 1, 2, 21]), [0, 0, 0, 0]);
        }

        let items = |lang, n: u64| in_lang(lang, || trn!("{} item", "{} itens", n));
        let ru: Vec<String> = [0, 1, 2, 5, 11, 21, 22, 25].into_iter().map(|n| items(Lang::Ru, n)).collect();
        assert_eq!(
            ru,
            ["0 объектов", "1 объект", "2 объекта", "5 объектов", "11 объектов", "21 объект", "22 объекта", "25 объектов"]
        );
        assert_eq!((items(Lang::Fr, 0), items(Lang::Fr, 1), items(Lang::Fr, 2)), ("0 élément".into(), "1 élément".into(), "2 éléments".into()));
        assert_eq!(items(Lang::Es, 0), "0 elementos");
        assert_eq!((items(Lang::ZhCn, 1), items(Lang::Ja, 2)), ("1 个项目".into(), "2 個の項目".into()));
    }

    /// Valores de um texto, na numeração do `fill`: "{} {1}" → [0, 1].
    fn placeholders(s: &str) -> Vec<String> {
        let plain = s.replace("{{", "").replace("}}", "");
        let mut next = 0;
        let mut out = Vec::new();
        for part in plain.split('{').skip(1) {
            let inner = part.split('}').next().unwrap();
            out.push(if inner.is_empty() {
                next += 1;
                (next - 1).to_string()
            } else {
                inner.to_string()
            });
        }
        out.sort();
        out.dedup();
        out
    }

    #[test]
    fn traducoes_tem_os_mesmos_valores() {
        // A tradução precisa usar os mesmos valores do original, em qualquer
        // ordem, e a mesma quantidade de {}.
        let count = |s: &str| s.matches('{').count() - 2 * s.matches("{{").count();
        for (lang, po) in translated() {
            for e in po {
                for (i, s) in e.msgstr.iter().enumerate() {
                    // Onde a primeira forma não é só a do 1 (0 no francês, 21 no
                    // russo, todos em chinês e japonês), ela precisa do número,
                    // como o plural.
                    let only_one = !matches!(lang, Lang::Fr | Lang::Ru | Lang::ZhCn | Lang::Ja);
                    let singular = i == 0 && only_one;
                    let original = if singular { &e.msgid } else { e.msgid_plural.as_ref().unwrap_or(&e.msgid) };
                    assert_eq!(count(original), count(s), "{lang:?}: valores diferentes em {:?}", e.msgid);
                    // As marcas da renomeação em lote ({nome}...) aparecem com
                    // o nome que têm no idioma.
                    let expected = in_lang(lang, || crate::batch_rename::localized_pattern(original));
                    assert_eq!(placeholders(&expected), placeholders(s), "{lang:?}: valores trocados em {:?}", e.msgid);
                    assert_eq!(s.matches("{{").count(), original.matches("{{").count(), "{lang:?}: {:?}", e.msgid);
                }
            }
        }
    }

    #[test]
    fn sem_traducao_cai_no_ingles_e_depois_no_portugues() {
        // Forma faltando ou vazia: o registro todo é ignorado.
        let po = "msgid \"a\"\nmsgstr \"\"\n\nmsgid \"b\"\nmsgid_plural \"bs\"\nmsgstr[0] \"x\"\nmsgstr[1] \"y\"\n\n\
                  msgid \"c\"\nmsgstr \"z\"\n";
        let ru = build_catalog(Lang::Ru, po);
        assert_eq!(ru.len(), 1);
        assert_eq!(ru["c"], ["z"]);
        assert_eq!(build_catalog(Lang::Es, po).len(), 2);
        for lang in Lang::ALL {
            in_lang(lang, || assert_eq!(tr("texto sem tradução"), "texto sem tradução"));
        }
    }

    #[test]
    fn numeros_tamanhos_datas_e_horas() {
        // (idioma, 2.345.678 bytes, 1234567, 5/11/2026, início de intervalo, 14:05, 2,5)
        let cases = [
            (Lang::PtBr, "2,3 MB", "1.234.567", "05/11/2026", "05/11", "14:05", "2,5"),
            (Lang::En, "2.3 MB", "1,234,567", "Nov 5, 2026", "Nov 5", "2:05 PM", "2.5"),
            (Lang::Es, "2,3 MB", "1.234.567", "05/11/2026", "05/11", "14:05", "2,5"),
            (Lang::De, "2,3 MB", "1.234.567", "05.11.2026", "05.11.", "14:05", "2,5"),
            (Lang::Fr, "2,3 Mo", "1\u{202f}234\u{202f}567", "05/11/2026", "05/11", "14:05", "2,5"),
            (Lang::It, "2,3 MB", "1.234.567", "05/11/2026", "05/11", "14:05", "2,5"),
            (Lang::Ru, "2,3 МБ", "1\u{a0}234\u{a0}567", "05.11.2026", "05.11", "14:05", "2,5"),
            (Lang::ZhCn, "2.3 MB", "1,234,567", "2026/11/05", "2026/11/05", "14:05", "2.5"),
            (Lang::Ja, "2.3 MB", "1,234,567", "2026/11/05", "2026/11/05", "14:05", "2.5"),
        ];
        assert_eq!(cases.len(), Lang::ALL.len());
        for (lang, size, number, day, start, time, decimal) in cases {
            in_lang(lang, || {
                assert_eq!(format_size(2_345_678), size, "{lang:?}");
                assert_eq!(format_number(1_234_567), number, "{lang:?}");
                assert_eq!(format_number(999), "999", "{lang:?}");
                assert_eq!(format_day(2026, 11, 5), day, "{lang:?}");
                assert_eq!(format_range_start(2026, 11, 5), start, "{lang:?}");
                assert_eq!(format_hm(14, 5), time, "{lang:?}");
                assert_eq!(format_decimal(2.5, 1), decimal, "{lang:?}");
                let dt = glib::DateTime::from_utc(2026, 11, 5, 14, 5, 0.0).unwrap();
                let full = format_date_time(&dt);
                assert!(full.contains(day) && full.contains(time), "{lang:?}: {full}");
            });
        }
        in_lang(Lang::Fr, || assert_eq!(format_size(0), "0 octet"));
        in_lang(Lang::Ru, || assert_eq!(format_size(22), "22 байта"));
    }

    #[test]
    fn rotulos_dentro_de_frases() {
        assert_eq!(in_lang(Lang::PtBr, || lower_in_sentence("Hoje")), "hoje");
        assert_eq!(in_lang(Lang::De, || lower_in_sentence("Letzte Woche")), "letzte Woche");
        assert_eq!(in_lang(Lang::Ru, || lower_in_sentence("Сегодня")), "сегодня");
        assert_eq!(upper_first("имя"), "Имя");
        assert_eq!(upper_first("名前"), "名前");
        assert_eq!(upper_first(""), "");
    }

    #[test]
    fn marca_de_administrador_no_historico() {
        // O registro de tarefas só acrescenta o sufixo se o título ainda não
        // falar do administrador; e o reconhece em qualquer idioma.
        for lang in Lang::ALL {
            in_lang(lang, || {
                let suffix = tr!(" (como administrador)");
                assert!(suffix.contains(tr!("administrador")), "{lang:?}: {suffix:?}");
                assert!(ends_with_any_language(&format!("X{suffix}"), " (como administrador)"), "{lang:?}");
            });
        }
        assert!(!ends_with_any_language("X", " (como administrador)"));
    }
}
