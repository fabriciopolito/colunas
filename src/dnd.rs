//! Arrastar e soltar entre colunas, visualizações, janelas e outros
//! programas (usa "text/uri-list", o formato padrão do Linux).
//!
//! Regra de ação (como no Nemo):
//! - Ctrl: copiar; Shift: mover; Ctrl+Shift: criar atalho;
//! - sem tecla: mover se for no mesmo disco, copiar se for para outro disco.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib::translate::{IntoGlib, ToGlibPtr};
use gtk::prelude::*;
use gtk::{gdk, gio};

use crate::file_ops::{self, TransferKind};
use crate::util;

const URI_LIST: &str = "text/uri-list";

thread_local! {
    /// Arquivos sendo arrastados de dentro do próprio Colunas (se houver).
    static DRAGGED: RefCell<Vec<gio::File>> = const { RefCell::new(Vec::new()) };
}

fn targets() -> Vec<gtk::TargetEntry> {
    vec![gtk::TargetEntry::new(URI_LIST, gtk::TargetFlags::empty(), 0)]
}

fn source_actions() -> gdk::DragAction {
    gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK
}

/// Permite arrastar itens de uma lista (TreeView). `selected` devolve os
/// arquivos selecionados no momento do arrasto.
pub fn tree_source(tree: &gtk::TreeView, selected: impl Fn() -> Vec<gio::File> + 'static) {
    // O gtk-rs 0.18 não traz esta função pronta; chamamos a do GTK direto.
    let target = std::ffi::CString::new(URI_LIST).unwrap();
    let entry = gtk::ffi::GtkTargetEntry {
        target: target.as_ptr() as *mut _,
        flags: 0,
        info: 0,
    };
    unsafe {
        gtk::ffi::gtk_tree_view_enable_model_drag_source(
            tree.to_glib_none().0,
            gdk::ffi::GDK_BUTTON1_MASK,
            &entry,
            1,
            source_actions().into_glib(),
        );
    }
    connect_source(tree.upcast_ref(), selected);
    keep_selection_for_drag(tree.upcast_ref(), tree_ops(tree));
}

/// Clique pendente num item que já estava selecionado.
#[derive(Default)]
struct PendingPress {
    path: Option<gtk::TreePath>,
    x: f64,
    y: f64,
    dragging: bool,
    /// Último clique tratado aqui (hora e item), para reconhecer o duplo clique.
    last_time: u32,
    last_path: Option<gtk::TreePath>,
}

/// O que muda entre a Lista/Colunas (TreeView) e os Ícones (IconView).
struct ViewOps {
    /// Item na posição do clique.
    path_at: Box<dyn Fn(f64, f64) -> Option<gtk::TreePath>>,
    /// O item está selecionado junto com outros?
    in_multi_selection: Box<dyn Fn(&gtk::TreePath) -> bool>,
    /// Deixa só este item selecionado (como num clique normal).
    select_only: Box<dyn Fn(&gtk::TreePath)>,
    /// Abre o item (duplo clique).
    activate: Box<dyn Fn(&gtk::TreePath)>,
    /// Imagem que acompanha o mouse durante o arrasto.
    drag_icon: Box<dyn Fn(&gtk::TreePath) -> Option<gtk::cairo::Surface>>,
}

fn tree_ops(tree: &gtk::TreeView) -> ViewOps {
    let (t1, t2, t3, t4, t5) = (tree.downgrade(), tree.downgrade(), tree.downgrade(), tree.downgrade(), tree.downgrade());
    ViewOps {
        path_at: Box::new(move |x, y| match t1.upgrade()?.path_at_pos(x as i32, y as i32) {
            Some((Some(path), _, _, _)) => Some(path),
            _ => None,
        }),
        in_multi_selection: Box::new(move |path| {
            let Some(t) = t2.upgrade() else { return false };
            let selection = t.selection();
            selection.path_is_selected(path) && selection.count_selected_rows() > 1
        }),
        select_only: Box::new(move |path| {
            if let Some(t) = t3.upgrade() {
                t.set_cursor(path, None::<&gtk::TreeViewColumn>, false);
            }
        }),
        activate: Box::new(move |path| {
            if let Some(t) = t4.upgrade() {
                if let Some(column) = t.column(0) {
                    t.row_activated(path, &column);
                }
            }
        }),
        drag_icon: Box::new(move |path| t5.upgrade()?.create_row_drag_icon(path)),
    }
}

fn icon_ops(icons: &gtk::IconView) -> ViewOps {
    let (i1, i2, i3, i4, i5) = (icons.downgrade(), icons.downgrade(), icons.downgrade(), icons.downgrade(), icons.downgrade());
    ViewOps {
        path_at: Box::new(move |x, y| i1.upgrade()?.path_at_pos(x as i32, y as i32)),
        in_multi_selection: Box::new(move |path| {
            let Some(i) = i2.upgrade() else { return false };
            i.path_is_selected(path) && i.selected_items().len() > 1
        }),
        select_only: Box::new(move |path| {
            if let Some(i) = i3.upgrade() {
                i.unselect_all();
                i.select_path(path);
                i.set_cursor(path, None::<&gtk::CellRenderer>, false);
            }
        }),
        activate: Box::new(move |path| {
            if let Some(i) = i4.upgrade() {
                i.item_activated(path);
            }
        }),
        drag_icon: Box::new(move |path| i5.upgrade()?.create_drag_icon(path)),
    }
}

/// No GTK3, apertar o botão num item que já faz parte de uma seleção
/// múltipla desfaz a seleção na hora, e aí só esse item é arrastado. Aqui:
/// - ao apertar num item já selecionado (com outros), a seleção fica como está;
/// - se o mouse se mover, o arrasto começa com todos os selecionados;
/// - se soltar sem arrastar, fica selecionado só o item clicado (como num
///   clique normal); o duplo clique continua abrindo o item.
fn keep_selection_for_drag(widget: &gtk::Widget, ops: ViewOps) {
    let ops = Rc::new(ops);
    let state: Rc<RefCell<PendingPress>> = Rc::new(RefCell::new(PendingPress::default()));

    let (st, o) = (state.clone(), ops.clone());
    widget.connect_button_press_event(move |view, event| {
        if event.button() != 1 {
            return gtk::glib::Propagation::Proceed;
        }
        let (x, y) = event.position();
        let Some(path) = (o.path_at)(x, y) else {
            return gtk::glib::Propagation::Proceed;
        };
        // Segundo clique de um duplo clique cujo primeiro foi tratado aqui:
        // o GTK não viu o primeiro, então abrimos o item nós mesmos.
        if event.event_type() == gdk::EventType::DoubleButtonPress {
            let mut s = st.borrow_mut();
            let double_time = view
                .settings()
                .map(|s| s.gtk_double_click_time() as u32)
                .unwrap_or(400);
            if s.last_path.as_ref() == Some(&path) && event.time().wrapping_sub(s.last_time) <= double_time {
                s.last_path = None;
                drop(s);
                (o.activate)(&path);
                return gtk::glib::Propagation::Stop;
            }
            return gtk::glib::Propagation::Proceed;
        }
        if event.event_type() != gdk::EventType::ButtonPress {
            return gtk::glib::Propagation::Proceed;
        }
        // Com Ctrl ou Shift, o GTK cuida (somar/tirar da seleção).
        let modifiers = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        if event.state().intersects(modifiers) || !(o.in_multi_selection)(&path) {
            return gtk::glib::Propagation::Proceed;
        }
        view.grab_focus();
        let mut s = st.borrow_mut();
        s.path = Some(path);
        s.x = x;
        s.y = y;
        s.dragging = false;
        s.last_time = event.time();
        gtk::glib::Propagation::Stop
    });

    let st = state.clone();
    widget.connect_motion_notify_event(move |view, event| {
        let (start_x, start_y, ready) = {
            let s = st.borrow();
            (s.x, s.y, s.path.is_some() && !s.dragging)
        };
        if !ready || !event.state().contains(gdk::ModifierType::BUTTON1_MASK) {
            return gtk::glib::Propagation::Proceed;
        }
        let (x, y) = event.position();
        if !view.drag_check_threshold(start_x as i32, start_y as i32, x as i32, y as i32) {
            return gtk::glib::Propagation::Proceed;
        }
        st.borrow_mut().dragging = true;
        let targets = gtk::TargetList::new(&targets());
        // -1, -1: o GTK usa a posição do próprio evento.
        view.drag_begin_with_coordinates(&targets, source_actions(), 1, Some(event), -1, -1);
        gtk::glib::Propagation::Stop
    });

    // Ícone do arrasto: o item onde o botão foi apertado. Roda depois do
    // GTK, que senão usaria a posição de um clique antigo.
    let (st, o) = (state.clone(), ops.clone());
    widget.connect_local("drag-begin", true, move |values| {
        let ctx = values[1].get::<gdk::DragContext>().ok()?;
        let path = {
            let s = st.borrow();
            s.path.clone().filter(|_| s.dragging)?
        };
        if let Some(surface) = (o.drag_icon)(&path) {
            ctx.drag_set_icon_surface(&surface);
        }
        None
    });

    let (st, o) = (state.clone(), ops);
    widget.connect_button_release_event(move |_, event| {
        if event.button() != 1 {
            return gtk::glib::Propagation::Proceed;
        }
        let mut s = st.borrow_mut();
        let Some(path) = s.path.take() else {
            return gtk::glib::Propagation::Proceed;
        };
        if s.dragging {
            s.dragging = false;
            s.last_path = None;
            return gtk::glib::Propagation::Proceed;
        }
        // Soltou sem arrastar: clique normal, fica só este item.
        s.last_path = Some(path.clone());
        drop(s);
        (o.select_only)(&path);
        gtk::glib::Propagation::Stop
    });

    // Durante o arrasto o "soltar o botão" não chega à lista: quando o
    // arrasto termina (soltou em algum lugar ou cancelou), limpa aqui.
    widget.connect_drag_end(move |_, _| {
        let mut s = state.borrow_mut();
        s.path = None;
        s.dragging = false;
        s.last_path = None;
    });
}
/// Permite arrastar itens da visualização em ícones.
pub fn icon_source(icons: &gtk::IconView, selected: impl Fn() -> Vec<gio::File> + 'static) {
    let target = std::ffi::CString::new(URI_LIST).unwrap();
    let entry = gtk::ffi::GtkTargetEntry {
        target: target.as_ptr() as *mut _,
        flags: 0,
        info: 0,
    };
    unsafe {
        gtk::ffi::gtk_icon_view_enable_model_drag_source(
            icons.to_glib_none().0,
            gdk::ffi::GDK_BUTTON1_MASK,
            &entry,
            1,
            source_actions().into_glib(),
        );
    }
    connect_source(icons.upcast_ref(), selected);
    keep_selection_for_drag(icons.upcast_ref(), icon_ops(icons));
}

/// Permite arrastar arquivos a partir de um widget qualquer (ex.: uma linha
/// da Prateleira).
pub fn widget_source(widget: &gtk::Widget, selected: impl Fn() -> Vec<gio::File> + 'static) {
    widget.drag_source_set(gdk::ModifierType::BUTTON1_MASK, &targets(), source_actions());
    connect_source(widget, selected);
}

fn connect_source(widget: &gtk::Widget, selected: impl Fn() -> Vec<gio::File> + 'static) {
    let selected = Rc::new(selected);
    let s = selected.clone();
    widget.connect_drag_begin(move |_, _| {
        let files = s();
        DRAGGED.with(|d| *d.borrow_mut() = files);
    });
    widget.connect_drag_end(|_, _| {
        DRAGGED.with(|d| d.borrow_mut().clear());
    });
    widget.connect_drag_data_get(move |_, _, data, _, _| {
        let uris: Vec<String> = selected().iter().map(|f| f.uri().to_string()).collect();
        let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
        data.set_uris(&refs);
    });
    // Nós mesmos fazemos a operação; o GTK não deve remover linhas da lista.
    widget.connect_drag_data_delete(|w, _| {
        w.stop_signal_emission_by_name("drag-data-delete");
    });
}

/// Onde soltar: a pasta de destino e, se for uma linha de pasta, o caminho
/// dela (para destacar).
pub struct DropSpot {
    pub dir: gio::File,
    pub row: Option<gtk::TreePath>,
}

/// Transforma um widget em destino de arrasto.
/// - `locate(x, y)`: pasta de destino naquela posição;
/// - `highlight(row)`: destaca (ou limpa, com `None`) a linha de pasta.
pub fn dest(
    widget: &gtk::Widget,
    locate: impl Fn(i32, i32) -> Option<DropSpot> + 'static,
    highlight: impl Fn(Option<&gtk::TreePath>) + 'static,
) {
    widget.drag_dest_set(gtk::DestDefaults::empty(), &targets(), source_actions());

    let locate = Rc::new(locate);
    let highlight = Rc::new(highlight);
    // Ação escolhida no último movimento e se veio de uma tecla.
    let chosen: Rc<Cell<(gdk::DragAction, bool)>> = Rc::new(Cell::new((gdk::DragAction::COPY, false)));

    {
        let locate = locate.clone();
        let highlight = highlight.clone();
        let chosen = chosen.clone();
        widget.connect_drag_motion(move |w, ctx, x, y, time| {
            let Some(spot) = locate(x, y) else {
                highlight(None);
                ctx.drag_status(gdk::DragAction::empty(), time);
                return true;
            };
            // Não soltar uma pasta nela mesma.
            let dragged = DRAGGED.with(|d| d.borrow().clone());
            if dragged.iter().any(|f| spot.dir.equal(f) || spot.dir.has_prefix(f)) {
                highlight(None);
                ctx.drag_status(gdk::DragAction::empty(), time);
                return true;
            }
            highlight(spot.row.as_ref());

            let (action, explicit) = pick_action(w, ctx, &dragged, &spot.dir);
            chosen.set((action, explicit));
            ctx.drag_status(action, time);
            true
        });
    }
    {
        let highlight = highlight.clone();
        widget.connect_drag_leave(move |_, _, _| highlight(None));
    }
    widget.connect_drag_drop(|w, ctx, _x, _y, time| {
        w.drag_get_data(ctx, &gdk::Atom::intern(URI_LIST), time);
        true
    });
    widget.connect_drag_data_received(move |w, ctx, x, y, data, _info, time| {
        highlight(None);
        let files: Vec<gio::File> = data.uris().iter().map(|u| gio::File::for_uri(u)).collect();
        let spot = locate(x, y);
        ctx.drag_finish(spot.is_some() && !files.is_empty(), false, time);
        let Some(spot) = spot else { return };
        if files.is_empty() {
            return;
        }
        let (action, explicit) = chosen.get();
        let mut kind = if action.contains(gdk::DragAction::LINK) {
            TransferKind::Link
        } else if action.contains(gdk::DragAction::MOVE) {
            TransferKind::Move
        } else {
            TransferKind::Copy
        };
        // Arrasto vindo de outro programa: decide agora pelo disco.
        if !explicit && kind != TransferKind::Link {
            kind = if same_filesystem(&files[0], &spot.dir) {
                TransferKind::Move
            } else {
                TransferKind::Copy
            };
        }
        file_ops::transfer(util::parent_window(w), files, spot.dir, kind, |_| {});
    });
}

/// Ação conforme as teclas pressionadas e os discos envolvidos.
fn pick_action(
    widget: &gtk::Widget,
    ctx: &gdk::DragContext,
    dragged: &[gio::File],
    dest: &gio::File,
) -> (gdk::DragAction, bool) {
    let mut mask = gdk::ModifierType::empty();
    if let (Some(win), Some(seat)) = (widget.window(), widget.display().default_seat()) {
        if let Some(pointer) = seat.pointer() {
            mask = win.device_position(&pointer).3;
        }
    }
    let ctrl = mask.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = mask.contains(gdk::ModifierType::SHIFT_MASK);
    let allowed = ctx.actions();
    let pick = |a: gdk::DragAction| {
        if allowed.contains(a) {
            a
        } else {
            ctx.suggested_action()
        }
    };
    if ctrl && shift {
        return (pick(gdk::DragAction::LINK), true);
    }
    if ctrl {
        return (pick(gdk::DragAction::COPY), true);
    }
    if shift {
        return (pick(gdk::DragAction::MOVE), true);
    }
    match dragged.first() {
        Some(first) if same_filesystem(first, dest) => (pick(gdk::DragAction::MOVE), true),
        Some(_) => (pick(gdk::DragAction::COPY), true),
        // Vindo de outro programa: decide ao soltar.
        None => (pick(gdk::DragAction::MOVE), false),
    }
}

fn same_filesystem(a: &gio::File, b: &gio::File) -> bool {
    let id = |f: &gio::File| {
        f.query_info("id::filesystem", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .ok()
            .and_then(|i| i.attribute_string("id::filesystem"))
            .map(|s| s.to_string())
    };
    match (id(a), id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Atalho para os destinos de TreeView: pasta na linha sob o ponteiro (se
/// for pasta) ou a pasta da própria lista.
pub fn tree_dest(
    tree: &gtk::TreeView,
    base_dir: impl Fn() -> Option<gio::File> + 'static,
    folder_at: impl Fn(&gtk::TreePath) -> Option<gio::File> + 'static,
) {
    let t = tree.clone();
    let t2 = tree.clone();
    dest(
        tree.upcast_ref(),
        move |x, y| {
            if let Some((Some(path), _)) = t.dest_row_at_pos(x, y) {
                if let Some(dir) = folder_at(&path) {
                    return Some(DropSpot { dir, row: Some(path) });
                }
            }
            base_dir().map(|dir| DropSpot { dir, row: None })
        },
        move |row| t2.set_drag_dest_row(row, gtk::TreeViewDropPosition::IntoOrAfter),
    );
}

/// O mesmo para a visualização em ícones.
pub fn icon_dest(
    icons: &gtk::IconView,
    base_dir: impl Fn() -> Option<gio::File> + 'static,
    folder_at: impl Fn(&gtk::TreePath) -> Option<gio::File> + 'static,
) {
    let i = icons.clone();
    let i2 = icons.clone();
    dest(
        icons.upcast_ref(),
        move |x, y| {
            if let Some(path) = i.path_at_pos(x, y) {
                if let Some(dir) = folder_at(&path) {
                    return Some(DropSpot { dir, row: Some(path) });
                }
            }
            base_dir().map(|dir| DropSpot { dir, row: None })
        },
        move |row| i2.set_drag_dest_item(row, gtk::IconViewDropPosition::DropInto),
    );
}
