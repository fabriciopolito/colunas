//! Histórico de operações: o que foi copiado, movido, comprimido,
//! renomeado, mandado para a Lixeira... quando, quanto, quanto tempo
//! levou e se deu certo.
//!
//! Fica em `~/.config/colunas/historico.tsv` (uma operação por linha, as
//! 500 mais recentes) e aparece na janela "Histórico de operações"
//! (`history.rs`).

use std::cell::RefCell;
use std::io::Write;
use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::util;

/// Quantas operações o histórico guarda.
const KEEP: usize = 500;
/// Quantos itens de cada operação são guardados (para "Mostrar").
const KEEP_ITEMS: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Copy,
    Move,
    Link,
    Trash,
    Restore,
    EmptyTrash,
    Delete,
    Compress,
    Extract,
    Rename,
    NewFolder,
    NewFile,
}

const KINDS: [(Kind, &str, &str); 12] = [
    (Kind::Copy, "copiar", "edit-copy-symbolic"),
    (Kind::Move, "mover", "go-jump-symbolic"),
    (Kind::Link, "atalho", "insert-link-symbolic"),
    (Kind::Trash, "lixeira", "user-trash-symbolic"),
    (Kind::Restore, "restaurar", "edit-undo-symbolic"),
    (Kind::EmptyTrash, "esvaziar", "user-trash-full-symbolic"),
    (Kind::Delete, "excluir", "edit-delete-symbolic"),
    (Kind::Compress, "comprimir", "package-x-generic-symbolic"),
    (Kind::Extract, "extrair", "document-open-symbolic"),
    (Kind::Rename, "renomear", "document-edit-symbolic"),
    (Kind::NewFolder, "nova-pasta", "folder-new-symbolic"),
    (Kind::NewFile, "novo-arquivo", "document-new-symbolic"),
];

impl Kind {
    fn id(self) -> &'static str {
        KINDS.iter().find(|k| k.0 == self).map(|k| k.1).unwrap_or("copiar")
    }
    fn from_id(id: &str) -> Option<Kind> {
        KINDS.iter().find(|k| k.1 == id).map(|k| k.0)
    }
    pub fn icon(self) -> &'static str {
        KINDS.iter().find(|k| k.0 == self).map(|k| k.2).unwrap_or("emblem-documents-symbolic")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Done,
    Cancelled,
    Errors,
}

impl Status {
    fn id(self) -> &'static str {
        match self {
            Status::Done => "ok",
            Status::Cancelled => "cancelada",
            Status::Errors => "erros",
        }
    }
    fn from_id(id: &str) -> Status {
        match id {
            "cancelada" => Status::Cancelled,
            "erros" => Status::Errors,
            _ => Status::Done,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Quando terminou (segundos desde 1970).
    pub time: i64,
    pub kind: Kind,
    pub status: Status,
    pub title: String,
    pub bytes: u64,
    pub duration_ms: u64,
    /// Pasta de destino (endereço), quando faz sentido.
    pub dest: Option<String>,
    pub errors: Vec<String>,
    /// Endereços dos itens resultantes (no máximo `KEEP_ITEMS`).
    pub items: Vec<String>,
}

impl Entry {
    /// Monta o registro de uma operação que terminou. `fallback` é o
    /// título usado quando nada foi feito ("Copiando 3 itens…").
    pub fn new(
        kind: Kind,
        items: &[gio::File],
        fallback: &str,
        cancelled: bool,
        errors: Vec<String>,
        bytes: u64,
        duration_ms: u64,
    ) -> Entry {
        let status = if !errors.is_empty() {
            Status::Errors
        } else if cancelled {
            Status::Cancelled
        } else {
            Status::Done
        };
        let title = describe(kind, items).unwrap_or_else(|| fallback.to_string());
        let dest = match kind {
            Kind::Trash | Kind::Restore | Kind::EmptyTrash | Kind::Delete => None,
            _ => items.first().and_then(|f| f.parent()).map(|p| p.uri().to_string()),
        };
        Entry {
            time: glib::real_time() / 1_000_000,
            kind,
            status,
            title,
            bytes,
            duration_ms,
            dest,
            errors,
            items: items.iter().take(KEEP_ITEMS).map(|f| f.uri().to_string()).collect(),
        }
    }

    /// "Hoje às 14:05", "Ontem às 09:30" ou "21/11/2026 às 14:05".
    pub fn when(&self) -> String {
        let Ok(dt) = glib::DateTime::from_unix_utc(self.time) else { return String::new() };
        util::format_date_relative(&dt).unwrap_or_else(|| util::format_date(&dt))
    }

    /// Título no idioma escolhido agora. O título guardado ficou no idioma
    /// da época; quando dá, ele é refeito a partir do tipo e dos itens.
    pub fn display_title(&self) -> String {
        let complete = self.items.len() < KEEP_ITEMS && !self.items.is_empty();
        if self.kind != Kind::EmptyTrash && !complete {
            return self.title.clone();
        }
        let Some(mut title) = describe(self.kind, &self.files()) else { return self.title.clone() };
        // Feita como administrador (anotado no fim do título, em qualquer idioma).
        if [" (como administrador)", " (as administrator)"].iter().any(|s| self.title.ends_with(s)) {
            title.push_str(tr!(" (como administrador)"));
        }
        title
    }

    pub fn files(&self) -> Vec<gio::File> {
        self.items.iter().map(|u| gio::File::for_uri(u)).collect()
    }
}

/// Título no passado, conforme o que foi feito de verdade:
/// "“foto.jpg” copiado para “Downloads”", "3 itens movidos para a Lixeira".
fn describe(kind: Kind, items: &[gio::File]) -> Option<String> {
    if kind == Kind::EmptyTrash {
        return Some(tr!("Lixeira esvaziada").to_string());
    }
    let first = items.first()?;
    let n = items.len();
    let name = util::file_name(first);
    let folder = first.parent().map(|p| util::friendly_dir_name(&p)).unwrap_or_default();
    // Com um item, o nome dele; com vários, quantos são.
    let one = n == 1;
    Some(match kind {
        Kind::Copy if one => tr!("“{}” copiado para “{}”", name, folder),
        Kind::Copy => tr!("{} itens copiados para “{}”", n, folder),
        Kind::Move if one => tr!("“{}” movido para “{}”", name, folder),
        Kind::Move => tr!("{} itens movidos para “{}”", n, folder),
        Kind::Link if one => tr!("“{}” ganhou um atalho em “{}”", name, folder),
        Kind::Link => tr!("{} itens ganharam atalhos em “{}”", n, folder),
        Kind::Trash if one => tr!("“{}” movido para a Lixeira", name),
        Kind::Trash => tr!("{} itens movidos para a Lixeira", n),
        Kind::Restore if one => tr!("“{}” colocado de volta", name),
        Kind::Restore => tr!("{} itens colocados de volta", n),
        Kind::Delete if one => tr!("“{}” excluído permanentemente", name),
        Kind::Delete => tr!("{} itens excluídos permanentemente", n),
        Kind::Compress => tr!("Comprimido em “{}”", name),
        Kind::Extract if one => tr!("“{}” extraído em “{}”", name, folder),
        Kind::Extract => tr!("{} arquivos extraídos em “{}”", n, folder),
        Kind::Rename if one => tr!("Renomeado para “{}”", name),
        Kind::Rename => tr!("{} itens renomeados em “{}”", n, folder),
        Kind::NewFolder => tr!("Pasta “{}” criada em “{}”", name, folder),
        Kind::NewFile => tr!("Arquivo “{}” criado em “{}”", name, folder),
        Kind::EmptyTrash => unreachable!(),
    })
}

// ----------------------------------------------------------------------
// Guardar e ler
// ----------------------------------------------------------------------

struct Log {
    /// Do mais antigo para o mais recente.
    entries: Vec<Entry>,
    listeners: Vec<Box<dyn Fn() -> bool>>,
}

thread_local! {
    static LOG: RefCell<Option<Log>> = const { RefCell::new(None) };
}

fn path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("historico.tsv")
}

fn with_log<R>(f: impl FnOnce(&mut Log) -> R) -> R {
    LOG.with(|l| {
        let mut l = l.borrow_mut();
        let log = l.get_or_insert_with(|| Log {
            entries: std::fs::read_to_string(path())
                .map(|text| text.lines().filter_map(decode).collect())
                .unwrap_or_default(),
            listeners: Vec::new(),
        });
        f(log)
    })
}

/// Do mais recente para o mais antigo.
pub fn entries() -> Vec<Entry> {
    with_log(|l| l.entries.iter().rev().cloned().collect())
}

/// Registra uma operação.
pub fn record(entry: Entry) {
    let line = encode(&entry);
    let rewrite = with_log(|l| {
        l.entries.push(entry);
        // De vez em quando regrava o arquivo só com as mais recentes.
        if l.entries.len() > KEEP + 100 {
            let cut = l.entries.len() - KEEP;
            l.entries.drain(..cut);
            true
        } else {
            false
        }
    });
    if rewrite {
        save_all();
    } else {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            let _ = writeln!(file, "{line}");
        }
    }
    notify();
}

/// Apaga o histórico (não mexe em nenhum arquivo do usuário).
pub fn clear() {
    with_log(|l| l.entries.clear());
    save_all();
    notify();
}

fn save_all() {
    let text: String = with_log(|l| l.entries.iter().map(|e| encode(e) + "\n").collect());
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, text);
}

/// Chama `f` sempre que o histórico mudar, enquanto ela devolver `true`.
pub fn connect_changed(f: impl Fn() -> bool + 'static) {
    with_log(|l| l.listeners.push(Box::new(f)));
}

fn notify() {
    // Tira os ouvintes da lista enquanto chama (eles podem ler o histórico).
    let listeners = with_log(|l| std::mem::take(&mut l.listeners));
    let alive: Vec<_> = listeners.into_iter().filter(|f| f()).collect();
    with_log(|l| {
        let added = std::mem::take(&mut l.listeners);
        l.listeners = alive;
        l.listeners.extend(added);
    });
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Uma linha: hora, tipo, situação, bytes, duração, título, destino,
/// erros (separados por quebra de linha) e itens (separados por espaço).
fn encode(e: &Entry) -> String {
    [
        e.time.to_string(),
        e.kind.id().to_string(),
        e.status.id().to_string(),
        e.bytes.to_string(),
        e.duration_ms.to_string(),
        escape(&e.title),
        escape(e.dest.as_deref().unwrap_or("")),
        escape(&e.errors.join("\n")),
        escape(&e.items.join(" ")),
    ]
    .join("\t")
}

fn decode(line: &str) -> Option<Entry> {
    let f: Vec<&str> = line.split('\t').collect();
    if f.len() < 9 {
        return None;
    }
    let list = |s: &str, sep: char| -> Vec<String> {
        let s = unescape(s);
        if s.is_empty() {
            Vec::new()
        } else {
            s.split(sep).map(str::to_string).collect()
        }
    };
    let dest = unescape(f[6]);
    Some(Entry {
        time: f[0].parse().ok()?,
        kind: Kind::from_id(f[1])?,
        status: Status::from_id(f[2]),
        bytes: f[3].parse().unwrap_or(0),
        duration_ms: f[4].parse().unwrap_or(0),
        title: unescape(f[5]),
        dest: (!dest.is_empty()).then_some(dest),
        errors: list(f[7], '\n'),
        items: list(f[8], ' '),
    })
}

/// "0,4 s", "35 s", "2 min 5 s", "1 h 3 min".
pub fn format_duration(ms: u64) -> String {
    let s = ms / 1000;
    if s == 0 {
        format!("0{}{} s", crate::i18n::decimal_separator(), ms / 100)
    } else if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_roundtrip() {
        let e = Entry {
            time: 1_764_500_000,
            kind: Kind::Copy,
            status: Status::Errors,
            title: "“a\tb” copiado para “Downloads”".to_string(),
            bytes: 1234,
            duration_ms: 5600,
            dest: Some("file:///home/x/Downloads".to_string()),
            errors: vec!["“x”: Permissão negada".to_string(), "linha\\com barra".to_string()],
            items: vec!["file:///home/x/Downloads/a%09b".to_string(), "file:///y".to_string()],
        };
        let line = encode(&e);
        assert!(!line.contains('\n'));
        assert_eq!(decode(&line), Some(e));
    }

    #[test]
    fn empty_lists_roundtrip() {
        let e = Entry {
            time: 1,
            kind: Kind::EmptyTrash,
            status: Status::Done,
            title: "Lixeira esvaziada".to_string(),
            bytes: 0,
            duration_ms: 0,
            dest: None,
            errors: Vec::new(),
            items: Vec::new(),
        };
        assert_eq!(decode(&encode(&e)), Some(e));
        assert_eq!(decode("lixo"), None);
    }

    #[test]
    fn titles() {
        let one = [gio::File::for_path("/tmp/Downloads/foto.jpg")];
        assert_eq!(describe(Kind::Copy, &one).unwrap(), "“foto.jpg” copiado para “Downloads”");
        let two = [gio::File::for_path("/tmp/a"), gio::File::for_path("/tmp/b")];
        assert_eq!(describe(Kind::Trash, &two).unwrap(), "2 itens movidos para a Lixeira");
        assert_eq!(describe(Kind::Copy, &[]), None);
    }

    #[test]
    fn durations() {
        assert_eq!(format_duration(400), "0,4 s");
        assert_eq!(format_duration(35_000), "35 s");
        assert_eq!(format_duration(125_000), "2 min 5 s");
        assert_eq!(format_duration(3_780_000), "1 h 3 min");
    }
}
