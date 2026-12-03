//! Janela de propriedades (Ctrl+I): ícone, nome, tipo, tamanho (pastas são somadas em segundo plano),
//! local, datas, permissões (que o dono pode mudar, em permissions.rs) e o aplicativo padrão. Para arquivos, há ainda as somas de verificação
//! (MD5, SHA-1, SHA-256), calculadas só quando a seção é aberta, e um campo para conferir um hash.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::thumbnails;
use crate::util;

const ATTRS: &str = "standard::*,time::*,unix::*,owner::*,access::*,thumbnail::path";

pub fn show(parent: Option<&gtk::Window>, file: &gio::File) {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&tr!("Informações de “{}”", util::friendly_dir_name(file)));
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

    // Hashes só são calculados ao abrir a seção: ler um arquivo de vários GB a cada Ctrl+I seria caro.
    let checksums = gtk::Expander::new(Some(tr!("Somas de verificação")));

    // Botão discreto no canto do cabeçalho que copia tudo o que a janela mostra.
    let copy = {
        let (name, grid, checksums) = (name.downgrade(), grid.downgrade(), checksums.downgrade());
        crate::preview::copy_button(move || {
            Some(info_text(&name.upgrade()?, &grid.upgrade()?, &checksums.upgrade()?))
        })
    };
    copy.set_valign(gtk::Align::Start);
    header.pack_end(&copy, false, false, 0);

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
    let kind = add(tr!("Tipo"));
    let size = add(tr!("Tamanho"));
    let location = add(tr!("Local"));
    let created = add(tr!("Criado em"));
    let modified = add(tr!("Modificado em"));
    let accessed = add(tr!("Acessado em"));
    let owner = add(tr!("Dono"));
    let permissions = add(tr!("Você pode"));
    let open_with = add(tr!("Abre com"));
    // Etiquetas (com "Editar…" na linha de baixo).
    if crate::tags_dialog::wants_row(file) {
        let value = add(tr!("Etiquetas"));
        crate::tags_dialog::attach_row(&grid, row - 1, &value, file);
    }

    // Permissões: montada quando as informações chegam (oculta se o local não tiver).
    let perms = gtk::Expander::new(Some(tr!("Permissões")));
    perms.set_no_show_all(true);
    vbox.pack_start(&perms, false, false, 0);

    checksums.set_no_show_all(true);
    vbox.pack_start(&checksums, false, false, 0);

    let close = gtk::Button::with_label(tr!("Fechar"));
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
        permissions.set_text(crate::permissions::access_text(&info));
        // Depois de mudar as permissões, a linha "Você pode" é relida.
        let refresh = {
            let (file, permissions) = (file.clone(), permissions.downgrade());
            move || {
                let (file, permissions) = (file.clone(), permissions.clone());
                glib::MainContext::default().spawn_local(async move {
                    let attrs = "access::can-read,access::can-write";
                    let Ok(info) = file.query_info_future(attrs, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT).await
                    else {
                        return;
                    };
                    if let Some(label) = permissions.upgrade() {
                        label.set_text(crate::permissions::access_text(&info));
                    }
                });
            }
        };
        crate::permissions::setup(&perms, file.clone(), &info, refresh);

        let is_dir = info.file_type() == gio::FileType::Directory;
        if is_dir {
            open_with.set_text("—");
            size.set_text(tr!("Calculando…"));
            compute_folder_size(file.clone(), size.clone());
        } else {
            let bytes = info.size().max(0) as u64;
            if bytes >= 1000 {
                size.set_text(&tr!("{} ({} bytes)", util::format_size(bytes), group_thousands(bytes)));
            } else {
                size.set_text(&util::format_size(bytes));
            }
            if let Some(ct) = util::content_type(&info) {
                let app = gio::AppInfo::default_for_type(&ct, false);
                open_with.set_text(&app.map(|a| a.display_name().to_string()).unwrap_or_else(|| "—".into()));
            }
            if info.file_type() == gio::FileType::Regular {
                setup_checksums(&checksums, file.clone(), bytes);
            }
            if let Some(pb) = thumbnails::preview_pixbuf(file.clone(), info.clone(), 64).await {
                image.set_from_pixbuf(Some(&pb));
            }
        }
    });
}

/// Texto copiado pelo botão do cabeçalho: nome, uma linha "Chave: valor" por
/// informação e, se já calculadas, as somas de verificação.
fn info_text(name: &gtk::Label, grid: &gtk::Grid, checksums: &gtk::Expander) -> String {
    let mut out = name.text().to_string();
    crate::preview::push_grid_rows(&mut out, grid);
    let sums_grid = checksums
        .child()
        .and_then(|c| c.downcast::<gtk::Box>().ok())
        .and_then(|b| b.children().into_iter().find_map(|w| w.downcast::<gtk::Grid>().ok()));
    if let Some(sums_grid) = sums_grid {
        let mut sums = String::new();
        crate::preview::push_grid_rows(&mut sums, &sums_grid);
        // Antes do cálculo terminar, os valores ainda são "—".
        if !sums.contains(": —") {
            out.push_str(&format!("\n\n{}{sums}", checksums.label().unwrap_or_default()));
        }
    }
    out.push('\n');
    out
}

/// Ordem em que as somas são calculadas; o SHA-512 só serve para o campo "Conferir"
/// (128 caracteres ocupariam linhas demais na janela).
const SUMS: [(glib::ChecksumType, &str); 4] = [
    (glib::ChecksumType::Md5, "MD5"),
    (glib::ChecksumType::Sha1, "SHA-1"),
    (glib::ChecksumType::Sha256, "SHA-256"),
    (glib::ChecksumType::Sha512, "SHA-512"),
];
const SHOWN_SUMS: usize = 3;

/// Monta a seção de hashes; a leitura do arquivo começa na primeira vez que ela é aberta.
fn setup_checksums(expander: &gtk::Expander, file: gio::File, total: u64) {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
    vbox.set_margin_top(6);

    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    progress.set_text(Some(tr!("Calculando…")));
    vbox.pack_start(&progress, false, false, 0);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(4);
    let mut values = Vec::new();
    for (row, (_, title)) in SUMS.iter().take(SHOWN_SUMS).enumerate() {
        let key = gtk::Label::new(Some(title));
        key.style_context().add_class("dim-label");
        key.set_xalign(1.0);
        key.set_valign(gtk::Align::Start);
        let value = gtk::Label::new(Some("—"));
        value.set_xalign(0.0);
        value.set_hexpand(true);
        value.set_line_wrap(true);
        value.set_line_wrap_mode(pango::WrapMode::Char);
        value.set_max_width_chars(32);
        value.set_selectable(true);
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrString::new_family("monospace"));
        value.set_attributes(Some(&attrs));
        let copy = gtk::Button::from_icon_name(Some("edit-copy-symbolic"), gtk::IconSize::Button);
        copy.set_relief(gtk::ReliefStyle::None);
        copy.set_valign(gtk::Align::Start);
        copy.set_tooltip_text(Some(&tr!("Copiar o {}", title)));
        copy.set_sensitive(false);
        let v = value.clone();
        copy.connect_clicked(move |_| {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&v.text());
        });
        grid.attach(&key, 0, row as i32, 1, 1);
        grid.attach(&value, 1, row as i32, 1, 1);
        grid.attach(&copy, 2, row as i32, 1, 1);
        values.push((value, copy));
    }
    vbox.pack_start(&grid, false, false, 0);

    let verify = gtk::Entry::new();
    verify.set_placeholder_text(Some(tr!("Cole aqui o hash publicado para conferir")));
    let verdict = gtk::Label::new(None);
    verdict.set_xalign(0.0);
    verdict.set_no_show_all(true);
    vbox.pack_start(&verify, false, false, 0);
    vbox.pack_start(&verdict, false, false, 0);

    expander.add(&vbox);
    vbox.show_all();
    expander.show();

    // Todas as somas, incluindo o SHA-512; preenchido quando a leitura termina.
    let results: std::rc::Rc<std::cell::RefCell<Option<Vec<String>>>> = Default::default();
    let check = {
        let (results, verify, verdict) = (results.clone(), verify.clone(), verdict.clone());
        move || {
            let wanted: String = verify.text().chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
            if wanted.is_empty() {
                verdict.hide();
                return;
            }
            let markup = match results.borrow().as_ref() {
                None => tr!("Aguardando o cálculo…").to_string(),
                Some(sums) => match sums.iter().position(|s| *s == wanted) {
                    Some(i) => tr!("<span foreground=\"#26a269\"><b>✓ Confere com o {}</b></span>", SUMS[i].1),
                    None => tr!("<span foreground=\"#e01b24\"><b>✗ Não confere com nenhuma soma deste arquivo</b></span>")
                        .to_string(),
                },
            };
            verdict.set_markup(&markup);
            verdict.show();
        }
    };
    {
        let check = check.clone();
        verify.connect_changed(move |_| check());
    }

    let started = std::cell::Cell::new(false);
    expander.connect_expanded_notify(move |exp| {
        if !exp.is_expanded() || started.replace(true) {
            return;
        }
        let read = Arc::new(AtomicU64::new(0));
        let cancellable = gio::Cancellable::new();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let (file, read, c) = (file.clone(), read.clone(), cancellable.clone());
            std::thread::spawn(move || {
                let _ = tx.send(hash_file(&file, &read, &c));
            });
        }
        let c = cancellable.clone();
        exp.connect_destroy(move |_| c.cancel());

        let (progress, values, results, check) = (progress.clone(), values.clone(), results.clone(), check.clone());
        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if cancellable.is_cancelled() {
                        return glib::ControlFlow::Break;
                    }
                    if total > 0 {
                        let fraction = read.load(Ordering::Relaxed) as f64 / total as f64;
                        progress.set_fraction(fraction.min(1.0));
                        progress.set_text(Some(&tr!("Calculando… {}%", format!("{:.0}", fraction.min(1.0) * 100.0))));
                    }
                    glib::ControlFlow::Continue
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                Ok(Ok(sums)) => {
                    progress.hide();
                    for ((value, copy), sum) in values.iter().zip(&sums) {
                        value.set_text(sum);
                        copy.set_sensitive(true);
                    }
                    *results.borrow_mut() = Some(sums);
                    check();
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    progress.set_fraction(0.0);
                    progress.set_text(Some(&tr!("Não foi possível ler: {}", err.message())));
                    glib::ControlFlow::Break
                }
            }
        });
    });
}

/// Lê o arquivo uma única vez e entrega cada bloco a uma thread por soma de `SUMS`: assim o tempo
/// total é o da soma mais lenta (SHA-256), e não a soma de todas (~2,4× mais rápido).
fn hash_file(file: &gio::File, read: &AtomicU64, c: &gio::Cancellable) -> Result<Vec<String>, glib::Error> {
    let stream = file.read(Some(c))?;
    std::thread::scope(|scope| {
        let mut senders = Vec::new();
        let mut workers = Vec::new();
        for (kind, _) in SUMS {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Arc<Vec<u8>>>(4);
            senders.push(tx);
            workers.push(scope.spawn(move || {
                let mut sum = glib::Checksum::new(kind)?;
                for block in rx {
                    sum.update(&block);
                }
                sum.string()
            }));
        }
        loop {
            let mut buf = vec![0u8; 1 << 20];
            let n = stream.read(buf.as_mut_slice(), Some(c))?;
            if n == 0 {
                break;
            }
            buf.truncate(n);
            let block = Arc::new(buf);
            for tx in &senders {
                let _ = tx.send(block.clone());
            }
            read.fetch_add(n as u64, Ordering::Relaxed);
        }
        drop(senders);
        Ok(workers.into_iter().map(|w| w.join().ok().flatten().unwrap_or_default()).collect())
    })
}

fn group_thousands(n: u64) -> String {
    crate::i18n::format_number(n)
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
        let items_text = trn!("{} item", "{} itens", n);
        label.set_text(&tr!("{} em {}", util::format_size(b), format!("{items_text}{suffix}")));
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
