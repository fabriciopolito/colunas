//! Comparar duas pastas e sincronizar (ex.: Documentos × cópia no pendrive).
//!
//! Mostra, item por item, o que existe só de um lado, o que é diferente e o
//! que é igual (iguais ficam escondidos). Cada linha sugere uma ação:
//! copiar para a direita (→), para a esquerda (←) ou nada; um clique na
//! seta troca. "Sincronizar" faz as cópias numa thread.
//!
//! Segurança: nada é apagado. Um arquivo que vai ser substituído vai antes
//! para a Lixeira; se não der para mandá-lo para a Lixeira, ele não é
//! substituído.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::frecency;
use crate::util;

/// Acima disso a comparação para (pastas gigantes demais).
const MAX_ENTRIES: usize = 300_000;

// ----------------------------------------------------------------------
// Comparação (sem interface; roda numa thread)
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Meta {
    is_dir: bool,
    size: u64,
    mtime: i64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Status {
    OnlyLeft,
    OnlyRight,
    Different,
    /// Pasta de um lado, arquivo do outro.
    TypeMismatch,
    Same,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    ToRight,
    ToLeft,
    Nothing,
}

#[derive(Clone, Debug)]
struct Row {
    rel: String,
    left: Option<Meta>,
    right: Option<Meta>,
    status: Status,
    action: Action,
}

/// Lista tudo dentro de `root`: caminho relativo ("a/b.txt") → dados.
fn scan(root: &Path, cancel: &AtomicBool) -> Result<BTreeMap<String, Meta>, String> {
    let mut out = BTreeMap::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelado".into());
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(err) if rel.is_empty() => return Err(format!("{}: {err}", dir.display())),
            Err(_) => continue, // subpasta sem permissão: ignora
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else { continue };
            let name = entry.file_name().to_string_lossy().to_string();
            let child_rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let is_dir = meta.is_dir();
            out.insert(child_rel.clone(), Meta { is_dir, size: if is_dir { 0 } else { meta.len() }, mtime });
            if is_dir {
                stack.push((entry.path(), child_rel));
            }
            if out.len() > MAX_ENTRIES {
                return Err(tr!("Há mais de {} itens; escolha pastas menores.", MAX_ENTRIES));
            }
        }
    }
    Ok(out)
}

/// Compara o conteúdo, byte a byte (só quando tamanho é igual e a data não).
pub(crate) fn same_content(a: &Path, b: &Path, cancel: &AtomicBool) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    let mut ba = vec![0u8; 256 * 1024];
    let mut bb = vec![0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let na = match read_full(&mut fa, &mut ba) {
            Ok(n) => n,
            Err(_) => return false,
        };
        let nb = match read_full(&mut fb, &mut bb) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        let n = f.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

/// Algum ancestral de `rel` está no conjunto?
fn under(rel: &str, dirs: &HashSet<String>) -> bool {
    let mut current = rel;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if dirs.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn suggested(status: Status, left: Option<Meta>, right: Option<Meta>) -> Action {
    match status {
        Status::OnlyLeft => Action::ToRight,
        Status::OnlyRight => Action::ToLeft,
        Status::Different => {
            let (l, r) = (left.map(|m| m.mtime).unwrap_or(0), right.map(|m| m.mtime).unwrap_or(0));
            // O mais novo substitui o mais antigo.
            if l > r + 2 {
                Action::ToRight
            } else if r > l + 2 {
                Action::ToLeft
            } else {
                Action::Nothing
            }
        }
        Status::TypeMismatch | Status::Same => Action::Nothing,
    }
}

fn compare(left: &Path, right: &Path, cancel: &AtomicBool) -> Result<Vec<Row>, String> {
    let l = scan(left, cancel)?;
    let r = scan(right, cancel)?;
    let mut keys: Vec<&String> = l.keys().chain(r.keys()).collect();
    keys.sort_by(|a, b| util::natural_cmp(a, b));
    keys.dedup();

    // Pastas que existem de um lado só: aparecem como um item, sem o conteúdo.
    let mut whole: HashSet<String> = HashSet::new();
    let mut rows = Vec::new();
    for key in keys {
        if under(key, &whole) {
            continue;
        }
        let (lm, rm) = (l.get(key).copied(), r.get(key).copied());
        let status = match (lm, rm) {
            (Some(a), None) => {
                if a.is_dir {
                    whole.insert(key.clone());
                }
                Status::OnlyLeft
            }
            (None, Some(b)) => {
                if b.is_dir {
                    whole.insert(key.clone());
                }
                Status::OnlyRight
            }
            (Some(a), Some(b)) if a.is_dir && b.is_dir => continue,
            (Some(a), Some(b)) if a.is_dir != b.is_dir => {
                whole.insert(key.clone());
                Status::TypeMismatch
            }
            (Some(a), Some(b)) => {
                if a.size != b.size {
                    Status::Different
                } else if (a.mtime - b.mtime).abs() <= 2 {
                    // Pendrives (FAT) guardam a hora com 2 segundos de precisão.
                    Status::Same
                } else if same_content(&left.join(key), &right.join(key), cancel) {
                    Status::Same
                } else {
                    Status::Different
                }
            }
            (None, None) => continue,
        };
        rows.push(Row {
            rel: key.clone(),
            left: lm,
            right: rm,
            status,
            action: suggested(status, lm, rm),
        });
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelado".into());
    }
    Ok(rows)
}

// ----------------------------------------------------------------------
// Sincronizar (numa thread)
// ----------------------------------------------------------------------

enum Progress {
    Item(usize, usize, String),
    Error(String),
    Done,
}

struct Job {
    src: PathBuf,
    dst: PathBuf,
    is_dir: bool,
}

fn run_jobs(jobs: Vec<Job>, tx: mpsc::Sender<Progress>, cancel: Arc<AtomicBool>) {
    let total = jobs.len();
    for (i, job) in jobs.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = job.src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let _ = tx.send(Progress::Item(i + 1, total, name.clone()));

        // Comparando uma pasta com outra que está dentro dela: nunca troca
        // um item que contém a origem (iria junto para a Lixeira).
        if crate::conflict::contains_source(&gio::File::for_path(&job.src), &gio::File::for_path(&job.dst)) {
            let _ = tx.send(Progress::Error(tr!(
                "“{}”: {}",
                name,
                tr!("o item existente contém o que está sendo copiado ou movido; por segurança, nada foi substituído")
            )));
            continue;
        }
        // O que vai ser substituído vai antes para a Lixeira.
        if job.dst.symlink_metadata().is_ok() {
            if let Err(err) = gio::File::for_path(&job.dst).trash(gio::Cancellable::NONE) {
                let _ = tx.send(Progress::Error(tr!(
                    "“{}” não foi substituído: não deu para mandar a versão antiga para a Lixeira ({}).",
                    job.dst.display(),
                    err.message()
                )));
                continue;
            }
        }
        if let Some(parent) = job.dst.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                let _ = tx.send(Progress::Error(format!("{}: {err}", parent.display())));
                continue;
            }
        }
        let result = if job.is_dir { copy_tree(&job.src, &job.dst, &cancel) } else { copy_file(&job.src, &job.dst) };
        if let Err(message) = result {
            let _ = tx.send(Progress::Error(message));
        }
    }
    let _ = tx.send(Progress::Done);
}

fn copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    gio::File::for_path(src)
        .copy(
            &gio::File::for_path(dst),
            gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA,
            gio::Cancellable::NONE,
            None,
        )
        .map_err(|err| tr!("“{}”: {}", src.display(), err.message()))
}

fn copy_tree(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in entries.flatten() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let is_dir = from.symlink_metadata().map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            copy_tree(&from, &to, cancel)?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Janela
// ----------------------------------------------------------------------

const COL_ICON: u32 = 0;
const COL_REL: u32 = 1;
const COL_LEFT: u32 = 2;
const COL_ACTION: u32 = 3;
const COL_RIGHT: u32 = 4;
const COL_STATUS: u32 = 5;
const COL_INDEX: u32 = 6;
const COL_TIP: u32 = 7;

struct CompareWindow {
    window: gtk::Window,
    left: PathBuf,
    right: PathBuf,
    rows: RefCell<Vec<Row>>,
    store: gtk::ListStore,
    action_column: gtk::TreeViewColumn,
    show_same: gtk::CheckButton,
    spinner: gtk::Spinner,
    status: gtk::Label,
    summary: gtk::Label,
    sync_button: gtk::Button,
    refresh_button: gtk::Button,
    busy: Cell<bool>,
    cancel: RefCell<Arc<AtomicBool>>,
}

/// Abre a comparação entre duas pastas deste computador.
pub fn show(parent: Option<&gtk::Window>, left: &gio::File, right: &gio::File) {
    let (Some(lp), Some(rp)) = (left.path(), right.path()) else {
        util::show_error(parent, tr!("Não foi possível comparar"), tr!("Só dá para comparar pastas deste computador ou montadas nele."));
        return;
    };
    if lp == rp || lp.starts_with(&rp) || rp.starts_with(&lp) {
        util::show_error(parent, tr!("Não foi possível comparar"), tr!("Escolha duas pastas diferentes, uma fora da outra."));
        return;
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(tr!("Comparar pastas"));
    window.set_icon_name(Some("system-file-manager"));
    window.set_default_size(1000, 620);
    window.set_transient_for(parent);
    window.set_destroy_with_parent(true);

    // Cabeçalho: as duas pastas.
    let header = gtk::Grid::new();
    header.set_column_spacing(24);
    header.set_column_homogeneous(true);
    header.set_margin_start(12);
    header.set_margin_end(12);
    header.set_margin_top(10);
    header.set_margin_bottom(6);
    for (col, (title, path)) in [(tr!("Esquerda"), &lp), (tr!("Direita"), &rp)].into_iter().enumerate() {
        let b = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        b.pack_start(&gtk::Image::from_icon_name(Some("folder"), gtk::IconSize::Dnd), false, false, 0);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let t = gtk::Label::new(None);
        t.set_markup(&format!("<b>{title}</b>"));
        t.set_xalign(0.0);
        let p = gtk::Label::new(Some(&frecency::display_path(path)));
        p.set_xalign(0.0);
        p.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        p.set_tooltip_text(Some(&path.display().to_string()));
        p.style_context().add_class("dim-label");
        texts.pack_start(&t, false, false, 0);
        texts.pack_start(&p, false, false, 0);
        b.pack_start(&texts, true, true, 0);
        header.attach(&b, col as i32, 0, 1, 1);
    }

    let show_same = gtk::CheckButton::with_label(tr!("Mostrar itens iguais"));
    let spinner = gtk::Spinner::new();
    let status = gtk::Label::new(None);
    status.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    status.style_context().add_class("dim-label");
    let options = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    options.set_margin_start(12);
    options.set_margin_end(12);
    options.set_margin_bottom(6);
    options.pack_start(&show_same, false, false, 0);
    options.pack_end(&status, false, false, 0);
    options.pack_end(&spinner, false, false, 0);

    let store = gtk::ListStore::new(&[
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::U32,
        glib::Type::STRING,
    ]);
    let tree = gtk::TreeView::with_model(&store);
    tree.set_tooltip_column(COL_TIP as i32);
    tree.selection().set_mode(gtk::SelectionMode::Single);

    let item = gtk::TreeViewColumn::new();
    item.set_title(tr!("Item"));
    item.set_expand(true);
    item.set_resizable(true);
    let icon = gtk::CellRendererPixbuf::new();
    icon.set_padding(4, 2);
    CellLayoutExt::pack_start(&item, &icon, false);
    CellLayoutExt::add_attribute(&item, &icon, "icon-name", COL_ICON as i32);
    let text = gtk::CellRendererText::new();
    text.set_property("ellipsize", gtk::pango::EllipsizeMode::Middle);
    CellLayoutExt::pack_start(&item, &text, true);
    CellLayoutExt::add_attribute(&item, &text, "text", COL_REL as i32);
    tree.append_column(&item);

    let text_col = |title: &str, col: u32, width: i32| {
        let c = gtk::TreeViewColumn::new();
        c.set_title(title);
        c.set_resizable(true);
        c.set_min_width(width);
        let r = gtk::CellRendererText::new();
        r.set_padding(6, 0);
        CellLayoutExt::pack_start(&c, &r, true);
        CellLayoutExt::add_attribute(&c, &r, "text", col as i32);
        c
    };
    tree.append_column(&text_col(tr!("Esquerda"), COL_LEFT, 190));
    let action_column = gtk::TreeViewColumn::new();
    action_column.set_title(tr!("Ação"));
    let arrow = gtk::CellRendererPixbuf::new();
    arrow.set_padding(10, 0);
    CellLayoutExt::pack_start(&action_column, &arrow, true);
    CellLayoutExt::add_attribute(&action_column, &arrow, "icon-name", COL_ACTION as i32);
    tree.append_column(&action_column);
    tree.append_column(&text_col(tr!("Direita"), COL_RIGHT, 190));
    tree.append_column(&text_col(tr!("Situação"), COL_STATUS, 200));

    let scrolled = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scrolled.set_vexpand(true);
    scrolled.add(&tree);

    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    summary.set_line_wrap(true);
    let refresh_button = gtk::Button::with_label(tr!("Comparar de novo"));
    let sync_button = gtk::Button::with_label(tr!("Sincronizar…"));
    sync_button.style_context().add_class("suggested-action");
    let actions = gtk::ActionBar::new();
    actions.pack_start(&summary);
    actions.pack_end(&sync_button);
    actions.pack_end(&refresh_button);

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.pack_start(&header, false, false, 0);
    outer.pack_start(&options, false, false, 0);
    outer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
    outer.pack_start(&scrolled, true, true, 0);
    outer.pack_start(&actions, false, false, 0);
    window.add(&outer);

    let this = Rc::new(CompareWindow {
        window: window.clone(),
        left: lp,
        right: rp,
        rows: RefCell::new(Vec::new()),
        store,
        action_column,
        show_same: show_same.clone(),
        spinner,
        status,
        summary,
        sync_button: sync_button.clone(),
        refresh_button: refresh_button.clone(),
        busy: Cell::new(false),
        cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
    });

    let t = this.clone();
    show_same.connect_toggled(move |_| t.fill());
    let t = this.clone();
    refresh_button.connect_clicked(move |_| t.run_compare());
    let t = this.clone();
    sync_button.connect_clicked(move |_| t.confirm_sync());
    let t = this.clone();
    tree.connect_button_press_event(move |tree, event| {
        if event.button() != 1 || event.event_type() != gtk::gdk::EventType::ButtonPress {
            return glib::Propagation::Proceed;
        }
        let (x, y) = event.position();
        if let Some((Some(path), Some(column), _, _)) = tree.path_at_pos(x as i32, y as i32) {
            if column == t.action_column && !t.busy.get() {
                t.cycle_action(&path);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    // Duplo clique (ou Enter) num arquivo que existe dos dois lados: mostra
    // as diferenças linha por linha.
    let t = this.clone();
    tree.connect_row_activated(move |tree, path, _| {
        let Some(model) = tree.model() else { return };
        let Some(iter) = model.iter(path) else { return };
        let Ok(index) = model.value(&iter, COL_INDEX as i32).get::<u32>() else { return };
        let rows = t.rows.borrow();
        let Some(row) = rows.get(index as usize) else { return };
        let both_files = matches!((&row.left, &row.right), (Some(l), Some(r)) if !l.is_dir && !r.is_dir);
        if both_files {
            let (l, r) = (t.left.join(&row.rel), t.right.join(&row.rel));
            crate::file_diff::show(Some(&t.window), &gio::File::for_path(l), &gio::File::for_path(r));
        }
    });
    // Fechar a janela interrompe a comparação/cópia em andamento.
    let t = this.clone();
    window.connect_destroy(move |_| t.cancel.borrow().store(true, Ordering::Relaxed));

    window.show_all();
    this.run_compare();
}

impl CompareWindow {
    fn set_busy(&self, busy: bool, text: &str) {
        self.busy.set(busy);
        if busy {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
        self.status.set_text(text);
        self.refresh_button.set_sensitive(!busy);
        self.update_summary();
    }

    fn run_compare(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        self.set_busy(true, tr!("Comparando…"));
        let (left, right) = (self.left.clone(), self.right.clone());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(compare(&left, &right, &cancel));
        });
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            match rx.try_recv() {
                Ok(Ok(rows)) => {
                    *this.rows.borrow_mut() = rows;
                    this.set_busy(false, "");
                    this.fill();
                    glib::ControlFlow::Break
                }
                Ok(Err(message)) => {
                    this.set_busy(false, "");
                    if message != "cancelado" {
                        util::show_error(Some(&this.window), tr!("Não foi possível comparar"), &message);
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(_) => {
                    this.set_busy(false, "");
                    glib::ControlFlow::Break
                }
            }
        });
    }

    /// Preenche a lista (iguais só se "Mostrar itens iguais" estiver marcado).
    fn fill(&self) {
        self.store.clear();
        let show_same = self.show_same.is_active();
        for (i, row) in self.rows.borrow().iter().enumerate() {
            if row.status == Status::Same && !show_same {
                continue;
            }
            let is_dir = row.left.or(row.right).map(|m| m.is_dir).unwrap_or(false);
            let icon = if is_dir { "folder" } else { "text-x-generic" };
            self.store.insert_with_values(
                None,
                &[
                    (COL_ICON, &icon),
                    (COL_REL, &row.rel),
                    (COL_LEFT, &meta_text(row.left)),
                    (COL_ACTION, &action_icon(row.action)),
                    (COL_RIGHT, &meta_text(row.right)),
                    (COL_STATUS, &status_text(row)),
                    (COL_INDEX, &(i as u32)),
                    (COL_TIP, &tr!("Clique na seta para escolher: copiar para a direita, para a esquerda ou não fazer nada")),
                ],
            );
        }
        if self.store.iter_first().is_none() && !self.rows.borrow().is_empty() {
            self.status.set_text(tr!("Tudo igual nas duas pastas."));
        }
        self.update_summary();
    }

    /// Troca a ação da linha: → ← nada (só as que fazem sentido).
    fn cycle_action(&self, path: &gtk::TreePath) {
        let Some(iter) = self.store.iter(path) else { return };
        let index = self.store.value(&iter, COL_INDEX as i32).get::<u32>().unwrap_or(0) as usize;
        let new_action = {
            let mut rows = self.rows.borrow_mut();
            let Some(row) = rows.get_mut(index) else { return };
            let mut options = Vec::new();
            if row.left.is_some() {
                options.push(Action::ToRight);
            }
            if row.right.is_some() {
                options.push(Action::ToLeft);
            }
            options.push(Action::Nothing);
            let pos = options.iter().position(|a| *a == row.action).unwrap_or(options.len() - 1);
            row.action = options[(pos + 1) % options.len()];
            row.action
        };
        self.store.set_value(&iter, COL_ACTION, &action_icon(new_action).to_value());
        self.update_summary();
    }

    fn update_summary(&self) {
        let rows = self.rows.borrow();
        let count = |s: Status| rows.iter().filter(|r| r.status == s).count();
        let (only_l, only_r, diff, mismatch, same) = (
            count(Status::OnlyLeft),
            count(Status::OnlyRight),
            count(Status::Different),
            count(Status::TypeMismatch),
            count(Status::Same),
        );
        let to_right = rows.iter().filter(|r| r.action == Action::ToRight).count();
        let to_left = rows.iter().filter(|r| r.action == Action::ToLeft).count();
        let mut parts = vec![
            tr!("{} só na esquerda", only_l),
            tr!("{} só na direita", only_r),
            trn!("{} diferente", "{} diferentes", diff),
        ];
        if mismatch > 0 {
            parts.push(tr!("{} pasta × arquivo", mismatch));
        }
        parts.push(trn!("{} igual", "{} iguais", same));
        let plan = if to_right + to_left == 0 {
            tr!("Nada a copiar.").to_string()
        } else {
            tr!("Vai copiar: {} → direita, {} ← esquerda.", to_right, to_left)
        };
        self.summary.set_text(&format!("{}\n{plan}", parts.join(" · ")));
        self.sync_button.set_sensitive(!self.busy.get() && to_right + to_left > 0);
    }

    fn confirm_sync(self: &Rc<Self>) {
        let (to_right, to_left) = {
            let rows = self.rows.borrow();
            (
                rows.iter().filter(|r| r.action == Action::ToRight).count(),
                rows.iter().filter(|r| r.action == Action::ToLeft).count(),
            )
        };
        let item = |n: usize| trn!("{} item", "{} itens", n);
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            &tr!("Copiar {} para a direita e {} para a esquerda?", item(to_right), item(to_left)),
        );
        dialog.set_secondary_text(Some(
            tr!("Nada é apagado: arquivos que forem substituídos vão antes para a Lixeira."),
        ));
        dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
        dialog.add_button(tr!("Sincronizar"), gtk::ResponseType::Accept);
        dialog.set_default_response(gtk::ResponseType::Accept);
        let t = self.clone();
        dialog.connect_response(move |d, response| {
            d.close();
            if response == gtk::ResponseType::Accept {
                t.sync();
            }
        });
        dialog.show();
    }

    fn sync(self: &Rc<Self>) {
        let jobs: Vec<Job> = self
            .rows
            .borrow()
            .iter()
            .filter_map(|row| {
                let (src_root, dst_root, meta) = match row.action {
                    Action::ToRight => (&self.left, &self.right, row.left?),
                    Action::ToLeft => (&self.right, &self.left, row.right?),
                    Action::Nothing => return None,
                };
                Some(Job { src: src_root.join(&row.rel), dst: dst_root.join(&row.rel), is_dir: meta.is_dir })
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        self.set_busy(true, tr!("Copiando…"));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || run_jobs(jobs, tx, cancel));
        let errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            loop {
                match rx.try_recv() {
                    Ok(Progress::Item(i, total, name)) => this.status.set_text(&tr!("Copiando {} de {}: {}", i, total, name)),
                    Ok(Progress::Error(e)) => errors.borrow_mut().push(e),
                    Ok(Progress::Done) | Err(mpsc::TryRecvError::Disconnected) => {
                        this.set_busy(false, "");
                        let errors = errors.borrow();
                        if !errors.is_empty() {
                            let mut text = errors.iter().take(8).cloned().collect::<Vec<_>>().join("\n\n");
                            if errors.len() > 8 {
                                text.push_str(&trn!("\n\n…e mais {} problema.", "\n\n…e mais {} problemas.", errors.len() - 8));
                            }
                            util::show_error(Some(&this.window), tr!("Alguns itens não foram copiados"), &text);
                        }
                        // Compara de novo para mostrar como ficou.
                        this.run_compare();
                        return glib::ControlFlow::Break;
                    }
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                }
            }
        });
    }
}

fn meta_text(meta: Option<Meta>) -> String {
    match meta {
        None => "—".to_string(),
        Some(m) if m.is_dir => tr!("Pasta").to_string(),
        Some(m) => {
            let date = glib::DateTime::from_unix_local(m.mtime)
                .map(|d| util::format_date_short(&d))
                .unwrap_or_default();
            format!("{} · {date}", util::format_size(m.size))
        }
    }
}

fn action_icon(action: Action) -> Option<&'static str> {
    match action {
        Action::ToRight => Some("go-next-symbolic"),
        Action::ToLeft => Some("go-previous-symbolic"),
        Action::Nothing => None,
    }
}

fn status_text(row: &Row) -> String {
    match row.status {
        Status::OnlyLeft => tr!("Só na esquerda").into(),
        Status::OnlyRight => tr!("Só na direita").into(),
        Status::TypeMismatch => tr!("Pasta de um lado, arquivo do outro").into(),
        Status::Same => tr!("Igual").into(),
        Status::Different => {
            let (l, r) = (row.left.map(|m| m.mtime).unwrap_or(0), row.right.map(|m| m.mtime).unwrap_or(0));
            if l > r + 2 {
                tr!("Diferente — esquerda mais nova").into()
            } else if r > l + 2 {
                tr!("Diferente — direita mais nova").into()
            } else {
                tr!("Diferente").into()
            }
        }
    }
}

/// Escolhe a outra pasta (quando só uma foi selecionada).
pub fn choose_and_show(parent: Option<&gtk::Window>, left: gio::File) {
    let name = util::file_name(&left);
    let chooser = gtk::FileChooserDialog::with_buttons(
        Some(&tr!("Comparar “{}” com…", name)),
        parent,
        gtk::FileChooserAction::SelectFolder,
        &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Comparar"), gtk::ResponseType::Accept)],
    );
    if let Some(p) = left.parent() {
        let _ = chooser.set_current_folder_file(&p);
    }
    let parent = parent.cloned();
    chooser.connect_response(move |c, response| {
        let chosen = c.file();
        c.close();
        if response == gtk::ResponseType::Accept {
            if let Some(right) = chosen {
                show(parent.as_ref(), &left, &right);
            }
        }
    });
    chooser.show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compara_e_sugere() {
        let base = std::env::temp_dir().join(format!("colunas-teste-comparar-{}", std::process::id()));
        let (l, r) = (base.join("esq"), base.join("dir"));
        std::fs::create_dir_all(l.join("so-esquerda/sub")).unwrap();
        std::fs::create_dir_all(&r).unwrap();
        std::fs::write(l.join("so-esquerda/sub/a.txt"), "a").unwrap();
        std::fs::write(l.join("igual.txt"), "x").unwrap();
        std::fs::write(r.join("igual.txt"), "x").unwrap();
        std::fs::write(l.join("dif.txt"), "curto").unwrap();
        std::fs::write(r.join("dif.txt"), "bem mais longo").unwrap();
        std::fs::write(r.join("so-direita.txt"), "d").unwrap();

        let rows = compare(&l, &r, &AtomicBool::new(false)).unwrap();
        let find = |rel: &str| rows.iter().find(|x| x.rel == rel).map(|x| (x.status, x.action));
        assert_eq!(find("so-esquerda"), Some((Status::OnlyLeft, Action::ToRight)));
        // O conteúdo de uma pasta que só existe de um lado não aparece.
        assert_eq!(find("so-esquerda/sub/a.txt"), None);
        assert_eq!(find("so-direita.txt"), Some((Status::OnlyRight, Action::ToLeft)));
        assert_eq!(find("igual.txt").map(|x| x.0), Some(Status::Same));
        assert_eq!(find("dif.txt").map(|x| x.0), Some(Status::Different));
        let _ = std::fs::remove_dir_all(&base);
    }
}
