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
    /// Um volume ainda não montado (ex.: pendrive) — monta ao clicar.
    Volume(gio::Volume),
    /// Uma etiqueta: mostra os itens que a têm. Arrastar arquivos para ela
    /// põe a etiqueta neles.
    Tag(String),
    /// "Todas as etiquetas…": abre o gerenciador.
    ManageTags,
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
        let weak = Rc::downgrade(self);
        self.list.connect_button_press_event(move |list, event| {
            if event.button() != 2 {
                return glib::Propagation::Proceed;
            }
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            let Some(row) = list.row_at_y(event.position().1 as i32) else {
                return glib::Propagation::Proceed;
            };
            let target = this.targets.borrow().get(row.index() as usize).cloned();
            if let Some(Target::Location(file)) = target {
                util::activate_action(list, "open-in-new-tab", Some(&file.uri().to_string().to_variant()));
            }
            glib::Propagation::Stop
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
            Target::Location(file) => self.emit_open(file),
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
        let home = glib::home_dir();
        let mut seen: Vec<PathBuf> = Vec::new();
        // Arquivos usados ultimamente (o Linux guarda essa lista: recent:///).
        self.add_location(
            "document-open-recent-symbolic",
            tr!("Recentes"),
            gio::File::for_uri("recent:///"),
            None,
        );
        self.add_location("user-home-symbolic", tr!("Pasta pessoal"), gio::File::for_path(&home), None);
        seen.push(home.clone());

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
                if path != home && path.is_dir() && !seen.contains(&path) {
                    self.add_location(icon, label, gio::File::for_path(&path), None);
                    seen.push(path);
                }
            }
        }

        // ---- Marcadores ----
        // Os do GTK (~/.config/gtk-3.0/bookmarks), os mesmos do Nemo. Os que
        // repetem um local fixo (ex.: Documentos) não aparecem de novo.
        let mut bookmarks = Vec::new();
        for (uri, label) in read_bookmarks() {
            let file = gio::File::for_uri(&uri);
            if let Some(path) = file.path() {
                if seen.contains(&path) {
                    continue;
                }
                seen.push(path);
            }
            let label = label.unwrap_or_else(|| util::friendly_dir_name(&file));
            bookmarks.push((file, label));
        }
        if !bookmarks.is_empty() {
            self.add_header(n_!("Marcadores"), false);
            for (file, label) in bookmarks {
                let icon = if file.is_native() {
                    "folder-symbolic"
                } else {
                    "folder-remote-symbolic"
                };
                self.add_location(icon, &label, file, None);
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
            if let Target::Location(place) = target {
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
    let path = bookmarks_path();
    let existing = read_bookmarks();
    if existing.iter().any(|(u, _)| u == uri) {
        return false;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(uri);
    text.push('\n');
    std::fs::write(&path, text).is_ok()
}
