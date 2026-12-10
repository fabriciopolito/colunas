//! Etiquetas coloridas em arquivos e pastas.
//!
//! As etiquetas ficam no próprio arquivo, no atributo estendido
//! `user.xdg.tags` (nomes separados por vírgula). É o nome proposto pelo
//! freedesktop.org e o mesmo que o Dolphin usa, então as etiquetas passam de
//! um programa para o outro e acompanham o arquivo ao mover ou copiar
//! (`cp -a`, `rsync -X`, e as cópias do Colunas, que usam `ALL_METADATA`).
//! Não depende de distro nem de serviço rodando: é um recurso do kernel.
//!
//! Limites: pendrives FAT/exFAT, NTFS, SMB/SFTP e atalhos (links simbólicos)
//! não guardam atributos estendidos. Nesses casos a opção fica desativada,
//! em vez de guardar as etiquetas num banco que sairia de sincronia.
//!
//! No arquivo vai só o nome. A cor e a ordem de cada etiqueta ficam em
//! `~/.config/colunas/etiquetas.ini`. Etiquetas achadas em arquivos que não
//! estão nessa lista (vindas do Dolphin, por exemplo) aparecem sem cor.
//!
//! Um índice em `~/.local/share/colunas/etiquetas.tsv` lembra os caminhos
//! etiquetados, para achar "todos os arquivos com a etiqueta X" sem varrer o
//! disco. Ele é atualizado ao etiquetar e sempre que uma pasta é listada.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib};

use crate::item_view::Selected;
use crate::undo;
use crate::util;

/// Nome do atributo estendido no disco.
const XATTR: &str = "user.xdg.tags";
/// O mesmo atributo, como o GIO o chama (pedido junto na listagem).
pub const GIO_ATTR: &str = "xattr::xdg.tags";

/// Quantas etiquetas aparecem na fileira do menu de contexto.
const MENU_TAGS: usize = 7;
/// Quantas bolinhas, no máximo, ao lado do nome de um item.
const MAX_DOTS: usize = 3;

// ----------------------------------------------------------------------
// Cores
// ----------------------------------------------------------------------

/// Cores disponíveis. A paleta é fixa de propósito: todas foram escolhidas
/// para aparecer bem no tema claro e no escuro.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Color {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
    Pink,
    Teal,
    /// Sem cor: aparece só como um contorno.
    None,
}

impl Color {
    /// Nome guardado na configuração (não muda com o idioma).
    fn id(self) -> &'static str {
        match self {
            Color::Red => "red",
            Color::Orange => "orange",
            Color::Yellow => "yellow",
            Color::Green => "green",
            Color::Blue => "blue",
            Color::Purple => "purple",
            Color::Gray => "gray",
            Color::Pink => "pink",
            Color::Teal => "teal",
            Color::None => "none",
        }
    }

    fn from_id(id: &str) -> Color {
        match id {
            "red" => Color::Red,
            "orange" => Color::Orange,
            "yellow" => Color::Yellow,
            "green" => Color::Green,
            "blue" => Color::Blue,
            "purple" => Color::Purple,
            "gray" => Color::Gray,
            "pink" => Color::Pink,
            "teal" => Color::Teal,
            _ => Color::None,
        }
    }

    /// Todas, na ordem em que aparecem para escolher.
    pub const ALL: [Color; 10] = [
        Color::Red,
        Color::Orange,
        Color::Yellow,
        Color::Green,
        Color::Blue,
        Color::Purple,
        Color::Pink,
        Color::Teal,
        Color::Gray,
        Color::None,
    ];

    /// Nome da cor, para a dica ao escolher.
    pub fn label(self) -> &'static str {
        match self {
            Color::Red => tr!("Vermelho"),
            Color::Orange => tr!("Laranja"),
            Color::Yellow => tr!("Amarelo"),
            Color::Green => tr!("Verde"),
            Color::Blue => tr!("Azul"),
            Color::Purple => tr!("Roxo"),
            Color::Gray => tr!("Cinza"),
            Color::Pink => tr!("Rosa"),
            Color::Teal => tr!("Turquesa"),
            Color::None => tr!("Sem cor"),
        }
    }

    /// Cor em RGB (0 a 1), ou `None` para "sem cor".
    pub fn rgb(self) -> Option<(f64, f64, f64)> {
        let hex: u32 = match self {
            Color::Red => 0xE5484D,
            Color::Orange => 0xF76B15,
            Color::Yellow => 0xF5C400,
            Color::Green => 0x30A46C,
            Color::Blue => 0x3E7BEB,
            Color::Purple => 0x8E4EC6,
            Color::Gray => 0x8B8D98,
            Color::Pink => 0xD6409F,
            Color::Teal => 0x12A594,
            Color::None => return None,
        };
        let c = |shift: u32| ((hex >> shift) & 0xFF) as f64 / 255.0;
        Some((c(16), c(8), c(0)))
    }
}

/// Uma etiqueta da lista do usuário.
#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    pub name: String,
    pub color: Color,
}

/// Etiquetas criadas na primeira vez, no idioma escolhido. Depois disso os
/// nomes são do usuário (renomear "Vermelho" para "Urgente", por exemplo).
fn defaults() -> Vec<Tag> {
    [
        (tr!("Vermelho"), Color::Red),
        (tr!("Laranja"), Color::Orange),
        (tr!("Amarelo"), Color::Yellow),
        (tr!("Verde"), Color::Green),
        (tr!("Azul"), Color::Blue),
        (tr!("Roxo"), Color::Purple),
        (tr!("Cinza"), Color::Gray),
    ]
    .into_iter()
    .map(|(name, color)| Tag { name: name.to_string(), color })
    .collect()
}

// ----------------------------------------------------------------------
// Lista de etiquetas (configuração)
// ----------------------------------------------------------------------

fn config_path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("etiquetas.ini")
}

thread_local! {
    static DEFS: RefCell<Option<Vec<Tag>>> = const { RefCell::new(None) };
}

/// As etiquetas do usuário, na ordem escolhida.
pub fn all() -> Vec<Tag> {
    DEFS.with(|d| d.borrow_mut().get_or_insert_with(load_defs).clone())
}

fn load_defs() -> Vec<Tag> {
    let file = glib::KeyFile::new();
    if file.load_from_file(config_path(), glib::KeyFileFlags::NONE).is_ok() {
        let mut out: Vec<Tag> = Vec::new();
        for i in 1.. {
            let Ok(name) = file.string("etiquetas", &format!("nome-{i}")) else { break };
            let name = clean_name(&name);
            if name.is_empty() || out.iter().any(|t| t.name == name) {
                continue;
            }
            let color = file
                .string("etiquetas", &format!("cor-{i}"))
                .map(|c| Color::from_id(&c))
                .unwrap_or(Color::None);
            out.push(Tag { name, color });
        }
        return out;
    }
    // Primeira vez: grava as etiquetas iniciais, para que os nomes não mudem
    // se o idioma do programa for trocado depois.
    let defs = defaults();
    save_defs(&defs);
    defs
}

fn save_defs(defs: &[Tag]) {
    let file = glib::KeyFile::new();
    // Uma chave por etiqueta ("nome-1", "cor-1"...), na ordem da lista.
    file.set_comment(None, None, " Etiquetas do Colunas: nome e cor, na ordem da lista.").ok();
    for (i, tag) in defs.iter().enumerate() {
        file.set_string("etiquetas", &format!("nome-{}", i + 1), &tag.name);
        file.set_string("etiquetas", &format!("cor-{}", i + 1), tag.color.id());
    }
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = file.save_to_file(path);
}

/// Procura uma etiqueta da lista pelo nome, sem diferenciar maiúsculas
/// ("urgente" acha "Urgente"), para não criar quase-repetidas.
pub fn find_similar(name: &str) -> Option<Tag> {
    let wanted = name.to_lowercase();
    all().into_iter().find(|t| t.name.to_lowercase() == wanted)
}

/// Cor para uma etiqueta nova: a primeira da paleta entre as menos usadas
/// (contando também `extra`, etiquetas que ainda vão ser criadas).
pub fn next_color(extra: &[Tag]) -> Color {
    const PALETTE: [Color; 9] = [
        Color::Red,
        Color::Orange,
        Color::Yellow,
        Color::Green,
        Color::Blue,
        Color::Purple,
        Color::Gray,
        Color::Pink,
        Color::Teal,
    ];
    let defs = all();
    let uses = |c: Color| defs.iter().chain(extra).filter(|t| t.color == c).count();
    PALETTE.into_iter().min_by_key(|c| uses(*c)).unwrap_or(Color::None)
}

/// Põe etiquetas novas no fim da lista do usuário e grava.
pub fn add_defs(new: &[Tag]) {
    if new.is_empty() {
        return;
    }
    let mut defs = all();
    for tag in new {
        if !defs.iter().any(|t| t.name == tag.name) {
            defs.push(tag.clone());
        }
    }
    set_defs(defs);
}

/// Quem mostra a lista de etiquetas (a barra lateral) e precisa saber
/// quando ela muda. Devolve `false` para sair da lista.
type DefsListener = Box<dyn Fn() -> bool>;

thread_local! {
    static DEFS_LISTENERS: RefCell<Vec<DefsListener>> = const { RefCell::new(Vec::new()) };
}

/// Avisa quando a lista de etiquetas (nomes, cores, ordem) muda.
pub fn connect_defs_changed(f: impl Fn() -> bool + 'static) {
    DEFS_LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// Troca a lista do usuário (nomes, cores e ordem), grava e redesenha.
pub fn set_defs(defs: Vec<Tag>) {
    save_defs(&defs);
    // Avisa depois de guardar a lista nova (abaixo), fora de qualquer borrow.
    glib::idle_add_local_once(|| {
        let listeners = DEFS_LISTENERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
        let alive: Vec<DefsListener> = listeners.into_iter().filter(|f| f()).collect();
        DEFS_LISTENERS.with(|l| {
            let mut l = l.borrow_mut();
            let added = std::mem::take(&mut *l);
            *l = alive;
            l.extend(added);
        });
    });
    DEFS.with(|d| *d.borrow_mut() = Some(defs));
    // As cores das bolinhas já desenhadas podem ter mudado.
    DOTS_CACHE.with(|c| c.borrow_mut().clear());
    for window in gtk::Window::list_toplevels() {
        window.queue_draw();
    }
}

/// Nome aceitável para uma etiqueta: sem vírgula (é o separador no arquivo),
/// sem caracteres de controle e sem espaços nas pontas.
pub fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| *c != ',' && !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

// ----------------------------------------------------------------------
// Ler e gravar no arquivo
// ----------------------------------------------------------------------

/// Separa o valor do atributo em nomes (sem repetidos nem vazios).
pub fn parse(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let name = part.trim();
        if !name.is_empty() && !out.iter().any(|t| t == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// O GIO devolve atributos estendidos com bytes fora do ASCII escritos
/// como `\xHH` ("Ação" vira `A\xc3\xa7\xc3\xa3o`). Aqui volta ao texto.
fn unescape_gio(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'x') && i + 3 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 2..i + 4]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// O contrário de `unescape_gio`, no mesmo formato que o GIO usa.
fn escape_gio(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if !(32..=126).contains(&b) || b == b'\\' {
            out.push_str(&format!("\\x{b:02x}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Etiquetas de um item já listado (sem acessar o disco).
pub fn of_info(info: &gio::FileInfo) -> Vec<String> {
    info.attribute_string(GIO_ATTR)
        .map(|s| parse(&unescape_gio(&s)))
        .unwrap_or_default()
}

/// Guarda as etiquetas na `FileInfo` de um item já listado, para a tela
/// mostrar a mudança sem ler a pasta de novo.
pub fn set_on_info(info: &gio::FileInfo, tags: &[String]) {
    if tags.is_empty() {
        info.remove_attribute(GIO_ATTR);
    } else {
        info.set_attribute_string(GIO_ATTR, &escape_gio(&tags.join(",")));
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn c_attr() -> CString {
    CString::new(XATTR).expect("nome do atributo sem nulo")
}

/// Lê as etiquetas direto do disco.
pub fn read(path: &Path) -> io::Result<Vec<String>> {
    let p = c_path(path)?;
    let name = c_attr();
    loop {
        // SAFETY: ponteiros válidos; com tamanho 0 o kernel só informa o tamanho.
        let size = unsafe { libc::getxattr(p.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENODATA) => Ok(Vec::new()),
                _ => Err(err),
            };
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: `buf` tem `buf.len()` bytes.
        let n = unsafe {
            libc::getxattr(p.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ERANGE) => continue, // mudou entre as duas leituras
                Some(libc::ENODATA) => return Ok(Vec::new()),
                _ => return Err(err),
            }
        }
        buf.truncate(n as usize);
        return Ok(parse(&String::from_utf8_lossy(&buf)));
    }
}

/// Grava as etiquetas no disco (lista vazia apaga o atributo).
pub fn write(path: &Path, tags: &[String]) -> io::Result<()> {
    let p = c_path(path)?;
    let name = c_attr();
    if tags.is_empty() {
        // SAFETY: ponteiros válidos.
        let r = unsafe { libc::removexattr(p.as_ptr(), name.as_ptr()) };
        if r < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENODATA) {
                return Err(err);
            }
        }
        return Ok(());
    }
    let value = tags.join(",");
    // SAFETY: `value` tem `value.len()` bytes.
    let r = unsafe {
        libc::setxattr(p.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0)
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// O disco onde está `path` guarda atributos estendidos? (FAT, exFAT,
/// alguns NTFS e as montagens do gvfs não guardam.) Só lê, não grava nada.
fn supported(path: &Path) -> bool {
    let Ok(p) = c_path(path) else { return false };
    // SAFETY: com tamanho 0 o kernel só informa o tamanho da lista.
    let r = unsafe { libc::listxattr(p.as_ptr(), std::ptr::null_mut(), 0) };
    if r >= 0 {
        return true;
    }
    !matches!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ENOTSUP) | Some(libc::ENOSYS)
    )
}

/// Explica por que estes itens não podem receber etiquetas (`None` = podem).
pub fn why_not(items: &[Selected]) -> Option<&'static str> {
    items.iter().find_map(|item| why_not_file(&item.file))
}

/// O mesmo que `why_not`, para um item só.
pub fn why_not_file(file: &gio::File) -> Option<&'static str> {
    let Some(path) = file.path().filter(|_| file.is_native()) else {
        return Some(tr!("Este local não aceita etiquetas"));
    };
    let is_link = std::fs::symlink_metadata(&path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if is_link {
        return Some(tr!("Atalhos não aceitam etiquetas"));
    }
    if !supported(&path) {
        return Some(tr!("Este local não aceita etiquetas"));
    }
    None
}

fn error_text(err: &io::Error) -> String {
    match err.raw_os_error() {
        Some(libc::ENOTSUP) | Some(libc::ENOSYS) => tr!("Este local não aceita etiquetas").to_string(),
        Some(libc::EACCES) | Some(libc::EPERM) | Some(libc::EROFS) => {
            tr!("Você não tem permissão para mudar este item.").to_string()
        }
        Some(libc::ENOENT) => tr!("O item não existe mais.").to_string(),
        _ => err.to_string(),
    }
}

// ----------------------------------------------------------------------
// Mudar etiquetas (com desfazer)
// ----------------------------------------------------------------------

/// Uma mudança feita num item, para desfazer e refazer.
#[derive(Clone)]
pub struct Change {
    pub file: gio::File,
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// Liga ou desliga uma etiqueta nos itens: se todos já têm, tira de todos;
/// senão, põe nos que ainda não têm.
pub fn toggle(parent: Option<&gtk::Window>, items: &[Selected], tag: &str) {
    let all_have = items.iter().all(|s| of_info(&s.info).iter().any(|t| t == tag));
    change_all(parent, items, |tags| {
        if all_have {
            tags.retain(|t| t != tag);
        } else if !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_string());
        }
    });
}

/// Tira todas as etiquetas dos itens.
pub fn clear(parent: Option<&gtk::Window>, items: &[Selected]) {
    change_all(parent, items, |tags| tags.clear());
}

/// Nome da etiqueta na posição `n` da lista (1 a 7, para os atalhos).
pub fn nth_name(n: usize) -> Option<String> {
    all().into_iter().nth(n.checked_sub(1)?).map(|t| t.name)
}

/// Para atalhos e paleta (sem o menu, que já mostra o motivo): avisa se os
/// itens não aceitam etiquetas. Devolve `true` se pode seguir.
pub fn check_or_explain(parent: Option<&gtk::Window>, items: &[Selected]) -> bool {
    if items.is_empty() {
        return false;
    }
    match why_not(items) {
        None => true,
        Some(reason) => {
            util::show_error(parent, tr!("Não foi possível mudar as etiquetas"), reason);
            false
        }
    }
}

/// Aplica `edit` às etiquetas de cada item, grava e registra para desfazer.
pub fn change_all(parent: Option<&gtk::Window>, items: &[Selected], edit: impl Fn(&mut Vec<String>)) {
    let mut changes = Vec::new();
    let mut errors = Vec::new();
    for item in items {
        let Some(path) = item.file.path() else { continue };
        // Lê do disco: outro programa pode ter mudado depois da listagem.
        let before = read(&path).unwrap_or_else(|_| of_info(&item.info));
        let mut after = before.clone();
        edit(&mut after);
        if after == before {
            continue;
        }
        match write(&path, &after) {
            Ok(()) => {
                set_on_info(&item.info, &after);
                index_note(&path, &after);
                changes.push(Change { file: item.file.clone(), before, after });
            }
            Err(err) => errors.push(format!("{}: {}", util::file_name(&item.file), error_text(&err))),
        }
    }
    if !changes.is_empty() {
        let changed: Vec<(gio::File, Vec<String>)> =
            changes.iter().map(|c| (c.file.clone(), c.after.clone())).collect();
        undo::record(undo::Op::Tags(changes));
        notify(&changed);
    }
    show_errors(parent, &errors);
}

/// Grava as etiquetas guardadas numa mudança (`before` ao desfazer).
pub fn restore(parent: Option<&gtk::Window>, changes: &[Change], reverse: bool) {
    let mut errors = Vec::new();
    let mut changed = Vec::new();
    for change in changes {
        let Some(path) = change.file.path() else { continue };
        let tags = if reverse { &change.before } else { &change.after };
        match write(&path, tags) {
            Ok(()) => {
                index_note(&path, tags);
                changed.push((change.file.clone(), tags.clone()));
            }
            Err(err) => errors.push(format!("{}: {}", util::file_name(&change.file), error_text(&err))),
        }
    }
    notify(&changed);
    show_errors(parent, &errors);
}

fn show_errors(parent: Option<&gtk::Window>, errors: &[String]) {
    if errors.is_empty() {
        return;
    }
    let mut text = errors.iter().take(5).cloned().collect::<Vec<_>>().join("\n");
    if errors.len() > 5 {
        text.push_str(&format!("\n…(+{})", errors.len() - 5));
    }
    util::show_error(parent, tr!("Não foi possível mudar as etiquetas"), &text);
}

/// Quem mostra itens e precisa saber quando as etiquetas deles mudam.
/// Recebe o item e as etiquetas novas; devolve `false` para sair da lista
/// (a visualização foi fechada).
type Listener = Box<dyn Fn(&gio::File, &[String]) -> bool>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

/// Avisa quando o Colunas muda as etiquetas de um item. A visualização deve
/// guardar as etiquetas na linha e chamar `row_changed`: só redesenhar não
/// basta, porque o GTK guarda o tamanho medido de cada parte da linha, e a
/// bolinha nova sairia cortada no espaço antigo.
pub fn connect_changed(f: impl Fn(&gio::File, &[String]) -> bool + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn notify(changed: &[(gio::File, Vec<String>)]) {
    if changed.is_empty() {
        return;
    }
    // Tira a lista do lugar enquanto avisa (um aviso pode se inscrever de novo).
    let listeners = LISTENERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let alive: Vec<Listener> = listeners
        .into_iter()
        .filter(|f| changed.iter().fold(true, |keep, (file, tags)| f(file, tags) && keep))
        .collect();
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        let added = std::mem::take(&mut *l);
        *l = alive;
        l.extend(added);
    });
}

// ----------------------------------------------------------------------
// Índice dos itens etiquetados
// ----------------------------------------------------------------------

fn index_path() -> PathBuf {
    glib::user_data_dir().join("colunas").join("etiquetas.tsv")
}

thread_local! {
    static INDEX: RefCell<Option<HashMap<PathBuf, Vec<String>>>> = const { RefCell::new(None) };
    static INDEX_SAVE_SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// Formato: uma linha por item, "etiqueta1,etiqueta2<TAB>caminho".
fn load_index() -> HashMap<PathBuf, Vec<String>> {
    let Ok(text) = std::fs::read_to_string(index_path()) else { return HashMap::new() };
    text.lines()
        .filter_map(|line| {
            let (tags, path) = line.split_once('\t')?;
            let tags = parse(tags);
            (!tags.is_empty() && !path.is_empty()).then(|| (PathBuf::from(path), tags))
        })
        .collect()
}

fn with_index<R>(f: impl FnOnce(&mut HashMap<PathBuf, Vec<String>>) -> R) -> R {
    INDEX.with(|i| f(i.borrow_mut().get_or_insert_with(load_index)))
}

/// Grava o índice daqui a pouco (junta várias mudanças numa gravação só).
fn schedule_index_save() {
    if INDEX_SAVE_SCHEDULED.with(|s| s.replace(true)) {
        return;
    }
    glib::timeout_add_local_once(std::time::Duration::from_secs(2), || {
        INDEX_SAVE_SCHEDULED.with(|s| s.set(false));
        let text = with_index(|index| {
            let mut lines: Vec<String> = index
                .iter()
                .filter_map(|(path, tags)| {
                    let path = path.to_str()?;
                    (!path.contains('\n')).then(|| format!("{}\t{}", tags.join(","), path))
                })
                .collect();
            lines.sort();
            lines.join("\n")
        });
        let path = index_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    });
}

/// Anota as etiquetas de um item no índice (lista vazia tira o item).
pub fn index_note(path: &Path, tags: &[String]) {
    let changed = with_index(|index| {
        if tags.is_empty() {
            index.remove(path).is_some()
        } else {
            index.insert(path.to_path_buf(), tags.to_vec()).as_deref() != Some(tags)
        }
    });
    if changed {
        schedule_index_save();
    }
}

/// Acerta o índice com o conteúdo completo de uma pasta que acabou de ser
/// listada: `tagged` traz os itens com etiquetas (nome, etiquetas). Itens da
/// pasta que estavam no índice e não têm mais etiquetas (ou não existem
/// mais) saem dele.
pub fn index_reconcile(dir: &Path, tagged: Vec<(String, Vec<String>)>) {
    let changed = with_index(|index| {
        let mut changed = false;
        let before = index.len();
        let names: Vec<&str> = tagged.iter().map(|(n, _)| n.as_str()).collect();
        index.retain(|path, _| {
            path.parent() != Some(dir)
                || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| names.contains(&n))
        });
        changed |= index.len() != before;
        for (name, tags) in tagged {
            let old = index.insert(dir.join(name), tags.clone());
            changed |= old.as_ref() != Some(&tags);
        }
        changed
    });
    if changed {
        schedule_index_save();
    }
}

/// Itens conhecidos (no índice) com a etiqueta `name`. Podem estar
/// atrasados: confira no disco antes de mostrar.
pub fn indexed_with(name: &str) -> Vec<PathBuf> {
    with_index(|index| {
        index
            .iter()
            .filter(|(_, tags)| tags.iter().any(|t| t == name))
            .map(|(path, _)| path.clone())
            .collect()
    })
}

/// Põe a etiqueta nos itens (sem tirar de quem já tem), por exemplo ao
/// arrastar arquivos para ela na barra lateral.
pub fn add_to(parent: Option<&gtk::Window>, files: &[gio::File], name: &str) {
    let items: Vec<Selected> = files.iter().map(selected_for).collect();
    if !check_or_explain(parent, &items) {
        return;
    }
    change_all(parent, &items, |tags| {
        if !tags.iter().any(|t| t == name) {
            tags.push(name.to_string());
        }
    });
}

/// Monta um `Selected` para um item avulso (fora das listas).
pub fn selected_for(file: &gio::File) -> Selected {
    let info = file
        .query_info(GIO_ATTR, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .unwrap_or_else(|_| gio::FileInfo::new());
    Selected::new(file.clone(), info)
}

/// Quantos itens conhecidos (no índice) têm cada etiqueta.
pub fn index_counts() -> HashMap<String, usize> {
    with_index(|index| {
        let mut counts = HashMap::new();
        for tags in index.values() {
            for name in tags {
                *counts.entry(name.clone()).or_insert(0) += 1;
            }
        }
        counts
    })
}

/// Troca o nome de uma etiqueta em todos os itens conhecidos (os do índice).
/// Se o item já tinha `new`, as duas viram uma só. Devolve os erros.
pub fn rename_everywhere(old: &str, new: &str) -> Vec<String> {
    rewrite_everywhere(old, |tags| {
        let had_new = tags.iter().any(|t| t == new);
        if had_new {
            tags.retain(|t| t != old);
        } else {
            for t in tags.iter_mut() {
                if t == old {
                    *t = new.to_string();
                }
            }
        }
    })
}

/// Tira uma etiqueta de todos os itens conhecidos. Devolve os erros.
pub fn remove_everywhere(name: &str) -> Vec<String> {
    rewrite_everywhere(name, |tags| tags.retain(|t| t != name))
}

/// Aplica `edit` nos itens do índice que têm a etiqueta `name`, conferindo
/// no disco (o índice pode estar atrasado). Itens que não existem mais
/// saem do índice.
fn rewrite_everywhere(name: &str, edit: impl Fn(&mut Vec<String>)) -> Vec<String> {
    let paths: Vec<PathBuf> = with_index(|index| {
        index
            .iter()
            .filter(|(_, tags)| tags.iter().any(|t| t == name))
            .map(|(path, _)| path.clone())
            .collect()
    });
    let mut changed = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let before = match read(&path) {
            Ok(tags) => tags,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                index_note(&path, &[]);
                continue;
            }
            Err(err) => {
                errors.push(format!("{}: {}", path.display(), error_text(&err)));
                continue;
            }
        };
        let mut after = before.clone();
        edit(&mut after);
        if after == before {
            index_note(&path, &before);
            continue;
        }
        match write(&path, &after) {
            Ok(()) => {
                index_note(&path, &after);
                changed.push((gio::File::for_path(&path), after));
            }
            Err(err) => errors.push(format!("{}: {}", path.display(), error_text(&err))),
        }
    }
    notify(&changed);
    errors
}

/// Etiquetas achadas nos itens conhecidos que não estão na lista do usuário
/// (vindas do Dolphin ou de outro computador), em ordem alfabética.
pub fn unknown_names() -> Vec<String> {
    let defs = all();
    let mut names: Vec<String> = index_counts()
        .into_keys()
        .filter(|n| !defs.iter().any(|t| &t.name == n))
        .collect();
    names.sort_by(|a, b| util::natural_cmp(a, b));
    names
}

/// Mostra os erros de uma operação em vários itens (no máximo 5 linhas).
pub fn report_errors(parent: Option<&gtk::Window>, errors: &[String]) {
    show_errors(parent, errors);
}

// ----------------------------------------------------------------------
// Desenho: bolinhas ao lado do nome
// ----------------------------------------------------------------------

/// Diâmetro das bolinhas ao lado do nome (em pixels lógicos).
const DOT: f64 = 10.0;
/// Distância entre o começo de uma bolinha e o da seguinte (se sobrepõem).
const DOT_STEP: f64 = 7.0;

thread_local! {
    static DOTS_CACHE: RefCell<HashMap<(String, i32), Option<cairo::Surface>>> = RefCell::new(HashMap::new());
}

/// As etiquetas na ordem da lista do usuário (as desconhecidas por último).
pub fn ordered(tags: &[String]) -> Vec<(String, Color)> {
    let defs = all();
    let mut out: Vec<(usize, String, Color)> = tags
        .iter()
        .map(|name| match defs.iter().position(|t| &t.name == name) {
            Some(i) => (i, name.clone(), defs[i].color),
            None => (usize::MAX, name.clone(), Color::None),
        })
        .collect();
    out.sort_by_key(|(i, _, _)| *i);
    out.into_iter().map(|(_, n, c)| (n, c)).collect()
}

/// Desenha uma bolinha cheia (ou só o contorno, para etiquetas sem cor).
fn draw_dot(cr: &cairo::Context, cx: f64, cy: f64, radius: f64, color: Color, outline: (f64, f64, f64)) {
    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
    match color.rgb() {
        Some((r, g, b)) => {
            cr.set_source_rgb(r, g, b);
            let _ = cr.fill_preserve();
            // Borda um pouco mais escura: separa bolinhas sobrepostas.
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
        None => {
            let (r, g, b) = outline;
            cr.set_source_rgba(r, g, b, 0.2);
            let _ = cr.fill_preserve();
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }
    }
}

/// Imagem com as bolinhas das etiquetas de um item (até 3), já na escala da
/// tela. `None` quando o item não tem etiquetas.
pub fn dots(info: &gio::FileInfo, scale: i32) -> Option<cairo::Surface> {
    let tags = of_info(info);
    if tags.is_empty() {
        return None;
    }
    let key = (tags.join(","), scale);
    if let Some(cached) = DOTS_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return cached;
    }
    let shown: Vec<(String, Color)> = ordered(&tags).into_iter().take(MAX_DOTS).collect();
    let n = shown.len() as f64;
    let width = DOT + DOT_STEP * (n - 1.0) + 2.0;
    let height = DOT + 2.0;
    let surface = cairo::ImageSurface::create(
        cairo::Format::ARgb32,
        (width * scale as f64).ceil() as i32,
        (height * scale as f64).ceil() as i32,
    )
    .ok()
    .and_then(|s| {
        s.set_device_scale(scale as f64, scale as f64);
        let cr = cairo::Context::new(&s).ok()?;
        // Desenha da direita para a esquerda: a primeira fica por cima.
        for (i, (_, color)) in shown.iter().enumerate().rev() {
            let cx = 1.0 + DOT / 2.0 + DOT_STEP * i as f64;
            draw_dot(&cr, cx, height / 2.0, DOT / 2.0, *color, (0.55, 0.55, 0.58));
        }
        drop(cr);
        Some((*s).clone())
    });
    DOTS_CACHE.with(|c| c.borrow_mut().insert(key, surface.clone()));
    surface
}

/// Uma bolinha só, do tamanho pedido (para ícones, como na paleta).
pub fn dot_surface(color: Color, size: i32, scale: i32, outline: (f64, f64, f64)) -> Option<cairo::Surface> {
    let s = cairo::ImageSurface::create(cairo::Format::ARgb32, size * scale, size * scale).ok()?;
    s.set_device_scale(scale as f64, scale as f64);
    let cr = cairo::Context::new(&s).ok()?;
    let half = size as f64 / 2.0;
    draw_dot(&cr, half, half, half - 2.0, color, outline);
    drop(cr);
    Some((*s).clone())
}

/// Liga um renderizador de bolinhas: chame no "cell data func" da linha.
pub fn set_cell_dots(cell: &gtk::CellRenderer, info: Option<&gio::FileInfo>, scale: i32) {
    let surface = info.and_then(|i| dots(i, scale));
    cell.set_property("surface", surface.as_ref());
}

/// Margem de cada lado das bolinhas.
const DOTS_PAD: i32 = 2;

/// Altura da fileira de bolinhas (a imagem de `dots`).
pub const DOTS_HEIGHT: i32 = (DOT + 2.0) as i32;

/// Largura que as bolinhas de um item ocupam, com as margens (0 sem etiquetas).
pub fn dots_width(info: &gio::FileInfo) -> i32 {
    let n = of_info(info).len().min(MAX_DOTS);
    if n == 0 {
        return 0;
    }
    (DOT + DOT_STEP * (n as f64 - 1.0) + 2.0).ceil() as i32 + 2 * DOTS_PAD
}

/// Cria o renderizador das bolinhas (vai logo depois do nome).
///
/// `fixed`: nas listas (Colunas e Lista) a largura é fixa e igual para todas
/// as linhas, ajustada com `set_dots_width` conforme os itens. Essas listas
/// usam "altura fixa" (rápidas em pastas enormes) e por isso o GTK não mede
/// de novo uma linha que mudou: com a largura medida numa pasta sem
/// etiquetas, a bolinha nova sairia cortada. Na grade (Ícones e Galeria) o
/// tamanho também é fixo, ajustado pela visão (ver `DOTS_HEIGHT`).
pub fn dots_renderer(fixed: bool) -> gtk::CellRendererPixbuf {
    let cell = gtk::CellRendererPixbuf::new();
    cell.set_padding(DOTS_PAD, 0);
    if fixed {
        cell.set_fixed_size(0, -1);
    }
    cell
}

/// Muda a largura das bolinhas numa lista; devolve `true` se mudou (aí é
/// preciso chamar `queue_resize` na coluna da lista, para o GTK medir de novo).
pub fn set_dots_width(cell: &gtk::CellRendererPixbuf, width: i32) -> bool {
    let (current, _) = cell.fixed_size();
    if current == width {
        return false;
    }
    cell.set_fixed_size(width, -1);
    true
}

// ----------------------------------------------------------------------
// Fileira de bolinhas no menu de contexto
// ----------------------------------------------------------------------

/// Diâmetro das bolinhas do menu e o espaço entre elas.
const MENU_DOT: f64 = 16.0;
const MENU_GAP: f64 = 6.0;

/// Item de menu com as primeiras etiquetas como bolinhas clicáveis:
/// clicar liga ou desliga a etiqueta nos itens selecionados. Passar o mouse
/// mostra o nome. A bolinha tem ✓ se todos os itens têm a etiqueta e – se
/// só alguns têm.
pub fn menu_row(items: Vec<Selected>) -> Option<gtk::MenuItem> {
    let tags: Vec<Tag> = all().into_iter().take(MENU_TAGS).collect();
    if tags.is_empty() || items.is_empty() {
        return None;
    }
    // Quantos itens têm cada etiqueta.
    let counts: Vec<usize> = tags
        .iter()
        .map(|t| items.iter().filter(|s| of_info(&s.info).contains(&t.name)).count())
        .collect();
    let total = items.len();
    let blocked = why_not(&items);

    let item = gtk::MenuItem::new();
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let area = gtk::DrawingArea::new();
    let n = tags.len() as f64;
    let pad = 3.0; // espaço para o anel de destaque
    let width = n * MENU_DOT + (n - 1.0) * MENU_GAP + 2.0 * pad;
    area.set_size_request(width.ceil() as i32, (MENU_DOT + 2.0 * pad).ceil() as i32);
    area.set_valign(gtk::Align::Center);
    let default_text = blocked.unwrap_or(tr!("Etiquetas"));
    let label = gtk::Label::new(Some(default_text));
    label.style_context().add_class("dim-label");
    label.set_xalign(0.0);
    hbox.pack_start(&area, false, false, 0);
    hbox.pack_start(&label, true, true, 0);
    item.add(&hbox);
    item.show_all();

    if blocked.is_some() {
        item.set_sensitive(false);
    }

    let hover: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let center_x = move |i: usize| pad + MENU_DOT / 2.0 + i as f64 * (MENU_DOT + MENU_GAP);

    {
        let tags = tags.clone();
        let hover = hover.clone();
        area.connect_draw(move |area, cr| {
            let ctx = area.style_context();
            let fg = ctx.color(area.state_flags());
            let fg = (fg.red(), fg.green(), fg.blue());
            let cy = area.allocated_height() as f64 / 2.0;
            let alpha = if blocked.is_some() { 0.4 } else { 1.0 };
            cr.push_group();
            for (i, tag) in tags.iter().enumerate() {
                let cx = center_x(i);
                if hover.get() == Some(i) {
                    cr.arc(cx, cy, MENU_DOT / 2.0 + 2.0, 0.0, std::f64::consts::TAU);
                    cr.set_source_rgb(fg.0, fg.1, fg.2);
                    cr.set_line_width(1.5);
                    let _ = cr.stroke();
                }
                draw_dot(cr, cx, cy, MENU_DOT / 2.0 - 1.0, tag.color, fg);
                // Marca: ✓ (todos) ou – (alguns), clara ou escura conforme a cor.
                let mark = match counts[i] {
                    0 => continue,
                    c if c == total => '✓',
                    _ => '–',
                };
                let (r, g, b) = match tag.color.rgb() {
                    Some((r, g, b)) if 0.299 * r + 0.587 * g + 0.114 * b > 0.6 => (0.15, 0.15, 0.15),
                    Some(_) => (1.0, 1.0, 1.0),
                    None => fg,
                };
                cr.set_source_rgb(r, g, b);
                cr.set_line_width(2.0);
                cr.set_line_cap(cairo::LineCap::Round);
                cr.set_line_join(cairo::LineJoin::Round);
                if mark == '✓' {
                    cr.move_to(cx - 3.5, cy + 0.2);
                    cr.line_to(cx - 1.0, cy + 2.8);
                    cr.line_to(cx + 3.8, cy - 2.6);
                } else {
                    cr.move_to(cx - 3.5, cy);
                    cr.line_to(cx + 3.5, cy);
                }
                let _ = cr.stroke();
            }
            let _ = cr.pop_group_to_source();
            let _ = cr.paint_with_alpha(alpha);
            glib::Propagation::Proceed
        });
    }

    // Qual bolinha está sob o ponteiro (coordenadas do item de menu).
    let hit = {
        let area = area.clone();
        let item = item.clone();
        let count = tags.len();
        move |x: f64, y: f64| -> Option<usize> {
            let (ox, oy) = area.translate_coordinates(&item, 0, 0)?;
            let (x, y) = (x - ox as f64, y - oy as f64);
            let h = area.allocated_height() as f64;
            if y < 0.0 || y > h {
                return None;
            }
            (0..count).find(|&i| (x - center_x(i)).abs() <= (MENU_DOT + MENU_GAP) / 2.0)
        }
    };

    item.add_events(gdk::EventMask::POINTER_MOTION_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
    {
        let hit = hit.clone();
        let hover = hover.clone();
        let area = area.clone();
        let label = label.clone();
        let names: Vec<String> = tags.iter().map(|t| t.name.clone()).collect();
        item.connect_motion_notify_event(move |_, event| {
            let (x, y) = event.position();
            let now = hit(x, y);
            if hover.replace(now) != now {
                area.queue_draw();
                match now {
                    // Nome e atalho ("Vermelho   Ctrl+Alt+1").
                    Some(i) => {
                        let (key, mods) = gtk::accelerator_parse(&format!("<Control><Alt>{}", i + 1));
                        let accel = gtk::accelerator_get_label(key, mods).unwrap_or_default();
                        label.set_text(&format!("{}   {}", names[i], accel));
                    }
                    None => label.set_text(default_text),
                }
            }
            glib::Propagation::Proceed
        });
    }
    {
        let hover = hover.clone();
        let area = area.clone();
        let label = label.clone();
        item.connect_leave_notify_event(move |_, _| {
            if hover.replace(None).is_some() {
                area.queue_draw();
                label.set_text(default_text);
            }
            glib::Propagation::Proceed
        });
    }
    {
        let names: Vec<String> = tags.iter().map(|t| t.name.clone()).collect();
        item.connect_button_release_event(move |item, event| {
            let (x, y) = event.position();
            let Some(i) = hit(x, y) else {
                // Fora das bolinhas: o menu continua aberto.
                return glib::Propagation::Stop;
            };
            let parent = item
                .parent()
                .and_then(|m| m.downcast::<gtk::Menu>().ok())
                .and_then(|m| m.attach_widget())
                .and_then(|w| w.toplevel())
                .and_then(|w| w.downcast::<gtk::Window>().ok());
            let items = items.clone();
            let name = names[i].clone();
            // Depois que o menu fechar (uma mensagem de erro não pode abrir
            // enquanto o menu segura o mouse).
            glib::idle_add_local_once(move || toggle(parent.as_ref(), &items, &name));
            glib::Propagation::Proceed
        });
    }
    Some(item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separa_e_limpa_os_nomes() {
        assert_eq!(parse("a, b,,a , c "), vec!["a", "b", "c"]);
        assert!(parse("").is_empty());
        assert_eq!(clean_name("  Pro,jeto\tX "), "ProjetoX");
    }

    #[test]
    fn escape_do_gio_ida_e_volta() {
        let s = "Ação,Projeto \\ 1";
        assert_eq!(unescape_gio(&escape_gio(s)), s);
        assert_eq!(unescape_gio("A\\xc3\\xa7\\xc3\\xa3o"), "Ação");
        // Barra que não é escape fica como está.
        assert_eq!(unescape_gio("a\\xz"), "a\\xz");
    }

    #[test]
    fn grava_le_e_o_gio_enxerga() {
        let dir = std::env::temp_dir().join(format!("colunas-tags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("arquivo.txt");
        std::fs::write(&file, "x").unwrap();
        if !supported(&file) || write(&file, &["teste".into()]).is_err() {
            // Disco sem atributos estendidos: nada a testar aqui.
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let tags = vec!["Urgente".to_string(), "Ação".to_string()];
        write(&file, &tags).unwrap();
        assert_eq!(read(&file).unwrap(), tags);
        // O GIO (usado na listagem) lê o mesmo atributo.
        let info = gio::File::for_path(&file)
            .query_info(GIO_ATTR, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .unwrap();
        assert_eq!(of_info(&info), tags);
        // Lista vazia apaga o atributo; apagar de novo não é erro.
        write(&file, &[]).unwrap();
        assert!(read(&file).unwrap().is_empty());
        write(&file, &[]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
