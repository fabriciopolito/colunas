//! "Verificar por atualizações" (Ajuda → Verificar por atualizações).
//!
//! Só consulta quando o usuário abre esta janela (nada automático nem em
//! segundo plano): pergunta ao GitHub qual é o último Release publicado,
//! compara com a versão instalada (a do Cargo.toml) e mostra o resultado.
//!
//! Também mostra como o Colunas foi instalado (`update_env`). Havendo versão
//! nova e uma instalação reconhecida, oferece "Atualizar agora", que segue o
//! mesmo caminho da instalação (`update_install`), com as etapas, o
//! andamento e o log em "Detalhes"; no fim, oferece reiniciar o Colunas.
//!
//! A consulta roda o `curl` (ou o `wget`, se não houver `curl`) em segundo
//! plano, para não acrescentar uma biblioteca HTTP inteira ao programa por
//! causa de uma única requisição. A interface não trava enquanto espera.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::update_env::{Blocker, Env, Manager, Method};
use crate::update_install::{self as install, After, Asset, Failure, Installed, StepState};

/// Lista de Releases, oferecida quando a consulta falha.
const RELEASES_URL: &str = "https://github.com/fabriciopolito/colunas/releases";
/// Tempo máximo da consulta, em segundos.
const TIMEOUT_SECS: &str = "15";

const INSTALLED: &str = env!("CARGO_PKG_VERSION");

/// O que o GitHub respondeu sobre o último Release.
#[derive(Clone, Debug, PartialEq)]
struct Release {
    /// Como está na tag, por exemplo "v0.6.3".
    tag: String,
    /// Página do Release no GitHub.
    url: String,
    /// Arquivos anexados.
    assets: Vec<Asset>,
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
          .colunas-update-version { font-size: x-large; }\n\
          .colunas-update-env { font-size: smaller; }\n\
          .colunas-update-log { font-family: monospace; font-size: smaller; }",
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

/// Os widgets e o estado da janela.
struct Ui {
    dialog: gtk::Dialog,
    status_icon: gtk::Stack,
    spinner: gtk::Spinner,
    image: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    latest_value: gtk::Label,
    env_label: gtk::Label,
    restore_button: gtk::Button,
    progress_box: gtk::Box,
    steps_box: gtk::Box,
    steps: RefCell<Vec<(gtk::Stack, gtk::Label)>>,
    current_step: Cell<Option<usize>>,
    progress: gtk::ProgressBar,
    pulse: RefCell<Option<glib::SourceId>>,
    expander: gtk::Expander,
    log: gtk::TextBuffer,
    log_view: gtk::TextView,
    buttons: gtk::ButtonBox,
    cancel_button: RefCell<Option<gtk::Button>>,
    /// Andamento em curso; `Some` enquanto dá para cancelar.
    cancellable: RefCell<Option<gio::Cancellable>>,
    /// Em andamento (fechar a janela não pode interromper uma troca).
    busy: Cell<bool>,
    /// Já começou uma atualização ou restauração: a consulta inicial não
    /// mexe mais na janela.
    started: Cell<bool>,
    can_cancel: Cell<bool>,
    closed: Cell<bool>,
    env: RefCell<Option<Env>>,
    release: RefCell<Option<Release>>,
    /// Endereço do botão "Abrir página…".
    link: RefCell<Option<String>>,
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
    dialog.set_default_width(460);
    dialog.set_skip_taskbar_hint(true);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_border_width(24);
    content.set_margin_bottom(0);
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
    title.set_justify(gtk::Justification::Center);
    title.set_line_wrap(true);
    title.set_max_width_chars(36);
    title.set_margin_top(14);
    content.pack_start(&title, false, false, 0);

    let subtitle = gtk::Label::new(Some(tr!("Consultando o GitHub…")));
    subtitle.style_context().add_class("dim-label");
    subtitle.set_justify(gtk::Justification::Center);
    subtitle.set_line_wrap(true);
    subtitle.set_max_width_chars(50);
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

    // Como está instalado (preenchido depois da detecção).
    let env_label = gtk::Label::new(None);
    env_label.style_context().add_class("dim-label");
    env_label.style_context().add_class("colunas-update-env");
    env_label.set_justify(gtk::Justification::Center);
    env_label.set_line_wrap(true);
    env_label.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
    env_label.set_max_width_chars(60);
    env_label.set_margin_top(16);
    env_label.set_selectable(true);
    env_label.set_can_focus(false);
    content.pack_start(&env_label, false, false, 0);

    let restore_button = gtk::Button::new();
    restore_button.style_context().add_class("flat");
    restore_button.set_halign(gtk::Align::Center);
    restore_button.set_no_show_all(true);
    content.pack_start(&restore_button, false, false, 0);

    // Andamento: etapas, barra e o log recolhido.
    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    progress_box.set_margin_top(18);
    progress_box.set_no_show_all(true);
    let steps_box = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    steps_box.set_halign(gtk::Align::Center);
    progress_box.pack_start(&steps_box, false, false, 0);
    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    progress.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    progress_box.pack_start(&progress, false, false, 0);
    let expander = gtk::Expander::new(Some(tr!("Detalhes")));
    let log = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
    let log_view = gtk::TextView::with_buffer(&log);
    log_view.set_editable(false);
    log_view.set_cursor_visible(false);
    log_view.set_wrap_mode(gtk::WrapMode::WordChar);
    log_view.set_left_margin(6);
    log_view.set_right_margin(6);
    log_view.style_context().add_class("colunas-update-log");
    let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    scroll.set_shadow_type(gtk::ShadowType::In);
    scroll.set_size_request(-1, 170);
    scroll.set_margin_top(6);
    scroll.add(&log_view);
    expander.add(&scroll);
    progress_box.pack_start(&expander, false, false, 0);
    content.pack_start(&progress_box, false, false, 0);

    let buttons = gtk::ButtonBox::new(gtk::Orientation::Horizontal);
    buttons.set_layout(gtk::ButtonBoxStyle::Center);
    buttons.set_spacing(6);
    buttons.set_border_width(12);
    buttons.set_margin_top(6);
    dialog.content_area().pack_end(&buttons, false, false, 0);

    let ui = Rc::new(Ui {
        dialog: dialog.clone(),
        status_icon,
        spinner,
        image,
        title,
        subtitle,
        latest_value,
        env_label,
        restore_button,
        progress_box,
        steps_box,
        steps: RefCell::default(),
        current_step: Cell::new(None),
        progress,
        pulse: RefCell::default(),
        expander,
        log,
        log_view,
        buttons,
        cancel_button: RefCell::default(),
        cancellable: RefCell::default(),
        busy: Cell::new(false),
        started: Cell::new(false),
        can_cancel: Cell::new(false),
        closed: Cell::new(false),
        env: RefCell::default(),
        release: RefCell::default(),
        link: RefCell::default(),
    });
    ui.set_title(tr!("Verificando atualizações…"));
    ui.set_buttons(vec![close_button(&ui)]);

    {
        let ui = ui.clone();
        dialog.connect_delete_event(move |_, _| {
            if ui.busy.get() {
                if ui.can_cancel.get() {
                    ui.cancel();
                } else {
                    // Trocando arquivos: fechar agora poderia deixar a instalação pela metade.
                    ui.subtitle.set_text(tr!("Espere terminar: a instalação não pode ser interrompida nesta etapa."));
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
    {
        let ui = ui.clone();
        dialog.connect_destroy(move |_| {
            ui.closed.set(true);
            ui.stop_pulse();
            if let Some(c) = ui.cancellable.borrow_mut().take() {
                c.cancel();
            }
        });
    }
    {
        let ui2 = ui.clone();
        ui.restore_button.connect_clicked(move |_| start_restore(&ui2));
    }
    dialog.show_all();
    ui.status_icon.set_visible_child_name("spinner");

    glib::MainContext::default().spawn_local(check(ui));
}

/// Detecta a instalação e consulta o último Release.
async fn check(ui: Rc<Ui>) {
    let env = detect().await;
    if ui.closed.get() || ui.started.get() {
        return;
    }
    ui.show_env(&env, false);
    let replaced = env.replaced;
    *ui.env.borrow_mut() = Some(env);
    if replaced {
        // Já atualizado, falta reiniciar: não precisa consultar nada.
        ui.latest_value.set_text("—");
        ui.show_icon("software-update-available-symbolic");
        ui.set_title(tr!("Uma atualização já foi instalada"));
        ui.subtitle.set_text(tr!("Feche e abra o Colunas para começar a usar a nova versão."));
        ui.set_buttons(vec![close_button(&ui), restart_button(&ui)]);
        return;
    }

    let result = fetch_latest().await;
    if ui.closed.get() || ui.started.get() {
        return;
    }
    match result {
        Ok(release) => {
            let latest = release.tag.trim_start_matches(['v', 'V']).to_string();
            let order = compare_versions(INSTALLED, &release.tag);
            let can = ui.env.borrow().as_ref().map(|e| e.can_update()).unwrap_or(false);
            let (icon, heading, detail) = match order {
                Some(Ordering::Less) if can => (
                    "software-update-available-symbolic",
                    tr!("Há uma atualização disponível"),
                    tr!("Uma nova versão do Colunas foi publicada. O Colunas pode se atualizar sozinho, do mesmo jeito que foi instalado; depois, é preciso fechar e abrir o Colunas para usar a versão nova."),
                ),
                Some(Ordering::Less) => (
                    "software-update-available-symbolic",
                    tr!("Há uma atualização disponível"),
                    tr!("Uma nova versão do Colunas foi publicada. Veja as novidades e baixe pela página do Release."),
                ),
                Some(Ordering::Greater) => (
                    "dialog-information-symbolic",
                    tr!("Você usa uma versão mais nova que a última publicada"),
                    tr!("Esta versão ainda não foi publicada como Release no GitHub."),
                ),
                _ => (
                    "emblem-ok-symbolic",
                    tr!("O Colunas está atualizado"),
                    tr!("Você já usa a versão mais recente publicada."),
                ),
            };
            let newer = order == Some(Ordering::Less);
            ui.show_icon(icon);
            ui.set_title(heading);
            ui.subtitle.set_text(detail);
            if newer {
                ui.latest_value.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&latest)));
            } else {
                ui.latest_value.set_text(&latest);
            }
            if let Some(env) = ui.env.borrow().as_ref() {
                // O motivo de não atualizar sozinho só interessa havendo versão nova.
                ui.show_env(env, newer);
            }
            *ui.link.borrow_mut() = Some(release.url.clone());
            *ui.release.borrow_mut() = Some(release);
            let mut list = vec![close_button(&ui), open_button(&ui, tr!("Abrir página do Release"), newer && !can)];
            if newer && can {
                list.push(update_button(&ui));
            }
            ui.set_buttons(list);
        }
        Err(detail) => {
            ui.show_icon("network-error-symbolic");
            ui.set_title(tr!("Não foi possível verificar atualizações"));
            ui.subtitle.set_text(&detail);
            ui.latest_value.set_text("—");
            *ui.link.borrow_mut() = Some(RELEASES_URL.to_string());
            ui.set_buttons(vec![close_button(&ui), open_button(&ui, tr!("Abrir página de Releases"), false)]);
        }
    }
}

async fn detect() -> Env {
    let has_key = install::public_key().is_some();
    match gio::spawn_blocking(move || crate::update_env::detect(has_key)).await {
        Ok(env) => env,
        // Não deve acontecer; sem detecção, nada de atualização automática.
        Err(_) => Env {
            distro: "Linux".into(),
            arch: std::env::consts::ARCH,
            glibc: None,
            exe: std::path::PathBuf::from("colunas"),
            replaced: false,
            method: None,
            writable: false,
            blocker: None,
            backup: None,
        },
    }
}

fn method_text(env: &Env) -> String {
    match &env.method {
        Some(Method::Package(Manager::Apt)) => tr!("pacote .deb (apt)").to_string(),
        Some(Method::Package(Manager::Dnf)) => tr!("pacote .rpm (dnf)").to_string(),
        Some(Method::Package(Manager::Zypper)) => tr!("pacote .rpm (zypper)").to_string(),
        Some(Method::Package(Manager::Pacman)) => tr!("pacote do Arch (pacman)").to_string(),
        Some(Method::Binary) => tr!("binário do arquivo .tar.gz").to_string(),
        Some(Method::Source { repo }) => tr!("código-fonte, pelo install.sh (repositório em “{}”)", repo.display()),
        None => tr!("não identificada").to_string(),
    }
}

fn blocker_text(b: &Blocker) -> String {
    match b {
        Blocker::Arch(a) => tr!("só há pacotes publicados para x86_64 (este sistema é {}).", a),
        Blocker::NotRegistered(ext) => tr!("o programa veio de um pacote {}, mas não está registrado no gerenciador de pacotes.", ext),
        Blocker::NoManager(m) => tr!("o gerenciador de pacotes {} não foi encontrado.", m),
        Blocker::OwnedBy(p) => tr!("o arquivo do programa pertence ao pacote “{}” do sistema.", p),
        Blocker::BuildDir => tr!("o Colunas está rodando da pasta de compilação (target).").to_string(),
        Blocker::SourceUnknown => tr!("não há o registro do install.sh (rodar ./install.sh uma vez cria esse registro).").to_string(),
        Blocker::MissingTool(t) => tr!("falta o programa {}.", t),
        Blocker::NoKey => tr!("esta compilação não tem a chave para conferir a assinatura das atualizações.").to_string(),
    }
}

impl Ui {
    fn set_title(&self, text: &str) {
        self.title.set_markup(&format!(
            "<span size='x-large' weight='bold'>{}</span>",
            glib::markup_escape_text(text)
        ));
    }

    fn show_icon(&self, icon: &str) {
        self.spinner.stop();
        self.image.set_from_icon_name(Some(icon), gtk::IconSize::Dialog);
        self.image.set_pixel_size(64);
        self.status_icon.set_visible_child_name("image");
    }

    fn show_spinner(&self) {
        self.spinner.start();
        self.status_icon.set_visible_child_name("spinner");
    }

    /// Linhas "Instalação" e "Sistema"; com `why`, também o motivo de não
    /// atualizar sozinho.
    fn show_env(&self, env: &Env, why: bool) {
        let mut lines = vec![
            tr!("Instalação: {} · {}", method_text(env), env.exe.display()),
            tr!("Sistema: {} · {} · glibc {}", env.distro, env.arch, env.glibc.as_deref().unwrap_or("?")),
        ];
        if why {
            if let Some(b) = &env.blocker {
                lines.push(tr!("Atualização automática indisponível: {}", blocker_text(b)));
            } else if env.can_update() && env.needs_admin() {
                lines.push(tr!("A instalação vai pedir a senha de administrador.").to_string());
            }
        }
        self.env_label.set_text(&lines.join("\n"));
        match env.backup.as_ref().filter(|_| !env.replaced) {
            Some(b) => {
                self.restore_button.set_label(&tr!("Restaurar a versão anterior ({})", b.version));
                self.restore_button.show();
            }
            None => self.restore_button.hide(),
        }
    }

    fn set_buttons(&self, list: Vec<gtk::Button>) {
        for child in self.buttons.children() {
            self.buttons.remove(&child);
        }
        *self.cancel_button.borrow_mut() = None;
        for b in &list {
            self.buttons.add(b);
        }
        self.buttons.show_all();
        if let Some(b) = list.iter().rev().find(|b| b.style_context().has_class("suggested-action")) {
            b.grab_focus();
            b.set_can_default(true);
            b.grab_default();
        } else if let Some(b) = list.first() {
            b.grab_focus();
        }
    }

    fn cancel(&self) {
        if let Some(c) = self.cancellable.borrow().as_ref() {
            c.cancel();
        }
        self.subtitle.set_text(tr!("Cancelando…"));
        if let Some(b) = self.cancel_button.borrow().as_ref() {
            b.set_sensitive(false);
        }
    }

    fn stop_pulse(&self) {
        if let Some(id) = self.pulse.borrow_mut().take() {
            id.remove();
        }
    }

    /// Prepara a página de andamento com as etapas.
    fn begin(self: &Rc<Self>, title: &str, names: &[&str]) -> gio::Cancellable {
        self.started.set(true);
        self.show_spinner();
        self.set_title(title);
        self.subtitle.set_text("");
        self.restore_button.hide();
        for child in self.steps_box.children() {
            self.steps_box.remove(&child);
        }
        let mut rows = Vec::new();
        for name in names {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let state = gtk::Stack::new();
            state.set_size_request(16, 16);
            let pending = gtk::Image::from_icon_name(Some("radio-symbolic"), gtk::IconSize::Menu);
            pending.style_context().add_class("dim-label");
            let spinner = gtk::Spinner::new();
            spinner.start();
            state.add_named(&pending, "pending");
            state.add_named(&spinner, "running");
            state.add_named(&gtk::Image::from_icon_name(Some("emblem-ok-symbolic"), gtk::IconSize::Menu), "done");
            state.add_named(&gtk::Image::from_icon_name(Some("dialog-error-symbolic"), gtk::IconSize::Menu), "failed");
            let label = gtk::Label::new(Some(name));
            label.style_context().add_class("dim-label");
            row.pack_start(&state, false, false, 0);
            row.pack_start(&label, false, false, 0);
            self.steps_box.pack_start(&row, false, false, 0);
            rows.push((state, label));
        }
        *self.steps.borrow_mut() = rows;
        self.current_step.set(None);
        self.log.set_text("");
        self.progress.set_fraction(0.0);
        self.progress.set_text(None);
        self.progress.show();
        self.progress_box.show_all();
        self.expander.set_expanded(false);

        let c = gio::Cancellable::new();
        *self.cancellable.borrow_mut() = Some(c.clone());
        self.busy.set(true);
        let cancel = gtk::Button::with_label(tr!("Cancelar"));
        {
            let ui = Rc::downgrade(self);
            cancel.connect_clicked(move |_| {
                if let Some(ui) = ui.upgrade() {
                    ui.cancel();
                }
            });
        }
        self.set_buttons(vec![cancel.clone()]);
        *self.cancel_button.borrow_mut() = Some(cancel);
        self.set_can_cancel(true);
        for (state, _) in self.steps.borrow().iter() {
            state.set_visible_child_name("pending");
        }
        c
    }

    fn set_can_cancel(&self, on: bool) {
        self.can_cancel.set(on);
        if let Some(b) = self.cancel_button.borrow().as_ref() {
            b.set_sensitive(on);
        }
    }

    /// Fim do andamento (deu certo ou não).
    fn finish(&self) {
        self.busy.set(false);
        self.can_cancel.set(false);
        *self.cancellable.borrow_mut() = None;
        self.stop_pulse();
        self.progress.hide();
    }

    fn show_success(self: &Rc<Self>, title: &str) {
        self.finish();
        self.show_icon("emblem-ok-symbolic");
        self.set_title(title);
        self.subtitle.set_text(tr!("Para usar a nova versão, feche e abra o Colunas. Até lá, continua aberta a versão que já estava rodando."));
        if let Some(env) = self.env.borrow_mut().as_mut() {
            env.replaced = true;
        }
        self.set_buttons(vec![later_button(self), restart_button(self)]);
    }

    fn show_failure(self: &Rc<Self>, f: &Failure, retry: Option<Rc<dyn Fn()>>) {
        if let Some(i) = self.current_step.get() {
            if let Some((state, _)) = self.steps.borrow().get(i) {
                state.set_visible_child_name("failed");
            }
        }
        self.finish();
        let cancelled = f.cause == tr!("A atualização foi cancelada.");
        self.show_icon(if cancelled { "dialog-information-symbolic" } else { "dialog-error-symbolic" });
        self.set_title(if cancelled { tr!("A atualização foi cancelada") } else { tr!("A atualização não foi concluída") });
        let backup = install_backup_path();
        let after = match f.after {
            After::Untouched => tr!("A instalação atual não foi alterada.").to_string(),
            After::Restored => tr!("A versão anterior foi restaurada e continua instalada.").to_string(),
            After::PackageManager => tr!("O gerenciador de pacotes não terminou. Veja em Detalhes em que ponto ele parou.").to_string(),
            After::Broken => tr!("Não foi possível pôr a versão anterior de volta. A cópia dela está em “{}”.", backup),
        };
        let text = if cancelled { after } else { format!("{}\n\n{}", f.cause, after) };
        self.subtitle.set_text(&text);
        if matches!(f.after, After::PackageManager | After::Broken) {
            self.expander.set_expanded(true);
        }
        let mut list = vec![close_button(self)];
        if let Some(retry) = retry {
            let b = gtk::Button::with_label(tr!("Tentar de novo"));
            b.connect_clicked(move |_| retry());
            list.push(b);
        }
        self.set_buttons(list);
    }
}

fn install_backup_path() -> String {
    crate::update_env::backup_dir().join("colunas").display().to_string()
}

/// O andamento que `update_install` informa vai para os widgets.
struct UiReport(Rc<Ui>);

impl install::Report for UiReport {
    fn step(&self, index: usize, state: StepState) {
        let ui = &self.0;
        if ui.closed.get() {
            return;
        }
        if let Some((stack, label)) = ui.steps.borrow().get(index) {
            let (name, dim) = match state {
                StepState::Running => ("running", false),
                StepState::Done => ("done", true),
            };
            stack.set_visible_child_name(name);
            if dim {
                label.style_context().add_class("dim-label");
            } else {
                label.style_context().remove_class("dim-label");
            }
        }
        if state == StepState::Running {
            ui.current_step.set(Some(index));
        }
    }

    fn status(&self, text: &str) {
        if !self.0.closed.get() {
            self.0.subtitle.set_text(text);
        }
    }

    fn fraction(&self, value: Option<f64>, text: &str) {
        let ui = &self.0;
        if ui.closed.get() {
            return;
        }
        ui.progress.set_text(if text.is_empty() { None } else { Some(text) });
        match value {
            Some(v) => {
                ui.stop_pulse();
                ui.progress.set_fraction(v.clamp(0.0, 1.0));
            }
            None => {
                if ui.pulse.borrow().is_none() {
                    let bar = ui.progress.clone();
                    let id = glib::timeout_add_local(std::time::Duration::from_millis(120), move || {
                        bar.pulse();
                        glib::ControlFlow::Continue
                    });
                    *ui.pulse.borrow_mut() = Some(id);
                }
            }
        }
    }

    fn log(&self, line: &str) {
        let ui = &self.0;
        if ui.closed.get() {
            return;
        }
        let mut end = ui.log.end_iter();
        if ui.log.char_count() > 0 {
            ui.log.insert(&mut end, "\n");
        }
        ui.log.insert(&mut end, line);
        // Guarda só o fim de logs muito longos (compilação).
        let lines = ui.log.line_count();
        if lines > 3000 {
            let mut start = ui.log.start_iter();
            let mut cut = ui.log.iter_at_line(lines - 3000);
            ui.log.delete(&mut start, &mut cut);
        }
        if let Some(mark) = ui.log.create_mark(None, &ui.log.end_iter(), false) {
            ui.log_view.scroll_mark_onscreen(&mark);
            ui.log.delete_mark(&mark);
        }
    }

    fn cancellable(&self, on: bool) {
        if !self.0.closed.get() {
            self.0.set_can_cancel(on);
        }
    }
}

fn close_button(ui: &Rc<Ui>) -> gtk::Button {
    let b = gtk::Button::with_label(tr!("Fechar"));
    let d = ui.dialog.downgrade();
    b.connect_clicked(move |_| {
        if let Some(d) = d.upgrade() {
            d.close();
        }
    });
    b
}

fn later_button(ui: &Rc<Ui>) -> gtk::Button {
    let b = close_button(ui);
    b.set_label(tr!("Depois"));
    b
}

fn open_button(ui: &Rc<Ui>, label: &str, suggested: bool) -> gtk::Button {
    let b = gtk::Button::with_label(label);
    if suggested {
        b.style_context().add_class("suggested-action");
    }
    let ui = Rc::downgrade(ui);
    b.connect_clicked(move |_| {
        let Some(ui) = ui.upgrade() else { return };
        if let Some(url) = ui.link.borrow().clone() {
            open_url(ui.dialog.transient_for().as_ref(), url);
        }
        ui.dialog.close();
    });
    b
}

fn update_button(ui: &Rc<Ui>) -> gtk::Button {
    let b = gtk::Button::with_label(tr!("Atualizar agora"));
    b.style_context().add_class("suggested-action");
    let ui = Rc::downgrade(ui);
    b.connect_clicked(move |_| {
        if let Some(ui) = ui.upgrade() {
            start_update(&ui);
        }
    });
    b
}

fn restart_button(ui: &Rc<Ui>) -> gtk::Button {
    let b = gtk::Button::with_label(tr!("Reiniciar o Colunas"));
    b.style_context().add_class("suggested-action");
    let ui = Rc::downgrade(ui);
    b.connect_clicked(move |_| {
        if let Some(ui) = ui.upgrade() {
            restart(&ui);
        }
    });
    b
}

/// Fecha o Colunas e abre a versão instalada, se nada estiver pendente.
fn restart(ui: &Rc<Ui>) {
    let blockers = crate::window::restart_blockers();
    if !blockers.is_empty() {
        let list: Vec<String> = blockers.iter().take(6).map(|b| format!("• {b}")).collect();
        ui.subtitle.set_text(&format!(
            "{}\n{}\n\n{}",
            tr!("Antes de reiniciar, termine ou feche:"),
            list.join("\n"),
            tr!("Depois clique em Reiniciar de novo, ou feche e abra o Colunas quando quiser.")
        ));
        return;
    }
    let exe = ui.env.borrow().as_ref().map(|e| e.exe.clone());
    let app = gio::Application::default().and_downcast::<gtk::Application>();
    let (Some(exe), Some(app)) = (exe, app) else { return };
    if let Err(e) = crate::window::restart(&app, &exe) {
        ui.subtitle.set_text(&tr!("Não foi possível reiniciar o Colunas: {}. Feche e abra o Colunas para usar a nova versão.", e));
    }
}

fn start_update(ui: &Rc<Ui>) {
    if ui.busy.get() {
        return;
    }
    let Some(release) = ui.release.borrow().clone() else { return };
    ui.started.set(true);
    // Já conta como em andamento: um segundo clique não começa outra.
    ui.busy.set(true);
    let version = release.tag.trim_start_matches(['v', 'V']).to_string();
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        // Detecta de novo: a instalação pode ter mudado desde que a janela abriu.
        let env = detect().await;
        if ui.closed.get() {
            return;
        }
        ui.show_env(&env, true);
        let retry: Rc<dyn Fn()> = {
            let ui = Rc::downgrade(&ui);
            Rc::new(move || {
                if let Some(ui) = ui.upgrade() {
                    start_update(&ui);
                }
            })
        };
        if !env.can_update() {
            let cause = env.blocker.as_ref().map(blocker_text).unwrap_or_else(|| tr!("Não foi possível identificar como o Colunas foi instalado.").to_string());
            *ui.env.borrow_mut() = Some(env);
            ui.begin(tr!("Atualizando o Colunas…"), &[]);
            ui.show_failure(&Failure { cause, after: After::Untouched }, None);
            return;
        }
        let names = install::step_names(env.method.as_ref().unwrap_or(&Method::Binary));
        *ui.env.borrow_mut() = Some(env.clone());
        let c = ui.begin(&tr!("Atualizando o Colunas para a versão {}…", version), &names);
        let report: install::R = Rc::new(UiReport(ui.clone()));
        let result = install::update(&env, &version, &release.assets, &report, &c).await;
        if ui.closed.get() {
            return;
        }
        match result {
            Ok(Installed { version }) => ui.show_success(&tr!("O Colunas foi atualizado para a versão {}", version)),
            Err(f) => ui.show_failure(&f, Some(retry)),
        }
    });
}

fn start_restore(ui: &Rc<Ui>) {
    if ui.busy.get() {
        return;
    }
    ui.started.set(true);
    ui.busy.set(true);
    ui.restore_button.hide();
    let ui = ui.clone();
    glib::MainContext::default().spawn_local(async move {
        let env = detect().await;
        if ui.closed.get() {
            return;
        }
        let Some(backup) = env.backup.clone().filter(|_| !env.replaced) else {
            ui.show_env(&env, false);
            ui.busy.set(false);
            ui.started.set(false);
            glib::MainContext::default().spawn_local(check(ui.clone()));
            return;
        };
        *ui.env.borrow_mut() = Some(env.clone());
        ui.begin(&tr!("Restaurando a versão {}…", backup.version), &install::restore_step_names());
        let report: install::R = Rc::new(UiReport(ui.clone()));
        let result = install::restore(&env, &backup, &report).await;
        if ui.closed.get() {
            return;
        }
        match result {
            Ok(Installed { version }) => ui.show_success(&tr!("A versão {} foi restaurada", version)),
            Err(f) => ui.show_failure(&f, None),
        }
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
    let server = install::server();
    let api = server.api.as_str();
    let user_agent = format!("Colunas/{INSTALLED}");
    let curl: Vec<&str> = vec![
        "curl", "--silent", "--show-error", "--fail", "--location",
        "--max-time", TIMEOUT_SECS,
        "--header", "Accept: application/vnd.github+json",
        "--user-agent", &user_agent,
        api,
    ];
    let user_agent_header = format!("--user-agent={user_agent}");
    let timeout = format!("--timeout={TIMEOUT_SECS}");
    let wget: Vec<&str> = vec![
        "wget", "--quiet", "--output-document=-", &timeout, "--tries=1",
        "--header=Accept: application/vnd.github+json",
        &user_agent_header,
        api,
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
        let test_prefix = server.allow_http.then_some(server.downloads.as_str());
        return parse_release(stdout.as_deref().unwrap_or(""), test_prefix)
            .ok_or_else(|| tr!("O GitHub respondeu em um formato inesperado.").to_string());
    }
    Err(last_error.unwrap_or_else(|| {
        tr!("Para verificar atualizações é preciso ter o curl ou o wget instalado.").to_string()
    }))
}

/// Lê a tag, a página e os arquivos do Release na resposta JSON da API do
/// GitHub. `test_prefix`: endereço do servidor de teste (só em debug).
fn parse_release(json: &str, test_prefix: Option<&str>) -> Option<Release> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = value.get("tag_name")?.as_str()?.trim().to_string();
    let url = value.get("html_url")?.as_str()?.to_string();
    let allowed = url.starts_with("https://github.com/") || test_prefix.map(|p| url.starts_with(p)).unwrap_or(false);
    if tag.is_empty() || !allowed {
        return None;
    }
    let assets = value
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some(Asset {
                        name: a.get("name")?.as_str()?.to_string(),
                        url: a.get("browser_download_url")?.as_str()?.to_string(),
                        size: a.get("size")?.as_u64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Release { tag, url, assets })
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
pub(crate) fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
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
            parse_release(json, None),
            Some(Release {
                tag: "v0.6.3".into(),
                url: "https://github.com/fabriciopolito/colunas/releases/tag/v0.6.3".into(),
                assets: vec![],
            })
        );
        assert_eq!(parse_release(r#"{"message": "Not Found"}"#, None), None);
        assert_eq!(parse_release("não é json", None), None);
        // Só abre páginas do próprio GitHub.
        assert_eq!(parse_release(r#"{"tag_name": "v1", "html_url": "https://exemplo.com/x"}"#, None), None);
    }

    #[test]
    fn le_os_arquivos_do_release() {
        let json = r#"{"tag_name": "v0.12.0", "html_url": "https://github.com/fabriciopolito/colunas/releases/tag/v0.12.0",
            "assets": [
              {"name": "SHA256SUMS", "size": 388, "browser_download_url": "https://github.com/fabriciopolito/colunas/releases/download/v0.12.0/SHA256SUMS"},
              {"name": "sem-endereco", "size": 1}
            ]}"#;
        let r = parse_release(json, None).unwrap();
        assert_eq!(
            r.assets,
            vec![Asset {
                name: "SHA256SUMS".into(),
                url: "https://github.com/fabriciopolito/colunas/releases/download/v0.12.0/SHA256SUMS".into(),
                size: 388,
            }]
        );
    }
}
