//! Busca dentro da pasta atual e de todas as subpastas, por nome (texto
//! ou expressão regular) e por filtros: tipo, tamanho e data de
//! modificação. Roda numa thread separada e entrega os resultados aos
//! poucos.
//!
//! Os critérios (`Criteria`) também servem para escolher itens na pasta
//! aberta ("Selecionar…").

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use gtk::{gio, glib};

use crate::util;

const MAX_RESULTS: usize = 10_000;
const BATCH: usize = 100;

// ----------------------------------------------------------------------
// Critérios
// ----------------------------------------------------------------------

/// Tipos de arquivo que dá para filtrar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TypeFilter {
    #[default]
    Any,
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Text,
    Archive,
}

impl TypeFilter {
    pub const ALL: [(TypeFilter, &'static str); 8] = [
        (TypeFilter::Any, n_!("Qualquer tipo")),
        (TypeFilter::Folder, n_!("Pasta")),
        (TypeFilter::Image, n_!("Imagem")),
        (TypeFilter::Video, n_!("Vídeo")),
        (TypeFilter::Audio, n_!("Música e áudio")),
        (TypeFilter::Document, n_!("Documento (PDF, Office…)")),
        (TypeFilter::Text, n_!("Texto e código")),
        (TypeFilter::Archive, n_!("Compactado")),
    ];

    /// Nome do tipo no idioma escolhido.
    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|t| t.0 == self).map(|t| crate::i18n::tr(t.1)).unwrap_or("")
    }

    /// O item é deste tipo? `content_type` vem do nome (rápido).
    fn matches(self, is_dir: bool, content_type: &str) -> bool {
        if self == TypeFilter::Any {
            return true;
        }
        if is_dir {
            return self == TypeFilter::Folder;
        }
        let ct = content_type;
        match self {
            TypeFilter::Any => true,
            TypeFilter::Folder => false,
            TypeFilter::Image => ct.starts_with("image/"),
            TypeFilter::Video => ct.starts_with("video/"),
            TypeFilter::Audio => ct.starts_with("audio/"),
            TypeFilter::Document => {
                ct == "application/pdf"
                    || ct == "application/rtf"
                    || ct == "application/msword"
                    || ct == "application/epub+zip"
                    || ct == "text/csv"
                    || ct.starts_with("application/vnd.oasis.opendocument.")
                    || ct.starts_with("application/vnd.openxmlformats-officedocument.")
                    || ct.starts_with("application/vnd.ms-")
            }
            TypeFilter::Text => ct.starts_with("text/") || gio::content_type_is_a(ct, "text/plain"),
            TypeFilter::Archive => {
                ["zip", "tar", "compressed", "rar", "7z", "x-xz", "bzip", "gzip", "zstd", "lzma", "archive"]
                    .iter()
                    .any(|k| ct.contains(k))
                    && !ct.starts_with("application/vnd.")
                    && ct != "application/epub+zip"
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SizeCmp {
    Greater,
    Less,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SizeUnit {
    Kb,
    Mb,
    Gb,
}

impl SizeUnit {
    pub const ALL: [(SizeUnit, &'static str); 3] = [(SizeUnit::Kb, n_!("KB")), (SizeUnit::Mb, n_!("MB")), (SizeUnit::Gb, n_!("GB"))];

    /// Bytes por unidade (decimal, como o resto do Colunas: 1 MB = 1000 KB).
    fn bytes(self) -> f64 {
        match self {
            SizeUnit::Kb => 1e3,
            SizeUnit::Mb => 1e6,
            SizeUnit::Gb => 1e9,
        }
    }
}

/// "maior que 10 MB", "menor que 500 KB". Vale só para arquivos.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SizeFilter {
    pub cmp: SizeCmp,
    pub amount: f64,
    pub unit: SizeUnit,
}

impl SizeFilter {
    fn limit(&self) -> u64 {
        (self.amount.max(0.0) * self.unit.bytes()).round() as u64
    }
    fn matches(&self, size: u64) -> bool {
        match self.cmp {
            SizeCmp::Greater => size > self.limit(),
            SizeCmp::Less => size < self.limit(),
        }
    }
    pub fn describe(&self) -> String {
        let unit = SizeUnit::ALL.iter().find(|u| u.0 == self.unit).map(|u| crate::i18n::tr(u.1)).unwrap_or("");
        let amount = format!("{}", self.amount).replace('.', &crate::i18n::decimal_separator().to_string());
        if self.cmp == SizeCmp::Greater {
            tr!("maior que {} {}", amount, unit)
        } else {
            tr!("menor que {} {}", amount, unit)
        }
    }
}

/// Data de modificação.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DateFilter {
    #[default]
    Any,
    Today,
    Last7,
    Last30,
    ThisYear,
    OlderThanYear,
    /// De um dia até outro (inclusive), em (ano, mês, dia) locais.
    Range((i32, i32, i32), (i32, i32, i32)),
}

impl DateFilter {
    pub const PRESETS: [(DateFilter, &'static str); 6] = [
        (DateFilter::Any, n_!("Qualquer data")),
        (DateFilter::Today, n_!("Hoje")),
        (DateFilter::Last7, n_!("Últimos 7 dias")),
        (DateFilter::Last30, n_!("Últimos 30 dias")),
        (DateFilter::ThisYear, n_!("Este ano")),
        (DateFilter::OlderThanYear, n_!("Há mais de 1 ano")),
    ];

    pub fn describe(&self) -> String {
        match self {
            DateFilter::Range(a, b) => tr!(
                "modificado entre {} e {}",
                crate::i18n::format_day(a.0, a.1, a.2),
                crate::i18n::format_day(b.0, b.1, b.2)
            ),
            other => {
                let label = Self::PRESETS.iter().find(|p| p.0 == *other).map(|p| crate::i18n::tr(p.1)).unwrap_or("");
                tr!("modificado: {}", crate::i18n::lower_in_sentence(label))
            }
        }
    }

    /// Limites (desde, até) em segundos desde 1970, calculados agora.
    fn bounds(&self) -> (Option<i64>, Option<i64>) {
        let tz = glib::TimeZone::local();
        let Ok(now) = glib::DateTime::now(&tz) else { return (None, None) };
        let midnight = |y: i32, m: i32, d: i32| {
            glib::DateTime::new(&tz, y, m, d, 0, 0, 0.0).map(|dt| dt.to_unix()).ok()
        };
        let today = midnight(now.year(), now.month(), now.day_of_month());
        let day = 86_400;
        match *self {
            DateFilter::Any => (None, None),
            DateFilter::Today => (today, None),
            DateFilter::Last7 => (today.map(|t| t - 6 * day), None),
            DateFilter::Last30 => (today.map(|t| t - 29 * day), None),
            DateFilter::ThisYear => (midnight(now.year(), 1, 1), None),
            DateFilter::OlderThanYear => (None, Some(now.to_unix() - 365 * day)),
            DateFilter::Range(a, b) => {
                let (a, b) = if a <= b { (a, b) } else { (b, a) };
                // "Até" inclui o dia inteiro: vai até a meia-noite seguinte.
                let end = glib::DateTime::new(&tz, b.0, b.1, b.2, 0, 0, 0.0)
                    .and_then(|d| d.add_days(1))
                    .map(|d| d.to_unix())
                    .ok();
                (midnight(a.0, a.1, a.2), end)
            }
        }
    }
}

/// O que procurar.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Criteria {
    /// Parte do nome (sem diferenciar maiúsculas e acentos) ou, com
    /// `regex`, uma expressão regular (sem diferenciar maiúsculas).
    pub name: String,
    pub regex: bool,
    pub kind: TypeFilter,
    pub size: Option<SizeFilter>,
    pub modified: DateFilter,
}

impl Criteria {
    /// Algum filtro além do nome?
    pub fn has_filters(&self) -> bool {
        self.kind != TypeFilter::Any || self.size.is_some() || self.modified != DateFilter::Any
    }

    /// Nada para procurar (nem nome, nem filtro).
    pub fn is_empty(&self) -> bool {
        self.name.trim().is_empty() && !self.has_filters()
    }

    /// "Imagem, maior que 10 MB, modificado: hoje"
    pub fn describe_filters(&self) -> String {
        let mut parts = Vec::new();
        if self.kind != TypeFilter::Any {
            parts.push(self.kind.label().to_string());
        }
        if let Some(size) = &self.size {
            parts.push(size.describe());
        }
        if self.modified != DateFilter::Any {
            parts.push(self.modified.describe());
        }
        parts.join(", ")
    }

    /// Prepara a comparação. Erro: expressão regular inválida.
    pub fn matcher(&self) -> Result<Matcher, String> {
        let name = self.name.trim();
        let name = if name.is_empty() {
            NameMatch::Any
        } else if self.regex {
            let re = regex::RegexBuilder::new(name)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| regex_error(&e))?;
            NameMatch::Regex(re)
        } else {
            NameMatch::Folded(util::fold_for_search(name))
        };
        let (from, to) = self.modified.bounds();
        Ok(Matcher { name, kind: self.kind, size: self.size, from, to })
    }
}

/// Mensagem curta para uma expressão regular inválida.
fn regex_error(e: &regex::Error) -> String {
    match e {
        regex::Error::Syntax(text) => {
            let last = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("").trim();
            let last = last.strip_prefix("error: ").unwrap_or(last);
            tr!("Expressão regular inválida: {}", last)
        }
        regex::Error::CompiledTooBig(_) => tr!("Expressão regular grande demais").to_string(),
        _ => tr!("Expressão regular inválida").to_string(),
    }
}

enum NameMatch {
    Any,
    Folded(String),
    Regex(regex::Regex),
}

/// Critérios prontos para comparar (pode ir para outra thread).
pub struct Matcher {
    name: NameMatch,
    kind: TypeFilter,
    size: Option<SizeFilter>,
    from: Option<i64>,
    to: Option<i64>,
}

impl Matcher {
    /// Confere um item. O tipo só é calculado (pelo nome) se for preciso.
    pub fn matches(&self, name: &str, is_dir: bool, size: u64, mtime: i64) -> bool {
        let name_ok = match &self.name {
            NameMatch::Any => true,
            NameMatch::Folded(needle) => util::fold_for_search(name).contains(needle.as_str()),
            NameMatch::Regex(re) => re.is_match(name),
        };
        if !name_ok {
            return false;
        }
        if let Some(size_filter) = &self.size {
            // Tamanho vale só para arquivos (o das pastas não é conhecido aqui).
            if is_dir || !size_filter.matches(size) {
                return false;
            }
        }
        if self.from.is_some_and(|from| mtime < from) || self.to.is_some_and(|to| mtime >= to) {
            return false;
        }
        if self.kind != TypeFilter::Any {
            let ct = if is_dir { String::new() } else { gio::content_type_guess(Some(name), &[]).0.to_string() };
            if !self.kind.matches(is_dir, &ct) {
                return false;
            }
        }
        true
    }
}

// ----------------------------------------------------------------------
// A busca
// ----------------------------------------------------------------------

/// Um resultado: dados simples que podem atravessar threads.
pub struct Hit {
    path: PathBuf,
    is_dir: bool,
    size: u64,
    mtime: i64,
}

impl Hit {
    /// Um item avulso (ex.: os itens de uma etiqueta). Atalhos não são
    /// seguidos. `None` se o item não existe mais.
    pub fn from_path(path: &Path) -> Option<Hit> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(Hit { path: path.to_path_buf(), is_dir: meta.is_dir(), size: meta.len(), mtime: meta.mtime() })
    }

    /// Converte para (gio::File, gio::FileInfo) na thread principal.
    pub fn into_item(self) -> (gio::File, gio::FileInfo) {
        let name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let info = gio::FileInfo::new();
        info.set_name(self.path.file_name().map(Path::new).unwrap_or(Path::new("")));
        info.set_display_name(&name);
        info.set_file_type(if self.is_dir {
            gio::FileType::Directory
        } else {
            gio::FileType::Regular
        });
        info.set_size(self.size as i64);
        if let Ok(dt) = glib::DateTime::from_unix_local(self.mtime) {
            info.set_modification_date_time(&dt);
        }
        let content_type = if self.is_dir {
            "inode/directory".to_string()
        } else {
            gio::content_type_guess(Some(name.as_str()), &[]).0.to_string()
        };
        info.set_attribute_string("standard::fast-content-type", &content_type);
        info.set_icon(&gio::content_type_get_icon(&content_type));
        if let Ok(tags) = crate::tags::read(&self.path) {
            crate::tags::set_on_info(&info, &tags);
            // A busca também ensina o índice de etiquetas.
            if !tags.is_empty() {
                crate::tags::index_note(&self.path, &tags);
            }
        }
        (gio::File::for_path(&self.path), info)
    }
}

/// Uma busca em andamento. Ao ser descartada, a busca para.
pub struct Search {
    cancel: Arc<AtomicBool>,
    pub receiver: mpsc::Receiver<Vec<Hit>>,
    finished: Arc<AtomicBool>,
}

impl Search {
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Começa a buscar a partir de `root` (só pastas locais).
pub fn start(root: &Path, matcher: Matcher, show_hidden: bool) -> Search {
    let (sender, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let root = root.to_path_buf();
    {
        let cancel = cancel.clone();
        let finished = finished.clone();
        std::thread::spawn(move || {
            let mut batch = Vec::new();
            let mut total = 0usize;
            // Busca em largura: resultados mais próximos aparecem primeiro.
            let mut queue = std::collections::VecDeque::from([root]);
            while let Some(dir) = queue.pop_front() {
                if cancel.load(Ordering::Relaxed) || total >= MAX_RESULTS {
                    break;
                }
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !show_hidden && (name.starts_with('.') || name.ends_with('~')) {
                        continue;
                    }
                    // Não segue atalhos (evita voltas infinitas).
                    let Ok(meta) = entry.path().symlink_metadata() else { continue };
                    let is_dir = meta.is_dir();
                    if is_dir {
                        queue.push_back(entry.path());
                    }
                    use std::os::unix::fs::MetadataExt;
                    if matcher.matches(&name, is_dir, meta.len(), meta.mtime()) {
                        batch.push(Hit { path: entry.path(), is_dir, size: meta.len(), mtime: meta.mtime() });
                        total += 1;
                        if batch.len() >= BATCH && sender.send(std::mem::take(&mut batch)).is_err() {
                            return;
                        }
                    }
                }
            }
            if !batch.is_empty() {
                let _ = sender.send(batch);
            }
            finished.store(true, Ordering::SeqCst);
        });
    }
    Search { cancel, receiver, finished }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn criteria(name: &str) -> Criteria {
        Criteria { name: name.to_string(), ..Default::default() }
    }

    #[test]
    fn name_plain_and_regex() {
        let m = criteria("relatorio").matcher().unwrap();
        assert!(m.matches("Relatório Final.pdf", false, 0, 0));
        assert!(!m.matches("notas.txt", false, 0, 0));

        let m = Criteria { regex: true, ..criteria(r"^img_\d{4}\.jpe?g$") }.matcher().unwrap();
        assert!(m.matches("IMG_4821.JPG", false, 0, 0));
        assert!(!m.matches("IMG_48.jpg", false, 0, 0));

        let err = Criteria { regex: true, ..criteria("foto(") }.matcher().err().unwrap();
        assert!(err.starts_with("Expressão regular inválida"), "{err}");
    }

    #[test]
    fn size_filter() {
        let big = Criteria {
            size: Some(SizeFilter { cmp: SizeCmp::Greater, amount: 1.5, unit: SizeUnit::Mb }),
            ..Default::default()
        };
        let m = big.matcher().unwrap();
        assert!(m.matches("a.iso", false, 1_500_001, 0));
        assert!(!m.matches("a.iso", false, 1_500_000, 0));
        assert!(!m.matches("pasta", true, 9_000_000_000, 0)); // pastas não entram
        assert_eq!(big.describe_filters(), "maior que 1,5 MB");

        let small = Criteria {
            size: Some(SizeFilter { cmp: SizeCmp::Less, amount: 10.0, unit: SizeUnit::Kb }),
            ..Default::default()
        };
        let m = small.matcher().unwrap();
        assert!(m.matches("nota.txt", false, 9_999, 0));
        assert!(!m.matches("nota.txt", false, 10_000, 0));
    }

    #[test]
    fn type_filter() {
        let m = Criteria { kind: TypeFilter::Image, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("praia.jpg", false, 0, 0));
        assert!(!m.matches("praia.mp4", false, 0, 0));
        assert!(!m.matches("Fotos", true, 0, 0));

        let m = Criteria { kind: TypeFilter::Document, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("contrato.pdf", false, 0, 0));
        assert!(m.matches("planilha.xlsx", false, 0, 0));
        assert!(m.matches("texto.odt", false, 0, 0));

        let m = Criteria { kind: TypeFilter::Text, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("main.rs", false, 0, 0));
        assert!(m.matches("leia.md", false, 0, 0));
        assert!(!m.matches("foto.png", false, 0, 0));

        let m = Criteria { kind: TypeFilter::Archive, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("backup.tar.gz", false, 0, 0));
        assert!(m.matches("fotos.zip", false, 0, 0));
        assert!(!m.matches("planilha.xlsx", false, 0, 0));

        let m = Criteria { kind: TypeFilter::Folder, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("Fotos", true, 0, 0));
        assert!(!m.matches("a.txt", false, 0, 0));
    }

    #[test]
    fn date_filter() {
        let now = glib::real_time() / 1_000_000;
        let m = Criteria { modified: DateFilter::Today, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("a", false, 0, now));
        assert!(!m.matches("a", false, 0, now - 3 * 86_400));

        let m = Criteria { modified: DateFilter::OlderThanYear, ..Default::default() }.matcher().unwrap();
        assert!(m.matches("a", false, 0, now - 400 * 86_400));
        assert!(!m.matches("a", false, 0, now));

        // 10/03/2026 a 12/03/2026, inclusive (o dia 12 inteiro).
        let range = DateFilter::Range((2026, 3, 12), (2026, 3, 10)); // ordem trocada também vale
        let m = Criteria { modified: range, ..Default::default() }.matcher().unwrap();
        let tz = glib::TimeZone::local();
        let at = |d: i32, h: i32| glib::DateTime::new(&tz, 2026, 3, d, h, 0, 0.0).unwrap().to_unix();
        assert!(m.matches("a", false, 0, at(10, 0)));
        assert!(m.matches("a", false, 0, at(12, 23)));
        assert!(!m.matches("a", false, 0, at(13, 0)));
        assert!(!m.matches("a", false, 0, at(9, 23)));
    }

    #[test]
    fn empty_and_filters_only() {
        assert!(Criteria::default().is_empty());
        let only_filter = Criteria { kind: TypeFilter::Video, ..Default::default() };
        assert!(!only_filter.is_empty());
        assert!(only_filter.matcher().unwrap().matches("filme.mkv", false, 0, 0));
    }
}
