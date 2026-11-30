//! Memória de pastas para a paleta de comandos (Ctrl+P).
//!
//! Guarda quantas vezes e quando cada pasta foi aberta ("frecência", a mesma
//! ideia do `zoxide`) em `~/.config/colunas/frequentes.tsv`, e mantém um
//! índice das pastas dentro da pasta pessoal, montado numa thread. Assim a
//! paleta encontra até pastas que você nunca abriu pelo Colunas, mas põe na
//! frente as que você mais usa.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gtk::{gio, glib};
use gtk::prelude::*;

use crate::util;

/// Quanto tempo a pasta precisa ficar aberta para contar como visita.
/// (Sem isso, descer com as setas por uma coluna de pastas contaria todas.)
const DWELL: Duration = Duration::from_millis(1500);
/// Limites do índice da pasta pessoal.
const INDEX_MAX_DIRS: usize = 40_000;
const INDEX_MAX_DEPTH: usize = 7;
/// O índice é refeito ao abrir a paleta se tiver mais de 5 minutos.
const INDEX_MAX_AGE: Duration = Duration::from_secs(300);
/// Pastas que não valem a pena indexar (muito grandes e sem interesse).
const SKIP_DIRS: &[&str] = &["node_modules", "target", "__pycache__", "venv", "site-packages"];

#[derive(Clone, Copy)]
struct Visit {
    count: f64,
    last: i64,
}

/// Uma pasta que pode aparecer na paleta.
#[derive(Clone)]
pub struct Candidate {
    pub path: PathBuf,
    /// Caminho para mostrar ("~/Documentos/Notas").
    pub display: String,
    /// `display` sem acentos e em minúsculas, para comparar.
    folded: String,
    /// Só o nome da pasta, dobrado.
    folded_name: String,
}

impl Candidate {
    fn new(path: PathBuf) -> Self {
        let display = display_path(&path);
        let folded = util::fold_for_search(&display);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| display.clone());
        let folded_name = util::fold_for_search(&name);
        Candidate { path, display, folded, folded_name }
    }
}

#[derive(Default)]
struct State {
    loaded: bool,
    visits: HashMap<PathBuf, Visit>,
    save_pending: bool,
    index: Rc<Vec<Candidate>>,
    index_time: Option<Instant>,
    indexing: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// Pasta aberta há pouco, esperando o tempo mínimo para contar.
    static PENDING: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static PENDING_GEN: Cell<u64> = const { Cell::new(0) };
}

fn db_path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("frequentes.tsv")
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// "/home/ana/Documentos" → "~/Documentos".
pub fn display_path(path: &Path) -> String {
    let home = glib::home_dir();
    if path == home {
        return "~".to_string();
    }
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn ensure_loaded(state: &mut State) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    let Ok(text) = std::fs::read_to_string(db_path()) else { return };
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(path), Some(count), Some(last)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(count), Ok(last)) = (count.parse::<f64>(), last.parse::<i64>()) else { continue };
        if !path.is_empty() {
            state.visits.insert(PathBuf::from(path), Visit { count, last });
        }
    }
    // Remove numa thread as pastas que não existem mais (sem travar a tela).
    let paths: Vec<PathBuf> = state.visits.keys().cloned().collect();
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
    std::thread::spawn(move || {
        let missing: Vec<PathBuf> = paths.into_iter().filter(|p| !looks_remote(p) && !p.is_dir()).collect();
        let _ = tx.send(missing);
    });
    glib::timeout_add_local(Duration::from_millis(200), move || match rx.try_recv() {
        Ok(missing) => {
            if !missing.is_empty() {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    for p in &missing {
                        s.visits.remove(p);
                    }
                });
                schedule_save();
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(_) => glib::ControlFlow::Break,
    });
}

/// Pastas de rede montadas pelo sistema: verificar se existem pode demorar.
fn looks_remote(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.contains("/gvfs/") || s.starts_with("/media/") || s.starts_with("/mnt/") || s.starts_with("/run/media/")
}

/// Avisa que esta pasta foi aberta. Conta como visita se ela continuar
/// aberta por um segundo e meio.
pub fn visited(dir: &gio::File) {
    let Some(path) = dir.path().filter(|_| dir.is_native()) else { return };
    let generation = PENDING_GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    PENDING.with(|p| *p.borrow_mut() = Some(path));
    glib::timeout_add_local_once(DWELL, move || {
        if PENDING_GEN.with(|g| g.get()) != generation {
            return; // outra pasta foi aberta antes
        }
        if let Some(path) = PENDING.with(|p| p.borrow_mut().take()) {
            record(path);
        }
    });
}

fn record(path: PathBuf) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        ensure_loaded(&mut s);
        let entry = s.visits.entry(path).or_insert(Visit { count: 0.0, last: 0 });
        entry.count += 1.0;
        entry.last = now();
        // Envelhecimento (como no zoxide): o total não cresce para sempre e
        // pastas esquecidas acabam saindo da lista.
        let total: f64 = s.visits.values().map(|v| v.count).sum();
        if total > 10_000.0 {
            for v in s.visits.values_mut() {
                v.count *= 0.9;
            }
            s.visits.retain(|_, v| v.count >= 0.5);
        }
        if s.visits.len() > 2000 {
            let mut all: Vec<(PathBuf, f64)> =
                s.visits.iter().map(|(p, v)| (p.clone(), frecency(v, now()))).collect();
            all.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (p, _) in all.into_iter().skip(2000) {
                s.visits.remove(&p);
            }
        }
    });
    schedule_save();
}

/// Tira uma pasta da memória (ex.: ela foi apagada).
pub fn forget(path: &Path) {
    STATE.with(|s| s.borrow_mut().visits.remove(path));
    schedule_save();
}

fn schedule_save() {
    let already = STATE.with(|s| std::mem::replace(&mut s.borrow_mut().save_pending, true));
    if already {
        return;
    }
    glib::timeout_add_local_once(Duration::from_secs(2), || {
        let text = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.save_pending = false;
            let mut out = String::new();
            for (path, v) in &s.visits {
                let p = path.to_string_lossy();
                if p.contains('\t') || p.contains('\n') {
                    continue;
                }
                out.push_str(&format!("{p}\t{:.3}\t{}\n", v.count, v.last));
            }
            out
        });
        let p = db_path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, text);
    });
}

/// Peso de uma pasta visitada: número de visitas × quão recente.
fn frecency(v: &Visit, now: i64) -> f64 {
    let age = (now - v.last).max(0);
    let recency = if age < 3600 {
        4.0
    } else if age < 86_400 {
        2.0
    } else if age < 7 * 86_400 {
        1.0
    } else {
        0.25
    };
    v.count * recency
}

/// Quão bem os termos digitados combinam com uma pasta (0 = não combina).
///
/// Regras (parecidas com as do zoxide):
/// - cada termo precisa aparecer no caminho, na ordem digitada;
/// - o último termo precisa estar no nome da própria pasta (vale mais se
///   for o começo do nome);
/// - se o último termo não aparece inteiro, aceita as letras em sequência
///   dentro do nome ("nfisc" → "notas fiscais"), valendo menos;
/// - caminhos mais curtos ganham um pouco.
pub fn match_quality(terms: &[String], folded_path: &str, folded_name: &str) -> f64 {
    if terms.is_empty() {
        return 1.0;
    }
    let mut pos = 0;
    let mut quality = 1.0;
    let last = terms.len() - 1;
    for (i, term) in terms.iter().enumerate() {
        match folded_path[pos..].find(term.as_str()) {
            Some(idx) => pos += idx + term.len(),
            None if i == last && is_subsequence(term, folded_name) => {
                quality *= 0.3;
            }
            None => return 0.0,
        }
    }
    let last_term = &terms[last];
    if folded_name.starts_with(last_term.as_str()) {
        quality *= 4.0;
    } else if folded_name.contains(last_term.as_str()) {
        quality *= 3.0;
    } else if !is_subsequence(last_term, folded_name) {
        // O último termo precisa estar no nome da pasta: "documentos" leva
        // a ~/Documentos, não a todas as pastas dentro dela.
        return 0.0;
    }
    if folded_name == last_term.as_str() {
        quality *= 1.5;
    }
    let depth = folded_path.matches('/').count() as f64;
    quality / (1.0 + depth * 0.05)
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|c| chars.any(|h| h == c))
}

/// Pastas mais parecidas com o texto digitado, da melhor para a pior.
/// Com o texto vazio, devolve as mais usadas.
pub fn find(query: &str, limit: usize) -> Vec<Candidate> {
    let terms: Vec<String> = util::fold_for_search(query)
        .split(|c: char| c.is_whitespace() || c == '/')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    let t = now();

    let (visited, index) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        ensure_loaded(&mut s);
        let visited: Vec<(PathBuf, f64)> = s.visits.iter().map(|(p, v)| (p.clone(), frecency(v, t))).collect();
        (visited, s.index.clone())
    });

    let mut scored: Vec<(f64, Candidate)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (path, weight) in visited {
        let c = Candidate::new(path);
        let q = match_quality(&terms, &c.folded, &c.folded_name);
        seen.insert(c.path.clone());
        if q > 0.0 {
            // Visitadas sempre ficam acima das que só estão no índice.
            scored.push((q * (1.0 + weight), c));
        }
    }
    if !terms.is_empty() {
        for c in index.iter() {
            if seen.contains(&c.path) {
                continue;
            }
            let q = match_quality(&terms, &c.folded, &c.folded_name);
            if q > 0.0 {
                scored.push((q * 0.1, c.clone()));
            }
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.display.len().cmp(&b.1.display.len())));
    scored.into_iter().take(limit).map(|(_, c)| c).collect()
}

/// Começa a montar (ou atualizar) o índice das pastas, se precisar.
/// `on_ready` é chamado quando ele estiver pronto (para a paleta atualizar
/// os resultados).
pub fn refresh_index(on_ready: impl Fn() + 'static) {
    INDEX_READY.with(|r| *r.borrow_mut() = Some(Rc::new(on_ready)));
    let needs = STATE.with(|s| {
        let s = s.borrow();
        !s.indexing && s.index_time.map(|t| t.elapsed() > INDEX_MAX_AGE).unwrap_or(true)
    });
    if !needs {
        return;
    }
    STATE.with(|s| s.borrow_mut().indexing = true);

    let mut roots = vec![glib::home_dir()];
    roots.extend(bookmark_dirs());
    let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
    std::thread::spawn(move || {
        let _ = tx.send(scan(&roots));
    });
    glib::timeout_add_local(Duration::from_millis(150), move || match rx.try_recv() {
        Ok(paths) => {
            // Dobrar os textos é rápido, mas 40 mil de uma vez ainda pesa:
            // faz em pedaços para não engasgar a tela.
            let built = Rc::new(RefCell::new(Vec::with_capacity(paths.len())));
            fold_in_chunks(Rc::new(paths), built, 0);
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(_) => {
            STATE.with(|s| s.borrow_mut().indexing = false);
            glib::ControlFlow::Break
        }
    });
}

thread_local! {
    /// Quem avisar quando o índice ficar pronto (a última paleta aberta).
    static INDEX_READY: RefCell<Option<Rc<dyn Fn()>>> = RefCell::new(None);
}

fn fold_in_chunks(paths: Rc<Vec<PathBuf>>, built: Rc<RefCell<Vec<Candidate>>>, start: usize) {
    const CHUNK: usize = 4000;
    let end = (start + CHUNK).min(paths.len());
    {
        let mut b = built.borrow_mut();
        for p in &paths[start..end] {
            b.push(Candidate::new(p.clone()));
        }
    }
    if end < paths.len() {
        glib::idle_add_local_once(move || fold_in_chunks(paths, built, end));
        return;
    }
    let list = std::mem::take(&mut *built.borrow_mut());
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.index = Rc::new(list);
        s.index_time = Some(Instant::now());
        s.indexing = false;
    });
    if let Some(f) = INDEX_READY.with(|r| r.borrow().clone()) {
        f();
    }
}

/// Pastas dos favoritos do GTK (os mesmos da barra lateral).
fn bookmark_dirs() -> Vec<PathBuf> {
    let file = glib::user_config_dir().join("gtk-3.0").join("bookmarks");
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    text.lines()
        .filter_map(|line| line.split(' ').next())
        .filter(|uri| uri.starts_with("file://"))
        .filter_map(|uri| gio::File::for_uri(uri).path())
        .filter(|p| !looks_remote(p))
        .collect()
}

/// Percorre as pastas (em largura, sem seguir atalhos e sem pastas ocultas).
/// Roda numa thread.
fn scan(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        roots.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = queue.pop_front() {
        if out.len() >= INDEX_MAX_DIRS {
            break;
        }
        if !seen.insert(dir.clone()) {
            continue;
        }
        out.push(dir.clone());
        if depth >= INDEX_MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            queue.push_back((entry.path(), depth + 1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(q: &str) -> Vec<String> {
        q.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn termos_em_ordem() {
        let path = "~/documentos/financeiro/2026/notas fiscais";
        let name = "notas fiscais";
        assert!(match_quality(&terms("notas fisc"), path, name) > 0.0);
        assert!(match_quality(&terms("fin notas"), path, name) > 0.0);
        // O último termo precisa estar no nome da pasta.
        assert_eq!(match_quality(&terms("documentos"), path, name), 0.0);
        // Fora de ordem não combina.
        assert_eq!(match_quality(&terms("notas fin"), path, name), 0.0);
        // Letras em sequência no nome valem, mas menos.
        let fuzzy = match_quality(&terms("nfisc"), path, name);
        assert!(fuzzy > 0.0 && fuzzy < match_quality(&terms("notas"), path, name));
    }

    #[test]
    fn nome_vale_mais_que_caminho() {
        // "fotos" no nome da pasta ganha de "fotos" só no meio do caminho.
        let a = match_quality(&terms("fotos"), "~/fotos", "fotos");
        let b = match_quality(&terms("fotos"), "~/fotos/2023/praia", "praia");
        assert!(a > b);
    }
}
