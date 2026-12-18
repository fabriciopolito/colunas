//! Painel de pré-visualização que aparece na última coluna quando um arquivo
//! é selecionado: miniatura grande ou trecho de texto, nome,
//! tipo, tamanho e datas.

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::thumbnails;
use crate::util;

const PREVIEW_SIZE: i32 = 256;
const TEXT_SNIPPET_BYTES: usize = 32 * 1024;
const TEXT_SNIPPET_LINES: usize = 400;
/// Altura do trecho de texto antes da primeira conta de espaço.
const TEXT_START_HEIGHT: i32 = 240;
/// O trecho de texto encolhe para as informações caberem, até mais ou
/// menos duas linhas; abaixo disso o painel inteiro rola.
const TEXT_MIN_HEIGHT: i32 = 48;
/// Margens de cima e de baixo do conteúdo do painel.
const CONTENT_MARGIN: i32 = 18;

/// Cria o painel. Os dados mais lentos (tipo exato, miniatura, texto) são
/// carregados de forma assíncrona e preenchidos quando chegam.
pub fn build(file: &gio::File, fast_info: &gio::FileInfo) -> gtk::Widget {
    build_panel(file, fast_info, true)
}

/// O mesmo painel, sem o botão "Editar arquivo" (Quick Look).
pub fn build_readonly(file: &gio::File, fast_info: &gio::FileInfo) -> gtk::Widget {
    build_panel(file, fast_info, false)
}

fn build_panel(file: &gio::File, fast_info: &gio::FileInfo, editable: bool) -> gtk::Widget {
    // computer:/// e seus discos painel próprio (tipo e tamanho)
    if file.uri() == COMPUTER_URI {
        return build_computer_root();
    }
    if is_computer_item(file) {
        let name = fast_info.display_name().to_string();
        return build_computer(Some(file), fast_info.icon(), &name);
    }
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_shadow_type(gtk::ShadowType::None);
    scrolled.set_size_request(280, -1);
    scrolled.set_hexpand(true);
    scrolled.set_vexpand(true);

    // Fundo igual ao das listas (classe "view" do tema).
    let background = gtk::Box::new(gtk::Orientation::Vertical, 0);
    background.style_context().add_class("view");
    background.set_vexpand(true);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(CONTENT_MARGIN);
    content.set_margin_bottom(CONTENT_MARGIN);
    content.set_margin_start(CONTENT_MARGIN);
    content.set_margin_end(CONTENT_MARGIN);
    content.set_valign(gtk::Align::Start);
    background.pack_start(&content, false, false, 0);
    scrolled.add(&background);

    // Ícone grande (substituído pela miniatura quando houver).
    let image = gtk::Image::new();
    match fast_info.icon() {
        Some(icon) => image.set_from_gicon(&icon, gtk::IconSize::Dialog),
        None => image.set_from_icon_name(Some("text-x-generic"), gtk::IconSize::Dialog),
    }
    image.set_pixel_size(128);
    image.set_size_request(-1, 160);
    image.set_halign(gtk::Align::Center);
    content.pack_start(&image, false, false, 0);

    // Trecho de texto (só aparece para arquivos de texto/código).
    let text_frame = gtk::Frame::new(None);
    // Caixa de código do GtkSourceView (a mesma do Xed): pinta a sintaxe
    // aos poucos, nos momentos livres, sem travar a interface.
    let text_view = sourceview4::View::new();
    text_view.set_editable(false);
    text_view.set_cursor_visible(false);
    text_view.set_monospace(true);
    text_view.set_wrap_mode(gtk::WrapMode::WordChar);
    text_view.set_left_margin(6);
    text_view.set_right_margin(6);
    text_view.set_top_margin(6);
    text_view.set_bottom_margin(6);
    // A altura acompanha o texto (texto curto = caixa curta) até o limite
    // do espaço livre, calculado em fit_text_preview(); passando disso, a
    // caixa ganha rolagem própria.
    let text_scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    // "External" na horizontal: a largura mínima da caixa não depende do
    // texto. (No GTK3, um texto com quebra de linha passa a exigir a
    // largura que acabou de ter, e isso impedia o painel de voltar ao
    // tamanho original depois de alargar.)
    text_scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Automatic);
    text_scroll.set_min_content_width(120);
    text_scroll.set_propagate_natural_height(true);
    text_scroll.set_max_content_height(TEXT_START_HEIGHT);
    text_scroll.add(&text_view);
    // Lápis "Editar arquivo" por cima do texto, no canto de cima à direita.
    let text_overlay = gtk::Overlay::new();
    text_overlay.add(&text_scroll);
    if editable {
        if let Some(button) = edit_button(file, &text_view) {
            text_overlay.add_overlay(&button);
        }
    }
    text_frame.add(&text_overlay);
    text_frame.set_no_show_all(true);
    content.pack_start(&text_frame, false, false, 0);
    // Passando o mouse sobre o texto, o painel se alarga para o texto ficar
    // com até 900 px (ver hover_expand).
    hover_expand(&text_view, &text_scroll, &text_frame, &scrolled);

    // Refaz a conta quando o painel muda de tamanho ou quando o conteúdo
    // muda (seções que chegam depois, como "Origem").
    let pending = std::rc::Rc::new(std::cell::Cell::new(false));
    let schedule = {
        let (scrolled, content, frame, text_scroll) =
            (scrolled.downgrade(), content.downgrade(), text_frame.downgrade(), text_scroll.downgrade());
        let pending = pending.clone();
        move || {
            if pending.replace(true) {
                return;
            }
            let (scrolled, content, frame, text_scroll) =
                (scrolled.clone(), content.clone(), frame.clone(), text_scroll.clone());
            let pending = pending.clone();
            // Fora do size-allocate: mudar tamanhos durante a alocação não vale.
            glib::idle_add_local_once(move || {
                pending.set(false);
                if let (Some(s), Some(c), Some(f), Some(t)) =
                    (scrolled.upgrade(), content.upgrade(), frame.upgrade(), text_scroll.upgrade())
                {
                    fit_text_preview(&s, &c, &f, &t);
                }
            });
        }
    };
    let schedule = std::rc::Rc::new(schedule);
    let sch = schedule.clone();
    scrolled.connect_size_allocate(move |_, _| sch());
    let sch = schedule.clone();
    content.connect_size_allocate(move |_, _| sch());

    // Nome do arquivo.
    let name_label = gtk::Label::new(None);
    name_label.set_markup(&format!(
        "<b>{}</b>",
        glib::markup_escape_text(fast_info.display_name().as_str())
    ));
    name_label.set_line_wrap(true);
    name_label.set_line_wrap_mode(pango::WrapMode::WordChar);
    name_label.set_justify(gtk::Justification::Center);
    name_label.set_max_width_chars(30);
    name_label.set_selectable(true);
    name_label.set_margin_top(6);
    content.pack_start(&name_label, false, false, 0);

    // "Imagem PNG — 2,1 MB"
    let summary_label = gtk::Label::new(None);
    summary_label.style_context().add_class("dim-label");
    summary_label.set_line_wrap(true);
    summary_label.set_justify(gtk::Justification::Center);
    summary_label.set_max_width_chars(30);
    content.pack_start(&summary_label, false, false, 0);

    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    separator.set_margin_top(12);
    separator.set_margin_bottom(6);
    content.pack_start(&separator, false, false, 0);

    let info_title = gtk::Label::new(None);
    info_title.set_markup(tr!("<b>Informações</b>"));
    info_title.set_xalign(0.0);
    info_title.set_widget_name(HEADING_NAME);
    // Título + botão discreto que copia tudo o que o painel mostra.
    let info_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    info_header.pack_start(&info_title, true, true, 0);
    info_header.pack_end(&copy_info_button(&content, &name_label), false, false, 0);
    // Ao lado, abre a janela de Propriedades; só no painel lateral, e não
    // em itens virtuais (discos, atalhos), que têm outra janela.
    if editable && !crate::mountable::is_virtual(fast_info) {
        // Divisória entre os botões, da altura do ícone (16 px).
        let divider = gtk::Separator::new(gtk::Orientation::Vertical);
        divider.set_valign(gtk::Align::Center);
        divider.set_size_request(-1, 16);
        info_header.pack_end(&divider, false, false, 0);
        info_header.pack_end(&properties_button(file), false, false, 0);
    }
    content.pack_start(&info_header, false, false, 0);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(4);
    grid.set_margin_top(4);
    content.pack_start(&grid, false, false, 0);

    let type_value = add_row(&grid, 0, tr!("Tipo"));
    let size_value = add_row(&grid, 1, tr!("Tamanho"));
    let created_value = add_row(&grid, 2, tr!("Criado em"));
    let modified_value = add_row(&grid, 3, tr!("Modificado em"));
    let perms_value = add_row(&grid, 4, tr!("Permissões"));
    let owner_value = add_row(&grid, 5, tr!("Dono"));
    let group_value = add_row(&grid, 6, tr!("Grupo"));
    // Etiquetas (com "Editar…" na linha de baixo).
    if crate::tags_dialog::wants_row(file) {
        let value = add_row(&grid, 7, tr!("Etiquetas"));
        crate::tags_dialog::attach_row(&grid, 7, &value, file);
    }

    // Preenche com os dados rápidos que já temos.
    let fill = {
        let summary_label = summary_label.clone();
        let type_value = type_value.clone();
        let size_value = size_value.clone();
        let created_value = created_value.clone();
        let modified_value = modified_value.clone();
        let perms_value = perms_value.clone();
        let owner_value = owner_value.clone();
        let group_value = group_value.clone();
        let file = file.clone();
        move |info: &gio::FileInfo| {
            let kind = util::type_description(info);
            type_value.set_text(&kind);
            if info.file_type() == gio::FileType::Directory {
                // O "tamanho" de uma pasta no disco não é o do conteúdo.
                summary_label.set_text(&kind);
                size_value.set_text("—");
            } else {
                let size = util::format_size(info.size().max(0) as u64);
                summary_label.set_text(&format!("{kind} — {size}"));
                let bytes = info.size().max(0) as u64;
                if bytes >= 1000 {
                    size_value.set_text(&tr!("{} ({} bytes)", size, group_thousands(bytes)));
                } else {
                    size_value.set_text(&size);
                }
            }
            created_value.set_text(
                &info
                    .creation_date_time()
                    .map(|d| util::format_date(&d))
                    .unwrap_or_else(|| "—".to_string()),
            );
            modified_value.set_text(
                &info
                    .modification_date_time()
                    .map(|d| util::format_date(&d))
                    .unwrap_or_else(|| "—".to_string()),
            );
            // Sem permissões Unix (celular, alguns servidores): "—".
            perms_value.set_text(&if info.has_attribute("unix::mode") {
                let mode = info.attribute_uint32("unix::mode");
                // "-rw-r--r-- (644)"
                format!("{} ({})", crate::permissions::ls_mode(mode), crate::permissions::octal_text(mode))
            } else {
                "—".to_string()
            });
            // Como nas propriedades: o nome ou, num servidor que só manda o
            // número, o número do servidor.
            let owner_name = crate::permissions::owner_text(&file, info);
            owner_value.set_text(owner_name.as_deref().unwrap_or("—"));
            let group_name = crate::permissions::group_text(&file, info);
            group_value.set_text(group_name.as_deref().unwrap_or("—"));
        }
    };
    fill(fast_info);

    // Saindo do painel (outra seleção), o desenho de SVG em andamento para.
    let cancel = gio::Cancellable::new();
    scrolled.connect_destroy({
        let cancel = cancel.clone();
        move |_| cancel.cancel()
    });

    // Parte assíncrona: informações completas, miniatura e texto.
    let file = file.clone();
    let content_box = content.clone();
    let size_label = size_value.clone();
    glib::MainContext::default().spawn_local(async move {
        let info = match file
            .query_info_future(
                util::PREVIEW_ATTRS,
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await
        {
            Ok(info) => info,
            Err(_) => return,
        };
        fill(&info);

        // De onde veio (site do download) e com quais programas foi aberto.
        let origin = crate::provenance::rows(&file, &info);
        if !origin.is_empty() {
            add_section(&content_box, tr!("Origem"), &origin);
        }

        // Pastas: soma o tamanho do conteúdo em segundo plano.
        if info.file_type() == gio::FileType::Directory {
            show_folder_size(&file, &size_label);
        }

        let content_type = util::content_type(&info).unwrap_or_default();
        let is_svg = crate::svg_preview::is_svg(&content_type, &util::file_name(&file));

        // SVG: imagem desenhada com segurança ou o código (ver show_svg).
        if is_svg && info.file_type() == gio::FileType::Regular {
            show_svg(SvgParts { file, content: content_box, icon: image, text_view, text_frame, cancel }).await;
            return;
        }

        // Arquivos comprimidos: botão "Ver conteúdo" (ver archive_browse).
        if let Some(path) = crate::archive_browse::wants(&file, &info) {
            crate::archive_browse::attach(&content_box, &image, path, cancel.clone());
        }

        // Fotos: dimensões e dados da câmera (EXIF).
        if content_type.starts_with("image/") && !is_svg {
            if let Some(path) = file.path() {
                let rows = gio::spawn_blocking(move || crate::photo_info::read(&path))
                    .await
                    .unwrap_or_default();
                if !rows.is_empty() {
                    add_section(&content_box, tr!("Detalhes da foto"), &rows);
                }
            }
        }
        // Músicas: player (tocar/pausar, parar, linha do tempo) e etiquetas.
        if crate::audio::is_audio(&content_type) {
            crate::audio::attach(&content_box, &image, &file, PREVIEW_SIZE);
        }

        let is_text =
            !content_type.is_empty() && gio::content_type_is_a(&content_type, "text/plain");

        if is_text {
            if let Some(snippet) = read_text_snippet(&file).await {
                let name = util::file_name(&file);
                let buffer = highlighted_buffer(&text_view, &name, &content_type);
                text_view.set_buffer(Some(&buffer));
                buffer.set_text(&snippet);
                image.hide();
                text_frame.set_no_show_all(false);
                text_frame.show_all();
                return;
            }
        }

        if let Some(pixbuf) =
            thumbnails::preview_pixbuf(file.clone(), info.clone(), PREVIEW_SIZE).await
        {
            image.set_from_pixbuf(Some(&pixbuf));
            image.set_size_request(-1, -1);
        }

        // GIF animado: aqui aparece só um quadro; o aviso oferece abrir no
        // visualizador padrão. Só arquivos locais (não lê de novo pela rede).
        if crate::gif_preview::is_gif(&content_type)
            && info.file_type() == gio::FileType::Regular
            && file.is_native()
        {
            if let Some(path) = file.path() {
                let animated = gio::spawn_blocking(move || crate::gif_preview::is_animated(&path))
                    .await
                    .unwrap_or(false);
                if animated {
                    show_gif_notice(&content_box, &file);
                }
            }
        }
    });

    scrolled.upcast()
}

/// Aviso de GIF animado, no formato do SVG: botão centralizado em cima e,
/// abaixo, o aviso discreto; a imagem (um quadro) vem logo depois.
fn show_gif_notice(content: &gtk::Box, file: &gio::File) {
    let button = gtk::Button::with_label(tr!("Abrir no visualizador de imagens"));
    button.set_focus_on_click(false);
    button.set_halign(gtk::Align::Center);
    button.set_margin_bottom(6);
    let target = file.clone();
    button.connect_clicked(move |b| util::open_with_default_app(&target, b));

    let notice = gtk::Label::new(Some(tr!("GIF animado: aqui aparece só um quadro.")));
    notice.style_context().add_class("dim-label");
    notice.set_line_wrap(true);
    notice.set_justify(gtk::Justification::Center);
    notice.set_max_width_chars(30);
    notice.set_margin_bottom(6);

    content.pack_start(&button, false, false, 0);
    content.reorder_child(&button, 0);
    content.pack_start(&notice, false, false, 0);
    content.reorder_child(&notice, 1);
    button.show();
    notice.show();
}

/// Lado do quadro de SVG no painel, em pixels lógicos (como as miniaturas).
const SVG_BOX: i32 = PREVIEW_SIZE;

/// Partes do painel que o SVG usa.
struct SvgParts {
    file: gio::File,
    content: gtk::Box,
    icon: gtk::Image,
    text_view: sourceview4::View,
    text_frame: gtk::Frame,
    cancel: gio::Cancellable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SvgState {
    Idle,
    Rendering,
    Ready,
    Failed,
}

struct SvgView {
    parts: SvgParts,
    has_code: bool,
    area: gtk::DrawingArea,
    notice: gtk::Label,
    image_button: gtk::RadioButton,
    code_button: gtk::RadioButton,
    state: std::cell::Cell<SvgState>,
    /// Bytes do arquivo até o desenho terminar (None se passou do limite).
    raw: std::cell::RefCell<Option<Vec<u8>>>,
    pixbuf: std::rc::Rc<std::cell::RefCell<Option<gtk::gdk_pixbuf::Pixbuf>>>,
    /// Mudança feita pelo programa (volta automática ao código): não vale
    /// como escolha do usuário.
    quiet: std::cell::Cell<bool>,
}

/// SVG no painel: botões "Imagem | Código" (a escolha vale para a sessão),
/// imagem sobre fundo xadrez e, se o desenho for recusado ou falhar, o
/// código com um aviso discreto. O desenho roda fora do Colunas
/// (svg_preview::render) e é feito só quando a imagem é pedida.
async fn show_svg(parts: SvgParts) {
    let (raw, over) = match crate::svg_preview::read_capped(&parts.file, crate::svg_preview::MAX_SOURCE_BYTES).await {
        Ok(read) => read,
        Err(_) => return, // fica o ícone
    };

    // Código: o mesmo visualizador de texto, com as cores de XML.
    let (source, more) = crate::svg_preview::source_text(&raw, TEXT_SNIPPET_BYTES);
    let snippet = snippet_from_bytes(&source, more || over);
    let has_code = snippet.is_some();
    if let Some(snippet) = snippet {
        let name = util::file_name(&parts.file);
        let buffer = highlighted_buffer(&parts.text_view, &name, "image/svg+xml");
        parts.text_view.set_buffer(Some(&buffer));
        buffer.set_text(&snippet);
    }

    let image_button = gtk::RadioButton::with_label(tr!("Imagem"));
    let code_button = gtk::RadioButton::with_label_from_widget(&image_button, tr!("Código"));
    let switch = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    switch.style_context().add_class("linked");
    switch.set_halign(gtk::Align::Center);
    switch.set_margin_bottom(6);
    for button in [&image_button, &code_button] {
        button.set_mode(false); // aparência de botão, sem a bolinha
        button.set_focus_on_click(false);
        switch.pack_start(button, false, false, 0);
    }

    let notice = gtk::Label::new(None);
    notice.style_context().add_class("dim-label");
    notice.set_line_wrap(true);
    notice.set_justify(gtk::Justification::Center);
    notice.set_max_width_chars(30);
    notice.set_no_show_all(true);
    notice.set_margin_bottom(6);

    let area = gtk::DrawingArea::new();
    area.set_hexpand(true);
    area.set_no_show_all(true);
    let pixbuf = std::rc::Rc::new(std::cell::RefCell::new(None::<gtk::gdk_pixbuf::Pixbuf>));
    {
        let pixbuf = pixbuf.clone();
        area.connect_draw(move |area, cr| {
            if let Some(pb) = pixbuf.borrow().as_ref() {
                draw_svg_image(area, cr, pb);
            }
            glib::Propagation::Stop
        });
    }

    let content = &parts.content;
    content.pack_start(&switch, false, false, 0);
    content.reorder_child(&switch, 0);
    content.pack_start(&notice, false, false, 0);
    content.reorder_child(&notice, 1);
    content.pack_start(&area, false, false, 0);
    // Logo depois do ícone (que vem depois do seletor e do aviso).
    content.reorder_child(&area, 3);
    switch.show_all();

    let view = std::rc::Rc::new(SvgView {
        parts,
        has_code,
        area,
        notice,
        image_button,
        code_button: code_button.clone(),
        state: std::cell::Cell::new(SvgState::Idle),
        raw: std::cell::RefCell::new((!over).then_some(raw)),
        pixbuf,
        quiet: std::cell::Cell::new(false),
    });

    // O sinal guarda só uma referência fraca: o painel não fica vivo por ele.
    let weak = std::rc::Rc::downgrade(&view);
    code_button.connect_toggled(move |button| {
        let Some(view) = weak.upgrade() else { return };
        if view.quiet.get() {
            return;
        }
        crate::svg_preview::set_prefers_code(button.is_active());
        svg_show_mode(&view, button.is_active());
    });

    let code = crate::svg_preview::prefers_code();
    view.quiet.set(true);
    view.code_button.set_active(code);
    view.quiet.set(false);
    svg_show_mode(&view, code);
    // Quem mantém a visão viva é o próprio quadro: o painel saiu (outra
    // seleção), o sinal é solto e a visão vai junto.
    let keep = view.clone();
    view.area.connect_destroy(move |_| {
        let _ = &keep;
    });
}

fn svg_show_mode(view: &std::rc::Rc<SvgView>, code: bool) {
    let p = &view.parts;
    if code || view.state.get() == SvgState::Failed {
        view.area.hide();
        if view.has_code {
            p.icon.hide();
            p.text_frame.set_no_show_all(false);
            p.text_frame.show_all();
        } else {
            p.icon.show();
        }
        return;
    }
    p.text_frame.hide();
    match view.state.get() {
        SvgState::Ready => {
            p.icon.hide();
            view.area.show();
        }
        SvgState::Idle => {
            p.icon.show();
            svg_start_render(view);
        }
        _ => p.icon.show(),
    }
}

fn svg_start_render(view: &std::rc::Rc<SvgView>) {
    let Some(raw) = view.raw.borrow().clone() else {
        svg_fail(view, crate::svg_preview::Refusal::TooBig);
        return;
    };
    view.state.set(SvgState::Rendering);
    let scale = view.area.scale_factor().max(1);
    let side = SVG_BOX * scale;
    let cancel = view.parts.cancel.clone();
    let weak = std::rc::Rc::downgrade(view);
    glib::MainContext::default().spawn_local(async move {
        let result = crate::svg_preview::render(raw, side, side, Some(cancel)).await;
        let Some(view) = weak.upgrade() else { return };
        match result {
            Ok(r) => {
                view.raw.borrow_mut().take();
                let h = (r.pixbuf.height() + scale - 1) / scale;
                view.area.set_size_request(-1, h);
                *view.pixbuf.borrow_mut() = Some(r.pixbuf);
                view.state.set(SvgState::Ready);
                let (w, h) = r.intrinsic;
                if w > 0 && h > 0 {
                    let rows = [(tr!("Dimensões").to_string(), tr!("{} × {} pixels", w, h))];
                    add_section(&view.parts.content, tr!("Detalhes da imagem"), &rows);
                }
                if r.removed > 0 {
                    view.notice.set_text(tr!("Partes ativas ou externas do SVG foram ignoradas."));
                    view.notice.show();
                }
                if !view.code_button.is_active() {
                    svg_show_mode(&view, false);
                }
            }
            Err(crate::svg_preview::Refusal::Cancelled) => {}
            Err(refusal) => svg_fail(&view, refusal),
        }
    });
}

/// Não deu para desenhar: código (ou ícone) e um aviso; "Imagem" desativa.
fn svg_fail(view: &std::rc::Rc<SvgView>, refusal: crate::svg_preview::Refusal) {
    view.state.set(SvgState::Failed);
    view.raw.borrow_mut().take();
    view.notice.set_text(refusal.message());
    view.notice.show();
    view.image_button.set_sensitive(false);
    view.quiet.set(true);
    view.code_button.set_active(true);
    view.quiet.set(false);
    svg_show_mode(view, true);
}

/// Desenha a imagem centralizada, cabendo no quadro, sobre fundo xadrez
/// (SVG transparente não some no tema escuro). Em telas HiDPI a imagem já
/// vem na resolução do dispositivo: um pixel dela = um pixel da tela.
fn draw_svg_image(area: &gtk::DrawingArea, cr: &gtk::cairo::Context, pb: &gtk::gdk_pixbuf::Pixbuf) {
    use gtk::gdk::prelude::GdkContextExt;
    let scale = area.scale_factor().max(1) as f64;
    let (aw, ah) = (area.allocated_width() as f64, area.allocated_height() as f64);
    let (iw, ih) = (pb.width() as f64 / scale, pb.height() as f64 / scale);
    if aw < 1.0 || ah < 1.0 || iw <= 0.0 || ih <= 0.0 {
        return;
    }
    let fit = (aw / iw).min(ah / ih).min(1.0);
    let (dw, dh) = (iw * fit, ih * fit);
    let (x, y) = (((aw - dw) / 2.0).floor(), ((ah - dh) / 2.0).floor());

    paint_checkerboard(cr, x, y, dw, dh);
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(dw / pb.width() as f64, dh / pb.height() as f64);
    cr.set_source_pixbuf(pb, 0.0, 0.0);
    let _ = cr.paint();
    let _ = cr.restore();
}

/// Fundo xadrez neutro (cinzas claros) no retângulo dado, para imagens
/// transparentes não sumirem em nenhum tema. Usado no painel e no Quick Look.
pub(crate) fn paint_checkerboard(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64) {
    const CHECK: f64 = 8.0;
    let _ = cr.save();
    cr.rectangle(x, y, w, h);
    cr.clip();
    cr.set_source_rgb(0.84, 0.84, 0.84);
    let _ = cr.paint();
    cr.set_source_rgb(0.66, 0.66, 0.66);
    let (cols, rows) = ((w / CHECK).ceil() as i32, (h / CHECK).ceil() as i32);
    for r in 0..rows {
        for c in (r % 2..cols).step_by(2) {
            cr.rectangle(x + c as f64 * CHECK, y + r as f64 * CHECK, CHECK, CHECK);
        }
    }
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Lápis "Editar arquivo" no canto do texto (só para arquivos locais com
/// nome de um formato editável), no mesmo estilo do botão "Copiar
/// informações": só o ícone, sem borda. Ao clicar, o arquivo é conferido;
/// se não puder ser editado, um balão diz por quê e nada abre.
fn edit_button(file: &gio::File, text_view: &sourceview4::View) -> Option<gtk::Widget> {
    // Remotos (sftp, smb...) também têm caminho, pelo FUSE do gvfs: só os
    // nativos ganham o botão. (editor::open confere de novo.)
    if !file.is_native() {
        return None;
    }
    let path = file.path()?;
    if !crate::editor::allowed_name(&path) {
        return None;
    }
    let button = gtk::Button::from_icon_name(Some("document-edit-symbolic"), gtk::IconSize::Menu);
    button.set_relief(gtk::ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_tooltip_text(Some(tr!("Editar arquivo")));
    // Um quadradinho com a cor de fundo do texto atrás do lápis: se a
    // primeira linha for longa, as letras não aparecem por baixo do ícone.
    let chip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    chip.add(&button);
    paint_like_text(&chip, text_view);
    chip.set_halign(gtk::Align::End);
    chip.set_valign(gtk::Align::Start);
    chip.set_margin_top(4);
    chip.set_margin_end(4);
    // Um balão só por botão, reaproveitado a cada clique.
    let balloon: std::rc::Rc<std::cell::RefCell<Option<gtk::Label>>> = Default::default();
    button.connect_clicked(move |button| {
        let app = button
            .toplevel()
            .and_then(|w| w.downcast::<gtk::Window>().ok())
            .and_then(|w| w.application());
        let weak = button.downgrade();
        let balloon = balloon.clone();
        crate::editor_window::open(path.clone(), app, move |reason| {
            let Some(button) = weak.upgrade() else { return };
            let mut slot = balloon.borrow_mut();
            let label = slot.get_or_insert_with(|| {
                let label = gtk::Label::new(None);
                label.set_line_wrap(true);
                label.set_max_width_chars(40);
                label.set_margin_top(8);
                label.set_margin_bottom(8);
                label.set_margin_start(10);
                label.set_margin_end(10);
                let popover = gtk::Popover::new(Some(&button));
                popover.add(&label);
                label.show();
                label
            });
            label.set_text(&tr!("Não é possível editar: {}", reason));
            if let Some(popover) = label.parent().and_then(|p| p.downcast::<gtk::Popover>().ok()) {
                popover.popup();
            }
        });
    });
    Some(chip.upcast())
}

/// Pinta `chip` com a cor de fundo do texto: a do esquema de cores do
/// texto (o mesmo do Xed) ou, se o esquema não definir, a das listas do tema.
fn paint_like_text(chip: &gtk::Box, view: &sourceview4::View) {
    use sourceview4::prelude::*;
    let color = style_scheme(view).and_then(|s| s.style("text")).and_then(|s| s.background());
    if let Some(color) = color {
        let provider = gtk::CssProvider::new();
        let css = format!("box {{ background-color: {color}; border-radius: 4px; }}");
        if provider.load_from_data(css.as_bytes()).is_ok() {
            chip.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
            return;
        }
    }
    chip.style_context().add_class("view");
}

thread_local! {
    /// Caixas de texto já preparadas, uma por linguagem (as mais recentes
    /// primeiro). Preparar uma linguagem custa caro (o PHP, que inclui
    /// HTML, CSS e JavaScript, leva uns 80 ms); reaproveitando, só o
    /// primeiro arquivo de cada linguagem paga esse custo.
    static BUFFERS: std::cell::RefCell<Vec<(String, sourceview4::Buffer)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
const CACHED_LANGUAGES: usize = 6;

/// Caixa de texto com as cores de sintaxe certas para o arquivo. A
/// linguagem vem do nome e do tipo (PHP, shell, Python, Rust, HTML,
/// JSON...). Texto comum fica sem cores, mas com números de linha.
fn highlighted_buffer(view: &sourceview4::View, name: &str, content_type: &str) -> sourceview4::Buffer {
    use sourceview4::prelude::*;
    let language = sourceview4::LanguageManager::default()
        .and_then(|m| m.guess_language(Some(name), Some(content_type)))
        .filter(|l| l.id().map(|id| id != "plain").unwrap_or(true));
    let is_code = language.is_some();
    view.set_show_line_numbers(true);
    let key = language.as_ref().and_then(|l| l.id()).map(|id| id.to_string()).unwrap_or_default();

    let cached = BUFFERS.with(|b| {
        let mut list = b.borrow_mut();
        let pos = list.iter().position(|(k, _)| *k == key)?;
        let entry = list.remove(pos);
        let buffer = entry.1.clone();
        list.insert(0, entry);
        Some(buffer)
    });
    let buffer = cached.unwrap_or_else(|| {
        let buffer = sourceview4::Buffer::new(None::<&gtk::TextTagTable>);
        buffer.set_max_undo_levels(0);
        buffer.set_highlight_matching_brackets(false);
        buffer.set_language(language.as_ref());
        buffer.set_highlight_syntax(is_code);
        BUFFERS.with(|b| {
            let mut list = b.borrow_mut();
            list.insert(0, (key, buffer.clone()));
            list.truncate(CACHED_LANGUAGES);
        });
        buffer
    });
    // O esquema pode ter mudado (tema claro/escuro, escolha no Xed).
    if let Some(scheme) = style_scheme(view) {
        if buffer.style_scheme().as_ref() != Some(&scheme) {
            buffer.set_style_scheme(Some(&scheme));
        }
    }
    buffer
}

/// Esquema de cores: o mesmo escolhido no Xed (Editor de textos do Mint);
/// se não houver, um claro ou escuro conforme o tema.
pub(crate) fn style_scheme(view: &sourceview4::View) -> Option<sourceview4::StyleScheme> {
    use sourceview4::prelude::*;
    let manager = sourceview4::StyleSchemeManager::default()?;
    let mut wanted: Vec<String> = Vec::new();
    // Preferência do Xed, se ele estiver instalado.
    const XED: &str = "org.x.editor.preferences.editor";
    if gio::SettingsSchemaSource::default()
        .and_then(|src| src.lookup(XED, true))
        .is_some_and(|schema| schema.has_key("scheme"))
    {
        wanted.push(gio::Settings::new(XED).string("scheme").to_string());
    }
    // Tema escuro: o texto do tema é claro.
    let fg = view.style_context().color(gtk::StateFlags::NORMAL);
    let dark = 0.299 * fg.red() + 0.587 * fg.green() + 0.114 * fg.blue() > 0.5;
    let fallback: &[&str] = if dark {
        &["Mint-Y-Dark", "mint-y-dark", "oblivion", "cobalt", "solarized-dark"]
    } else {
        &["Mint-Y", "mint-y", "classic", "tango", "solarized-light"]
    };
    wanted.extend(fallback.iter().map(|s| s.to_string()));
    wanted.iter().find_map(|id| manager.scheme(id))
}

// ----------------------------------------------------------------------
// Alargar o painel ao passar o mouse sobre o texto
// ----------------------------------------------------------------------

/// Largura que a caixa de texto alcança ao passar o mouse.
const HOVER_TEXT_WIDTH: i32 = 900;
/// A lista de arquivos (à esquerda do painel) nunca fica mais estreita que isso.
const MIN_LIST_WIDTH: i32 = 260;
/// Alargar menos que isso não vale o movimento o painel fica do jeito que tá mesmo
const MIN_GAIN: i32 = 80;
/// Duração da animação, em microssegundos.
const HOVER_DURATION_US: i64 = 180_000;
/// Quanto tempo o mouse precisa ficar sobre o texto para o painel alargar.
/// Passar por cima a caminho de outro lugar não alarga.
const ENTER_DELAY_MS: u64 = 250;
/// Quanto tempo o mouse pode ficar fora do texto antes de o painel voltar.
/// Voltar dentro desse tempo não mexe em nada.
const LEAVE_DELAY_MS: u64 = 350;
/// Intervalo da conferência da posição do ponteiro.
const WATCH_INTERVAL_MS: u64 = 50;

/// O que foi alargado, para poder voltar. Fica guardado até o painel
/// terminar de voltar: se o mouse voltar no meio do caminho, o painel
/// alarga de novo a partir dessas medidas, e não das do meio da animação.
enum Expanded {
    /// Lista/Ícones: o divisor entre a lista e o painel, a posição dele
    /// antes e a posição alargada.
    Paned(glib::WeakRef<gtk::Paned>, i32, i32),
    /// Colunas: a coluna de pré-visualização, a largura pedida antes, a
    /// largura que ela ocupava e a largura alargada.
    Column(glib::WeakRef<gtk::Widget>, i32, i32, i32),
}

thread_local! {
    static EXPANDED: std::cell::RefCell<Option<Expanded>> = const { std::cell::RefCell::new(None) };
    /// O painel está alargado (ou alargando)? Falso enquanto volta.
    static OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Muda a cada alargamento, para a conferência do ponteiro de um
    /// alargamento anterior saber que deve parar.
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Animação em andamento (só uma por vez).
    static ANIMATION: std::cell::RefCell<Option<(gtk::Widget, gtk::TickCallbackId)>> =
        const { std::cell::RefCell::new(None) };
}

/// Ao deixar o mouse sobre o texto, o painel se alarga suavemente até a
/// caixa de texto ter 900 px; ao tirar o mouse, volta à largura de antes.
/// - Lista e Ícones: o divisor entre a lista e o painel desliza para a esquerda.
/// - Colunas: a coluna de pré-visualização se alarga e a fila rola junto,
///   para ela continuar inteira à vista.
///
/// Alarga só se o mouse continuar sobre o texto depois de ENTER_DELAY_MS, e
/// volta só depois de o mouse ficar LEAVE_DELAY_MS fora dele: entrar e sair
/// rapidamente não faz o painel ficar indo e voltando.
///
/// A chegada do mouse vem da caixa de código e da barra de rolagem (no
/// GTK3 elas têm janelas próprias, que "escondem" o resto). A saída é
/// conferida pela posição do ponteiro, só enquanto o painel está alargado:
/// assim, passar do texto para os números de linha ou para a barra de
/// rolagem não conta como sair.
fn hover_expand(
    view: &sourceview4::View,
    text_scroll: &gtk::ScrolledWindow,
    frame: &gtk::Frame,
    panel: &gtk::ScrolledWindow,
) {
    let (f, p) = (frame.downgrade(), panel.downgrade());
    let waiting = std::rc::Rc::new(std::cell::Cell::new(false));
    let on_enter = std::rc::Rc::new(move || {
        if OPEN.with(|o| o.get()) || waiting.replace(true) {
            return;
        }
        let (f, p, waiting) = (f.clone(), p.clone(), waiting.clone());
        glib::timeout_add_local_once(std::time::Duration::from_millis(ENTER_DELAY_MS), move || {
            waiting.set(false);
            if let (Some(frame), Some(panel)) = (f.upgrade(), p.upgrade()) {
                if !OPEN.with(|o| o.get()) && pointer_inside(&frame) {
                    expand_for(&frame, panel.upcast_ref());
                }
            }
        });
    });
    let sources: Vec<gtk::Widget> = [Some(view.clone().upcast::<gtk::Widget>()), text_scroll.vscrollbar(), text_scroll.hscrollbar()]
        .into_iter()
        .flatten()
        .collect();
    for widget in sources {
        let on_enter = on_enter.clone();
        widget.add_events(gdk::EventMask::ENTER_NOTIFY_MASK);
        widget.connect_enter_notify_event(move |_, _| {
            on_enter();
            glib::Propagation::Proceed
        });
    }
    // A pré-visualização foi trocada com o painel alargado: volta.
    frame.connect_destroy(|_| collapse());
}

/// O ponteiro está sobre a caixa de texto?
fn pointer_inside(frame: &gtk::Frame) -> bool {
    if !frame.is_mapped() {
        return false;
    }
    let Some(window) = frame.window() else { return false };
    let Some(pointer) = window.display().default_seat().and_then(|seat| seat.pointer()) else {
        return false;
    };
    let (_, x, y, _) = window.device_position(&pointer);
    let a = frame.allocation();
    x >= a.x() && x < a.x() + a.width() && y >= a.y() && y < a.y() + a.height()
}

/// Enquanto o painel estiver alargado, confere se o mouse ainda está sobre
/// o texto; quando ficar fora por LEAVE_DELAY_MS, volta.
fn watch_pointer(frame: &gtk::Frame) {
    let f = frame.downgrade();
    let generation = GENERATION.with(|g| g.get());
    let mut outside_since: Option<std::time::Instant> = None;
    glib::timeout_add_local(std::time::Duration::from_millis(WATCH_INTERVAL_MS), move || {
        if !OPEN.with(|o| o.get()) || GENERATION.with(|g| g.get()) != generation {
            return glib::ControlFlow::Break;
        }
        let Some(frame) = f.upgrade() else {
            collapse();
            return glib::ControlFlow::Break;
        };
        if pointer_inside(&frame) {
            outside_since = None;
            return glib::ControlFlow::Continue;
        }
        let since = *outside_since.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() >= std::time::Duration::from_millis(LEAVE_DELAY_MS) {
            collapse();
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

/// Divisor da Lista/Ícones: o painel fica numa caixa que é o lado direito
/// de um divisor. (Nas Colunas, o painel fica na fila de colunas.)
fn preview_paned(panel: &gtk::Widget) -> Option<gtk::Paned> {
    let holder = panel.parent()?;
    let paned = holder.parent()?.downcast::<gtk::Paned>().ok()?;
    (paned.child2().as_ref() == Some(&holder)).then_some(paned)
}

fn expand_for(frame: &gtk::Frame, panel: &gtk::Widget) {
    let paned = preview_paned(panel);
    // Ainda voltando de um alargamento deste mesmo painel: alarga de novo
    // até a largura guardada.
    let resume = EXPANDED.with(|e| match &*e.borrow() {
        Some(Expanded::Paned(p, _, target)) => {
            p.upgrade().filter(|p| Some(p) == paned.as_ref()).map(|p| (p.upcast::<gtk::Widget>(), *target))
        }
        Some(Expanded::Column(c, _, _, target)) => {
            c.upgrade().filter(|c| c == panel).map(|c| (c, *target))
        }
        None => None,
    });
    if let Some((widget, target)) = resume {
        start_open(frame);
        animate_to(&widget, target);
        return;
    }
    // Algo de outra aba (ou de outra pré-visualização) ainda alargado:
    // volta na hora.
    restore_now();

    let frame_width = frame.allocated_width();
    if frame_width <= 1 || frame_width >= HOVER_TEXT_WIDTH {
        return;
    }
    let grow = HOVER_TEXT_WIDTH - frame_width;
    if let Some(paned) = paned {
        let original = paned.position();
        let target = (original - grow).max(MIN_LIST_WIDTH).min(original);
        if original - target < MIN_GAIN {
            return; // janela estreita, nenhum ganho
        }
        start_open(frame);
        EXPANDED.with(|e| *e.borrow_mut() = Some(Expanded::Paned(paned.downgrade(), original, target)));
        animate_to(paned.upcast_ref(), target);
    } else {
        let (requested, _) = panel.size_request();
        let width = panel.allocated_width();
        // Nunca mais larga que a parte visível da fila de colunas
        let visible = column_scroller(panel).map_or(i32::MAX, |s| s.hadjustment().page_size() as i32);
        let target = (width + grow).min(visible);
        if target - width < MIN_GAIN {
            return;
        }
        start_open(frame);
        EXPANDED.with(|e| *e.borrow_mut() = Some(Expanded::Column(panel.downgrade(), requested, width, target)));
        animate_to(panel, target);
    }
}

/// Anima o divisor (Lista/Ícones) ou a largura da coluna (Colunas) da
/// posição atual até `target`.
fn animate_to(widget: &gtk::Widget, target: i32) {
    if let Some(paned) = widget.downcast_ref::<gtk::Paned>() {
        let p = paned.clone();
        animate(widget, paned.position(), target, move |pos| p.set_position(pos), || {});
    } else {
        let p = widget.clone();
        animate(widget, widget.allocated_width(), target, move |w| {
            p.set_size_request(w, -1);
            keep_column_in_view(&p);
        }, || {});
    }
}

/// Marca o painel como alargado e começa a conferir o ponteiro.
fn start_open(frame: &gtk::Frame) {
    OPEN.with(|o| o.set(true));
    GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    watch_pointer(frame);
}

/// Colunas: rola a fila até o fim, para a pré-visualização alargada
/// continuar inteira à vista.
fn keep_column_in_view(panel: &gtk::Widget) {
    if let Some(scroller) = column_scroller(panel) {
        let adj = scroller.hadjustment();
        adj.set_value(adj.upper() - adj.page_size());
    }
}

fn column_scroller(panel: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    panel
        .parent()
        .and_then(|row| row.ancestor(gtk::ScrolledWindow::static_type()))
        .and_then(|w| w.downcast::<gtk::ScrolledWindow>().ok())
}

/// Volta suavemente à largura de antes. As medidas só são esquecidas
/// quando a animação termina (se o mouse voltar antes, o painel alarga de
/// novo a partir delas).
fn collapse() {
    if !OPEN.with(|o| o.replace(false)) {
        return;
    }
    let forget = || {
        EXPANDED.with(|e| e.borrow_mut().take());
    };
    enum Back {
        Paned(gtk::Paned, i32),
        Column(gtk::Widget, i32, i32),
        Gone,
    }
    let back = EXPANDED.with(|e| match &*e.borrow() {
        Some(Expanded::Paned(paned, original, _)) => {
            paned.upgrade().map_or(Back::Gone, |p| Back::Paned(p, *original))
        }
        Some(Expanded::Column(panel, requested, width, _)) => panel
            .upgrade()
            .filter(|p| p.parent().is_some()) // a pré-visualização ainda está na tela
            .map_or(Back::Gone, |p| Back::Column(p, *requested, *width)),
        None => Back::Gone,
    });
    match back {
        Back::Paned(paned, original) => {
            let p = paned.clone();
            animate(paned.upcast_ref(), paned.position(), original, move |pos| p.set_position(pos), forget);
        }
        Back::Column(panel, requested, width) => {
            let (p, done) = (panel.clone(), panel.clone());
            animate(&panel, panel.allocated_width(), width, move |w| p.set_size_request(w, -1), move || {
                // No fim, devolve o pedido original (a coluna volta a
                // ocupar o espaço que sobra, como antes).
                done.set_size_request(requested, -1);
                forget();
            });
        }
        Back::Gone => {
            cancel_animation();
            forget();
        }
    }
}

/// Devolve na hora o que ainda estiver alargado (ou voltando).
fn restore_now() {
    OPEN.with(|o| o.set(false));
    cancel_animation();
    match EXPANDED.with(|e| e.borrow_mut().take()) {
        Some(Expanded::Paned(paned, original, _)) => {
            if let Some(paned) = paned.upgrade() {
                paned.set_position(original);
            }
        }
        Some(Expanded::Column(panel, requested, _, _)) => {
            if let Some(panel) = panel.upgrade().filter(|p| p.parent().is_some()) {
                panel.set_size_request(requested, -1);
            }
        }
        None => {}
    }
}

fn cancel_animation() {
    if let Some((owner, id)) = ANIMATION.with(|a| a.borrow_mut().take()) {
        if owner.parent().is_some() || owner.is_toplevel() {
            id.remove();
        }
    }
}

/// Vai de `from` até `to` em 180 ms, desacelerando no fim, chamando `apply`
/// a cada quadro e `done` ao chegar. Uma animação nova interrompe a
/// anterior (e o `done` dela não é chamado). Com as animações desligadas
/// no Cinnamon, vai direto.
fn animate(
    widget: &gtk::Widget,
    from: i32,
    to: i32,
    apply: impl Fn(i32) + 'static,
    done: impl FnOnce() + 'static,
) {
    cancel_animation();
    let animations = gtk::Settings::default().map(|s| s.is_gtk_enable_animations()).unwrap_or(true);
    let Some(clock) = widget.frame_clock().filter(|_| animations && from != to) else {
        apply(to);
        done();
        return;
    };
    let start = clock.frame_time();
    let done = std::cell::Cell::new(Some(done));
    let id = widget.add_tick_callback(move |_, clock| {
        let t = ((clock.frame_time() - start) as f64 / HOVER_DURATION_US as f64).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        apply(from + ((to - from) as f64 * eased).round() as i32);
        if t >= 1.0 {
            ANIMATION.with(|a| a.borrow_mut().take());
            if let Some(done) = done.take() {
                done();
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
    ANIMATION.with(|a| *a.borrow_mut() = Some((widget.clone(), id)));
}

/// Ajusta a altura máxima do trecho de texto ao espaço livre: a altura do
/// painel menos o que as informações (nome, tamanho, datas, seções extras)
/// precisam. Assim o texto ocupa o painel e as informações continuam
/// visíveis logo abaixo dele; com pouco texto, a caixa fica do tamanho do
/// texto e as informações vêm logo em seguida.
fn fit_text_preview(
    panel: &gtk::ScrolledWindow,
    content: &gtk::Box,
    frame: &gtk::Frame,
    text_scroll: &gtk::ScrolledWindow,
) {
    if !frame.is_visible() {
        return;
    }
    let width = content.allocated_width();
    let panel_height = panel.allocated_height();
    if width <= 1 || panel_height <= 1 {
        return;
    }
    // Altura de tudo menos o trecho de texto, medida pela posição real dos
    // itens na tela (do topo do primeiro ao fim do último). A estimativa do
    // GTK3 para a grade de informações sai maior que o desenhado e deixava
    // um espaço vazio no fim.
    let mut top = i32::MAX;
    let mut bottom = i32::MIN;
    for child in content.children().iter().filter(|c| c.is_visible()) {
        let a = child.allocation();
        top = top.min(a.y());
        bottom = bottom.max(a.y() + a.height());
    }
    if top >= bottom {
        return;
    }
    let frame_height = frame.allocated_height();
    let inner_height = text_scroll.allocated_height();
    if frame_height <= 1 {
        return; // ainda não foi desenhado; a conta volta no próximo ajuste
    }
    let frame_border = (frame_height - inner_height).max(0);
    let rest = (bottom - top) - frame_height;
    let available = panel_height - 2 * CONTENT_MARGIN - rest - frame_border;
    let max = available.max(TEXT_MIN_HEIGHT);
    // Só mexe quando muda: evita refazer a conta em laço.
    if (text_scroll.max_content_height() - max).abs() > 1 {
        text_scroll.set_max_content_height(max);
    }
}

const COMPUTER_URI: &str = "computer:///";
/// Tempo máximo esperando o uso de um disco (um local de rede travado não
/// pode segurar as informações do computador).
const DISK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Um item de computer:/// (disco, volume ou atalho), não a pasta.
fn is_computer_item(file: &gio::File) -> bool {
    file.uri_scheme().as_deref() == Some("computer")
        && file.parent().is_some_and(|p| p.uri() == COMPUTER_URI)
}

/// Painel da própria pasta computer:/// (nada selecionado).
pub fn build_computer_root() -> gtk::Widget {
    let (name, icon) = util::special_place(COMPUTER_URI).unwrap_or(("", "computer"));
    let icon: gio::Icon = gio::ThemedIcon::new(icon).upcast();
    build_computer(None, Some(icon), name)
}

/// Painel de computer:///: ícone e nome; com um disco (`item`), o uso
/// dele; e as informações do computador, no lugar de "Informações".
/// Só lê: nada aqui monta, desmonta ou altera um disco.
fn build_computer(item: Option<&gio::File>, icon: Option<gio::Icon>, name: &str) -> gtk::Widget {
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_shadow_type(gtk::ShadowType::None);
    scrolled.set_size_request(280, -1);
    scrolled.set_hexpand(true);
    scrolled.set_vexpand(true);

    let background = gtk::Box::new(gtk::Orientation::Vertical, 0);
    background.style_context().add_class("view");
    background.set_vexpand(true);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(CONTENT_MARGIN);
    content.set_margin_bottom(CONTENT_MARGIN);
    content.set_margin_start(CONTENT_MARGIN);
    content.set_margin_end(CONTENT_MARGIN);
    content.set_valign(gtk::Align::Start);
    background.pack_start(&content, false, false, 0);
    scrolled.add(&background);

    let image = match icon {
        Some(icon) => gtk::Image::from_gicon(&icon, gtk::IconSize::Dialog),
        None => gtk::Image::from_icon_name(Some("drive-harddisk"), gtk::IconSize::Dialog),
    };
    image.set_pixel_size(128);
    image.set_size_request(-1, 160);
    image.set_halign(gtk::Align::Center);
    content.pack_start(&image, false, false, 0);

    let name_label = gtk::Label::new(None);
    name_label.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(name)));
    name_label.set_line_wrap(true);
    name_label.set_line_wrap_mode(pango::WrapMode::WordChar);
    name_label.set_justify(gtk::Justification::Center);
    name_label.set_max_width_chars(30);
    name_label.set_selectable(true);
    name_label.set_margin_top(6);
    content.pack_start(&name_label, false, false, 0);

    let item = item.cloned();
    let (content_w, name_w) = (content.downgrade(), name_label.downgrade());
    // Começa já: a leitura do sistema corre junto com a do disco.
    let system = crate::sysinfo::rows();
    glib::MainContext::default().spawn_local(async move {
        let disk = match &item {
            Some(file) => glib::future_with_timeout(DISK_TIMEOUT, disk_rows(file))
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let system = system.await;
        // O painel pode ter saído da tela enquanto lia.
        let (Some(content), Some(name_label)) = (content_w.upgrade(), name_w.upgrade()) else {
            return;
        };
        // O botão de copiar vai no título da primeira seção.
        let mut copy = Some(copy_info_button(&content, &name_label));
        if !disk.is_empty() {
            add_section_with(&content, tr!("Uso do disco"), &disk, copy.take());
        }
        if !system.is_empty() {
            add_section_with(&content, tr!("Este computador"), &system, copy.take());
        }
    });
    scrolled.upcast()
}

/// Onde o disco está montado, sistema de arquivos e espaço (o mesmo que a
/// janela de propriedades do disco mostra).
async fn disk_rows(file: &gio::File) -> Vec<(String, String)> {
    let Some(place) = crate::mountable::mounted_location(file).await else {
        return vec![(tr!("Montado em").to_string(), tr!("Não montado").to_string())];
    };
    let mut rows = vec![(tr!("Montado em").to_string(), place.parse_name().to_string())];
    let Ok(fs) = place
        .query_filesystem_info_future(
            "filesystem::size,filesystem::used,filesystem::free,filesystem::type",
            glib::Priority::DEFAULT,
        )
        .await
    else {
        return rows;
    };
    if let Some(t) = fs.attribute_string("filesystem::type") {
        rows.push((tr!("Sistema de arquivos").to_string(), t.to_string()));
    }
    let total = fs.attribute_uint64("filesystem::size");
    if total == 0 {
        return rows;
    }
    let free = fs.has_attribute("filesystem::free").then(|| fs.attribute_uint64("filesystem::free"));
    let used = if fs.has_attribute("filesystem::used") {
        Some(fs.attribute_uint64("filesystem::used"))
    } else {
        free.map(|f| total.saturating_sub(f))
    };
    let percent = |part: u64| format!("{} ({}%)", util::format_size(part), part.saturating_mul(100) / total);
    rows.push((tr!("Capacidade").to_string(), util::format_size(total)));
    if let Some(u) = used {
        rows.push((tr!("Usado").to_string(), percent(u)));
    }
    if let Some(f) = free {
        rows.push((tr!("Livre").to_string(), percent(f)));
    }
    rows
}

/// Nome dado aos títulos de seção, para o botão de copiar achá-los.
const HEADING_NAME: &str = "preview-section-heading";

/// Botão sem borda com o ícone de copiar. Ao clicar, junta o nome do
/// arquivo e todas as seções visíveis ("Informações", "Origem", "Detalhes
/// da foto"...) como texto e põe na área de transferência. O texto é
/// montado na hora do clique, então inclui as seções que chegaram depois.
fn copy_info_button(content: &gtk::Box, name_label: &gtk::Label) -> gtk::Button {
    let content = content.downgrade();
    let name_label = name_label.downgrade();
    copy_button(move || {
        let (content, name_label) = (content.upgrade()?, name_label.upgrade()?);
        Some(info_text(&content, &name_label.text()))
    })
}

/// Botão discreto "Copiar informações" (ícone de copiar, sem borda). O
/// texto vem de `text` na hora do clique; depois de copiar, o ícone vira
/// um "✓" por um instante. Usado no painel e na janela de propriedades.
pub(crate) fn copy_button(text: impl Fn() -> Option<String> + 'static) -> gtk::Button {
    let button = gtk::Button::from_icon_name(Some("edit-copy-symbolic"), gtk::IconSize::Menu);
    button.set_relief(gtk::ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(tr!("Copiar informações")));
    button.connect_clicked(move |button| {
        let Some(text) = text() else {
            return;
        };
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
        // Confirmação: o ícone vira um "✓" por um instante.
        button.set_image(Some(&gtk::Image::from_icon_name(
            Some("object-select-symbolic"),
            gtk::IconSize::Menu,
        )));
        let button = button.downgrade();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            if let Some(button) = button.upgrade() {
                button.set_image(Some(&gtk::Image::from_icon_name(
                    Some("edit-copy-symbolic"),
                    gtk::IconSize::Menu,
                )));
            }
        });
    });
    button
}

/// Texto com o nome e as seções do painel, uma linha "Chave: valor" por item.
fn info_text(content: &gtk::Box, name: &str) -> String {
    fn heading_in(widget: &gtk::Widget) -> Option<String> {
        if widget.widget_name() == HEADING_NAME {
            return widget.downcast_ref::<gtk::Label>().map(|l| l.text().to_string());
        }
        // O título "Informações" fica dentro de uma caixa, ao lado do botão.
        widget
            .downcast_ref::<gtk::Box>()?
            .children()
            .iter()
            .find_map(heading_in)
    }
    let mut out = name.to_string();
    for child in content.children() {
        if !child.is_visible() {
            continue;
        }
        if let Some(title) = heading_in(&child) {
            out.push_str(&format!("\n\n{title}"));
        } else if let Some(grid) = child.downcast_ref::<gtk::Grid>() {
            push_grid_rows(&mut out, grid);
        }
    }
    out.push('\n');
    out
}

/// Botão discreto (como o de copiar) que abre a janela de Propriedades.
fn properties_button(file: &gio::File) -> gtk::Button {
    let button = gtk::Button::from_icon_name(Some("document-properties-symbolic"), gtk::IconSize::Menu);
    button.set_relief(gtk::ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_valign(gtk::Align::Center);
    button.set_tooltip_text(Some(tr!("Propriedades")));
    let file = file.clone();
    button.connect_clicked(move |button| {
        let parent = button.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok());
        crate::properties::show(parent.as_ref(), &file);
    });
    button
}

/// Acrescenta uma linha "\nChave: valor" por linha da grade (colunas 0 e 1).
pub(crate) fn push_grid_rows(out: &mut String, grid: &gtk::Grid) {
    let text = |w: Option<gtk::Widget>| {
        w.and_then(|w| w.downcast::<gtk::Label>().ok())
            .map(|l| l.text().to_string())
            .unwrap_or_default()
    };
    let mut row = 0;
    while let Some(key) = grid.child_at(0, row) {
        let (key, value) = (text(Some(key)), text(grid.child_at(1, row)));
        out.push_str(&format!("\n{key}: {value}"));
        row += 1;
    }
}

/// Mais uma seção de informações no fim do painel (ex.: "Detalhes da foto").
pub(crate) fn add_section(content: &gtk::Box, title: &str, rows: &[(String, String)]) {
    add_section_with(content, title, rows, None);
}

/// Seção com, opcionalmente, um botão ao lado do título (o de copiar).
fn add_section_with(content: &gtk::Box, title: &str, rows: &[(String, String)], button: Option<gtk::Button>) {
    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    separator.set_margin_top(12);
    separator.set_margin_bottom(6);
    content.pack_start(&separator, false, false, 0);
    let heading = gtk::Label::new(None);
    heading.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(title)));
    heading.set_xalign(0.0);
    heading.set_widget_name(HEADING_NAME);
    match button {
        // Como em "Informações": título e botão numa caixa (info_text
        // acha o título dentro dela).
        Some(button) => {
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            header.pack_start(&heading, true, true, 0);
            header.pack_end(&button, false, false, 0);
            content.pack_start(&header, false, false, 0);
        }
        None => content.pack_start(&heading, false, false, 0),
    }
    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(4);
    grid.set_margin_top(4);
    for (i, (key, value)) in rows.iter().enumerate() {
        add_row(&grid, i as i32, key).set_text(value);
    }
    content.pack_start(&grid, false, false, 0);
    content.show_all();
}

/// "Calculando…" e depois "1,2 GB em 3.456 itens". Para se o painel fechar.
fn show_folder_size(dir: &gio::File, label: &gtk::Label) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    label.set_text(tr!("Calculando…"));
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    label.connect_destroy(move |_| c.store(true, Ordering::Relaxed));
    let dir = dir.clone();
    let label = label.downgrade();
    glib::MainContext::default().spawn_local(async move {
        let c = cancel.clone();
        let result = gio::spawn_blocking(move || crate::listing::folder_size(&dir, &c)).await;
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if let (Ok((bytes, items)), Some(label)) = (result, label.upgrade()) {
            let items_text = trn!("{} item", "{} itens", items, group_thousands(items));
            label.set_text(&tr!("{} em {}", util::format_size(bytes), items_text));
        }
    });
}

fn add_row(grid: &gtk::Grid, row: i32, title: &str) -> gtk::Label {
    let key = gtk::Label::new(Some(title));
    key.style_context().add_class("dim-label");
    key.set_xalign(1.0);
    key.set_valign(gtk::Align::Start);
    grid.attach(&key, 0, row, 1, 1);

    let value = gtk::Label::new(Some("—"));
    value.set_xalign(0.0);
    value.set_hexpand(true);
    value.set_line_wrap(true);
    value.set_line_wrap_mode(pango::WrapMode::WordChar);
    value.set_max_width_chars(28);
    value.set_selectable(true);
    grid.attach(&value, 1, row, 1, 1);
    value
}

/// 1234567 -> "1.234.567"
fn group_thousands(n: u64) -> String {
    crate::i18n::format_number(n)
}

/// Lê o começo de um arquivo de texto sem travar a interface.
async fn read_text_snippet(file: &gio::File) -> Option<String> {
    let stream = file.read_future(glib::Priority::DEFAULT).await.ok()?;
    let bytes = stream
        .read_bytes_future(TEXT_SNIPPET_BYTES, glib::Priority::DEFAULT)
        .await
        .ok()?;
    let _ = stream.close_future(glib::Priority::DEFAULT).await;
    snippet_from_bytes(&bytes, bytes.len() >= TEXT_SNIPPET_BYTES)
}

/// Trecho de texto a partir dos bytes lidos (`more`: o arquivo continua).
fn snippet_from_bytes(data: &[u8], more: bool) -> Option<String> {
    if data.is_empty() || data.contains(&0) {
        return None; // parece binário
    }
    let text = String::from_utf8_lossy(data);
    let mut snippet: String = text
        .lines()
        .take(TEXT_SNIPPET_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if more {
        snippet.push_str("\n…");
    }
    Some(snippet)
}

/// Até 3 ícones dos itens, um levemente deslocado sobre o outro (`size` é o
/// tamanho de cada ícone). Usado no painel e na janela de propriedades.
pub(crate) fn stacked_icons(items: &[crate::item_view::Selected], size: i32) -> gtk::Overlay {
    let (dx, dy) = (size * 3 / 14, size * 3 / 28);
    let stack = gtk::Overlay::new();
    let shown: Vec<_> = items.iter().take(3).collect();
    let base = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let extra = shown.len().saturating_sub(1) as i32;
    base.set_size_request(size + size / 7 + dx * extra, size + size / 7 + dy * extra);
    stack.add(&base);
    for (i, item) in shown.iter().rev().enumerate() {
        let image = match item.info.icon() {
            Some(icon) => gtk::Image::from_gicon(&icon, gtk::IconSize::Dialog),
            None => gtk::Image::from_icon_name(Some("text-x-generic"), gtk::IconSize::Dialog),
        };
        image.set_pixel_size(size);
        image.set_halign(gtk::Align::Start);
        image.set_valign(gtk::Align::Start);
        let offset = (shown.len() - 1 - i) as i32;
        image.set_margin_start(dx * offset);
        image.set_margin_top(dy * offset);
        stack.add_overlay(&image);
    }
    stack
}

/// Painel para vários itens selecionados: ícones empilhados,
/// quantidade e tamanho total.
pub fn build_multi(items: &[crate::item_view::Selected]) -> gtk::Widget {
    let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_shadow_type(gtk::ShadowType::None);
    scrolled.set_size_request(280, -1);
    scrolled.set_hexpand(true);
    scrolled.set_vexpand(true);

    let background = gtk::Box::new(gtk::Orientation::Vertical, 0);
    background.style_context().add_class("view");
    background.set_vexpand(true);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    content.set_margin_start(18);
    content.set_margin_end(18);
    content.set_valign(gtk::Align::Start);
    background.pack_start(&content, false, false, 0);
    scrolled.add(&background);

    let stack = stacked_icons(items, 112);
    stack.set_halign(gtk::Align::Center);
    content.pack_start(&stack, false, false, 0);

    let title = gtk::Label::new(None);
    title.set_markup(&tr!("<b>{} itens</b>", items.len()));
    title.set_margin_top(10);
    content.pack_start(&title, false, false, 0);

    let files: Vec<_> = items.iter().filter(|i| !i.is_dir()).collect();
    let folders = items.len() - files.len();
    let bytes: u64 = files.iter().map(|i| i.info.size().max(0) as u64).sum();
    let mut summary = Vec::new();
    if !files.is_empty() {
        summary.push(trn!("{} arquivo — {}", "{} arquivos — {}", files.len(), files.len(), util::format_size(bytes)));
    }
    if folders > 0 {
        summary.push(trn!("{} pasta", "{} pastas", folders));
    }
    let detail = gtk::Label::new(Some(&summary.join("\n")));
    detail.style_context().add_class("dim-label");
    detail.set_justify(gtk::Justification::Center);
    content.pack_start(&detail, false, false, 0);

    scrolled.upcast()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itens_de_computer() {
        assert!(is_computer_item(&gio::File::for_uri("computer:///Pen.drive")));
        assert!(is_computer_item(&gio::File::for_uri("computer:///root.link")));
        // A própria pasta tem painel à parte; outros lugares não contam.
        assert!(!is_computer_item(&gio::File::for_uri(COMPUTER_URI)));
        assert!(!is_computer_item(&gio::File::for_uri("network:///smb-root.mount")));
        assert!(!is_computer_item(&gio::File::for_path("/home")));
    }
}
