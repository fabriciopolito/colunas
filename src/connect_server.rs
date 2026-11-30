//! "Conectar a Servidor" (Ctrl+K): abre compartilhamentos
//! do Windows (smb://), servidores SSH (sftp://), FTP e WebDAV usando o GIO
//! (o mesmo sistema que o Nemo usa). A senha é pedida pela janela padrão do
//! sistema, que pode guardá-la no chaveiro.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::settings;

/// Mostra a janela. Ao conectar, chama `on_connected` com a pasta do servidor.
pub fn show(parent: &gtk::ApplicationWindow, on_connected: impl Fn(gio::File) + 'static) {
    let dialog = gtk::Dialog::with_buttons(
        Some("Conectar a Servidor"),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[("Cancelar", gtk::ResponseType::Cancel), ("Conectar", gtk::ResponseType::Accept)],
    );
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.set_default_size(460, -1);

    let area = dialog.content_area();
    area.set_spacing(8);
    area.set_margin_top(12);
    area.set_margin_bottom(12);
    area.set_margin_start(12);
    area.set_margin_end(12);

    let label = gtk::Label::new(Some("Endereço do servidor:"));
    label.set_xalign(0.0);
    area.pack_start(&label, false, false, 0);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("smb://computador/compartilhamento"));
    entry.set_activates_default(true);
    area.pack_start(&entry, false, false, 0);

    let help = gtk::Label::new(Some(
        "Exemplos: smb://computador/pasta (Windows), sftp://usuario@servidor (SSH), \
         ftp://servidor, dav://servidor/pasta",
    ));
    help.set_xalign(0.0);
    help.set_line_wrap(true);
    help.style_context().add_class("dim-label");
    area.pack_start(&help, false, false, 0);

    // Servidores usados antes.
    let recent = settings::load_recent_servers();
    if !recent.is_empty() {
        let title = gtk::Label::new(None);
        title.set_markup("<b>Servidores recentes</b>");
        title.set_xalign(0.0);
        title.set_margin_top(8);
        area.pack_start(&title, false, false, 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let frame = gtk::Frame::new(None);
        frame.add(&list);
        for uri in &recent {
            let row = gtk::Label::new(Some(uri));
            row.set_xalign(0.0);
            row.set_margin_start(8);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            list.add(&row);
        }
        let e = entry.clone();
        let r = recent.clone();
        list.connect_row_selected(move |_, row| {
            if let Some(row) = row {
                if let Some(uri) = r.get(row.index() as usize) {
                    e.set_text(uri);
                }
            }
        });
        let d = dialog.clone();
        list.connect_row_activated(move |_, _| d.response(gtk::ResponseType::Accept));
        area.pack_start(&frame, false, false, 0);
    }

    // "Conectando…" e mensagens de erro.
    let status_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let spinner = gtk::Spinner::new();
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_line_wrap(true);
    status_box.pack_start(&spinner, false, false, 0);
    status_box.pack_start(&status, true, true, 0);
    area.pack_start(&status_box, false, false, 4);

    let on_connected = Rc::new(on_connected);
    dialog.connect_response(move |d, response| {
        if response != gtk::ResponseType::Accept {
            d.close();
            return;
        }
        let text = entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        // Sem "protocolo://", supõe compartilhamento do Windows (smb).
        let uri = if text.contains("://") { text } else { format!("smb://{text}") };
        let file = gio::File::for_uri(&uri);
        let op = gtk::MountOperation::new(Some(d));

        spinner.start();
        status.set_text("Conectando…");
        d.set_response_sensitive(gtk::ResponseType::Accept, false);

        let (d, spinner, status, on_connected) = (d.clone(), spinner.clone(), status.clone(), on_connected.clone());
        glib::MainContext::default().spawn_local(async move {
            let result = file
                .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
                .await;
            spinner.stop();
            d.set_response_sensitive(gtk::ResponseType::Accept, true);
            match result {
                Ok(()) => {}
                Err(e) if e.matches(gio::IOErrorEnum::AlreadyMounted) => {}
                Err(e) if e.matches(gio::IOErrorEnum::FailedHandled) => {
                    status.set_text(""); // o usuário cancelou a senha
                    return;
                }
                Err(e) => {
                    status.set_text(&format!("Não foi possível conectar: {}", e.message()));
                    return;
                }
            }
            settings::add_recent_server(&uri);
            d.close();
            on_connected(file);
        });
    });
    dialog.show_all();
}
