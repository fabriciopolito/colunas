//! Operações de arquivo: copiar, mover, criar atalhos, duplicar, mandar para
//! a lixeira, renomear, nova pasta, comprimir, abrir no terminal, "Abrir com"
//! e a área de transferência (compatível com o Nemo).
//!
//! As operações demoradas rodam numa thread, pela fila de operações
//! (`jobs.rs`), que mostra o andamento e permite pausar e cancelar.
//! Excluir (Delete) manda para a Lixeira. Apagar de vez só com Shift+Delete,
//! e sempre depois de confirmar.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::admin::{self, AdminOp};
use crate::conflict::{keep_both_name, Action, Resolution, Resolver};
use crate::jobs::{self, Progress};
use crate::oplog;
use crate::undo::{self, Op};
use crate::util;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransferKind {
    Copy,
    Move,
    Link,
}

/// Um item de uma operação: origem → destino.
struct Item {
    src: gio::File,
    dst: gio::File,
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
    let mut items = Vec::new();

    for src in sources {
        let name = util::file_name(&src);
        // Pasta dentro dela mesma (também por atalho ou montagem)?
        if inside_source(&src, &dest_dir) {
            errors.push(tr!("Não é possível pôr “{}” dentro dela mesma.", name));
            continue;
        }
        let same_folder = src.parent().map(|p| p.equal(&dest_dir)).unwrap_or(false);
        if same_folder && kind != TransferKind::Copy {
            continue; // mover para a mesma pasta: nada a fazer
        }
        // Copiar na mesma pasta: cria "nome 2.ext" automaticamente. Os
        // outros conflitos (o destino já tem um item com o mesmo nome) são
        // perguntados durante a operação, item por item (conflict.rs).
        let dst = if same_folder { keep_both_name(&dest_dir, &name) } else { dest_dir.child(&name) };
        items.push(Item { src, dst });
    }

    if !errors.is_empty() {
        util::show_error(parent.as_ref(), tr!("Alguns itens não foram transferidos"), &errors.join("\n"));
    }
    if items.is_empty() {
        on_done(Vec::new());
        return;
    }

    let (count, folder) = (count_text(items.len()), util::friendly_dir_name(&dest_dir));
    let (job_kind, title) = match kind {
        TransferKind::Copy => (JobKind::Copy, tr!("Copiando {} para “{}”", count, folder)),
        TransferKind::Move => (JobKind::Move, tr!("Movendo {} para “{}”", count, folder)),
        TransferKind::Link => (JobKind::Link, tr!("Criando atalhos de {} em “{}”", count, folder)),
    };
    run_job(parent, title, job_kind, items, true, Box::new(on_done));
}

fn count_text(n: usize) -> String {
    trn!("{} item", "{} itens", n)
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
        let dst = util::unique_child(&dir, &tr!("{} cópia{}", stem, ext), |n| {
            tr!("{} cópia {}{}", stem, n, ext)
        });
        items.push(Item { src, dst });
    }
    if items.is_empty() {
        return;
    }
    let title = tr!("Duplicando {}", count_text(items.len()));
    run_job(parent, title, JobKind::Copy, items, true, Box::new(on_done));
}

/// Manda para a Lixeira (nunca apaga direto).
pub fn trash(parent: Option<gtk::Window>, files: Vec<gio::File>, on_done: impl FnOnce(Vec<gio::File>) + 'static) {
    if files.is_empty() {
        return;
    }
    let title = tr!("Movendo {} para a Lixeira", count_text(files.len()));
    let items = files
        .into_iter()
        .map(|f| Item { dst: f.clone(), src: f })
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
    let count = count_text(pairs.len());
    let title = match kind {
        JobKind::Copy => tr!("Copiando {}", count),
        JobKind::Move => tr!("Movendo {}", count),
        JobKind::Link => tr!("Criando atalhos de {}", count),
        JobKind::Trash => tr!("Movendo para a Lixeira {}", count),
        JobKind::Restore => tr!("Colocando de volta {}", count),
        JobKind::EmptyTrash => tr!("Esvaziando a Lixeira {}", count),
        JobKind::Delete => tr!("Excluindo permanentemente {}", count),
    };
    let items = pairs.into_iter().map(|(src, dst)| Item { src, dst }).collect();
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
        tr!("Apagar permanentemente todos os itens da Lixeira?"),
    );
    dialog.set_secondary_text(Some(tr!("Esta ação não pode ser desfeita.")));
    dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    if let Some(button) = dialog.add_button(tr!("Esvaziar Lixeira"), gtk::ResponseType::Accept).downcast_ref::<gtk::Button>() {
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
        tr!("Excluir “{}” permanentemente?", util::file_name(one))
    } else {
        tr!("Excluir {} itens permanentemente?", files.len())
    };
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        &primary,
    );
    dialog.set_secondary_text(Some(tr!(
        "Os itens não vão para a Lixeira: serão apagados de vez.\nEsta ação não pode ser desfeita."
    )));
    dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    if let Some(button) = dialog.add_button(tr!("Excluir"), gtk::ResponseType::Accept).downcast_ref::<gtk::Button>() {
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
        let title = tr!("Excluindo {} permanentemente", count_text(files.len()));
        let items = files
            .into_iter()
            .map(|f| Item { dst: f.clone(), src: f })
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
    let folder = util::unique_child(&dir, tr!("Nova pasta com itens"), |n| tr!("Nova pasta com itens {}", n));
    glib::MainContext::default().spawn_local(async move {
        if let Err(err) = folder.make_directory_future(glib::Priority::DEFAULT).await {
            util::show_error(parent.as_ref(), tr!("Não foi possível criar a pasta"), err.message());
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
// Execução em segundo plano (pela fila de operações, em jobs.rs)
// ----------------------------------------------------------------------

fn run_job(parent: Option<gtk::Window>, title: String, kind: JobKind, items: Vec<Item>, record: bool, on_done: Done) {
    // A thread recebe só tipos que podem cruzar threads (gio::File é seguro).
    let work: Vec<(gio::File, gio::File)> = items.into_iter().map(|i| (i.src, i.dst)).collect();
    // Pergunta o que fazer quando o destino já existe (atalhos não mesclam).
    let mut resolver = Resolver::new(parent.as_ref(), kind != JobKind::Link);
    // Copiar e mover para outro disco esperam a vez na fila; o resto
    // (Lixeira, atalhos, mover no mesmo disco) começa na hora.
    let queued = match kind {
        JobKind::Copy => true,
        JobKind::Move => !work.iter().all(|(src, dst)| same_disk(src, dst)),
        _ => false,
    };
    let log_kind = match kind {
        JobKind::Copy => oplog::Kind::Copy,
        JobKind::Move => oplog::Kind::Move,
        JobKind::Link => oplog::Kind::Link,
        JobKind::Trash => oplog::Kind::Trash,
        JobKind::Restore => oplog::Kind::Restore,
        JobKind::EmptyTrash => oplog::Kind::EmptyTrash,
        JobKind::Delete => oplog::Kind::Delete,
    };
    let p2 = parent.clone();
    jobs::submit(
        parent,
        title,
        queued,
        log_kind,
        move |p, c| worker(kind, work, &mut resolver, p, c),
        move |progress| {
            let errors = std::mem::take(&mut *progress.errors.lock().unwrap());
            show_errors(p2.as_ref(), &errors);
            let denied = std::mem::take(&mut *progress.denied.lock().unwrap());
            if !denied.is_empty() {
                let reason = if kind == JobKind::Trash { admin::Reason::TrashDenied } else { admin::Reason::Same };
                admin::offer(p2.clone(), log_kind, reason, denied);
            }
            let pairs = std::mem::take(&mut *progress.results.lock().unwrap());
            // Pastas mescladas ficam fora do Desfazer: desfazer mandaria
            // para a Lixeira (ou moveria de volta) também o que já estava lá.
            let merged = std::mem::take(&mut *progress.merged.lock().unwrap());
            let undoable: Vec<(gio::File, gio::File)> =
                pairs.iter().filter(|(_, d)| !merged.iter().any(|m| m.equal(d))).cloned().collect();
            if record && !undoable.is_empty() {
                let op = match kind {
                    JobKind::Copy => Some(Op::Copy(undoable)),
                    JobKind::Move => Some(Op::Move(undoable)),
                    JobKind::Link => Some(Op::Link(undoable)),
                    JobKind::Trash => Some(Op::Trash(pairs.iter().map(|(s, _)| s.clone()).collect())),
                    JobKind::Restore | JobKind::EmptyTrash | JobKind::Delete => None,
                };
                if let Some(op) = op {
                    undo::record(op);
                }
            }
            on_done(pairs.into_iter().map(|(_, d)| d).collect());
        },
    );
}

fn show_errors(parent: Option<&gtk::Window>, errors: &[String]) {
    if errors.is_empty() {
        return;
    }
    let mut text = errors.iter().take(8).cloned().collect::<Vec<_>>().join("\n");
    if errors.len() > 8 {
        text.push_str(&tr!("\n… e mais {} erro(s).", errors.len() - 8));
    }
    util::show_error(parent, tr!("Houve problemas na operação"), &text);
}

/// Caminho local "de verdade" (nem servidor, nem pasta de rede montada
/// pelo gvfs em /run/user/…/gvfs).
fn local_path(file: &gio::File) -> Option<PathBuf> {
    if file.uri_scheme().as_deref() != Some("file") {
        return None;
    }
    let path = file.path()?;
    if path.to_string_lossy().contains("/gvfs/") {
        return None;
    }
    Some(path)
}

/// A pasta `dest_dir` é a própria `src` ou fica dentro dela? Além de
/// comparar os caminhos, confere pelo disco: `dest_dir` pode chegar a
/// `src` por um atalho (`~/atalho` → `~/Fotos/2024`) ou por uma montagem
/// "bind" da mesma pasta em outro lugar. Pôr uma pasta dentro dela mesma
/// faria a cópia copiar a si mesma sem fim.
///
/// Sobe pelos pais reais de `dest_dir` comparando a identidade de cada um
/// (dispositivo + inode) com a de `src`. Se `src` for um atalho, nunca há
/// risco: copiamos o atalho, não o que ele aponta.
fn inside_source(src: &gio::File, dest_dir: &gio::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    if dest_dir.equal(src) || dest_dir.has_prefix(src) {
        return true;
    }
    let (Some(s), Some(d)) = (local_path(src), local_path(dest_dir)) else {
        return false;
    };
    let Ok(meta) = std::fs::symlink_metadata(&s) else { return false };
    if !meta.is_dir() {
        return false;
    }
    let source = (meta.dev(), meta.ino());
    // O destino ainda não existe (ou sumiu): não há pasta real para comparar.
    let Ok(mut current) = std::fs::canonicalize(&d) else { return false };
    loop {
        if let Ok(m) = std::fs::metadata(&current) {
            if (m.dev(), m.ino()) == source {
                return true;
            }
        }
        if !current.pop() {
            return false;
        }
    }
}

/// A origem e a pasta de destino estão no mesmo disco (mover é instantâneo)?
fn same_disk(src: &gio::File, dst: &gio::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Some(s), Some(d)) = (local_path(src), dst.parent().and_then(|p| local_path(&p))) else {
        return false;
    };
    match (std::fs::symlink_metadata(s), std::fs::metadata(d)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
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
    /// Soma o que foi feito. É também aqui que a tarefa para enquanto
    /// estiver pausada e respeita o limite de velocidade.
    pub fn add_done(&self, bytes: u64) {
        self.p.done.fetch_add(bytes, Ordering::Relaxed);
        self.p.checkpoint(self.c);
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
        Self::for_test_with(&Progress::default(), &gio::Cancellable::new(), f)
    }
    /// Para os testes: com andamento e cancelamento dados por quem testa
    /// (para pausar e cancelar no meio).
    #[cfg(test)]
    pub fn for_test_with<R>(p: &Progress, c: &gio::Cancellable, f: impl FnOnce(&TaskProgress) -> R) -> R {
        f(&TaskProgress { p, c })
    }

    /// Registra um problema sem parar a tarefa (mostrado no fim).
    pub fn report_error(&self, message: String) {
        self.p.errors.lock().unwrap().push(message);
    }
}

/// Roda `work` numa thread, pela fila de operações. `work` devolve os
/// caminhos criados (ou uma mensagem de erro). Com `undo_label`, o
/// resultado entra no Desfazer (que o manda para a Lixeira).
pub fn run_task(
    parent: Option<gtk::Window>,
    title: String,
    undo_label: Option<&'static str>,
    kind: oplog::Kind,
    work: impl FnOnce(&TaskProgress) -> Result<Vec<PathBuf>, String> + Send + 'static,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let p2 = parent.clone();
    jobs::submit(
        parent,
        title,
        true,
        kind,
        move |progress, c| {
            let t = TaskProgress { p: progress, c };
            match work(&t) {
                Ok(paths) => {
                    let mut results = progress.results.lock().unwrap();
                    for path in paths {
                        let f = gio::File::for_path(path);
                        results.push((f.clone(), f));
                    }
                }
                Err(message) if !c.is_cancelled() => progress.errors.lock().unwrap().push(message),
                Err(_) => {} // cancelado: sem mensagem
            }
        },
        move |progress| {
            let errors = std::mem::take(&mut *progress.errors.lock().unwrap());
            if !errors.is_empty() {
                util::show_error(p2.as_ref(), tr!("A operação não foi concluída"), &errors.join("\n"));
            }
            let files: Vec<gio::File> =
                std::mem::take(&mut *progress.results.lock().unwrap()).into_iter().map(|(f, _)| f).collect();
            if let (Some(label), false) = (undo_label, files.is_empty()) {
                undo::record(Op::Created { label, files: files.clone() });
            }
            on_done(files);
        },
    );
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

fn worker(
    kind: JobKind,
    items: Vec<(gio::File, gio::File)>,
    r: &mut Resolver,
    p: &Progress,
    c: &gio::Cancellable,
) {
    if matches!(kind, JobKind::Copy | JobKind::Move) {
        let total: u64 = items.iter().map(|(src, _)| total_size(src, c)).sum();
        p.total.store(total, Ordering::Relaxed);
    }
    // Para a trava dos itens protegidos (raiz, pastas do sistema, pasta
    // pessoal, discos montados): lidos uma vez por operação.
    let mounts = crate::location::current_mounts();

    for (src, dst) in items {
        p.checkpoint(c); // pausa entre um item e outro (vale para todas)
        if c.is_cancelled() {
            break;
        }
        let name = util::file_name(&src);
        *p.current.lock().unwrap() = name.clone();

        // Segunda trava (a primeira é em `transfer`): também para Desfazer,
        // Refazer e "Nova pasta com itens", que não passam por lá.
        if matches!(kind, JobKind::Copy | JobKind::Move)
            && dst.parent().map(|d| inside_source(&src, &d)).unwrap_or(false)
        {
            p.errors.lock().unwrap().push(tr!("Não é possível pôr “{}” dentro dela mesma.", name));
            skipped(&src, c, p);
            continue;
        }

        // Trava final: um item protegido nunca é movido, mandado para a
        // Lixeira nem apagado, venha o pedido de onde vier (menu, atalho,
        // arrastar, desfazer...). Itens da Lixeira não têm caminho local.
        if matches!(kind, JobKind::Move | JobKind::Trash | JobKind::Delete)
            && crate::location::is_protected_file(&src, &mounts)
        {
            p.errors.lock().unwrap().push(protected_message(&name));
            skipped(&src, c, p);
            continue;
        }

        // Copiar, mover e atalho: o destino já tem esse nome?
        let mut dst = dst;
        let mut action = Action::Fresh;
        if matches!(kind, JobKind::Copy | JobKind::Move | JobKind::Link) {
            match r.resolve(&src, &dst, c, p) {
                Resolution::Go(target, a) => {
                    dst = target;
                    action = a;
                }
                Resolution::Skip => {
                    skipped(&src, c, p);
                    continue;
                }
                Resolution::Cancel => {
                    c.cancel();
                    break;
                }
            }
            *p.current.lock().unwrap() = name.clone();
            // Substituir um item protegido levaria ele embora (vai para a
            // Lixeira ou é sobrescrito): não substitui.
            if matches!(action, Action::Overwrite | Action::TrashFirst)
                && crate::location::is_protected_file(&dst, &mounts)
            {
                p.errors.lock().unwrap().push(protected_message(&util::file_name(&dst)));
                skipped(&src, c, p);
                continue;
            }
        }

        let result = match kind {
            JobKind::Copy => copy_item(&src, &dst, action, r, c, p),
            JobKind::Move => move_item(&src, &dst, action, r, c, p),
            JobKind::Link => link_item(&src, &dst, action, c),
            JobKind::Trash => src.trash(Some(c)),
            JobKind::Restore => crate::trash::restore(&src, c),
            JobKind::EmptyTrash => crate::trash::empty(c),
            // Itens da Lixeira (trash:///): o gvfs apaga o item inteiro de
            // uma vez e não deixa mexer no que está dentro dele.
            JobKind::Delete if crate::trash::is_trash(&src) => src.delete(Some(c)),
            JobKind::Delete => remove_recursive(&src, c),
        };
        match result {
            Ok(()) => {
                if action == Action::Merge {
                    p.merged.lock().unwrap().push(dst.clone());
                }
                p.results.lock().unwrap().push((src, dst))
            }
            Err(err) if err.matches(gio::IOErrorEnum::Cancelled) => break,
            // Sem permissão: no fim, oferece fazer como administrador.
            Err(err) if admin::is_denied(&err) && admin_op(kind, action, &src, &dst).is_some() => {
                p.denied.lock().unwrap().extend(admin_op(kind, action, &src, &dst));
            }
            Err(err) => {
                let msg = if kind == JobKind::Trash && err.matches(gio::IOErrorEnum::NotSupported) {
                    tr!("“{}”: este local não tem Lixeira. O item NÃO foi apagado.", name)
                } else {
                    tr!("“{}”: {}", name, err.message())
                };
                p.errors.lock().unwrap().push(msg);
            }
        }
    }
}

/// Recusa de uma operação sobre um item protegido.
fn protected_message(name: &str) -> String {
    tr!(
        "“{}”: por segurança, a raiz do sistema, as pastas principais do sistema, a pasta pessoal \
         e discos montados não são movidos, substituídos nem excluídos.",
        name
    )
}

/// O mesmo item, para refazer como administrador (só pastas locais).
fn admin_op(kind: JobKind, action: Action, src: &gio::File, dst: &gio::File) -> Option<AdminOp> {
    let a = if kind == JobKind::Link { src.path()? } else { local_path(src)? };
    let b = local_path(dst)?;
    let op = match (kind, action) {
        (JobKind::Copy, Action::Fresh) => "cp",
        (JobKind::Copy, Action::Overwrite) => "cpf",
        (JobKind::Move, Action::Fresh) => "mv",
        (JobKind::Move, Action::Overwrite) => "mvf",
        (JobKind::Link, Action::Fresh) => "ln",
        (JobKind::Link, Action::Overwrite) => "lnf",
        (JobKind::Delete, _) if !crate::trash::is_trash(src) => "rm",
        (JobKind::Trash, _) => "rm",
        // Mesclar e "substituir mandando para a Lixeira" não são refeitos
        // como administrador: ficam como erro.
        _ => return None,
    };
    Some(AdminOp::new(op, a, b))
}

/// Um item pulado: conta como feito, para a barra chegar ao fim.
fn skipped(src: &gio::File, c: &gio::Cancellable, p: &Progress) {
    p.done.fetch_add(total_size(src, c), Ordering::Relaxed);
}

fn cancelled() -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::Cancelled, tr!("Cancelado"))
}

/// "Substituir" pasta (ou tipos diferentes): o existente vai para a
/// Lixeira antes. Se não der, nada é substituído.
fn trash_existing(dst: &gio::File, c: &gio::Cancellable) -> Result<(), glib::Error> {
    dst.trash(Some(c)).map_err(|e| {
        if e.matches(gio::IOErrorEnum::Cancelled) {
            e
        } else {
            glib::Error::new(
                gio::IOErrorEnum::Failed,
                &tr!(
                    "o item existente não pôde ir para a Lixeira ({}), então não foi substituído",
                    e.message()
                ),
            )
        }
    })
}

/// Trava final: nunca substituir nem mesclar com um item existente que é a
/// própria origem ou uma pasta que a contém (substituir levaria a origem
/// junto). Vale para qualquer caminho até aqui: janela, "fazer o mesmo",
/// desfazer/refazer, arrastar e soltar.
fn guard_source(src: &gio::File, dst: &gio::File, action: Action) -> Result<(), glib::Error> {
    if action != Action::Fresh && crate::conflict::contains_source(src, dst) {
        return Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            tr!("o item existente contém o que está sendo copiado ou movido; por segurança, nada foi substituído"),
        ));
    }
    Ok(())
}

/// Resolve um conflito dentro de uma pasta sendo mesclada e devolve o
/// destino e a ação, ou `None` para pular (já contado como feito).
fn resolve_child(
    src: &gio::File,
    dst: &gio::File,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<Option<(gio::File, Action)>, glib::Error> {
    match r.resolve(src, dst, c, p) {
        Resolution::Go(target, action) => Ok(Some((target, action))),
        Resolution::Skip => {
            skipped(src, c, p);
            Ok(None)
        }
        Resolution::Cancel => {
            c.cancel();
            Err(cancelled())
        }
    }
}

fn copy_item(
    src: &gio::File,
    dst: &gio::File,
    action: Action,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    guard_source(src, dst, action)?;
    if action == Action::TrashFirst {
        trash_existing(dst, c)?;
    }
    let info = src.query_info(
        "standard::type,standard::size",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    )?;
    if info.file_type() == gio::FileType::Directory {
        if action == Action::Merge {
            // Mesclando: cada item pode já existir lá dentro. A pasta
            // existente é do usuário: o que já foi copiado fica nela.
            let en = src.enumerate_children(
                "standard::name",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                Some(c),
            )?;
            while let Some(child) = en.next_file(Some(c))? {
                let name = child.name();
                let (csrc, cdst) = (src.child(&name), dst.child(&name));
                if let Some((target, a)) = resolve_child(&csrc, &cdst, r, c, p)? {
                    copy_item(&csrc, &target, a, r, c, p)?;
                }
            }
            return Ok(());
        }
        return copy_new_folder(src, dst, r, c, p);
    }

    let overwrite = action == Action::Overwrite;
    // Arquivo comum entre pastas locais: cópia própria, em pedaços, que
    // mostra o andamento, pausa e respeita o limite no meio do arquivo.
    if info.file_type() == gio::FileType::Regular {
        if let (Some(s), Some(d)) = (local_path(src), local_path(dst)) {
            return copy_local_file(src, dst, &s, &d, overwrite, c, p);
        }
    }

    // Servidores, atalhos e arquivos especiais: o GIO copia.
    let base = p.done.load(Ordering::Relaxed);
    let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
    if overwrite {
        flags |= gio::FileCopyFlags::OVERWRITE;
    }
    let mut on_progress = |current: i64, _total: i64| {
        p.done.store(base + current.max(0) as u64, Ordering::Relaxed);
        p.checkpoint(c);
    };
    src.copy(dst, flags, Some(c), Some(&mut on_progress))?;
    p.done.store(base + info.size().max(0) as u64, Ordering::Relaxed);
    Ok(())
}

/// Copia uma pasta para um lugar onde ainda não existe nada. Monta tudo numa
/// pasta provisória oculta, ao lado do destino, e só dá o nome final quando
/// a cópia está completa: uma cópia cancelada ou com erro nunca aparece
/// como uma pasta normal (e incompleta). Nesse caso a provisória, que é só
/// nossa, é apagada.
fn copy_new_folder(
    src: &gio::File,
    dst: &gio::File,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    let tmp = make_partial_dir(dst, c)?;
    let result = copy_folder_contents(src, &tmp, r, c, p).and_then(|()| {
        if let (Some(t), Some(d)) = (local_path(&tmp), local_path(dst)) {
            util::rename_noreplace(&t, &d).map_err(io_error)
        } else {
            // Sem OVERWRITE: nunca por cima de algo que apareceu no destino.
            tmp.move_(dst, gio::FileCopyFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE, None)
        }
    });
    if result.is_err() {
        remove_partial_tree(&tmp);
    }
    result
}

/// Copia o conteúdo de `src` para dentro da pasta `into` (que já existe e
/// é nova) e, no fim, as permissões, as datas e os atributos da pasta
/// (depois do conteúdo, senão a data de modificação mudaria de novo).
fn copy_folder_contents(
    src: &gio::File,
    into: &gio::File,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    let en = src.enumerate_children(
        "standard::name,standard::type",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    )?;
    while let Some(child) = en.next_file(Some(c))? {
        let name = child.name();
        let (csrc, cdst) = (src.child(&name), into.child(&name));
        if child.file_type() == gio::FileType::Directory {
            // Já está dentro da provisória: não precisa de outra.
            cdst.make_directory(Some(c))?;
            copy_folder_contents(&csrc, &cdst, r, c, p)?;
        } else {
            copy_item(&csrc, &cdst, Action::Fresh, r, c, p)?;
        }
    }
    // Falhar aqui (ex.: um pendrive FAT sem permissões) não desfaz a cópia.
    let _ = src.copy_attributes(
        into,
        gio::FileCopyFlags::ALL_METADATA | gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    );
    Ok(())
}

/// Cria a pasta provisória ".nome.colunas-PID.parcial" (ou "-2"...) ao lado
/// de `dst`. `make_directory` falha se o nome existir: a pasta é sempre nossa.
fn make_partial_dir(dst: &gio::File, c: &gio::Cancellable) -> Result<gio::File, glib::Error> {
    let parent = dst.parent().ok_or_else(|| glib::Error::new(gio::IOErrorEnum::InvalidFilename, tr!("Destino inválido")))?;
    let stem = format!(".{}.colunas-{}", util::file_name(dst), std::process::id());
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}.parcial") } else { format!("{stem}-{n}.parcial") };
        let tmp = parent.child(name);
        match tmp.make_directory(Some(c)) {
            Ok(()) => return Ok(tmp),
            Err(e) if e.matches(gio::IOErrorEnum::Exists) && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Apaga uma pasta provisória nossa depois de uma cópia que não terminou.
/// Não usa o cancelamento da operação (roda justamente depois dele).
/// Subpastas já copiadas podem ser somente leitura (copiamos as
/// permissões): antes de apagar, o dono volta a poder escrever nelas.
fn remove_partial_tree(tmp: &gio::File) {
    let Some(path) = local_path(tmp) else {
        let _ = remove_recursive(tmp, &gio::Cancellable::new());
        return;
    };
    util::remove_own_tree(&path);
}

/// Tamanho de cada pedaço da cópia local. Grande o bastante para não
/// perder velocidade (o Linux copia cada pedaço direto entre os discos),
/// pequeno o bastante para a barra, a pausa e o limite responderem.
const COPY_CHUNK: u64 = 4 * 1024 * 1024;

/// Copia um arquivo local. Escreve primeiro num arquivo provisório oculto
/// na pasta de destino e só dá o nome final quando a cópia está completa:
/// cancelar ou dar erro nunca deixa um arquivo pela metade. Depois copia
/// as permissões, as datas e os atributos (inclusive “de onde veio”).
///
/// - O provisório é sempre um arquivo novo (nunca abre um que já exista,
///   nem segue um atalho deixado com esse nome) e só o dono pode lê-lo
///   enquanto a cópia não termina.
/// - Ao dar o nome final, nunca troca um item que tenha aparecido no
///   destino durante a cópia (só "Substituir" troca o existente).
/// - Ao substituir, a cópia é gravada no disco antes da troca: uma queda
///   de energia deixa o arquivo antigo ou o novo, nunca um vazio.
fn copy_local_file(
    src: &gio::File,
    dst: &gio::File,
    s: &Path,
    d: &Path,
    replace: bool,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    use std::io::Read;

    if !replace && std::fs::symlink_metadata(d).is_ok() {
        return Err(glib::Error::new(gio::IOErrorEnum::Exists, tr!("Já existe um item com esse nome")));
    }
    let (Some(dir), Some(name)) = (d.parent(), d.file_name()) else {
        return Err(glib::Error::new(gio::IOErrorEnum::InvalidFilename, tr!("Destino inválido")));
    };
    let (tmp, mut to) = create_partial(dir, &name.to_string_lossy()).map_err(io_error)?;

    let base = p.done.load(Ordering::Relaxed);
    let copied = (|| -> std::io::Result<bool> {
        let mut from = std::fs::File::open(s)?;
        let mut copied = 0u64;
        loop {
            p.checkpoint(c);
            if c.is_cancelled() {
                return Ok(false);
            }
            let n = std::io::copy(&mut (&mut from).take(COPY_CHUNK), &mut to)?;
            if n == 0 {
                break;
            }
            copied += n;
            p.done.store(base + copied, Ordering::Relaxed);
        }
        to.set_permissions(from.metadata()?.permissions())?;
        if replace {
            to.sync_all()?;
        }
        Ok(true)
    })();
    drop(to);

    let result = match copied {
        Ok(true) if replace => std::fs::rename(&tmp, d).map_err(io_error),
        Ok(true) => util::rename_noreplace(&tmp, d).map_err(io_error),
        Ok(false) => Err(glib::Error::new(gio::IOErrorEnum::Cancelled, tr!("Cancelado"))),
        Err(e) => Err(io_error(e)),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        p.done.store(base, Ordering::Relaxed);
        return result;
    }
    // Datas, dono e atributos estendidos. Falhar aqui (ex.: mudar o dono
    // sem ser administrador) não desfaz a cópia, como no próprio GIO.
    let _ = src.copy_attributes(
        dst,
        gio::FileCopyFlags::ALL_METADATA | gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    );
    Ok(())
}

/// Cria o arquivo provisório de uma cópia: ".nome.colunas-PID.parcial" (ou
/// "-2", "-3"... se esse já existir). Sempre um arquivo novo (`create_new`:
/// não abre um existente nem segue atalho) e só o dono lê (0600).
fn create_partial(dir: &Path, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    use std::os::unix::fs::OpenOptionsExt;
    let stem = format!(".{name}.colunas-{}", std::process::id());
    let mut n = 1;
    loop {
        let tmp = if n == 1 { dir.join(format!("{stem}.parcial")) } else { dir.join(format!("{stem}-{n}.parcial")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Erro do sistema → erro do GIO, com a mensagem no idioma escolhido.
pub(crate) fn io_error(e: std::io::Error) -> glib::Error {
    use gio::IOErrorEnum as E;
    let (code, msg) = match e.raw_os_error() {
        Some(28) | Some(122) => (E::NoSpace, tr!("Não há espaço suficiente no destino").to_string()),
        Some(1) | Some(13) => (E::PermissionDenied, tr!("Permissão negada").to_string()),
        Some(30) => (E::ReadOnly, tr!("O destino é somente leitura").to_string()),
        Some(17) => (E::Exists, tr!("Já existe um item com esse nome").to_string()),
        Some(2) => (E::NotFound, tr!("Arquivo não encontrado").to_string()),
        Some(21) => (E::IsDirectory, tr!("Já existe uma pasta com esse nome").to_string()),
        Some(20) => (E::NotDirectory, tr!("O destino não é uma pasta").to_string()),
        Some(36) => (E::FilenameTooLong, tr!("O nome é longo demais para o destino").to_string()),
        Some(5) => (E::Failed, tr!("Erro de leitura ou gravação no disco").to_string()),
        Some(27) => (E::Failed, tr!("O arquivo passou do tamanho máximo permitido pelo sistema").to_string()),
        _ => (E::Failed, e.to_string()),
    };
    glib::Error::new(code, &msg)
}

fn move_item(
    src: &gio::File,
    dst: &gio::File,
    action: Action,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    guard_source(src, dst, action)?;
    match action {
        Action::TrashFirst => {
            trash_existing(dst, c)?;
            return move_item(src, dst, Action::Fresh, r, c, p);
        }
        Action::Merge => {
            // Move item por item para dentro da pasta existente; os pulados
            // ficam na origem, que só é apagada se tiver ficado vazia.
            let en = src.enumerate_children(
                "standard::name",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                Some(c),
            )?;
            let mut names = Vec::new();
            while let Some(child) = en.next_file(Some(c))? {
                names.push(child.name());
            }
            for name in names {
                let (csrc, cdst) = (src.child(&name), dst.child(&name));
                if let Some((target, a)) = resolve_child(&csrc, &cdst, r, c, p)? {
                    move_item(&csrc, &target, a, r, c, p)?;
                }
            }
            return match src.delete(Some(c)) {
                Err(e) if e.matches(gio::IOErrorEnum::NotEmpty) => Ok(()),
                other => other,
            };
        }
        Action::Fresh | Action::Overwrite => {}
    }

    let replace = action == Action::Overwrite;
    let size = total_size(src, c);
    let base = p.done.load(Ordering::Relaxed);
    if let (Some(s), Some(d)) = (local_path(src), local_path(dst)) {
        // Local: renomear é instantâneo no mesmo disco. Para outro
        // disco, copia em pedaços (com pausa e limite) e depois apaga.
        if !replace && std::fs::symlink_metadata(&d).is_ok() {
            return Err(glib::Error::new(gio::IOErrorEnum::Exists, tr!("Já existe um item com esse nome")));
        }
        let renamed = if replace { std::fs::rename(&s, &d) } else { util::rename_noreplace(&s, &d) };
        match renamed {
            Ok(()) => {
                p.done.store(base + size, Ordering::Relaxed);
                return Ok(());
            }
            Err(e) if e.raw_os_error() == Some(18) => {} // EXDEV: outro disco
            Err(e) => return Err(io_error(e)),
        }
    } else {
        let mut flags = gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA;
        if replace {
            flags |= gio::FileCopyFlags::OVERWRITE;
        }
        let mut on_progress = |current: i64, _total: i64| {
            p.done.store(base + current.max(0) as u64, Ordering::Relaxed);
            p.checkpoint(c);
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
    move_across(src, dst, action, r, c, p)
}

/// Atributos que mudam quando o conteúdo de um arquivo muda.
const CHANGE_ATTRS: &str = "standard::type,standard::size,time::modified,time::modified-usec,time::changed,time::changed-usec";

/// O item mudou entre as duas consultas (tamanho ou datas)?
fn changed_between(before: &gio::FileInfo, after: &gio::FileInfo) -> bool {
    before.size() != after.size()
        || ["time::modified", "time::modified-usec", "time::changed", "time::changed-usec"]
            .iter()
            .any(|a| before.attribute_as_string(a) != after.attribute_as_string(a))
}

fn failed(message: String) -> glib::Error {
    glib::Error::new(gio::IOErrorEnum::Failed, &message)
}

/// Mover para outro disco (ou servidor), item por item: cada arquivo é
/// copiado, conferido (a origem não pode ter mudado durante a cópia) e só
/// então apagado da origem. Uma pasta só é removida se tiver ficado vazia.
/// Assim, nada que apareça ou mude na origem durante a operação é apagado
/// sem ter sido copiado: fica lá, e a operação avisa.
///
/// As origens não são apagadas logo depois de cada cópia: esperam em lotes
/// (`PendingDeletes`) até a cópia estar gravada no disco de destino. Sem
/// isso, uma queda de energia (ou um pendrive arrancado) logo depois do
/// "mover" perderia a origem e a cópia, que ainda estava só na memória.
fn move_across(
    src: &gio::File,
    dst: &gio::File,
    action: Action,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
) -> Result<(), glib::Error> {
    let mut pending = PendingDeletes::default();
    let result = move_across_inner(src, dst, action, r, c, p, &mut pending);
    // Mesmo cancelado ou com erro: o que já foi copiado por inteiro sai da
    // origem (senão ficaria nos dois lugares).
    let flushed = pending.flush();
    result.and(flushed)
}

/// Quantos arquivos movidos esperam, no máximo, para ser apagados da origem
/// (um `syncfs` por lote, não um por arquivo: mover milhares de arquivos
/// pequenos para um pendrive continua rápido).
const DELETE_BATCH: usize = 256;

/// Origens já copiadas e conferidas, esperando a cópia ir para o disco.
#[derive(Default)]
struct PendingDeletes {
    /// Cada origem e como ela estava antes da cópia.
    items: Vec<(gio::File, gio::FileInfo)>,
    /// Uma pasta local no disco de destino (`None`: destino num servidor).
    dst_dir: Option<PathBuf>,
}

impl PendingDeletes {
    fn push(&mut self, src: &gio::File, before: gio::FileInfo, dst: &gio::File) -> Result<(), glib::Error> {
        if self.dst_dir.is_none() {
            self.dst_dir = local_path(dst).and_then(|d| d.parent().map(Path::to_path_buf));
        }
        self.items.push((src.clone(), before));
        if self.items.len() >= DELETE_BATCH {
            self.flush()?;
        }
        Ok(())
    }

    /// Grava o destino no disco e apaga as origens que não mudaram. Não usa
    /// o cancelamento da operação: roda também depois de ela ser cancelada.
    fn flush(&mut self) -> Result<(), glib::Error> {
        if self.items.is_empty() {
            return Ok(());
        }
        if let Some(dir) = &self.dst_dir {
            // Sem a confirmação de que a cópia está no disco, nada é apagado.
            if let Err(e) = util::sync_filesystem(dir) {
                self.items.clear();
                return Err(failed(tr!(
                    "não foi possível confirmar a gravação no destino ({}); os originais foram mantidos",
                    io_error(e).message()
                )));
            }
        }
        let mut problems = Vec::new();
        for (src, before) in self.items.drain(..) {
            let name = util::file_name(&src);
            let after = src.query_info(CHANGE_ATTRS, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE);
            match after {
                Ok(after) if changed_between(&before, &after) => problems.push(tr!(
                    "“{}” foi modificado durante a cópia; o original foi mantido na origem e a cópia no destino pode estar desatualizada",
                    name
                )),
                Ok(_) => {
                    if let Err(e) = src.delete(gio::Cancellable::NONE) {
                        problems.push(tr!("“{}”: {}", name, e.message()));
                    }
                }
                Err(e) => problems.push(tr!("“{}”: {}", name, e.message())),
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(failed(problems.join("\n")))
        }
    }
}

fn move_across_inner(
    src: &gio::File,
    dst: &gio::File,
    action: Action,
    r: &mut Resolver,
    c: &gio::Cancellable,
    p: &Progress,
    pending: &mut PendingDeletes,
) -> Result<(), glib::Error> {
    let before = src.query_info(CHANGE_ATTRS, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c))?;
    if before.file_type() == gio::FileType::Directory {
        dst.make_directory(Some(c))?;
        // A lista é lida antes de mover: o que chegar depois fica na origem.
        let en = src.enumerate_children("standard::name", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c))?;
        let mut names = Vec::new();
        while let Some(child) = en.next_file(Some(c))? {
            names.push(child.name());
        }
        drop(en);
        for name in names {
            move_across_inner(&src.child(&name), &dst.child(&name), Action::Fresh, r, c, p, pending)?;
        }
        // O conteúdo desta pasta sai da origem antes de ela ser removida.
        pending.flush()?;
        // Permissões e datas da pasta (depois do conteúdo, senão a data
        // de modificação mudaria de novo).
        let _ = src.copy_attributes(
            dst,
            gio::FileCopyFlags::ALL_METADATA | gio::FileCopyFlags::NOFOLLOW_SYMLINKS,
            Some(c),
        );
        return src.delete(Some(c)).map_err(|e| {
            if e.matches(gio::IOErrorEnum::NotEmpty) {
                failed(tr!(
                    "“{}”: a pasta recebeu itens novos durante a operação; eles continuam na origem",
                    util::file_name(src)
                ))
            } else {
                e
            }
        });
    }

    copy_item(src, dst, action, r, c, p)?;
    pending.push(src, before, dst)
}

/// Usado para o "Excluir permanentemente". Não segue atalhos: apaga o
/// atalho, não o que ele aponta.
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

/// Atalho: "Substituir" manda o item existente para a Lixeira antes.
fn link_item(src: &gio::File, dst: &gio::File, action: Action, c: &gio::Cancellable) -> Result<(), glib::Error> {
    guard_source(src, dst, action)?;
    if matches!(action, Action::Overwrite | Action::TrashFirst) {
        trash_existing(dst, c)?;
    }
    make_link(src, dst)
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

/// Registra no histórico uma operação rápida (renomear, nova pasta), que
/// não passa pela fila.
pub fn log_quick(kind: oplog::Kind, files: &[gio::File]) {
    oplog::record(oplog::Entry::new(kind, files, "", false, Vec::new(), 0, 0));
}

/// Renomeia. `on_done` recebe o arquivo com o novo nome.
pub fn rename(parent: Option<gtk::Window>, file: gio::File, new_name: String, on_done: impl FnOnce(gio::File) + 'static) {
    let new_name = new_name.trim().to_string();
    let old_name = util::file_name(&file);
    if new_name.is_empty() || new_name == old_name {
        return;
    }
    if new_name.contains('/') {
        util::show_error(parent.as_ref(), tr!("Nome inválido"), tr!("O nome não pode conter “/”."));
        return;
    }
    if crate::location::is_protected_file(&file, &crate::location::current_mounts()) {
        util::show_error(parent.as_ref(), &tr!("Não foi possível renomear “{}”", old_name), &protected_message(&old_name));
        return;
    }
    glib::MainContext::default().spawn_local(async move {
        match file.set_display_name_future(&new_name, glib::Priority::DEFAULT).await {
            Ok(renamed) => {
                undo::record(Op::Rename { from: file.clone(), to: renamed.clone() });
                log_quick(oplog::Kind::Rename, std::slice::from_ref(&renamed));
                on_done(renamed)
            }
            Err(err) if admin::is_denied(&err) && local_path(&file).is_some() => {
                let from = local_path(&file).unwrap();
                let to = from.with_file_name(&new_name);
                admin::offer(parent, oplog::Kind::Rename, admin::Reason::Same, vec![AdminOp::new("rename", from, to)]);
            }
            Err(err) => {
                let secondary = if err.matches(gio::IOErrorEnum::Exists) {
                    tr!("Já existe um item chamado “{}” nesta pasta.", new_name)
                } else {
                    err.message().to_string()
                };
                util::show_error(
                    parent.as_ref(),
                    &tr!("Não foi possível renomear “{}”", old_name),
                    &secondary,
                );
            }
        }
    });
}

/// Cria "pasta sem título" (ou "pasta sem título 2"...).
pub fn new_folder(parent: Option<gtk::Window>, dir: gio::File, on_done: impl FnOnce(gio::File) + 'static) {
    let folder = util::unique_child(&dir, tr!("pasta sem título"), |n| tr!("pasta sem título {}", n));
    glib::MainContext::default().spawn_local(async move {
        match folder.make_directory_future(glib::Priority::DEFAULT).await {
            Ok(()) => {
                undo::record(Op::NewFolder(folder.clone()));
                log_quick(oplog::Kind::NewFolder, std::slice::from_ref(&folder));
                on_done(folder)
            }
            Err(err) if admin::is_denied(&err) && local_path(&folder).is_some() => {
                let path = local_path(&folder).unwrap();
                admin::offer(parent, oplog::Kind::NewFolder, admin::Reason::Same, vec![AdminOp::new("mkdir", path.clone(), path)]);
            }
            Err(err) => util::show_error(parent.as_ref(), tr!("Não foi possível criar a pasta"), err.message()),
        }
    });
}

/// Cria um arquivo vazio "arquivo sem título" (ou "arquivo sem título 2"...).
/// Desfazer manda o arquivo para a Lixeira; refazer tira de lá.
pub fn new_file(parent: Option<gtk::Window>, dir: gio::File, on_done: impl FnOnce(gio::File) + 'static) {
    let file = util::unique_child(&dir, tr!("arquivo sem título"), |n| tr!("arquivo sem título {}", n));
    glib::MainContext::default().spawn_local(async move {
        match file.create_future(gio::FileCreateFlags::NONE, glib::Priority::DEFAULT).await {
            Ok(stream) => {
                let _ = stream.close_future(glib::Priority::DEFAULT).await;
                undo::record(Op::Created { label: n_!("Novo arquivo"), files: vec![file.clone()] });
                log_quick(oplog::Kind::NewFile, std::slice::from_ref(&file));
                on_done(file)
            }
            Err(err) if admin::is_denied(&err) && local_path(&file).is_some() => {
                let path = local_path(&file).unwrap();
                admin::offer(parent, oplog::Kind::NewFile, admin::Reason::Same, vec![AdminOp::new("mkfile", path.clone(), path)]);
            }
            Err(err) => util::show_error(parent.as_ref(), tr!("Não foi possível criar o arquivo"), err.message()),
        }
    });
}

/// Copia o caminho completo dos itens (um por linha) como texto.
/// Fora deste computador (SFTP, SMB...), copia o endereço.
pub fn copy_paths(files: &[gio::File]) {
    if files.is_empty() {
        return;
    }
    let text = files
        .iter()
        .map(|f| f.parse_name().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
}

/// Comprime os itens na pasta `dir`. Antes, a janela "Comprimir" pergunta
/// o nome, o formato e quanto comprimir.
pub fn compress(
    parent: Option<gtk::Window>,
    dir: gio::File,
    files: Vec<gio::File>,
    on_done: impl FnOnce(Vec<gio::File>) + 'static,
) {
    let paths: Vec<std::path::PathBuf> = files.iter().filter_map(|f| f.path()).collect();
    let Some(dir) = dir.path().filter(|_| paths.len() == files.len()) else {
        util::show_error(parent.as_ref(), tr!("Não foi possível comprimir"), tr!("Só é possível comprimir arquivos de pastas locais."));
        return;
    };
    if files.is_empty() {
        return;
    }
    // Um item: o nome dele; vários: "Arquivo".
    let name = if files.len() == 1 { util::file_name(&files[0]) } else { trc!("arquivo-comprimido", "Arquivo").to_string() };
    let p2 = parent.clone();
    crate::compress_dialog::show(parent.as_ref(), &dir.clone(), &name, move |choice| {
        run_task(
            p2,
            tr!("Comprimindo {}", count_text(paths.len())),
            Some(n_!("Comprimir")),
            oplog::Kind::Compress,
            move |t| crate::archive::compress(&paths, &dir, &choice.stem, choice.format, choice.level, t).map(|path| vec![path]),
            on_done,
        );
    });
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
            util::show_error(parent.as_ref(), tr!("Não foi possível extrair"), tr!("Só é possível extrair arquivos de pastas locais."));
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
        tr!("Extraindo “{}”", native[0].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
    } else {
        tr!("Extraindo {}", count_text(native.len()))
    };
    run_task(
        parent,
        title,
        Some(n_!("Extrair")),
        oplog::Kind::Extract,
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

/// Extrai só alguns itens de um arquivo comprimido (`items`: caminhos de
/// dentro dele, arrastados do "Ver conteúdo") na pasta `dest`, pela fila.
pub fn extract_items(
    parent: Option<gtk::Window>,
    archive: std::path::PathBuf,
    items: Vec<std::path::PathBuf>,
    dest: std::path::PathBuf,
) {
    let title = match items.as_slice() {
        [one] => tr!("Extraindo “{}”", one.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        _ => tr!("Extraindo {}", count_text(items.len())),
    };
    run_task(
        parent,
        title,
        Some(n_!("Extrair")),
        oplog::Kind::Extract,
        move |t| crate::archive::extract_items(&archive, &items, &dest, t),
        |_| {},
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
            tr!("Formato não suportado"),
            &match crate::install_hint::command(crate::install_hint::Need::Archive) {
                Some(cmd) => tr!(
                    "O Colunas extrai zip, tar, tar.gz, tar.bz2, tar.xz, .gz, .bz2 e .xz.\n\
                     Para outros formatos (7z, rar...), instale o Gerenciador de compactação:\n\
                     {}",
                    cmd
                ),
                None => tr!(
                    "O Colunas extrai zip, tar, tar.gz, tar.bz2, tar.xz, .gz, .bz2 e .xz.\n\
                     Para outros formatos (7z, rar...), instale o Gerenciador de compactação \
                     (file-roller) e o 7-Zip pelo gerenciador de pacotes do sistema."
                )
                .to_string(),
            },
        );
        return;
    };
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_cwd(&dir);
    crate::i18n::prepare_launcher(&launcher);
    let refs: Vec<&std::ffi::OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
    if let Err(err) = launcher.spawn(&refs) {
        util::show_error(parent, tr!("Não foi possível extrair"), err.message());
    }
}

/// Abre o terminal padrão do Cinnamon na pasta.
pub fn open_terminal(parent: Option<gtk::Window>, dir: &gio::File) {
    let Some(path) = dir.path() else {
        util::show_error(parent.as_ref(), tr!("Não foi possível abrir o terminal"), tr!("Esta pasta não é local."));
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
    crate::i18n::prepare_launcher(&launcher);
    for exec in candidates {
        let argv: Vec<std::ffi::OsString> = exec.split_whitespace().map(Into::into).collect();
        let refs: Vec<&std::ffi::OsStr> = argv.iter().map(|a| a.as_os_str()).collect();
        if !refs.is_empty() && launcher.spawn(&refs).is_ok() {
            return;
        }
    }
    util::show_error(parent.as_ref(), tr!("Não foi possível abrir o terminal"), tr!("Nenhum terminal foi encontrado."));
}

/// Abre os arquivos num aplicativo escolhido.
pub fn open_with_app(widget: &impl IsA<gtk::Widget>, app: &gio::AppInfo, files: &[gio::File]) {
    let ctx = widget.as_ref().display().app_launch_context();
    if let Some(ctx) = &ctx {
        crate::i18n::prepare_launch_context(ctx);
    }
    let uris: Vec<String> = files.iter().map(|f| f.uri().to_string()).collect();
    let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
    if let Err(err) = app.launch_uris(&refs, ctx.as_ref()) {
        util::show_error(
            util::parent_window(widget).as_ref(),
            &tr!("Não foi possível abrir com {}", app.display_name()),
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
            util::show_error(parent.as_ref(), tr!("Não foi possível ocultar"), &err.to_string());
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn local_copy_keeps_content_and_metadata() {
        let dir = temp_dir("copia");
        let src = dir.join("origem.bin");
        let data: Vec<u8> = (0..(COPY_CHUNK as usize * 2 + 123)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o640)).unwrap();
        let src_f = gio::File::for_path(&src);
        // Data antiga e "de onde veio" (atributo estendido, se o disco aceitar).
        src_f
            .set_attribute_uint64("time::modified", 1_600_000_000, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .unwrap();
        let has_xattr = src_f
            .set_attribute_string("xattr::xdg.origin.url", "https://exemplo.org/a", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .is_ok();

        let dst = dir.join("destino.bin");
        let p = Progress::default();
        let c = gio::Cancellable::new();
        copy_item(&src_f, &gio::File::for_path(&dst), Action::Fresh, &mut Resolver::new(None, true), &c, &p).unwrap();

        assert_eq!(std::fs::read(&dst).unwrap(), data);
        assert_eq!(p.done.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o640);
        let info = gio::File::for_path(&dst)
            .query_info("time::modified,xattr::xdg.origin.url", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .unwrap();
        assert_eq!(info.attribute_uint64("time::modified"), 1_600_000_000);
        if has_xattr {
            assert_eq!(info.attribute_string("xattr::xdg.origin.url").as_deref(), Some("https://exemplo.org/a"));
        }
        // Nenhum provisório sobrando; copiar de novo sem substituir falha.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let again = copy_item(&src_f, &gio::File::for_path(&dst), Action::Fresh, &mut Resolver::new(None, true), &c, &p);
        assert!(again.unwrap_err().matches(gio::IOErrorEnum::Exists));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelled_copy_leaves_nothing() {
        let dir = temp_dir("cancelar");
        let src = dir.join("grande.bin");
        std::fs::write(&src, vec![7u8; COPY_CHUNK as usize * 3]).unwrap();
        let p = Progress::default();
        let c = gio::Cancellable::new();
        c.cancel();
        let r = copy_item(&gio::File::for_path(&src), &gio::File::for_path(dir.join("c.bin")), Action::Fresh, &mut Resolver::new(None, true), &c, &p);
        assert!(r.unwrap_err().matches(gio::IOErrorEnum::Cancelled));
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("grande.bin")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn move_same_disk_renames_and_respects_existing() {
        let dir = temp_dir("mover");
        std::fs::create_dir(dir.join("pasta")).unwrap();
        std::fs::write(dir.join("pasta/a.txt"), "oi").unwrap();
        std::fs::write(dir.join("ocupado"), "x").unwrap();
        let src = gio::File::for_path(dir.join("pasta"));
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let mut r = Resolver::new(None, true);
        let busy = move_item(&src, &gio::File::for_path(dir.join("ocupado")), Action::Fresh, &mut r, &c, &p);
        assert!(busy.unwrap_err().matches(gio::IOErrorEnum::Exists));
        let dst = gio::File::for_path(dir.join("nova"));
        assert!(same_disk(&src, &dst));
        move_item(&src, &dst, Action::Fresh, &mut r, &c, &p).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("nova/a.txt")).unwrap(), "oi");
        assert!(!dir.join("pasta").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Mover entre discos (o mesmo caminho do código, chamado direto): tudo
    /// chega ao destino, com as permissões da pasta, e a origem some.
    #[test]
    fn move_across_moves_everything() {
        let dir = temp_dir("mover-disco");
        let src = dir.join("Docs");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        std::fs::write(src.join("sub/b.txt"), "b").unwrap();
        std::os::unix::fs::symlink("a.txt", src.join("atalho")).unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o750)).unwrap();
        let dst = dir.join("destino");
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let (s, d) = (gio::File::for_path(&src), gio::File::for_path(&dst));
        move_across(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c, &p).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "b");
        assert_eq!(std::fs::read_link(dst.join("atalho")).unwrap(), PathBuf::from("a.txt"));
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o750);
        assert!(!src.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// O bug: mover entre discos copiava tudo e depois apagava a origem
    /// inteira, levando junto o que chegou ou mudou durante a cópia.
    /// Aqui a operação fica pausada no meio do primeiro arquivo; enquanto
    /// isso, o arquivo é alterado e um arquivo novo aparece na pasta.
    #[test]
    fn move_across_keeps_what_changed_during_the_copy() {
        use std::sync::Arc;
        let dir = temp_dir("mover-disco-mudou");
        let src = dir.join("Docs");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grande.bin"), vec![1u8; COPY_CHUNK as usize * 2]).unwrap();
        let dst = dir.join("destino");

        let p = Arc::new(Progress::default());
        p.paused.store(true, Ordering::Relaxed);
        let c = gio::Cancellable::new();
        let (p2, c2, s2, d2) = (p.clone(), c.clone(), src.clone(), dst.clone());
        let worker = std::thread::spawn(move || {
            let (s, d) = (gio::File::for_path(&s2), gio::File::for_path(&d2));
            move_across(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c2, &p2)
                .map_err(|e| e.message().to_string())
        });
        // Espera a cópia começar (o provisório aparece no destino).
        let started = std::time::Instant::now();
        while !std::fs::read_dir(&dst).map(|mut r| r.next().is_some()).unwrap_or(false) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "a cópia não começou");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Durante a cópia: o arquivo muda e chega um arquivo novo.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::OpenOptions::new().append(true).open(src.join("grande.bin")).unwrap().write_all(b"fim").unwrap();
        std::fs::write(src.join("novo.txt"), "chegou agora").unwrap();
        p.paused.store(false, Ordering::Relaxed);

        let result = worker.join().unwrap();
        assert!(result.unwrap_err().contains("grande.bin"));
        // Nada foi perdido: o original (com a alteração) e o novo continuam lá.
        assert_eq!(std::fs::metadata(src.join("grande.bin")).unwrap().len(), COPY_CHUNK * 2 + 3);
        assert_eq!(std::fs::read_to_string(src.join("novo.txt")).unwrap(), "chegou agora");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Um arquivo novo na pasta (sem mexer nos que estão sendo movidos):
    /// os outros são movidos, o novo e a pasta ficam na origem.
    #[test]
    fn move_across_leaves_new_items_in_the_source_folder() {
        use std::sync::Arc;
        let dir = temp_dir("mover-disco-novo");
        let src = dir.join("Docs");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("grande.bin"), vec![1u8; COPY_CHUNK as usize * 2]).unwrap();
        let dst = dir.join("destino");

        let p = Arc::new(Progress::default());
        p.paused.store(true, Ordering::Relaxed);
        let c = gio::Cancellable::new();
        let (p2, c2, s2, d2) = (p.clone(), c.clone(), src.clone(), dst.clone());
        let worker = std::thread::spawn(move || {
            let (s, d) = (gio::File::for_path(&s2), gio::File::for_path(&d2));
            move_across(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c2, &p2)
                .map_err(|e| e.message().to_string())
        });
        let started = std::time::Instant::now();
        while !std::fs::read_dir(&dst).map(|mut r| r.next().is_some()).unwrap_or(false) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "a cópia não começou");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::write(src.join("novo.txt"), "chegou agora").unwrap();
        p.paused.store(false, Ordering::Relaxed);

        let message = worker.join().unwrap().unwrap_err();
        assert!(message.contains("Docs"), "{message}");
        assert_eq!(std::fs::metadata(dst.join("grande.bin")).unwrap().len(), COPY_CHUNK * 2);
        assert!(!src.join("grande.bin").exists());
        assert_eq!(std::fs::read_to_string(src.join("novo.txt")).unwrap(), "chegou agora");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Renomear sem sobrescrever: se o destino existe, falha e nada muda.
    #[test]
    fn rename_noreplace_never_overwrites() {
        let dir = temp_dir("sem-sobrescrever");
        std::fs::write(dir.join("a"), "a").unwrap();
        std::fs::write(dir.join("b"), "b").unwrap();
        let err = util::rename_noreplace(&dir.join("a"), &dir.join("b")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dir.join("b")).unwrap(), "b");
        // Pasta vazia no destino também conta como ocupado (o rename comum a trocaria).
        std::fs::create_dir(dir.join("vazia")).unwrap();
        std::fs::create_dir(dir.join("outra")).unwrap();
        assert!(util::rename_noreplace(&dir.join("outra"), &dir.join("vazia")).is_err());
        assert!(dir.join("outra").is_dir());
        util::rename_noreplace(&dir.join("a"), &dir.join("c")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("c")).unwrap(), "a");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Alguém deixou, no destino, um atalho com o nome do provisório
    /// apontando para outro arquivo: a cópia não pode escrever nele.
    #[test]
    fn copy_ignores_planted_link_at_partial_name() {
        let dir = temp_dir("provisorio-atalho");
        std::fs::create_dir(dir.join("destino")).unwrap();
        std::fs::write(dir.join("a.txt"), "conteúdo novo").unwrap();
        std::fs::write(dir.join("vitima.txt"), "não pode mudar").unwrap();
        let planted = dir.join(format!("destino/.a.txt.colunas-{}.parcial", std::process::id()));
        std::os::unix::fs::symlink(dir.join("vitima.txt"), &planted).unwrap();

        let p = Progress::default();
        let c = gio::Cancellable::new();
        let (s, d) = (gio::File::for_path(dir.join("a.txt")), gio::File::for_path(dir.join("destino/a.txt")));
        copy_item(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c, &p).unwrap();

        assert_eq!(std::fs::read_to_string(dir.join("vitima.txt")).unwrap(), "não pode mudar");
        assert_eq!(std::fs::read_to_string(dir.join("destino/a.txt")).unwrap(), "conteúdo novo");
        assert!(planted.is_symlink(), "o atalho de outra pessoa não é nosso para apagar");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Durante a cópia, o provisório só pode ser lido pelo dono (o original
    /// é 0644, mas um arquivo privado não pode vazar pelo provisório); no
    /// fim, a cópia tem as permissões do original.
    #[test]
    fn partial_file_is_private_while_copying() {
        use std::sync::Arc;
        let dir = temp_dir("provisorio-0600");
        std::fs::create_dir(dir.join("destino")).unwrap();
        std::fs::write(dir.join("a.bin"), vec![3u8; COPY_CHUNK as usize * 2]).unwrap();
        std::fs::set_permissions(dir.join("a.bin"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let p = Arc::new(Progress::default());
        p.paused.store(true, Ordering::Relaxed);
        let c = gio::Cancellable::new();
        let (p2, c2, d2) = (p.clone(), c.clone(), dir.clone());
        let worker = std::thread::spawn(move || {
            let (s, d) = (gio::File::for_path(d2.join("a.bin")), gio::File::for_path(d2.join("destino/a.bin")));
            copy_item(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c2, &p2).is_ok()
        });
        let started = std::time::Instant::now();
        let partial = loop {
            if let Some(e) = std::fs::read_dir(dir.join("destino")).unwrap().flatten().next() {
                break e.path();
            }
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "a cópia não começou");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let mode = std::fs::metadata(&partial).unwrap().permissions().mode() & 0o777;
        p.paused.store(false, Ordering::Relaxed);
        assert!(worker.join().unwrap());
        assert_eq!(mode, 0o600, "provisório {partial:?}");
        assert_eq!(std::fs::metadata(dir.join("destino/a.bin")).unwrap().permissions().mode() & 0o777, 0o644);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Pastas de teste: Fotos/2024/fundo, Fotos2 (nome parecido, ao lado),
    /// Outra, um atalho para Fotos/2024 e um atalho para Fotos.
    fn recursion_fixture(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        std::fs::create_dir_all(dir.join("Fotos/2024/fundo")).unwrap();
        std::fs::write(dir.join("Fotos/a.txt"), "a").unwrap();
        std::fs::create_dir(dir.join("Fotos2")).unwrap();
        std::fs::create_dir(dir.join("Outra")).unwrap();
        std::os::unix::fs::symlink(dir.join("Fotos/2024"), dir.join("atalho")).unwrap();
        std::os::unix::fs::symlink(dir.join("Fotos"), dir.join("atalho-fotos")).unwrap();
        dir
    }

    #[test]
    fn inside_source_detects_links_and_avoids_false_alarms() {
        let dir = recursion_fixture("dentro-origem");
        let f = |n: &str| gio::File::for_path(dir.join(n));
        let fotos = f("Fotos");
        // Dentro dela mesma: pelo caminho e pelo disco.
        assert!(inside_source(&fotos, &f("Fotos")));
        assert!(inside_source(&fotos, &f("Fotos/2024")));
        assert!(inside_source(&fotos, &f("atalho")), "atalho para dentro da origem");
        assert!(inside_source(&fotos, &f("atalho/fundo")), "dentro de um atalho para dentro da origem");
        assert!(inside_source(&fotos, &f("atalho-fotos")), "atalho para a própria origem");
        // Não pode dar alarme falso.
        assert!(!inside_source(&fotos, &f("Fotos2")), "nome parecido, ao lado");
        assert!(!inside_source(&fotos, &f("Outra")));
        assert!(!inside_source(&fotos, &gio::File::for_path(&dir)), "a pasta onde a origem está");
        assert!(!inside_source(&f("Fotos/2024"), &fotos), "a pasta-mãe da origem");
        assert!(!inside_source(&f("atalho"), &f("Fotos/2024")), "a origem é um atalho: copia-se o atalho");
        assert!(!inside_source(&f("Fotos/a.txt"), &fotos), "a origem é um arquivo");
        assert!(!inside_source(&fotos, &f("Outra/nao-existe")), "destino que não existe");
        // Destino inexistente, mas dentro da origem pelo caminho: continua valendo.
        assert!(inside_source(&fotos, &f("Fotos/nao-existe")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// O bug: copiar "Fotos" para dentro de um atalho que aponta para
    /// "Fotos/2024" copiava a pasta para dentro dela mesma sem fim (até o
    /// caminho ficar longo demais). Agora é recusado e nada é criado.
    #[test]
    fn copy_or_move_into_itself_through_a_link_is_refused() {
        for kind in [JobKind::Copy, JobKind::Move] {
            let dir = recursion_fixture("dentro-atalho");
            let fotos = gio::File::for_path(dir.join("Fotos"));
            let dst = gio::File::for_path(dir.join("atalho/Fotos"));
            let p = Progress::default();
            let c = gio::Cancellable::new();
            worker(kind, vec![(fotos, dst)], &mut Resolver::new(None, true), &p, &c);

            let errors = p.errors.lock().unwrap().clone();
            assert_eq!(errors.len(), 1, "{kind:?}: {errors:?}");
            assert!(errors[0].contains("dentro dela mesma"), "{kind:?}: {errors:?}");
            assert!(p.results.lock().unwrap().is_empty());
            // Nada novo dentro de 2024 (nem pasta provisória) e a origem intacta.
            let inside: Vec<_> = std::fs::read_dir(dir.join("Fotos/2024")).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(inside, vec![std::ffi::OsString::from("fundo")], "{kind:?}");
            assert_eq!(std::fs::read_to_string(dir.join("Fotos/a.txt")).unwrap(), "a");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// O que não é "dentro dela mesma" continua funcionando: copiar e mover
    /// para uma pasta ao lado (inclusive chegando por atalho) e duplicar.
    #[test]
    fn normal_copies_and_moves_still_work_with_links_around() {
        let dir = recursion_fixture("ao-lado");
        std::os::unix::fs::symlink(dir.join("Outra"), dir.join("atalho-outra")).unwrap();
        let f = |n: &str| gio::File::for_path(dir.join(n));
        let c = gio::Cancellable::new();

        // Copiar Fotos para Outra, chegando por um atalho.
        let p = Progress::default();
        worker(JobKind::Copy, vec![(f("Fotos"), f("atalho-outra/Fotos"))], &mut Resolver::new(None, true), &p, &c);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("Outra/Fotos/a.txt")).unwrap(), "a");
        assert!(dir.join("Outra/Fotos/2024/fundo").is_dir());

        // Duplicar dentro da mesma pasta (o destino é ao lado da origem).
        let p = Progress::default();
        worker(JobKind::Copy, vec![(f("Fotos"), f("Fotos cópia"))], &mut Resolver::new(None, true), &p, &c);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert!(dir.join("Fotos cópia/2024/fundo").is_dir());

        // Mover uma subpasta para fora (para a pasta-mãe da origem).
        let p = Progress::default();
        worker(JobKind::Move, vec![(f("Fotos/2024"), f("2024"))], &mut Resolver::new(None, true), &p, &c);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert!(dir.join("2024/fundo").is_dir());
        assert!(!dir.join("Fotos/2024").exists());

        // Mover para a pasta de nome parecido.
        let p = Progress::default();
        worker(JobKind::Move, vec![(f("Fotos"), f("Fotos2/Fotos"))], &mut Resolver::new(None, true), &p, &c);
        assert!(p.errors.lock().unwrap().is_empty(), "{:?}", p.errors.lock().unwrap());
        assert_eq!(std::fs::read_to_string(dir.join("Fotos2/Fotos/a.txt")).unwrap(), "a");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn set_mtime(path: &std::path::Path, mtime: u64) {
        gio::File::for_path(path)
            .set_attribute_uint64("time::modified", mtime, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE)
            .unwrap();
    }

    fn mtime(path: &std::path::Path) -> u64 {
        gio::File::for_path(path)
            .query_info("time::modified", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, gio::Cancellable::NONE)
            .unwrap()
            .attribute_uint64("time::modified")
    }

    /// Antes: a pasta copiada ficava com as permissões e a data de agora.
    /// Agora: as da original (também das subpastas), e nada de provisório.
    #[test]
    fn folder_copy_keeps_folder_metadata() {
        let dir = temp_dir("pasta-atributos");
        let src = dir.join("Docs");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/a.txt"), "a").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::fs::set_permissions(src.join("sub"), std::fs::Permissions::from_mode(0o700)).unwrap();
        set_mtime(&src.join("sub"), 1_500_000_000);
        set_mtime(&src, 1_400_000_000);
        std::fs::create_dir(dir.join("destino")).unwrap();
        let dst = dir.join("destino/Docs");

        let p = Progress::default();
        let c = gio::Cancellable::new();
        copy_item(&gio::File::for_path(&src), &gio::File::for_path(&dst), Action::Fresh, &mut Resolver::new(None, true), &c, &p).unwrap();

        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dst), 0o750);
        assert_eq!(mode(&dst.join("sub")), 0o700);
        assert_eq!(mtime(&dst), 1_400_000_000);
        assert_eq!(mtime(&dst.join("sub")), 1_500_000_000);
        assert_eq!(std::fs::read_to_string(dst.join("sub/a.txt")).unwrap(), "a");
        let names: Vec<_> = std::fs::read_dir(dir.join("destino")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("Docs")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// O bug: cancelar a cópia de uma pasta deixava no destino uma pasta com
    /// o nome final e só parte do conteúdo, parecendo completa.
    #[test]
    fn cancelled_folder_copy_leaves_nothing() {
        use std::sync::Arc;
        let dir = temp_dir("pasta-cancelada");
        let src = dir.join("Docs");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/pequeno.txt"), "p").unwrap();
        std::fs::write(src.join("grande.bin"), vec![5u8; COPY_CHUNK as usize * 2]).unwrap();
        std::fs::create_dir(dir.join("destino")).unwrap();
        let dst = dir.join("destino/Docs");

        let p = Arc::new(Progress::default());
        p.paused.store(true, Ordering::Relaxed);
        let c = gio::Cancellable::new();
        let (p2, c2, s2, d2) = (p.clone(), c.clone(), src.clone(), dst.clone());
        let worker = std::thread::spawn(move || {
            let (s, d) = (gio::File::for_path(&s2), gio::File::for_path(&d2));
            copy_item(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c2, &p2)
                .map_err(|e| e.matches(gio::IOErrorEnum::Cancelled))
        });
        // Espera a cópia parar (pausada) no primeiro arquivo, seja qual for
        // (a ordem da pasta não é garantida): o provisório dele aparece.
        fn has_partial_file(dir: &std::path::Path) -> bool {
            std::fs::read_dir(dir).map(|r| r.flatten().any(|e| {
                let path = e.path();
                if path.is_dir() { has_partial_file(&path) } else { e.file_name().to_string_lossy().ends_with(".parcial") }
            })).unwrap_or(false)
        }
        let started = std::time::Instant::now();
        while !has_partial_file(&dir.join("destino")) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "a cópia não começou");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        c.cancel();
        assert_eq!(worker.join().unwrap(), Err(true));
        assert_eq!(std::fs::read_dir(dir.join("destino")).unwrap().count(), 0, "sobrou algo no destino");
        assert!(src.join("grande.bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Uma cópia de pasta que falha no meio (arquivo sem permissão de
    /// leitura) não deixa nada no destino.
    #[test]
    fn failed_folder_copy_leaves_nothing() {
        // Como administrador tudo é legível: não há como falhar.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = temp_dir("pasta-erro");
        let src = dir.join("Docs");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        for i in 0..20 {
            std::fs::write(src.join(format!("ok{i}.txt")), "ok").unwrap();
        }
        std::fs::write(src.join("sub/secreto.txt"), "x").unwrap();
        std::fs::set_permissions(src.join("sub/secreto.txt"), std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::create_dir(dir.join("destino")).unwrap();

        let p = Progress::default();
        let c = gio::Cancellable::new();
        let r = copy_item(&gio::File::for_path(&src), &gio::File::for_path(dir.join("destino/Docs")), Action::Fresh, &mut Resolver::new(None, true), &c, &p);
        assert!(r.is_err());
        assert_eq!(std::fs::read_dir(dir.join("destino")).unwrap().count(), 0, "sobrou algo no destino");
        std::fs::set_permissions(src.join("sub/secreto.txt"), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A limpeza da provisória funciona mesmo com subpastas somente leitura
    /// (as permissões copiadas da original).
    #[test]
    fn partial_tree_with_read_only_folders_is_removed() {
        let dir = temp_dir("provisoria-ro");
        let tmp = dir.join(".Docs.colunas-1.parcial");
        std::fs::create_dir_all(tmp.join("ro/funda")).unwrap();
        std::fs::write(tmp.join("ro/funda/a.txt"), "a").unwrap();
        std::fs::set_permissions(tmp.join("ro/funda"), std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::set_permissions(tmp.join("ro"), std::fs::Permissions::from_mode(0o555)).unwrap();
        // Um atalho lá dentro apontando para fora: só o atalho some.
        std::fs::write(dir.join("fora.txt"), "fica").unwrap();
        std::os::unix::fs::symlink(dir.join("fora.txt"), tmp.join("atalho")).unwrap();
        remove_partial_tree(&gio::File::for_path(&tmp));
        assert!(!tmp.exists());
        assert_eq!(std::fs::read_to_string(dir.join("fora.txt")).unwrap(), "fica");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Mais arquivos do que um lote de apagamento: tudo chega e a origem some.
    #[test]
    fn move_across_in_several_batches() {
        let dir = temp_dir("mover-lotes");
        let src = dir.join("Muitos");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        for i in 0..(DELETE_BATCH + 50) {
            std::fs::write(src.join(format!("{i}.txt")), i.to_string()).unwrap();
        }
        std::fs::write(src.join("sub/x.txt"), "x").unwrap();
        let dst = dir.join("destino");
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let (s, d) = (gio::File::for_path(&src), gio::File::for_path(&dst));
        move_across(&s, &d, Action::Fresh, &mut Resolver::new(None, true), &c, &p).unwrap();
        for i in 0..(DELETE_BATCH + 50) {
            assert_eq!(std::fs::read_to_string(dst.join(format!("{i}.txt"))).unwrap(), i.to_string());
        }
        assert_eq!(std::fs::read_to_string(dst.join("sub/x.txt")).unwrap(), "x");
        assert!(!src.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn write_with_mtime(path: &std::path::Path, text: &str, mtime: u64) {
        std::fs::write(path, text).unwrap();
        gio::File::for_path(path)
            .set_attribute_uint64("time::modified", mtime, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .unwrap();
    }

    #[test]
    fn merge_copy_replaces_only_older_files() {
        use crate::conflict::Choice;
        let dir = temp_dir("mesclar");
        let (src, dst) = (dir.join("origem/Fotos"), dir.join("destino/Fotos"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        write_with_mtime(&src.join("a.txt"), "novo a", 2000);
        write_with_mtime(&dst.join("a.txt"), "velho a", 1000);
        write_with_mtime(&src.join("b.txt"), "velho b", 1000);
        write_with_mtime(&dst.join("b.txt"), "novo b", 2000);
        write_with_mtime(&src.join("c.txt"), "só na origem", 1000);
        write_with_mtime(&dst.join("d.txt"), "só no destino", 1000);

        let p = Progress::default();
        let c = gio::Cancellable::new();
        let mut r = Resolver::with_choices(Choice::ReplaceIfOlder, Choice::Merge);
        let pair = (gio::File::for_path(&src), gio::File::for_path(&dst));
        worker(JobKind::Copy, vec![pair], &mut r, &p, &c);

        let read = |n: &str| std::fs::read_to_string(dst.join(n)).unwrap();
        assert_eq!(read("a.txt"), "novo a"); // existente era mais antigo: trocado
        assert_eq!(read("b.txt"), "novo b"); // existente era mais novo: pulado
        assert_eq!(read("c.txt"), "só na origem");
        assert_eq!(read("d.txt"), "só no destino");
        assert!(p.errors.lock().unwrap().is_empty());
        // A pasta mesclada não entra no Desfazer.
        assert_eq!(p.merged.lock().unwrap().len(), 1);
        assert_eq!(p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keep_both_gives_a_new_name() {
        use crate::conflict::Choice;
        let dir = temp_dir("ambos");
        std::fs::create_dir_all(dir.join("de")).unwrap();
        std::fs::create_dir_all(dir.join("para")).unwrap();
        std::fs::write(dir.join("de/nota.txt"), "nova").unwrap();
        std::fs::write(dir.join("para/nota.txt"), "antiga").unwrap();
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let mut r = Resolver::with_choices(Choice::KeepBoth, Choice::KeepBoth);
        let pair = (gio::File::for_path(dir.join("de/nota.txt")), gio::File::for_path(dir.join("para/nota.txt")));
        worker(JobKind::Copy, vec![pair], &mut r, &p, &c);
        assert_eq!(std::fs::read_to_string(dir.join("para/nota.txt")).unwrap(), "antiga");
        assert_eq!(std::fs::read_to_string(dir.join("para/nota 2.txt")).unwrap(), "nova");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn merge_move_keeps_skipped_items_at_source() {
        use crate::conflict::Choice;
        let dir = temp_dir("mover-mesclar");
        let (src, dst) = (dir.join("a/Docs"), dir.join("b/Docs"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("repetido.txt"), "da origem").unwrap();
        std::fs::write(dst.join("repetido.txt"), "do destino").unwrap();
        std::fs::write(src.join("sub/x.txt"), "x").unwrap();
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let mut r = Resolver::with_choices(Choice::Skip, Choice::Merge);
        let pair = (gio::File::for_path(&src), gio::File::for_path(&dst));
        worker(JobKind::Move, vec![pair], &mut r, &p, &c);
        assert_eq!(std::fs::read_to_string(dst.join("repetido.txt")).unwrap(), "do destino");
        assert_eq!(std::fs::read_to_string(dst.join("sub/x.txt")).unwrap(), "x");
        // O pulado continua na origem, que por isso não foi apagada.
        assert_eq!(std::fs::read_to_string(src.join("repetido.txt")).unwrap(), "da origem");
        assert!(!src.join("sub").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Mover/copiar “Fotos/Fotos” para junto da “Fotos” de fora, escolhendo
    /// Substituir ou Mesclar: nada pode ser apagado nem ir para a Lixeira.
    #[test]
    fn never_replaces_a_folder_that_contains_the_source() {
        use crate::conflict::Choice;
        let dir = temp_dir("contem-origem");
        let outer = dir.join("Fotos");
        let inner = outer.join("Fotos");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("foto.jpg"), "foto").unwrap();
        std::fs::write(outer.join("outra.jpg"), "outra").unwrap();
        let (src, dst) = (gio::File::for_path(&inner), gio::File::for_path(&outer));
        let intact = || {
            assert_eq!(std::fs::read_to_string(inner.join("foto.jpg")).unwrap(), "foto");
            assert_eq!(std::fs::read_to_string(outer.join("outra.jpg")).unwrap(), "outra");
        };
        let c = gio::Cancellable::new();

        // 1ª trava: "fazer o mesmo" com Substituir/Mesclar não vale aqui.
        for kind in [JobKind::Move, JobKind::Copy, JobKind::Link] {
            for choice in [Choice::Replace, Choice::Merge] {
                let p = Progress::default();
                let mut r = Resolver::with_choices(choice, choice);
                worker(kind, vec![(src.clone(), dst.clone())], &mut r, &p, &c);
                intact();
            }
        }

        // 2ª trava: mesmo chegando com a ação pronta, ela é recusada.
        let p = Progress::default();
        let mut r = Resolver::new(None, true);
        for action in [Action::TrashFirst, Action::Merge, Action::Overwrite] {
            assert!(move_item(&src, &dst, action, &mut r, &c, &p).is_err());
            assert!(copy_item(&src, &dst, action, &mut r, &c, &p).is_err());
            assert!(link_item(&src, &dst, action, &c).is_err());
            intact();
        }
        // O próprio item como destino também é protegido.
        assert!(move_item(&src, &src, Action::TrashFirst, &mut r, &c, &p).is_err());
        intact();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn permission_denied_becomes_admin_request() {
        let dir = temp_dir("sem-permissao");
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::create_dir(dir.join("trancada")).unwrap();
        std::fs::set_permissions(dir.join("trancada"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let p = Progress::default();
        let c = gio::Cancellable::new();
        let pair = (gio::File::for_path(dir.join("a.txt")), gio::File::for_path(dir.join("trancada/a.txt")));
        worker(JobKind::Copy, vec![pair], &mut Resolver::new(None, true), &p, &c);
        let denied = p.denied.lock().unwrap().clone();
        std::fs::set_permissions(dir.join("trancada"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        // (Rodando como root não há "sem permissão" para testar.)
        if !denied.is_empty() {
            assert_eq!(denied, vec![AdminOp::new("cp", dir.join("a.txt"), dir.join("trancada/a.txt"))]);
            assert!(p.errors.lock().unwrap().is_empty());
        }
    }
}
