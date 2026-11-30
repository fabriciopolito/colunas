//! Operações de arquivo: copiar, mover, criar atalhos, duplicar, mandar para
//! a lixeira, renomear, nova pasta, comprimir, abrir no terminal, "Abrir com"
//! e a área de transferência (compatível com o Nemo).
//!
//! As operações demoradas rodam numa thread separada. Se passarem de meio
//! segundo, aparece uma janelinha de progresso com o botão Cancelar.
//! Excluir (Delete) manda para a Lixeira. Apagar de vez só com Shift+Delete,
//! e sempre depois de confirmar.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::undo::{self, Op};
use crate::util;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransferKind {
    Copy,
    Move,
    Link,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Conflict {
    KeepBoth,
    Replace,
    Skip,
}

/// Um item de uma operação: origem → destino.
struct Item {
    src: gio::File,
    dst: gio::File,
    replace: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    Copy,
    Move,
    Link,
    Trash,
    /// Tirar da Lixeira e pôr de volta no lugar original.
    Restore,
    /// Apagar tudo o que está na Lixeira (só depois de confirmar).
    EmptyTrash,
    /// Apagar permanentemente, sem passar pela Lixeira (só depois de confirmar).
    Delete,
}

/// Estado compartilhado entre a thread de trabalho e a interface.
#[derive(Default)]
struct Progress {
    total: AtomicU64,
    done: AtomicU64,
    finished: AtomicBool,
    current: Mutex<String>,
    errors: Mutex<Vec<String>>,
    /// Arquivo sendo copiado agora (caminho no destino) e quanto já tinha
    /// sido feito antes dele. Para arquivos locais o GIO só informa o
    /// andamento no fim; a janela mede o tamanho do destino para a barra
    /// não ficar parada num arquivo grande.
    copying: Mutex<Option<(std::path::PathBuf, u64)>>,
    /// (origem, destino) de cada item que deu certo.
    results: Mutex<Vec<(gio::File, gio::File)>>,
}

type Done = Box<dyn FnOnce(Vec<gio::File>)>;

// ----------------------------------------------------------------------
// Copiar / mover / atalho
// ----------------------------------------------------------------------

/// Copia, move ou cria atalhos de `sources` dentro de `dest_dir`.
/// `on_done` recebe os arquivos criados no destino.
pub fn transfer(
    parent: Option<gtk::Window>,
    sources: Vec<gio::File>,
    dest_dir: gio::File,
    kind: TransferKind,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let mut errors = Vec::new();
    let mut plain = Vec::new(); // (origem, destino) sem conflito
    let mut conflicts = Vec::new(); // (origem, destino que já existe)

    for src in sources {
        let name = util::file_name(&src);
        // Pasta dentro dela mesma?
        if dest_dir.equal(&src) || dest_dir.has_prefix(&src) {
            errors.push(format!("Não é possível pôr “{name}” dentro dela mesma."));
            continue;
        }
        let same_folder = src.parent().map(|p| p.equal(&dest_dir)).unwrap_or(false);
        if same_folder && kind != TransferKind::Copy {
            continue; // mover para a mesma pasta: nada a fazer
        }
        let target = dest_dir.child(&name);
        if same_folder {
            // Copiar na mesma pasta: cria "nome 2.ext" automaticamente.
            plain.push((src, keep_both_name(&dest_dir, &name)));
        } else if target.query_exists(gio::Cancellable::NONE) {
            conflicts.push((src, target));
        } else {
            plain.push((src, target));
        }
    }

    if !errors.is_empty() {
        util::show_error(parent.as_ref(), "Alguns itens não foram transferidos", &errors.join("\n"));
    }

    let job_kind = match kind {
        TransferKind::Copy => JobKind::Copy,
        TransferKind::Move => JobKind::Move,
        TransferKind::Link => JobKind::Link,
    };
    let start = move |parent: Option<gtk::Window>, items: Vec<Item>, dest_dir: gio::File, on_done: Done| {
        if items.is_empty() {
            on_done(Vec::new());
            return;
        }
        let verb = match kind {
            TransferKind::Copy => "Copiando",
            TransferKind::Move => "Movendo",
            TransferKind::Link => "Criando atalhos",
        };
        let title = format!(
            "{verb} {} para “{}”",
            count_text(items.len()),
            util::friendly_dir_name(&dest_dir)
        );
        run_job(parent, title, job_kind, items, true, on_done);
    };

    let mut items: Vec<Item> = plain
        .into_iter()
        .map(|(src, dst)| Item { src, dst, replace: false })
        .collect();

    if conflicts.is_empty() {
        start(parent, items, dest_dir, Box::new(on_done));
        return;
    }

    // Pergunta uma vez o que fazer com os itens que já existem no destino.
    let (conflicts_ref, dest_ref) = (conflicts.clone(), dest_dir.clone());
    ask_conflict(parent.clone(), &conflicts_ref, &dest_ref, move |choice| {
        for (src, target) in conflicts {
            match choice {
                Some(Conflict::Replace) => items.push(Item { src, dst: target, replace: true }),
                Some(Conflict::KeepBoth) => {
                    let name = util::file_name(&target);
                    items.push(Item { src, dst: keep_both_name(&dest_dir, &name), replace: false });
                }
                Some(Conflict::Skip) => {}
                None => return, // cancelou tudo
            }
        }
        start(parent, items, dest_dir, Box::new(on_done));
    });
}

/// "foto.jpg" → "foto 2.jpg", "foto 3.jpg"... ("Manter ambos")
fn keep_both_name(dir: &gio::File, name: &str) -> gio::File {
    let is_dir = dir.child(name).query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        == gio::FileType::Directory;
    let (stem, ext) = util::split_extension(name, is_dir);
    util::unique_child(dir, &format!("{stem} 2{ext}"), |n| format!("{stem} {}{ext}", n + 1))
}

fn count_text(n: usize) -> String {
    if n == 1 {
        "1 item".to_string()
    } else {
        format!("{n} itens")
    }
}

fn ask_conflict(
    parent: Option<gtk::Window>,
    conflicts: &[(gio::File, gio::File)],
    dest_dir: &gio::File,
    reply: impl FnOnce(Option<Conflict>) + 'static,
) {
    let folder = util::friendly_dir_name(dest_dir);
    let primary = if conflicts.len() == 1 {
        format!(
            "Já existe um item chamado “{}” em “{folder}”.",
            util::file_name(&conflicts[0].1)
        )
    } else {
        format!("{} itens já existem em “{folder}”.", conflicts.len())
    };
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        &primary,
    );
    dialog.set_secondary_text(Some(
        "Você quer substituir pelo que está sendo transferido, manter os dois \
         (o novo ganha um número no nome) ou pular?\n\
         Ao substituir uma pasta, o conteúdo das duas é juntado.",
    ));
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    dialog.add_button("Pular", gtk::ResponseType::Other(1));
    dialog.add_button("Manter ambos", gtk::ResponseType::Other(2));
    dialog.add_button("Substituir", gtk::ResponseType::Other(3));
    dialog.set_default_response(gtk::ResponseType::Other(2));

    let reply = RefCell::new(Some(reply));
    dialog.connect_response(move |d, response| {
        let choice = match response {
            gtk::ResponseType::Other(1) => Some(Conflict::Skip),
            gtk::ResponseType::Other(2) => Some(Conflict::KeepBoth),
            gtk::ResponseType::Other(3) => Some(Conflict::Replace),
            _ => None,
        };
        d.close();
        if let Some(reply) = reply.borrow_mut().take() {
            reply(choice);
        }
    });
    dialog.show();
}

/// Duplica no mesmo lugar: "nome cópia.ext", "nome cópia 2.ext"...
pub fn duplicate(
    parent: Option<gtk::Window>,
    files: Vec<gio::File>,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let mut items = Vec::new();
    for src in files {
        let Some(dir) = src.parent() else { continue };
        let name = util::file_name(&src);
        let is_dir = src.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            == gio::FileType::Directory;
        let (stem, ext) = util::split_extension(&name, is_dir);
        let dst = util::unique_child(&dir, &format!("{stem} cópia{ext}"), |n| {
            format!("{stem} cópia {n}{ext}")
        });
        items.push(Item { src, dst, replace: false });
    }
    if items.is_empty() {
        return;
    }
    let title = format!("Duplicando {}", count_text(items.len()));
    run_job(parent, title, JobKind::Copy, items, true, Box::new(on_done));
}

/// Manda para a Lixeira (nunca apaga direto).
pub fn trash(parent: Option<gtk::Window>, files: Vec<gio::File>, on_done: impl FnOnce(Vec<gio::File>) + 'static) {
    if files.is_empty() {
        return;
    }
    let title = format!("Movendo {} para a Lixeira", count_text(files.len()));
    let items = files
        .into_iter()
        .map(|f| Item { dst: f.clone(), src: f, replace: false })
        .collect();
    run_job(parent, title, JobKind::Trash, items, true, Box::new(on_done));
}

/// Executa uma operação sem pedir confirmação nem registrar no histórico
/// de desfazer (usada pelo próprio Desfazer/Refazer).
pub fn run_pairs(
    parent: Option<gtk::Window>,
    kind: JobKind,
    pairs: Vec<(gio::File, gio::File)>,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    if pairs.is_empty() {
        on_done(Vec::new());
        return;
    }
    let title = match kind {
        JobKind::Copy => "Copiando",
        JobKind::Move => "Movendo",
        JobKind::Link => "Criando atalhos",
        JobKind::Trash => "Movendo para a Lixeira",
        JobKind::Restore => "Colocando de volta",
        JobKind::EmptyTrash => "Esvaziando a Lixeira",
        JobKind::Delete => "Excluindo permanentemente",
    };
    let title = format!("{title} {}", count_text(pairs.len()));
    let items = pairs.into_iter().map(|(src, dst)| Item { src, dst, replace: false }).collect();
    run_job(parent, title, kind, items, false, Box::new(on_done));
}

/// "Colocar de volta": tira itens da Lixeira e devolve ao lugar original.
pub fn restore_from_trash(parent: Option<gtk::Window>, items: Vec<gio::File>, on_done: impl FnOnce(Vec<gio::File>) + 'static) {
    let pairs = items.into_iter().map(|f| (f.clone(), f)).collect();
    run_pairs(parent, JobKind::Restore, pairs, on_done);
}

/// Esvazia a Lixeira depois de pedir confirmação.
pub fn empty_trash(parent: Option<gtk::Window>) {
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        "Apagar permanentemente todos os itens da Lixeira?",
    );
    dialog.set_secondary_text(Some("Esta ação não pode ser desfeita."));
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    if let Some(button) = dialog.add_button("Esvaziar Lixeira", gtk::ResponseType::Accept).downcast_ref::<gtk::Button>() {
        button.style_context().add_class("destructive-action");
    }
    dialog.set_default_response(gtk::ResponseType::Cancel);
    dialog.connect_response(move |d, response| {
        d.close();
        if response == gtk::ResponseType::Accept {
            let root = gio::File::for_uri("trash:///");
            run_pairs(parent.clone(), JobKind::EmptyTrash, vec![(root.clone(), root)], |_| {});
        }
    });
    dialog.show();
}

/// Apaga permanentemente (Shift+Delete), sem passar pela Lixeira, depois
/// de pedir confirmação. Não entra no Desfazer: não há como desfazer.
pub fn delete_permanently(
    parent: Option<gtk::Window>,
    files: Vec<gio::File>,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    if files.is_empty() {
        return;
    }
    let primary = if let [one] = files.as_slice() {
        format!("Excluir “{}” permanentemente?", util::file_name(one))
    } else {
        format!("Excluir {} itens permanentemente?", files.len())
    };
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        &primary,
    );
    dialog.set_secondary_text(Some(
        "Os itens não vão para a Lixeira: serão apagados de vez.\nEsta ação não pode ser desfeita.",
    ));
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    if let Some(button) = dialog.add_button("Excluir", gtk::ResponseType::Accept).downcast_ref::<gtk::Button>() {
        button.style_context().add_class("destructive-action");
    }
    dialog.set_default_response(gtk::ResponseType::Cancel);
    let pending = RefCell::new(Some((files, on_done)));
    dialog.connect_response(move |d, response| {
        d.close();
        let Some((files, on_done)) = pending.borrow_mut().take() else { return };
        if response != gtk::ResponseType::Accept {
            return;
        }
        let title = format!("Excluindo {} permanentemente", count_text(files.len()));
        let items = files
            .into_iter()
            .map(|f| Item { dst: f.clone(), src: f, replace: false })
            .collect();
        run_job(parent.clone(), title, JobKind::Delete, items, false, Box::new(on_done));
    });
    dialog.show();
}

/// Cria "Nova pasta com itens" e move a seleção para dentro dela
/// (Ctrl+Alt+N). Desfazer volta tudo como estava.
pub fn new_folder_with(
    parent: Option<gtk::Window>,
    dir: gio::File,
    files: Vec<gio::File>,
    on_done: impl FnOnce(gio::File) + 'static,
) {
    if files.is_empty() {
        return;
    }
    let folder = util::unique_child(&dir, "Nova pasta com itens", |n| format!("Nova pasta com itens {n}"));
    glib::MainContext::default().spawn_local(async move {
        if let Err(err) = folder.make_directory_future(glib::Priority::DEFAULT).await {
            util::show_error(parent.as_ref(), "Não foi possível criar a pasta", err.message());
            return;
        }
        let pairs: Vec<(gio::File, gio::File)> = files
            .into_iter()
            .map(|f| {
                let dst = folder.child(util::file_name(&f));
                (f, dst)
            })
            .collect();
        let f = folder.clone();
        run_pairs(parent, JobKind::Move, pairs.clone(), move |moved| {
            let done: Vec<(gio::File, gio::File)> = pairs
                .into_iter()
                .filter(|(_, d)| moved.iter().any(|m| m.equal(d)))
                .collect();
            undo::record(Op::Group(vec![Op::NewFolder(f.clone()), Op::Move(done)]));
            on_done(f);
        });
    });
}

// ----------------------------------------------------------------------
// Execução em segundo plano com janela de progresso
// ----------------------------------------------------------------------

fn run_job(parent: Option<gtk::Window>, title: String, kind: JobKind, items: Vec<Item>, record: bool, on_done: Done) {
    let progress = Arc::new(Progress::default());
    let cancellable = gio::Cancellable::new();

    // A thread recebe só tipos que podem cruzar threads (gio::File é seguro).
    let work: Vec<(gio::File, gio::File, bool)> =
        items.into_iter().map(|i| (i.src, i.dst, i.replace)).collect();
    {
        let progress = progress.clone();
        let cancellable = cancellable.clone();
        std::thread::spawn(move || {
            worker(kind, work, &progress, &cancellable);
            progress.finished.store(true, Ordering::SeqCst);
        });
    }

    let on_done = RefCell::new(Some(on_done));
    watch(parent.clone(), title, progress, cancellable, move |progress| {
        let errors = std::mem::take(&mut *progress.errors.lock().unwrap());
        show_errors(parent.as_ref(), &errors);
        let pairs = std::mem::take(&mut *progress.results.lock().unwrap());
        if record && !pairs.is_empty() {
            let op = match kind {
                JobKind::Copy => Some(Op::Copy(pairs.clone())),
                JobKind::Move => Some(Op::Move(pairs.clone())),
                JobKind::Link => Some(Op::Link(pairs.clone())),
                JobKind::Trash => Some(Op::Trash(pairs.iter().map(|(s, _)| s.clone()).collect())),
                JobKind::Restore | JobKind::EmptyTrash | JobKind::Delete => None,
            };
            if let Some(op) = op {
                undo::record(op);
            }
        }
        let results = pairs.into_iter().map(|(_, d)| d).collect();
        if let Some(cb) = on_done.borrow_mut().take() {
            cb(results);
        }
    });
}

fn show_errors(parent: Option<&gtk::Window>, errors: &[String]) {
    if errors.is_empty() {
        return;
    }
    let mut text = errors.iter().take(8).cloned().collect::<Vec<_>>().join("\n");
    if errors.len() > 8 {
        text.push_str(&format!("\n… e mais {} erro(s).", errors.len() - 8));
    }
    util::show_error(parent, "Houve problemas na operação", &text);
}

/// Acompanha uma operação da thread de trabalho a partir da interface: a
/// janela de progresso aparece se demorar mais de 0,6 s e some no fim.
/// `on_finish` roda uma vez, quando a thread terminar.
fn watch(
    parent: Option<gtk::Window>,
    title: String,
    progress: Arc<Progress>,
    cancellable: gio::Cancellable,
    on_finish: impl FnOnce(&Progress) + 'static,
) {
    let started = glib::monotonic_time();
    let window: RefCell<Option<ProgressWindow>> = RefCell::new(None);
    let on_finish = RefCell::new(Some(on_finish));
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        if progress.finished.load(Ordering::SeqCst) {
            if let Some(w) = window.borrow_mut().take() {
                // Aqui não dá para usar close(): fechar a janela pelo X
                // cancela a operação e é barrado (delete-event), e isso
                // deixava a janela parada na tela depois de terminar.
                unsafe { w.window.destroy() };
            }
            if let Some(f) = on_finish.borrow_mut().take() {
                f(&progress);
            }
            return glib::ControlFlow::Break;
        }

        // Só mostra a janela se a operação estiver demorando.
        if window.borrow().is_none() && glib::monotonic_time() - started > 600_000 {
            *window.borrow_mut() = Some(ProgressWindow::new(parent.as_ref(), &title, &cancellable));
        }
        if let Some(w) = window.borrow().as_ref() {
            let total = progress.total.load(Ordering::Relaxed);
            let mut done = progress.done.load(Ordering::Relaxed);
            // Arquivo grande em cópia: mede o que já chegou ao destino.
            // (Pastas de rede ficam de fora: medir lá poderia demorar.)
            let copying = progress.copying.lock().unwrap().clone();
            if let Some((path, base)) = copying {
                if !path.to_string_lossy().contains("/gvfs/") {
                    if let Ok(meta) = std::fs::metadata(&path) {
                        done = done.max(base + meta.len());
                    }
                }
            }
            let done = done.min(total);
            if total > 0 {
                w.bar.set_fraction(done as f64 / total as f64);
                w.detail.set_text(&format!(
                    "{} de {}",
                    util::format_size(done),
                    util::format_size(total)
                ));
            } else {
                w.bar.pulse();
            }
            w.current.set_text(&progress.current.lock().unwrap());
        }
        glib::ControlFlow::Continue
    });
}

// ----------------------------------------------------------------------
// Tarefas longas genéricas (comprimir, extrair)
// ----------------------------------------------------------------------

/// O que a thread de uma tarefa usa para informar o andamento.
pub struct TaskProgress<'a> {
    p: &'a Progress,
    c: &'a gio::Cancellable,
}

impl TaskProgress<'_> {
    pub fn set_total(&self, bytes: u64) {
        self.p.total.store(bytes, Ordering::Relaxed);
    }
    pub fn add_done(&self, bytes: u64) {
        self.p.done.fetch_add(bytes, Ordering::Relaxed);
    }
    pub fn set_current(&self, text: &str) {
        *self.p.current.lock().unwrap() = text.to_string();
    }
    pub fn is_cancelled(&self) -> bool {
        self.c.is_cancelled()
    }
    /// Para os testes automáticos: roda `f` com um andamento de mentira.
    #[cfg(test)]
    pub fn for_test<R>(f: impl FnOnce(&TaskProgress) -> R) -> R {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        f(&TaskProgress { p: &p, c: &c })
    }

    /// Registra um problema sem parar a tarefa (mostrado no fim).
    pub fn report_error(&self, message: String) {
        self.p.errors.lock().unwrap().push(message);
    }
}

/// Roda `work` numa thread, com a mesma janela de progresso das cópias.
/// `work` devolve os caminhos criados (ou uma mensagem de erro). Com
/// `undo_label`, o resultado entra no Desfazer (que o manda para a Lixeira).
pub fn run_task(
    parent: Option<gtk::Window>,
    title: String,
    undo_label: Option<&'static str>,
    work: impl FnOnce(&TaskProgress) -> Result<Vec<std::path::PathBuf>, String> + Send + 'static,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let progress = Arc::new(Progress::default());
    let cancellable = gio::Cancellable::new();
    {
        let progress = progress.clone();
        let cancellable = cancellable.clone();
        std::thread::spawn(move || {
            let t = TaskProgress { p: &progress, c: &cancellable };
            match work(&t) {
                Ok(paths) => {
                    let mut results = progress.results.lock().unwrap();
                    for path in paths {
                        let f = gio::File::for_path(path);
                        results.push((f.clone(), f));
                    }
                }
                Err(message) if !cancellable.is_cancelled() => progress.errors.lock().unwrap().push(message),
                Err(_) => {} // cancelado: sem mensagem
            }
            progress.finished.store(true, Ordering::SeqCst);
        });
    }
    let p2 = parent.clone();
    watch(parent, title, progress, cancellable, move |progress| {
        let errors = std::mem::take(&mut *progress.errors.lock().unwrap());
        if !errors.is_empty() {
            util::show_error(p2.as_ref(), "A operação não foi concluída", &errors.join("\n"));
        }
        let files: Vec<gio::File> =
            std::mem::take(&mut *progress.results.lock().unwrap()).into_iter().map(|(f, _)| f).collect();
        if let (Some(label), false) = (undo_label, files.is_empty()) {
            undo::record(Op::Created { label, files: files.clone() });
        }
        on_done(files);
    });
}

struct ProgressWindow {
    window: gtk::Window,
    bar: gtk::ProgressBar,
    current: gtk::Label,
    detail: gtk::Label,
}

impl ProgressWindow {
    fn new(parent: Option<&gtk::Window>, title: &str, cancellable: &gio::Cancellable) -> Self {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("Operações de arquivo");
        window.set_transient_for(parent);
        window.set_type_hint(gdk::WindowTypeHint::Dialog);
        window.set_resizable(false);
        window.set_default_size(420, -1);
        window.set_icon_name(Some("system-file-manager"));

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
        vbox.set_margin_top(14);
        vbox.set_margin_bottom(14);
        vbox.set_margin_start(14);
        vbox.set_margin_end(14);

        let heading = gtk::Label::new(None);
        heading.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(title)));
        heading.set_xalign(0.0);
        heading.set_line_wrap(true);
        let current = gtk::Label::new(None);
        current.set_xalign(0.0);
        current.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        current.style_context().add_class("dim-label");
        let bar = gtk::ProgressBar::new();
        let detail = gtk::Label::new(None);
        detail.set_xalign(0.0);
        detail.style_context().add_class("dim-label");

        let cancel = gtk::Button::with_label("Cancelar");
        cancel.set_halign(gtk::Align::End);
        let c = cancellable.clone();
        cancel.connect_clicked(move |b| {
            c.cancel();
            b.set_sensitive(false);
        });
        let c = cancellable.clone();
        window.connect_delete_event(move |_, _| {
            c.cancel();
            glib::Propagation::Stop
        });

        vbox.pack_start(&heading, false, false, 0);
        vbox.pack_start(&current, false, false, 0);
        vbox.pack_start(&bar, false, false, 0);
        vbox.pack_start(&detail, false, false, 0);
        vbox.pack_start(&cancel, false, false, 4);
        window.add(&vbox);
        window.show_all();
        Self { window, bar, current, detail }
    }
}

/// Tamanho total (para a barra de progresso), sem seguir atalhos.
fn total_size(file: &gio::File, cancellable: &gio::Cancellable) -> u64 {
    let Ok(info) = file.query_info(
        "standard::type,standard::size",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(cancellable),
    ) else {
        return 0;
    };
    if info.file_type() != gio::FileType::Directory {
        return info.size().max(0) as u64;
    }
    let Ok(en) = file.enumerate_children(
        "standard::name",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(cancellable),
    ) else {
        return 0;
    };
    let mut sum = 0;
    while let Ok(Some(child)) = en.next_file(Some(cancellable)) {
        sum += total_size(&file.child(child.name()), cancellable);
    }
    sum
}

fn worker(kind: JobKind, items: Vec<(gio::File, gio::File, bool)>, p: &Progress, c: &gio::Cancellable) {
    if matches!(kind, JobKind::Copy | JobKind::Move) {
        let total: u64 = items.iter().map(|(src, _, _)| total_size(src, c)).sum();
        p.total.store(total, Ordering::Relaxed);
    }

    for (src, dst, replace) in items {
        if c.is_cancelled() {
            break;
        }
        let name = util::file_name(&src);
        *p.current.lock().unwrap() = name.clone();
        let result = match kind {
            JobKind::Copy => copy_recursive(&src, &dst, replace, c, p),
            JobKind::Move => move_item(&src, &dst, replace, c, p),
            JobKind::Link => make_link(&src, &dst),
            JobKind::Trash => src.trash(Some(c)),
            JobKind::Restore => crate::trash::restore(&src, c),
            JobKind::EmptyTrash => crate::trash::empty(c),
            // Itens da Lixeira (trash:///): o gvfs apaga o item inteiro de
            // uma vez e não deixa mexer no que está dentro dele.
            JobKind::Delete if crate::trash::is_trash(&src) => src.delete(Some(c)),
            JobKind::Delete => remove_recursive(&src, c),
        };
        match result {
            Ok(()) => p.results.lock().unwrap().push((src, dst)),
            Err(err) if err.matches(gio::IOErrorEnum::Cancelled) => break,
            Err(err) => {
                let msg = if kind == JobKind::Trash && err.matches(gio::IOErrorEnum::NotSupported) {
                    format!(
                        "“{name}”: este local não tem Lixeira. O item NÃO foi apagado."
                    )
                } else {
                    format!("“{name}”: {}", err.message())
                };
                p.errors.lock().unwrap().push(msg);
            }
        }
    }
}

fn copy_recursive(
    src: &gio::File,
    dst: &gio::File,
    replace: bool,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    let info = src.query_info(
        "standard::type,standard::size",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    )?;
    if info.file_type() == gio::FileType::Directory {
        match dst.make_directory(Some(c)) {
            Ok(()) => {}
            // "Substituir" uma pasta: junta o conteúdo das duas.
            Err(e) if replace && e.matches(gio::IOErrorEnum::Exists) => {}
            Err(e) => return Err(e),
        }
        let en = src.enumerate_children(
            "standard::name",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            Some(c),
        )?;
        while let Some(child) = en.next_file(Some(c))? {
            let name = child.name();
            copy_recursive(&src.child(&name), &dst.child(&name), replace, c, p)?;
        }
        return Ok(());
    }

    let base = p.done.load(Ordering::Relaxed);
    let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
    if replace {
        flags |= gio::FileCopyFlags::OVERWRITE;
    }
    let mut on_progress = |current: i64, _total: i64| {
        p.done.store(base + current.max(0) as u64, Ordering::Relaxed);
    };
    *p.copying.lock().unwrap() = dst.path().map(|path| (path, base));
    let result = src.copy(dst, flags, Some(c), Some(&mut on_progress));
    *p.copying.lock().unwrap() = None;
    result?;
    p.done.store(base + info.size().max(0) as u64, Ordering::Relaxed);
    Ok(())
}

fn move_item(
    src: &gio::File,
    dst: &gio::File,
    replace: bool,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    let is_dir = src.query_file_type(gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c))
        == gio::FileType::Directory;
    let dst_is_dir = dst.query_file_type(gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c))
        == gio::FileType::Directory;

    // Mover uma pasta por cima de outra: junta (copia e depois remove a origem).
    let merge = replace && is_dir && dst_is_dir;
    if !merge {
        let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
        if replace {
            flags |= gio::FileCopyFlags::OVERWRITE;
        }
        let size = total_size(src, c);
        let base = p.done.load(Ordering::Relaxed);
        let mut on_progress = |current: i64, _total: i64| {
            p.done.store(base + current.max(0) as u64, Ordering::Relaxed);
        };
        match src.move_(dst, flags, Some(c), Some(&mut on_progress)) {
            Ok(()) => {
                p.done.store(base + size, Ordering::Relaxed);
                return Ok(());
            }
            // Pasta para outro disco: o GIO não move pastas entre discos.
            Err(e) if e.matches(gio::IOErrorEnum::WouldRecurse)
                || e.matches(gio::IOErrorEnum::WouldMerge)
                || e.matches(gio::IOErrorEnum::NotSupported) => {}
            Err(e) => return Err(e),
        }
    }
    // Copia tudo e só remove a origem se a cópia deu certo.
    copy_recursive(src, dst, replace, c, p)?;
    remove_recursive(src, c)
}

/// Usado para concluir um "mover" entre discos (depois da cópia completa) e
/// para o "Excluir permanentemente". Não segue atalhos: apaga o atalho, não
/// o que ele aponta.
fn remove_recursive(file: &gio::File, c: &gio::Cancellable) -> Result<(), glib::Error> {
    if file.query_file_type(gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c))
        == gio::FileType::Directory
    {
        let en = file.enumerate_children(
            "standard::name",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            Some(c),
        )?;
        while let Some(child) = en.next_file(Some(c))? {
            remove_recursive(&file.child(child.name()), c)?;
        }
    }
    file.delete(Some(c))
}

fn make_link(src: &gio::File, dst: &gio::File) -> Result<(), glib::Error> {
    let target = src
        .path()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| src.uri().to_string());
    dst.make_symbolic_link(target, gio::Cancellable::NONE)
}

// ----------------------------------------------------------------------
// Operações rápidas (assíncronas, sem janela de progresso)
// ----------------------------------------------------------------------

/// Renomeia. `on_done` recebe o arquivo com o novo nome.
pub fn rename(parent: Option<gtk::Window>, file: gio::File, new_name: String, on_done: impl FnOnce(gio::File) + 'static) {
    let new_name = new_name.trim().to_string();
    let old_name = util::file_name(&file);
    if new_name.is_empty() || new_name == old_name {
        return;
    }
    if new_name.contains('/') {
        util::show_error(parent.as_ref(), "Nome inválido", "O nome não pode conter “/”.");
        return;
    }
    glib::MainContext::default().spawn_local(async move {
        match file.set_display_name_future(&new_name, glib::Priority::DEFAULT).await {
            Ok(renamed) => {
                undo::record(Op::Rename { from: file.clone(), to: renamed.clone() });
                on_done(renamed)
            }
            Err(err) => {
                let secondary = if err.matches(gio::IOErrorEnum::Exists) {
                    format!("Já existe um item chamado “{new_name}” nesta pasta.")
                } else {
                    err.message().to_string()
                };
                util::show_error(
                    parent.as_ref(),
                    &format!("Não foi possível renomear “{old_name}”"),
                    &secondary,
                );
            }
        }
    });
}

/// Cria "pasta sem título" (ou "pasta sem título 2"...).
pub fn new_folder(parent: Option<gtk::Window>, dir: gio::File, on_done: impl FnOnce(gio::File) + 'static) {
    let folder = util::unique_child(&dir, "pasta sem título", |n| format!("pasta sem título {n}"));
    glib::MainContext::default().spawn_local(async move {
        match folder.make_directory_future(glib::Priority::DEFAULT).await {
            Ok(()) => {
                undo::record(Op::NewFolder(folder.clone()));
                on_done(folder)
            }
            Err(err) => util::show_error(parent.as_ref(), "Não foi possível criar a pasta", err.message()),
        }
    });
}

/// Comprime em .zip (formato padrão, com nomes em UTF-8, que abre em
/// qualquer sistema). Um item: "nome.zip"; vários: "Arquivo.zip".
pub fn compress(
    parent: Option<gtk::Window>,
    dir: gio::File,
    files: Vec<gio::File>,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let paths: Vec<std::path::PathBuf> = files.iter().filter_map(|f| f.path()).collect();
    if dir.path().is_none() || paths.len() != files.len() {
        util::show_error(parent.as_ref(), "Não foi possível comprimir", "Só é possível comprimir arquivos de pastas locais.");
        return;
    }
    if files.is_empty() {
        return;
    }
    let archive = if files.len() == 1 {
        let name = util::file_name(&files[0]);
        util::unique_child(&dir, &format!("{name}.zip"), |n| format!("{name} {n}.zip"))
    } else {
        util::unique_child(&dir, "Arquivo.zip", |n| format!("Arquivo {n}.zip"))
    };
    let Some(archive_path) = archive.path() else { return };
    let title = format!("Comprimindo {}", count_text(paths.len()));
    run_task(
        parent,
        title,
        Some("Comprimir"),
        move |t| crate::archive::compress_zip(&paths, &archive_path, t).map(|()| vec![archive_path]),
        on_done,
    );
}

/// Extrai arquivos comprimidos (zip, tar, tar.gz, tar.bz2, tar.xz, .gz,
/// .bz2, .xz) na pasta onde eles estão. Se o conteúdo for um único item,
/// ele vai direto para a pasta; senão, vai para uma pasta com o nome do
/// arquivo comprimido. Outros formatos (7z, rar...) usam o Gerenciador de
/// compactação do Mint, se estiver instalado.
pub fn extract(parent: Option<gtk::Window>, archives: Vec<gio::File>, on_done: impl FnOnce(Vec<gio::File>) + 'static) {
    let mut native = Vec::new();
    for archive in archives {
        let Some(path) = archive.path() else {
            util::show_error(parent.as_ref(), "Não foi possível extrair", "Só é possível extrair arquivos de pastas locais.");
            continue;
        };
        if crate::archive::Format::detect(&path).is_some() {
            native.push(path);
        } else {
            extract_external(parent.as_ref(), &path);
        }
    }
    if native.is_empty() {
        return;
    }
    let title = if native.len() == 1 {
        format!("Extraindo “{}”", native[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
    } else {
        format!("Extraindo {}", count_text(native.len()))
    };
    run_task(
        parent,
        title,
        Some("Extrair"),
        move |t| {
            let mut created = Vec::new();
            for path in &native {
                let dest = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                match crate::archive::extract(path, &dest, t) {
                    Ok(out) => created.push(out),
                    Err(e) if t.is_cancelled() => return Err(e),
                    // Um arquivo com problema não impede os outros.
                    Err(e) => t.report_error(e),
                }
            }
            Ok(created)
        },
        on_done,
    );
}

/// Formatos que o Colunas não extrai sozinho (7z, rar, zst...): usa o
/// Gerenciador de compactação (file-roller) ou o 7z, se instalados.
fn extract_external(parent: Option<&gtk::Window>, path: &std::path::Path) {
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let argv: Vec<std::ffi::OsString> = if glib::find_program_in_path("file-roller").is_some() {
        vec!["file-roller".into(), "--extract-here".into(), path.as_os_str().into()]
    } else if glib::find_program_in_path("7z").is_some() {
        let mut out = std::ffi::OsString::from("-o");
        out.push(&dir);
        vec!["7z".into(), "x".into(), "-y".into(), out, path.as_os_str().into()]
    } else {
        util::show_error(
            parent,
            "Formato não suportado",
            "O Colunas extrai zip, tar, tar.gz, tar.bz2, tar.xz, .gz, .bz2 e .xz.\n\
             Para outros formatos (7z, rar...), instale o Gerenciador de compactação:\n\
             sudo apt install file-roller p7zip-full",
        );
        return;
    };
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_cwd(&dir);
    let refs: Vec<&std::ffi::OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
    if let Err(err) = launcher.spawn(&refs) {
        util::show_error(parent, "Não foi possível extrair", err.message());
    }
}

/// Abre o terminal padrão do Cinnamon na pasta.
pub fn open_terminal(parent: Option<gtk::Window>, dir: &gio::File) {
    let Some(path) = dir.path() else {
        util::show_error(parent.as_ref(), "Não foi possível abrir o terminal", "Esta pasta não é local.");
        return;
    };
    let mut candidates: Vec<String> = Vec::new();
    let schema_id = "org.cinnamon.desktop.default-applications.terminal";
    let has_schema = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(schema_id, true))
        .is_some();
    if has_schema {
        let exec = gio::Settings::new(schema_id).string("exec").to_string();
        if !exec.is_empty() {
            candidates.push(exec);
        }
    }
    candidates.extend(["x-terminal-emulator".to_string(), "gnome-terminal".to_string()]);

    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_cwd(&path);
    for exec in candidates {
        let argv: Vec<std::ffi::OsString> = exec.split_whitespace().map(Into::into).collect();
        let refs: Vec<&std::ffi::OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
        if !refs.is_empty() && launcher.spawn(&refs).is_ok() {
            return;
        }
    }
    util::show_error(parent.as_ref(), "Não foi possível abrir o terminal", "Nenhum terminal foi encontrado.");
}

/// Abre os arquivos num aplicativo escolhido.
pub fn open_with_app(widget: &impl IsA<gtk::Widget>, app: &gio::AppInfo, files: &[gio::File]) {
    let ctx = widget.as_ref().display().app_launch_context();
    let uris: Vec<String> = files.iter().map(|f| f.uri().to_string()).collect();
    let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
    if let Err(err) = app.launch_uris(&refs, ctx.as_ref()) {
        util::show_error(
            util::parent_window(widget).as_ref(),
            &format!("Não foi possível abrir com {}", app.display_name()),
            err.message(),
        );
    }
}

/// Aplicativos que abrem esse tipo de arquivo (o padrão primeiro).
pub fn apps_for_type(content_type: &str) -> Vec<gio::AppInfo> {
    let mut apps = gio::AppInfo::all_for_type(content_type);
    if let Some(default) = gio::AppInfo::default_for_type(content_type, false) {
        apps.retain(|a| a.id() != default.id());
        apps.insert(0, default);
    }
    apps.retain(|a| a.should_show());
    apps
}

// ----------------------------------------------------------------------
// Área de transferência (mesmo formato do Nemo/Nautilus)
// ----------------------------------------------------------------------

const GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";

pub fn copy_to_clipboard(files: &[gio::File], cut: bool) {
    if files.is_empty() {
        return;
    }
    let uris: Vec<String> = files.iter().map(|f| f.uri().to_string()).collect();
    let text = files
        .iter()
        .map(|f| f.parse_name().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let special = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));

    let targets = [
        gtk::TargetEntry::new(GNOME_COPIED_FILES, gtk::TargetFlags::empty(), 0),
        gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 1),
        gtk::TargetEntry::new("UTF8_STRING", gtk::TargetFlags::empty(), 2),
        gtk::TargetEntry::new("text/plain", gtk::TargetFlags::empty(), 2),
    ];
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    clipboard.set_with_data(&targets, move |_, selection, info| match info {
        0 => selection.set(&selection.target(), 8, special.as_bytes()),
        1 => {
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            selection.set_uris(&refs);
        }
        _ => {
            selection.set_text(&text);
        }
    });
}

/// Lê arquivos da área de transferência: (arquivos, foi "recortar"?).
pub fn read_clipboard(callback: impl FnOnce(Vec<gio::File>, bool) + 'static) {
    let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let atom = gdk::Atom::intern(GNOME_COPIED_FILES);
    let callback = Rc::new(RefCell::new(Some(callback)));
    clipboard.request_contents(&atom, move |clipboard, selection| {
        let data = selection.data();
        let text = String::from_utf8_lossy(&data).trim_end_matches('\0').to_string();
        let mut lines = text.lines();
        if let Some(first) = lines.next() {
            let cut = first.trim() == "cut";
            let files: Vec<gio::File> = lines
                .filter(|l| !l.trim().is_empty())
                .map(|l| gio::File::for_uri(l.trim()))
                .collect();
            if !files.is_empty() {
                if let Some(cb) = callback.borrow_mut().take() {
                    cb(files, cut);
                }
                return;
            }
        }
        // Outros programas: só uma lista de URIs (sempre "copiar").
        let callback = callback.clone();
        clipboard.request_uris(move |_, uris| {
            let files = uris.iter().map(|u| gio::File::for_uri(u)).collect();
            if let Some(cb) = callback.borrow_mut().take() {
                cb(files, false);
            }
        });
    });
}

/// Depois de colar algo recortado, limpa a área de transferência.
pub fn clear_clipboard() {
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).clear();
}

/// Oculta ou volta a mostrar itens usando o arquivo ".hidden" da pasta (o
/// mesmo padrão do Nemo). Itens cujo nome começa com ponto já são ocultos.
pub fn set_hidden(parent: Option<gtk::Window>, files: &[gio::File], hide: bool) {
    use std::collections::BTreeMap;
    let mut by_dir: BTreeMap<std::path::PathBuf, Vec<String>> = BTreeMap::new();
    for f in files {
        if let (Some(dir), Some(name)) = (f.parent().and_then(|p| p.path()), f.basename()) {
            by_dir.entry(dir).or_default().push(name.to_string_lossy().to_string());
        }
    }
    for (dir, names) in by_dir {
        let path = dir.join(".hidden");
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = current.lines().map(str::to_string).filter(|l| !l.is_empty()).collect();
        for name in names {
            if name.starts_with('.') {
                continue;
            }
            if hide {
                if !lines.contains(&name) {
                    lines.push(name);
                }
            } else {
                lines.retain(|l| *l != name);
            }
        }
        let mut text = lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        if let Err(err) = std::fs::write(&path, text) {
            util::show_error(parent.as_ref(), "Não foi possível ocultar", &err.to_string());
            return;
        }
    }
}
