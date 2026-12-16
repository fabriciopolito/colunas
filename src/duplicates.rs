//! Achar arquivos duplicados (conteúdo idêntico, byte a byte) numa ou mais
//! pastas e escolher quais cópias mandar para a Lixeira.
//!
//! Como procura (numa thread, com Cancelar):
//! 1. **Tamanho:** só arquivos de mesmo tamanho podem ser iguais.
//! 2. **Começo e fim** (4 KB de cada ponta): descarta quase todos os
//!    falsos candidatos lendo quase nada.
//! 3. **Conteúdo inteiro** (SHA-256), só para os que sobraram.
//!
//! Links físicos (dois nomes para o mesmo arquivo no disco) não contam:
//! apagar um não libera espaço. Fotos "parecidas" (redimensionadas, salvas
//! de novo) não são achadas: só cópias idênticas.
//!
//! Segurança:
//! - nada vem marcado: o usuário marca à mão ou escolhe uma regra e clica
//!   em **Aplicar**;
//! - é impossível marcar todas as cópias de um grupo (uma sempre fica);
//! - os marcados vão para a **Lixeira** (pela fila de operações, com
//!   Desfazer e histórico), depois de confirmar.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::quicklook::QuickLook;
use crate::util;

/// Quanto de cada ponta é lido na segunda etapa.
const EDGE: u64 = 4096;

// ----------------------------------------------------------------------
// Procurar (sem interface, testável)
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Dup {
    pub path: PathBuf,
    pub mtime: i64,
}

#[derive(Clone, Debug)]
pub struct Group {
    /// Tamanho de cada cópia.
    pub size: u64,
    /// Do mais antigo para o mais novo.
    pub files: Vec<Dup>,
}

impl Group {
    /// Espaço liberado se ficar só uma cópia.
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

pub struct Options {
    pub roots: Vec<PathBuf>,
    pub include_hidden: bool,
    /// Arquivos menores que isto ficam de fora (nunca os vazios).
    pub min_size: u64,
}

pub struct Found {
    pub groups: Vec<Group>,
    /// Links físicos ignorados.
    pub hard_links: usize,
}

struct Candidate {
    path: PathBuf,
    size: u64,
    mtime: i64,
}

/// Soma SHA-256 de partes de um arquivo.
fn digest(path: &Path, whole: bool, size: u64, cancel: &AtomicBool) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut sum = glib::Checksum::new(glib::ChecksumType::Sha256)?;
    if whole {
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            sum.update(&buf[..n]);
        }
    } else {
        // Começo e fim. Até 8 KB, isso já é o arquivo inteiro.
        let mut buf = vec![0u8; EDGE.min(size) as usize];
        file.read_exact(&mut buf).ok()?;
        sum.update(&buf);
        if size > EDGE {
            let tail = EDGE.min(size - EDGE);
            file.seek(SeekFrom::Start(size - tail)).ok()?;
            let mut buf = vec![0u8; tail as usize];
            file.read_exact(&mut buf).ok()?;
            sum.update(&buf);
        }
    }
    sum.string().map(|s| s.to_string())
}

/// Procura duplicados. `report(texto, fração)` dá notícias do andamento.
pub fn find(opts: &Options, cancel: &AtomicBool, report: &dyn Fn(String, Option<f64>)) -> Result<Found, String> {
    use std::os::unix::fs::MetadataExt;
    let cancelled = || Err(tr!("Busca cancelada.").to_string());

    // 1. Listar, juntando por tamanho e deixando de fora os links físicos
    //    (e o mesmo arquivo visto duas vezes, se uma pasta estiver dentro
    //    da outra).
    let mut by_inode: HashMap<(u64, u64), PathBuf> = HashMap::new();
    let mut by_size: HashMap<u64, Vec<Candidate>> = HashMap::new();
    let mut hard_links = 0;
    let mut listed = 0usize;
    let mut stack: Vec<PathBuf> = opts.roots.clone();
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return cancelled();
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !opts.include_hidden && (name.starts_with('.') || name.ends_with('~')) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else { continue };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if !meta.is_file() || meta.len() == 0 || meta.len() < opts.min_size {
                continue;
            }
            match by_inode.get(&(meta.dev(), meta.ino())) {
                Some(seen) if *seen == path => continue,
                Some(_) => {
                    hard_links += 1;
                    continue;
                }
                None => {
                    by_inode.insert((meta.dev(), meta.ino()), path.clone());
                }
            }
            listed += 1;
            if listed.is_multiple_of(2000) {
                report(tr!("Listando arquivos… {}", listed), None);
            }
            by_size.entry(meta.len()).or_default().push(Candidate { path, size: meta.len(), mtime: meta.mtime() });
        }
    }
    let candidates: Vec<Vec<Candidate>> = by_size.into_values().filter(|v| v.len() > 1).collect();

    // 2 e 3. Começo e fim; depois o conteúdo inteiro de quem sobrou.
    let mut groups = Vec::new();
    let total: usize = candidates.iter().map(Vec::len).sum();
    let mut done = 0usize;
    for same_size in candidates {
        let size = same_size[0].size;
        let mut by_edges: HashMap<String, Vec<Candidate>> = HashMap::new();
        for c in same_size {
            if cancel.load(Ordering::Relaxed) {
                return cancelled();
            }
            done += 1;
            if done.is_multiple_of(50) {
                report(tr!("Comparando o começo e o fim… {} de {}", done, total), Some(done as f64 / total as f64 * 0.5));
            }
            if let Some(key) = digest(&c.path, false, size, cancel) {
                by_edges.entry(key).or_default().push(c);
            }
        }
        for same_edges in by_edges.into_values().filter(|v| v.len() > 1) {
            let mut by_content: HashMap<String, Vec<Candidate>> = HashMap::new();
            if size <= 2 * EDGE {
                // O começo e o fim já eram o arquivo inteiro.
                by_content.insert(String::new(), same_edges);
            } else {
                for c in same_edges {
                    report(
                        tr!("Comparando o conteúdo… {}", util::file_name(&gio::File::for_path(&c.path))),
                        Some(0.5 + done as f64 / total as f64 * 0.5),
                    );
                    match digest(&c.path, true, size, cancel) {
                        Some(key) => by_content.entry(key).or_default().push(c),
                        None if cancel.load(Ordering::Relaxed) => return cancelled(),
                        None => {} // não deu para ler: fica de fora
                    }
                }
            }
            for same in by_content.into_values().filter(|v| v.len() > 1) {
                let mut files: Vec<Dup> = same.into_iter().map(|c| Dup { path: c.path, mtime: c.mtime }).collect();
                files.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));
                groups.push(Group { size, files });
            }
        }
    }
    // Os que liberam mais espaço primeiro.
    groups.sort_by(|a, b| b.wasted().cmp(&a.wasted()).then_with(|| a.files[0].path.cmp(&b.files[0].path)));
    Ok(Found { groups, hard_links })
}

// ----------------------------------------------------------------------
// Regras de marcação (só quando o usuário clica em Aplicar)
// ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// Qual cópia de cada grupo manter.
pub enum Rule {
    Oldest,
    Newest,
    /// Manter as cópias que estão numa pasta escolhida.
    InFolder,
}

/// Quais cópias do grupo marcar para a Lixeira. `None`: a regra não se
/// aplica a este grupo (fica como está). Nunca marca todas.
pub fn marks_for(rule: Rule, files: &[Dup], folder: Option<&Path>) -> Option<Vec<bool>> {
    if files.len() < 2 {
        return None;
    }
    let keep_one = |keep: usize| Some((0..files.len()).map(|i| i != keep).collect());
    match rule {
        // Os arquivos vêm do mais antigo para o mais novo.
        Rule::Oldest => keep_one(0),
        Rule::Newest => keep_one(files.len() - 1),
        Rule::InFolder => {
            let folder = folder?;
            let inside: Vec<bool> = files.iter().map(|f| f.path.starts_with(folder)).collect();
            let n = inside.iter().filter(|&&x| x).count();
            // Nenhuma ou todas dentro da pasta: a regra não decide nada aqui.
            if n == 0 || n == files.len() {
                return None;
            }
            Some(inside.into_iter().map(|x| !x).collect())
        }
    }
}

// ----------------------------------------------------------------------
// Janela
// ----------------------------------------------------------------------

/// Como mostrar um arquivo na pasta (dado pela janela principal).
pub type RevealFn = Rc<dyn Fn(&gio::File)>;

const COL_CHECK: u32 = 0;
const COL_IS_FILE: u32 = 1;
const COL_ICON: u32 = 2;
const COL_TEXT: u32 = 3;
const COL_DATE: u32 = 4;
const COL_PATH: u32 = 5;
const COL_SIZE: u32 = 6;

enum Msg {
    Status(String, Option<f64>),
    Done(Result<Found, String>),
}

struct DupWindow {
    window: gtk::Window,
    /// Pastas da procura (dá para tirar e pôr na faixa "Procurar em").
    roots: std::cell::RefCell<Vec<PathBuf>>,
    scope: gtk::Box,
    reveal: RevealFn,
    quicklook: Option<Rc<QuickLook>>,
    stack: gtk::Stack,
    status: gtk::Label,
    bar: gtk::ProgressBar,
    empty: gtk::Label,
    empty_home: gtk::Button,
    store: gtk::TreeStore,
    tree: gtk::TreeView,
    hidden: gtk::CheckButton,
    min_amount: gtk::SpinButton,
    min_unit: gtk::ComboBoxText,
    rescan: gtk::Button,
    rule: gtk::ComboBoxText,
    apply: gtk::Button,
    summary: gtk::Label,
    marked: gtk::Label,
    notice: gtk::Label,
    trash: gtk::Button,
    cancel: std::cell::RefCell<Arc<AtomicBool>>,
    /// Pasta escolhida para a regra "manter os que estão na pasta…".
    keep_folder: std::cell::RefCell<Option<PathBuf>>,
}

/// Abre a janela e começa a procurar em `roots` (pastas deste computador).
pub fn show(parent: Option<&gtk::Window>, roots: Vec<gio::File>, reveal: RevealFn) {
    let paths: Vec<PathBuf> = roots.iter().filter_map(|f| f.path()).collect();
    if paths.is_empty() || paths.len() != roots.len() {
        util::show_error(parent, tr!("Não foi possível procurar"), tr!("Só é possível procurar duplicados em pastas deste computador."));
        return;
    }
    DupWindow::open(parent, paths, reveal);
}

impl DupWindow {
    fn open(parent: Option<&gtk::Window>, roots: Vec<PathBuf>, reveal: RevealFn) {
        // Janela do aplicativo: assim a pré-visualização rápida (Espaço) funciona aqui.
        let app_window = parent.and_then(|p| p.application()).map(|app| gtk::ApplicationWindow::new(&app));
        let quicklook = app_window.as_ref().map(QuickLook::new);
        let window: gtk::Window = match app_window {
            Some(w) => w.upcast(),
            None => gtk::Window::new(gtk::WindowType::Toplevel),
        };
        window.set_transient_for(parent);
        window.set_default_size(900, 620);
        window.set_icon_name(Some("system-file-manager"));

        // Opções da procura.
        let hidden = gtk::CheckButton::with_label(tr!("Incluir arquivos ocultos"));
        let min_amount = gtk::SpinButton::with_range(0.0, 1_000_000.0, 1.0);
        min_amount.set_value(1.0);
        min_amount.set_width_chars(5);
        let min_unit = gtk::ComboBoxText::new();
        min_unit.append(Some("1000"), tr!("KB"));
        min_unit.append(Some("1000000"), tr!("MB"));
        min_unit.set_active(Some(0));
        let rescan = gtk::Button::with_label(tr!("Procurar de novo"));
        let options = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        options.pack_start(&hidden, false, false, 0);
        let ignore = gtk::Label::new(Some(tr!("Ignorar menores que")));
        ignore.set_margin_start(12);
        options.pack_start(&ignore, false, false, 0);
        options.pack_start(&min_amount, false, false, 0);
        options.pack_start(&min_unit, false, false, 0);
        options.pack_end(&rescan, false, false, 0);

        // Marcar por regra: nada vem marcado; só age ao clicar em Aplicar.
        let rule = gtk::ComboBoxText::new();
        rule.append(Some("nenhuma"), tr!("Escolha uma regra…"));
        rule.append(Some("antigo"), tr!("Manter o mais antigo de cada grupo"));
        rule.append(Some("novo"), tr!("Manter o mais novo de cada grupo"));
        rule.append(Some("pasta"), tr!("Manter os que estão numa pasta…"));
        rule.set_active_id(Some("nenhuma"));
        let apply = gtk::Button::with_label(tr!("Aplicar"));
        apply.set_sensitive(false);
        apply.set_tooltip_text(Some(tr!("Marca as outras cópias de cada grupo para ir para a Lixeira (nada é apagado ainda)")));
        let unmark = gtk::Button::with_label(tr!("Desmarcar tudo"));
        let rules = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        rules.pack_start(&gtk::Label::new(Some(tr!("Marcar:"))), false, false, 0);
        rules.pack_start(&rule, false, false, 0);
        rules.pack_start(&apply, false, false, 0);
        rules.pack_start(&unmark, false, false, 0);

        // "Procurar em: [Fotos ×] [Backup ×] [+ Adicionar pasta…]"
        let scope = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let scope_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let scope_label = gtk::Label::new(None);
        scope_label.set_markup(tr!("<b>Procurar em:</b>"));
        scope_row.pack_start(&scope_label, false, false, 0);
        scope_row.pack_start(&scope, false, false, 0);
        scope_row.set_tooltip_text(Some(tr!(
            "Só os arquivos dentro destas pastas (e das subpastas) são comparados entre si.\n\
             Para achar a cópia de uma pasta que está em outro lugar, adicione esse lugar também."
        )));

        let top = gtk::Box::new(gtk::Orientation::Vertical, 8);
        top.set_margin_start(10);
        top.set_margin_end(10);
        top.set_margin_top(8);
        top.set_margin_bottom(8);
        top.pack_start(&scope_row, false, false, 0);
        top.pack_start(&options, false, false, 0);
        top.pack_start(&rules, false, false, 0);

        // Lista: grupos e, dentro, as cópias.
        let store = gtk::TreeStore::new(&[
            bool::static_type(),
            bool::static_type(),
            gio::Icon::static_type(),
            String::static_type(),
            String::static_type(),
            String::static_type(),
            u64::static_type(),
        ]);
        let tree = gtk::TreeView::with_model(&store);
        tree.set_headers_visible(true);
        let toggle = gtk::CellRendererToggle::new();
        let check_col = gtk::TreeViewColumn::new();
        check_col.set_title(tr!("Lixeira"));
        TreeViewColumnExt::pack_start(&check_col, &toggle, false);
        TreeViewColumnExt::add_attribute(&check_col, &toggle, "active", COL_CHECK as i32);
        TreeViewColumnExt::add_attribute(&check_col, &toggle, "visible", COL_IS_FILE as i32);
        tree.append_column(&check_col);
        let name_col = gtk::TreeViewColumn::new();
        name_col.set_title(tr!("Arquivo"));
        name_col.set_expand(true);
        let icon = gtk::CellRendererPixbuf::new();
        TreeViewColumnExt::pack_start(&name_col, &icon, false);
        TreeViewColumnExt::add_attribute(&name_col, &icon, "gicon", COL_ICON as i32);
        let text = gtk::CellRendererText::new();
        text.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        TreeViewColumnExt::pack_start(&name_col, &text, true);
        TreeViewColumnExt::add_attribute(&name_col, &text, "markup", COL_TEXT as i32);
        tree.append_column(&name_col);
        let date = gtk::CellRendererText::new();
        let date_col = gtk::TreeViewColumn::with_attributes(tr!("Modificado"), &date, &[("text", COL_DATE as i32)]);
        tree.append_column(&date_col);
        tree.set_tooltip_column(COL_PATH as i32);
        let scrolled = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scrolled.add(&tree);

        // Procurando…
        let spinner = gtk::Spinner::new();
        spinner.start();
        let status = gtk::Label::new(Some(tr!("Listando arquivos…")));
        status.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let bar = gtk::ProgressBar::new();
        bar.set_size_request(320, -1);
        let stop = gtk::Button::with_label(tr!("Cancelar"));
        stop.set_halign(gtk::Align::Center);
        let busy = gtk::Box::new(gtk::Orientation::Vertical, 10);
        busy.set_valign(gtk::Align::Center);
        busy.set_halign(gtk::Align::Center);
        busy.pack_start(&spinner, false, false, 0);
        busy.pack_start(&status, false, false, 0);
        busy.pack_start(&bar, false, false, 0);
        busy.pack_start(&stop, false, false, 0);

        // Nada achado: explica por quê e oferece aumentar a procura.
        let empty = gtk::Label::new(None);
        empty.set_justify(gtk::Justification::Center);
        empty.set_line_wrap(true);
        empty.set_max_width_chars(60);
        let empty_add = gtk::Button::with_label(tr!("Adicionar outra pasta…"));
        let empty_home = gtk::Button::with_label(tr!("Procurar na pasta pessoal inteira"));
        empty_home.set_tooltip_text(Some(tr!("Pode demorar alguns minutos se a pasta pessoal for grande")));
        let empty_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        empty_buttons.set_halign(gtk::Align::Center);
        empty_buttons.pack_start(&empty_add, false, false, 0);
        empty_buttons.pack_start(&empty_home, false, false, 0);
        let empty_page = gtk::Box::new(gtk::Orientation::Vertical, 16);
        empty_page.set_valign(gtk::Align::Center);
        empty_page.set_margin_start(24);
        empty_page.set_margin_end(24);
        empty_page.pack_start(&empty, false, false, 0);
        empty_page.pack_start(&empty_buttons, false, false, 0);

        let stack = gtk::Stack::new();
        stack.add_named(&busy, "procurando");
        stack.add_named(&scrolled, "resultados");
        stack.add_named(&empty_page, "vazio");

        // Rodapé.
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        let marked = gtk::Label::new(None);
        marked.set_xalign(0.0);
        marked.style_context().add_class("dim-label");
        let notice = gtk::Label::new(None);
        notice.set_xalign(0.0);
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        texts.pack_start(&summary, false, false, 0);
        texts.pack_start(&marked, false, false, 0);
        texts.pack_start(&notice, false, false, 0);
        let trash = gtk::Button::with_label(tr!("Mandar marcados para a Lixeira…"));
        trash.style_context().add_class("destructive-action");
        trash.set_sensitive(false);
        trash.set_valign(gtk::Align::Center);
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        footer.set_margin_start(10);
        footer.set_margin_end(10);
        footer.set_margin_top(8);
        footer.set_margin_bottom(8);
        footer.pack_start(&texts, true, true, 0);
        footer.pack_end(&trash, false, false, 0);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vbox.pack_start(&top, false, false, 0);
        vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        vbox.pack_start(&stack, true, true, 0);
        vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        vbox.pack_start(&footer, false, false, 0);
        window.add(&vbox);

        let this = Rc::new(DupWindow {
            window: window.clone(),
            roots: std::cell::RefCell::new(roots),
            scope,
            reveal,
            quicklook,
            stack,
            status,
            bar,
            empty,
            empty_home: empty_home.clone(),
            store,
            tree: tree.clone(),
            hidden,
            min_amount,
            min_unit,
            rescan: rescan.clone(),
            rule: rule.clone(),
            apply: apply.clone(),
            summary,
            marked,
            notice,
            trash: trash.clone(),
            cancel: std::cell::RefCell::new(Arc::new(AtomicBool::new(false))),
            keep_folder: std::cell::RefCell::new(None),
        });

        let t = this.clone();
        rescan.connect_clicked(move |_| t.scan());
        let t = this.clone();
        empty_add.connect_clicked(move |_| t.add_folders());
        let t = this.clone();
        empty_home.connect_clicked(move |_| {
            *t.roots.borrow_mut() = vec![glib::home_dir()];
            t.roots_changed();
        });
        let t = this.clone();
        stop.connect_clicked(move |_| t.cancel.borrow().store(true, Ordering::Relaxed));
        let t = this.clone();
        rule.connect_changed(move |_| t.update_rule_button());
        let t = this.clone();
        apply.connect_clicked(move |_| t.apply_rule());
        let t = this.clone();
        unmark.connect_clicked(move |_| t.unmark_all());
        let t = this.clone();
        toggle.connect_toggled(move |_, path| t.toggle(&path));
        let t = this.clone();
        trash.connect_clicked(move |_| t.confirm_trash());
        let t = this.clone();
        tree.connect_row_activated(move |_, path, _| {
            if let Some(file) = t.file_at(path) {
                (t.reveal)(&file);
            }
        });
        let t = this.clone();
        tree.connect_cursor_changed(move |_| {
            if t.quicklook.as_ref().is_some_and(|q| q.is_open()) {
                t.preview_cursor();
            }
        });
        let t = this.clone();
        tree.connect_key_press_event(move |_, event| {
            use gtk::gdk::keys::constants as key;
            if event.keyval() == key::space {
                t.toggle_preview();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        let t = this.clone();
        window.connect_key_press_event(move |w, event| {
            if event.keyval() == gtk::gdk::keys::constants::Escape {
                match t.quicklook.as_ref().filter(|q| q.is_open()) {
                    Some(q) => q.close(),
                    None => w.close(),
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        // Fechar a janela interrompe a procura.
        let t = this.clone();
        window.connect_destroy(move |_| t.cancel.borrow().store(true, Ordering::Relaxed));

        window.show_all();
        this.roots_changed();
    }

    /// As pastas da procura mudaram: refaz a faixa, o título e a procura.
    fn roots_changed(self: &Rc<Self>) {
        for child in self.scope.children() {
            self.scope.remove(&child);
        }
        let roots = self.roots.borrow().clone();
        for root in &roots {
            let name = util::friendly_dir_name(&gio::File::for_path(root));
            let chip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            chip.style_context().add_class("linked");
            let name_button = gtk::Button::with_label(&name);
            name_button.set_tooltip_text(Some(&tr!("{}\nClique para mostrar na janela do Colunas", root.display())));
            let (t, r) = (self.clone(), root.clone());
            name_button.connect_clicked(move |_| (t.reveal)(&gio::File::for_path(&r)));
            chip.pack_start(&name_button, false, false, 0);
            if roots.len() > 1 {
                let remove = gtk::Button::from_icon_name(Some("window-close-symbolic"), gtk::IconSize::Menu);
                remove.set_tooltip_text(Some(tr!("Tirar esta pasta da procura")));
                let (t, r) = (self.clone(), root.clone());
                remove.connect_clicked(move |_| {
                    t.roots.borrow_mut().retain(|x| *x != r);
                    t.roots_changed();
                });
                chip.pack_start(&remove, false, false, 0);
            }
            self.scope.pack_start(&chip, false, false, 0);
        }
        let add = gtk::Button::with_label(tr!("+ Adicionar pasta…"));
        add.set_tooltip_text(Some(tr!("Procurar também em outra pasta (ex.: onde está a cópia)")));
        let t = self.clone();
        add.connect_clicked(move |_| t.add_folders());
        self.scope.pack_start(&add, false, false, 0);
        self.scope.show_all();

        let names: Vec<String> = roots.iter().map(|p| util::friendly_dir_name(&gio::File::for_path(p))).collect();
        self.window.set_title(&match names.as_slice() {
            [one] => tr!("Duplicados em “{}”", one),
            [a, b] => tr!("Duplicados em “{}” e “{}”", a, b),
            many => tr!("Duplicados em {} pastas", many.len()),
        });
        // Já procura na pasta pessoal inteira (ou em algo que a contém).
        let home = glib::home_dir();
        self.empty_home.set_visible(!roots.iter().any(|r| home.starts_with(r)));
        self.scan();
    }

    /// Escolhe uma ou mais pastas para somar à procura.
    fn add_folders(self: &Rc<Self>) {
        let chooser = gtk::FileChooserDialog::with_buttons(
            Some(tr!("Procurar duplicados também em…")),
            Some(&self.window),
            gtk::FileChooserAction::SelectFolder,
            &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Adicionar"), gtk::ResponseType::Accept)],
        );
        chooser.set_select_multiple(true);
        if let Some(parent) = self.roots.borrow().first().and_then(|r| r.parent()) {
            let _ = chooser.set_current_folder(parent);
        }
        let this = self.clone();
        chooser.connect_response(move |c, response| {
            let chosen = c.filenames();
            c.close();
            if response != gtk::ResponseType::Accept || chosen.is_empty() {
                return;
            }
            {
                let mut roots = this.roots.borrow_mut();
                for folder in chosen {
                    if !roots.contains(&folder) {
                        roots.push(folder);
                    }
                }
            }
            this.roots_changed();
        });
        chooser.show();
    }

    fn min_size(&self) -> u64 {
        let unit: f64 = self.min_unit.active_id().and_then(|s| s.parse().ok()).unwrap_or(1000.0);
        (self.min_amount.value() * unit).round() as u64
    }

    /// Procura (de novo), numa thread.
    fn scan(self: &Rc<Self>) {
        self.cancel.borrow().store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.cancel.borrow_mut() = cancel.clone();
        self.store.clear();
        self.stack.set_visible_child_name("procurando");
        self.status.set_text(tr!("Listando arquivos…"));
        self.bar.set_fraction(0.0);
        self.rescan.set_sensitive(false);
        self.trash.set_sensitive(false);
        self.summary.set_text("");
        self.marked.set_text("");
        self.notice.set_text("");

        let opts = Options { roots: self.roots.borrow().clone(), include_hidden: self.hidden.is_active(), min_size: self.min_size() };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let status_tx = tx.clone();
            let report = move |text: String, fraction: Option<f64>| {
                let _ = status_tx.send(Msg::Status(text, fraction));
            };
            let result = find(&opts, &cancel, &report);
            let _ = tx.send(Msg::Done(result));
        });

        let weak = Rc::downgrade(self);
        glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            let Some(this) = weak.upgrade() else { return glib::ControlFlow::Break };
            let mut last_status = None;
            loop {
                match rx.try_recv() {
                    Ok(Msg::Status(text, fraction)) => last_status = Some((text, fraction)),
                    Ok(Msg::Done(result)) => {
                        this.rescan.set_sensitive(true);
                        this.show_result(result);
                        return glib::ControlFlow::Break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return glib::ControlFlow::Break,
                }
            }
            if let Some((text, fraction)) = last_status {
                this.status.set_text(&text);
                match fraction {
                    Some(f) => this.bar.set_fraction(f),
                    None => this.bar.pulse(),
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn show_result(&self, result: Result<Found, String>) {
        let found = match result {
            Ok(found) => found,
            Err(message) => {
                self.empty.set_text(&message);
                self.stack.set_visible_child_name("vazio");
                return;
            }
        };
        if found.groups.is_empty() {
            let roots = self.roots.borrow();
            let place = match roots.as_slice() {
                [one] => tr!("dentro de “{}” e das subpastas", util::friendly_dir_name(&gio::File::for_path(one))),
                _ => tr!("dentro destas pastas e das subpastas").to_string(),
            };
            self.empty.set_markup(&tr!(
                "<b>Nenhum arquivo repetido {}.</b>\n\n\
                 A procura só compara os arquivos que estão nas pastas de “Procurar em”. \
                 Se a cópia está em outro lugar (ex.: você copiou esta pasta para Backup), \
                 adicione esse lugar também.",
                glib::markup_escape_text(&place)
            ));
            self.stack.set_visible_child_name("vazio");
        } else {
            self.fill(&found.groups);
            self.stack.set_visible_child_name("resultados");
        }
        if found.hard_links > 0 {
            self.notice.set_text(&trn!(
                "{} link físico ignorado (o mesmo arquivo com dois nomes não ocupa espaço a mais).",
                "{} links físicos ignorados (o mesmo arquivo com dois nomes não ocupa espaço a mais).",
                found.hard_links
            ));
        }
        self.update_totals();
    }

    fn fill(&self, groups: &[Group]) {
        let home = glib::home_dir();
        for g in groups {
            let first = &g.files[0].path;
            let name = first.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let header = tr!(
                "<b>{}</b>   <span alpha=\"65%\">{} cópias · {} cada · libera {}</span>",
                glib::markup_escape_text(&name),
                g.files.len(),
                util::format_size(g.size),
                util::format_size(g.wasted())
            );
            let ct = gio::content_type_guess(Some(name.as_str()), &[]).0;
            let icon = gio::content_type_get_icon(&ct);
            let parent = self.store.insert_with_values(
                None,
                None,
                &[(COL_CHECK, &false), (COL_IS_FILE, &false), (COL_ICON, &icon), (COL_TEXT, &header), (COL_DATE, &""), (COL_PATH, &""), (COL_SIZE, &g.size)],
            );
            for f in &g.files {
                // "~/Fotos/2024/praia.jpg"
                let shown = match f.path.strip_prefix(&home) {
                    Ok(rest) => format!("~/{}", rest.display()),
                    Err(_) => f.path.display().to_string(),
                };
                let date = glib::DateTime::from_unix_utc(f.mtime).map(|d| util::format_date(&d)).unwrap_or_default();
                self.store.insert_with_values(
                    Some(&parent),
                    None,
                    &[
                        (COL_CHECK, &false),
                        (COL_IS_FILE, &true),
                        (COL_ICON, &icon),
                        (COL_TEXT, &glib::markup_escape_text(&shown).to_string()),
                        (COL_DATE, &date),
                        (COL_PATH, &f.path.to_string_lossy().to_string()),
                        (COL_SIZE, &g.size),
                    ],
                );
            }
        }
        self.tree.expand_all();
    }

    /// Os grupos: (linha do grupo, linhas das cópias).
    fn groups(&self) -> Vec<(gtk::TreeIter, Vec<gtk::TreeIter>)> {
        let mut out = Vec::new();
        let Some(group) = self.store.iter_first() else { return out };
        loop {
            let mut children = Vec::new();
            if let Some(child) = self.store.iter_children(Some(&group)) {
                loop {
                    children.push(child);
                    if !self.store.iter_next(&child) {
                        break;
                    }
                }
            }
            out.push((group, children));
            if !self.store.iter_next(&group) {
                break;
            }
        }
        out
    }

    fn checked(&self, iter: &gtk::TreeIter) -> bool {
        self.store.value(iter, COL_CHECK as i32).get::<bool>().unwrap_or(false)
    }

    fn path_of(&self, iter: &gtk::TreeIter) -> PathBuf {
        PathBuf::from(self.store.value(iter, COL_PATH as i32).get::<String>().unwrap_or_default())
    }

    fn file_at(&self, path: &gtk::TreePath) -> Option<gio::File> {
        let iter = self.store.iter(path)?;
        let is_file = self.store.value(&iter, COL_IS_FILE as i32).get::<bool>().unwrap_or(false);
        is_file.then(|| gio::File::for_path(self.path_of(&iter)))
    }

    /// Marca/desmarca uma cópia, sem deixar marcar todas do grupo.
    fn toggle(&self, path: &gtk::TreePath) {
        let Some(iter) = self.store.iter(path) else { return };
        if !self.store.value(&iter, COL_IS_FILE as i32).get::<bool>().unwrap_or(false) {
            return;
        }
        let on = !self.checked(&iter);
        if on {
            let Some(parent) = self.store.iter_parent(&iter) else { return };
            let n = self.store.iter_n_children(Some(&parent));
            let mut marked = 0;
            if let Some(child) = self.store.iter_children(Some(&parent)) {
                loop {
                    if self.checked(&child) {
                        marked += 1;
                    }
                    if !self.store.iter_next(&child) {
                        break;
                    }
                }
            }
            if marked + 1 >= n {
                self.flash(tr!("Pelo menos uma cópia de cada grupo fica. Desmarque outra antes."));
                return;
            }
        }
        self.store.set_value(&iter, COL_CHECK, &on.to_value());
        self.update_totals();
    }

    fn update_rule_button(&self) {
        self.apply.set_sensitive(self.rule.active_id().as_deref() != Some("nenhuma"));
    }

    fn apply_rule(self: &Rc<Self>) {
        let rule = match self.rule.active_id().as_deref() {
            Some("antigo") => Rule::Oldest,
            Some("novo") => Rule::Newest,
            Some("pasta") => {
                self.choose_folder_then_apply();
                return;
            }
            _ => return,
        };
        self.apply_marks(rule, None);
    }

    /// "Manter os que estão numa pasta…": pergunta a pasta e aplica.
    fn choose_folder_then_apply(self: &Rc<Self>) {
        let chooser = gtk::FileChooserDialog::with_buttons(
            Some(tr!("Manter as cópias que estão em qual pasta?")),
            Some(&self.window),
            gtk::FileChooserAction::SelectFolder,
            &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Escolher"), gtk::ResponseType::Accept)],
        );
        if let Some(root) = self.roots.borrow().first() {
            let _ = chooser.set_current_folder(root);
        }
        let this = self.clone();
        chooser.connect_response(move |c, response| {
            let folder = c.filename();
            c.close();
            if response == gtk::ResponseType::Accept {
                if let Some(folder) = folder {
                    *this.keep_folder.borrow_mut() = Some(folder.clone());
                    this.apply_marks(Rule::InFolder, Some(&folder));
                }
            }
        });
        chooser.show();
    }

    fn apply_marks(&self, rule: Rule, folder: Option<&Path>) {
        let mut changed = 0;
        for (_, files) in self.groups() {
            let dups: Vec<Dup> = files.iter().map(|it| Dup { path: self.path_of(it), mtime: 0 }).collect();
            // A ordem das linhas já é do mais antigo para o mais novo.
            let Some(marks) = marks_for(rule, &dups, folder) else { continue };
            changed += 1;
            for (it, mark) in files.iter().zip(marks) {
                self.store.set_value(it, COL_CHECK, &mark.to_value());
            }
        }
        if rule == Rule::InFolder && changed == 0 {
            self.flash(tr!("Nenhum grupo tem cópias dentro e fora dessa pasta; nada foi marcado."));
        }
        self.update_totals();
    }

    fn unmark_all(&self) {
        for (_, files) in self.groups() {
            for it in files {
                self.store.set_value(&it, COL_CHECK, &false.to_value());
            }
        }
        self.update_totals();
    }

    fn marked_files(&self) -> Vec<(PathBuf, u64)> {
        let mut out = Vec::new();
        for (_, files) in self.groups() {
            for it in files {
                if self.checked(&it) {
                    let size = self.store.value(&it, COL_SIZE as i32).get::<u64>().unwrap_or(0);
                    out.push((self.path_of(&it), size));
                }
            }
        }
        out
    }

    fn update_totals(&self) {
        let groups = self.groups();
        let mut copies = 0usize;
        let mut wasted = 0u64;
        for (g, files) in &groups {
            let size = self.store.value(g, COL_SIZE as i32).get::<u64>().unwrap_or(0);
            copies += files.len().saturating_sub(1);
            wasted += size * files.len().saturating_sub(1) as u64;
        }
        if groups.is_empty() {
            self.summary.set_text("");
        } else {
            self.summary.set_markup(&tr!(
                "{} · {} · <b>{}</b> podem ser liberados",
                trn!("<b>{} grupo</b>", "<b>{} grupos</b>", groups.len()),
                trn!("{} cópia a mais", "{} cópias a mais", copies),
                util::format_size(wasted)
            ));
        }
        let marked = self.marked_files();
        let bytes: u64 = marked.iter().map(|m| m.1).sum();
        self.marked.set_text(&match marked.len() {
            0 if groups.is_empty() => String::new(),
            0 => tr!("Nada marcado. Marque as cópias à mão ou escolha uma regra e clique em Aplicar.").to_string(),
            n => trn!("Marcados: {} arquivo · {}", "Marcados: {} arquivos · {}", n, n, util::format_size(bytes)),
        });
        self.trash.set_sensitive(!marked.is_empty());
    }

    /// Aviso que some sozinho depois de alguns segundos.
    fn flash(&self, text: &str) {
        self.notice.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(text)));
        let label = self.notice.downgrade();
        let shown = text.to_string();
        glib::timeout_add_local_once(std::time::Duration::from_secs(5), move || {
            if let Some(l) = label.upgrade() {
                if l.text() == shown {
                    l.set_text("");
                }
            }
        });
    }

    fn confirm_trash(self: &Rc<Self>) {
        let marked = self.marked_files();
        if marked.is_empty() {
            return;
        }
        let bytes: u64 = marked.iter().map(|m| m.1).sum();
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Question,
            gtk::ButtonsType::None,
            &trn!(
                "Mandar {} arquivo ({}) para a Lixeira?",
                "Mandar {} arquivos ({}) para a Lixeira?",
                marked.len(),
                marked.len(),
                util::format_size(bytes)
            ),
        );
        dialog.set_secondary_text(Some(&tr!(
            "Fica pelo menos uma cópia de cada grupo. Dá para recuperar os arquivos pela \
             Lixeira ou com Desfazer{} na janela do Colunas.",
            crate::keymap::hint("win.undo")
        )));
        dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
        let ok = dialog.add_button(tr!("Mandar para a Lixeira"), gtk::ResponseType::Accept);
        ok.style_context().add_class("destructive-action");
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let this = self.clone();
        dialog.connect_response(move |d, response| {
            d.close();
            if response != gtk::ResponseType::Accept {
                return;
            }
            let files: Vec<gio::File> = marked.iter().map(|(p, _)| gio::File::for_path(p)).collect();
            let t = this.clone();
            crate::file_ops::trash(Some(this.window.clone()), files, move |trashed| t.remove_rows(&trashed));
        });
        dialog.show();
    }

    /// Tira da lista o que foi para a Lixeira (e grupos que ficaram com uma
    /// cópia só).
    fn remove_rows(&self, gone: &[gio::File]) {
        let gone: Vec<PathBuf> = gone.iter().filter_map(|f| f.path()).collect();
        for (group, files) in self.groups().into_iter().rev() {
            let mut left = files.len();
            for it in files.iter().rev() {
                if gone.contains(&self.path_of(it)) {
                    self.store.remove(it);
                    left -= 1;
                }
            }
            if left < 2 {
                self.store.remove(&group);
            }
        }
        if self.store.iter_first().is_none() {
            self.empty.set_text(tr!("Não sobrou nenhum arquivo repetido."));
            self.stack.set_visible_child_name("vazio");
        }
        self.update_totals();
    }

    fn selected_file(&self) -> Option<gio::File> {
        let (paths, _) = self.tree.selection().selected_rows();
        paths.first().and_then(|p| self.file_at(p))
    }

    fn preview_cursor(&self) {
        let (Some(q), Some(file)) = (self.quicklook.as_ref(), self.selected_file()) else { return };
        let Ok(info) = file.query_info(crate::util::LIST_ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) else {
            return;
        };
        q.show_item(&crate::item_view::Selected::new(file, info));
    }

    /// Espaço: abre ou fecha a pré-visualização rápida da cópia selecionada.
    fn toggle_preview(&self) {
        let Some(q) = self.quicklook.as_ref() else { return };
        if q.is_open() {
            q.close();
        } else {
            self.preview_cursor();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-dup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(g: &Group) -> Vec<String> {
        g.files.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().to_string()).collect()
    }

    #[test]
    fn acha_duplicados_e_ignora_links_fisicos() {
        let dir = temp_dir("achar");
        let big: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = big.clone();
        *other.last_mut().unwrap() = 7; // mesmo tamanho e começo, fim diferente
        let mut middle = big.clone();
        middle[10_000] ^= 1; // mesmo começo e fim, meio diferente
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.bin"), &big).unwrap();
        std::fs::write(dir.join("sub/b.bin"), &big).unwrap();
        std::fs::write(dir.join("c.bin"), &other).unwrap();
        std::fs::write(dir.join("d.bin"), &middle).unwrap();
        std::fs::hard_link(dir.join("a.bin"), dir.join("link.bin")).unwrap();
        std::fs::write(dir.join("p1.txt"), "pequeno igual").unwrap();
        std::fs::write(dir.join("p2.txt"), "pequeno igual").unwrap();
        std::fs::write(dir.join(".oculto.bin"), &big).unwrap();
        std::fs::write(dir.join("vazio1"), "").unwrap();
        std::fs::write(dir.join("vazio2"), "").unwrap();

        let opts = Options { roots: vec![dir.clone()], include_hidden: false, min_size: 1 };
        let found = find(&opts, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(found.hard_links, 1);
        assert_eq!(found.groups.len(), 2);
        // O maior espaço liberado vem primeiro.
        let mut g0 = names(&found.groups[0]);
        g0.sort();
        assert!(g0 == vec!["a.bin", "b.bin"] || g0 == vec!["b.bin", "link.bin"], "{g0:?}");
        assert_eq!(found.groups[0].wasted(), 20_000);
        let mut g1 = names(&found.groups[1]);
        g1.sort();
        assert_eq!(g1, vec!["p1.txt", "p2.txt"]);

        // Com ocultos e ignorando os pequenos.
        let opts = Options { roots: vec![dir.clone()], include_hidden: true, min_size: 1000 };
        let found = find(&opts, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(found.groups.len(), 1);
        assert_eq!(found.groups[0].files.len(), 3);

        // Pasta dentro de outra: o mesmo arquivo não conta duas vezes.
        let opts = Options { roots: vec![dir.clone(), dir.join("sub")], include_hidden: false, min_size: 1000 };
        let found = find(&opts, &AtomicBool::new(false), &|_, _| {}).unwrap();
        assert_eq!(found.groups[0].files.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn regras_nunca_marcam_todas() {
        let f = |p: &str, t: i64| Dup { path: PathBuf::from(p), mtime: t };
        let files = vec![f("/home/u/Fotos/a.jpg", 1), f("/home/u/Downloads/a.jpg", 2), f("/home/u/Backup/a.jpg", 3)];
        assert_eq!(marks_for(Rule::Oldest, &files, None), Some(vec![false, true, true]));
        assert_eq!(marks_for(Rule::Newest, &files, None), Some(vec![true, true, false]));
        let fotos = Path::new("/home/u/Fotos");
        assert_eq!(marks_for(Rule::InFolder, &files, Some(fotos)), Some(vec![false, true, true]));
        // Nenhuma cópia na pasta (ou todas): não mexe no grupo.
        assert_eq!(marks_for(Rule::InFolder, &files, Some(Path::new("/outra"))), None);
        assert_eq!(marks_for(Rule::InFolder, &files, Some(Path::new("/home/u"))), None);
        // "/home/u/Fotos2" não está dentro de "/home/u/Fotos".
        let tricky = vec![f("/home/u/Fotos2/a.jpg", 1), f("/home/u/x/a.jpg", 2)];
        assert_eq!(marks_for(Rule::InFolder, &tricky, Some(fotos)), None);
    }

    #[test]
    fn cancelar_para() {
        let dir = temp_dir("cancelar");
        std::fs::write(dir.join("a"), "x").unwrap();
        let opts = Options { roots: vec![dir.clone()], include_hidden: false, min_size: 1 };
        assert!(find(&opts, &AtomicBool::new(true), &|_, _| {}).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
