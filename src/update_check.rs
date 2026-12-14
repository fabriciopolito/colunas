//! "Verificar por atualizações" (Ajuda → Verificar por atualizações).
//!
//! Só consulta e informa: pergunta ao GitHub qual é o último Release publicado,
//! compara com a versão instalada (a do Cargo.toml) e mostra o resultado com
//! um botão para abrir a página do Release. Não baixa nem instala nada.
//!
//! A consulta roda o `curl` (ou o `wget`, se não houver `curl`) em segundo
//! plano, para não acrescentar uma biblioteca HTTP inteira ao programa por
//! causa de uma única requisição. A interface não trava enquanto espera.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

/// Último Release publicado (a API ignora rascunhos e pré-lançamentos).
const API_URL: &str = "https://api.github.com/repos/fabriciopolito/colunas/releases/latest";
/// Lista de Releases, oferecida quando a consulta falha.
const RELEASES_URL: &str = "https://github.com/fabriciopolito/colunas/releases";
/// Tempo máximo da consulta, em segundos.
const TIMEOUT_SECS: &str = "15";

const INSTALLED: &str = env!("CARGO_PKG_VERSION");

/// O que o GitHub respondeu sobre o último Release.
#[derive(Debug, PartialEq)]
struct Release {
    /// Como está na tag, por exemplo "v0.6.3".
    tag: String,
    /// Página do Release no GitHub.
    url: String,
}

/// Estilo próprio do diálogo. `currentColor` segue o tema (claro ou escuro),
/// como na barra de menus.
fn install_css() {
    thread_local! {
        static CSS_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if CSS_READY.with(|r| r.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(
        b".colunas-update-card { background-color: alpha(currentColor, 0.06); \
          border: 1px solid alpha(currentColor, 0.10); border-radius: 10px; padding: 10px 0; }\n\
          .colunas-update-caption { font-size: smaller; }\n\
          .colunas-update-version { font-size: x-large; }",
    );
    if let Some(screen) = gtk::gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(&screen, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

/// Uma coluna do cartão de versões: legenda pequena em cima, versão embaixo.
fn version_column(caption: &str, version: &str) -> (gtk::Box, gtk::Label) {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let caption = gtk::Label::new(Some(caption));
    caption.style_context().add_class("dim-label");
    caption.style_context().add_class("colunas-update-caption");
    let value = gtk::Label::new(Some(version));
    value.style_context().add_class("colunas-update-version");
    value.set_selectable(true);
    value.set_can_focus(false);
    column.pack_start(&caption, false, false, 0);
    column.pack_start(&value, false, false, 0);
    (column, value)
}

pub fn show(parent: &gtk::Window) {
    install_css();

    let dialog = gtk::Dialog::with_buttons(
        Some(tr!("Verificar por atualizações")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[],
    );
    dialog.set_resizable(false);
    dialog.set_default_width(420);
    dialog.set_skip_taskbar_hint(true);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_border_width(24);
    content.set_margin_bottom(6);
    dialog.content_area().pack_start(&content, true, true, 0);

    // Ícone grande: o spinner enquanto consulta, depois o ícone do resultado.
    let status_icon = gtk::Stack::new();
    status_icon.set_transition_type(gtk::StackTransitionType::Crossfade);
    status_icon.set_transition_duration(200);
    status_icon.set_halign(gtk::Align::Center);
    status_icon.set_size_request(64, 64);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(40, 40);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.start();
    let image = gtk::Image::new();
    image.set_pixel_size(64);
    status_icon.add_named(&spinner, "spinner");
    status_icon.add_named(&image, "image");
    content.pack_start(&status_icon, false, false, 0);

    let title = gtk::Label::new(None);
    title.set_markup(&format!(
        "<span size='x-large' weight='bold'>{}</span>",
        glib::markup_escape_text(tr!("Verificando atualizações…"))
    ));
    title.set_justify(gtk::Justification::Center);
    title.set_line_wrap(true);
    title.set_max_width_chars(36);
    title.set_margin_top(14);
    content.pack_start(&title, false, false, 0);

    let subtitle = gtk::Label::new(Some(tr!("Consultando o GitHub…")));
    subtitle.style_context().add_class("dim-label");
    subtitle.set_justify(gtk::Justification::Center);
    subtitle.set_line_wrap(true);
    subtitle.set_max_width_chars(46);
    subtitle.set_margin_top(6);
    subtitle.set_selectable(true);
    subtitle.set_can_focus(false);
    content.pack_start(&subtitle, false, false, 0);

    // Cartão "Instalada → Mais recente".
    let card = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    card.style_context().add_class("colunas-update-card");
    card.set_halign(gtk::Align::Center);
    card.set_margin_top(20);
    card.set_border_width(18);
    let (installed_column, _) = version_column(tr!("Instalada"), INSTALLED);
    let (latest_column, latest_value) = version_column(tr!("Mais recente"), "…");
    let arrow = gtk::Image::from_icon_name(Some("go-next-symbolic"), gtk::IconSize::Button);
    arrow.style_context().add_class("dim-label");
    card.pack_start(&installed_column, false, false, 12);
    card.pack_start(&arrow, false, false, 0);
    card.pack_start(&latest_column, false, false, 12);
    content.pack_start(&card, false, false, 0);

    let close = dialog.add_button(tr!("Fechar"), gtk::ResponseType::Close);
    if let Some(action_area) = close.parent() {
        if let Some(container) = action_area.downcast_ref::<gtk::Container>() {
            container.set_border_width(12);
        }

        if let Some(button_box) = action_area.downcast_ref::<gtk::ButtonBox>() {
            button_box.set_layout(gtk::ButtonBoxStyle::Center);
        }
    }

    // Endereço que o botão "Abrir página…" abre (definido com o resultado).
    let link: Rc<RefCell<Option<String>>> = Rc::default();
    {
        let link = link.clone();
        dialog.connect_response(move |d, response| {
            if response == gtk::ResponseType::Accept {
                if let Some(url) = link.borrow().clone() {
                    open_url(d.transient_for().as_ref(), url);
                }
            }
            d.close();
        });
    }
    dialog.show_all();
    status_icon.set_visible_child_name("spinner");

    let weak = dialog.downgrade();
    glib::MainContext::default().spawn_local(async move {
        let result = fetch_latest().await;
        // Fechada antes da resposta: nada a mostrar.
        let Some(dialog) = weak.upgrade().filter(|d| d.is_visible()) else {
            return;
        };
        spinner.stop();

        let set_title = |text: &str| {
            title.set_markup(&format!(
                "<span size='x-large' weight='bold'>{}</span>",
                glib::markup_escape_text(text)
            ));
        };
        match result {
            Ok(release) => {
                let latest = release.tag.trim_start_matches(['v', 'V']).to_string();
                let (icon, heading, detail, highlight) = match compare_versions(INSTALLED, &release.tag) {
                    Some(Ordering::Less) => (
                        "software-update-available-symbolic",
                        tr!("Há uma atualização disponível"),
                        tr!("Uma nova versão do Colunas foi publicada. Veja as novidades e baixe pela página do Release."),
                        true,
                    ),
                    Some(Ordering::Greater) => (
                        "dialog-information-symbolic",
                        tr!("Você usa uma versão mais nova que a última publicada"),
                        tr!("Esta versão ainda não foi publicada como Release no GitHub."),
                        false,
                    ),
                    _ => (
                        "emblem-ok-symbolic",
                        tr!("O Colunas está atualizado"),
                        tr!("Você já usa a versão mais recente publicada."),
                        false,
                    ),
                };
                image.set_from_icon_name(Some(icon), gtk::IconSize::Dialog);
                set_title(heading);
                subtitle.set_text(detail);
                if highlight {
                    latest_value.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&latest)));
                } else {
                    latest_value.set_text(&latest);
                }
                *link.borrow_mut() = Some(release.url);
                let open = dialog.add_button(tr!("Abrir página do Release"), gtk::ResponseType::Accept);
                if highlight {
                    open.style_context().add_class("suggested-action");
                    dialog.set_default_response(gtk::ResponseType::Accept);
                } else {
                    dialog.set_default_response(gtk::ResponseType::Close);
                }
            }
            Err(detail) => {
                image.set_from_icon_name(Some("network-error-symbolic"), gtk::IconSize::Dialog);
                set_title(tr!("Não foi possível verificar atualizações"));
                subtitle.set_text(&detail);
                latest_value.set_text("—");
                *link.borrow_mut() = Some(RELEASES_URL.to_string());
                dialog.add_button(tr!("Abrir página de Releases"), gtk::ResponseType::Accept);
                dialog.set_default_response(gtk::ResponseType::Close);
            }
        }
        image.set_pixel_size(64);
        status_icon.set_visible_child_name("image");
    });
}

/// Abre um endereço no navegador padrão; avisa se não conseguir.
fn open_url(parent: Option<&gtk::Window>, url: String) {
    let parent = parent.cloned();
    glib::MainContext::default().spawn_local(async move {
        if let Err(err) = gio::AppInfo::launch_default_for_uri_future(&url, None::<&gio::AppLaunchContext>).await {
            crate::util::show_error(parent.as_ref(), &tr!("Não foi possível abrir “{}”", url), err.message());
        }
    });
}

/// Pergunta ao GitHub qual é o último Release. O erro já vem pronto para
/// mostrar ao usuário.
async fn fetch_latest() -> Result<Release, String> {
    let user_agent = format!("Colunas/{INSTALLED}");
    let curl: Vec<&str> = vec![
        "curl", "--silent", "--show-error", "--fail", "--location",
        "--max-time", TIMEOUT_SECS,
        "--header", "Accept: application/vnd.github+json",
        "--user-agent", &user_agent,
        API_URL,
    ];
    let user_agent_header = format!("--user-agent={user_agent}");
    let timeout = format!("--timeout={TIMEOUT_SECS}");
    let wget: Vec<&str> = vec![
        "wget", "--quiet", "--output-document=-", &timeout, "--tries=1",
        "--header=Accept: application/vnd.github+json",
        &user_agent_header,
        API_URL,
    ];

    let mut last_error = None;
    for argv in [curl, wget] {
        if glib::find_program_in_path(argv[0]).is_none() {
            continue;
        }
        let argv: Vec<&OsStr> = argv.iter().map(OsStr::new).collect();
        let flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
        let process = gio::Subprocess::newv(&argv, flags).map_err(|e| e.message().to_string())?;
        let (stdout, stderr) = process
            .communicate_utf8_future(None)
            .await
            .map_err(|e| e.message().to_string())?;
        if !process.is_successful() {
            let stderr = stderr.map(|s| s.trim().to_string()).unwrap_or_default();
            last_error = Some(if stderr.is_empty() {
                tr!("Sem resposta do GitHub. Confira a conexão com a internet.").to_string()
            } else {
                format!("{}\n{}", tr!("Sem resposta do GitHub. Confira a conexão com a internet."), stderr)
            });
            break;
        }
        return parse_release(stdout.as_deref().unwrap_or(""))
            .ok_or_else(|| tr!("O GitHub respondeu em um formato inesperado.").to_string());
    }
    Err(last_error.unwrap_or_else(|| {
        tr!("Para verificar atualizações é preciso ter o curl ou o wget instalado.").to_string()
    }))
}

/// Lê a tag e a página do Release na resposta JSON da API do GitHub.
fn parse_release(json: &str) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = value.get("tag_name")?.as_str()?.trim().to_string();
    let url = value.get("html_url")?.as_str()?.to_string();
    if tag.is_empty() || !url.starts_with("https://github.com/") {
        return None;
    }
    Some(Release { tag, url })
}

/// Números de uma versão: "v0.6.3" → [0, 6, 3]. Ignora o "v" do começo e
/// sufixos como "-beta" ou "+build". `None` se não for uma versão.
fn parse_version(text: &str) -> Option<Vec<u64>> {
    let core = text
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// Compara duas versões pelos números ("0.6.10" é maior que "0.6.9";
/// "1.0" é igual a "1.0.0"). `None` se alguma não for uma versão.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let mut a = parse_version(a)?;
    let mut b = parse_version(b)?;
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    Some(a.cmp(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compara_versoes() {
        assert_eq!(compare_versions("0.6.3", "v0.6.3"), Some(Ordering::Equal));
        assert_eq!(compare_versions("0.6.3", "v0.6.4"), Some(Ordering::Less));
        assert_eq!(compare_versions("0.6.9", "v0.6.10"), Some(Ordering::Less));
        assert_eq!(compare_versions("0.7.0", "v0.6.10"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.0", "1.0.0"), Some(Ordering::Equal));
        assert_eq!(compare_versions("0.6.3", "V1.0.0-beta"), Some(Ordering::Less));
        assert_eq!(compare_versions("0.6.3", "lançamento"), None);
        assert_eq!(compare_versions("0.6.3", ""), None);
    }

    #[test]
    fn le_resposta_do_github() {
        let json = r#"{"tag_name": "v0.6.3", "html_url": "https://github.com/fabriciopolito/colunas/releases/tag/v0.6.3", "draft": false}"#;
        assert_eq!(
            parse_release(json),
            Some(Release {
                tag: "v0.6.3".into(),
                url: "https://github.com/fabriciopolito/colunas/releases/tag/v0.6.3".into(),
            })
        );
        assert_eq!(parse_release(r#"{"message": "Not Found"}"#), None);
        assert_eq!(parse_release("não é json"), None);
        // Só abre páginas do próprio GitHub.
        assert_eq!(parse_release(r#"{"tag_name": "v1", "html_url": "https://exemplo.com/x"}"#), None);
    }
}
