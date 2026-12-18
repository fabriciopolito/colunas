//! Arrastar e soltar entre colunas, visualizações, janelas e outros
//! programas (usa "text/uri-list", o formato padrão do Linux).
//!
//! Regra de ação (como no Nemo):
//! - Ctrl: copiar; Shift: mover; Ctrl+Shift: criar atalho;
//! - sem tecla: mover se for no mesmo disco, copiar se for para outro disco.
//!
//! O que os itens e a pasta de destino permitem vem de `location` (a mesma
//! regra do menu e dos atalhos): de Recentes e da Lixeira só se copia, discos
//! e locais da rede não são arrastados, e só se solta em pastas que aceitam
//! receber itens.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::glib::translate::{IntoGlib, ToGlibPtr};
use gtk::prelude::*;
use gtk::{gdk, gio};

use crate::file_ops::{self, TransferKind};
use crate::item_view::Selected;
use crate::location::{self, Context, DragRights};
use crate::util;

const URI_LIST: &str = "text/uri-list";
/// Protocolo "XDS" (X Direct Save): quem recebe diz a pasta, e quem
/// arrasta salva lá. É o que o Gerenciador de compactação usa para extrair
/// arrastando, e o que o Nemo, o Caja, o Thunar e o Dolphin aceitam.
const XDS: &str = "XdndDirectSave0";

thread_local! {
    /// Arquivos sendo arrastados de dentro do próprio Colunas (se houver).
    static DRAGGED: RefCell<Vec<gio::File>> = const { RefCell::new(Vec::new()) };
    /// Os itens arrastados já classificados, guardados no começo do
    /// arrasto: o endereço sozinho não diz que o item veio de Recentes.
    static DRAG_CTX: RefCell<Option<Context>> = const { RefCell::new(None) };
    /// Itens de um arquivo comprimido sendo arrastados (do "Ver conteúdo"):
    /// o arquivo e os caminhos de dentro dele.
    static ARCHIVE_DRAG: RefCell<Option<(PathBuf, Vec<PathBuf>)>> = const { RefCell::new(None) };
}

/// O que os itens do arrasto em andamento permitem, se ele saiu do Colunas.
fn internal_rights() -> Option<DragRights> {
    DRAG_CTX.with(|c| c.borrow().as_ref().map(Context::drag_rights))
}

/// Para destinos fora deste arquivo (barra lateral): o arrasto em andamento
/// veio do Colunas e permite `op`? `None` se veio de outro programa.
pub fn internal_refusal(op: location::Op) -> Option<Option<location::Refusal>> {
    DRAG_CTX.with(|c| c.borrow().as_ref().map(|ctx| ctx.refusal(op)))
}

fn targets() -> Vec<gtk::TargetEntry> {
    vec![gtk::TargetEntry::new(URI_LIST, gtk::TargetFlags::empty(), 0)]
}

fn source_actions() -> gdk::DragAction {
    gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK
}

/// Permite arrastar itens de uma lista (TreeView). `selected` devolve os
/// arquivos selecionados no momento do arrasto.
pub fn tree_source(tree: &gtk::TreeView, selected: impl Fn() -> Vec<Selected> + 'static) {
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
    keep_selection_for_drag(tree.upcast_ref(), tree_ops(tree), targets(), source_actions());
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
fn keep_selection_for_drag(widget: &gtk::Widget, ops: ViewOps, targets: Vec<gtk::TargetEntry>, actions: gdk::DragAction) {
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
        let targets = gtk::TargetList::new(&targets);
        // -1, -1: o GTK usa a posição do próprio evento.
        view.drag_begin_with_coordinates(&targets, actions, 1, Some(event), -1, -1);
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
pub fn icon_source(icons: &gtk::IconView, selected: impl Fn() -> Vec<Selected> + 'static) {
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
    keep_selection_for_drag(icons.upcast_ref(), icon_ops(icons), targets(), source_actions());
}

/// Permite arrastar arquivos a partir de um widget qualquer (ex.: uma linha
/// da Prateleira).
pub fn widget_source(widget: &gtk::Widget, selected: impl Fn() -> Vec<Selected> + 'static) {
    widget.drag_source_set(gdk::ModifierType::BUTTON1_MASK, &targets(), source_actions());
    connect_source(widget, selected);
}

fn connect_source(widget: &gtk::Widget, selected: impl Fn() -> Vec<Selected> + 'static) {
    let selected = Rc::new(selected);
    let s = selected.clone();
    widget.connect_drag_begin(move |_, _| {
        let items = s();
        let ctx = Context::new(&items, None);
        DRAGGED.with(|d| *d.borrow_mut() = items.into_iter().map(|i| i.file).collect());
        DRAG_CTX.with(|c| *c.borrow_mut() = Some(ctx));
    });
    widget.connect_drag_end(|_, _| {
        DRAGGED.with(|d| d.borrow_mut().clear());
        DRAG_CTX.with(|c| *c.borrow_mut() = None);
    });
    widget.connect_drag_data_get(move |_, ctx, data, _, _| {
        // Quem recebe (outro programa, a Prateleira ou o próprio Colunas)
        // pede os endereços para a ação que escolheu: só entrega se ela vale
        // para estes itens. Assim nem o Nemo move um arquivo de Recentes.
        let items = selected();
        let rights = Context::new(&items, None).drag_rights();
        let action = ctx.selected_action();
        let ok = if action.contains(gdk::DragAction::LINK) {
            rights.link
        } else if action.contains(gdk::DragAction::MOVE) {
            rights.move_
        } else {
            rights.copy
        };
        let uris: Vec<String> = if ok { items.iter().map(|i| i.file.uri().to_string()).collect() } else { Vec::new() };
        let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
        data.set_uris(&refs);
    });
    // Nós mesmos fazemos a operação; o GTK não deve remover linhas da lista.
    widget.connect_drag_data_delete(|w, _| {
        w.stop_signal_emission_by_name("drag-data-delete");
    });
}

fn archive_dragging() -> bool {
    ARCHIVE_DRAG.with(|d| d.borrow().is_some())
}

/// Por que não se pode extrair em `dir` (só em pastas locais que aceitam
/// receber itens). `None`: pode.
fn extract_refusal(dir: &gio::File) -> Option<&'static str> {
    if let Some(refusal) = location::drop_refusal(dir) {
        return Some(location::reason(refusal));
    }
    (!dir.is_native() || dir.path().is_none()).then(|| tr!("Só é possível extrair em pastas locais."))
}

fn is_x11(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.display().type_().name() == "GdkX11Display"
}

/// Permite arrastar itens do conteúdo de um arquivo comprimido (lista do
/// "Ver conteúdo") para extrair só eles: para uma pasta do Colunas ou, no
/// X11, para o Nemo, a área de trabalho e outros que aceitam XDS. Nada é
/// extraído antes de soltar. `selected` devolve os caminhos de dentro do
/// arquivo dos itens selecionados.
pub fn extract_source(tree: &gtk::TreeView, archive: PathBuf, selected: impl Fn() -> Vec<PathBuf> + 'static) {
    let target = std::ffi::CString::new(XDS).unwrap();
    let entry = gtk::ffi::GtkTargetEntry { target: target.as_ptr() as *mut _, flags: 0, info: 0 };
    unsafe {
        gtk::ffi::gtk_tree_view_enable_model_drag_source(
            tree.to_glib_none().0,
            gdk::ffi::GDK_BUTTON1_MASK,
            &entry,
            1,
            gdk::DragAction::COPY.into_glib(),
        );
    }
    let targets = vec![gtk::TargetEntry::new(XDS, gtk::TargetFlags::empty(), 0)];
    keep_selection_for_drag(tree.upcast_ref(), tree_ops(tree), targets, gdk::DragAction::COPY);

    let xds = || gdk::Atom::intern(XDS);
    let text = || gdk::Atom::intern("text/plain");
    tree.connect_drag_begin(move |w, ctx| {
        let items = selected();
        // Nome sugerido para quem recebe; daqui só se usa a pasta que ele devolver.
        let name = items
            .first()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "item".into());
        if is_x11(w) {
            gdk::property_change(
                &ctx.source_window(),
                &xds(),
                &text(),
                8,
                gdk::PropMode::Replace,
                gdk::ChangeData::UChars(name.as_bytes()),
            );
        }
        let drag = (!items.is_empty()).then(|| (archive.clone(), items));
        ARCHIVE_DRAG.with(|d| *d.borrow_mut() = drag);
    });
    tree.connect_drag_data_get(move |w, ctx, data, _, _| {
        if data.target() != xds() {
            return;
        }
        // Quem recebe gravou na propriedade o endereço (pasta + nome).
        let dir = gdk::property_get(&ctx.source_window(), &xds(), &text(), 0, 4096, 0)
            .and_then(|(_, _, value)| String::from_utf8(value).ok())
            .map(|uri| gio::File::for_uri(uri.trim_end_matches('\0')))
            .and_then(|f| f.parent());
        let refusal = match &dir {
            Some(dir) => extract_refusal(dir),
            None => Some(tr!("Só é possível extrair em pastas locais.")),
        };
        // Uma vez só por arrasto, mesmo que peçam de novo.
        let taken = if refusal.is_none() { ARCHIVE_DRAG.with(|d| d.borrow_mut().take()) } else { None };
        let ok = taken.is_some();
        data.set(&data.target(), 8, if ok { b"S" } else { b"E" });
        match (taken, dir.and_then(|d| d.path())) {
            (Some((archive, items)), Some(dir)) => file_ops::extract_items(util::parent_window(w), archive, items, dir),
            _ => {
                if let Some(reason) = refusal {
                    util::show_info(util::parent_window(w).as_ref(), tr!("Não é possível soltar aqui"), reason);
                }
            }
        }
    });
    tree.connect_drag_end(move |w, ctx| {
        ARCHIVE_DRAG.with(|d| *d.borrow_mut() = None);
        if is_x11(w) {
            gdk::property_delete(&ctx.source_window(), &xds());
        }
    });
    // Só copiamos: o GTK não deve remover linhas da lista.
    tree.connect_drag_data_delete(|w, _| {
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
            // Itens de um arquivo comprimido: só extrair (copiar), numa pasta local.
            if archive_dragging() {
                let spot = locate(x, y).filter(|s| extract_refusal(&s.dir).is_none());
                highlight(spot.as_ref().and_then(|s| s.row.as_ref()));
                let action = if spot.is_some() { gdk::DragAction::COPY } else { gdk::DragAction::empty() };
                ctx.drag_status(action, time);
                return true;
            }
            let Some(spot) = locate(x, y) else {
                highlight(None);
                ctx.drag_status(gdk::DragAction::empty(), time);
                return true;
            };
            // Não soltar uma pasta nela mesma, nem onde não se pode pôr itens
            // (Lixeira, Recentes, discos e locais da rede...).
            let dragged = DRAGGED.with(|d| d.borrow().clone());
            if dragged.iter().any(|f| spot.dir.equal(f) || spot.dir.has_prefix(f))
                || location::drop_refusal(&spot.dir).is_some()
            {
                highlight(None);
                ctx.drag_status(gdk::DragAction::empty(), time);
                return true;
            }

            let wanted = wanted_by_keys(w);
            let (kind, explicit) = match internal_rights() {
                // Do próprio Colunas: já se sabe o que os itens permitem.
                Some(rights) => {
                    let same = dragged.first().map(|f| same_filesystem(f, &spot.dir)).unwrap_or(false);
                    match location::drag_decision(wanted, same, rights) {
                        Some(kind) => (kind, true),
                        None => {
                            highlight(None);
                            ctx.drag_status(gdk::DragAction::empty(), time);
                            return true;
                        }
                    }
                }
                // De outro programa: decide ao soltar (só então chegam os endereços).
                None => match wanted {
                    Some(kind) => (kind, true),
                    None => (TransferKind::Move, false),
                },
            };
            highlight(spot.row.as_ref());
            let action = offered(ctx, to_gdk(kind));
            chosen.set((action, explicit));
            ctx.drag_status(action, time);
            true
        });
    }
    {
        let highlight = highlight.clone();
        widget.connect_drag_leave(move |_, _, _| highlight(None));
    }
    {
        let locate = locate.clone();
        let highlight = highlight.clone();
        widget.connect_drag_drop(move |w, ctx, x, y, time| {
            if archive_dragging() {
                highlight(None);
                let dir = locate(x, y).map(|s| s.dir).filter(|d| extract_refusal(d).is_none());
                let taken = ARCHIVE_DRAG.with(|d| d.borrow_mut().take());
                ctx.drag_finish(dir.is_some() && taken.is_some(), false, time);
                if let (Some(dir), Some((archive, items))) = (dir.and_then(|d| d.path()), taken) {
                    file_ops::extract_items(util::parent_window(w), archive, items, dir);
                }
                return true;
            }
            w.drag_get_data(ctx, &gdk::Atom::intern(URI_LIST), time);
            true
        });
    }
    widget.connect_drag_data_received(move |w, ctx, x, y, data, _info, time| {
        highlight(None);
        let files: Vec<gio::File> = data.uris().iter().map(|u| gio::File::for_uri(u)).collect();
        let spot = locate(x, y);
        // Lido antes do drag_finish: num arrasto dentro do Colunas ele já
        // encerra o arrasto (e limpa estes dados).
        let internal = internal_rights();
        let (Some(spot), false) = (spot, files.is_empty()) else {
            ctx.drag_finish(false, false, time);
            return;
        };
        if let Some(refusal) = location::drop_refusal(&spot.dir) {
            ctx.drag_finish(false, false, time);
            util::show_info(util::parent_window(w).as_ref(), tr!("Não é possível soltar aqui"), location::reason(refusal));
            return;
        }
        let (action, explicit) = chosen.get();
        let kind = from_gdk(action);
        // De outro programa: classifica os endereços que chegaram agora.
        let from_outside = internal.is_none();
        let rights = internal.unwrap_or_else(|| Context::for_files(&files).drag_rights());
        let same = same_filesystem(&files[0], &spot.dir);
        let decision = location::drag_decision(explicit.then_some(kind), same, rights);
        ctx.drag_finish(decision.is_some(), false, time);
        let Some(kind) = decision else {
            if from_outside {
                let ctx = Context::for_files(&files);
                let refusal = ctx.refusal(location::Op::Copy).or_else(|| ctx.refusal(location::Op::Cut));
                if let Some(refusal) = refusal {
                    util::show_info(util::parent_window(w).as_ref(), tr!("Não é possível soltar aqui"), location::reason(refusal));
                }
            }
            return;
        };
        file_ops::transfer(util::parent_window(w), files, spot.dir, kind, |_| {});
    });
}

/// A ação pedida por tecla: Ctrl+Shift cria atalho, Ctrl copia, Shift
/// move; sem tecla, `None` (o padrão decide pelo disco).
fn wanted_by_keys(widget: &gtk::Widget) -> Option<TransferKind> {
    let mut mask = gdk::ModifierType::empty();
    if let (Some(win), Some(seat)) = (widget.window(), widget.display().default_seat()) {
        if let Some(pointer) = seat.pointer() {
            mask = win.device_position(&pointer).3;
        }
    }
    let ctrl = mask.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = mask.contains(gdk::ModifierType::SHIFT_MASK);
    match (ctrl, shift) {
        (true, true) => Some(TransferKind::Link),
        (true, false) => Some(TransferKind::Copy),
        (false, true) => Some(TransferKind::Move),
        (false, false) => None,
    }
}

fn to_gdk(kind: TransferKind) -> gdk::DragAction {
    match kind {
        TransferKind::Copy => gdk::DragAction::COPY,
        TransferKind::Move => gdk::DragAction::MOVE,
        TransferKind::Link => gdk::DragAction::LINK,
    }
}

fn from_gdk(action: gdk::DragAction) -> TransferKind {
    if action.contains(gdk::DragAction::LINK) {
        TransferKind::Link
    } else if action.contains(gdk::DragAction::MOVE) {
        TransferKind::Move
    } else {
        TransferKind::Copy
    }
}

/// A ação, se quem arrasta a oferece; senão, a sugerida por ele.
fn offered(ctx: &gdk::DragContext, action: gdk::DragAction) -> gdk::DragAction {
    if ctx.actions().contains(action) {
        action
    } else {
        ctx.suggested_action()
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
