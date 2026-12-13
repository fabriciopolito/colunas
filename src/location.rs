//! Que tipo de item (ou de pasta) é este e o que se pode fazer com ele.
//!
//! É a fonte única dessa decisão: o menu de contexto, os atalhos de teclado,
//! a barra de menus e a paleta de comandos consultam esta mesma regra, e o
//! motor das operações (`file_ops`, `admin`) tem uma trava final para os
//! itens protegidos.
//!
//! O padrão é seguro: um esquema ou tipo desconhecido só pode ser aberto,
//! copiado e consultado; nada que apague, mova ou renomeie.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use gtk::gio;
use gtk::prelude::*;

use crate::file_ops::TransferKind;
use crate::item_view::Selected;

/// O tipo de um item selecionado.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// Arquivo ou pasta comum deste computador.
    Local,
    /// "/", as pastas principais do sistema ("/usr", "/home"...), a pasta
    /// pessoal e discos montados (ou pastas que contêm um disco montado).
    Protected,
    /// Servidor ou aparelho (smb, sftp, ftp, WebDAV, celular, câmera...).
    Remote,
    /// Item dentro da Lixeira.
    TrashItem,
    /// Item de dentro de uma pasta que está na Lixeira: o GVfs não deixa
    /// excluí-lo sozinho nem sabe para onde ele voltaria.
    TrashInner,
    /// Item listado em "Recentes": uma referência ao arquivo verdadeiro.
    Recent,
    /// Disco, volume ou local da rede (computer:///, network:///, itens
    /// "montáveis" e atalhos do GVfs): não é um arquivo.
    Virtual,
    /// Arquivo aberto por admin:// (tudo como root).
    Admin,
    /// Esquema que o Colunas não conhece.
    Unknown,
}

/// O tipo da pasta aberta (onde colar e criar itens).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Folder {
    Local,
    Remote,
    Trash,
    Recent,
    Virtual,
    Admin,
    Unknown,
}

/// Operações que dependem do tipo do item ou da pasta.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Open,
    OpenWith,
    Copy,
    CopyPath,
    Properties,
    /// Adicionar à Prateleira.
    Shelf,
    /// Comparar e achar duplicados (só leitura).
    Compare,
    Cut,
    Rename,
    Trash,
    Delete,
    /// "Colocar de volta" (Lixeira).
    Restore,
    Duplicate,
    Compress,
    Extract,
    Tags,
    /// Ocultar / deixar de ocultar (arquivo ".hidden").
    Hide,
    OpenTerminal,
    /// "Nova pasta em …" / "Novo arquivo em …" dentro da pasta selecionada.
    NewInside,
    /// "Nova pasta com seleção": cria a pasta e move os itens para ela.
    MoveToNewFolder,
    /// Criar um atalho (link simbólico) apontando para o item.
    Link,
    Paste,
    NewFolder,
    NewFile,
    /// Montar, desmontar e ejetar um disco ou volume (só itens de computer:///).
    Mount,
    Unmount,
    Eject,
    /// "Remover da lista de recentes": tira o item da lista, nunca o arquivo.
    ForgetRecent,
    /// "Abrir local do item": a pasta onde o arquivo verdadeiro está.
    RevealLocation,
    /// Mudar as permissões (janela de Propriedades).
    Permissions,
}

/// Esquemas de servidores e aparelhos (o GVfs cuida da conexão).
const REMOTE_SCHEMES: &[&str] = &[
    "smb", "sftp", "ssh", "ftp", "ftps", "ftpis", "dav", "davs", "dav+sd", "davs+sd", "nfs", "afp",
    "mtp", "gphoto2", "afc", "google-drive", "onedrive",
];

/// Classifica um item a partir dos fatos sobre ele.
/// - `scheme`: esquema do arquivo (em "Recentes", o do arquivo verdadeiro);
/// - `listed_scheme`: esquema do item como aparece na lista (recent://...);
/// - `protected`: o caminho é protegido (ver `is_protected_path`).
pub fn classify(scheme: &str, listed_scheme: &str, kind: gio::FileType, protected: bool) -> Class {
    if listed_scheme == "recent" || scheme == "recent" {
        return Class::Recent;
    }
    if scheme == "trash" {
        return Class::TrashItem;
    }
    if matches!(kind, gio::FileType::Mountable | gio::FileType::Shortcut)
        || matches!(scheme, "computer" | "network")
    {
        return Class::Virtual;
    }
    if scheme == "admin" {
        return Class::Admin;
    }
    if protected {
        return Class::Protected;
    }
    if scheme == "file" {
        return Class::Local;
    }
    if REMOTE_SCHEMES.contains(&scheme) {
        return Class::Remote;
    }
    Class::Unknown
}

/// Classifica a pasta aberta pelo esquema dela.
pub fn folder_class(scheme: &str) -> Folder {
    match scheme {
        "file" => Folder::Local,
        "trash" => Folder::Trash,
        "recent" => Folder::Recent,
        "computer" | "network" => Folder::Virtual,
        "admin" => Folder::Admin,
        s if REMOTE_SCHEMES.contains(&s) => Folder::Remote,
        _ => Folder::Unknown,
    }
}

/// O que um item deste tipo permite.
pub fn item_allows(class: Class, op: Op) -> bool {
    use Op::*;
    // Só ler: valem para quase tudo.
    let read_only = matches!(op, Open | OpenWith | Copy | CopyPath | Properties | Compare);
    // Montar, desmontar e ejetar: só discos e volumes.
    if matches!(op, Mount | Unmount | Eject) {
        return class == Class::Virtual;
    }
    // Remover da lista e abrir o local: só itens de Recentes.
    if matches!(op, ForgetRecent | RevealLocation) {
        return class == Class::Recent;
    }
    match class {
        Class::Local => op != Restore,
        Class::Protected => read_only || matches!(op, Shelf | OpenTerminal | NewInside | Link | Permissions),
        // Servidores e aparelhos (sftp, smb, ftp...) não têm Lixeira: só
        // "Excluir permanentemente".
        Class::Remote => !matches!(op, Restore | Tags | Hide | Trash),
        Class::TrashItem => read_only || matches!(op, Delete | Restore),
        Class::TrashInner => read_only,
        Class::Recent => read_only || op == Shelf,
        Class::Virtual => matches!(op, Open | CopyPath | Properties),
        Class::Admin => read_only,
        Class::Unknown => matches!(op, Open | OpenWith | Copy | CopyPath | Properties),
    }
}

/// O que a pasta aberta permite (colar, criar, terminal...).
pub fn folder_allows(folder: Folder, op: Op) -> bool {
    match op {
        Op::CopyPath | Op::Properties => true,
        _ => matches!(folder, Folder::Local | Folder::Remote),
    }
}

/// Por que a operação foi recusada.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    Item(Class),
    Folder(Folder),
    /// Não há pasta aberta (resultados da busca, itens de uma etiqueta):
    /// não há onde colar, criar ou abrir o terminal.
    NoFolder,
}

/// A seleção e a pasta, já classificadas.
#[derive(Clone)]
pub struct Context {
    /// Tipo de cada item e se é uma pasta.
    items: Vec<(Class, bool)>,
    folder: Option<Folder>,
}

impl Context {
    pub fn new(selection: &[Selected], folder: Option<&gio::File>) -> Self {
        let mounts = current_mounts();
        let items = selection.iter().map(|s| (class_of(s, &mounts), s.is_dir())).collect();
        let folder = folder.map(|f| folder_class(&scheme(f)));
        Context { items, folder }
    }

    /// Arquivos sem mais informações (ex.: arrastados de outro programa):
    /// classificados pelo esquema e pelo caminho.
    pub fn for_files(files: &[gio::File]) -> Self {
        let mounts = current_mounts();
        let items = files
            .iter()
            .map(|f| {
                let s = scheme(f);
                let class = classify(&s, &s, gio::FileType::Unknown, is_protected_file(f, &mounts));
                (inside_trash(class, f), false)
            })
            .collect();
        Context { items, folder: None }
    }

    /// O que estes itens deixam fazer ao serem arrastados.
    pub fn drag_rights(&self) -> DragRights {
        let any = !self.items.is_empty();
        DragRights {
            copy: any && self.allows(Op::Copy),
            move_: any && self.allows(Op::Cut),
            link: any && self.allows(Op::Link),
        }
    }

    /// Para os testes: tipos já conhecidos.
    #[cfg(test)]
    fn of(items: Vec<(Class, bool)>, folder: Option<Folder>) -> Self {
        Context { items, folder }
    }

    pub fn allows(&self, op: Op) -> bool {
        self.refusal(op).is_none()
    }

    /// `None` se pode; senão, o motivo. Sem itens selecionados, as
    /// operações sobre itens não são recusadas aqui (não há o que fazer).
    /// Sem pasta aberta (busca, etiqueta), as operações que agem na pasta
    /// são recusadas: não há pasta onde agir.
    pub fn refusal(&self, op: Op) -> Option<Refusal> {
        let items = || {
            self.items
                .iter()
                .find(|(class, _)| !item_allows(*class, op))
                .map(|(class, _)| Refusal::Item(*class))
        };
        let folder = |op: Op| match self.folder {
            None => Some(Refusal::NoFolder),
            Some(f) => (!folder_allows(f, op)).then_some(Refusal::Folder(f)),
        };
        match op {
            Op::Paste | Op::NewFolder | Op::NewFile => folder(op),
            Op::MoveToNewFolder => items().or_else(|| folder(Op::NewFolder)),
            // Uma pasta selecionada: vale ela; senão, a pasta aberta.
            Op::OpenTerminal => match self.items.as_slice() {
                [(_, true)] => items(),
                _ => folder(op),
            },
            // Sem itens, comparar, copiar o caminho e as propriedades são
            // da pasta aberta.
            Op::Compare | Op::CopyPath | Op::Properties if self.items.is_empty() => folder(op),
            _ => items(),
        }
    }
}

/// O que os itens arrastados permitem.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DragRights {
    pub copy: bool,
    pub move_: bool,
    pub link: bool,
}

impl DragRights {
    pub fn allows(&self, kind: TransferKind) -> bool {
        match kind {
            TransferKind::Copy => self.copy,
            TransferKind::Move => self.move_,
            TransferKind::Link => self.link,
        }
    }
}

/// O que fazer ao soltar. `wanted`: o pedido por tecla (Ctrl copia, Shift
/// move, Ctrl+Shift cria atalho); `None` = o padrão, que é mover no mesmo
/// disco e copiar para outro. Um pedido por tecla que não vale é recusado
/// (`None`); o padrão "mover" que não vale vira "copiar".
pub fn drag_decision(wanted: Option<TransferKind>, same_disk: bool, rights: DragRights) -> Option<TransferKind> {
    match wanted {
        Some(kind) => rights.allows(kind).then_some(kind),
        None if same_disk && rights.move_ => Some(TransferKind::Move),
        None => rights.copy.then_some(TransferKind::Copy),
    }
}

/// A pasta aceita receber itens (colar, soltar)? `None` = aceita.
pub fn drop_refusal(dir: &gio::File) -> Option<Refusal> {
    let folder = folder_class(&scheme(dir));
    (!folder_allows(folder, Op::Paste)).then_some(Refusal::Folder(folder))
}

/// Como `reason`, mas sabendo qual operação foi recusada: "Mover para a
/// Lixeira" num servidor ganha uma explicação própria.
pub fn reason_for(refusal: Refusal, op: Op) -> String {
    match (refusal, op) {
        (Refusal::Item(Class::Remote), Op::Trash) => tr!(
            "Este local não tem Lixeira. Para apagar, use Excluir permanentemente{}.",
            crate::keymap::hint("win.delete")
        ),
        _ => reason(refusal).to_string(),
    }
}

/// Explicação para o usuário de por que a operação não está disponível.
pub fn reason(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Item(Class::Recent) => tr!(
            "Em Recentes, cada item é só uma referência ao arquivo verdadeiro. \
             Para mudar o arquivo, abra a pasta onde ele está."
        ),
        Refusal::Item(Class::TrashItem) => {
            tr!("Na Lixeira só é possível colocar os itens de volta ou excluí-los permanentemente.")
        }
        Refusal::Item(Class::TrashInner) => tr!(
            "Este item está dentro de uma pasta que foi para a Lixeira. \
             Coloque de volta ou exclua a pasta inteira."
        ),
        Refusal::Item(Class::Virtual) => {
            tr!("Este item representa um disco ou um local da rede, não um arquivo.")
        }
        Refusal::Item(Class::Protected) => tr!(
            "Por segurança, o Colunas não move, não renomeia e não exclui a raiz do sistema, \
             as pastas principais do sistema, a sua pasta pessoal nem discos montados."
        ),
        Refusal::Item(Class::Admin) => tr!(
            "Em admin:// o Colunas só permite abrir e copiar. Para mudar arquivos do sistema, \
             use a pasta normal: o Colunas pede a senha quando precisa."
        ),
        Refusal::Item(Class::Remote) => tr!("Este local não aceita esta operação."),
        Refusal::Item(Class::Unknown) | Refusal::Folder(Folder::Unknown) => {
            tr!("O Colunas não conhece este tipo de local e, por segurança, não altera nada nele.")
        }
        Refusal::Item(Class::Local) | Refusal::Folder(_) => {
            tr!("Não é possível criar nem colar itens neste local.")
        }
        Refusal::NoFolder => tr!(
            "Os resultados da busca e os itens de uma etiqueta não estão numa pasta só. \
             Abra uma pasta para criar, colar ou ver as informações dela."
        ),
    }
}

fn scheme(file: &gio::File) -> String {
    file.uri_scheme().map(|s| s.to_string()).unwrap_or_default()
}

/// Por que `op` não vale para este arquivo (classificado só pelo endereço e
/// pelo tipo, como na janela de Propriedades); `None` se vale.
pub fn file_refusal(file: &gio::File, kind: gio::FileType, op: Op) -> Option<Refusal> {
    let s = scheme(file);
    let class = classify(&s, &s, kind, is_protected_file(file, &current_mounts()));
    let class = inside_trash(class, file);
    (!item_allows(class, op)).then_some(Refusal::Item(class))
}

/// Tipo de um item selecionado.
pub fn class_of(item: &Selected, mounts: &[MountPoint]) -> Class {
    let protected = is_protected_file(&item.file, mounts);
    let class = classify(&scheme(&item.file), &scheme(&item.listed), item.info.file_type(), protected);
    inside_trash(class, &item.file)
}

/// Um item da Lixeira que está dentro de uma pasta da Lixeira vira `TrashInner`.
fn inside_trash(class: Class, file: &gio::File) -> Class {
    if class == Class::TrashItem && is_inside_trashed_folder(&file.uri()) {
        Class::TrashInner
    } else {
        class
    }
}

/// "trash:///pasta/item" (dentro de uma pasta) e não "trash:///item".
pub fn is_inside_trashed_folder(uri: &str) -> bool {
    uri.strip_prefix("trash:")
        .map(|rest| rest.trim_matches('/').contains('/'))
        .unwrap_or(false)
}

// ----------------------------------------------------------------------
// Caminhos protegidos
// ----------------------------------------------------------------------

/// Um ponto de montagem, como em /proc/self/mounts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountPoint {
    /// O que foi montado ("/dev/sda1", "tmpfs"...).
    pub device: String,
    pub dir: PathBuf,
    pub fstype: String,
}

/// Lê /proc/self/mounts ("dispositivo pasta tipo opções 0 0"). Espaços e
/// outros caracteres especiais no caminho vêm como \040, \011...
pub fn parse_mounts(text: &[u8]) -> Vec<MountPoint> {
    text.split(|&b| b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|&b| b == b' ');
            let device = fields.next()?;
            let dir = fields.next().filter(|d| !d.is_empty())?;
            let fstype = fields.next()?;
            Some(MountPoint {
                device: String::from_utf8_lossy(&unescape_octal(device)).to_string(),
                dir: PathBuf::from(OsString::from_vec(unescape_octal(dir))),
                fstype: String::from_utf8_lossy(fstype).to_string(),
            })
        })
        .collect()
}

fn unescape_octal(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' && i + 3 < s.len() &&s[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let n = s[i + 1..i + 4].iter().fold(0u32, |acc, c| acc * 8 + (c - b'0') as u32);
            if n <= 0xff {
                out.push(n as u8);
                i += 4;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

/// Pontos de montagem atuais (vazio se não der para ler).
pub fn current_mounts() -> Vec<MountPoint> {
    std::fs::read("/proc/self/mounts").map(|t| parse_mounts(&t)).unwrap_or_default()
}

/// O caminho é protegido contra mover, renomear e excluir?
/// - "/" e tudo o que está direto nela ("/usr", "/home", "/etc"...);
/// - a pasta pessoal;
/// - um ponto de montagem ou uma pasta que contém um (excluir ou mover a
///   pasta levaria junto o conteúdo do disco montado);
/// - a raiz de um local do GVfs vista pelo FUSE (/run/user/…/gvfs/…).
pub fn is_protected_path(path: &Path, homes: &[PathBuf], mounts: &[MountPoint]) -> bool {
    match path.parent() {
        None => return true, // "/"
        Some(parent) if parent == Path::new("/") => return true,
        _ => {}
    }
    if homes.iter().any(|h| h == path) {
        return true;
    }
    mounts.iter().any(|m| {
        m.dir.starts_with(path)
            || (m.fstype.starts_with("fuse.gvfsd-fuse") && path.parent() == Some(m.dir.as_path()))
    })
}

/// O mesmo para um arquivo: confere o caminho como está e com as pastas de
/// cima resolvidas (um atalho no meio do caminho pode levar a um disco
/// montado). O último nome não é resolvido: um atalho para um disco não é
/// o disco. Sem caminho local (Lixeira, servidor sem FUSE): não protegido.
pub fn is_protected_file(file: &gio::File, mounts: &[MountPoint]) -> bool {
    let Some(path) = file.path() else { return false };
    let home = gtk::glib::home_dir();
    let mut homes = vec![home.clone()];
    if let Ok(real) = std::fs::canonicalize(&home) {
        homes.push(real);
    }
    if is_protected_path(&path, &homes, mounts) {
        return true;
    }
    let real = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent).ok().map(|p| p.join(name)),
        _ => None,
    };
    real.is_some_and(|r| r != path && is_protected_path(&r, &homes, mounts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gio::FileType as T;

    const ALL_OPS: &[Op] = &[
        Op::Open, Op::OpenWith, Op::Copy, Op::CopyPath, Op::Properties, Op::Shelf, Op::Compare,
        Op::Cut, Op::Rename, Op::Trash, Op::Delete, Op::Restore, Op::Duplicate, Op::Compress,
        Op::Extract, Op::Tags, Op::Hide, Op::OpenTerminal, Op::NewInside, Op::MoveToNewFolder,
        Op::Link, Op::Paste, Op::NewFolder, Op::NewFile, Op::Mount, Op::Unmount, Op::Eject,
        Op::ForgetRecent, Op::RevealLocation, Op::Permissions,
    ];

    /// Operações que apagam, movem ou mudam o nome de um item.
    const DESTRUCTIVE: &[Op] = &[Op::Cut, Op::Rename, Op::Trash, Op::Delete, Op::MoveToNewFolder];

    fn allowed(class: Class) -> Vec<Op> {
        ALL_OPS.iter().copied().filter(|op| item_allows(class, *op)).collect()
    }

    #[test]
    fn classificacao_pelo_esquema_e_tipo() {
        assert_eq!(classify("file", "file", T::Regular, false), Class::Local);
        assert_eq!(classify("file", "file", T::Directory, true), Class::Protected);
        // Em Recentes o arquivo é o verdadeiro (file://), mas veio da lista.
        assert_eq!(classify("file", "recent", T::Regular, false), Class::Recent);
        assert_eq!(classify("trash", "trash", T::Directory, false), Class::TrashItem);
        // Discos de computer:/// e locais de network:///.
        assert_eq!(classify("computer", "computer", T::Mountable, false), Class::Virtual);
        assert_eq!(classify("computer", "computer", T::Shortcut, false), Class::Virtual);
        assert_eq!(classify("network", "network", T::Directory, false), Class::Virtual);
        // Compartilhamento listado em smb://servidor/ é "montável".
        assert_eq!(classify("smb", "smb", T::Mountable, false), Class::Virtual);
        assert_eq!(classify("smb", "smb", T::Regular, false), Class::Remote);
        assert_eq!(classify("mtp", "mtp", T::Directory, false), Class::Remote);
        assert_eq!(classify("sftp", "sftp", T::Regular, false), Class::Remote);
        assert_eq!(classify("admin", "admin", T::Regular, false), Class::Admin);
        // Protegido só vale para locais; virtuais e Lixeira vêm antes.
        assert_eq!(classify("trash", "trash", T::Regular, true), Class::TrashItem);
        // Desconhecidos e especiais do GVfs: padrão seguro.
        for s in ["archive", "burn", "cdda", "http", "dns-sd", "qualquer", ""] {
            assert_eq!(classify(s, s, T::Regular, false), Class::Unknown, "{s}");
        }
    }

    #[test]
    fn itens_de_dentro_de_pasta_na_lixeira() {
        assert!(!is_inside_trashed_folder("trash:///"));
        assert!(!is_inside_trashed_folder("trash:///foto.jpg"));
        assert!(!is_inside_trashed_folder("trash:///Pasta/"));
        // Itens de outro disco: o nome vem codificado, sem "/" de verdade.
        assert!(!is_inside_trashed_folder("trash:///%5Cmedia%5Cpen%5C.Trash-1000%5Cfiles%5Cnota.txt"));
        assert!(is_inside_trashed_folder("trash:///Pasta/nota.txt"));
        assert!(is_inside_trashed_folder("trash:///Pasta/sub/"));
        assert!(!is_inside_trashed_folder("file:///home/a/b"));

        let top = gio::File::for_uri("trash:///Pasta");
        let inner = gio::File::for_uri("trash:///Pasta/nota.txt");
        assert_eq!(inside_trash(Class::TrashItem, &top), Class::TrashItem);
        assert_eq!(inside_trash(Class::TrashItem, &inner), Class::TrashInner);
        assert_eq!(Context::for_files(&[inner]).allows(Op::Restore), false);
        assert_eq!(Context::for_files(&[top]).allows(Op::Restore), true);
        // Arrastar de dentro: só copiar.
        let rights = Context::of(vec![(Class::TrashInner, false)], Some(Folder::Trash)).drag_rights();
        assert_eq!(rights, DragRights { copy: true, move_: false, link: false });
    }

    #[test]
    fn permissoes_so_onde_o_colunas_pode_mudar() {
        use gio::FileType as T;
        for class in [Class::Local, Class::Protected, Class::Remote] {
            assert!(item_allows(class, Op::Permissions), "{class:?}");
        }
        for class in [
            Class::Admin, Class::TrashItem, Class::TrashInner, Class::Recent, Class::Virtual, Class::Unknown,
        ] {
            assert!(!item_allows(class, Op::Permissions), "{class:?}");
        }
        // admin:// mudaria as permissões como root, sem outra conferência.
        let admin = gio::File::for_uri("admin:///etc/fstab");
        assert_eq!(file_refusal(&admin, T::Regular, Op::Permissions), Some(Refusal::Item(Class::Admin)));
        let admin_dir = gio::File::for_uri("admin:///usr/bin");
        assert_eq!(file_refusal(&admin_dir, T::Directory, Op::Permissions), Some(Refusal::Item(Class::Admin)));
        assert_eq!(
            file_refusal(&gio::File::for_uri("trash:///x"), T::Regular, Op::Permissions),
            Some(Refusal::Item(Class::TrashItem))
        );
        assert_eq!(
            file_refusal(&gio::File::for_uri("computer:///Pen.drive"), T::Mountable, Op::Permissions),
            Some(Refusal::Item(Class::Virtual))
        );
        // Arquivo comum e servidor: segue para as outras conferências (dono, disco).
        assert_eq!(file_refusal(&gio::File::for_path("/tmp/x.txt"), T::Regular, Op::Permissions), None);
        assert_eq!(file_refusal(&gio::File::for_uri("sftp://srv/x"), T::Regular, Op::Permissions), None);
    }

    #[test]
    fn pastas_pelo_esquema() {
        assert_eq!(folder_class("file"), Folder::Local);
        assert_eq!(folder_class("sftp"), Folder::Remote);
        assert_eq!(folder_class("trash"), Folder::Trash);
        assert_eq!(folder_class("recent"), Folder::Recent);
        assert_eq!(folder_class("computer"), Folder::Virtual);
        assert_eq!(folder_class("network"), Folder::Virtual);
        assert_eq!(folder_class("admin"), Folder::Admin);
        assert_eq!(folder_class("burn"), Folder::Unknown);
    }

    #[test]
    fn so_local_e_remoto_aceitam_operacoes_destrutivas() {
        for class in [
            Class::Protected, Class::TrashItem, Class::TrashInner, Class::Recent, Class::Virtual,
            Class::Admin, Class::Unknown,
        ] {
            for op in [Op::Cut, Op::Rename, Op::Trash, Op::MoveToNewFolder] {
                assert!(!item_allows(class, op), "{class:?} não devia permitir {op:?}");
            }
        }
        for op in DESTRUCTIVE {
            assert!(item_allows(Class::Local, *op), "{op:?}");
            // Servidores não têm Lixeira; o resto vale.
            assert_eq!(item_allows(Class::Remote, *op), *op != Op::Trash, "{op:?}");
        }
        // Excluir permanentemente: na Lixeira sim (é o jeito de apagar de vez).
        assert!(item_allows(Class::TrashItem, Op::Delete));
        for class in [
            Class::Protected, Class::TrashInner, Class::Recent, Class::Virtual, Class::Admin, Class::Unknown,
        ] {
            assert!(!item_allows(class, Op::Delete), "{class:?}");
        }
    }

    #[test]
    fn operacoes_de_cada_tipo() {
        use Op::*;
        assert_eq!(
            allowed(Class::Recent),
            vec![Open, OpenWith, Copy, CopyPath, Properties, Shelf, Compare, ForgetRecent, RevealLocation]
        );
        for class in [
            Class::Local, Class::Protected, Class::Remote, Class::TrashItem, Class::TrashInner,
            Class::Virtual, Class::Admin, Class::Unknown,
        ] {
            for op in [ForgetRecent, RevealLocation] {
                assert!(!item_allows(class, op), "{class:?} {op:?}");
            }
        }
        assert_eq!(allowed(Class::TrashItem), vec![Open, OpenWith, Copy, CopyPath, Properties, Compare, Delete, Restore]);
        assert_eq!(allowed(Class::TrashInner), vec![Open, OpenWith, Copy, CopyPath, Properties, Compare]);
        assert_eq!(allowed(Class::Virtual), vec![Open, CopyPath, Properties, Mount, Unmount, Eject]);
        // Montar/desmontar/ejetar não valem para arquivos e pastas.
        for class in [
            Class::Local, Class::Protected, Class::Remote, Class::TrashItem, Class::TrashInner,
            Class::Recent, Class::Admin, Class::Unknown,
        ] {
            for op in [Mount, Unmount, Eject] {
                assert!(!item_allows(class, op), "{class:?} {op:?}");
            }
        }
        assert_eq!(allowed(Class::Admin), vec![Open, OpenWith, Copy, CopyPath, Properties, Compare]);
        assert_eq!(allowed(Class::Unknown), vec![Open, OpenWith, Copy, CopyPath, Properties]);
        assert_eq!(
            allowed(Class::Protected),
            vec![Open, OpenWith, Copy, CopyPath, Properties, Shelf, Compare, OpenTerminal, NewInside, Link, Permissions]
        );
        assert!(!item_allows(Class::Local, Restore));
        assert!(!item_allows(Class::Remote, Tags));
        assert!(!item_allows(Class::Remote, Hide));
    }

    #[test]
    fn servidor_nao_tem_lixeira_so_excluir_de_vez() {
        use gio::FileType as T;
        // Todo esquema de servidor ou aparelho: sem Lixeira, com Excluir.
        for scheme in REMOTE_SCHEMES {
            for kind in [T::Regular, T::Directory] {
                let class = classify(scheme, scheme, kind, false);
                assert_eq!(class, Class::Remote, "{scheme}");
                assert!(!item_allows(class, Op::Trash), "{scheme} não devia oferecer a Lixeira");
                assert!(item_allows(class, Op::Delete), "{scheme} devia oferecer Excluir");
            }
        }
        // Pastas deste computador continuam com a Lixeira, inclusive
        // pendrives e discos montados em file://.
        assert!(item_allows(classify("file", "file", T::Regular, false), Op::Trash));
        assert!(item_allows(classify("file", "file", T::Directory, false), Op::Trash));

        // A seleção recusa e explica com a mensagem própria.
        let ctx = Context::of(vec![(Class::Remote, false)], Some(Folder::Remote));
        let refusal = ctx.refusal(Op::Trash).expect("devia recusar");
        assert_eq!(refusal, Refusal::Item(Class::Remote));
        assert!(reason_for(refusal, Op::Trash).contains(&crate::keymap::label("win.delete")));
        assert!(!crate::keymap::label("win.delete").is_empty());
        assert!(ctx.allows(Op::Delete));
        // As outras recusas de servidor seguem com a mensagem de antes.
        assert_eq!(reason_for(refusal, Op::Tags), reason(refusal));
        // Local: nada muda.
        assert!(Context::of(vec![(Class::Local, false)], Some(Folder::Local)).allows(Op::Trash));
    }

    #[test]
    fn colar_e_criar_so_em_pastas_de_verdade() {
        for op in [Op::Paste, Op::NewFolder, Op::NewFile, Op::OpenTerminal] {
            assert!(folder_allows(Folder::Local, op));
            assert!(folder_allows(Folder::Remote, op));
            for f in [Folder::Trash, Folder::Recent, Folder::Virtual, Folder::Admin, Folder::Unknown] {
                assert!(!folder_allows(f, op), "{f:?} {op:?}");
            }
        }
        assert!(folder_allows(Folder::Trash, Op::Properties));
    }

    #[test]
    fn contexto_da_selecao() {
        // Um item de Recentes no meio de itens locais basta para recusar.
        let ctx = Context::of(vec![(Class::Local, false), (Class::Recent, false)], Some(Folder::Local));
        assert_eq!(ctx.refusal(Op::Trash), Some(Refusal::Item(Class::Recent)));
        assert!(ctx.allows(Op::Copy));
        // Colar depende da pasta, não dos itens.
        assert!(ctx.allows(Op::Paste));
        let in_recent = Context::of(vec![], Some(Folder::Recent));
        assert_eq!(in_recent.refusal(Op::Paste), Some(Refusal::Folder(Folder::Recent)));
        assert_eq!(in_recent.refusal(Op::NewFolder), Some(Refusal::Folder(Folder::Recent)));
        // Sem seleção, operações sobre itens não têm o que recusar.
        assert!(in_recent.allows(Op::Trash));
        // "Nova pasta com seleção" precisa dos itens e da pasta.
        let in_trash = Context::of(vec![(Class::TrashItem, false)], Some(Folder::Trash));
        assert_eq!(in_trash.refusal(Op::MoveToNewFolder), Some(Refusal::Item(Class::TrashItem)));
        let ok = Context::of(vec![(Class::Local, false)], Some(Folder::Local));
        assert!(ok.allows(Op::MoveToNewFolder));
        // Terminal: a pasta selecionada vale; senão, a pasta aberta.
        let disk = Context::of(vec![(Class::Virtual, true)], Some(Folder::Virtual));
        assert!(!disk.allows(Op::OpenTerminal));
        let home = Context::of(vec![(Class::Protected, true)], Some(Folder::Local));
        assert!(home.allows(Op::OpenTerminal));
        let file_in_trash = Context::of(vec![(Class::TrashItem, false)], Some(Folder::Trash));
        assert!(!file_in_trash.allows(Op::OpenTerminal));
        // Busca e etiquetas: sem pasta aberta, nada que precise de uma pasta
        // (antes passava e a ação não fazia nada).
        let search = Context::of(vec![(Class::Local, false)], None);
        assert_eq!(search.refusal(Op::Paste), Some(Refusal::NoFolder));
        assert_eq!(search.refusal(Op::MoveToNewFolder), Some(Refusal::NoFolder));
        assert_eq!(search.refusal(Op::OpenTerminal), Some(Refusal::NoFolder));
        // ...mas o que é sobre os itens continua valendo.
        for op in [Op::Open, Op::Copy, Op::Cut, Op::Rename, Op::Trash, Op::CopyPath, Op::Properties, Op::Compare, Op::Tags] {
            assert!(search.allows(op), "{op:?}");
        }
        let search_dir = Context::of(vec![(Class::Local, true)], None);
        assert!(search_dir.allows(Op::OpenTerminal));
        assert!(search_dir.allows(Op::NewInside));
        // Clique no vazio dos resultados: nenhuma ação de pasta.
        let empty = Context::of(vec![], None);
        for op in [Op::Paste, Op::NewFolder, Op::NewFile, Op::OpenTerminal, Op::Compare, Op::CopyPath, Op::Properties] {
            assert_eq!(empty.refusal(op), Some(Refusal::NoFolder), "{op:?}");
        }
        // Numa pasta comum, sem seleção, tudo isso continua valendo.
        let folder = Context::of(vec![], Some(Folder::Local));
        for op in [Op::Paste, Op::NewFolder, Op::NewFile, Op::OpenTerminal, Op::Compare, Op::CopyPath, Op::Properties] {
            assert!(folder.allows(op), "{op:?}");
        }
        // Em computer:/// (sem colar), copiar o caminho e as propriedades continuam.
        let virt = Context::of(vec![], Some(Folder::Virtual));
        assert!(virt.allows(Op::CopyPath) && virt.allows(Op::Properties));
        assert!(!virt.allows(Op::Paste));
    }

    #[test]
    fn arrastar_e_soltar() {
        use TransferKind::*;
        let rights = |items: Vec<(Class, bool)>| Context::of(items, None).drag_rights();
        let all = DragRights { copy: true, move_: true, link: true };
        assert_eq!(rights(vec![(Class::Local, false)]), all);
        assert_eq!(rights(vec![(Class::Remote, true)]), all);
        // Recentes e Lixeira: só copiar. Discos e locais da rede: nada.
        let copy_only = DragRights { copy: true, move_: false, link: false };
        assert_eq!(rights(vec![(Class::Recent, false)]), copy_only);
        assert_eq!(rights(vec![(Class::TrashItem, false)]), copy_only);
        assert_eq!(rights(vec![(Class::Admin, false)]), copy_only);
        assert_eq!(rights(vec![(Class::Unknown, false)]), copy_only);
        let nothing = DragRights { copy: false, move_: false, link: false };
        assert_eq!(rights(vec![(Class::Virtual, false)]), nothing);
        assert_eq!(rights(vec![]), nothing);
        // Protegido: copiar e criar atalho, mas não mover.
        assert_eq!(rights(vec![(Class::Protected, true)]), DragRights { copy: true, move_: false, link: true });
        // Um item de Recentes no meio basta para não mover.
        assert_eq!(rights(vec![(Class::Local, false), (Class::Recent, false)]), copy_only);

        // Sem tecla: mover no mesmo disco, copiar para outro.
        assert_eq!(drag_decision(None, true, all), Some(Move));
        assert_eq!(drag_decision(None, false, all), Some(Copy));
        // De Recentes no mesmo disco: copia em vez de mover.
        assert_eq!(drag_decision(None, true, copy_only), Some(Copy));
        // Shift (mover) pedido em Recentes: recusado, não vira outra coisa.
        assert_eq!(drag_decision(Some(Move), true, copy_only), None);
        assert_eq!(drag_decision(Some(Link), true, copy_only), None);
        assert_eq!(drag_decision(Some(Copy), true, copy_only), Some(Copy));
        // Disco virtual: nada.
        assert_eq!(drag_decision(None, true, nothing), None);
        assert_eq!(drag_decision(Some(Copy), false, nothing), None);
    }

    #[test]
    fn onde_se_pode_soltar() {
        for ok in ["file:///home/u", "sftp://servidor/pasta", "smb://pc/compartilhamento/x"] {
            assert_eq!(drop_refusal(&gio::File::for_uri(ok)), None, "{ok}");
        }
        for (uri, folder) in [
            ("trash:///", Folder::Trash),
            ("trash:///pasta", Folder::Trash),
            ("recent:///", Folder::Recent),
            ("computer:///", Folder::Virtual),
            ("network:///", Folder::Virtual),
            ("admin:///etc", Folder::Admin),
            ("burn:///", Folder::Unknown),
        ] {
            assert_eq!(drop_refusal(&gio::File::for_uri(uri)), Some(Refusal::Folder(folder)), "{uri}");
        }
    }

    #[test]
    fn arquivos_de_outro_programa() {
        let ctx = Context::for_files(&[gio::File::for_uri("computer:///disco.drive")]);
        assert_eq!(ctx.drag_rights(), DragRights { copy: false, move_: false, link: false });
        let ctx = Context::for_files(&[gio::File::for_uri("trash:///x")]);
        assert!(!ctx.drag_rights().move_);
        let ctx = Context::for_files(&[gio::File::for_path("/usr")]);
        assert!(!ctx.drag_rights().move_);
        assert!(ctx.drag_rights().copy);
    }

    #[test]
    fn le_os_pontos_de_montagem() {
        let text = b"/dev/sda2 / ext4 rw 0 0\n\
            /dev/sdb1 /media/u/MEU\\040PEN vfat rw 0 0\n\
            gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n\
            \n";
        let m = parse_mounts(text);
        assert_eq!(m.len(), 3);
        assert_eq!(m[1].dir, PathBuf::from("/media/u/MEU PEN"));
        assert_eq!(m[1].fstype, "vfat");
        assert_eq!(m[1].device, "/dev/sdb1");
        assert_eq!(m[2].fstype, "fuse.gvfsd-fuse");
        // Barra invertida que não é código fica como está.
        assert_eq!(unescape_octal(b"a\\b\\09"), b"a\\b\\09".to_vec());
        assert_eq!(unescape_octal(b"x\\134y"), b"x\\y".to_vec());
    }

    #[test]
    fn caminhos_protegidos() {
        let mounts = parse_mounts(
            b"/dev/sda2 / ext4 rw 0 0\n\
              /dev/sdb1 /media/u/PEN vfat rw 0 0\n\
              /dev/sdc1 /home/u/mnt/disco ext4 rw 0 0\n\
              gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n",
        );
        let homes = [PathBuf::from("/home/u")];
        let p = |s: &str| is_protected_path(Path::new(s), &homes, &mounts);
        for yes in [
            "/", "/usr", "/etc", "/home", "/boot", "/swapfile", "/media",
            "/home/u",               // pasta pessoal
            "/media/u/PEN",          // disco montado
            "/media/u",              // contém um disco montado
            "/home/u/mnt",           // contém um disco montado
            "/home/u/mnt/disco",
            "/run/user/1000/gvfs/smb-share:server=x,share=y", // raiz de um local do GVfs
        ] {
            assert!(p(yes), "{yes} devia ser protegido");
        }
        for no in [
            "/usr/share/doc", "/etc/hosts", "/home/u/Documentos", "/home/u/mnt/disco/fotos",
            "/media/u/PEN/fotos", "/home/u/mntx", "/home/u2",
            "/run/user/1000/gvfs/smb-share:server=x,share=y/pasta",
        ] {
            assert!(!p(no), "{no} não devia ser protegido");
        }
    }

    #[test]
    fn atalho_no_meio_do_caminho_leva_ao_disco() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-protegido-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let disco = dir.join("montagens/disco");
        std::fs::create_dir_all(&disco).unwrap();
        std::os::unix::fs::symlink(dir.join("montagens"), dir.join("atalho")).unwrap();
        let mounts = vec![MountPoint {
            device: "/dev/sdc1".into(),
            dir: std::fs::canonicalize(&disco).unwrap(),
            fstype: "ext4".into(),
        }];
        // Pelo atalho chega-se ao mesmo disco montado.
        assert!(is_protected_file(&gio::File::for_path(dir.join("atalho/disco")), &mounts));
        // O atalho em si não é o disco (apagar o atalho não apaga o disco).
        let link_to_disk = dir.join("atalho-disco");
        std::os::unix::fs::symlink(&disco, &link_to_disk).unwrap();
        assert!(!is_protected_file(&gio::File::for_path(&link_to_disk), &mounts));
        // Sem caminho local (Lixeira): não é caso de proteção por caminho.
        assert!(!is_protected_file(&gio::File::for_uri("trash:///x"), &mounts));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
