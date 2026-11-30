//! Janela de propriedades (Ctrl+I): ícone, nome, tipo, tamanho (pastas são somadas em segundo plano),
//! local, datas, permissões e o aplicativo padrão.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::thumbnails;
use crate::util;

const ATTRS: &str = "standard::*,time::*,unix::*,owner::*,access::*,thumbnail::path";

pub fn show(parent: Option<&gtk::Window>, file: &gio::File) {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&format!("Informações de “{}”", util::friendly_dir_name(file)));
    window.set_transient_for(parent);
    window.set_type_hint(gdk::WindowTypeHint::Dialog);
    window.set_default_size(380, -1);
    window.set_resizable(false);
    window.set_icon_name(Some("document-properties"));

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
    vbox.set_margin_top(18);
    vbox.set_margin_bottom(18);
    vbox.set_margin_start(18);
    vbox.set_margin_end(18);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let image = gtk::Image::from_icon_name(Some("text-x-generic"), gtk::IconSize::Dialog);
    image.set_pixel_size(64);
    let name = gtk::Label::new(None);
    name.set_xalign(0.0);
    name.set_line_wrap(true);
    name.set_line_wrap_mode(pango::WrapMode::WordChar);
    name.set_selectable(true);
    name.set_max_width_chars(30);
    header.pack_start(&image, false, false, 0);
    header.pack_start(&name, true, true, 0);
    vbox.pack_start(&header, false, false, 0);
    vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(6);
    vbox.pack_start(&grid, false, false, 0);

    let mut row = 0;
    let mut add = |title: &str| {
        let key = gtk::Label::new(Some(title));
        key.style_context().add_class("dim-label");
        key.set_xalign(1.0);
        key.set_valign(gtk::Align::Start);
        let value = gtk::Label::new(Some("—"));
        value.set_xalign(0.0);
        value.set_line_wrap(true);
        value.set_line_wrap_mode(pango::WrapMode::WordChar);
        value.set_max_width_chars(34);
        value.set_selectable(true);
        grid.attach(&key, 0, row, 1, 1);
        grid.attach(&value, 1, row, 1, 1);
        row += 1;
        value
    };
    let kind = add("Tipo");
    let size = add("Tamanho");
    let location = add("Local");
    let created = add("Criado em");
    let modified = add("Modificado em");
    let accessed = add("Acessado em");
    let owner = add("Dono");
    let permissions = add("Você pode");
    let open_with = add("Abre com");

    let close = gtk::Button::with_label("Fechar");
    close.set_halign(gtk::Align::End);
    let w = window.clone();
    close.connect_clicked(move |_| w.close());
    vbox.pack_start(&close, false, false, 6);

    window.add(&vbox);
    window.connect_key_press_event(|w, e| {
        if e.keyval() == gdk::keys::constants::Escape {
            w.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.show_all();

    location.set_text(
        &file
            .parent()
            .map(|p| p.parse_name().to_string())
            .unwrap_or_else(|| "—".to_string()),
    );

    let file = file.clone();
    glib::MainContext::default().spawn_local(async move {
        let info = match file
            .query_info_future(ATTRS, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
            .await
        {
            Ok(info) => info,
            Err(err) => {
                name.set_text(&util::friendly_dir_name(&file));
                kind.set_text(err.message());
                return;
            }
        };
        name.set_markup(&format!(
            "<big><b>{}</b></big>",
            glib::markup_escape_text(info.display_name().as_str())
        ));
        if let Some(icon) = info.icon() {
            image.set_from_gicon(&icon, gtk::IconSize::Dialog);
            image.set_pixel_size(64);
        }
        kind.set_text(&util::type_description(&info));
        let date = |d: Option<glib::DateTime>| d.map(|d| util::format_date(&d)).unwrap_or_else(|| "—".into());
        created.set_text(&date(info.creation_date_time()));
        modified.set_text(&date(info.modification_date_time()));
        accessed.set_text(&date(
            info.has_attribute("time::access")
                .then(|| info.attribute_uint64("time::access"))
                .and_then(|t| glib::DateTime::from_unix_local(t as i64).ok()),
        ));
        let owner_name = info
            .attribute_string("owner::user-real")
            .filter(|s| !s.is_empty())
            .or_else(|| info.attribute_string("owner::user"));
        owner.set_text(owner_name.as_deref().unwrap_or("—"));
        let can_read = info.boolean("access::can-read");
        let can_write = info.boolean("access::can-write");
        permissions.set_text(match (can_read, can_write) {
            (true, true) => "Ler e alterar",
            (true, false) => "Somente ler",
            (false, true) => "Somente alterar",
            (false, false) => "Nada (sem acesso)",
        });

        let is_dir = info.file_type() == gio::FileType::Directory;
        if is_dir {
            open_with.set_text("—");
            size.set_text("Calculando…");
            compute_folder_size(file.clone(), size.clone());
        } else {
            let bytes = info.size().max(0) as u64;
            if bytes >= 1000 {
                size.set_text(&format!("{} ({} bytes)", util::format_size(bytes), group_thousands(bytes)));
            } else {
                size.set_text(&util::format_size(bytes));
            }
            if let Some(ct) = util::content_type(&info) {
                let app = gio::AppInfo::default_for_type(&ct, false);
                open_with.set_text(&app.map(|a| a.display_name().to_string()).unwrap_or_else(|| "—".into()));
            }
            if let Some(pb) = thumbnails::preview_pixbuf(file.clone(), info.clone(), 64).await {
                image.set_from_pixbuf(Some(&pb));
            }
        }
    });
}

fn group_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    out
}

/// Soma o tamanho de uma pasta numa thread, atualizando o texto aos poucos.
fn compute_folder_size(dir: gio::File, label: gtk::Label) {
    let bytes = Arc::new(AtomicU64::new(0));
    let items = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let cancellable = gio::Cancellable::new();
    {
        let (bytes, items, done, c) = (bytes.clone(), items.clone(), done.clone(), cancellable.clone());
        std::thread::spawn(move || {
            walk(&dir, &bytes, &items, &c);
            done.store(true, Ordering::SeqCst);
        });
    }
    // Se a janela fechar, a soma é cancelada.
    let c = cancellable.clone();
    label.connect_destroy(move |_| c.cancel());

    glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
        let b = bytes.load(Ordering::Relaxed);
        let n = items.load(Ordering::Relaxed);
        let finished = done.load(Ordering::SeqCst);
        let suffix = if finished { "" } else { "…" };
        let items_text = if n == 1 { "1 item".to_string() } else { format!("{n} itens") };
        label.set_text(&format!("{} em {items_text}{suffix}", util::format_size(b)));
        if finished || cancellable.is_cancelled() {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn walk(dir: &gio::File, bytes: &AtomicU64, items: &AtomicU64, c: &gio::Cancellable) {
    let Ok(en) = dir.enumerate_children(
        "standard::name,standard::type,standard::size",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        Some(c),
    ) else {
        return;
    };
    while let Ok(Some(info)) = en.next_file(Some(c)) {
        items.fetch_add(1, Ordering::Relaxed);
        if info.file_type() == gio::FileType::Directory {
            walk(&dir.child(info.name()), bytes, items, c);
        } else {
            bytes.fetch_add(info.size().max(0) as u64, Ordering::Relaxed);
        }
    }
}
