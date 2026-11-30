//! Busca por nome dentro da pasta atual e de todas as subpastas.
//! Roda numa thread separada e entrega os resultados aos poucos.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

use gtk::{gio, glib};

use crate::util;

const MAX_RESULTS: usize = 10_000;
const BATCH: usize = 100;

/// Um resultado: dados simples que podem atravessar threads.
pub struct Hit {
    path: PathBuf,
    is_dir: bool,
    size: u64,
    mtime: i64,
}

impl Hit {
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

/// Começa a buscar `query` (sem diferenciar maiúsculas e acentos) a partir
/// de `root`. Só pastas locais.
pub fn start(root: &Path, query: &str, show_hidden: bool) -> Search {
    let (sender, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let root = root.to_path_buf();
    let needle = util::fold_for_search(query);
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
                    if util::fold_for_search(&name).contains(&needle) {
                        use std::os::unix::fs::MetadataExt;
                        batch.push(Hit {
                            path: entry.path(),
                            is_dir,
                            size: meta.len(),
                            mtime: meta.mtime(),
                        });
                        total += 1;
                        if batch.len() >= BATCH {
                            if sender.send(std::mem::take(&mut batch)).is_err() {
                                return;
                            }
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
