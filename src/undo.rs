//! Desfazer e Refazer (Ctrl+Z / Ctrl+Shift+Z): vale para
//! copiar, mover, duplicar, mandar para a Lixeira, renomear e criar pasta.
//! O histórico é do aplicativo todo (todas as janelas).

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::file_ops::{self, JobKind};
use crate::util;

#[derive(Clone)]
pub enum Op {
    /// Arquivos criados por cópia: (origem, cópia).
    Copy(Vec<(gio::File, gio::File)>),
    /// (de, para)
    Move(Vec<(gio::File, gio::File)>),
    Link(Vec<(gio::File, gio::File)>),
    /// Locais originais dos itens mandados para a Lixeira.
    Trash(Vec<gio::File>),
    Rename { from: gio::File, to: gio::File },
    NewFolder(gio::File),
    /// Itens criados por uma tarefa (comprimir, extrair). Desfazer manda
    /// para a Lixeira; refazer tira de lá.
    Created { label: &'static str, files: Vec<gio::File> },
    /// Várias operações que se desfazem juntas.
    Group(Vec<Op>),
    /// Etiquetas postas ou tiradas.
    Tags(Vec<crate::tags::Change>),
}

impl Op {
    /// Nome curto para o menu ("Desfazer Renomear").
    pub fn label(&self) -> &'static str {
        match self {
            Op::Copy(_) => tr!("Copiar"),
            Op::Move(_) => tr!("Mover"),
            Op::Link(_) => tr!("Criar atalho"),
            Op::Trash(_) => tr!("Mover para a Lixeira"),
            Op::Rename { .. } => tr!("Renomear"),
            Op::NewFolder(_) => tr!("Nova pasta"),
            Op::Created { label, .. } => crate::i18n::tr(label),
            Op::Group(ops) if ops.iter().all(|o| matches!(o, Op::Rename { .. })) => tr!("Renomear"),
            Op::Group(_) => tr!("Nova pasta com itens"),
            Op::Tags(_) => tr!("Etiquetas"),
        }
    }
}

#[derive(Default)]
struct History {
    undo: Vec<Op>,
    redo: Vec<Op>,
    listeners: Vec<Rc<dyn Fn()>>,
    busy: bool,
}

thread_local! {
    static HISTORY: RefCell<History> = RefCell::new(History::default());
}

const LIMIT: usize = 100;

fn notify() {
    let listeners = HISTORY.with(|h| h.borrow().listeners.clone());
    for l in listeners {
        l();
    }
}

/// Avisa quando o histórico muda (para ativar/desativar os itens de menu).
pub fn connect_changed(f: impl Fn() + 'static) {
    HISTORY.with(|h| h.borrow_mut().listeners.push(Rc::new(f)));
}

/// Registra uma operação feita pelo usuário.
pub fn record(op: Op) {
    HISTORY.with(|h| {
        let mut h = h.borrow_mut();
        h.undo.push(op);
        if h.undo.len() > LIMIT {
            h.undo.remove(0);
        }
        h.redo.clear();
    });
    notify();
}

pub fn can_undo() -> bool {
    HISTORY.with(|h| !h.borrow().undo.is_empty() && !h.borrow().busy)
}

pub fn can_redo() -> bool {
    HISTORY.with(|h| !h.borrow().redo.is_empty() && !h.borrow().busy)
}

pub fn undo_label() -> Option<&'static str> {
    HISTORY.with(|h| h.borrow().undo.last().map(Op::label))
}

pub fn redo_label() -> Option<&'static str> {
    HISTORY.with(|h| h.borrow().redo.last().map(Op::label))
}

fn set_busy(busy: bool) {
    HISTORY.with(|h| h.borrow_mut().busy = busy);
    notify();
}

pub fn undo(parent: Option<gtk::Window>) {
    let Some(op) = HISTORY.with(|h| h.borrow_mut().undo.pop()) else { return };
    set_busy(true);
    let again = op.clone();
    apply(parent, op, true, Box::new(move || {
        HISTORY.with(|h| h.borrow_mut().redo.push(again));
        set_busy(false);
    }));
}

pub fn redo(parent: Option<gtk::Window>) {
    let Some(op) = HISTORY.with(|h| h.borrow_mut().redo.pop()) else { return };
    set_busy(true);
    let again = op.clone();
    apply(parent, op, false, Box::new(move || {
        HISTORY.with(|h| h.borrow_mut().undo.push(again));
        set_busy(false);
    }));
}

fn swap(pairs: &[(gio::File, gio::File)]) -> Vec<(gio::File, gio::File)> {
    pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect()
}

fn same(files: &[gio::File]) -> Vec<(gio::File, gio::File)> {
    files.iter().map(|f| (f.clone(), f.clone())).collect()
}

/// Desfaz (`reverse = true`) ou refaz uma operação; chama `done` no fim.
fn apply(parent: Option<gtk::Window>, op: Op, reverse: bool, done: Box<dyn FnOnce()>) {
    let finish = move |_: Vec<gio::File>| done();
    match (op, reverse) {
        (Op::Copy(pairs), true) | (Op::Link(pairs), true) => {
            let created: Vec<gio::File> = pairs.iter().map(|(_, d)| d.clone()).collect();
            file_ops::run_pairs(parent, JobKind::Trash, same(&created), finish);
        }
        (Op::Copy(pairs), false) => file_ops::run_pairs(parent, JobKind::Copy, pairs, finish),
        (Op::Link(pairs), false) => file_ops::run_pairs(parent, JobKind::Link, pairs, finish),
        (Op::Move(pairs), true) => file_ops::run_pairs(parent, JobKind::Move, swap(&pairs), finish),
        (Op::Move(pairs), false) => file_ops::run_pairs(parent, JobKind::Move, pairs, finish),
        (Op::Trash(files), true) => file_ops::run_pairs(parent, JobKind::Restore, same(&files), finish),
        (Op::Trash(files), false) => file_ops::run_pairs(parent, JobKind::Trash, same(&files), finish),
        (Op::Created { files, .. }, true) => file_ops::run_pairs(parent, JobKind::Trash, same(&files), finish),
        (Op::Created { files, .. }, false) => file_ops::run_pairs(parent, JobKind::Restore, same(&files), finish),
        (Op::NewFolder(folder), true) => {
            file_ops::run_pairs(parent, JobKind::Trash, same(&[folder]), finish)
        }
        (Op::NewFolder(folder), false) => {
            glib::MainContext::default().spawn_local(async move {
                if let Err(err) = folder.make_directory_future(glib::Priority::DEFAULT).await {
                    util::show_error(parent.as_ref(), tr!("Não foi possível refazer"), err.message());
                }
                finish(Vec::new());
            });
        }
        (Op::Rename { from, to }, reverse) => {
            let (current, name) = if reverse {
                (to, util::file_name(&from))
            } else {
                (from, util::file_name(&to))
            };
            glib::MainContext::default().spawn_local(async move {
                if let Err(err) = current.set_display_name_future(&name, glib::Priority::DEFAULT).await {
                    util::show_error(parent.as_ref(), tr!("Não foi possível desfazer"), err.message());
                }
                finish(Vec::new());
            });
        }
        (Op::Tags(changes), reverse) => {
            crate::tags::restore(parent.as_ref(), &changes, reverse);
            finish(Vec::new());
        }
        (Op::Group(ops), reverse) => {
            // Uma depois da outra (na ordem inversa ao desfazer).
            let mut ops = ops;
            if reverse {
                ops.reverse();
            }
            run_sequence(parent, ops, reverse, Box::new(move || finish(Vec::new())));
        }
    }
}

fn run_sequence(parent: Option<gtk::Window>, mut ops: Vec<Op>, reverse: bool, done: Box<dyn FnOnce()>) {
    if ops.is_empty() {
        done();
        return;
    }
    let first = ops.remove(0);
    let p = parent.clone();
    apply(parent, first, reverse, Box::new(move || run_sequence(p, ops, reverse, done)));
}

/// Atualiza os rótulos "Desfazer …"/"Refazer …" de um item de menu.
pub fn menu_labels() -> (String, String) {
    let undo = match undo_label() {
        Some(l) => tr!("Desfazer {}", l),
        None => tr!("Desfazer").to_string(),
    };
    let redo = match redo_label() {
        Some(l) => tr!("Refazer {}", l),
        None => tr!("Refazer").to_string(),
    };
    (undo, redo)
}
