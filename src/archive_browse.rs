//! "Ver conteúdo" de arquivos comprimidos (zip, tar, tar.gz, tar.bz2,
//! tar.xz) no painel de pré-visualização e no Quick Look, e arrastar itens
//! de lá para extrair só eles.
//!
//! Com segurança acima de tudo, como no SVG:
//!
//! 1. **O arquivo é lido fora do Colunas**, num processo filho (o próprio
//!    programa, chamado com [`CHILD_FLAG`]), com limite de memória e de CPU
//!    e prazo de [`LIST_TIMEOUT`]. Um arquivo feito para travar ou encher a
//!    memória derruba só o filho; a seleção mudou, o filho é encerrado.
//! 2. **Antes de oferecer o botão, o arquivo é conferido inteiro**
//!    (`archive::list`): limites de itens e de tamanho e, nos .tar
//!    comprimidos, a soma de verificação. Grande demais, danificado ou com
//!    itens demais: um aviso no lugar do botão.
//! 3. **O que se vê é o que se extrai:** os caminhos vêm já como a
//!    extração os põe (sem "..", sem "/" no começo), e arrastar extrai só
//!    os itens arrastados, pela fila de operações (`file_ops::extract_items`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib, pango};

use crate::archive::{self, ListError, Listed, ListedKind};
use crate::util;

const CHILD_FLAG: &str = "--colunas-list-archive";
const CHILD_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
const CHILD_CPU_SECONDS: u64 = 10;
/// Prazo para ler o conteúdo (passou disso, conta como grande demais).
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const MAGIC: &[u8; 4] = b"CLST";

thread_local! {
    /// Última escolha no painel: mostrar o conteúdo ou não (só durante a sessão).
    static PREFERS_CONTENT: Cell<bool> = const { Cell::new(false) };
}

fn prefers_content() -> bool {
    PREFERS_CONTENT.with(|c| c.get())
}

fn set_prefers_content(on: bool) {
    PREFERS_CONTENT.with(|c| c.set(on));
}

// ----------------------------------------------------------------------
// Processo filho
// ----------------------------------------------------------------------

/// Código de saída do filho para cada recusa.
fn exit_code(e: ListError) -> i32 {
    match e {
        ListError::TooBig => 10,
        ListError::TooMany => 11,
        ListError::Damaged => 12,
        ListError::Unsupported => 13,
    }
}

fn from_exit_code(code: i32) -> Refusal {
    match code {
        10 => Refusal::List(ListError::TooBig),
        11 => Refusal::List(ListError::TooMany),
        12 => Refusal::List(ListError::Damaged),
        13 => Refusal::List(ListError::Unsupported),
        _ => Refusal::Failed,
    }
}

/// Chamado no começo de `main`: se o programa foi aberto como processo
/// filho de leitura, lê o arquivo e devolve o código de saída.
pub fn child_main_if_requested() -> Option<i32> {
    let mut args = std::env::args_os();
    if args.nth(1).as_deref() != Some(OsStr::new(CHILD_FLAG)) {
        return None;
    }
    let Some(path) = args.next().map(PathBuf::from) else { return Some(1) };
    crate::svg_preview::limit_child_resources(CHILD_MEMORY_BYTES, CHILD_CPU_SECONDS);
    Some(match archive::list(&path) {
        Ok(items) => {
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(&encode(&items)).and_then(|()| stdout.flush()) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(e) => exit_code(e),
    })
}

/// Lista em bytes: "CLST", quantidade e, para cada item, tipo (1 byte),
/// tamanho (8), comprimento do caminho (4) e o caminho.
fn encode(items: &[Listed]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for item in items {
        let kind = match item.kind {
            ListedKind::File => 0u8,
            ListedKind::Dir => 1,
            ListedKind::Link => 2,
        };
        let path = item.path.as_os_str().as_bytes();
        out.push(kind);
        out.extend_from_slice(&item.size.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path);
    }
    out
}

/// Confere campo a campo o que veio do filho: limites e caminhos só com
/// partes normais (nada de "..", "/" no começo ou ".").
fn decode(data: &[u8]) -> Option<Vec<Listed>> {
    let mut rest = data.strip_prefix(MAGIC)?;
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, tail) = rest.split_at_checked(n)?;
        rest = tail;
        Some(head)
    };
    let count = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    if count > archive::LIST_MAX_ENTRIES {
        return None;
    }
    let mut items = Vec::with_capacity(count);
    let mut names = 0usize;
    for _ in 0..count {
        let kind = match take(1)?[0] {
            0 => ListedKind::File,
            1 => ListedKind::Dir,
            2 => ListedKind::Link,
            _ => return None,
        };
        let size = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        names += len;
        if len == 0 || len > archive::LIST_MAX_PATH || names > archive::LIST_MAX_NAMES {
            return None;
        }
        let path = PathBuf::from(OsStr::from_bytes(take(len)?));
        // Só partes normais, e escrito do jeito simples ("a/b", não "a/./b").
        let plain: PathBuf = path.components().collect();
        if !path.components().all(|c| matches!(c, std::path::Component::Normal(_)))
            || plain.as_os_str() != path.as_os_str()
        {
            return None;
        }
        items.push(Listed { path, kind, size });
    }
    take(1).is_none().then_some(items)
}

// ----------------------------------------------------------------------
// Lado do Colunas
// ----------------------------------------------------------------------

/// Por que o conteúdo não aparece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    List(ListError),
    /// O filho caiu, foi morto ou mandou algo inválido.
    Failed,
    /// A seleção mudou.
    Cancelled,
}

impl Refusal {
    fn message(self) -> &'static str {
        match self {
            Refusal::List(ListError::TooBig) => tr!("O arquivo é grande demais para mostrar o conteúdo aqui."),
            Refusal::List(ListError::TooMany) => tr!("O arquivo tem itens demais para mostrar o conteúdo aqui."),
            Refusal::List(ListError::Damaged) => tr!("O arquivo comprimido parece danificado ou incompleto."),
            Refusal::List(ListError::Unsupported) | Refusal::Failed | Refusal::Cancelled => {
                tr!("Não foi possível ler o conteúdo do arquivo comprimido.")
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
    PathBuf::from("/proc/self/exe")
}

/// Lê o conteúdo num processo filho. `cancel` encerra o filho.
async fn load(path: &Path, cancel: &gio::Cancellable) -> Result<Vec<Listed>, Refusal> {
    // /proc/self/exe: o mesmo programa, mesmo que o arquivo tenha sido
    // trocado por uma atualização enquanto ele roda.
    let exe = child_exe();
    let argv = [exe.as_os_str(), OsStr::new(CHILD_FLAG), path.as_os_str()];
    let flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE;
    let process = gio::Subprocess::newv(&argv, flags).map_err(|_| Refusal::Failed)?;
    let work = {
        let process = process.clone();
        async move {
            let (out, _) = process.communicate_future(None).await.ok()?;
            process.wait_future().await.ok()?;
            out
        }
    };
    let timed = glib::future_with_timeout(LIST_TIMEOUT, work);
    let out = match gio::CancellableFuture::new(timed, cancel.clone()).await {
        Err(_) => {
            process.force_exit();
            return Err(Refusal::Cancelled);
        }
        Ok(Err(_)) => {
            process.force_exit();
            return Err(Refusal::List(ListError::TooBig));
        }
        Ok(Ok(None)) => {
            process.force_exit();
            return Err(Refusal::Failed);
        }
        Ok(Ok(Some(out))) => out,
    };
    if !process.has_exited() {
        // Morto por sinal (memória, CPU).
        return Err(Refusal::Failed);
    }
    if process.exit_status() != 0 {
        return Err(from_exit_code(process.exit_status()));
    }
    decode(&out).ok_or(Refusal::Failed)
}

/// Arquivo comprimido com conteúdo para ver: o caminho dele. Só arquivos
/// locais (não lê de novo pela rede).
pub fn wants(file: &gio::File, info: &gio::FileInfo) -> Option<PathBuf> {
    if info.file_type() != gio::FileType::Regular || !file.is_native() {
        return None;
    }
    let path = file.path()?;
    archive::Format::detect(&path).filter(|f| archive::is_browsable(*f)).map(|_| path)
}

// ----------------------------------------------------------------------
// Árvore do conteúdo
// ----------------------------------------------------------------------

/// Um item da árvore (os que só aparecem como pasta de outro também).
struct Node {
    name: OsString,
    path: PathBuf,
    kind: ListedKind,
    size: u64,
    children: Vec<usize>,
}

/// Monta a árvore: pastas que não vêm na lista são criadas pelos caminhos;
/// um caminho repetido vale pelo último. Pastas primeiro, depois por nome.
/// O índice 0 é a raiz.
fn build_tree(items: &[Listed]) -> Vec<Node> {
    let mut nodes =
        vec![Node { name: OsString::new(), path: PathBuf::new(), kind: ListedKind::Dir, size: 0, children: Vec::new() }];
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    for item in items {
        let mut parent = 0;
        let mut path = PathBuf::new();
        let parts: Vec<_> = item.path.components().collect();
        for (i, part) in parts.iter().enumerate() {
            path.push(part);
            let last = i + 1 == parts.len();
            let id = match index.get(&path) {
                Some(&id) => id,
                None => {
                    let id = nodes.len();
                    nodes.push(Node {
                        name: part.as_os_str().to_owned(),
                        path: path.clone(),
                        kind: ListedKind::Dir,
                        size: 0,
                        children: Vec::new(),
                    });
                    nodes[parent].children.push(id);
                    index.insert(path.clone(), id);
                    id
                }
            };
            if last {
                nodes[id].kind = item.kind;
                nodes[id].size = item.size;
            }
            parent = id;
        }
    }
    let keys: Vec<(bool, String)> = nodes
        .iter()
        .map(|n| (n.kind != ListedKind::Dir, n.name.to_string_lossy().to_lowercase()))
        .collect();
    for node in &mut nodes {
        node.children.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
    }
    nodes
}

const COL_ICON: u32 = 0;
const COL_NAME: u32 = 1;
const COL_SIZE: u32 = 2;
const COL_NODE: u32 = 3;

/// Preenche o modelo (fora da lista, que só o recebe pronto).
fn fill_store(nodes: &[Node]) -> gtk::TreeStore {
    let store = gtk::TreeStore::new(&[
        gio::Icon::static_type(),
        String::static_type(),
        String::static_type(),
        u32::static_type(),
    ]);
    let folder: gio::Icon = gio::ThemedIcon::new("folder").upcast();
    let mut icons: HashMap<String, gio::Icon> = HashMap::new();
    let mut stack: Vec<(usize, Option<gtk::TreeIter>)> = nodes[0].children.iter().rev().map(|c| (*c, None)).collect();
    while let Some((id, parent)) = stack.pop() {
        let node = &nodes[id];
        let name = node.name.to_string_lossy().to_string();
        let (icon, size) = match node.kind {
            ListedKind::Dir => (folder.clone(), String::new()),
            ListedKind::Link => {
                let icon = icons.entry("inode/symlink".into()).or_insert_with(|| gio::content_type_get_icon("inode/symlink"));
                (icon.clone(), String::new())
            }
            ListedKind::File => {
                let (ct, _) = gio::content_type_guess(Some(name.as_str()), &[]);
                let icon = icons.entry(ct.to_string()).or_insert_with(|| gio::content_type_get_icon(&ct));
                (icon.clone(), util::format_size(node.size))
            }
        };
        let iter = store.insert_with_values(
            parent.as_ref(),
            None,
            &[(COL_ICON, &icon), (COL_NAME, &name), (COL_SIZE, &size), (COL_NODE, &(id as u32))],
        );
        for child in node.children.iter().rev() {
            stack.push((*child, Some(iter.clone())));
        }
    }
    store
}

fn build_view(store: &gtk::TreeStore) -> gtk::TreeView {
    let view = gtk::TreeView::with_model(store);
    view.set_headers_visible(false);
    view.set_enable_tree_lines(false);
    view.set_tooltip_column(COL_NAME as i32);
    view.selection().set_mode(gtk::SelectionMode::Multiple);

    let column = gtk::TreeViewColumn::new();
    column.set_expand(true);
    let icon = gtk::CellRendererPixbuf::new();
    icon.set_property("stock-size", gtk::glib::translate::IntoGlib::into_glib(gtk::IconSize::Menu) as u32);
    TreeViewColumnExt::pack_start(&column, &icon, false);
    TreeViewColumnExt::add_attribute(&column, &icon, "gicon", COL_ICON as i32);
    let name = gtk::CellRendererText::new();
    name.set_property("ellipsize", pango::EllipsizeMode::Middle);
    TreeViewColumnExt::pack_start(&column, &name, true);
    TreeViewColumnExt::add_attribute(&column, &name, "text", COL_NAME as i32);
    view.append_column(&column);

    let size_column = gtk::TreeViewColumn::new();
    let size = gtk::CellRendererText::new();
    size.set_xalign(1.0);
    size.set_property("foreground-rgba", &gtk::gdk::RGBA::new(0.5, 0.5, 0.5, 1.0));
    TreeViewColumnExt::pack_start(&size_column, &size, false);
    TreeViewColumnExt::add_attribute(&size_column, &size, "text", COL_SIZE as i32);
    view.append_column(&size_column);

    // Duplo clique (ou Enter) numa pasta abre ou fecha.
    view.connect_row_activated(|view, path, _| {
        if view.row_expanded(path) {
            view.collapse_row(path);
        } else {
            view.expand_row(path, false);
        }
    });
    view
}

// ----------------------------------------------------------------------
// Painel
// ----------------------------------------------------------------------

struct Browse {
    path: PathBuf,
    icon: gtk::Image,
    button: gtk::ToggleButton,
    notice: gtk::Label,
    /// "Carregando…" ou a árvore.
    area: gtk::Box,
    loading: gtk::Box,
    items: RefCell<Option<Vec<Listed>>>,
    built: Cell<bool>,
    quiet: Cell<bool>,
}

/// Põe o botão "Ver conteúdo" (depois de conferir o arquivo) no painel.
/// `icon` é o ícone grande, que dá lugar ao conteúdo. `cancel` é cancelado
/// quando o painel sai.
pub fn attach(content: &gtk::Box, icon: &gtk::Image, path: PathBuf, cancel: gio::Cancellable) {
    let button = gtk::ToggleButton::with_label(tr!("Ver conteúdo"));
    button.set_focus_on_click(false);
    button.set_halign(gtk::Align::Center);
    button.set_margin_bottom(6);
    button.set_no_show_all(true);

    let notice = gtk::Label::new(None);
    notice.style_context().add_class("dim-label");
    notice.set_line_wrap(true);
    notice.set_justify(gtk::Justification::Center);
    notice.set_max_width_chars(30);
    notice.set_margin_bottom(6);
    notice.set_no_show_all(true);

    let area = gtk::Box::new(gtk::Orientation::Vertical, 6);
    area.set_no_show_all(true);
    let loading = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    loading.set_halign(gtk::Align::Center);
    loading.set_margin_top(24);
    loading.set_margin_bottom(24);
    let spinner = gtk::Spinner::new();
    spinner.start();
    loading.pack_start(&spinner, false, false, 0);
    let label = gtk::Label::new(Some(tr!("Carregando…")));
    label.style_context().add_class("dim-label");
    loading.pack_start(&label, false, false, 0);
    area.pack_start(&loading, false, false, 0);

    content.pack_start(&button, false, false, 0);
    content.reorder_child(&button, 0);
    content.pack_start(&notice, false, false, 0);
    content.reorder_child(&notice, 1);
    content.pack_start(&area, false, false, 0);
    // Logo depois do ícone (que vem depois do botão e do aviso).
    content.reorder_child(&area, 3);

    let this = Rc::new(Browse {
        path,
        icon: icon.clone(),
        button: button.clone(),
        notice,
        area,
        loading,
        items: RefCell::new(None),
        built: Cell::new(false),
        quiet: Cell::new(false),
    });

    let weak = Rc::downgrade(&this);
    button.connect_toggled(move |b| {
        let Some(this) = weak.upgrade() else { return };
        if !this.quiet.get() {
            set_prefers_content(b.is_active());
        }
        this.show_mode(b.is_active());
    });

    // Quem escolheu ver o conteúdo vê "Carregando…" enquanto ele é conferido.
    if prefers_content() {
        this.show_mode(true);
    }
    let keep = this.clone();
    glib::MainContext::default().spawn_local(async move {
        let this = keep;
        let result = load(&this.path, &cancel).await;
        match result {
            // O painel saiu: nada a mostrar (e nada a prender nele).
            Err(Refusal::Cancelled) => return,
            Err(refusal) => this.refuse(refusal.message()),
            Ok(items) if items.is_empty() => this.refuse(tr!("Este arquivo comprimido está vazio.")),
            Ok(items) => {
                *this.items.borrow_mut() = Some(items);
                this.button.show();
                this.quiet.set(true);
                this.button.set_active(prefers_content());
                this.quiet.set(false);
                this.show_mode(this.button.is_active());
            }
        }
        // O botão mantém o painel vivo: o painel saiu, vai junto.
        let keep = this.clone();
        this.button.connect_destroy(move |_| {
            let _ = &keep;
        });
    });
}

impl Browse {
    fn refuse(&self, message: &str) {
        self.notice.set_text(message);
        self.notice.show();
        self.button.hide();
        self.area.hide();
        self.icon.show();
    }

    fn show_mode(self: &Rc<Self>, on: bool) {
        if !on {
            self.area.hide();
            self.icon.show();
            return;
        }
        self.icon.hide();
        self.area.set_no_show_all(false);
        self.area.show_all();
        if self.built.get() || self.items.borrow().is_none() {
            return;
        }
        // Monta depois que o "Carregando…" aparecer.
        self.built.set(true);
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade() {
                this.build();
            }
        });
    }

    fn build(&self) {
        let Some(items) = self.items.borrow_mut().take() else { return };
        let nodes = Rc::new(build_tree(&items));
        let store = fill_store(&nodes);
        let view = build_view(&store);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scrolled.set_min_content_height(160);
        scrolled.set_max_content_height(420);
        scrolled.set_propagate_natural_height(true);
        scrolled.add(&view);
        let frame = gtk::Frame::new(None);
        frame.add(&scrolled);

        let hint = gtk::Label::new(Some(&format!(
            "{} · {}",
            trn!("{} item", "{} itens", items.len()),
            tr!("Arraste itens para uma pasta para extraí-los.")
        )));
        hint.style_context().add_class("dim-label");
        hint.set_line_wrap(true);
        hint.set_justify(gtk::Justification::Center);
        hint.set_max_width_chars(30);

        let selected = {
            let (view, nodes) = (view.downgrade(), nodes.clone());
            move || -> Vec<PathBuf> {
                let Some(view) = view.upgrade() else { return Vec::new() };
                let (rows, model) = view.selection().selected_rows();
                rows.iter()
                    .filter_map(|row| model.iter(row))
                    .filter_map(|iter| model.value(&iter, COL_NODE as i32).get::<u32>().ok())
                    .filter_map(|id| nodes.get(id as usize).map(|n| n.path.clone()))
                    .collect()
            }
        };
        crate::dnd::extract_source(&view, self.path.clone(), selected);

        self.area.remove(&self.loading);
        self.area.pack_start(&frame, false, false, 0);
        self.area.pack_start(&hint, false, false, 0);
        self.area.show_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, kind: ListedKind, size: u64) -> Listed {
        Listed { path: PathBuf::from(path), kind, size }
    }

    #[test]
    fn lista_vai_e_volta_conferida() {
        let items = vec![
            item("a", ListedKind::Dir, 0),
            item("a/ação 日本.txt", ListedKind::File, 12),
            item("a/link", ListedKind::Link, 0),
        ];
        let data = encode(&items);
        assert_eq!(decode(&data), Some(items.clone()));
        // Cortado, com sobra, com outro começo ou com tipo inválido: recusado.
        assert_eq!(decode(&data[..data.len() - 1]), None);
        assert_eq!(decode(&[&data[..], b"x"].concat()), None);
        assert_eq!(decode(b"XXXX"), None);
        let mut bad = data.clone();
        bad[8] = 9;
        assert_eq!(decode(&bad), None);
        // Caminhos que sairiam da pasta, absolutos ou vazios: recusados.
        for path in ["../x", "/etc/passwd", "a/./b", "a/../b"] {
            let raw = encode(&[item("ok", ListedKind::File, 1)]);
            let mut forged = raw[..raw.len() - 2].to_vec();
            forged[4..8].copy_from_slice(&1u32.to_le_bytes());
            let start = 8 + 1 + 8;
            forged.truncate(start);
            forged.extend_from_slice(&(path.len() as u32).to_le_bytes());
            forged.extend_from_slice(path.as_bytes());
            assert_eq!(decode(&forged), None, "{path}");
        }
        // Quantidade acima do limite.
        let mut many = MAGIC.to_vec();
        many.extend_from_slice(&((archive::LIST_MAX_ENTRIES + 1) as u32).to_le_bytes());
        assert_eq!(decode(&many), None);
    }

    #[test]
    fn arvore_cria_pastas_e_ordena() {
        let items = vec![
            item("z.txt", ListedKind::File, 1),
            item("b/c/d.txt", ListedKind::File, 2),
            item("A", ListedKind::Dir, 0),
            item("b/c/d.txt", ListedKind::File, 3),
        ];
        let nodes = build_tree(&items);
        let names = |id: usize| -> Vec<String> {
            nodes[id].children.iter().map(|c| nodes[*c].name.to_string_lossy().to_string()).collect()
        };
        // Pastas primeiro (A, b), depois arquivos.
        assert_eq!(names(0), ["A", "b", "z.txt"]);
        let b = nodes[0].children[1];
        let c = nodes[b].children[0];
        assert_eq!(nodes[c].path, Path::new("b/c"));
        let d = nodes[c].children[0];
        assert_eq!((nodes[d].path.as_path(), nodes[d].size), (Path::new("b/c/d.txt"), 3));
        assert_eq!(nodes[c].children.len(), 1);
    }

    fn find_all<T: IsA<gtk::Widget>>(w: &gtk::Widget, out: &mut Vec<T>) {
        if let Some(t) = w.downcast_ref::<T>() {
            out.push(t.clone());
        }
        if let Some(c) = w.downcast_ref::<gtk::Container>() {
            for child in c.children() {
                find_all(&child, out);
            }
        }
    }

    fn find<T: IsA<gtk::Widget>>(w: &gtk::Widget) -> Vec<T> {
        let mut out = Vec::new();
        find_all(w, &mut out);
        out
    }

    /// O painel de verdade (o mesmo do Quick Look, sem o lápis), com o
    /// processo filho de verdade, sem simular teclado nem mouse. Precisa de
    /// display e do Colunas compilado:
    /// COLUNAS_EXE=target/release/colunas cargo test painel_ver_conteudo -- --ignored
    /// Com COLUNAS_PRINTS=<pasta>, salva uma imagem de cada painel.
    #[test]
    #[ignore]
    fn painel_ver_conteudo() {
        use crate::archive::{compress, Format, Level};
        use crate::file_ops::TaskProgress;
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        assert!(std::env::var_os("COLUNAS_EXE").is_some(), "falta COLUNAS_EXE");
        let dir = std::env::temp_dir().join(format!("colunas-teste-painel-arquivo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("Fotos ação");
        std::fs::create_dir_all(src.join("viagem/praia")).unwrap();
        std::fs::write(src.join("viagem/praia/mar.jpg"), vec![1u8; 2048]).unwrap();
        std::fs::write(src.join("leia-me.txt"), "oi").unwrap();
        let good = TaskProgress::for_test(|t| compress(&[src.clone()], &dir, "bom", Format::TarGz, Level::Fast, t)).unwrap();
        let mut bad = std::fs::read(&good).unwrap();
        let n = bad.len();
        bad[n / 2] ^= 0xff;
        let bad_path = dir.join("ruim.tar.gz");
        std::fs::write(&bad_path, bad).unwrap();
        let empty = dir.join("vazio.zip");
        zip::ZipWriter::new(std::fs::File::create(&empty).unwrap()).finish().unwrap();
        let big = dir.join("grande.tar.xz");
        std::fs::File::create(&big).unwrap().set_len(archive::LIST_MAX_PACKED + 1).unwrap();

        let pump_until = |what: &str, ok: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(30), "esperando: {what}");
                while gtk::events_pending() {
                    gtk::main_iteration();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            while gtk::events_pending() {
                gtk::main_iteration();
            }
        };
        let shots = std::env::var_os("COLUNAS_PRINTS").map(PathBuf::from);
        let open = |path: &Path, shot: &str| -> (gtk::OffscreenWindow, gtk::Widget) {
            let file = gio::File::for_path(path);
            let info = file.query_info("*", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE).unwrap();
            let panel = crate::preview::build_readonly(&file, &info);
            let window = gtk::OffscreenWindow::new();
            window.set_size_request(340, 700);
            window.add(&panel);
            window.show_all();
            let _ = shot;
            (window, panel)
        };
        let save = |window: &gtk::OffscreenWindow, shot: &str| {
            // Espera o redesenho (a imagem vem do último desenho).
            window.queue_draw();
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                while gtk::events_pending() {
                    gtk::main_iteration();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if let (Some(dir), Some(pb)) = (shots.as_ref(), window.pixbuf()) {
                pb.savev(dir.join(format!("{shot}.png")), "png", &[]).unwrap();
            }
        };
        let button_of = |panel: &gtk::Widget| {
            find::<gtk::ToggleButton>(panel).into_iter().find(|b| b.label().as_deref() == Some(tr!("Ver conteúdo")))
        };
        let notice_with = |panel: &gtk::Widget, text: &str| {
            find::<gtk::Label>(panel).iter().any(|l| l.is_visible() && l.text() == text)
        };
        let rows = |panel: &gtk::Widget| -> usize {
            find::<gtk::TreeView>(panel)
                .iter()
                .filter_map(|v| v.model())
                .map(|m| {
                    let mut n = 0;
                    m.foreach(|_, _, _| {
                        n += 1;
                        false
                    });
                    n
                })
                .sum()
        };

        // Começa sem o conteúdo: aparece o botão (depois de conferir) e o ícone.
        set_prefers_content(false);
        let (w1, p1) = open(&good, "1-botao");
        pump_until("botão", &|| button_of(&p1).is_some_and(|b| b.is_visible()));
        assert_eq!(rows(&p1), 0, "a navegação não pode começar sozinha");
        save(&w1, "1-botao");
        // Ver conteúdo: a árvore, com as pastas criadas pelos caminhos.
        button_of(&p1).unwrap().set_active(true);
        pump_until("árvore", &|| rows(&p1) > 0);
        assert_eq!(rows(&p1), 5, "Fotos ação, viagem, praia, mar.jpg e leia-me.txt");
        assert!(prefers_content());
        let view = find::<gtk::TreeView>(&p1).remove(0);
        view.expand_all();
        pump_until("expandir", &|| true);
        save(&w1, "2-conteudo");
        drop(w1);

        // A escolha vale para o próximo: abre já com o conteúdo.
        let (w2, p2) = open(&good, "3-lembrado");
        pump_until("árvore lembrada", &|| rows(&p2) > 0);
        assert!(button_of(&p2).unwrap().is_active());
        button_of(&p2).unwrap().set_active(false);
        assert!(!prefers_content());
        drop(w2);

        // Danificado, vazio e grande: aviso, sem botão.
        set_prefers_content(true);
        for (path, text, shot) in [
            (&bad_path, tr!("O arquivo comprimido parece danificado ou incompleto."), "4-danificado"),
            (&empty, tr!("Este arquivo comprimido está vazio."), "5-vazio"),
            (&big, tr!("O arquivo é grande demais para mostrar o conteúdo aqui."), "6-grande"),
        ] {
            let (w, p) = open(path, shot);
            pump_until(shot, &|| notice_with(&p, text));
            assert!(button_of(&p).is_some_and(|b| !b.is_visible()), "{shot}");
            assert_eq!(rows(&p), 0, "{shot}");
            save(&w, shot);
        }
        set_prefers_content(false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
