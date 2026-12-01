//! Comparar dois arquivos de texto, lado a lado.
//!
//! - As linhas dos dois lados ficam alinhadas: onde um lado tem linhas a
//!   mais, o outro ganha linhas vazias (cinza). Removidas em vermelho,
//!   adicionadas em verde, alteradas em azul, e dentro de uma linha
//!   alterada as palavras que mudaram ficam mais fortes.
//! - Cores de sintaxe e esquema de cores do Xed (GtkSourceView, que o
//!   Colunas já usa no painel de pré-visualização).
//! - Próxima/anterior diferença (Alt+↓ / Alt+↑, ou F7 / Shift+F7),
//!   "Ignorar espaços em branco" e, se o Meld estiver instalado, "Abrir no
//!   Meld" (para editar e juntar as mudanças, o que aqui não se faz).
//! - Arquivos binários não são mostrados: só se diz se são iguais.
//!
//! O cálculo (crate `similar`, sem dependências) roda numa thread.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use similar::{Algorithm, DiffOp};
use sourceview4::prelude::*;
// O sourceview também tem um FileExt: aqui é sempre o do GIO.
use gio::prelude::FileExt;

use crate::util;

/// Arquivos maiores que isto não são comparados aqui (o Meld pode).
const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Linhas mais longas que isto não ganham destaque por palavra.
const MAX_INLINE: usize = 2000;

// ----------------------------------------------------------------------
// Alinhar as linhas (sem interface, testável)
// ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    Same,
    Removed,
    Added,
    Changed,
}

/// Uma linha da tela: a linha de cada lado (ou nenhuma, se for um vazio).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    pub left: Option<usize>,
    pub right: Option<usize>,
    /// Trechos (em bytes) que mudaram dentro da linha, em linhas alteradas.
    pub left_spans: Vec<(usize, usize)>,
    pub right_spans: Vec<(usize, usize)>,
}

#[derive(Clone, Debug, Default)]
pub struct Aligned {
    pub rows: Vec<Row>,
    /// Linha da tela onde começa cada bloco de diferença.
    pub hunks: Vec<usize>,
    pub removed: usize,
    pub added: usize,
    pub changed: usize,
}

/// "a  b\t c " → "a b c" (para "Ignorar espaços em branco").
fn squash_spaces(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn align(left: &[&str], right: &[&str], ignore_spaces: bool) -> Aligned {
    let key = |lines: &[&str]| -> Vec<String> {
        lines.iter().map(|l| if ignore_spaces { squash_spaces(l) } else { l.to_string() }).collect()
    };
    let (a, b) = (key(left), key(right));
    // Arquivos enormes e muito diferentes: depois de 3 s o resultado fica
    // menos fino, mas a janela não trava.
    let deadline = Instant::now() + Duration::from_secs(3);
    let ops = similar::capture_diff_slices_deadline(Algorithm::Patience, &a, &b, Some(deadline));

    let mut out = Aligned::default();
    let push = |out: &mut Aligned, row: Row| {
        let starts_hunk = row.kind != RowKind::Same && out.rows.last().is_none_or(|r| r.kind == RowKind::Same);
        if starts_hunk {
            out.hunks.push(out.rows.len());
        }
        out.rows.push(row);
    };
    let plain = |kind, left, right| Row { kind, left, right, left_spans: Vec::new(), right_spans: Vec::new() };

    // Um "remover" seguido de "adicionar" é uma alteração.
    let mut i = 0;
    while i < ops.len() {
        let (old_start, old_len, new_start, new_len) = match ops[i] {
            DiffOp::Equal { old_index, new_index, len } => {
                for k in 0..len {
                    push(&mut out, plain(RowKind::Same, Some(old_index + k), Some(new_index + k)));
                }
                i += 1;
                continue;
            }
            DiffOp::Delete { old_index, old_len, new_index } => match ops.get(i + 1) {
                Some(DiffOp::Insert { new_index: ni, new_len, .. }) => {
                    i += 1;
                    (old_index, old_len, *ni, *new_len)
                }
                _ => (old_index, old_len, new_index, 0),
            },
            DiffOp::Insert { old_index, new_index, new_len } => (old_index, 0, new_index, new_len),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => (old_index, old_len, new_index, new_len),
        };
        i += 1;
        // Pares alterados; o que sobrar de um lado é removido/adicionado.
        let pairs = old_len.min(new_len);
        for k in 0..pairs {
            let (l, r) = (old_start + k, new_start + k);
            let (left_spans, right_spans) = word_spans(left[l], right[r]);
            out.changed += 1;
            push(&mut out, Row { kind: RowKind::Changed, left: Some(l), right: Some(r), left_spans, right_spans });
        }
        for k in pairs..old_len {
            out.removed += 1;
            push(&mut out, plain(RowKind::Removed, Some(old_start + k), None));
        }
        for k in pairs..new_len {
            out.added += 1;
            push(&mut out, plain(RowKind::Added, None, Some(new_start + k)));
        }
    }
    out
}

/// Trechos (início, fim) em bytes.
type Spans = Vec<(usize, usize)>;

/// Divide uma linha em pedaços: palavras (letras, números e _), espaços
/// seguidos e cada pontuação sozinha. "soma(a, b)" → soma ( a , ␠ b ).
fn tokens(line: &str) -> Vec<&str> {
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev: Option<u8> = None;
    for (i, c) in line.char_indices() {
        let k = class(c);
        // Pontuação nunca se junta; palavras e espaços se juntam.
        if prev.is_some() && (prev != Some(k) || k == 2) {
            out.push(&line[start..i]);
            start = i;
        }
        prev = Some(k);
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
    out
}

/// O que mudou dentro de uma linha, pedaço por pedaço (em bytes).
fn word_spans(a: &str, b: &str) -> (Spans, Spans) {
    if a.len() > MAX_INLINE || b.len() > MAX_INLINE {
        return (Vec::new(), Vec::new());
    }
    let (ta, tb) = (tokens(a), tokens(b));
    let ops = similar::capture_diff_slices(Algorithm::Myers, &ta, &tb);
    // Posição em bytes de cada pedaço.
    let offsets = |t: &[&str]| -> Vec<usize> {
        let mut pos = 0;
        let mut out = Vec::with_capacity(t.len() + 1);
        for piece in t {
            out.push(pos);
            pos += piece.len();
        }
        out.push(pos);
        out
    };
    let (oa, ob) = (offsets(&ta), offsets(&tb));
    let (mut left, mut right): (Spans, Spans) = (Vec::new(), Vec::new());
    let add = |spans: &mut Spans, start: usize, end: usize| {
        if start == end {
            return;
        }
        match spans.last_mut() {
            Some(last) if last.1 == start => last.1 = end,
            _ => spans.push((start, end)),
        }
    };
    for op in ops {
        let (old, new) = (op.old_range(), op.new_range());
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        add(&mut left, oa[old.start], oa[old.end]);
        add(&mut right, ob[new.start], ob[new.end]);
    }
    // Só espaços diferentes não merecem destaque.
    let keep = |text: &str, spans: Spans| -> Spans {
        spans.into_iter().filter(|&(s, e)| !text[s..e].trim().is_empty()).collect()
    };
    (keep(a, left), keep(b, right))
}

// ----------------------------------------------------------------------
// Ler os arquivos
// ----------------------------------------------------------------------

enum Loaded {
    Text(String),
    Binary,
    TooBig,
}

fn load(path: &Path) -> Result<Loaded, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let meta = std::fs::metadata(path).map_err(|e| format!("“{name}”: {e}"))?;
    if meta.is_dir() {
        return Err(tr!("“{}” é uma pasta. Para pastas, use “Comparar pastas”.", name));
    }
    if meta.len() > MAX_BYTES {
        return Ok(Loaded::TooBig);
    }
    let bytes = std::fs::read(path).map_err(|e| format!("“{name}”: {e}"))?;
    // Um byte zero no começo: é binário (imagem, programa, PDF...).
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Ok(Loaded::Binary);
    }
    Ok(Loaded::Text(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Os dois arquivos têm exatamente o mesmo conteúdo?
fn same_bytes(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(ma), Ok(mb)) if ma.len() == mb.len() => {}
        _ => return false,
    }
    crate::compare::same_content(a, b, &std::sync::atomic::AtomicBool::new(false))
}

// ----------------------------------------------------------------------
// Janela
// ----------------------------------------------------------------------

/// Abre a comparação de dois arquivos deste computador.
pub fn show(parent: Option<&gtk::Window>, left: &gio::File, right: &gio::File) {
    let (Some(lp), Some(rp)) = (left.path(), right.path()) else {
        util::show_error(parent, tr!("Não foi possível comparar"), tr!("Só é possível comparar arquivos deste computador."));
        return;
    };
    let parent = parent.cloned();
    glib::MainContext::default().spawn_local(async move {
        let paths = (lp.clone(), rp.clone());
        let loaded = gio::spawn_blocking(move || (load(&paths.0), load(&paths.1))).await;
        let Ok((l, r)) = loaded else { return };
        match (l, r) {
            (Err(e), _) | (_, Err(e)) => util::show_error(parent.as_ref(), tr!("Não foi possível comparar"), &e),
            (Ok(Loaded::Text(a)), Ok(Loaded::Text(b))) => DiffWindow::open(parent.as_ref(), lp, rp, a, b),
            (Ok(l), Ok(r)) => not_text(parent.as_ref(), &lp, &rp, &l, &r),
        }
    });
}

/// Binários ou grandes demais: diz se são iguais e oferece o Meld.
fn not_text(parent: Option<&gtk::Window>, lp: &Path, rp: &Path, l: &Loaded, r: &Loaded) {
    let big = matches!(l, Loaded::TooBig) || matches!(r, Loaded::TooBig);
    let equal = same_bytes(lp, rp);
    let primary = if equal { tr!("Os arquivos são idênticos") } else { tr!("Os arquivos são diferentes") };
    let reason = if big {
        tr!("Eles são grandes demais para comparar aqui (mais de {}).", util::format_size(MAX_BYTES))
    } else {
        tr!("Pelo menos um deles não é texto (imagem, programa, PDF…), então não dá para mostrar as linhas.").to_string()
    };
    let dialog = gtk::MessageDialog::new(
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Info,
        gtk::ButtonsType::None,
        primary,
    );
    dialog.set_secondary_text(Some(&reason));
    let meld = meld_available() && big && !equal;
    if meld {
        dialog.add_button(tr!("Abrir no Meld"), gtk::ResponseType::Other(1));
    }
    dialog.add_button(tr!("Fechar"), gtk::ResponseType::Close);
    let (a, b) = (lp.to_path_buf(), rp.to_path_buf());
    let parent = parent.cloned();
    dialog.connect_response(move |d, response| {
        d.close();
        if response == gtk::ResponseType::Other(1) {
            open_in_meld(parent.as_ref(), &a, &b);
        }
    });
    dialog.show();
}

fn meld_available() -> bool {
    glib::find_program_in_path("meld").is_some()
}

fn open_in_meld(parent: Option<&gtk::Window>, a: &Path, b: &Path) {
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    crate::i18n::prepare_launcher(&launcher);
    if let Err(e) = launcher.spawn(&[std::ffi::OsStr::new("meld"), a.as_os_str(), b.as_os_str()]) {
        util::show_error(parent, tr!("Não foi possível abrir o Meld"), e.message());
    }
}

/// Um lado da comparação.
struct Pane {
    view: sourceview4::View,
    buffer: sourceview4::Buffer,
    /// Número da linha no arquivo para cada linha da tela (`None` nos
    /// vazios), lido pela margem de números.
    numbers: Rc<RefCell<Vec<Option<usize>>>>,
}

struct DiffWindow {
    left: Pane,
    right: Pane,
    texts: Rc<(String, String)>,
    aligned: RefCell<Aligned>,
    current: Cell<Option<usize>>,
    summary: gtk::Label,
    /// "2 de 5": em qual diferença está.
    position: gtk::Label,
    prev: gtk::Button,
    next: gtk::Button,
    ignore_spaces: gtk::CheckButton,
}

/// Cores das linhas: transparentes, para funcionar em tema claro e escuro.
fn add_tags(buffer: &sourceview4::Buffer) {
    let Some(table) = buffer.tag_table() else { return };
    let line = |name: &str, (r, g, b): (u8, u8, u8), alpha: f64| {
        let tag = gtk::TextTag::new(Some(name));
        let rgba = gdk::RGBA::new(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, alpha);
        tag.set_paragraph_background_rgba(Some(&rgba));
        table.add(&tag);
    };
    line("removida", (230, 70, 70), 0.20);
    line("adicionada", (60, 170, 80), 0.20);
    line("alterada", (70, 130, 220), 0.18);
    line("vazia", (128, 128, 128), 0.12);
    let word = |name: &str, (r, g, b): (u8, u8, u8)| {
        let tag = gtk::TextTag::new(Some(name));
        tag.set_background_rgba(Some(&gdk::RGBA::new(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 0.45)));
        table.add(&tag);
    };
    word("palavra-removida", (230, 70, 70));
    word("palavra-adicionada", (60, 170, 80));
}

impl Pane {
    fn new(path: &Path) -> (Pane, gtk::Box, gtk::ScrolledWindow) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let language = sourceview4::LanguageManager::default()
            .and_then(|m| m.guess_language(Some(name.as_str()), None));
        let buffer = sourceview4::Buffer::new(None::<&gtk::TextTagTable>);
        buffer.set_language(language.as_ref());
        buffer.set_highlight_syntax(true);
        buffer.set_highlight_matching_brackets(false);
        add_tags(&buffer);
        let view = sourceview4::View::with_buffer(&buffer);
        view.set_editable(false);
        view.set_monospace(true);
        view.set_show_line_numbers(false); // números próprios, que pulam os vazios
        view.set_highlight_current_line(false);
        view.set_left_margin(6);
        if let Some(scheme) = crate::preview::style_scheme(&view) {
            buffer.set_style_scheme(Some(&scheme));
        }

        // Números de linha na margem do próprio editor. Ele precisa ser o
        // filho direto da área de rolagem: só assim "rolar até a linha"
        // funciona e arquivos grandes não são montados inteiros de uma vez.
        let numbers: Rc<RefCell<Vec<Option<usize>>>> = Rc::new(RefCell::new(Vec::new()));
        if let Some(gutter) = view.gutter(gtk::TextWindowType::Left) {
            let renderer = sourceview4::GutterRendererText::new();
            renderer.set_alignment(1.0, 0.5);
            renderer.set_padding(6, 0);
            let n = numbers.clone();
            renderer.connect_query_data(move |r, start, _, _| {
                let line = start.line() as usize;
                let text = n.borrow().get(line).copied().flatten().map(|k| (k + 1).to_string());
                r.set_text(text.as_deref().unwrap_or(""));
            });
            gutter.insert(&renderer, 0);
            let n = numbers.clone();
            let r = renderer.clone();
            // Largura: a do maior número do arquivo.
            buffer.connect_changed(move |_| {
                let max = n.borrow().iter().flatten().max().copied().unwrap_or(0) + 1;
                let (w, _) = r.measure(&max.to_string());
                r.set_size(w);
            });
        }
        let scrolled = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scrolled.add(&view);

        // Cabeçalho: nome, pasta, tamanho e data.
        let title = gtk::Label::new(None);
        title.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&name)));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let mut detail = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        if let Ok(meta) = std::fs::metadata(path) {
            detail.push_str(&format!(" · {}", util::format_size(meta.len())));
            if let Some(dt) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| glib::DateTime::from_unix_utc(d.as_secs() as i64).ok())
            {
                detail.push_str(&tr!(" · modificado {}", util::format_date(&dt)));
            }
        }
        let sub = gtk::Label::new(Some(&detail));
        sub.set_xalign(0.0);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        sub.style_context().add_class("dim-label");
        let header = gtk::Box::new(gtk::Orientation::Vertical, 2);
        header.set_margin_start(8);
        header.set_margin_end(8);
        header.set_margin_top(6);
        header.set_margin_bottom(6);
        header.pack_start(&title, false, false, 0);
        header.pack_start(&sub, false, false, 0);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.pack_start(&header, false, false, 0);
        column.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        column.pack_start(&scrolled, true, true, 0);
        (Pane { view, buffer, numbers }, column, scrolled)
    }

    /// Escreve as linhas alinhadas (vazios onde este lado não tem linha).
    fn fill(&self, text: &str, aligned: &Aligned, left_side: bool) {
        let lines: Vec<&str> = text.lines().collect();
        let mut body = String::new();
        let mut nums = Vec::with_capacity(aligned.rows.len());
        for (i, row) in aligned.rows.iter().enumerate() {
            if i > 0 {
                body.push('\n');
            }
            let index = if left_side { row.left } else { row.right };
            if let Some(n) = index {
                body.push_str(lines.get(n).copied().unwrap_or(""));
            }
            nums.push(index);
        }
        *self.numbers.borrow_mut() = nums;
        self.buffer.set_text(&body);

        for (i, row) in aligned.rows.iter().enumerate() {
            let index = if left_side { row.left } else { row.right };
            let tag = match (row.kind, index) {
                (RowKind::Same, _) => continue,
                (_, None) => "vazia",
                (RowKind::Changed, _) => "alterada",
                (RowKind::Removed, _) => "removida",
                (RowKind::Added, _) => "adicionada",
            };
            let start = self.buffer.iter_at_line(i as i32);
            // Até o começo da linha seguinte: inclui a quebra de linha, para o
            // fundo aparecer também em linhas vazias.
            let mut end = start;
            end.forward_line();
            self.buffer.apply_tag_by_name(tag, &start, &end);
            let (spans, word_tag) = if left_side {
                (&row.left_spans, "palavra-removida")
            } else {
                (&row.right_spans, "palavra-adicionada")
            };
            for &(s, e) in spans {
                let a = self.buffer.iter_at_line_index(i as i32, s as i32);
                let b = self.buffer.iter_at_line_index(i as i32, e as i32);
                self.buffer.apply_tag_by_name(word_tag, &a, &b);
            }
        }
        self.buffer.place_cursor(&self.buffer.start_iter());
    }
}

impl DiffWindow {
    fn open(parent: Option<&gtk::Window>, lp: PathBuf, rp: PathBuf, a: String, b: String) {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        let (ln, rn) = (
            lp.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            rp.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
        );
        window.set_title(&if ln == rn { tr!("Comparar “{}”", ln) } else { tr!("Comparar “{}” × “{}”", ln, rn) });
        window.set_transient_for(parent);
        window.set_default_size(1100, 720);
        window.set_icon_name(Some("system-file-manager"));

        // Barra de cima.
        let prev = gtk::Button::from_icon_name(Some("go-up-symbolic"), gtk::IconSize::Button);
        prev.set_tooltip_text(Some(tr!("Diferença anterior (Alt+↑)")));
        let next = gtk::Button::from_icon_name(Some("go-down-symbolic"), gtk::IconSize::Button);
        next.set_tooltip_text(Some(tr!("Próxima diferença (Alt+↓)")));
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        nav.style_context().add_class("linked");
        nav.pack_start(&prev, false, false, 0);
        nav.pack_start(&next, false, false, 0);
        let position = gtk::Label::new(None);
        position.set_width_chars(7);
        position.style_context().add_class("dim-label");
        let summary = gtk::Label::new(None);
        summary.set_xalign(0.0);
        let ignore_spaces = gtk::CheckButton::with_label(tr!("Ignorar espaços em branco"));
        ignore_spaces.set_tooltip_text(Some(tr!("Linhas que só mudam em espaços, tabulações ou recuo contam como iguais")));
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        bar.set_margin_start(8);
        bar.set_margin_end(8);
        bar.set_margin_top(6);
        bar.set_margin_bottom(6);
        bar.pack_start(&nav, false, false, 0);
        bar.pack_start(&position, false, false, 0);
        bar.pack_start(&summary, false, false, 0);
        if meld_available() {
            let meld = gtk::Button::with_label(tr!("Abrir no Meld"));
            meld.set_tooltip_text(Some(tr!("Para editar os arquivos e juntar as mudanças")));
            let (a2, b2) = (lp.clone(), rp.clone());
            let w = window.clone();
            meld.connect_clicked(move |_| open_in_meld(Some(w.upcast_ref()), &a2, &b2));
            bar.pack_end(&meld, false, false, 0);
        }
        bar.pack_end(&ignore_spaces, false, false, 0);

        // Os dois lados, rolando juntos na vertical.
        let (left, left_col, left_scroll) = Pane::new(&lp);
        let (right, right_col, right_scroll) = Pane::new(&rp);
        sync_scroll(&left_scroll.vadjustment(), &right_scroll.vadjustment());
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.pack1(&left_col, true, false);
        paned.pack2(&right_col, true, false);
        paned.set_position(550);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vbox.pack_start(&bar, false, false, 0);
        vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        vbox.pack_start(&paned, true, true, 0);
        window.add(&vbox);

        let this = Rc::new(DiffWindow {
            left,
            right,
            texts: Rc::new((a, b)),
            aligned: RefCell::new(Aligned::default()),
            current: Cell::new(None),
            summary,
            position,
            prev: prev.clone(),
            next: next.clone(),
            ignore_spaces: ignore_spaces.clone(),
        });

        let t = this.clone();
        prev.connect_clicked(move |_| t.go(false));
        let t = this.clone();
        next.connect_clicked(move |_| t.go(true));
        let t = this.clone();
        ignore_spaces.connect_toggled(move |_| t.recompute());
        let t = this.clone();
        window.connect_key_press_event(move |w, event| {
            use gdk::keys::constants as key;
            let k = event.keyval();
            let alt = event.state().contains(gdk::ModifierType::MOD1_MASK);
            let shift = event.state().contains(gdk::ModifierType::SHIFT_MASK);
            if (alt && k == key::Down) || (k == key::F7 && !shift) {
                t.go(true);
            } else if (alt && k == key::Up) || (k == key::F7 && shift) {
                t.go(false);
            } else if k == key::Escape {
                w.close();
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });

        window.show_all();
        this.summary.set_text(tr!("Comparando…"));
        this.recompute();
    }

    /// Calcula (numa thread) e mostra.
    fn recompute(self: &Rc<Self>) {
        let texts = self.texts.clone();
        let ignore = self.ignore_spaces.is_active();
        self.ignore_spaces.set_sensitive(false);
        let (a, b) = (texts.0.clone(), texts.1.clone());
        let this = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
                align(&la, &lb, ignore)
            })
            .await;
            this.ignore_spaces.set_sensitive(true);
            let Ok(aligned) = result else { return };
            this.left.fill(&this.texts.0, &aligned, true);
            this.right.fill(&this.texts.1, &aligned, false);
            this.summary.set_markup(&summary_text(&aligned, ignore));
            *this.aligned.borrow_mut() = aligned;
            this.current.set(None);
            this.update_nav();
            // Vai direto à primeira diferença.
            let t = this.clone();
            glib::idle_add_local_once(move || t.go(true));
        });
    }

    fn update_nav(&self) {
        let hunks = self.aligned.borrow().hunks.len();
        let cur = self.current.get();
        self.position.set_text(&match (cur, hunks) {
            (_, 0) => String::new(),
            (Some(c), n) => tr!("{} de {}", c + 1, n),
            (None, n) => tr!("– de {}", n),
        });
        self.prev.set_sensitive(cur.is_some_and(|c| c > 0));
        self.next.set_sensitive(match cur {
            None => hunks > 0,
            Some(c) => c + 1 < hunks,
        });
    }

    /// Vai para a próxima (ou anterior) diferença.
    fn go(&self, forward: bool) {
        let hunks = self.aligned.borrow().hunks.clone();
        if hunks.is_empty() {
            return;
        }
        let target = match (self.current.get(), forward) {
            (None, _) => 0,
            (Some(c), true) => (c + 1).min(hunks.len() - 1),
            (Some(c), false) => c.saturating_sub(1),
        };
        self.current.set(Some(target));
        let line = hunks[target] as i32;
        for pane in [&self.left, &self.right] {
            let iter = pane.buffer.iter_at_line(line);
            pane.buffer.place_cursor(&iter);
            // Uma marca (e não a posição direto): funciona mesmo antes de o
            // texto estar todo medido, como logo depois de abrir.
            let mark = match pane.buffer.mark("diferenca") {
                Some(m) => {
                    pane.buffer.move_mark(&m, &iter);
                    m
                }
                None => match pane.buffer.create_mark(Some("diferenca"), &iter, true) {
                    Some(m) => m,
                    None => continue,
                },
            };
            pane.view.scroll_to_mark(&mark, 0.0, true, 0.0, 0.3);
        }
        self.update_nav();
    }
}

/// Os dois lados rolam juntos na vertical (as linhas estão alinhadas).
fn sync_scroll(a: &gtk::Adjustment, b: &gtk::Adjustment) {
    let busy = Rc::new(Cell::new(false));
    for (from, to) in [(a.clone(), b.clone()), (b.clone(), a.clone())] {
        let busy = busy.clone();
        from.connect_value_changed(move |from| {
            if busy.replace(true) {
                return;
            }
            to.set_value(from.value());
            busy.set(false);
        });
    }
}

/// "3 diferenças · 2 alteradas, 1 removida, 4 adicionadas"
fn summary_text(a: &Aligned, ignore: bool) -> String {
    if a.hunks.is_empty() {
        return if ignore {
            tr!("<b>Os arquivos são iguais</b> (ignorando espaços em branco)").to_string()
        } else {
            tr!("<b>Os arquivos são iguais</b>").to_string()
        };
    }
    let mut parts = Vec::new();
    if a.changed > 0 {
        parts.push(trn!("{} linha alterada", "{} linhas alteradas", a.changed));
    }
    if a.removed > 0 {
        parts.push(trn!("{} removida", "{} removidas", a.removed));
    }
    if a.added > 0 {
        parts.push(trn!("{} adicionada", "{} adicionadas", a.added));
    }
    format!(
        "<b>{}</b> · {}",
        trn!("{} diferença", "{} diferenças", a.hunks.len()),
        glib::markup_escape_text(&parts.join(", "))
    )
}

/// Escolhe o segundo arquivo e compara.
pub fn choose_and_show(parent: Option<&gtk::Window>, left: gio::File) {
    let name = util::file_name(&left);
    let chooser = gtk::FileChooserDialog::with_buttons(
        Some(&tr!("Comparar “{}” com…", name)),
        parent,
        gtk::FileChooserAction::Open,
        &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Comparar"), gtk::ResponseType::Accept)],
    );
    if let Some(p) = left.parent() {
        let _ = chooser.set_current_folder_file(&p);
    }
    let parent = parent.cloned();
    chooser.connect_response(move |c, response| {
        let chosen = c.file();
        c.close();
        if response == gtk::ResponseType::Accept {
            if let Some(right) = chosen {
                show(parent.as_ref(), &left, &right);
            }
        }
    });
    chooser.show();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(a: &Aligned) -> Vec<(RowKind, Option<usize>, Option<usize>)> {
        a.rows.iter().map(|r| (r.kind, r.left, r.right)).collect()
    }

    #[test]
    fn alinha_linhas() {
        let left = ["a", "b", "c", "d"];
        let right = ["a", "B", "c", "novo", "d", "fim"];
        let al = align(&left, &right, false);
        use RowKind::*;
        assert_eq!(
            kinds(&al),
            vec![
                (Same, Some(0), Some(0)),
                (Changed, Some(1), Some(1)),
                (Same, Some(2), Some(2)),
                (Added, None, Some(3)),
                (Same, Some(3), Some(4)),
                (Added, None, Some(5)),
            ]
        );
        assert_eq!(al.hunks, vec![1, 3, 5]);
        assert_eq!((al.changed, al.added, al.removed), (1, 2, 0));
    }

    #[test]
    fn removidas_e_iguais() {
        let al = align(&["x", "y", "z"], &["x", "z"], false);
        assert_eq!(kinds(&al)[1], (RowKind::Removed, Some(1), None));
        assert_eq!(al.removed, 1);
        let same = align(&["um", "dois"], &["um", "dois"], false);
        assert!(same.hunks.is_empty());
    }

    #[test]
    fn ignora_espacos() {
        let left = ["fn main() {", "    x = 1;", "}"];
        let right = ["fn main() {", "\tx  =  1;  ", "}"];
        assert_eq!(align(&left, &right, false).hunks.len(), 1);
        assert!(align(&left, &right, true).hunks.is_empty());
    }

    #[test]
    fn divide_em_pedacos() {
        assert_eq!(tokens("soma(a, b);"), vec!["soma", "(", "a", ",", " ", "b", ")", ";"]);
        assert_eq!(tokens("  ação_2 == x"), vec!["  ", "ação_2", " ", "=", "=", " ", "x"]);
    }

    #[test]
    fn destaca_palavras() {
        let (l, r) = word_spans("let total = soma(a, b);", "let total = media(a, b);");
        assert_eq!(&"let total = soma(a, b);"[l[0].0..l[0].1], "soma");
        assert_eq!(&"let total = media(a, b);"[r[0].0..r[0].1], "media");
    }
}
