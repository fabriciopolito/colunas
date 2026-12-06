//! Barra lateral com o visual do Nemo:
//! Locais, Marcadores, Dispositivos (com botão de ejetar), Lixeira e Etiquetas.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::settings;
use crate::util;

#[derive(Clone)]
enum Target {
    /// Linha de título de seção (não clicável).
    Header,
    /// Uma pasta ou local que pode ser aberto direto.
    Location(gio::File),
    /// Um marcador do GTK: a pasta e a URI exatamente como está escrita no
    /// arquivo (para remover ou renomear a linha certa).
    Bookmark(gio::File, String),
    /// Um volume ainda não montado (ex.: pendrive) — monta ao clicar.
    Volume(gio::Volume),
    /// Uma etiqueta: mostra os itens que a têm. Arrastar arquivos para ela
    /// põe a etiqueta neles.
    Tag(String),
    /// "Todas as etiquetas…": abre o gerenciador.
    ManageTags,
}

impl Target {
    /// A pasta que a linha abre, se for um local já acessível.
    fn place(&self) -> Option<&gio::File> {
        match self {
            Target::Location(file) | Target::Bookmark(file, _) => Some(file),
            _ => None,
        }
    }
}

pub struct Sidebar {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListBox,
    targets: RefCell<Vec<Target>>,
    volume_monitor: gio::VolumeMonitor,
    bookmarks_monitor: RefCell<Option<gio::FileMonitor>>,
    on_open: RefCell<Option<Rc<dyn Fn(gio::File)>>>,
    on_tag: RefCell<Option<Rc<dyn Fn(String)>>>,
    /// Linha e seção de cada item (para recolher seções).
    rows: RefCell<Vec<(gtk::ListBoxRow, String)>>,
    current_section: RefCell<String>,
    collapsed: RefCell<HashSet<String>>,
    /// Pasta aberta agora (para destacar o item certo).
    location: RefCell<Option<gio::File>>,
    /// Evita abrir o local ao destacar a linha por código.
    selecting: Cell<bool>,
    me: Weak<Sidebar>,
}

fn bookmarks_path() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0").join("bookmarks")
}

impl Sidebar {
    pub fn new() -> Rc<Self> {
        let list = gtk::ListBox::new();
        // Single (e não Browse): permite ficar sem destaque fora dos locais.
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(true);
        list.style_context().add_class("sidebar");

        let widget = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        widget.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        widget.set_shadow_type(gtk::ShadowType::None);
        widget.style_context().add_class("sidebar");
        widget.set_size_request(170, -1);
        widget.add(&list);

        let sidebar = Rc::new_cyclic(|me| Self {
            widget,
            list,
            targets: RefCell::new(Vec::new()),
            volume_monitor: gio::VolumeMonitor::get(),
            bookmarks_monitor: RefCell::new(None),
            on_open: RefCell::new(None),
            on_tag: RefCell::new(None),
            rows: RefCell::new(Vec::new()),
            current_section: RefCell::new(String::new()),
            collapsed: RefCell::new(load_collapsed()),
            location: RefCell::new(None),
            selecting: Cell::new(false),
            me: me.clone(),
        });

        sidebar.setup_signals();
        sidebar.rebuild();
        // Etiquetas criadas, renomeadas, recoloridas ou reordenadas.
        let weak = Rc::downgrade(&sidebar);
        crate::tags::connect_defs_changed(move || {
            let Some(this) = weak.upgrade() else { return false };
            this.rebuild();
            true
        });
        sidebar
    }

    /// Define o que acontece quando o usuário clica numa etiqueta.
    pub fn connect_tag<F: Fn(String) + 'static>(&self, f: F) {
        *self.on_tag.borrow_mut() = Some(Rc::new(f));
    }

    /// Destaca a etiqueta mostrada agora.
    pub fn select_tag(&self, name: &str) {
        let index = self
            .targets
            .borrow()
            .iter()
            .position(|t| matches!(t, Target::Tag(n) if n == name));
        self.selecting.set(true);
        match index.and_then(|i| self.list.row_at_index(i as i32)) {
            Some(row) if row.is_visible() => self.list.select_row(Some(&row)),
            _ => self.list.unselect_all(),
        }
        self.selecting.set(false);
    }

    /// A etiqueta da linha na altura `y` da lista (para arrastar e soltar).
    fn tag_at_y(&self, y: i32) -> Option<(gtk::ListBoxRow, String)> {
        let row = self.list.row_at_y(y)?;
        match self.targets.borrow().get(row.index() as usize) {
            Some(Target::Tag(name)) => Some((row, name.clone())),
            _ => None,
        }
    }

    /// Define o que acontece quando o usuário escolhe um local.
    pub fn connect_open<F: Fn(gio::File) + 'static>(&self, f: F) {
        *self.on_open.borrow_mut() = Some(Rc::new(f));
    }

    fn emit_open(&self, file: gio::File) {
        let cb = self.on_open.borrow().clone();
        if let Some(cb) = cb {
            cb(file);
        }
    }

    fn setup_signals(self: &Rc<Self>) {
        // Clique numa linha.
        let weak = Rc::downgrade(self);
        self.list.connect_row_activated(move |_, row| {
            if let Some(this) = weak.upgrade() {
                this.activate_index(row.index());
            }
        });

        // Clique do meio: abre o local numa aba nova.
        // Clique direito: menu de contexto.
        let weak = Rc::downgrade(self);
        self.list.connect_button_press_event(move |list, event| {
            if event.event_type() != gdk::EventType::ButtonPress || !matches!(event.button(), 2 | 3) {
                return glib::Propagation::Proceed;
            }
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            let Some(row) = list.row_at_y(event.position().1 as i32) else {
                return glib::Propagation::Proceed;
            };
            let target = this.targets.borrow().get(row.index() as usize).cloned();
            let Some(target) = target else { return glib::Propagation::Proceed };
            if event.button() == 3 {
                this.popup_menu(&row, target, event);
            } else if let Some(file) = target.place() {
                util::activate_action(list, "open-in-new-tab", Some(&file.uri().to_string().to_variant()));
            }
            glib::Propagation::Stop
        });

        // Delete: tira da barra o marcador selecionado (a pasta fica onde está).
        let weak = Rc::downgrade(self);
        self.list.connect_key_press_event(move |list, event| {
            let key = event.keyval();
            if key != gdk::keys::constants::Delete && key != gdk::keys::constants::KP_Delete {
                return glib::Propagation::Proceed;
            }
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            let row = list
                .focus_child()
                .and_then(|w| w.downcast::<gtk::ListBoxRow>().ok())
                .or_else(|| list.selected_row());
            let target = row.and_then(|r| this.targets.borrow().get(r.index() as usize).cloned());
            if let Some(Target::Bookmark(_, uri)) = target {
                this.remove_bookmark(&uri);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        // Mudanças em discos/pendrives.
        let rebuild = {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(this) = weak.upgrade() {
                    this.rebuild();
                }
            }
        };
        let vm = &self.volume_monitor;
        {
            let r = rebuild.clone();
            vm.connect_volume_added(move |_, _| r());
            let r = rebuild.clone();
            vm.connect_volume_removed(move |_, _| r());
            let r = rebuild.clone();
            vm.connect_volume_changed(move |_, _| r());
            let r = rebuild.clone();
            vm.connect_mount_added(move |_, _| r());
            let r = rebuild.clone();
            vm.connect_mount_removed(move |_, _| r());
            let r = rebuild.clone();
            vm.connect_mount_changed(move |_, _| r());
        }

        // Mudanças no arquivo de marcadores do GTK (o mesmo do Nemo).
        let bm_file = gio::File::for_path(bookmarks_path());
        if let Ok(monitor) = bm_file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
            let r = rebuild.clone();
            monitor.connect_changed(move |_, _, _, event| {
                if matches!(
                    event,
                    gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                ) {
                    r();
                }
            });
            *self.bookmarks_monitor.borrow_mut() = Some(monitor);
        }

        // Arrastar uma pasta para a barra lateral adiciona aos marcadores;
        // arrastar itens para uma etiqueta põe a etiqueta neles.
        // (Sem DestDefaults::MOTION/HIGHLIGHT: a linha da etiqueta sob o
        // ponteiro é destacada aqui, e não a lista inteira.)
        let targets = [gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 0)];
        self.list.drag_dest_set(
            gtk::DestDefaults::DROP,
            &targets,
            gdk::DragAction::COPY | gdk::DragAction::LINK | gdk::DragAction::MOVE,
        );
        let weak = Rc::downgrade(self);
        self.list.connect_drag_motion(move |list, ctx, _x, y, time| {
            let Some(this) = weak.upgrade() else { return false };
            match this.tag_at_y(y) {
                Some((row, _)) => {
                    list.drag_unhighlight();
                    list.drag_highlight_row(&row);
                    // Etiquetar não move nem copia nada.
                    ctx.drag_status(gdk::DragAction::COPY, time);
                }
                None => {
                    // Marcadores: a lista inteira destacada, como antes.
                    list.drag_unhighlight_row();
                    list.drag_highlight();
                    ctx.drag_status(ctx.suggested_action(), time);
                }
            }
            true
        });
        self.list.connect_drag_leave(|list, _, _| {
            list.drag_unhighlight_row();
            list.drag_unhighlight();
        });
        let weak = Rc::downgrade(self);
        self.list
            .connect_drag_data_received(move |_, _ctx, _x, y, data, _info, _time| {
                let Some(this) = weak.upgrade() else { return };
                if let Some((_, name)) = this.tag_at_y(y) {
                    // Mesma regra do menu: itens de Recentes, da Lixeira,
                    // discos... não recebem etiquetas.
                    if let Some(Some(refusal)) = crate::dnd::internal_refusal(crate::location::Op::Tags) {
                        util::show_info(this.parent_window().as_ref(), tr!("Não é possível soltar aqui"), crate::location::reason(refusal));
                        return;
                    }
                    let files: Vec<gio::File> = data.uris().iter().map(|u| gio::File::for_uri(u)).collect();
                    crate::tags::add_to(this.parent_window().as_ref(), &files, &name);
                    return;
                }
                let mut changed = false;
                for uri in data.uris() {
                    let file = gio::File::for_uri(&uri);
                    let is_dir = file.query_file_type(
                        gio::FileQueryInfoFlags::NONE,
                        gio::Cancellable::NONE,
                    ) == gio::FileType::Directory;
                    if is_dir && add_bookmark(&uri) {
                        changed = true;
                    }
                }
                if changed {
                    this.rebuild();
                }
            });
    }

    fn activate_index(&self, index: i32) {
        let target = {
            let targets = self.targets.borrow();
            match targets.get(index as usize) {
                Some(t) => t.clone(),
                None => return,
            }
        };
        match target {
            Target::Header => {}
            Target::Location(file) | Target::Bookmark(file, _) => self.emit_open(file),
            Target::Volume(volume) => self.mount_and_open(volume),
            Target::Tag(name) => {
                let cb = self.on_tag.borrow().clone();
                if let Some(cb) = cb {
                    cb(name);
                }
            }
            Target::ManageTags => util::activate_action(&self.list, "manage-tags", None),
        }
    }

    fn parent_window(&self) -> Option<gtk::Window> {
        self.widget
            .toplevel()
            .and_then(|w| w.downcast::<gtk::Window>().ok())
    }

    /// Menu de contexto de uma linha: abrir, abrir numa aba nova e, conforme
    /// o tipo, renomear/remover o marcador ou ejetar o dispositivo.
    fn popup_menu(&self, row: &gtk::ListBoxRow, target: Target, event: &gdk::EventButton) {
        let menu = gtk::Menu::new();
        let weak = self.me.clone();
        match &target {
            Target::Location(_) | Target::Bookmark(..) | Target::Volume(_) => {
                let open = gtk::MenuItem::with_label(tr!("Abrir"));
                let index = row.index();
                let w = weak.clone();
                open.connect_activate(move |_| {
                    if let Some(this) = w.upgrade() {
                        this.activate_index(index);
                    }
                });
                menu.append(&open);
            }
            _ => return,
        }
        if let Some(file) = target.place() {
            let new_tab = gtk::MenuItem::with_label(tr!("Abrir em nova aba"));
            let uri = file.uri().to_string();
            let list = self.list.clone();
            new_tab.connect_activate(move |_| {
                util::activate_action(&list, "open-in-new-tab", Some(&uri.to_variant()));
            });
            menu.append(&new_tab);
        }
        if let Target::Bookmark(_, uri) = &target {
            menu.append(&gtk::SeparatorMenuItem::new());
            let rename = gtk::MenuItem::with_label(tr!("Renomear…"));
            let (w, r, u) = (weak.clone(), row.clone(), uri.clone());
            rename.connect_activate(move |_| {
                if let Some(this) = w.upgrade() {
                    this.rename_popover(&r, &u);
                }
            });
            menu.append(&rename);
            let remove = gtk::MenuItem::with_label(tr!("Remover dos marcadores"));
            let (w, u) = (weak.clone(), uri.clone());
            remove.connect_activate(move |_| {
                if let Some(this) = w.upgrade() {
                    this.remove_bookmark(&u);
                }
            });
            menu.append(&remove);
        }
        if let Some(mount) = target.place().and_then(|f| self.ejectable_mount(f)) {
            menu.append(&gtk::SeparatorMenuItem::new());
            let eject = gtk::MenuItem::with_label(tr!("Ejetar"));
            let w = weak.clone();
            eject.connect_activate(move |_| {
                if let Some(this) = w.upgrade() {
                    this.eject(mount.clone());
                }
            });
            menu.append(&eject);
        }
        menu.show_all();
        crate::item_view::trim_left_margin(&menu);
        menu.set_attach_widget(Some(&self.list));
        menu.popup_at_pointer(Some(event));
    }

    /// O dispositivo montado cuja raiz é `file`, se der para ejetá-lo.
    fn ejectable_mount(&self, file: &gio::File) -> Option<gio::Mount> {
        self.volume_monitor.mounts().into_iter().find(|m| {
            !m.is_shadowed() && (m.can_eject() || m.can_unmount()) && m.root().equal(file)
        })
    }

    /// Põe a pasta nos marcadores (paleta de comandos).
    pub fn add_folder(self: &Rc<Self>, folder: &gio::File) {
        if !add_bookmark(&folder.uri()) {
            util::show_error(self.parent_window().as_ref(), tr!("Não foi possível adicionar o marcador"), "");
        }
        self.rebuild();
    }

    pub fn remove_bookmark(self: &Rc<Self>, uri: &str) {
        if let Err(err) = edit_bookmarks(|text| without_bookmark(text, uri)) {
            util::show_error(self.parent_window().as_ref(), tr!("Não foi possível remover o marcador"), &err.to_string());
        }
        self.rebuild();
    }

    /// Campo num balão sob a linha para dar outro nome ao marcador. Nome
    /// vazio volta ao nome da pasta.
    fn rename_popover(&self, row: &gtk::ListBoxRow, uri: &str) {
        let popover = gtk::Popover::new(Some(&self.list));
        popover.set_pointing_to(&row.allocation());
        popover.set_position(gtk::PositionType::Bottom);
        let entry = gtk::Entry::new();
        let current = read_bookmarks()
            .into_iter()
            .find(|(u, _)| u == uri)
            .map(|(u, label)| label.unwrap_or_else(|| util::friendly_dir_name(&gio::File::for_uri(&u))))
            .unwrap_or_default();
        entry.set_text(&current);
        entry.set_width_chars(24);
        entry.set_margin_top(6);
        entry.set_margin_bottom(6);
        entry.set_margin_start(6);
        entry.set_margin_end(6);
        popover.add(&entry);

        let weak = self.me.clone();
        let p = popover.clone();
        let uri = uri.to_string();
        entry.connect_activate(move |e| {
            let name = e.text().trim().to_string();
            p.popdown();
            let Some(this) = weak.upgrade() else { return };
            let default = util::friendly_dir_name(&gio::File::for_uri(&uri));
            let label = (!name.is_empty() && name != default).then_some(name.as_str());
            if let Err(err) = edit_bookmarks(|text| with_label(text, &uri, label)) {
                util::show_error(this.parent_window().as_ref(), tr!("Não foi possível renomear o marcador"), &err.to_string());
            }
            this.rebuild();
        });
        popover.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || unsafe { p.destroy() });
        });
        popover.show_all();
        popover.popup();
        entry.grab_focus();
    }

    fn mount_and_open(&self, volume: gio::Volume) {
        let window = self.parent_window();
        let op = gtk::MountOperation::new(window.as_ref());
        let on_open = self.on_open.borrow().clone();
        let name = volume.name().to_string();
        glib::MainContext::default().spawn_local(async move {
            match volume.mount_future(gio::MountMountFlags::NONE, Some(&op)).await {
                Ok(()) => {
                    if let (Some(mount), Some(cb)) = (volume.get_mount(), on_open) {
                        cb(mount.root());
                    }
                }
                Err(err) if err.matches(gio::IOErrorEnum::FailedHandled) => {}
                Err(err) => util::show_error(
                    window.as_ref(),
                    &tr!("Não foi possível montar “{}”", name),
                    err.message(),
                ),
            }
        });
    }

    fn eject(&self, mount: gio::Mount) {
        let window = self.parent_window();
        let op = gtk::MountOperation::new(window.as_ref());
        let name = mount.name().to_string();
        glib::MainContext::default().spawn_local(async move {
            let result = if mount.can_eject() {
                mount
                    .eject_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op))
                    .await
            } else {
                mount
                    .unmount_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op))
                    .await
            };
            if let Err(err) = result {
                if !err.matches(gio::IOErrorEnum::FailedHandled) {
                    util::show_error(
                        window.as_ref(),
                        &tr!("Não foi possível ejetar “{}”", name),
                        err.message(),
                    );
                }
            }
        });
    }

    /// Reconstrói a lista inteira (é pequena, então é simples e rápido).
    pub fn rebuild(self: &Rc<Self>) {
        for child in self.list.children() {
            self.list.remove(&child);
        }
        self.targets.borrow_mut().clear();
        self.rows.borrow_mut().clear();

        // ---- Locais (fixos) ----
        self.add_header(n_!("Locais"), true);
        // Arquivos usados ultimamente (o Linux guarda essa lista: recent:///).
        self.add_location(
            "document-open-recent-symbolic",
            tr!("Recentes"),
            gio::File::for_uri("recent:///"),
            None,
        );
        let mut seen: Vec<PathBuf> = Vec::new();
        for (path, icon, label) in fixed_places() {
            self.add_location(icon, label, gio::File::for_path(&path), None);
            seen.push(path);
        }

        // ---- Marcadores ----
        // Os do GTK (~/.config/gtk-3.0/bookmarks), os mesmos do Nemo. Os que
        // repetem um local fixo (ex.: Documentos) não aparecem de novo.
        let mut bookmarks = Vec::new();
        for (uri, label) in read_bookmarks() {
            let file = gio::File::for_uri(&uri);
            if uri.is_empty() {
                continue;
            }
            if let Some(path) = file.path() {
                if seen.contains(&path) {
                    continue;
                }
                seen.push(path);
            }
            let label = label.unwrap_or_else(|| util::friendly_dir_name(&file));
            bookmarks.push((file, uri, label));
        }
        if !bookmarks.is_empty() {
            self.add_header(n_!("Marcadores"), false);
            for (file, uri, label) in bookmarks {
                let icon = if file.is_native() {
                    "folder-symbolic"
                } else {
                    "folder-remote-symbolic"
                };
                let icon: gio::Icon = gio::ThemedIcon::new(icon).upcast();
                self.add_row(icon_image(&icon), &label, Target::Bookmark(file, uri), None);
            }
        }

        // ---- Dispositivos ----
        self.add_header(n_!("Dispositivos"), false);
        self.add_location(
            "drive-harddisk-symbolic",
            tr!("Sistema de arquivos"),
            gio::File::for_path("/"),
            None,
        );

        for volume in self.volume_monitor.volumes() {
            let icon = volume.symbolic_icon();
            let name = volume.name().to_string();
            match volume.get_mount() {
                Some(mount) => {
                    if mount.is_shadowed() {
                        continue;
                    }
                    let ejectable = mount.can_eject() || mount.can_unmount();
                    self.add_row(
                        icon_image(&icon),
                        &name,
                        Target::Location(mount.root()),
                        ejectable.then_some(mount),
                    );
                }
                None => {
                    if volume.can_mount() {
                        self.add_row(icon_image(&icon), &name, Target::Volume(volume.clone()), None);
                    }
                }
            }
        }

        // Montagens sem volume (ex.: compartilhamentos de rede).
        for mount in self.volume_monitor.mounts() {
            if mount.volume().is_some() || mount.is_shadowed() {
                continue;
            }
            let ejectable = mount.can_eject() || mount.can_unmount();
            self.add_row(
                icon_image(&mount.symbolic_icon()),
                &mount.name(),
                Target::Location(mount.root()),
                ejectable.then_some(mount.clone()),
            );
        }

        // ---- Lixeira ----
        self.add_header(n_!("Lixeira"), false);
        self.add_location("user-trash-symbolic", tr!("Lixeira"), gio::File::for_uri("trash:///"), None);

        // ---- Etiquetas ----
        self.add_header(n_!("Etiquetas"), false);
        let scale = self.widget.scale_factor();
        for tag in crate::tags::all() {
            let dot = crate::tags::dot_surface(tag.color, 16, scale, (0.55, 0.55, 0.58));
            self.add_row(gtk::Image::from_surface(dot.as_ref()), &tag.name, Target::Tag(tag.name.clone()), None);
        }
        let manage = gtk::Image::from_icon_name(Some("view-more-horizontal-symbolic"), gtk::IconSize::Menu);
        self.add_row(manage, tr!("Todas as etiquetas…"), Target::ManageTags, None);

        self.list.show_all();
        self.apply_collapsed();
        let location = self.location.borrow().clone();
        if let Some(location) = location {
            self.set_location(&location);
        }
    }

    /// Destaca o item da barra lateral que corresponde à pasta aberta: o mais
    /// específico que a contém (em ~/Documentos/Projetos, "Documentos").
    pub fn set_location(&self, file: &gio::File) {
        *self.location.borrow_mut() = Some(file.clone());
        let targets = self.targets.borrow();
        let mut best: Option<(usize, usize)> = None; // (índice, tamanho da URI)
        for (i, target) in targets.iter().enumerate() {
            if let Some(place) = target.place() {
                if file.equal(place) || file.has_prefix(place) {
                    let len = place.uri().len();
                    if best.map(|(_, l)| len > l).unwrap_or(true) {
                        best = Some((i, len));
                    }
                }
            }
        }
        drop(targets);
        self.selecting.set(true);
        match best.and_then(|(i, _)| self.list.row_at_index(i as i32)) {
            Some(row) if row.is_visible() => self.list.select_row(Some(&row)),
            _ => self.list.unselect_all(),
        }
        self.selecting.set(false);
    }

    fn apply_collapsed(&self) {
        let collapsed = self.collapsed.borrow();
        for (row, section) in self.rows.borrow().iter() {
            let hide = collapsed.contains(section);
            row.set_no_show_all(hide);
            row.set_visible(!hide);
        }
    }

    fn toggle_section(&self, section: &str, button: &gtk::Button) {
        let now_collapsed = {
            let mut collapsed = self.collapsed.borrow_mut();
            if !collapsed.remove(section) {
                collapsed.insert(section.to_string());
                true
            } else {
                false
            }
        };
        button.set_label(if now_collapsed { tr!("Mostrar") } else { tr!("Ocultar") });
        self.apply_collapsed();
        let list: Vec<String> = self.collapsed.borrow().iter().cloned().collect();
        settings::save_collapsed_sections(&list);
        let location = self.location.borrow().clone();
        if let Some(location) = location {
            self.set_location(&location);
        }
    }

    /// Título de seção. Ao passar o mouse aparece "Ocultar"/"Mostrar".
    /// `title` é o nome em português, que também identifica a seção nas
    /// preferências (seções recolhidas); na tela aparece traduzido.
    fn add_header(&self, title: &str, first: bool) {
        *self.current_section.borrow_mut() = title.to_string();
        let label = gtk::Label::new(None);
        label.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(crate::i18n::tr(title))));
        label.set_xalign(0.0);
        label.style_context().add_class("dim-label");

        let collapsed = self.collapsed.borrow().contains(title);
        let toggle = gtk::Button::with_label(if collapsed { tr!("Mostrar") } else { tr!("Ocultar") });
        toggle.set_relief(gtk::ReliefStyle::None);
        toggle.set_focus_on_click(false);
        toggle.style_context().add_class("dim-label");
        toggle.set_opacity(0.0);
        let weak = self.me.clone();
        let section = title.to_string();
        toggle.connect_clicked(move |b| {
            if let Some(this) = weak.upgrade() {
                this.toggle_section(&section, b);
            }
        });

        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        hbox.set_margin_start(10);
        hbox.set_margin_end(4);
        hbox.set_margin_top(if first { 4 } else { 10 });
        hbox.pack_start(&label, true, true, 0);
        hbox.pack_end(&toggle, false, false, 0);

        // Mostra o botão só com o mouse em cima.
        let hover = gtk::EventBox::new();
        hover.set_visible_window(false);
        hover.add_events(gdk::EventMask::ENTER_NOTIFY_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
        hover.add(&hbox);
        let t = toggle.clone();
        hover.connect_enter_notify_event(move |_, _| {
            t.set_opacity(1.0);
            glib::Propagation::Proceed
        });
        let t = toggle.clone();
        hover.connect_leave_notify_event(move |_, e| {
            if e.detail() != gdk::NotifyType::Inferior {
                t.set_opacity(0.0);
            }
            glib::Propagation::Proceed
        });

        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        row.set_can_focus(false);
        row.add(&hover);
        self.list.add(&row);
        self.targets.borrow_mut().push(Target::Header);
    }

    fn add_location(&self, icon_name: &str, label: &str, file: gio::File, eject: Option<gio::Mount>) {
        let icon: gio::Icon = gio::ThemedIcon::new(icon_name).upcast();
        self.add_row(icon_image(&icon), label, Target::Location(file), eject);
    }

    fn add_row(&self, image: gtk::Image, label: &str, target: Target, eject: Option<gio::Mount>) {
        let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        hbox.set_margin_start(12);
        hbox.set_margin_end(6);
        hbox.set_margin_top(3);
        hbox.set_margin_bottom(3);

        hbox.pack_start(&image, false, false, 0);

        let text = gtk::Label::new(Some(label));
        text.set_xalign(0.0);
        text.set_ellipsize(pango::EllipsizeMode::End);
        text.set_tooltip_text(Some(label));
        hbox.pack_start(&text, true, true, 0);

        // O botão de ejetar fica por cima da linha (num Overlay), e não
        // dentro dela: o tamanho mínimo dos botões do tema é mais alto que a
        // linha e deixava os dispositivos mais altos que os outros itens.
        // A linha só reserva a largura do botão, para o nome não passar por
        // baixo dele.
        let overlay = gtk::Overlay::new();
        overlay.add(&hbox);
        if let Some(mount) = eject {
            let button = gtk::Button::from_icon_name(Some("media-eject-symbolic"), gtk::IconSize::Menu);
            button.set_relief(gtk::ReliefStyle::None);
            button.set_tooltip_text(Some(tr!("Ejetar")));
            button.set_focus_on_click(false);
            button.set_halign(gtk::Align::End);
            button.set_valign(gtk::Align::Center);
            button.set_margin_end(2);
            let weak: Weak<Sidebar> = self.me.clone();
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.eject(mount.clone());
                }
            });
            let (_, width) = button.preferred_width();
            hbox.set_margin_end(2 + width);
            overlay.add_overlay(&button);
        }

        let row = gtk::ListBoxRow::new();
        row.add(&overlay);
        self.list.add(&row);
        self.targets.borrow_mut().push(target);
        let section = self.current_section.borrow().clone();
        self.rows.borrow_mut().push((row, section));
    }
}

/// Pasta pessoal e pastas especiais (Documentos, Downloads...) que
/// existem: os itens fixos de "Locais", sem repetição.
fn fixed_places() -> Vec<(PathBuf, &'static str, &'static str)> {
    let home = glib::home_dir();
    let mut places = vec![(home.clone(), "user-home-symbolic", tr!("Pasta pessoal"))];
    let specials = [
        (glib::UserDirectory::Desktop, "user-desktop-symbolic", tr!("Área de trabalho")),
        (glib::UserDirectory::Documents, "folder-documents-symbolic", tr!("Documentos")),
        (glib::UserDirectory::Downloads, "folder-download-symbolic", tr!("Downloads")),
        (glib::UserDirectory::Pictures, "folder-pictures-symbolic", tr!("Imagens")),
        (glib::UserDirectory::Music, "folder-music-symbolic", tr!("Músicas")),
        (glib::UserDirectory::Videos, "folder-videos-symbolic", tr!("Vídeos")),
    ];
    for (kind, icon, label) in specials {
        if let Some(path) = glib::user_special_dir(kind) {
            if path != home && path.is_dir() && !places.iter().any(|(p, _, _)| *p == path) {
                places.push((path, icon, label));
            }
        }
    }
    places
}

/// A pasta em relação aos marcadores (para a paleta de comandos).
pub enum Mark {
    /// Já está em "Locais"; não faz sentido marcar nem desmarcar.
    Fixed,
    /// Está nos marcadores, com esta URI no arquivo.
    Marked(String),
    NotMarked,
}

pub fn mark_of(folder: &gio::File) -> Mark {
    if let Some(path) = folder.path() {
        if fixed_places().iter().any(|(p, _, _)| *p == path) {
            return Mark::Fixed;
        }
    }
    read_bookmarks()
        .into_iter()
        .find(|(uri, _)| !uri.is_empty() && gio::File::for_uri(uri).equal(folder))
        .map(|(uri, _)| Mark::Marked(uri))
        .unwrap_or(Mark::NotMarked)
}

/// Seções recolhidas salvas. A seção "Favoritos" passou a se chamar
/// "Locais": quem a tinha recolhido continua com ela recolhida.
fn load_collapsed() -> HashSet<String> {
    let mut collapsed: HashSet<String> = settings::load_collapsed_sections().into_iter().collect();
    if collapsed.remove("Favoritos") {
        collapsed.insert("Locais".to_string());
        let list: Vec<String> = collapsed.iter().cloned().collect();
        settings::save_collapsed_sections(&list);
    }
    collapsed
}

/// Ícone do tema no tamanho das linhas.
fn icon_image(icon: &impl IsA<gio::Icon>) -> gtk::Image {
    gtk::Image::from_gicon(icon, gtk::IconSize::Menu)
}

/// Lê ~/.config/gtk-3.0/bookmarks. Cada linha: "uri [rótulo opcional]".
fn read_bookmarks() -> Vec<(String, Option<String>)> {
    let Ok(text) = std::fs::read_to_string(bookmarks_path()) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| match line.split_once(' ') {
            Some((uri, label)) if !label.trim().is_empty() => {
                (uri.to_string(), Some(label.trim().to_string()))
            }
            _ => (line.trim().to_string(), None),
        })
        .collect()
}

/// Acrescenta uma pasta ao arquivo de marcadores do GTK. Retorna `true` se
/// adicionou (ou `false` se já existia).
fn add_bookmark(uri: &str) -> bool {
    if read_bookmarks().iter().any(|(u, _)| u == uri) {
        return false;
    }
    edit_bookmarks(|text| {
        let mut text = text.to_string();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(uri);
        text.push('\n');
        Some(text)
    })
    .is_ok()
}

/// Relê o arquivo de marcadores (o Nemo pode ter mexido nele), aplica
/// `change` e grava de uma vez (arquivo temporário + rename), para nunca
/// deixar o arquivo pela metade. `change` devolve `None` se nada mudou.
fn edit_bookmarks(change: impl FnOnce(&str) -> Option<String>) -> std::io::Result<()> {
    let path = bookmarks_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let Some(new_text) = change(&text) else { return Ok(()) };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("colunas-{}", std::process::id()));
    std::fs::write(&tmp, new_text)?;
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A URI de uma linha do arquivo de marcadores ("uri [rótulo]").
fn line_uri(line: &str) -> &str {
    line.trim().split(' ').next().unwrap_or("")
}

/// O texto do arquivo sem a linha do marcador `uri`; as demais linhas
/// ficam exatamente como estavam. `None` se ele não estava lá.
fn without_bookmark(text: &str, uri: &str) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line_uri(line) == uri {
            found = true;
        } else {
            out.push_str(line);
        }
    }
    found.then_some(out)
}

/// O texto do arquivo com o marcador `uri` usando o rótulo `label`
/// (`None`: sem rótulo, mostra o nome da pasta).
fn with_label(text: &str, uri: &str, label: Option<&str>) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if !found && line_uri(line) == uri {
            found = true;
            out.push_str(uri);
            if let Some(label) = label {
                out.push(' ');
                out.push_str(label);
            }
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    found.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "file:///home/u/Documentos Documentos\nsmb://10.0.0.4/tmp$/ tmp$ em 10.0.0.4\nfile:///home/u/Downloads/tmp\n";

    #[test]
    fn remove_so_a_linha_certa() {
        let out = without_bookmark(FILE, "smb://10.0.0.4/tmp$/").unwrap();
        assert_eq!(out, "file:///home/u/Documentos Documentos\nfile:///home/u/Downloads/tmp\n");
        // Prefixo de outra URI não conta.
        assert!(without_bookmark(FILE, "file:///home/u/Downloads").is_none());
        // Última linha sem \n no fim.
        let out = without_bookmark("file:///a\nfile:///b", "file:///b").unwrap();
        assert_eq!(out, "file:///a\n");
    }

    #[test]
    fn renomeia_e_tira_rotulo() {
        let out = with_label(FILE, "file:///home/u/Downloads/tmp", Some("Temporários")).unwrap();
        assert!(out.ends_with("file:///home/u/Downloads/tmp Temporários\n"));
        assert!(out.starts_with("file:///home/u/Documentos Documentos\nsmb://"));
        let out = with_label(FILE, "file:///home/u/Documentos", None).unwrap();
        assert!(out.starts_with("file:///home/u/Documentos\nsmb://"));
        assert!(with_label(FILE, "file:///nada", Some("x")).is_none());
    }
}
