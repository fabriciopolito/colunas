//! Projetos Git na interface: o selo na barra de caminho (símbolo e
//! branch) e o painel "Projeto Git" à direita, no padrão da Prateleira.
//!
//! Só consulta: nada daqui muda o repositório. O estado vem de um processo
//! filho (ver `git`), sem travar a janela, e só com o painel aberto:
//! navegar pelas subpastas do mesmo projeto não lê de novo; F5 lê.

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::git::{
    self, Change, ChildError, Entry, Group, Head, HeadState, InProgress, LastCommit, Repo, Status, Tracking, Upstream,
};
use crate::git_windows::{self, Kind, ListWindow};
use crate::util;

/// Prazo para ler o estado (passou disso, o filho é encerrado).
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
/// Prazo próprio para comparar com o branch de origem (contar commits num
/// histórico enorme pode demorar; a lista de alterações já está na tela).
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(10);
/// Prazo para ler um arquivo do último commit.
const HEAD_FILE_TIMEOUT: Duration = Duration::from_secs(20);
/// Sem a janela de comparação aparecer nesse tempo, o temporário é apagado.
const DIFF_WINDOW_WAIT: Duration = Duration::from_secs(60);
/// Largura do painel (a mesma da Prateleira).
const WIDTH: i32 = 320;
/// Altura mínima da lista de arquivos (linha e meia: numa janela baixa ela
/// não some, e a janela não passa a exigir mais altura que o necessário). O
/// resto da altura da janela vai para ela.
const FILES_MIN_HEIGHT: i32 = 48;

/// Até quantos caracteres o branch aparece inteiro no selo.
const SHORT_NAME: usize = 12;

/// Desenha o símbolo de branch do Git (um tronco com dois pontos e um galho
/// saindo para a direita), na cor do texto do tema, claro ou escuro.
fn branch_glyph(size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_valign(gtk::Align::Center);
    area.connect_draw(|area, cr| {
        let ctx = area.style_context();
        let c = ctx.color(ctx.state());
        let s = area.allocated_width().min(area.allocated_height()) as f64 / 16.0;
        cr.set_source_rgba(c.red(), c.green(), c.blue(), c.alpha());
        cr.set_line_width(1.6 * s);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.move_to(5.0 * s, 4.0 * s);
        cr.line_to(5.0 * s, 12.0 * s);
        let _ = cr.stroke();
        cr.move_to(11.0 * s, 5.0 * s);
        cr.curve_to(11.0 * s, 9.0 * s, 5.0 * s, 8.0 * s, 5.0 * s, 11.0 * s);
        let _ = cr.stroke();
        for (x, y) in [(5.0, 3.2), (5.0, 12.8), (11.0, 4.2)] {
            cr.arc(x * s, y * s, 2.0 * s, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        }
        glib::Propagation::Proceed
    });
    area
}

/// "⎇ main", à direita da barra de caminho, quando a pasta aberta é de um
/// projeto Git (o hash curto, se o HEAD estiver solto). Mostra e esconde o
/// painel do projeto (fica afundado com o painel aberto).
pub struct Badge {
    pub widget: gtk::ToggleButton,
    label: gtk::Label,
}

impl Badge {
    pub fn new() -> Self {
        let label = gtk::Label::new(None);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        content.pack_start(&branch_glyph(14), false, false, 0);
        content.pack_start(&label, false, false, 0);
        let widget = gtk::ToggleButton::new();
        widget.set_relief(gtk::ReliefStyle::None);
        widget.set_focus_on_click(false);
        widget.set_valign(gtk::Align::Center);
        widget.set_margin_end(4);
        widget.add(&content);
        widget.set_action_name(Some("win.show-git-panel"));
        content.show_all();
        widget.set_no_show_all(true);
        widget.hide();
        Badge { widget, label }
    }

    pub fn set_repo(&self, repo: Option<&Repo>) {
        let Some(repo) = repo else {
            self.widget.hide();
            return;
        };
        // Sem branch conhecido (HEAD estranho): o nome do projeto.
        let head = repo.head_label();
        let text = if head.is_empty() { repo.name.as_str() } else { head };
        self.label.set_text(text);
        // Curto, aparece inteiro (a largura é a do próprio texto, em qualquer
        // fonte): com um caminho longo, o selo não encolhe até virar "…".
        // Maior, encurta pelo meio.
        let short = text.chars().count() <= SHORT_NAME;
        self.label.set_ellipsize(if short { pango::EllipsizeMode::None } else { pango::EllipsizeMode::Middle });
        self.label.set_width_chars(if short { -1 } else { SHORT_NAME as i32 });
        let mut tip = tr!("Projeto Git: {}", repo.name);
        match &repo.head {
            Head::Branch(name) => {
                tip.push('\n');
                tip.push_str(&tr!("Branch: {}", name));
            }
            Head::Detached(id) => {
                tip.push('\n');
                tip.push_str(&tr!("Sem branch (HEAD solto): {}", id));
            }
            Head::Unknown => {}
        }
        tip.push('\n');
        tip.push_str(tr!("Clique para mostrar ou esconder o painel do projeto."));
        self.widget.set_tooltip_text(Some(&tip));
        self.widget.show();
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.label.text().to_string()
    }
}

// ----------------------------------------------------------------------
// Leitura pelo processo filho
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Child(ChildError),
    TimedOut,
    /// Saída maior que o aceito ou fora do formato.
    Invalid,
    /// O painel fechou, o projeto mudou ou pediu para ler de novo.
    Cancelled,
}

impl Failure {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Failure::Child(ChildError::Owner) => tr!(
                "Este repositório pertence a outro usuário. Por segurança, o Colunas não lê os detalhes dele."
            ),
            Failure::Child(ChildError::Unusual) => tr!(
                "O repositório usa uma pasta de trabalho em outro lugar. Por segurança, o Colunas não lê os detalhes dele."
            ),
            Failure::Child(ChildError::Unreadable) => tr!(
                "Não foi possível ler o repositório. Ele pode estar danificado ou usar um recurso que o Colunas não conhece."
            ),
            Failure::TimedOut => tr!("O repositório demorou demais para responder."),
            Failure::Child(ChildError::NotInHead) => tr!("O arquivo é novo: ele ainda não existe no último commit."),
            Failure::Child(ChildError::TooBig) => tr!("O arquivo é grande demais para comparar aqui."),
            Failure::Child(ChildError::Binary) => {
                tr!("O arquivo não é texto (imagem, programa, PDF…), então não dá para mostrar as linhas.")
            }
            Failure::Child(ChildError::NotAFile) => tr!("O item não é um arquivo comum (pasta, atalho ou submódulo)."),
            Failure::Child(ChildError::NotInIndex) => tr!("O arquivo não está na versão preparada."),
            Failure::Child(ChildError::Failed) | Failure::Invalid | Failure::Cancelled => {
                tr!("Não foi possível ler o repositório.")
            }
        }
    }
}

/// O programa que faz o papel de filho: o próprio Colunas. Nos testes, o
/// executável de teste não sabe ser filho; usa o Colunas compilado
/// (COLUNAS_EXE).
fn child_exe() -> PathBuf {
    #[cfg(test)]
    if let Some(exe) = std::env::var_os("COLUNAS_EXE") {
        return PathBuf::from(exe);
    }
    // O mesmo programa, mesmo que o arquivo tenha sido trocado por uma
    // atualização enquanto ele roda.
    PathBuf::from("/proc/self/exe")
}

/// Roda o próprio Colunas como filho para ler `part` do repositório. Lê no
/// máximo `max_output` bytes; prazo, cancelamento ou excesso encerram o filho.
pub(crate) async fn run_child(
    part: &str,
    root: &Path,
    extra: Option<&Path>,
    timeout: Duration,
    max_output: usize,
    cancel: &gio::Cancellable,
) -> Result<Vec<u8>, Failure> {
    let exe = child_exe();
    let mut argv = vec![exe.as_os_str(), OsStr::new(git::CHILD_FLAG), OsStr::new(part), root.as_os_str()];
    argv.extend(extra.map(|e| e.as_os_str()));
    let flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE;
    let process = gio::Subprocess::newv(&argv, flags).map_err(|_| Failure::Child(ChildError::Failed))?;
    let stdout = process.stdout_pipe().ok_or(Failure::Child(ChildError::Failed))?;
    let work = {
        let process = process.clone();
        async move {
            let mut out = Vec::new();
            loop {
                let bytes = stdout
                    .read_bytes_future(64 * 1024, glib::Priority::DEFAULT)
                    .await
                    .map_err(|_| Failure::Child(ChildError::Failed))?;
                if bytes.is_empty() {
                    break;
                }
                if out.len() + bytes.len() > max_output {
                    return Err(Failure::Invalid);
                }
                out.extend_from_slice(&bytes);
            }
            process.wait_future().await.map_err(|_| Failure::Child(ChildError::Failed))?;
            Ok(out)
        }
    };
    let timed = glib::future_with_timeout(timeout, work);
    let out = match gio::CancellableFuture::new(timed, cancel.clone()).await {
        Err(_) => Err(Failure::Cancelled),
        Ok(Err(_)) => Err(Failure::TimedOut),
        Ok(Ok(result)) => result,
    };
    let out = match out {
        Ok(out) => out,
        Err(failure) => {
            process.force_exit();
            return Err(failure);
        }
    };
    if !process.has_exited() {
        // Morto por sinal (memória, CPU).
        return Err(Failure::Child(ChildError::Failed));
    }
    if process.exit_status() != 0 {
        return Err(Failure::Child(ChildError::from_code(process.exit_status())));
    }
    Ok(out)
}

// ----------------------------------------------------------------------
// Textos
// ----------------------------------------------------------------------

fn change_label(change: Change) -> &'static str {
    match change {
        Change::Conflicted => tr!("Com conflito"),
        Change::Added => tr!("Adicionado"),
        Change::Deleted => tr!("Removido"),
        Change::Modified => trc!("git", "Modificado"),
        Change::Untracked => tr!("Não rastreado"),
    }
}

fn in_progress_label(op: InProgress) -> &'static str {
    match op {
        InProgress::Merge => tr!("Merge em andamento"),
        InProgress::Revert => tr!("Revert em andamento"),
        InProgress::CherryPick => tr!("Cherry-pick em andamento"),
        InProgress::Bisect => tr!("Bisect em andamento"),
        InProgress::Rebase => tr!("Rebase em andamento"),
        InProgress::Am => tr!("Aplicação de patches em andamento"),
    }
}

/// Texto da faixa de aviso: "Merge em andamento · 2 arquivos com conflito".
/// Sem operação nem conflito: nada.
fn banner_text(op: Option<InProgress>, conflicts: u64) -> Option<String> {
    let conflict_text = (conflicts > 0).then(|| trn!("{} arquivo com conflito", "{} arquivos com conflito", conflicts));
    match (op, conflict_text) {
        (None, None) => None,
        (Some(op), None) => Some(in_progress_label(op).to_string()),
        (None, Some(c)) => Some(c),
        (Some(op), Some(c)) => Some(format!("{} · {c}", in_progress_label(op))),
    }
}

/// O que copiar do branch: o nome, ou o hash curto se o HEAD estiver solto.
fn head_copy_text(head: &HeadState) -> Option<String> {
    match head {
        HeadState::Branch(name) | HeadState::Unborn(name) => Some(name.clone()),
        HeadState::Detached(id) => Some(id[..7].to_string()),
        HeadState::Unknown => None,
    }
}

/// Título de um grupo da lista, com a contagem.
fn group_title(group: Group, count: u64) -> String {
    match group {
        Group::Conflicted => tr!("Com conflito ({})", count),
        Group::Staged => tr!("Preparadas para o commit ({})", count),
        Group::Unstaged => tr!("Não preparadas ({})", count),
        Group::Untracked => tr!("Não rastreadas ({})", count),
    }
}

/// Resumo do rodapé: "1 com conflito · 2 preparadas · 3 não preparadas · 4 novas".
fn footer_summary(counts: &[u64; 4]) -> String {
    let parts: Vec<String> = Group::ALL
        .into_iter()
        .filter(|g| counts[g.index()] > 0)
        .map(|g| {
            let n = counts[g.index()];
            match g {
                Group::Conflicted => trn!("{} com conflito", "{} com conflito", n),
                Group::Staged => trn!("{} preparada", "{} preparadas", n),
                Group::Unstaged => trn!("{} não preparada", "{} não preparadas", n),
                Group::Untracked => trn!("{} nova", "{} novas", n),
            }
        })
        .collect();
    if parts.is_empty() {
        tr!("Sem alterações").to_string()
    } else {
        parts.join(" · ")
    }
}

/// Há quanto tempo, de `time` até `now` (segundos desde 1970): "agora há
/// pouco", "há 5 minutos", "há 3 dias"... `None` para uma data no futuro
/// (relógio de quem fez o commit adiantado): aí vale a data completa.
pub(crate) fn relative_age(time: i64, now: i64) -> Option<String> {
    let secs = now.checked_sub(time)?;
    // Alguns minutos à frente: diferença de relógio, conta como agora.
    if secs < -300 {
        return None;
    }
    const MIN: i64 = 60;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    let n = |unit: i64| (secs / unit).max(1) as u64;
    Some(if secs < MIN {
        tr!("agora há pouco").to_string()
    } else if secs < HOUR {
        trn!("há {} minuto", "há {} minutos", n(MIN))
    } else if secs < DAY {
        trn!("há {} hora", "há {} horas", n(HOUR))
    } else if secs < 7 * DAY {
        trn!("há {} dia", "há {} dias", n(DAY))
    } else if secs < 30 * DAY {
        trn!("há {} semana", "há {} semanas", n(7 * DAY))
    } else if secs < 365 * DAY {
        trn!("há {} mês", "há {} meses", n(30 * DAY))
    } else {
        trn!("há {} ano", "há {} anos", n(365 * DAY))
    })
}

/// Data completa do commit, no idioma escolhido ("18/12/2026 às 14:32").
pub(crate) fn commit_date(time: i64) -> Option<String> {
    glib::DateTime::from_unix_local(time).ok().map(|dt| util::format_date(&dt))
}

/// Linha de baixo do commit: "Fulano · há 3 horas".
fn commit_meta_text(commit: &LastCommit, now: i64) -> String {
    let when = relative_age(commit.time, now).or_else(|| commit_date(commit.time)).unwrap_or_default();
    [commit.author.as_str(), when.as_str()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

/// Dica do commit: a mensagem inteira, o autor e a data completa.
fn commit_tooltip(commit: &LastCommit) -> String {
    let message = if commit.message.is_empty() { &commit.summary } else { &commit.message };
    let footer: Vec<String> =
        [Some(commit.author.clone()).filter(|a| !a.is_empty()), commit_date(commit.time)].into_iter().flatten().collect();
    let mut out = message.clone();
    if !footer.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&footer.join("\n"));
    }
    out
}

/// Linha do branch de origem: "origin/main · 2 à frente · 1 atrás".
fn tracking_text(tracking: &Tracking) -> String {
    match tracking {
        Tracking::None => tr!("Sem branch de origem").to_string(),
        Tracking::Gone(name) => format!("{name} · {}", tr!("não encontrado")),
        Tracking::Ok { name, ahead: 0, behind: 0 } => format!("{name} · {}", tr!("em dia")),
        Tracking::Ok { name, ahead, behind } => {
            let mut parts = vec![name.clone()];
            if *ahead > 0 {
                parts.push(trn!("{} à frente", "{} à frente", *ahead));
            }
            if *behind > 0 {
                parts.push(trn!("{} atrás", "{} atrás", *behind));
            }
            parts.join(" · ")
        }
    }
}

/// Dica da linha do branch de origem.
fn tracking_tooltip(tracking: &Tracking) -> Option<String> {
    match tracking {
        Tracking::None => None,
        Tracking::Gone(name) => Some(format!(
            "{}\n{}",
            tr!("Branch de origem: {}", name),
            tr!("Ele não existe aqui: foi apagado no servidor ou ainda não foi buscado.")
        )),
        Tracking::Ok { name, ahead, behind } => Some(format!(
            "{}\n{}\n{}\n{}",
            tr!("Branch de origem: {}", name),
            trn!("{} commit ainda não enviado", "{} commits ainda não enviados", *ahead),
            trn!("{} commit ainda não trazido", "{} commits ainda não trazidos", *behind),
            tr!("Os números valem até a última busca no servidor.")
        )),
    }
}

/// "Última busca no servidor: há 3 dias".
fn fetched_text(time: i64, now: i64) -> Option<String> {
    let when = relative_age(time, now).or_else(|| commit_date(time))?;
    Some(tr!("Última busca no servidor: {}", when))
}

pub(crate) fn now_secs() -> i64 {
    glib::real_time() / 1_000_000
}

fn head_text(head: &HeadState) -> String {
    match head {
        HeadState::Branch(name) => name.clone(),
        HeadState::Unborn(name) => tr!("{} (sem commits ainda)", name),
        HeadState::Detached(id) => tr!("Nenhum (HEAD solto em {})", &id[..7]),
        HeadState::Unknown => tr!("Desconhecido").to_string(),
    }
}

// ----------------------------------------------------------------------
// Painel
// ----------------------------------------------------------------------

/// Painel "Projeto Git": branch, último commit e arquivos alterados.
pub struct GitPanel {
    pub widget: gtk::Revealer,
    stack: gtk::Stack,
    message: gtk::Label,
    branch: gtk::Label,
    branch_copy: gtk::Button,
    /// Branch de origem e à frente/atrás (com o botão de copiar o nome).
    upstream_row: gtk::Box,
    upstream: gtk::Label,
    upstream_copy: gtk::Button,
    upstream_text: Rc<RefCell<Option<String>>>,
    /// Última busca no servidor ("há 3 dias") e quando foi.
    fetched: gtk::Label,
    fetched_time: Cell<Option<i64>>,
    /// Hash curto do último commit (com o botão de copiar ao lado).
    commit_id: gtk::Label,
    commit_copy: gtk::Button,
    /// Resumo do último commit (ou "Nenhum commit ainda.").
    commit: gtk::Label,
    /// Autor e há quanto tempo ("Fulano · há 3 horas").
    commit_meta: gtk::Label,
    /// Faixa de aviso: operação em andamento e arquivos com conflito.
    banner: gtk::InfoBar,
    banner_label: gtk::Label,
    /// O que os botões de copiar copiam (o que está na tela agora).
    copy_texts: Rc<RefCell<(Option<String>, Option<String>)>>,
    list: gtk::ListBox,
    /// "Alterações": só sem alterações (com elas, os títulos dos grupos).
    changes_caption: gtk::Label,
    /// Quantas linhas há em cada grupo (para os títulos).
    counts: Cell<[u64; 4]>,
    no_changes: gtk::Label,
    more: gtk::Label,
    footer_body: gtk::Box,
    /// Lista de arquivos (com rolagem própria) e os botões das janelas.
    files_scroller: gtk::ScrolledWindow,
    window_buttons: Vec<(Kind, gtk::Button)>,
    /// Janelas de listas abertas (para trazer à frente em vez de repetir).
    windows: RefCell<Vec<Weak<ListWindow>>>,
    footer_label: gtk::Label,
    spinner: gtk::Spinner,
    refresh: gtk::Button,
    /// Projeto da aba atual.
    repo: RefCell<Option<Repo>>,
    shown: Cell<bool>,
    /// Precisa ler de novo quando o painel aparecer.
    stale: Cell<bool>,
    /// Projeto cujo estado está na tela.
    loaded_root: RefCell<Option<PathBuf>>,
    cancel: RefCell<Option<gio::Cancellable>>,
    /// Conta as leituras: uma leitura antiga não muda o painel.
    gen: Cell<u64>,
    /// Altura pedida para o rodapé (aplicada fora do size-allocate).
    footer_height: Cell<i32>,
    footer_pending: Cell<bool>,
    /// O que está na lista (na ordem das linhas) e o último commit.
    entries: RefCell<Vec<Entry>>,
    last_commit: RefCell<Option<LastCommit>>,
    /// Comparação sendo preparada (cancelada ao trocar de projeto).
    diff_cancel: RefCell<Option<gio::Cancellable>>,
    me: Weak<GitPanel>,
}

impl GitPanel {
    pub fn new() -> Rc<Self> {
        install_style();
        let revealer = gtk::Revealer::new();
        revealer.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        revealer.set_transition_duration(180);
        // Largura fixa: nunca expandir. Sem isto, um filho que expande (a
        // faixa de aviso, um GtkInfoBar) fazia o painel herdar a expansão e
        // a janela dividia o espaço livre com ele (sobrava uma faixa vazia).
        revealer.set_hexpand(false);

        // Título: "Projeto Git   [x]"
        let title = gtk::Label::new(None);
        title.set_markup(tr!("<b>Projeto Git</b>"));
        title.set_xalign(0.0);
        let close = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
        close.set_relief(gtk::ReliefStyle::None);
        close.set_tooltip_text(Some(tr!("Esconder o painel do projeto Git")));
        close.set_action_name(Some("win.show-git-panel"));
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.set_margin_start(10);
        header.set_margin_end(4);
        header.set_margin_top(4);
        header.set_margin_bottom(4);
        header.pack_start(&title, false, false, 0);
        header.pack_end(&close, false, false, 0);

        let centered = |label: &gtk::Label| {
            label.set_line_wrap(true);
            label.set_line_wrap_mode(pango::WrapMode::WordChar);
            label.set_justify(gtk::Justification::Center);
            label.set_max_width_chars(32);
            label.set_valign(gtk::Align::Center);
            label.set_margin_start(16);
            label.set_margin_end(16);
            label.style_context().add_class("dim-label");
        };
        let none = gtk::Label::new(Some(tr!("A pasta aberta não faz parte de um projeto Git.")));
        centered(&none);
        let message = gtk::Label::new(None);
        centered(&message);
        let loading_text = gtk::Label::new(Some(tr!("Lendo o repositório…")));
        loading_text.style_context().add_class("dim-label");
        let loading_spinner = gtk::Spinner::new();
        loading_spinner.start();
        let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
        loading.set_valign(gtk::Align::Center);
        loading.pack_start(&loading_spinner, false, false, 0);
        loading.pack_start(&loading_text, false, false, 0);

        // Conteúdo: tudo num único ScrolledWindow. Títulos e espaçamento
        // como os do painel de informações do arquivo (preview.rs).
        let caption = |text: &str| section_heading(text);
        let separator = || {
            let s = gtk::Separator::new(gtk::Orientation::Horizontal);
            s.set_margin_top(12);
            s.set_margin_bottom(6);
            s
        };
        let value = || {
            let l = gtk::Label::new(None);
            l.set_xalign(0.0);
            l.set_selectable(true);
            l.set_line_wrap(true);
            l.set_line_wrap_mode(pango::WrapMode::WordChar);
            l
        };
        let branch = value();
        let commit = value();
        let commit_meta = value();
        commit_meta.style_context().add_class("dim-label");
        commit_meta.set_no_show_all(true);
        let copy_texts: Rc<RefCell<(Option<String>, Option<String>)>> = Rc::new(RefCell::new((None, None)));
        let t = copy_texts.clone();
        let branch_copy = copy_button(tr!("Copiar branch"), move || t.borrow().0.clone());
        let t = copy_texts.clone();
        let commit_copy = copy_button(tr!("Copiar hash"), move || t.borrow().1.clone());
        let commit_id = gtk::Label::new(None);
        commit_id.set_xalign(0.0);
        commit_id.set_selectable(true);
        let with_copy = |label: &gtk::Label, copy: &gtk::Button, expand: bool| {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row.pack_start(label, expand, expand, 0);
            row.pack_start(copy, false, false, 0);
            row
        };
        let branch_row = with_copy(&branch, &branch_copy, false);
        let upstream = value();
        upstream.style_context().add_class("dim-label");
        let upstream_text: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let t = upstream_text.clone();
        let upstream_copy = copy_button(tr!("Copiar branch de origem"), move || t.borrow().clone());
        let upstream_row = with_copy(&upstream, &upstream_copy, false);
        // Escondida até a resposta (e fora de um branch).
        upstream_row.set_no_show_all(true);
        upstream.show();
        let fetched = value();
        fetched.style_context().add_class("dim-label");
        fetched.set_no_show_all(true);
        let commit_row = with_copy(&commit_id, &commit_copy, false);
        let banner_label = gtk::Label::new(None);
        banner_label.set_xalign(0.0);
        // Sem largura própria: a faixa fica fora da rolagem, e um texto longo
        // alargava o painel todo (no GTK3, texto com quebra de linha pede a
        // largura da frase). Quebra na largura que o painel der.
        banner_label.set_max_width_chars(1);
        // ...e ocupa a largura toda da faixa (sem isto, recebia a largura de
        // um caractere e quebrava letra por letra).
        banner_label.set_hexpand(true);
        banner_label.set_line_wrap(true);
        banner_label.set_line_wrap_mode(pango::WrapMode::WordChar);
        let banner = gtk::InfoBar::new();
        banner.set_message_type(gtk::MessageType::Warning);
        banner.content_area().add(&banner_label);
        let no_changes = gtk::Label::new(Some(tr!("Nenhuma alteração.")));
        no_changes.set_xalign(0.0);
        no_changes.style_context().add_class("dim-label");
        no_changes.set_no_show_all(true);
        let more = gtk::Label::new(None);
        more.set_xalign(0.0);
        more.set_line_wrap(true);
        more.style_context().add_class("dim-label");
        more.set_no_show_all(true);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.set_activate_on_single_click(false);
        list.style_context().add_class(LIST_CLASS);
        // Em cima, branch e último commit; embaixo, a lista de arquivos, com
        // rolagem própria, ocupando a altura que sobrar da janela. Lado a
        // lado (nenhuma rolagem dentro de outra), sem medir nada à mão.
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.set_margin_start(10);
        body.set_margin_end(10);
        body.set_margin_top(10);
        body.pack_start(&caption(tr!("Branch")), false, false, 0);
        body.pack_start(&branch_row, false, false, 0);
        body.pack_start(&upstream_row, false, false, 0);
        body.pack_start(&fetched, false, false, 0);
        body.pack_start(&separator(), false, false, 0);
        body.pack_start(&caption(tr!("Último commit")), false, false, 0);
        body.pack_start(&commit_row, false, false, 0);
        body.pack_start(&commit, false, false, 0);
        body.pack_start(&commit_meta, false, false, 0);
        let last_separator = separator();
        last_separator.set_margin_bottom(0);
        body.pack_start(&last_separator, false, false, 0);
        // A parte de cima mostra tudo quando cabe; numa janela baixa demais,
        // rola (e não aumenta a altura mínima da janela).
        let info_scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        info_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        info_scroller.set_propagate_natural_height(true);
        info_scroller.add(&body);
        // Sem margem dos lados: as linhas (com o respiro delas) ficam
        // alinhadas aos títulos de cima, e a seleção ocupa a largura do
        // painel, como na Prateleira.
        let files = gtk::Box::new(gtk::Orientation::Vertical, 6);
        files.set_margin_top(6);
        files.set_margin_bottom(12);
        let changes_caption = caption(tr!("Alterações"));
        changes_caption.set_no_show_all(true);
        for label in [&changes_caption, &no_changes, &more] {
            label.set_margin_start(ROW_PADDING);
            label.set_margin_end(ROW_PADDING);
        }
        files.pack_start(&changes_caption, false, false, 0);
        files.pack_start(&no_changes, false, false, 0);
        files.pack_start(&list, false, false, 0);
        files.pack_start(&more, false, false, 0);
        let files_scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        files_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        files_scroller.set_min_content_height(FILES_MIN_HEIGHT);
        files_scroller.add(&files);

        let stack = gtk::Stack::new();
        // Fundo do conteúdo na cor de base do tema (branco; escuro no tema
        // escuro), como a lista da Prateleira; título e rodapé na cor da janela.
        stack.style_context().add_class(BODY_CLASS);
        stack.add_named(&none, "none");
        stack.add_named(&loading, "loading");
        stack.add_named(&message, "error");
        // A faixa de aviso fica acima da rolagem: sempre à vista.
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.pack_start(&banner, false, false, 0);
        content.pack_start(&info_scroller, false, false, 0);
        content.pack_start(&files_scroller, true, true, 0);
        stack.add_named(&content, "content");

        // Resumo da lista e "Ler de novo": logo abaixo da lista, fora da
        // rolagem (e das páginas: o ⟳ vale também na mensagem de erro).
        let footer_label = gtk::Label::new(None);
        footer_label.set_xalign(0.0);
        footer_label.set_ellipsize(pango::EllipsizeMode::End);
        // Idem: o resumo do rodapé não alarga o painel.
        footer_label.set_max_width_chars(1);
        footer_label.set_hexpand(true);
        footer_label.style_context().add_class("dim-label");
        let spinner = gtk::Spinner::new();
        spinner.set_no_show_all(true);
        let refresh = gtk::Button::from_icon_name(Some("view-refresh-symbolic"), gtk::IconSize::Button);
        refresh.set_relief(gtk::ReliefStyle::None);
        refresh.set_valign(gtk::Align::Center);
        refresh.set_tooltip_text(Some(tr!("Ler o repositório de novo")));
        let summary_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        summary_row.set_margin_start(10);
        summary_row.set_margin_end(8);
        summary_row.set_margin_top(2);
        summary_row.set_margin_bottom(2);
        summary_row.pack_start(&footer_label, true, true, 0);
        summary_row.pack_end(&refresh, false, false, 0);
        summary_row.pack_end(&spinner, false, false, 0);
        // Botões compactos, como os do rodapé da Prateleira.
        let provider = gtk::CssProvider::new();
        let _ = provider.load_from_data(
            b".colunas-git-footer button { min-height: 22px; padding-top: 1px; padding-bottom: 1px; }",
        );
        refresh.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        // Rodapé como o da Prateleira: a linha de cima fica na altura da
        // linha da barra de caminho (ver `set_footer_height`), e nele ficam
        // os botões das janelas, colados como o Copiar/Mover da Prateleira.
        let list_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        list_buttons.style_context().add_class("linked");
        list_buttons.set_homogeneous(true);
        list_buttons.set_valign(gtk::Align::Center);
        let window_buttons: Vec<(Kind, gtk::Button)> = Kind::ALL
            .into_iter()
            .map(|kind| {
                let label = gtk::Label::new(Some(kind.button_label()));
                label.set_ellipsize(pango::EllipsizeMode::End);
                // Cabem três na largura do painel, em qualquer idioma.
                label.set_max_width_chars(12);
                let button = gtk::Button::new();
                button.add(&label);
                button.set_tooltip_text(Some(kind.button_tooltip()));
                button.set_sensitive(false);
                button.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
                list_buttons.pack_start(&button, true, true, 0);
                (kind, button)
            })
            .collect();
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.style_context().add_class("colunas-git-footer");
        actions.set_margin_start(8);
        actions.set_margin_end(8);
        actions.pack_start(&list_buttons, true, true, 0);
        let footer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        footer.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        footer.pack_start(&actions, true, true, 0);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.set_size_request(WIDTH, -1);
        column.pack_start(&header, false, false, 0);
        column.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        column.pack_start(&stack, true, true, 0);
        column.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        column.pack_start(&summary_row, false, false, 0);
        column.pack_start(&footer, false, false, 0);

        let outer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        outer.pack_start(&gtk::Separator::new(gtk::Orientation::Vertical), false, false, 0);
        outer.pack_start(&column, true, true, 0);
        revealer.add(&outer);
        // As páginas precisam estar visíveis para o Stack trocar entre elas.
        outer.show_all();
        banner.set_no_show_all(true);
        banner.hide();
        stack.set_visible_child_name("none");
        refresh.set_sensitive(false);

        let panel = Rc::new_cyclic(|me| GitPanel {
            widget: revealer,
            stack,
            message,
            branch,
            branch_copy,
            upstream_row,
            upstream,
            upstream_copy,
            upstream_text,
            fetched,
            fetched_time: Cell::new(None),
            commit_id,
            commit_copy,
            commit,
            commit_meta,
            banner,
            banner_label,
            copy_texts,
            list,
            changes_caption,
            counts: Cell::new([0; 4]),
            no_changes,
            more,
            footer_body: actions,
            files_scroller,
            window_buttons,
            windows: RefCell::new(Vec::new()),
            footer_label,
            spinner,
            refresh,
            repo: RefCell::new(None),
            shown: Cell::new(false),
            stale: Cell::new(false),
            loaded_root: RefCell::new(None),
            cancel: RefCell::new(None),
            gen: Cell::new(0),
            footer_height: Cell::new(-1),
            footer_pending: Cell::new(false),
            entries: RefCell::new(Vec::new()),
            last_commit: RefCell::new(None),
            diff_cancel: RefCell::new(None),
            me: me.clone(),
        });
        // Título de cada grupo, antes da primeira linha dele (na própria
        // lista: sem expansores nem outra rolagem).
        let weak = panel.me.clone();
        panel.list.set_header_func(Some(Box::new(move |row, _before| {
            let Some(p) = weak.upgrade() else { return };
            let Ok(i) = usize::try_from(row.index()) else { return };
            let entries = p.entries.borrow();
            let Some(group) = entries.get(i).map(|e| e.group) else { return };
            let first = i == 0 || entries.get(i - 1).map(|e| e.group) != Some(group);
            if !first {
                row.set_header(None::<&gtk::Widget>);
                return;
            }
            let label = section_heading(&group_title(group, p.counts.get()[group.index()]));
            label.set_margin_top(if i == 0 { 10 } else { 16 });
            label.set_margin_bottom(4);
            label.set_margin_start(ROW_PADDING);
            label.set_margin_end(ROW_PADDING);
            label.show();
            row.set_header(Some(&label));
        })));
        for (kind, button) in &panel.window_buttons {
            let (weak, kind) = (panel.me.clone(), *kind);
            button.connect_clicked(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.open_list(kind);
                }
            });
        }
        // Dois cliques (ou Enter) num arquivo: compara (ver `compare`).
        let weak = panel.me.clone();
        panel.list.connect_row_activated(move |_, row| {
            if let (Some(p), Ok(index)) = (weak.upgrade(), usize::try_from(row.index())) {
                p.compare(index);
            }
        });
        let weak = panel.me.clone();
        panel.refresh.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.reload();
            }
        });
        // "Há 5 minutos" não fica velho com o painel aberto.
        let weak = panel.me.clone();
        glib::timeout_add_seconds_local(60, move || {
            let Some(p) = weak.upgrade() else { return glib::ControlFlow::Break };
            if p.shown.get() {
                p.update_commit_age();
            }
            glib::ControlFlow::Continue
        });
        panel
    }

    /// Abre a janela de branches, histórico ou remotos do projeto atual; se
    /// já houver uma aberta para ele, traz à frente.
    pub(crate) fn open_list(&self, kind: Kind) {
        let Some(repo) = self.repo.borrow().clone() else { return };
        let mut windows = self.windows.borrow_mut();
        windows.retain(|w| w.strong_count() > 0);
        if let Some(open) = windows.iter().filter_map(Weak::upgrade).find(|w| w.kind == kind && w.root == repo.root) {
            open.window.present();
            return;
        }
        let parent = util::parent_window(&self.widget);
        let window = git_windows::open(parent.as_ref(), kind, &repo.root, &repo.name);
        windows.push(Rc::downgrade(&window));
    }

    /// A janela de `kind` aberta para o projeto atual (para os testes).
    #[cfg(test)]
    pub(crate) fn list_window(&self, kind: Kind) -> Option<Rc<ListWindow>> {
        let root = self.repo.borrow().as_ref()?.root.clone();
        self.windows.borrow().iter().filter_map(Weak::upgrade).find(|w| w.kind == kind && w.root == root)
    }

    /// Atualiza o "há quanto tempo" do último commit.
    fn update_commit_age(&self) {
        if let Some(c) = self.last_commit.borrow().as_ref() {
            self.commit_meta.set_text(&commit_meta_text(c, now_secs()));
        }
        if let Some(text) = self.fetched_time.get().and_then(|t| fetched_text(t, now_secs())) {
            self.fetched.set_text(&text);
        }
    }

    /// Mostra o branch de origem (ou some com ele).
    fn show_upstream(&self, upstream: Option<&Upstream>) {
        let Some(up) = upstream else {
            self.upstream_row.hide();
            self.fetched.hide();
            *self.upstream_text.borrow_mut() = None;
            self.fetched_time.set(None);
            return;
        };
        self.upstream.set_text(&tracking_text(&up.tracking));
        let tip = tracking_tooltip(&up.tracking);
        self.upstream.set_tooltip_text(tip.as_deref());
        let name = match &up.tracking {
            Tracking::None => None,
            Tracking::Gone(name) | Tracking::Ok { name, .. } => Some(name.clone()),
        };
        self.upstream_copy.set_visible(name.is_some());
        *self.upstream_text.borrow_mut() = name.clone();
        self.upstream_row.show();
        // A última busca só faz sentido com um branch de origem.
        let fetched = up.fetched.filter(|_| name.is_some());
        self.fetched_time.set(fetched);
        match fetched.and_then(|t| fetched_text(t, now_secs())) {
            Some(text) => {
                self.fetched.set_text(&text);
                self.fetched.set_tooltip_text(commit_date(fetched.unwrap_or_default()).as_deref());
                self.fetched.show();
            }
            None => self.fetched.hide(),
        }
    }

    /// Não deu para comparar com o branch de origem: uma frase curta no lugar.
    fn show_upstream_failure(&self, failure: Failure) {
        self.show_upstream(None);
        self.upstream.set_text(&match failure {
            Failure::TimedOut => tr!("Comparar com o branch de origem demorou demais.").to_string(),
            _ => tr!("Não foi possível ler o branch de origem.").to_string(),
        });
        self.upstream.set_tooltip_text(None);
        self.upstream_copy.hide();
        self.upstream_row.show();
    }

    /// Projeto da aba atual. Outro projeto (ou nenhum) cancela a leitura em
    /// andamento; subpastas do mesmo projeto não leem de novo.
    pub fn set_repo(&self, repo: Option<Repo>) {
        let same = self.repo.borrow().as_ref().map(|r| &r.root) == repo.as_ref().map(|r| &r.root);
        let has_repo = repo.is_some();
        *self.repo.borrow_mut() = repo;
        if same {
            return;
        }
        self.cancel_reading();
        if let Some(c) = self.diff_cancel.borrow_mut().take() {
            c.cancel();
        }
        self.gen.set(self.gen.get() + 1);
        *self.loaded_root.borrow_mut() = None;
        self.clear_content();
        self.show_upstream(None);
        self.refresh.set_sensitive(has_repo);
        self.set_window_buttons(has_repo, false);
        // Outro projeto: a lista começa do topo.
        self.files_scroller.vadjustment().set_value(0.0);
        if !has_repo {
            self.stale.set(false);
            self.stack.set_visible_child_name("none");
            return;
        }
        self.stale.set(true);
        self.stack.set_visible_child_name("loading");
        if self.shown.get() {
            self.load();
        }
    }

    /// O painel apareceu ou sumiu. Escondido, não lê nada.
    pub fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        if shown {
            self.update_commit_age();
            if self.stale.get() {
                self.load();
            }
        } else if self.cancel_reading() {
            self.stale.set(true);
        }
    }

    /// F5 ou ⟳: lê de novo (escondido, só na próxima vez que aparecer).
    /// Branches/Histórico/Remotos: ativos com repositório. Numa recusa de
    /// segurança (de outro usuário ou com a pasta de trabalho em outro
    /// lugar), desativados com o motivo na dica: as janelas só repetiriam a
    /// recusa. Nos outros erros ficam: um índice danificado, por exemplo, não
    /// impede ler branches e histórico.
    fn set_window_buttons(&self, has_repo: bool, refused: bool) {
        for (kind, button) in &self.window_buttons {
            button.set_sensitive(has_repo && !refused);
            button.set_tooltip_text(Some(if refused {
                tr!("Indisponível: por segurança, o Colunas não lê os detalhes deste repositório.")
            } else {
                kind.button_tooltip()
            }));
        }
    }

    pub fn reload(&self) {
        if self.repo.borrow().is_none() {
            return;
        }
        self.stale.set(true);
        if self.shown.get() {
            self.load();
        }
    }

    /// Iguala o rodapé às barras de baixo da aba (`height` vai da linha de
    /// cima delas até o fim; 0 quando estão escondidas). Chamado durante o
    /// size-allocate da aba: o tamanho só muda depois, num idle.
    pub fn set_footer_height(&self, height: i32) {
        self.footer_height.set(if height > 1 { height - 1 } else { -1 });
        if self.footer_pending.replace(true) {
            return;
        }
        let weak = self.me.clone();
        glib::idle_add_local_once(move || {
            let Some(p) = weak.upgrade() else { return };
            p.footer_pending.set(false);
            let h = p.footer_height.get();
            if p.footer_body.size_request().1 != h {
                p.footer_body.set_size_request(-1, h);
            }
        });
    }

    /// Cancela a leitura em andamento. Havia uma?
    fn cancel_reading(&self) -> bool {
        self.spinner.stop();
        self.spinner.hide();
        match self.cancel.borrow_mut().take() {
            Some(c) => {
                c.cancel();
                true
            }
            None => false,
        }
    }

    fn clear_content(&self) {
        // Antes de remover as linhas: com a lista ainda preenchida, cada
        // remoção recriava o título de grupo da linha seguinte (segundos
        // com 1000 linhas). Vazia, a função dos títulos não cria nada.
        self.entries.borrow_mut().clear();
        for child in self.list.children() {
            self.list.remove(&child);
        }
        self.counts.set([0; 4]);
        self.changes_caption.hide();
        *self.last_commit.borrow_mut() = None;
        self.branch.set_text("");
        self.commit.set_text("");
        self.commit.set_tooltip_text(None);
        self.commit_meta.set_text("");
        self.commit_meta.set_tooltip_text(None);
        self.commit_meta.hide();
        self.commit_id.set_text("");
        *self.copy_texts.borrow_mut() = (None, None);
        self.branch_copy.hide();
        self.commit_copy.hide();
        self.banner.hide();
        self.more.hide();
        self.no_changes.hide();
        self.footer_label.set_text("");
    }

    fn load(&self) {
        let Some(root) = self.repo.borrow().as_ref().map(|r| r.root.clone()) else { return };
        self.stale.set(false);
        self.cancel_reading();
        let gen = self.gen.get() + 1;
        self.gen.set(gen);
        let cancel = gio::Cancellable::new();
        *self.cancel.borrow_mut() = Some(cancel.clone());
        // Lendo de novo o mesmo projeto: o que está na tela fica até a resposta.
        if self.loaded_root.borrow().as_ref() != Some(&root) {
            self.stack.set_visible_child_name("loading");
        }
        self.spinner.show();
        self.spinner.start();
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = run_child(git::PART_STATUS, &root, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel)
                .await
                .and_then(|out| git::decode_status(&out).ok_or(Failure::Invalid));
            let Some(this) = weak.upgrade() else { return };
            if this.gen.get() != gen {
                return;
            }
            // Num branch, ainda falta o branch de origem (o giro continua).
            let on_branch = matches!(&result, Ok(st) if matches!(st.head, HeadState::Branch(_)));
            if !on_branch {
                this.spinner.stop();
                this.spinner.hide();
                *this.cancel.borrow_mut() = None;
            }
            match result {
                Ok(status) => {
                    this.set_window_buttons(true, false);
                    this.show_status(&root, &status);
                }
                // Escondido no meio: lê de novo ao aparecer (set_shown).
                Err(Failure::Cancelled) => {}
                Err(failure) => {
                    let refused = matches!(failure, Failure::Child(ChildError::Owner | ChildError::Unusual));
                    this.set_window_buttons(true, refused);
                    *this.loaded_root.borrow_mut() = None;
                    this.clear_content();
                    this.show_upstream(None);
                    this.message.set_text(failure.message());
                    this.stack.set_visible_child_name("error");
                }
            }
            if !on_branch {
                this.show_upstream(None);
                return;
            }
            drop(this);
            // Com prazo próprio. Até a resposta, fica o que já estava (F5).
            let result = run_child(git::PART_UPSTREAM, &root, None, UPSTREAM_TIMEOUT, git::MAX_UPSTREAM_OUTPUT, &cancel)
                .await
                .and_then(|out| git::decode_upstream(&out).ok_or(Failure::Invalid));
            let Some(this) = weak.upgrade() else { return };
            if this.gen.get() != gen {
                return;
            }
            this.spinner.stop();
            this.spinner.hide();
            *this.cancel.borrow_mut() = None;
            match result {
                Ok(up) => this.show_upstream(Some(&up)),
                Err(Failure::Cancelled) => {}
                Err(failure) => this.show_upstream_failure(failure),
            }
        });
    }

    fn show_status(&self, root: &Path, status: &Status) {
        self.clear_content();
        *self.loaded_root.borrow_mut() = Some(root.to_path_buf());
        self.branch.set_text(&head_text(&status.head));
        let head_copy = head_copy_text(&status.head);
        self.branch_copy.set_visible(head_copy.is_some());
        match &status.commit {
            Some(c) => {
                self.commit_id.set_markup(&format!("<tt>{}</tt>", c.short_id()));
                self.commit.set_text(&c.summary);
                let tip = commit_tooltip(c);
                self.commit.set_tooltip_text(Some(&tip));
                self.commit_meta.set_text(&commit_meta_text(c, now_secs()));
                self.commit_meta.set_tooltip_text(Some(&tip));
                self.commit_meta.set_visible(!self.commit_meta.text().is_empty());
                self.commit_id.show();
                self.commit_copy.show();
            }
            None => {
                self.commit.set_text(tr!("Nenhum commit ainda."));
                self.commit_id.hide();
            }
        }
        *self.copy_texts.borrow_mut() = (head_copy, status.commit.as_ref().map(|c| c.short_id().to_string()));
        match banner_text(status.in_progress, status.conflicts()) {
            Some(text) => {
                self.banner_label.set_text(&text);
                self.banner.show();
            }
            None => self.banner.hide(),
        }
        // Antes das linhas: os títulos dos grupos leem estes dados.
        *self.entries.borrow_mut() = status.entries.clone();
        self.counts.set(status.counts);
        *self.last_commit.borrow_mut() = status.commit.clone();
        for entry in &status.entries {
            self.list.add(&entry_row(entry));
        }
        self.list.invalidate_headers();
        self.list.show_all();
        let empty = status.lines() == 0;
        self.no_changes.set_visible(empty);
        self.changes_caption.set_visible(empty);
        let listed = status.entries.len() as u64;
        if status.lines() > listed {
            self.more.set_text(&trn!(
                "Mostrando {} de {} alteração.",
                "Mostrando {} de {} alterações.",
                status.lines(),
                listed,
                status.lines()
            ));
            self.more.show();
        }
        let summary = footer_summary(&status.counts);
        self.footer_label.set_text(&summary);
        self.footer_label.set_tooltip_text(Some(&summary));
        self.stack.set_visible_child_name("content");
    }
}

impl GitPanel {
    /// Abre "Comparar arquivos" com a versão do último commit à esquerda e
    /// a da pasta à direita. Arquivo novo, apagado, binário, grande ou que
    /// não é arquivo comum: só uma mensagem.
    fn compare(&self, index: usize) {
        let Some(entry) = self.entries.borrow().get(index).cloned() else { return };
        let Some(root) = self.loaded_root.borrow().clone() else { return };
        let commit = self.last_commit.borrow().clone();
        let parent = util::parent_window(&self.widget);
        let say = |text: &str| util::show_info(parent.as_ref(), tr!("Não há o que comparar"), text);
        // Preparada: último commit × versão preparada (como no VS Code).
        // Na pasta (não preparada ou com conflito): último commit × pasta.
        let right = match (entry.group, entry.change) {
            (_, Change::Untracked | Change::Added) => {
                return say(tr!("O arquivo é novo: ele ainda não existe no último commit."))
            }
            (Group::Staged, Change::Deleted) => {
                return say(tr!("O arquivo foi tirado da versão preparada: ele só existe no último commit."))
            }
            (_, Change::Deleted) => return say(tr!("O arquivo foi apagado da pasta: ele só existe no último commit.")),
            (Group::Staged, _) => Right::Index,
            _ => Right::Working,
        };
        let Some(commit) = commit else { return say(tr!("O projeto ainda não tem commits.")) };
        if !git::valid_file_request(&entry.path) {
            return say(tr!("O item não é um arquivo comum (pasta, atalho ou submódulo)."));
        }
        if let Some(c) = self.diff_cancel.borrow_mut().take() {
            c.cancel();
        }
        let cancel = gio::Cancellable::new();
        *self.diff_cancel.borrow_mut() = Some(cancel.clone());
        let weak = self.me.clone();
        glib::MainContext::default().spawn_local(async move {
            let outcome = prepare_diff(&root, &entry.path, &commit, right, &cancel).await;
            let Some(this) = weak.upgrade() else { return };
            if cancel.is_cancelled() {
                return;
            }
            *this.diff_cancel.borrow_mut() = None;
            let parent = util::parent_window(&this.widget);
            match outcome {
                Ok((temp, left, right)) => open_diff(parent.as_ref(), temp, &left, &right),
                Err(Prepare::Say(text)) => util::show_info(parent.as_ref(), tr!("Não há o que comparar"), text),
                Err(Prepare::Fail(text)) => util::show_error(parent.as_ref(), tr!("Não foi possível comparar"), text),
            }
        });
    }
}

impl Drop for GitPanel {
    fn drop(&mut self) {
        if let Some(c) = self.cancel.get_mut().take() {
            c.cancel();
        }
        if let Some(c) = self.diff_cancel.get_mut().take() {
            c.cancel();
        }
    }
}

// ----------------------------------------------------------------------
// Comparar com o último commit
// ----------------------------------------------------------------------

/// Por que não abre a comparação.
#[derive(Debug, PartialEq, Eq)]
enum Prepare {
    /// Não há o que comparar (novo, binário, grande…): informação.
    Say(&'static str),
    /// Algo deu errado.
    Fail(&'static str),
}

/// Como está o arquivo na pasta: só arquivo comum, dentro da raiz, de
/// texto e até o limite.
fn check_working_file(root: &Path, rel: &Path) -> Result<PathBuf, Prepare> {
    let path = root.join(rel);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Prepare::Say(tr!("O arquivo foi apagado da pasta: ele só existe no último commit.")))
        }
        Err(_) => return Err(Prepare::Fail(tr!("Não foi possível ler o arquivo da pasta."))),
    };
    if !meta.is_file() {
        return Err(Prepare::Say(tr!("O item não é um arquivo comum (pasta, atalho ou submódulo).")));
    }
    // Uma pasta do caminho pode ser um atalho para fora do projeto.
    let inside = match (std::fs::canonicalize(&path), std::fs::canonicalize(root)) {
        (Ok(p), Ok(r)) => p.starts_with(&r) && p != r,
        _ => false,
    };
    if !inside {
        return Err(Prepare::Say(tr!("O arquivo está fora da pasta do projeto.")));
    }
    if meta.len() > git::MAX_FILE_BYTES {
        return Err(Prepare::Say(tr!("O arquivo é grande demais para comparar aqui.")));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| Prepare::Fail(tr!("Não foi possível ler o arquivo da pasta.")))?;
    let mut head = Vec::new();
    use std::io::Read;
    file.take(git::BINARY_PROBE as u64)
        .read_to_end(&mut head)
        .map_err(|_| Prepare::Fail(tr!("Não foi possível ler o arquivo da pasta.")))?;
    if head.contains(&0) {
        return Err(Prepare::Say(tr!(
            "O arquivo não é texto (imagem, programa, PDF…), então não dá para mostrar as linhas."
        )));
    }
    Ok(path)
}

/// Nome de uma cópia: "main @ a1b2c3d.rs" (do último commit) ou
/// "main @ preparado.rs" (a versão preparada). A extensão fica, para as
/// cores de sintaxe; o título da comparação diz qual lado é qual.
fn commit_copy_name(rel: &Path, short: &str) -> OsString {
    let name = rel.file_name().unwrap_or(OsStr::new("arquivo"));
    let p = Path::new(name);
    let mut out = OsString::new();
    match (p.file_stem(), p.extension()) {
        (Some(stem), Some(ext)) => {
            out.push(stem);
            out.push(format!(" @ {short}."));
            out.push(ext);
        }
        _ => {
            out.push(name);
            out.push(format!(" @ {short}"));
        }
    }
    out
}

/// Pasta privada (0700) para a cópia do último commit, na pasta de execução
/// do usuário (memória, limpa ao sair da sessão) ou, sem ela, na temporária.
fn private_dir() -> Option<PathBuf> {
    let base = glib::user_runtime_dir();
    let base = if base.is_dir() { base } else { std::env::temp_dir() };
    remove_orphan_copies(&base);
    let template = base.join(format!("colunas-git-{}-XXXXXX", std::process::id()));
    let mut bytes = template.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    // SAFETY: `bytes` é um modelo terminado em zero que o mkdtemp preenche.
    let made = unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) };
    if made.is_null() {
        return None;
    }
    bytes.pop();
    Some(PathBuf::from(OsString::from(OsStr::from_bytes(&bytes))))
}

/// Apaga cópias deixadas por um Colunas que caiu antes de fechar a
/// comparação ("colunas-git-<pid>-…" de um processo que não existe mais).
fn remove_orphan_copies(base: &Path) {
    let Ok(dir) = std::fs::read_dir(base) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix("colunas-git-")) else { continue };
        let Some((pid, _)) = rest.split_once('-') else { continue };
        let Ok(pid) = pid.parse::<u32>() else { continue };
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir && !Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Grava as cópias (só leitura) numa pasta privada nova: cada uma com o
/// nome de [`commit_copy_name`] e o conteúdo. Devolve a pasta e os arquivos.
fn write_copies(rel: &Path, copies: &[(String, Vec<u8>)]) -> Option<(PathBuf, Vec<PathBuf>)> {
    use std::io::Write;
    let dir = private_dir()?;
    let mut files = Vec::new();
    for (label, content) in copies {
        let file = dir.join(commit_copy_name(rel, label));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&file)
            .and_then(|mut f| f.write_all(content))
            .and_then(|()| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)));
        if written.is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
        files.push(file);
    }
    Some((dir, files))
}

/// Pasta temporária que se apaga sozinha quando sai de cena.
pub(crate) struct TempDir(PathBuf);

/// O lado direito da comparação.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Right {
    /// O arquivo como está na pasta.
    Working,
    /// A versão preparada (o índice).
    Index,
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Pede ao filho um arquivo do último commit (head-file) ou da versão
/// preparada (index-file), conferido.
async fn child_file(part: &str, root: &Path, rel: &Path, cancel: &gio::Cancellable) -> Result<Vec<u8>, Prepare> {
    let max = git::MAX_FILE_BYTES as usize + 64;
    let out = match run_child(part, root, Some(rel), HEAD_FILE_TIMEOUT, max, cancel).await {
        Ok(out) => out,
        Err(
            f @ Failure::Child(
                ChildError::NotInHead | ChildError::NotInIndex | ChildError::TooBig | ChildError::Binary | ChildError::NotAFile,
            ),
        ) => return Err(Prepare::Say(f.message())),
        Err(f) => return Err(Prepare::Fail(f.message())),
    };
    git::decode_file(&out).map(<[u8]>::to_vec).ok_or(Prepare::Fail(Failure::Invalid.message()))
}

/// Prepara os dois lados: à esquerda, a cópia do último commit; à direita,
/// o arquivo da pasta (conferido) ou a cópia da versão preparada. As
/// cópias ficam numa pasta privada que se apaga ao sair de cena.
async fn prepare_diff(
    root: &Path,
    rel: &Path,
    commit: &LastCommit,
    right: Right,
    cancel: &gio::Cancellable,
) -> Result<(TempDir, PathBuf, PathBuf), Prepare> {
    let working = match right {
        Right::Working => {
            let (r, p) = (root.to_path_buf(), rel.to_path_buf());
            Some(
                gio::spawn_blocking(move || check_working_file(&r, &p))
                    .await
                    .map_err(|_| Prepare::Fail(tr!("Não foi possível ler o arquivo da pasta.")))??,
            )
        }
        Right::Index => None,
    };
    let mut copies = vec![(commit.short_id().to_string(), child_file(git::PART_HEAD_FILE, root, rel, cancel).await?)];
    if right == Right::Index {
        copies.push((tr!("preparado").to_string(), child_file(git::PART_INDEX_FILE, root, rel, cancel).await?));
    }
    let rel = rel.to_path_buf();
    let written = gio::spawn_blocking(move || write_copies(&rel, &copies)).await.ok().flatten();
    let (dir, files) = written.ok_or(Prepare::Fail(tr!("Não foi possível preparar a versão do último commit.")))?;
    let left = files[0].clone();
    let right = working.or_else(|| files.get(1).cloned()).ok_or(Prepare::Fail(Failure::Invalid.message()))?;
    Ok((TempDir(dir), left, right))
}

/// Abre a comparação (o `file_diff` de sempre) e apaga a cópia quando a
/// janela dela fechar. A janela é a nova janela comum que aparece com o
/// título da comparação (ou o aviso de erro dela); se nada aparecer a
/// tempo, a cópia é apagada mesmo assim.
fn open_diff(parent: Option<&gtk::Window>, temp: TempDir, left: &Path, right: &Path) {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let title = tr!("Comparar “{}” × “{}”", name(left), name(right));
    let before: Vec<gtk::Window> = gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast().ok()).collect();
    crate::file_diff::show_copies(parent, &gio::File::for_path(left), &gio::File::for_path(right));
    let temp = RefCell::new(Some(temp));
    let started = std::time::Instant::now();
    glib::timeout_add_local(Duration::from_millis(50), move || {
        let found = gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok()).find(|w| {
            w.window_type() == gtk::WindowType::Toplevel
                && !before.contains(w)
                && (w.title().as_deref() == Some(title.as_str()) || w.is::<gtk::MessageDialog>())
        });
        match found {
            Some(window) => {
                let temp = RefCell::new(temp.take());
                window.connect_destroy(move |_| drop(temp.take()));
                glib::ControlFlow::Break
            }
            None if started.elapsed() > DIFF_WINDOW_WAIT => {
                drop(temp.take());
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}

// ----------------------------------------------------------------------
// Botão de copiar, discreto
// ----------------------------------------------------------------------

const COPY_CLASS: &str = "colunas-git-copy";
/// Nas linhas da lista, o botão só aparece com o mouse sobre a linha (ou
/// com ela selecionada).
pub(crate) const COPY_ROW_CLASS: &str = "colunas-git-copy-row";
/// Letra dos arquivos com conflito: na cor de erro do tema; com a linha
/// selecionada, na cor do texto selecionado (senão sumia no fundo).
const CONFLICT_CLASS: &str = "colunas-git-conflict";

/// Estilo do painel: botões de copiar sem borda e sem fundo, meio apagados
/// e mais fortes sob o mouse; letra dos conflitos na cor de erro.
fn install_style() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let Some(screen) = gdk::Screen::default() else { return };
    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(
        b"button.colunas-git-copy { padding: 0; margin: 0; min-width: 0; min-height: 0; border: none; \
          border-radius: 0; background: none; background-image: none; box-shadow: none; outline: none; \
          text-shadow: none; -gtk-icon-shadow: none; opacity: 0.5; } \
          button.colunas-git-copy:hover { opacity: 1; } \
          button.colunas-git-copy:active { opacity: 0.7; } \
          row button.colunas-git-copy-row { opacity: 0; } \
          row:hover button.colunas-git-copy-row, row:selected button.colunas-git-copy-row { opacity: 0.5; } \
          row:hover button.colunas-git-copy-row:hover, row:selected button.colunas-git-copy-row:hover { opacity: 1; } \
          list.colunas-git-list { padding-bottom: 8px; } \
          stack.colunas-git-body { background-color: @theme_base_color; }",
    );
    gtk::StyleContext::add_provider_for_screen(&screen, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let conflict = gtk::CssProvider::new();
    let css = format!(
        "label.{CONFLICT_CLASS} {{ color: {}; }} row:selected label.{CONFLICT_CLASS} {{ color: inherit; }}",
        error_color(&gtk::Label::new(None))
    );
    let _ = conflict.load_from_data(css.as_bytes());
    gtk::StyleContext::add_provider_for_screen(&screen, &conflict, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/// Tamanho do ícone igual ao da fonte do texto, em pixels.
fn font_pixels(widget: &impl IsA<gtk::Widget>) -> i32 {
    let desc = widget.pango_context().font_description();
    let Some(desc) = desc else { return 13 };
    let size = desc.size() as f64 / pango::SCALE as f64;
    let px = if desc.is_size_absolute() {
        size
    } else {
        let dpi = gdk::Screen::default().map(|s| s.resolution()).filter(|r| *r > 0.0).unwrap_or(96.0);
        size * dpi / 72.0
    };
    (px.round() as i32).clamp(10, 16)
}

fn copy_image(name: &str, px: i32) -> gtk::Image {
    let image = gtk::Image::from_icon_name(Some(name), gtk::IconSize::Menu);
    image.set_pixel_size(px);
    image
}

/// Botão pequeno de copiar `text()`. Depois de copiar, o ícone vira um
/// "✓" por um instante.
pub(crate) fn copy_button(tooltip: &str, text: impl Fn() -> Option<String> + 'static) -> gtk::Button {
    install_style();
    let button = gtk::Button::new();
    let px = font_pixels(&button);
    button.set_image(Some(&copy_image("edit-copy-symbolic", px)));
    button.set_relief(gtk::ReliefStyle::None);
    button.set_focus_on_click(false);
    button.set_can_focus(false);
    button.set_valign(gtk::Align::Center);
    button.set_halign(gtk::Align::Start);
    button.style_context().add_class(COPY_CLASS);
    button.set_tooltip_text(Some(tooltip));
    button.connect_clicked(move |button| {
        let Some(text) = text() else { return };
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
        button.set_image(Some(&copy_image("object-select-symbolic", px)));
        let button = button.downgrade();
        glib::timeout_add_local_once(Duration::from_millis(1500), move || {
            if let Some(button) = button.upgrade() {
                button.set_image(Some(&copy_image("edit-copy-symbolic", px)));
            }
        });
    });
    button
}

/// Cor de erro do tema (para a letra dos arquivos com conflito).
fn error_color(widget: &impl IsA<gtk::Widget>) -> String {
    let ctx = widget.style_context();
    let c = ctx.lookup_color("error_color").unwrap_or_else(|| gdk::RGBA::new(0.75, 0.11, 0.16, 1.0));
    format!("#{:02x}{:02x}{:02x}", (c.red() * 255.0) as u8, (c.green() * 255.0) as u8, (c.blue() * 255.0) as u8)
}

/// Linha da lista: a letra do status, o caminho e o botão de copiar o
/// caminho. Os com conflito, com a letra na cor de erro e o caminho em negrito.
/// Margem lateral das linhas e dos títulos dentro da lista (área branca).
pub(crate) const ROW_PADDING: i32 = 10;
/// Classe da lista de alterações (respiro embaixo, ver `install_style`).
pub(crate) const LIST_CLASS: &str = "colunas-git-list";
/// Classe da área do conteúdo do painel (fundo na cor de base do tema).
const BODY_CLASS: &str = "colunas-git-body";

/// Título de seção igual ao "Informações" do painel do arquivo: negrito,
/// no tamanho e na cor do texto.
pub(crate) fn section_heading(text: &str) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(text)));
    l.set_xalign(0.0);
    l
}

fn entry_row(entry: &Entry) -> gtk::ListBoxRow {
    let conflict = entry.change == Change::Conflicted;
    let letter = gtk::Label::new(None);
    let letter_text = glib::markup_escape_text(entry.change.letter());
    letter.set_markup(&format!("<tt><b>{letter_text}</b></tt>"));
    if conflict {
        letter.style_context().add_class(CONFLICT_CLASS);
    }
    letter.set_width_chars(1);
    letter.set_tooltip_text(Some(change_label(entry.change)));
    let text = entry.display();
    let path = gtk::Label::new(None);
    if conflict {
        path.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&text)));
    } else {
        path.set_text(&text);
    }
    path.set_xalign(0.0);
    path.set_ellipsize(pango::EllipsizeMode::Middle);
    path.set_tooltip_text(Some(&text));
    let copied = text.clone();
    let copy = copy_button(tr!("Copiar caminho"), move || Some(copied.clone()));
    copy.style_context().add_class(COPY_ROW_CLASS);
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hbox.set_margin_start(ROW_PADDING);
    hbox.set_margin_end(ROW_PADDING - 4);
    hbox.set_margin_top(4);
    hbox.set_margin_bottom(4);
    hbox.pack_start(&letter, false, false, 0);
    hbox.pack_start(&path, true, true, 0);
    hbox.pack_start(&copy, false, false, 0);
    let row = gtk::ListBoxRow::new();
    row.add(&hbox);
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ha_quanto_tempo() {
        let now = 1_800_000_000;
        let age = |secs: i64| relative_age(now - secs, now);
        assert_eq!(age(0).unwrap(), tr!("agora há pouco"));
        assert_eq!(age(-200).unwrap(), tr!("agora há pouco"), "relógio um pouco adiantado");
        assert_eq!(age(-301), None, "no futuro: vale a data completa");
        assert_eq!(age(59).unwrap(), tr!("agora há pouco"));
        assert_eq!(age(60).unwrap(), trn!("há {} minuto", "há {} minutos", 1));
        assert_eq!(age(3599).unwrap(), trn!("há {} minuto", "há {} minutos", 59));
        assert_eq!(age(3600 * 5).unwrap(), trn!("há {} hora", "há {} horas", 5));
        assert_eq!(age(86_400 * 2).unwrap(), trn!("há {} dia", "há {} dias", 2));
        assert_eq!(age(86_400 * 14).unwrap(), trn!("há {} semana", "há {} semanas", 2));
        assert_eq!(age(86_400 * 90).unwrap(), trn!("há {} mês", "há {} meses", 3));
        assert_eq!(age(86_400 * 365 * 3).unwrap(), trn!("há {} ano", "há {} anos", 3));
        // Datas extremas não estouram.
        assert!(relative_age(i64::MIN, now).is_none());
        assert!(relative_age(i64::MAX, now).is_none());
        assert_eq!(relative_age(-62_000_000_000, now).unwrap(), trn!("há {} ano", "há {} anos", (now + 62_000_000_000) as u64 / (365 * 86_400)));
    }

    #[test]
    fn textos_do_branch_de_origem() {
        let ok = |ahead, behind| Tracking::Ok { name: "origin/main".into(), ahead, behind };
        assert_eq!(tracking_text(&ok(0, 0)), format!("origin/main · {}", tr!("em dia")));
        assert_eq!(
            tracking_text(&ok(2, 1)),
            format!("origin/main · {} · {}", trn!("{} à frente", "{} à frente", 2), trn!("{} atrás", "{} atrás", 1))
        );
        assert_eq!(tracking_text(&ok(0, 3)), format!("origin/main · {}", trn!("{} atrás", "{} atrás", 3)));
        assert_eq!(tracking_text(&ok(4, 0)), format!("origin/main · {}", trn!("{} à frente", "{} à frente", 4)));
        assert_eq!(tracking_text(&Tracking::Gone("origin/x".into())), format!("origin/x · {}", tr!("não encontrado")));
        assert_eq!(tracking_text(&Tracking::None), tr!("Sem branch de origem"));
        assert_eq!(tracking_tooltip(&Tracking::None), None);
        let tip = tracking_tooltip(&ok(2, 1)).unwrap();
        assert!(tip.starts_with(&tr!("Branch de origem: {}", "origin/main")), "{tip}");
        assert!(tip.contains(&trn!("{} commit ainda não enviado", "{} commits ainda não enviados", 2)));
        assert!(tip.contains(&trn!("{} commit ainda não trazido", "{} commits ainda não trazidos", 1)));
        let now = 1_800_000_000;
        assert_eq!(
            fetched_text(now - 3 * 86_400, now).unwrap(),
            tr!("Última busca no servidor: {}", trn!("há {} dia", "há {} dias", 3))
        );
        assert_eq!(fetched_text(i64::MAX, now), None, "data que o GLib não representa: sem linha");
    }

    #[test]
    fn texto_e_dica_do_commit() {
        let now = 1_800_000_000;
        let commit = |author: &str, time: i64, message: &str| LastCommit {
            id: "a".repeat(40),
            summary: "Resumo".into(),
            author: author.into(),
            time,
            message: message.into(),
        };
        let c = commit("Maria", now - 7200, "Resumo\n\nCorpo");
        assert_eq!(commit_meta_text(&c, now), format!("Maria · {}", trn!("há {} hora", "há {} horas", 2)));
        let tip = commit_tooltip(&c);
        assert!(tip.starts_with("Resumo\n\nCorpo\n\nMaria\n"), "{tip}");
        assert!(tip.ends_with(&commit_date(now - 7200).unwrap()));
        // Sem autor: só o tempo; sem mensagem: o resumo.
        let c = commit("", now, "");
        assert_eq!(commit_meta_text(&c, now), tr!("agora há pouco"));
        assert!(commit_tooltip(&c).starts_with("Resumo\n\n"));
        // No futuro: a data completa no lugar do "há".
        let c = commit("Ana", now + 86_400, "x");
        assert_eq!(commit_meta_text(&c, now), format!("Ana · {}", commit_date(now + 86_400).unwrap()));
        // Data que o GLib não representa: só o autor, sem derrubar nada.
        let c = commit("Ana", i64::MAX, "x");
        assert_eq!(commit_meta_text(&c, now), "Ana");
        assert_eq!(commit_tooltip(&c), "x\n\nAna");
    }
    use std::path::PathBuf;

    fn repo(name: &str, head: Head) -> Repo {
        Repo { root: PathBuf::from("/tmp").join(name), name: name.into(), head }
    }

    /// Precisa de display: cargo test selo_do_branch -- --ignored
    #[test]
    #[ignore]
    fn selo_do_branch() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let pump = || {
            while gtk::events_pending() {
                gtk::main_iteration();
            }
        };
        let badge = Badge::new();
        let holder = gtk::OffscreenWindow::new();
        holder.add(&badge.widget);
        holder.show_all();
        pump();
        assert!(!badge.widget.is_visible(), "fora de projeto, escondido");

        badge.set_repo(Some(&repo("meu-projeto", Head::Branch("main".into()))));
        pump();
        assert!(badge.widget.is_visible());
        assert_eq!(badge.text(), "main");
        assert!(!badge.label.layout().unwrap().is_ellipsized(), "o branch curto aparece inteiro");
        let tip = badge.widget.tooltip_text().unwrap();
        assert!(tip.contains("meu-projeto") && tip.contains("main"));

        badge.set_repo(Some(&repo("p", Head::Detached("a1b2c3d".into()))));
        assert_eq!(badge.text(), "a1b2c3d");
        assert!(badge.widget.tooltip_text().unwrap().contains("a1b2c3d"));

        badge.set_repo(Some(&repo("sem-head", Head::Unknown)));
        assert_eq!(badge.text(), "sem-head");

        badge.set_repo(Some(&repo("p", Head::Branch("feature/um-nome-bem-comprido".into()))));
        pump();
        assert_eq!(badge.label.ellipsize(), pango::EllipsizeMode::Middle);
        assert!(badge.widget.allocated_width() < 300, "nome longo não alarga a barra");

        badge.set_repo(None);
        assert!(!badge.widget.is_visible());
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-gitp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn commit_all(repo: &git2::Repository, message: &str) {
        let mut index = repo.index().unwrap();
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Teste", "teste@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[]).unwrap();
    }

    fn pump_until(what: &str, done: &dyn Fn() -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(std::time::Instant::now() < end, "demorou: {what}");
            while gtk::events_pending() {
                gtk::main_iteration();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn require_exe() {
        assert!(std::env::var_os("COLUNAS_EXE").is_some(), "falta COLUNAS_EXE (cargo build primeiro)");
    }

    /// O filho de verdade: lê, recusa o danificado, é encerrado no prazo e
    /// ao cancelar. Precisa do programa compilado:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test filho_com_limites -- --ignored
    #[test]
    #[ignore]
    fn filho_com_limites() {
        require_exe();
        let ctx = glib::MainContext::default();
        let base = temp("filho");
        let ok = base.join("ok");
        let repo = git2::Repository::init(&ok).unwrap();
        std::fs::write(ok.join("a"), "a").unwrap();
        commit_all(&repo, "Primeiro");
        std::fs::write(ok.join("a"), "b").unwrap();
        let cancel = gio::Cancellable::new();
        let out = ctx.block_on(run_child(git::PART_STATUS, &ok, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel)).unwrap();
        let st = git::decode_status(&out).unwrap();
        assert_eq!(st.commit.unwrap().summary, "Primeiro");
        assert_eq!(st.entries.len(), 1);

        // Vazio (sem commits).
        let vazio = base.join("vazio");
        git2::Repository::init(&vazio).unwrap();
        let out = ctx.block_on(run_child(git::PART_STATUS, &vazio, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel)).unwrap();
        assert!(matches!(git::decode_status(&out).unwrap().head, HeadState::Unborn(_)));

        // Danificado e "nem é repositório".
        let ruim = base.join("ruim");
        git2::Repository::init(&ruim).unwrap();
        std::fs::write(ruim.join(".git/config"), "[core\n\u{0}lixo = = =").unwrap();
        let r = ctx.block_on(run_child(git::PART_STATUS, &ruim, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel));
        assert_eq!(r, Err(Failure::Child(ChildError::Unreadable)));
        let r = ctx.block_on(run_child(git::PART_STATUS, &base, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel));
        assert_eq!(r, Err(Failure::Child(ChildError::Unreadable)));
        let r = ctx.block_on(run_child("outra-coisa", &ok, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel));
        assert_eq!(r, Err(Failure::Child(ChildError::Failed)));

        // Hostil: a configuração inclui um FIFO e a leitura trava. O prazo
        // encerra o filho.
        let trava = base.join("trava");
        git2::Repository::init(&trava).unwrap();
        let fifo = base.join("fifo");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cria um FIFO no caminho dado.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        // Escrito à mão: pela git2, o próprio teste leria o FIFO e travaria.
        let config = trava.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str(&format!("[include]\n\tpath = {}\n", fifo.display()));
        std::fs::write(&config, text).unwrap();
        let started = std::time::Instant::now();
        let r = ctx.block_on(run_child(git::PART_STATUS, &trava, None, Duration::from_secs(2), git::MAX_OUTPUT, &cancel));
        assert_eq!(r, Err(Failure::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));

        // Cancelar encerra na hora.
        let cancel2 = gio::Cancellable::new();
        let c2 = cancel2.clone();
        glib::timeout_add_local_once(Duration::from_millis(200), move || c2.cancel());
        let started = std::time::Instant::now();
        let r = ctx.block_on(run_child(git::PART_STATUS, &trava, None, STATUS_TIMEOUT, git::MAX_OUTPUT, &cancel2));
        assert_eq!(r, Err(Failure::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// O painel de verdade, com o filho. Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test painel_do_projeto_git -- --ignored
    #[test]
    #[ignore]
    fn painel_do_projeto_git() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("painel");
        let root = base.join("meu-projeto");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        commit_all(&repo, "Primeiro <commit> & cia");
        std::fs::write(root.join("a.txt"), "b").unwrap();
        for i in 0..1500 {
            std::fs::write(root.join(format!("n{i:04}")), "x").unwrap();
        }
        let found = git::find_repo(&root).unwrap();

        let panel = GitPanel::new();
        let holder = gtk::OffscreenWindow::new();
        holder.set_size_request(-1, 600);
        holder.add(&panel.widget);
        holder.show_all();
        panel.widget.set_reveal_child(true);
        let page = |p: &GitPanel| p.stack.visible_child_name().map(|n| n.to_string()).unwrap_or_default();
        assert_eq!(page(&panel), "none");

        // Escondido não lê.
        panel.set_repo(Some(found.clone()));
        assert!(panel.cancel.borrow().is_none(), "escondido, nada roda");
        panel.set_shown(true);
        assert_eq!(page(&panel), "loading");
        pump_until("conteúdo", &|| page(&panel) == "content");
        assert!(panel.branch.text() == "master" || panel.branch.text() == "main");
        assert!(panel.commit.text().contains("Primeiro <commit> & cia"));
        // Autor e há quanto tempo; a dica com a mensagem, o autor e a data.
        assert!(panel.commit_meta.is_visible());
        assert_eq!(panel.commit_meta.text(), format!("Teste · {}", tr!("agora há pouco")));
        let tip = panel.commit.tooltip_text().unwrap();
        assert!(tip.starts_with("Primeiro <commit> & cia\n\nTeste\n"), "{tip}");
        assert_eq!(panel.commit_meta.tooltip_text().unwrap(), tip);
        assert_eq!(panel.list.children().len(), git::MAX_ENTRIES);
        assert!(panel.more.is_visible());
        assert!(panel.more.text().contains("1501"), "{}", panel.more.text());
        assert_eq!(panel.footer_label.text(), footer_summary(&[0, 0, 1, 1500]));
        assert!(panel.footer_label.text().contains("1500"), "{}", panel.footer_label.text());
        // Duas rolagens lado a lado (informações e arquivos), nenhuma dentro
        // de outra.
        fn count_scrollers(w: &gtk::Widget, inside: bool) -> usize {
            let me = w.is::<gtk::ScrolledWindow>();
            assert!(!(me && inside), "rolagem dentro de rolagem");
            usize::from(me)
                + w.downcast_ref::<gtk::Container>()
                    .map_or(0, |c| c.children().iter().map(|ch| count_scrollers(ch, inside || me)).sum())
        }
        assert_eq!(count_scrollers(panel.widget.upcast_ref(), false), 2);

        // Subpasta do mesmo projeto: não lê de novo.
        let gen = panel.gen.get();
        let mut sub = found.clone();
        sub.head = Head::Unknown;
        panel.set_repo(Some(sub));
        assert_eq!(panel.gen.get(), gen);

        // Trocar de projeto no meio da leitura: a leitura antiga é cancelada
        // e não aparece.
        let other = base.join("outro");
        git2::Repository::init(&other).unwrap();
        panel.reload();
        let first = panel.cancel.borrow().clone().unwrap();
        panel.set_repo(git::find_repo(&other));
        assert!(first.is_cancelled());
        pump_until("outro", &|| page(&panel) == "content");
        assert!(panel.no_changes.is_visible());
        assert!(!panel.more.is_visible());
        assert_eq!(panel.list.children().len(), 0);
        assert_eq!(panel.commit.text(), tr!("Nenhum commit ainda."));

        // Danificado: mensagem curta, sem travar.
        let ruim = base.join("ruim");
        git2::Repository::init(&ruim).unwrap();
        std::fs::write(ruim.join(".git/config"), "[core\n\u{0}lixo = = =").unwrap();
        panel.set_repo(Some(Repo { root: ruim, name: "ruim".into(), head: Head::Unknown }));
        pump_until("erro", &|| page(&panel) == "error");
        assert!(!panel.message.text().is_empty());

        // Esconder no meio: cancela e lê de novo ao aparecer.
        panel.set_repo(Some(found.clone()));
        let reading = panel.cancel.borrow().clone().unwrap();
        panel.set_shown(false);
        assert!(reading.is_cancelled());
        panel.set_shown(true);
        pump_until("de volta", &|| page(&panel) == "content");

        // Fora de projeto.
        panel.set_repo(None);
        assert_eq!(page(&panel), "none");
        assert!(!panel.refresh.is_sensitive());

        // O rodapé muda de altura só depois, fora de quem pediu.
        panel.set_footer_height(40);
        assert_ne!(panel.footer_body.size_request().1, 39);
        pump_until("rodapé", &|| panel.footer_body.size_request().1 == 39);
        let _ = std::fs::remove_dir_all(&base);
    }


    #[test]
    fn arquivo_da_pasta_conferido() {
        let base = temp("conferir");
        let root = base.join("p");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "texto").unwrap();
        std::fs::write(root.join("bin"), b"a\0b").unwrap();
        std::fs::write(base.join("segredo"), "fora").unwrap();
        std::os::unix::fs::symlink(base.join("segredo"), root.join("atalho")).unwrap();
        std::fs::create_dir_all(base.join("outra")).unwrap();
        std::fs::write(base.join("outra/x"), "fora").unwrap();
        std::os::unix::fs::symlink(base.join("outra"), root.join("pasta-atalho")).unwrap();
        let fifo = std::ffi::CString::new(root.join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: cria um FIFO no caminho dado.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let f = std::fs::File::create(root.join("grande")).unwrap();
        f.set_len(git::MAX_FILE_BYTES + 1).unwrap();

        assert_eq!(check_working_file(&root, Path::new("src/a.rs")), Ok(root.join("src/a.rs")));
        let say = |rel: &str| match check_working_file(&root, Path::new(rel)) {
            Err(Prepare::Say(t)) => t,
            other => panic!("{rel}: {other:?}"),
        };
        assert!(say("bin").contains("PDF"));
        assert!(say("grande").contains("grande demais"));
        assert!(say("nao-existe").contains("apagado"));
        assert!(say("atalho").contains("arquivo comum"), "atalho não é seguido");
        assert!(say("fifo").contains("arquivo comum"), "FIFO não é lido");
        assert!(say("src").contains("arquivo comum"));
        assert!(say("pasta-atalho/x").contains("fora da pasta"), "pasta-atalho para fora do projeto");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copias_orfas_sao_apagadas() {
        let base = temp("orfas");
        // pid 0 nunca é de um processo do usuário; o deste teste está vivo.
        let orphan = base.join("colunas-git-0-abc123");
        let alive = base.join(format!("colunas-git-{}-abc123", std::process::id()));
        let other = base.join("outra-coisa-0-x");
        for d in [&orphan, &alive, &other] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f"), "x").unwrap();
        }
        remove_orphan_copies(&base);
        assert!(!orphan.exists());
        assert!(alive.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn copia_do_commit_em_pasta_privada() {
        assert_eq!(commit_copy_name(Path::new("src/main.rs"), "a1b2c3d"), OsString::from("main @ a1b2c3d.rs"));
        assert_eq!(commit_copy_name(Path::new("Makefile"), "a1b2c3d"), OsString::from("Makefile @ a1b2c3d"));
        assert_eq!(commit_copy_name(Path::new(".gitignore"), "a1b2c3d"), OsString::from(".gitignore @ a1b2c3d"));
        let copies = [("a1b2c3d".to_string(), b"conteudo".to_vec()), ("preparado".to_string(), b"outro".to_vec())];
        let (dir, files) = write_copies(Path::new("x/n\u{e3}o.txt"), &copies).unwrap();
        let file = files[0].clone();
        assert_eq!(files[1].file_name().unwrap(), "n\u{e3}o @ preparado.txt");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"outro");
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700, "pasta privada");
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o400, "só leitura");
        assert_eq!(std::fs::read(&file).unwrap(), b"conteudo");
        assert!(dir.parent() == Some(glib::user_runtime_dir().as_path()) || dir.starts_with(std::env::temp_dir()));
        let temp = TempDir(dir.clone());
        drop(temp);
        assert!(!dir.exists(), "apagada ao sair de cena");
    }

    /// O head-file pelo filho de verdade:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test filho_head_file -- --ignored
    #[test]
    #[ignore]
    fn filho_head_file() {
        require_exe();
        let ctx = glib::MainContext::default();
        let base = temp("filho-head");
        let repo = git2::Repository::init(&base).unwrap();
        std::fs::write(base.join("a.txt"), "antes").unwrap();
        commit_all(&repo, "um");
        std::fs::write(base.join("a.txt"), "depois").unwrap();
        let cancel = gio::Cancellable::new();
        let max = git::MAX_FILE_BYTES as usize + 64;
        let run = |rel: &str| {
            ctx.block_on(run_child(git::PART_HEAD_FILE, &base, Some(Path::new(rel)), HEAD_FILE_TIMEOUT, max, &cancel))
        };
        assert_eq!(git::decode_file(&run("a.txt").unwrap()), Some(&b"antes"[..]));
        assert_eq!(run("novo"), Err(Failure::Child(ChildError::NotInHead)));
        assert_eq!(run("../a.txt"), Err(Failure::Child(ChildError::Failed)));
        assert_eq!(run("/etc/passwd"), Err(Failure::Child(ChildError::Failed)));
        // Saída maior que o limite pedido: o filho é encerrado.
        let r = ctx.block_on(run_child(git::PART_HEAD_FILE, &base, Some(Path::new("a.txt")), HEAD_FILE_TIMEOUT, 10, &cancel));
        assert_eq!(r, Err(Failure::Invalid));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Dois cliques num arquivo alterado: a comparação abre com a cópia do
    /// commit, que some ao fechar a janela. Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test comparar_com_ultimo_commit -- --ignored
    #[test]
    #[ignore]
    fn comparar_com_ultimo_commit() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("comparar");
        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a.rs"), "fn um() {}\n").unwrap();
        std::fs::write(root.join("b.bin"), "texto antes").unwrap();
        commit_all(&repo, "um");
        std::fs::write(root.join("a.rs"), "fn dois() {}\n").unwrap();
        std::fs::write(root.join("b.bin"), b"agora\0binario").unwrap();
        std::fs::write(root.join("novo.txt"), "x").unwrap();

        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        let panel = GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("lista", &|| panel.entries.borrow().len() == 3);
        let index = |name: &str| panel.entries.borrow().iter().position(|e| e.path == Path::new(name)).unwrap();
        let ours = |pred: &dyn Fn(&gtk::Window) -> bool| {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .find(|w| w.is_visible() && pred(w))
        };
        let runtime = glib::user_runtime_dir();
        let copies = || {
            std::fs::read_dir(&runtime)
                .map(|d| {
                    d.flatten()
                        .filter(|e| e.file_name().to_string_lossy().starts_with(&format!("colunas-git-{}-", std::process::id())))
                        .count()
                })
                .unwrap_or(0)
        };
        assert_eq!(copies(), 0);

        // Alterado: abre a comparação.
        panel.compare(index("a.rs"));
        pump_until("comparação", &|| ours(&|w| w.title().map_or(false, |t| t.contains("a @ "))).is_some());
        let diff = ours(&|w| w.title().map_or(false, |t| t.contains("a @ "))).unwrap();
        let title = diff.title().unwrap().to_string();
        assert!(title.contains("a.rs"), "{title}");
        assert_eq!(copies(), 1, "a cópia existe com a janela aberta");
        // Uma pessoa leva mais que isso para fechar.
        let wait = std::time::Instant::now() + Duration::from_millis(200);
        pump_until("um instante", &|| std::time::Instant::now() > wait);
        // SAFETY: fecha a janela de teste, como o botão de fechar.
        unsafe { diff.destroy() };
        pump_until("cópia apagada", &|| copies() == 0);

        // Novo e binário: só uma mensagem, sem comparação nem cópia.
        for name in ["novo.txt", "b.bin"] {
            panel.compare(index(name));
            pump_until("mensagem", &|| ours(&|w| w.is::<gtk::MessageDialog>()).is_some());
            let dialog = ours(&|w| w.is::<gtk::MessageDialog>()).unwrap();
            assert_eq!(copies(), 0, "{name}: sem cópia");
            // SAFETY: fecha o aviso de teste.
            unsafe { dialog.destroy() };
            pump_until("aviso fechado", &|| ours(&|w| w.is::<gtk::MessageDialog>()).is_none());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// O diff do Git compara uma cópia temporária, apagada ao fechar a
    /// janela: não oferece o Meld (ele ficaria com um arquivo que some, e
    /// editar a cópia não muda o projeto), mesmo com o Meld instalado.
    /// Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test diff_do_git_sem_meld -- --ignored
    #[test]
    #[ignore]
    fn diff_do_git_sem_meld() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("sem-meld");
        // Um "meld" de mentira no PATH (não faz nada): o Colunas acha que
        // ele está instalado. Um teste por processo: mudar o PATH é seguro.
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("meld");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
        assert!(glib::find_program_in_path("meld").is_some(), "o meld de mentira está no PATH");

        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a.rs"), "fn um() {}\n").unwrap();
        commit_all(&repo, "um");
        std::fs::write(root.join("a.rs"), "fn dois() {}\n").unwrap();

        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        let panel = GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("lista", &|| panel.entries.borrow().len() == 1);
        let diff_window = || {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .find(|w| w.is_visible() && w.title().map_or(false, |t| t.contains("a @ ")))
        };
        panel.compare(0);
        pump_until("comparação", &|| diff_window().is_some());
        let diff = diff_window().unwrap();
        assert!(
            !crate::file_diff::has_button(diff.upcast_ref(), tr!("Abrir no Meld")),
            "o diff do Git não oferece o Meld"
        );
        // SAFETY: fecha a janela de teste, como o botão de fechar.
        unsafe { diff.destroy() };
        let _ = std::fs::remove_dir_all(&base);
    }


    /// Recusa de segurança (pasta de trabalho em outro lugar): os botões
    /// Branches/Histórico/Remotos ficam desativados, com o motivo na dica,
    /// porque as janelas só repetiriam a recusa. Sem a recusa, voltam. Num
    /// repositório danificado continuam ativos (branches e histórico ainda
    /// podem ser lidos). Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test recusa_desativa_botoes_das_janelas -- --ignored
    #[test]
    #[ignore]
    fn recusa_desativa_botoes_das_janelas() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("recusa-botoes");
        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a.txt"), "um").unwrap();
        commit_all(&repo, "um");
        let elsewhere = base.join("outro-lugar");
        std::fs::create_dir_all(&elsewhere).unwrap();
        repo.config().unwrap().set_str("core.worktree", elsewhere.to_str().unwrap()).unwrap();

        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        let panel = GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        let showing = |name: &str| panel.stack.visible_child_name().as_deref() == Some(name);
        pump_until("recusa", &|| showing("error"));
        assert_eq!(panel.message.text().as_str(), Failure::Child(ChildError::Unusual).message());
        for (kind, button) in &panel.window_buttons {
            assert!(!button.is_sensitive(), "{kind:?}: desativado na recusa");
            assert_eq!(button.tooltip_text().as_deref(), Some(tr!("Indisponível: por segurança, o Colunas não lê os detalhes deste repositório.")));
        }

        // Sem a recusa: ⟳ lê de novo e os botões voltam.
        repo.config().unwrap().remove("core.worktree").unwrap();
        panel.reload();
        pump_until("lido", &|| panel.loaded_root.borrow().is_some());
        for (kind, button) in &panel.window_buttons {
            assert!(button.is_sensitive(), "{kind:?}: ativo sem recusa");
            assert_eq!(button.tooltip_text().as_deref(), Some(kind.button_tooltip()));
        }

        // Danificado (índice ilegível): mensagem, mas os botões ficam.
        std::fs::write(root.join(".git/index"), "lixo").unwrap();
        panel.reload();
        pump_until("danificado", &|| showing("error"));
        assert_eq!(panel.message.text().as_str(), Failure::Child(ChildError::Unreadable).message());
        for (kind, button) in &panel.window_buttons {
            assert!(button.is_sensitive(), "{kind:?}: ativo no danificado");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Grupos (títulos com contagem), resumo do rodapé e, numa preparada,
    /// a comparação último commit × versão preparada. Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test grupos_e_versao_preparada -- --ignored
    /// (com COLUNAS_PRINTS=<pasta>, salva um print do painel)
    #[test]
    #[ignore]
    fn grupos_e_versao_preparada() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("grupos");
        let root = base.join("meu-projeto");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("duas-vezes.txt"), "do commit\n").unwrap();
        std::fs::write(root.join("tirado.txt"), "x\n").unwrap();
        commit_all(&repo, "um");
        std::fs::write(root.join("duas-vezes.txt"), "preparado\n").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("duas-vezes.txt")).unwrap();
        index.remove_path(Path::new("tirado.txt")).unwrap();
        index.write().unwrap();
        std::fs::write(root.join("duas-vezes.txt"), "mexido de novo\n").unwrap();
        let index_before = std::fs::read(root.join(".git/index")).unwrap();

        // Títulos e rodapé (num painel fora da tela, para o print).
        let shown = GitPanel::new();
        let holder = gtk::OffscreenWindow::new();
        holder.set_size_request(-1, 420);
        holder.add(&shown.widget);
        holder.show_all();
        shown.widget.set_reveal_child(true);
        shown.set_repo(git::find_repo(&root));
        shown.set_shown(true);
        pump_until("lista", &|| shown.entries.borrow().len() == 4);
        let groups: Vec<(Group, Change)> = shown.entries.borrow().iter().map(|e| (e.group, e.change)).collect();
        assert_eq!(
            groups,
            vec![
                (Group::Staged, Change::Modified),
                (Group::Staged, Change::Deleted),
                (Group::Unstaged, Change::Modified),
                (Group::Untracked, Change::Untracked),
            ]
        );
        let header = |i: i32| {
            shown
                .list
                .row_at_index(i)
                .unwrap()
                .header()
                .map(|h| h.downcast::<gtk::Label>().unwrap().text().to_string())
        };
        assert_eq!(header(0), Some(group_title(Group::Staged, 2)));
        assert_eq!(header(1), None, "mesmo grupo, sem título");
        assert_eq!(header(2), Some(group_title(Group::Unstaged, 1)));
        assert_eq!(header(3), Some(group_title(Group::Untracked, 1)));
        assert!(!shown.changes_caption.is_visible(), "com alterações, os títulos dos grupos");
        assert_eq!(shown.footer_label.text(), footer_summary(&[0, 2, 1, 1]));
        assert_eq!(footer_summary(&[0, 2, 1, 1]), "2 preparadas · 1 não preparada · 1 nova");
        assert_eq!(footer_summary(&[1, 0, 0, 0]), "1 com conflito");
        assert_eq!(footer_summary(&[0; 4]), tr!("Sem alterações"));
        assert!(!shown.more.is_visible());
        if let Some(dir) = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from) {
            let wait = std::time::Instant::now() + Duration::from_millis(300);
            pump_until("desenho", &|| std::time::Instant::now() > wait);
            holder.pixbuf().unwrap().savev(dir.join("painel-git-grupos.png"), "png", &[]).unwrap();
        }

        // Comparações (num painel dentro de uma janela de verdade).
        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        let panel = GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("lista", &|| panel.entries.borrow().len() == 4);
        let ours = |pred: &dyn Fn(&gtk::Window) -> bool| {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .find(|w| w.is_visible() && pred(w))
        };
        let runtime = glib::user_runtime_dir();
        let prefix = format!("colunas-git-{}-", std::process::id());
        let dirs = || -> Vec<PathBuf> {
            std::fs::read_dir(&runtime)
                .map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix)).map(|e| e.path()).collect())
                .unwrap_or_default()
        };
        assert!(dirs().is_empty());
        let is_diff = |w: &gtk::Window| w.title().map_or(false, |t| t.contains("duas-vezes @ "));
        let close = |w: gtk::Window| {
            let wait = std::time::Instant::now() + Duration::from_millis(200);
            pump_until("um instante", &|| std::time::Instant::now() > wait);
            // SAFETY: fecha a janela de teste, como o botão de fechar.
            unsafe { w.destroy() };
        };

        // Preparada: último commit × versão preparada, as duas cópias.
        panel.compare(0);
        pump_until("comparação", &|| ours(&is_diff).is_some());
        let diff = ours(&is_diff).unwrap();
        let title = diff.title().unwrap().to_string();
        let staged_name = format!("duas-vezes @ {}.txt", tr!("preparado"));
        assert!(title.contains(&staged_name), "{title}");
        assert!(!title.contains("“duas-vezes.txt”"), "não é o arquivo da pasta: {title}");
        let made = dirs();
        assert_eq!(made.len(), 1);
        let mut contents: Vec<Vec<u8>> =
            std::fs::read_dir(&made[0]).unwrap().flatten().map(|e| std::fs::read(e.path()).unwrap()).collect();
        contents.sort();
        assert_eq!(contents, vec![b"do commit\n".to_vec(), b"preparado\n".to_vec()]);
        close(diff);
        pump_until("cópias apagadas", &|| dirs().is_empty());

        // Não preparada: último commit × pasta.
        panel.compare(2);
        pump_until("comparação", &|| ours(&is_diff).is_some());
        let diff = ours(&is_diff).unwrap();
        let title = diff.title().unwrap().to_string();
        assert!(title.contains("“duas-vezes.txt”") && !title.contains(&staged_name), "{title}");
        assert_eq!(dirs().len(), 1);
        assert_eq!(std::fs::read_dir(&dirs()[0]).unwrap().count(), 1, "só a cópia do commit");
        close(diff);
        pump_until("cópia apagada", &|| dirs().is_empty());

        // Tirado da preparada e não rastreado: só mensagem, sem cópia.
        for i in [1, 3] {
            panel.compare(i);
            pump_until("mensagem", &|| ours(&|w| w.is::<gtk::MessageDialog>()).is_some());
            let dialog = ours(&|w| w.is::<gtk::MessageDialog>()).unwrap();
            assert!(dirs().is_empty(), "{i}: sem cópia");
            // SAFETY: fecha o aviso de teste.
            unsafe { dialog.destroy() };
            pump_until("aviso fechado", &|| ours(&|w| w.is::<gtk::MessageDialog>()).is_none());
        }
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index_before, "índice não regravado");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Sair de um projeto com a lista cheia (e o F5 nele) não trava: antes,
    /// cada linha removida recriava o título de grupo da seguinte (10 s com
    /// 1000 linhas). Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test sair_do_projeto_com_muitas_alteracoes -- --ignored
    #[test]
    #[ignore]
    fn sair_do_projeto_com_muitas_alteracoes() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("sair");
        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a"), "a").unwrap();
        commit_all(&repo, "um");
        std::fs::write(root.join("a"), "b").unwrap();
        for i in 0..1500 {
            std::fs::write(root.join(format!("n{i:04}")), "x").unwrap();
        }
        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        main.set_default_size(400, 700);
        let panel = GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("lista", &|| panel.entries.borrow().len() == git::MAX_ENTRIES);
        let limit = Duration::from_secs(2);

        // F5 com a lista cheia: a limpeza antes de mostrar de novo.
        let t = std::time::Instant::now();
        panel.clear_content();
        assert!(t.elapsed() < limit, "limpar a lista levou {:?}", t.elapsed());
        assert_eq!(panel.list.children().len(), 0);

        // Volta a encher e sai do projeto (painel fechado: a lista segue carregada).
        panel.reload();
        pump_until("lista de novo", &|| panel.list.children().len() == git::MAX_ENTRIES);
        panel.set_shown(false);
        let t = std::time::Instant::now();
        panel.set_repo(None);
        assert!(t.elapsed() < limit, "sair do projeto levou {:?}", t.elapsed());
        assert_eq!(panel.list.children().len(), 0);
        assert_eq!(panel.stack.visible_child_name().as_deref(), Some("none"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Branch de origem, à frente/atrás e a última busca, lidos pelo filho
    /// depois da lista; fora de um branch, somem. Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test branch_de_origem_no_painel -- --ignored
    /// (com COLUNAS_PRINTS=<pasta>, salva um print do painel)
    #[test]
    #[ignore]
    fn branch_de_origem_no_painel() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("origem");
        let root = base.join("meu-projeto");
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a"), "a").unwrap();
        commit_all(&repo, "base");
        let branch = repo.head().unwrap().shorthand().unwrap().to_string();
        let base_id = repo.head().unwrap().target().unwrap();
        let mut cfg = std::fs::read_to_string(root.join(".git/config")).unwrap();
        cfg.push_str(&format!(
            "[remote \"origin\"]\n\turl = https://fulano:senha@servidor.example/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"{branch}\"]\n\tremote = origin\n\tmerge = refs/heads/{branch}\n"
        ));
        std::fs::write(root.join(".git/config"), cfg).unwrap();
        let parent = repo.find_commit(base_id).unwrap();
        let sig = git2::Signature::now("Outro", "o@example.com").unwrap();
        let theirs = repo.commit(None, &sig, &sig, "lá", &parent.tree().unwrap(), &[&parent]).unwrap();
        repo.reference(&format!("refs/remotes/origin/{branch}"), theirs, true, "teste").unwrap();
        std::fs::write(root.join("a"), "b").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "aqui", &tree, &[&parent]).unwrap();
        std::fs::write(root.join(".git/FETCH_HEAD"), "x").unwrap();
        std::fs::write(root.join("novo.txt"), "x").unwrap();

        let panel = GitPanel::new();
        let holder = gtk::OffscreenWindow::new();
        holder.set_size_request(-1, 420);
        holder.add(&panel.widget);
        holder.show_all();
        panel.widget.set_reveal_child(true);
        assert!(!panel.upstream_row.is_visible() && !panel.fetched.is_visible(), "antes de ler, escondidas");
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("branch de origem", &|| panel.upstream_row.is_visible());
        let origin = format!("origin/{branch}");
        assert_eq!(panel.upstream.text(), tracking_text(&Tracking::Ok { name: origin.clone(), ahead: 1, behind: 1 }));
        assert!(panel.upstream_copy.is_visible());
        assert_eq!(panel.upstream_text.borrow().as_deref(), Some(origin.as_str()), "copia só o nome");
        let tip = panel.upstream.tooltip_text().unwrap();
        assert!(!tip.contains("senha") && !tip.contains("servidor.example"), "{tip}");
        assert!(panel.fetched.is_visible());
        assert_eq!(panel.fetched.text(), tr!("Última busca no servidor: {}", tr!("agora há pouco")));
        assert!(panel.cancel.borrow().is_none(), "leitura terminada");
        assert!(!panel.spinner.is_visible());
        // Fundo como o da Prateleira: o conteúdo todo (branch, commit e a
        // lista) na cor da lista; título e rodapé na cor da janela.
        let wait = std::time::Instant::now() + Duration::from_millis(300);
        pump_until("desenho", &|| std::time::Instant::now() > wait);
        let pix = holder.pixbuf().unwrap();
        let bytes = pix.read_pixel_bytes();
        let (stride, channels) = (pix.rowstride() as usize, pix.n_channels() as usize);
        let at = |x: i32, y: i32| {
            let i = y as usize * stride + x as usize * channels;
            [bytes[i], bytes[i + 1], bytes[i + 2]]
        };
        let y_of = |w: &gtk::Widget| w.translate_coordinates(&panel.widget, 0, 0).unwrap().1;
        let x = WIDTH - 6;
        let behind_branch = at(x, y_of(panel.branch.upcast_ref()) + 2);
        let behind_row = at(x, y_of(panel.list.row_at_index(0).unwrap().upcast_ref()) + 4);
        let header = at(x - 40, 3);
        let footer = at(x - 40, y_of(panel.footer_label.upcast_ref()) + 2);
        assert_eq!(behind_branch, behind_row, "branch e lista no mesmo fundo");
        assert_ne!(behind_branch, header, "título na cor da janela");
        assert_eq!(header, footer, "rodapé na cor da janela, como o título");
        assert!(panel.stack.style_context().has_class(BODY_CLASS));
        if let Some(dir) = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from) {
            pix.savev(dir.join("painel-git-origem.png"), "png", &[]).unwrap();
        }

        // F5: o que está na tela fica até a resposta nova.
        panel.reload();
        assert!(panel.upstream_row.is_visible(), "sem piscar no F5");
        pump_until("relido", &|| panel.cancel.borrow().is_none());
        assert!(panel.upstream_row.is_visible());

        // HEAD solto: sem branch de origem.
        let head = repo.head().unwrap().target().unwrap();
        repo.set_head_detached(head).unwrap();
        panel.reload();
        pump_until("solto", &|| panel.cancel.borrow().is_none());
        assert!(!panel.upstream_row.is_visible() && !panel.fetched.is_visible());

        // Sair do projeto: some.
        repo.set_head(&format!("refs/heads/{branch}")).unwrap();
        panel.reload();
        pump_until("de volta", &|| panel.upstream_row.is_visible() && panel.cancel.borrow().is_none());
        // Prazo esgotado: uma frase curta, sem copiar nem última busca.
        panel.show_upstream_failure(Failure::TimedOut);
        assert_eq!(panel.upstream.text(), tr!("Comparar com o branch de origem demorou demais."));
        assert!(panel.upstream_row.is_visible() && !panel.upstream_copy.is_visible() && !panel.fetched.is_visible());
        assert!(panel.upstream_text.borrow().is_none());
        panel.set_repo(None);
        assert!(!panel.upstream_row.is_visible() && !panel.fetched.is_visible());
        assert!(panel.upstream_text.borrow().is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A lista de arquivos fica com a altura que sobra da janela (e as
    /// informações de cima, inteiras); os botões ficam fixos embaixo.
    /// cargo test lista_com_altura_da_janela -- --ignored
    #[test]
    #[ignore]
    fn lista_com_altura_da_janela() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let panel = GitPanel::new();
        let holder = gtk::OffscreenWindow::new();
        holder.add(&panel.widget);
        panel.widget.set_reveal_child(true);
        let entries: Vec<Entry> = (0..300)
            .map(|i| Entry { group: Group::Untracked, change: Change::Untracked, path: PathBuf::from(format!("n{i:03}")) })
            .collect();
        let status = Status {
            head: HeadState::Branch("main".into()),
            in_progress: None,
            commit: Some(LastCommit {
                id: "a".repeat(40),
                summary: "Resumo".into(),
                author: "Ana".into(),
                time: 0,
                message: "Resumo".into(),
            }),
            total: 300,
            counts: [0, 0, 0, 300],
            entries,
        };
        panel.show_status(Path::new("/tmp/p"), &status);
        let measure = |height: i32| {
            holder.set_size_request(-1, height);
            holder.show_all();
            let wait = std::time::Instant::now() + Duration::from_millis(300);
            pump_until("desenho", &|| std::time::Instant::now() > wait);
            let info = panel.files_scroller.parent().unwrap().downcast::<gtk::Box>().unwrap().children()[1].clone();
            (info.allocated_height(), panel.files_scroller.allocated_height(), panel.window_buttons[0].1.allocated_height())
        };
        let (info_tall, files_tall, button) = measure(900);
        let (info_short, files_short, _) = measure(600);
        // Mais altura vai toda para a lista; a parte de cima não muda.
        assert_eq!(info_tall, info_short);
        assert!((files_tall - files_short - 300).abs() <= 2, "lista: {files_short} → {files_tall}");
        assert!(files_short >= FILES_MIN_HEIGHT);
        assert!(button > 10, "botões visíveis");
        // Ordem de cima para baixo: lista, resumo (com o ⟳), botões no
        // rodapé alinhado com a barra de caminho (como na Prateleira).
        let y = |w: &gtk::Widget| w.translate_coordinates(&panel.widget, 0, 0).unwrap().1;
        let list_bottom = y(panel.files_scroller.upcast_ref()) + panel.files_scroller.allocated_height();
        let summary_top = y(panel.footer_label.upcast_ref());
        let button = panel.window_buttons[0].1.clone();
        assert!(summary_top >= list_bottom, "resumo ({summary_top}) logo abaixo da lista ({list_bottom})");
        assert!(summary_top - list_bottom < 12, "sem espaço sobrando entre a lista e o resumo");
        assert!(y(button.upcast_ref()) > summary_top, "botões abaixo do resumo");
        assert!(button.is_ancestor(&panel.footer_body), "botões no rodapé alinhado");
        assert!(!panel.refresh.is_ancestor(&panel.footer_body), "o ⟳ fica com o resumo");
        let linked = button.parent().unwrap();
        assert!(linked.style_context().has_class("linked"), "colados, como na Prateleira");
        assert!(button.allocated_height() <= 30, "compactos: {} px", button.allocated_height());
        // A lista rola sozinha (as informações ficam à vista).
        let adj = panel.files_scroller.vadjustment();
        assert!(adj.upper() > adj.page_size(), "300 linhas não cabem: a lista rola");
        // Janela baixa: a lista não some (altura mínima).
        let (_, files_tiny, _) = measure(250);
        assert!(files_tiny >= FILES_MIN_HEIGHT, "lista com {files_tiny} px");
        // Como no app: o rodapé com a altura das barras de baixo da aba, os
        // botões no meio dele.
        panel.set_footer_height(40);
        measure(700);
        assert_eq!(panel.footer_body.allocated_height(), 39);
        let button_y = button.translate_coordinates(&panel.footer_body, 0, 0).unwrap().1;
        let gap_below = 39 - button_y - button.allocated_height();
        assert!((button_y - gap_below).abs() <= 1, "botões centralizados no rodapé ({button_y} acima, {gap_below} abaixo)");
        if let Some(dir) = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from) {
            holder.pixbuf().unwrap().savev(dir.join("painel-git-botoes.png"), "png", &[]).unwrap();
        }
    }

    /// Faixa de operação em andamento, conflitos primeiro e destacados, e
    /// os botões de copiar. Precisa de display:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test faixa_conflitos_e_copiar -- --ignored
    /// (com COLUNAS_PRINTS=<pasta>, salva um print do painel)
    #[test]
    #[ignore]
    fn faixa_conflitos_e_copiar() {
        require_exe();
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("faixa");
        let root = base.join("meu-projeto");
        // Merge com conflito de verdade, feito pela git2 (só no teste).
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("a.txt"), "base\n").unwrap();
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        commit_all(&repo, "base");
        let base_commit = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("outro", &base_commit, false).unwrap();
        let main_ref = repo.head().unwrap().name().unwrap().to_string();
        let commit_on = |message: &str, text: &str| {
            std::fs::write(root.join("a.txt"), text).unwrap();
            let mut index = repo.index().unwrap();
            index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
            index.write().unwrap();
            let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
            let sig = git2::Signature::now("Teste", "teste@example.com").unwrap();
            let parent = repo.head().unwrap().peel_to_commit().unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent]).unwrap()
        };
        commit_on("daqui", "daqui\n");
        repo.set_head("refs/heads/outro").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        let theirs = commit_on("de lá", "de lá\n");
        repo.set_head(&main_ref).unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        let annotated = repo.find_annotated_commit(theirs).unwrap();
        repo.merge(&[&annotated], None, None).unwrap();
        std::fs::write(root.join("b.txt"), "b mudou\n").unwrap();

        let panel = GitPanel::new();
        let holder = gtk::OffscreenWindow::new();
        holder.set_size_request(-1, 420);
        holder.add(&panel.widget);
        holder.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(git::find_repo(&root));
        panel.set_shown(true);
        pump_until("conteúdo", &|| panel.stack.visible_child_name().as_deref() == Some("content"));
        let wait = std::time::Instant::now() + Duration::from_millis(300);
        pump_until("desenho", &|| std::time::Instant::now() > wait);

        // A faixa: operação e conflitos.
        assert!(panel.banner.is_visible());
        let text = panel.banner_label.text();
        assert!(text.contains(tr!("Merge em andamento")) && text.contains('1'), "{text}");
        // Conflito primeiro, com a letra U.
        assert_eq!(panel.entries.borrow()[0].change, Change::Conflicted);
        assert_eq!(panel.entries.borrow()[0].path, Path::new("a.txt"));

        // Copiar: branch, hash curto e caminho.
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        let branch = panel.branch.text().to_string();
        panel.branch_copy.clicked();
        assert_eq!(clipboard.wait_for_text().as_deref(), Some(branch.as_str()));
        panel.commit_copy.clicked();
        let short = panel.last_commit.borrow().as_ref().unwrap().short_id().to_string();
        assert_eq!(clipboard.wait_for_text().as_deref(), Some(short.as_str()));
        assert_eq!(short.len(), 7);
        let row = panel.list.row_at_index(0).unwrap();
        fn find_copy(w: &gtk::Widget) -> Option<gtk::Button> {
            if let Some(b) = w.downcast_ref::<gtk::Button>() {
                if b.style_context().has_class(COPY_CLASS) {
                    return Some(b.clone());
                }
            }
            w.downcast_ref::<gtk::Container>()?.children().iter().find_map(find_copy)
        }
        let row_copy = find_copy(row.upcast_ref()).expect("botão de copiar na linha");
        assert!(row_copy.style_context().has_class(COPY_ROW_CLASS));
        row_copy.clicked();
        assert_eq!(clipboard.wait_for_text().as_deref(), Some("a.txt"));

        // Discreto: sem borda, ícone do tamanho da fonte, não mais alto que o texto.
        let image = panel.branch_copy.image().unwrap().downcast::<gtk::Image>().unwrap();
        let px = image.pixel_size();
        assert!((10..=16).contains(&px), "ícone de {px} px");
        assert_eq!(panel.branch_copy.relief(), gtk::ReliefStyle::None);
        let line = panel.branch.allocated_height();
        assert!(panel.branch_copy.allocated_height() <= line + 2, "botão {} px numa linha de {line}", panel.branch_copy.allocated_height());

        if let Some(dir) = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from) {
            holder.pixbuf().unwrap().savev(dir.join("painel-git-conflito.png"), "png", &[]).unwrap();
            // Com a linha do conflito selecionada.
            panel.list.select_row(Some(&row));
            let wait = std::time::Instant::now() + Duration::from_millis(200);
            pump_until("seleção", &|| std::time::Instant::now() > wait);
            holder.pixbuf().unwrap().savev(dir.join("painel-git-conflito-selecionado.png"), "png", &[]).unwrap();
        }

        // Repositório limpo: sem faixa.
        let limpo = base.join("limpo");
        let r2 = git2::Repository::init(&limpo).unwrap();
        std::fs::write(limpo.join("x"), "x").unwrap();
        commit_all(&r2, "um");
        panel.set_repo(git::find_repo(&limpo));
        pump_until("limpo", &|| panel.stack.visible_child_name().as_deref() == Some("content"));
        assert!(!panel.banner.is_visible());
        let _ = std::fs::remove_dir_all(&base);
    }


    /// O painel fica com a largura fixa, mesmo com textos longos na faixa de
    /// aviso, no branch, no resumo do commit e nos caminhos. Precisa de display:
    /// cargo test largura_fixa_com_textos_longos -- --ignored
    #[test]
    #[ignore]
    fn largura_fixa_com_textos_longos() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let panel = GitPanel::new();
        let content = gtk::DrawingArea::new();
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.pack_start(&content, true, true, 0);
        body.pack_start(&panel.widget, false, false, 0);
        let holder = gtk::OffscreenWindow::new();
        holder.set_size_request(1000, 500);
        holder.add(&body);
        holder.show_all();
        panel.widget.set_reveal_child(true);
        let long = "palavra ".repeat(40);
        let status = Status {
            head: HeadState::Branch(format!("feature/{}", "x".repeat(120))),
            in_progress: Some(InProgress::Merge),
            commit: Some(LastCommit {
                id: "a".repeat(40),
                summary: long.clone(),
                author: format!("Autor{}", "x".repeat(150)),
                time: 0,
                message: long.clone(),
            }),
            total: 2000,
            counts: [1500, 0, 500, 0],
            entries: vec![
                Entry {
                    group: Group::Conflicted,
                    change: Change::Conflicted,
                    path: PathBuf::from(format!("{}/arquivo.rs", "pasta-comprida".repeat(20))),
                },
                Entry { group: Group::Unstaged, change: Change::Modified, path: PathBuf::from("curto.rs") },
            ],
        };
        panel.show_status(Path::new("/tmp/p"), &status);
        panel.show_upstream(Some(&Upstream {
            tracking: Tracking::Ok { name: format!("origin/{}", "y".repeat(200)), ahead: 123_456, behind: 7_890 },
            fetched: Some(0),
        }));
        let wait = std::time::Instant::now() + Duration::from_millis(500);
        pump_until("desenho", &|| std::time::Instant::now() > wait);
        assert!(panel.banner.is_visible());
        assert!(panel.commit_meta.is_visible());
        assert!(panel.upstream_row.is_visible() && panel.fetched.is_visible());
        // O texto da faixa usa a largura do painel (não quebra letra por letra).
        assert!(panel.banner_label.allocated_width() > WIDTH / 2, "faixa com {} px", panel.banner_label.allocated_width());
        assert!(panel.footer_label.allocated_width() > WIDTH / 3, "rodapé com {} px", panel.footer_label.allocated_width());
        let (_, natural) = panel.widget.preferred_width();
        let width = panel.widget.allocated_width();
        assert!(width <= WIDTH + 2, "painel com {width} px (natural {natural}); devia ficar em {WIDTH}");
        assert!(content.allocated_width() >= 1000 - WIDTH - 2, "o conteúdo encolheu: {}", content.allocated_width());
        // Botões das janelas: os três cabem, sem alargar o painel.
        for (_, button) in &panel.window_buttons {
            assert!(button.allocated_width() > 60, "botão com {} px", button.allocated_width());
        }
        // A altura mínima (antes destes botões: 164 px com a faixa, na
        // largura do painel) só cresce o da linha dos botões e o mínimo da
        // lista, por maior que seja o texto.
        let (min_height, _) = panel.widget.preferred_height_for_width(WIDTH + 1);
        let buttons = panel.window_buttons[0].1.parent().unwrap().allocated_height() + 12 + 1;
        let limit = 164 + buttons + FILES_MIN_HEIGHT + 18;
        assert!(min_height <= limit, "altura mínima {min_height} px (limite {limit})");

        // A letra do conflito: cor de erro; com a linha selecionada, a do
        // texto selecionado (não some no fundo).
        let row = panel.list.row_at_index(0).unwrap();
        fn first_label(w: &gtk::Widget) -> Option<gtk::Label> {
            if let Some(l) = w.downcast_ref::<gtk::Label>() {
                return Some(l.clone());
            }
            w.downcast_ref::<gtk::Container>()?.children().iter().find_map(first_label)
        }
        let letter = first_label(row.upcast_ref()).unwrap();
        assert!(letter.style_context().has_class(CONFLICT_CLASS));
        let color = |w: &gtk::Label| {
            let ctx = w.style_context();
            ctx.color(ctx.state())
        };
        let plain = first_label(panel.list.row_at_index(1).unwrap().upcast_ref()).unwrap();
        assert_ne!(color(&letter), color(&plain), "conflito na cor de erro");
        panel.list.select_row(Some(&row));
        let wait = std::time::Instant::now() + Duration::from_millis(200);
        pump_until("seleção", &|| std::time::Instant::now() > wait);
        let row_ctx = row.style_context();
        assert_eq!(color(&letter), row_ctx.color(row_ctx.state()), "selecionada: cor do texto selecionado");
    }

}
