//! Janelas "Branches", "Histórico" e "Remotos" do projeto Git, abertas
//! pelos botões do rodapé do painel. Só leitura: cada uma pede a sua lista
//! ao processo filho (ver `git_lists.rs`), com prazo próprio, e cancela a
//! leitura ao fechar. Tudo copiável: um botão por item, Ctrl+C na linha
//! selecionada e "Copiar tudo" no rodapé.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};

use crate::git_lists::{self, BranchItem, Branches, CommitItem, History, RemoteItem};
use crate::git_panel::{self, Failure};

/// Prazo para ler uma lista (passou disso, o filho é encerrado).
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// Margem do conteúdo (a mesma do painel de informações do arquivo).
const CONTENT_MARGIN: i32 = 18;

/// Qual das janelas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Branches,
    History,
    Remotes,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Branches, Kind::History, Kind::Remotes];

    fn part(self) -> &'static str {
        match self {
            Kind::Branches => git_lists::PART_BRANCHES,
            Kind::History => git_lists::PART_HISTORY,
            Kind::Remotes => git_lists::PART_REMOTES,
        }
    }

    /// Texto do botão no rodapé do painel.
    pub fn button_label(self) -> &'static str {
        match self {
            Kind::Branches => tr!("Branches"),
            Kind::History => tr!("Histórico"),
            Kind::Remotes => tr!("Remotos"),
        }
    }

    pub fn button_tooltip(self) -> &'static str {
        match self {
            Kind::Branches => tr!("Ver os branches do projeto"),
            Kind::History => tr!("Ver o histórico de commits"),
            Kind::Remotes => tr!("Ver os remotos configurados"),
        }
    }

    fn title(self, project: &str) -> String {
        match self {
            Kind::Branches => tr!("Branches — {}", project),
            Kind::History => tr!("Histórico — {}", project),
            Kind::Remotes => tr!("Remotos — {}", project),
        }
    }

    fn default_size(self) -> (i32, i32) {
        match self {
            Kind::Branches => (640, 560),
            Kind::History => (820, 640),
            Kind::Remotes => (640, 420),
        }
    }
}

/// O que veio do filho, já conferido.
#[derive(Clone, Debug)]
pub(crate) enum Loaded {
    Branches(Branches),
    History(History),
    Remotes(Vec<RemoteItem>),
}

fn decode(kind: Kind, data: &[u8]) -> Option<Loaded> {
    match kind {
        Kind::Branches => git_lists::decode_branches(data).map(Loaded::Branches),
        Kind::History => git_lists::decode_history(data).map(Loaded::History),
        Kind::Remotes => git_lists::decode_remotes(data).map(Loaded::Remotes),
    }
}

/// Uma janela de lista.
pub struct ListWindow {
    pub window: gtk::Window,
    pub kind: Kind,
    pub root: PathBuf,
    stack: gtk::Stack,
    message: gtk::Label,
    list: gtk::ListBox,
    /// Título antes de cada linha que começa uma seção (`None`: nenhum).
    headers: Rc<RefCell<Vec<Option<String>>>>,
    note: gtk::Label,
    summary: gtk::Label,
    spinner: gtk::Spinner,
    refresh: gtk::Button,
    copy_all: gtk::Button,
    /// O que Ctrl+C copia de cada linha, e o "Copiar tudo".
    row_texts: RefCell<Vec<String>>,
    all_text: Rc<RefCell<String>>,
    cancel: RefCell<Option<gio::Cancellable>>,
    gen: Cell<u64>,
    me: Weak<Self>,
}

/// Abre a janela de `kind` para o projeto em `root` e começa a ler.
pub fn open(parent: Option<&gtk::Window>, kind: Kind, root: &Path, project: &str) -> Rc<ListWindow> {
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(&kind.title(project));
    if let Some(parent) = parent {
        window.set_transient_for(Some(parent));
        window.set_destroy_with_parent(true);
    }
    let (w, h) = kind.default_size();
    window.set_default_size(w, h);

    let loading_text = gtk::Label::new(Some(tr!("Lendo o repositório…")));
    loading_text.style_context().add_class("dim-label");
    let loading_spinner = gtk::Spinner::new();
    loading_spinner.start();
    let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
    loading.set_valign(gtk::Align::Center);
    loading.pack_start(&loading_spinner, false, false, 0);
    loading.pack_start(&loading_text, false, false, 0);

    let message = gtk::Label::new(None);
    message.set_line_wrap(true);
    message.set_justify(gtk::Justification::Center);
    message.set_max_width_chars(50);
    message.set_valign(gtk::Align::Center);
    message.style_context().add_class("dim-label");

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.style_context().add_class(git_panel::LIST_CLASS);
    let note = gtk::Label::new(None);
    note.set_xalign(0.0);
    note.set_line_wrap(true);
    note.style_context().add_class("dim-label");
    note.set_no_show_all(true);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.set_margin_start(CONTENT_MARGIN);
    body.set_margin_end(CONTENT_MARGIN);
    body.set_margin_top(CONTENT_MARGIN);
    body.set_margin_bottom(CONTENT_MARGIN);
    body.pack_start(&list, false, false, 0);
    body.pack_start(&note, false, false, 0);
    let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.add(&body);

    let stack = gtk::Stack::new();
    stack.add_named(&loading, "loading");
    stack.add_named(&message, "message");
    stack.add_named(&scroller, "content");

    let all_text = Rc::new(RefCell::new(String::new()));
    let t = all_text.clone();
    let copy_all = git_panel::copy_button(tr!("Copiar tudo"), move || {
        let text = t.borrow().clone();
        (!text.is_empty()).then_some(text)
    });
    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    summary.set_ellipsize(pango::EllipsizeMode::End);
    summary.style_context().add_class("dim-label");
    let spinner = gtk::Spinner::new();
    spinner.set_no_show_all(true);
    let refresh = gtk::Button::from_icon_name(Some("view-refresh-symbolic"), gtk::IconSize::Button);
    refresh.set_relief(gtk::ReliefStyle::None);
    refresh.set_tooltip_text(Some(tr!("Ler o repositório de novo")));
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_margin_start(CONTENT_MARGIN);
    footer.set_margin_end(8);
    footer.set_margin_top(4);
    footer.set_margin_bottom(4);
    footer.pack_start(&summary, true, true, 0);
    footer.pack_end(&refresh, false, false, 0);
    footer.pack_end(&copy_all, false, false, 0);
    footer.pack_end(&spinner, false, false, 0);

    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.pack_start(&stack, true, true, 0);
    column.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
    column.pack_start(&footer, false, false, 0);
    window.add(&column);
    window.show_all();
    copy_all.hide();
    stack.set_visible_child_name("loading");

    let this = Rc::new_cyclic(|me| ListWindow {
        window: window.clone(),
        kind,
        root: root.to_path_buf(),
        stack,
        message,
        list,
        headers: Rc::new(RefCell::new(Vec::new())),
        note,
        summary,
        spinner,
        refresh,
        copy_all,
        row_texts: RefCell::new(Vec::new()),
        all_text,
        cancel: RefCell::new(None),
        gen: Cell::new(0),
        me: me.clone(),
    });

    // Títulos de seção (Locais, Remotos) antes da linha que começa cada uma.
    let headers = this.headers.clone();
    this.list.set_header_func(Some(Box::new(move |row, _| {
        let Ok(i) = usize::try_from(row.index()) else { return };
        let title = headers.borrow().get(i).cloned().flatten();
        match title {
            Some(title) => {
                let label = git_panel::section_heading(&title);
                label.set_margin_top(if i == 0 { 4 } else { 18 });
                label.set_margin_bottom(4);
                label.set_margin_start(git_panel::ROW_PADDING);
                label.show();
                row.set_header(Some(&label));
            }
            None => row.set_header(None::<&gtk::Widget>),
        }
    })));

    let weak = this.me.clone();
    this.refresh.connect_clicked(move |_| {
        if let Some(w) = weak.upgrade() {
            w.load();
        }
    });
    let weak = this.me.clone();
    window.connect_key_press_event(move |_, event| {
        let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
        match weak.upgrade() {
            Some(w) => w.on_key(event.keyval(), ctrl),
            None => glib::Propagation::Proceed,
        }
    });
    // Fechou: para a leitura (o filho é encerrado). A janela guarda a si
    // mesma até aqui.
    let keep = RefCell::new(Some(this.clone()));
    window.connect_destroy(move |_| {
        if let Some(w) = keep.borrow_mut().take() {
            w.gen.set(w.gen.get() + 1);
            if let Some(c) = w.cancel.borrow_mut().take() {
                c.cancel();
            }
            w.clear();
        }
    });
    this.load();
    this
}

impl ListWindow {
    /// Esc fecha; F5 (ou Ctrl+R) lê de novo; Ctrl+C copia a linha selecionada.
    fn on_key(&self, key: gdk::keys::Key, ctrl: bool) -> glib::Propagation {
        use gdk::keys::constants as k;
        if key == k::Escape {
            self.window.close();
            return glib::Propagation::Stop;
        }
        if key == k::F5 || (ctrl && (key == k::r || key == k::R)) {
            self.load();
            return glib::Propagation::Stop;
        }
        if ctrl && (key == k::c || key == k::C) {
            if let Some(text) = self.selected_text() {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    }

    /// O texto da linha selecionada (para Ctrl+C).
    fn selected_text(&self) -> Option<String> {
        let row = self.list.selected_row()?;
        self.row_texts.borrow().get(usize::try_from(row.index()).ok()?).cloned()
    }

    /// Esvazia a lista. Os títulos somem antes das linhas: com eles ainda
    /// lá, cada linha removida recriava o título da seguinte (ver o painel).
    fn clear(&self) {
        self.headers.borrow_mut().clear();
        for child in self.list.children() {
            self.list.remove(&child);
        }
        self.row_texts.borrow_mut().clear();
        self.all_text.borrow_mut().clear();
        self.note.hide();
    }

    /// Lê (de novo). O que está na tela fica até a resposta.
    pub fn load(&self) {
        if let Some(c) = self.cancel.borrow_mut().take() {
            c.cancel();
        }
        let gen = self.gen.get() + 1;
        self.gen.set(gen);
        let cancel = gio::Cancellable::new();
        *self.cancel.borrow_mut() = Some(cancel.clone());
        self.spinner.show();
        self.spinner.start();
        self.refresh.set_sensitive(false);
        let (weak, kind, root) = (self.me.clone(), self.kind, self.root.clone());
        glib::MainContext::default().spawn_local(async move {
            let result = git_panel::run_child(kind.part(), &root, None, LIST_TIMEOUT, git_lists::MAX_LIST_OUTPUT, &cancel)
                .await
                .and_then(|out| decode(kind, &out).ok_or(Failure::Invalid));
            let Some(this) = weak.upgrade() else { return };
            if this.gen.get() != gen {
                return;
            }
            *this.cancel.borrow_mut() = None;
            this.spinner.stop();
            this.spinner.hide();
            this.refresh.set_sensitive(true);
            match result {
                Ok(loaded) => this.show(&loaded),
                Err(Failure::Cancelled) => {}
                Err(failure) => {
                    this.clear();
                    this.copy_all.hide();
                    this.summary.set_text("");
                    this.message.set_text(failure.message());
                    this.stack.set_visible_child_name("message");
                }
            }
        });
    }

    pub(crate) fn show(&self, loaded: &Loaded) {
        self.clear();
        let now = git_panel::now_secs();
        let mut rows: Vec<(Option<String>, gtk::ListBoxRow, String, String)> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let (summary, empty) = match loaded {
            Loaded::Branches(b) => {
                for (items, total, local) in [(&b.local, b.local_total, true), (&b.remote, b.remote_total, false)] {
                    let title = if local { tr!("Locais ({})", total) } else { tr!("Remotos ({})", total) };
                    for (i, item) in items.iter().enumerate() {
                        let header = (i == 0).then(|| title.clone());
                        rows.push((header, branch_row(item, local, now), item.name.clone(), branch_line(item, local)));
                    }
                    if (items.len() as u64) < total {
                        notes.push(trn!(
                            "Mostrando {} de {} branch.",
                            "Mostrando {} de {} branches.",
                            total,
                            items.len(),
                            total
                        ));
                    }
                }
                let summary = format!(
                    "{} · {}",
                    trn!("{} branch local", "{} branches locais", b.local_total),
                    trn!("{} branch remoto", "{} branches remotos", b.remote_total)
                );
                (summary, b.local.is_empty() && b.remote.is_empty())
            }
            Loaded::History(h) => {
                for c in &h.commits {
                    rows.push((None, commit_row(c, now), commit_line(c), commit_line(c)));
                }
                if h.more {
                    notes.push(tr!("Mostrando os {} commits mais recentes.", h.commits.len()));
                }
                if h.error {
                    notes.push(tr!("O histórico parou num commit que não pôde ser lido.").to_string());
                }
                let n = h.commits.len() as u64;
                (trn!("{} commit", "{} commits", n), h.commits.is_empty())
            }
            Loaded::Remotes(r) => {
                for item in r {
                    rows.push((None, remote_row(item), remote_line(item), remote_line(item)));
                }
                if !r.is_empty() {
                    notes.push(tr!("Senhas e tokens das URLs não são mostrados.").to_string());
                }
                (trn!("{} remoto", "{} remotos", r.len() as u64), r.is_empty())
            }
        };
        if empty {
            self.message.set_text(match self.kind {
                Kind::Branches => tr!("Nenhum branch ainda."),
                Kind::History => tr!("Nenhum commit ainda."),
                Kind::Remotes => tr!("Nenhum remoto configurado."),
            });
            self.stack.set_visible_child_name("message");
            self.summary.set_text(&summary);
            self.copy_all.hide();
            return;
        }
        // Os títulos antes das linhas: a função dos títulos lê estes dados.
        *self.headers.borrow_mut() = rows.iter().map(|r| r.0.clone()).collect();
        let mut all = String::new();
        let mut current_header: Option<&str> = None;
        for (header, row, text, line) in &rows {
            if let Some(h) = header {
                if current_header.is_some() {
                    all.push('\n');
                }
                all.push_str(h);
                all.push('\n');
                current_header = Some(h);
            }
            all.push_str(line);
            all.push('\n');
            self.list.add(row);
            self.row_texts.borrow_mut().push(text.clone());
        }
        self.list.invalidate_headers();
        self.list.show_all();
        *self.all_text.borrow_mut() = all;
        if !notes.is_empty() {
            self.note.set_text(&notes.join("\n"));
            self.note.show();
        }
        self.summary.set_text(&summary);
        self.copy_all.show();
        self.stack.set_visible_child_name("content");
    }
}

// ----------------------------------------------------------------------
// Linhas
// ----------------------------------------------------------------------

/// "há 3 dias", ou a data completa (no futuro); vazio sem data.
fn when_text(time: Option<i64>, now: i64) -> String {
    time.and_then(|t| git_panel::relative_age(t, now).or_else(|| git_panel::commit_date(t))).unwrap_or_default()
}

fn dim(text: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.style_context().add_class("dim-label");
    l
}

/// Texto que encolhe com "…" (sem alargar a janela).
fn ellipsized(label: &gtk::Label, mode: pango::EllipsizeMode) {
    label.set_ellipsize(mode);
    label.set_max_width_chars(1);
    label.set_hexpand(true);
}

fn mono(text: &str) -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_markup(&format!("<tt>{}</tt>", glib::markup_escape_text(text)));
    l.set_xalign(0.0);
    l
}

fn row_copy(tooltip: &str, text: String) -> gtk::Button {
    let b = git_panel::copy_button(tooltip, move || Some(text.clone()));
    b.style_context().add_class(git_panel::COPY_ROW_CLASS);
    b
}

/// Linha com o respiro das linhas do painel.
fn make_row(lines: &[gtk::Box]) -> gtk::ListBoxRow {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 2);
    vbox.set_margin_start(git_panel::ROW_PADDING);
    vbox.set_margin_end(git_panel::ROW_PADDING - 4);
    vbox.set_margin_top(6);
    vbox.set_margin_bottom(6);
    for line in lines {
        vbox.pack_start(line, false, false, 0);
    }
    let row = gtk::ListBoxRow::new();
    row.add(&vbox);
    row
}

fn hbox() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 8)
}

fn branch_row(item: &BranchItem, local: bool, now: i64) -> gtk::ListBoxRow {
    let line1 = hbox();
    let name = gtk::Label::new(None);
    let escaped = glib::markup_escape_text(&item.name);
    name.set_markup(&if item.current { format!("<b>{escaped}</b>") } else { escaped.to_string() });
    name.set_xalign(0.0);
    name.set_ellipsize(pango::EllipsizeMode::Middle);
    name.set_max_width_chars(60);
    line1.pack_start(&name, false, false, 0);
    line1.pack_start(&row_copy(tr!("Copiar nome do branch"), item.name.clone()), false, false, 0);
    if item.current {
        line1.pack_start(&dim(tr!("atual")), false, false, 0);
    }
    let when = dim(&when_text(item.time, now));
    when.set_xalign(1.0);
    when.set_hexpand(true);
    if let Some(date) = item.time.and_then(git_panel::commit_date) {
        when.set_tooltip_text(Some(&date));
    }
    // Preenche o espaço que sobra (senão fica no meio dele) e encosta à direita.
    line1.pack_end(&when, true, true, 0);
    let line2 = hbox();
    if let Some(short) = item.short_id() {
        let id = mono(short);
        id.style_context().add_class("dim-label");
        line2.pack_start(&id, false, false, 0);
    }
    let summary = dim(&item.summary);
    ellipsized(&summary, pango::EllipsizeMode::End);
    line2.pack_start(&summary, true, true, 0);
    let mut lines = vec![line1, line2];
    if local {
        if let Some(up) = &item.upstream {
            let line3 = hbox();
            let label = dim(&tr!("Branch de origem: {}", up));
            ellipsized(&label, pango::EllipsizeMode::Middle);
            line3.pack_start(&label, true, true, 0);
            lines.push(line3);
        }
    }
    let row = make_row(&lines);
    row.set_tooltip_text(Some(&branch_line(item, local)));
    row
}

/// Linha de texto de um branch (Copiar tudo): "* main  a1b2c3d  data  Resumo  → origin/main".
fn branch_line(item: &BranchItem, local: bool) -> String {
    let mut parts = vec![format!("{} {}", if item.current { "*" } else { " " }, item.name)];
    if let Some(short) = item.short_id() {
        parts.push(short.to_string());
    }
    if let Some(date) = item.time.and_then(git_panel::commit_date) {
        parts.push(date);
    }
    if !item.summary.is_empty() {
        parts.push(item.summary.clone());
    }
    if local {
        if let Some(up) = &item.upstream {
            parts.push(format!("→ {up}"));
        }
    }
    parts.join("  ")
}

fn commit_row(item: &CommitItem, now: i64) -> gtk::ListBoxRow {
    let line1 = hbox();
    line1.pack_start(&mono(item.short_id()), false, false, 0);
    line1.pack_start(&row_copy(tr!("Copiar hash"), item.short_id().to_string()), false, false, 0);
    let summary = gtk::Label::new(Some(&item.summary));
    summary.set_xalign(0.0);
    ellipsized(&summary, pango::EllipsizeMode::End);
    line1.pack_start(&summary, true, true, 0);
    if item.parents > 1 {
        line1.pack_start(&dim(tr!("merge")), false, false, 0);
    }
    let line2 = hbox();
    // Alinhado com o resumo, embaixo do hash.
    let meta: Vec<String> =
        [item.author.clone(), when_text(Some(item.time), now)].into_iter().filter(|t| !t.is_empty()).collect();
    let meta = dim(&meta.join(" · "));
    ellipsized(&meta, pango::EllipsizeMode::End);
    line2.pack_start(&meta, true, true, 0);
    let row = make_row(&[line1, line2]);
    let mut tip = if item.message.is_empty() { item.summary.clone() } else { item.message.clone() };
    let footer: Vec<String> = [Some(item.author.clone()).filter(|a| !a.is_empty()), git_panel::commit_date(item.time), Some(item.id.clone())]
        .into_iter()
        .flatten()
        .collect();
    if !tip.is_empty() {
        tip.push_str("\n\n");
    }
    tip.push_str(&footer.join("\n"));
    row.set_tooltip_text(Some(&tip));
    row
}

/// Linha de texto de um commit (Ctrl+C e Copiar tudo): "a1b2c3d  data  Autor  Resumo".
fn commit_line(item: &CommitItem) -> String {
    let mut parts = vec![item.short_id().to_string()];
    if let Some(date) = git_panel::commit_date(item.time) {
        parts.push(date);
    }
    if !item.author.is_empty() {
        parts.push(item.author.clone());
    }
    parts.push(item.summary.clone());
    parts.join("  ")
}

fn remote_row(item: &RemoteItem) -> gtk::ListBoxRow {
    let line1 = hbox();
    let name = gtk::Label::new(None);
    name.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&item.name)));
    name.set_xalign(0.0);
    name.set_ellipsize(pango::EllipsizeMode::Middle);
    name.set_max_width_chars(60);
    line1.pack_start(&name, false, false, 0);
    line1.pack_start(&row_copy(tr!("Copiar nome do remoto"), item.name.clone()), false, false, 0);
    let mut lines = vec![line1];
    let url_line = |prefix: Option<&str>, url: &str| {
        let line = hbox();
        let text = match prefix {
            Some(p) => format!("{p} {url}"),
            None => url.to_string(),
        };
        let label = dim(&if url.is_empty() { tr!("(sem URL)").to_string() } else { text });
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label.set_max_width_chars(80);
        label.set_tooltip_text(Some(url));
        line.pack_start(&label, false, false, 0);
        if !url.is_empty() {
            line.pack_start(&row_copy(tr!("Copiar URL"), url.to_string()), false, false, 0);
        }
        line
    };
    match &item.push_url {
        Some(push) => {
            lines.push(url_line(Some(tr!("Busca:")), &item.fetch_url));
            lines.push(url_line(Some(tr!("Envio:")), push));
        }
        None => lines.push(url_line(None, &item.fetch_url)),
    }
    make_row(&lines)
}

/// Linha de texto de um remoto: "origin  https://…  (envio: …)".
fn remote_line(item: &RemoteItem) -> String {
    let mut out = format!("{}  {}", item.name, item.fetch_url);
    if let Some(push) = &item.push_url {
        out.push_str(&format!("  ({} {push})", tr!("Envio:")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_lists::{BranchItem, CommitItem, RemoteItem};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-gitw-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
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

    fn pause(ms: u64) {
        let until = std::time::Instant::now() + Duration::from_millis(ms);
        pump_until("um instante", &|| std::time::Instant::now() > until);
    }

    #[test]
    fn linhas_de_texto_copiadas() {
        let b = BranchItem {
            name: "main".into(),
            current: true,
            id: Some("a".repeat(40)),
            time: Some(0),
            summary: "Resumo".into(),
            upstream: Some("origin/main".into()),
        };
        let line = branch_line(&b, true);
        assert!(line.starts_with("* main  aaaaaaa  "), "{line}");
        assert!(line.ends_with("  Resumo  → origin/main"), "{line}");
        let sem = BranchItem { current: false, id: None, time: None, summary: String::new(), upstream: None, ..b };
        assert_eq!(branch_line(&sem, false), "  main");
        let c = CommitItem {
            id: "b".repeat(40),
            parents: 1,
            time: 0,
            author: "Ana".into(),
            summary: "Resumo".into(),
            message: "Resumo".into(),
        };
        let line = commit_line(&c);
        assert!(line.starts_with("bbbbbbb  ") && line.ends_with("  Ana  Resumo"), "{line}");
        let r = RemoteItem { name: "origin".into(), fetch_url: "https://h/x".into(), push_url: Some("ssh://git@h/x".into()) };
        assert_eq!(remote_line(&r), format!("origin  https://h/x  ({} ssh://git@h/x)", tr!("Envio:")));
    }

    /// As três janelas de verdade, pelo painel: abrem, leem pelo filho,
    /// copiam, não repetem, fecham com Esc e cancelam a leitura. Precisa de
    /// display e do programa compilado:
    /// cargo build && COLUNAS_EXE=target/debug/colunas cargo test janelas_de_listas -- --ignored
    /// (com COLUNAS_PRINTS=<pasta>, salva um print de cada janela)
    #[test]
    #[ignore]
    fn janelas_de_listas() {
        assert!(std::env::var_os("COLUNAS_EXE").is_some(), "falta COLUNAS_EXE (cargo build primeiro)");
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let base = temp("janelas");
        let root = base.join("meu-projeto");
        let repo = git2::Repository::init(&root).unwrap();
        let sig = git2::Signature::new("Ana", "ana@example.com", &git2::Time::new(1_700_000_000, 0)).unwrap();
        let mut parent: Option<git2::Oid> = None;
        for i in 0..3 {
            std::fs::write(root.join("a"), i.to_string()).unwrap();
            let mut index = repo.index().unwrap();
            index.add_path(Path::new("a")).unwrap();
            index.write().unwrap();
            let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
            let parents: Vec<git2::Commit> = parent.iter().map(|p| repo.find_commit(*p).unwrap()).collect();
            let refs: Vec<&git2::Commit> = parents.iter().collect();
            parent = Some(repo.commit(Some("HEAD"), &sig, &sig, &format!("Commit {i}\n\ncorpo {i}"), &tree, &refs).unwrap());
        }
        let head = repo.find_commit(parent.unwrap()).unwrap();
        repo.branch("feature/x", &head, false).unwrap();
        repo.reference("refs/remotes/origin/main", head.id(), true, "t").unwrap();
        let mut cfg = std::fs::read_to_string(root.join(".git/config")).unwrap();
        cfg.push_str("[remote \"origin\"]\n\turl = https://fulano:ghp_SEGREDO@github.com/a/b.git\n");
        std::fs::write(root.join(".git/config"), cfg).unwrap();

        let main = gtk::Window::new(gtk::WindowType::Toplevel);
        let panel = crate::git_panel::GitPanel::new();
        main.add(&panel.widget);
        main.show_all();
        panel.widget.set_reveal_child(true);
        panel.set_repo(crate::git::find_repo(&root));
        panel.set_shown(true);
        let ours = |title: &str| {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Window>().ok())
                .filter(|w| w.is_visible() && w.title().map_or(false, |t| t == title))
                .collect::<Vec<_>>()
        };
        let prints = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from);

        for kind in Kind::ALL {
            panel.open_list(kind);
            let title = kind.title("meu-projeto");
            pump_until("janela", &|| ours(&title).len() == 1);
            let window = ours(&title).remove(0);
            assert_eq!(window.transient_for(), Some(main.clone()), "presa à janela principal");
            // Achar a ListWindow pelo texto de "Copiar tudo" (dados internos).
            let stack = window.child().unwrap().downcast::<gtk::Box>().unwrap().children()[0].clone().downcast::<gtk::Stack>().unwrap();
            pump_until("lido", &|| stack.visible_child_name().as_deref() == Some("content"));
            // Abrir de novo: a mesma janela, à frente.
            panel.open_list(kind);
            pause(100);
            assert_eq!(ours(&title).len(), 1, "não repete a janela");
            let clip = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
            clip.set_text("");
            // "Copiar tudo" é o botão de copiar do rodapé.
            let footer = window.child().unwrap().downcast::<gtk::Box>().unwrap().children()[2].clone().downcast::<gtk::Box>().unwrap();
            let copy_all = footer.children().into_iter().find(|w| w.tooltip_text().as_deref() == Some(tr!("Copiar tudo"))).unwrap();
            copy_all.downcast::<gtk::Button>().unwrap().clicked();
            pause(50);
            let copied = clip.wait_for_text().map(|t| t.to_string()).unwrap_or_default();
            match kind {
                Kind::Branches => {
                    assert!(copied.contains("feature/x") && copied.contains("origin/main"), "{copied}");
                    assert!(copied.contains(&tr!("Locais ({})", 2)), "{copied}");
                }
                Kind::History => {
                    assert_eq!(copied.lines().count(), 3, "{copied}");
                    assert!(copied.lines().next().unwrap().ends_with("Ana  Commit 2"), "{copied}");
                }
                Kind::Remotes => {
                    assert!(copied.contains("origin  https://github.com/a/b.git"), "{copied}");
                    assert!(!copied.contains("SEGREDO") && !copied.contains("fulano"), "{copied}");
                }
            }
            let lw = panel.list_window(kind).expect("guardada no painel");
            // Ctrl+C na linha selecionada.
            lw.list.select_row(lw.list.row_at_index(0).as_ref());
            clip.set_text("");
            assert_eq!(lw.on_key(gdk::keys::constants::c, true), glib::Propagation::Stop);
            pause(50);
            let first = clip.wait_for_text().map(|t| t.to_string()).unwrap_or_default();
            assert_eq!(Some(first), lw.row_texts.borrow().first().cloned());
            if let Some(dir) = &prints {
                pause(300);
                let child = window.child().unwrap();
                let (ww, wh) = (child.allocated_width(), child.allocated_height());
                let surface = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, ww, wh).unwrap();
                let cr = gtk::cairo::Context::new(&surface).unwrap();
                child.draw(&cr);
                drop(cr);
                if let Some(pix) = gdk::pixbuf_get_from_surface(&surface, 0, 0, ww, wh) {
                    let name = match kind {
                        Kind::Branches => "janela-git-branches.png",
                        Kind::History => "janela-git-historico.png",
                        Kind::Remotes => "janela-git-remotos.png",
                    };
                    pix.savev(dir.join(name), "png", &[]).unwrap();
                }
            }
            // Esc fecha.
            assert_eq!(lw.on_key(gdk::keys::constants::Escape, false), glib::Propagation::Stop);
            drop(lw);
            pump_until("fechada", &|| ours(&title).is_empty());
        }

        // Repositório danificado: mensagem curta na janela, sem travar.
        std::fs::write(root.join(".git/HEAD"), "lixo").unwrap();
        std::fs::remove_dir_all(root.join(".git/objects")).unwrap();
        let w = open(Some(&main), Kind::History, &root, "meu-projeto");
        pump_until("mensagem", &|| w.stack.visible_child_name().as_deref() == Some("message"));
        assert!(!w.message.text().is_empty());
        // Fechar no meio de uma leitura cancela (nada chega depois).
        w.load();
        let gen = w.gen.get();
        // SAFETY: fecha a janela de teste.
        unsafe { w.window.destroy() };
        assert!(w.gen.get() > gen && w.cancel.borrow().is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
