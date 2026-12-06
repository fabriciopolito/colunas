//! Abrir discos, volumes e atalhos do GVfs (os itens de computer:/// e
//! network:///, compartilhamentos listados em smb://servidor/...).
//!
//! Esses itens não são arquivos: abri-los no aplicativo padrão dá
//! "Nenhum aplicativo está registrado". Aqui, na ordem:
//! 1. com `standard::target-uri`, vai até o alvo (montando o local remoto
//!    antes, se preciso, com a janela de senha do GTK);
//! 2. sem alvo, mas com uma partição do disco já montada (o disco do
//!    sistema, cujas partições o GVfs esconde), vai até ela;
//! 3. se o item pode ser montado, monta e vai até o resultado;
//! 4. senão, explica que não há o que abrir.
//!
//! Só monta e navega: nunca apaga, formata ou altera nada no disco.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::item_view::Selected;
use crate::location::{self, MountPoint};
use crate::util;

/// É um item "montável" ou um atalho do GVfs (não é arquivo nem pasta)?
pub fn is_virtual(info: &gio::FileInfo) -> bool {
    is_virtual_type(info.file_type())
}

fn is_virtual_type(kind: gio::FileType) -> bool {
    matches!(kind, gio::FileType::Mountable | gio::FileType::Shortcut)
}

thread_local! {
    /// Itens sendo abertos agora (um duplo clique repetido não monta duas vezes).
    static OPENING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Por que não deu para abrir.
enum Failure {
    /// O usuário cancelou (janela de senha): nada a dizer.
    Cancelled,
    Error(String),
}

/// Abre o item: vai até o local que ele representa, montando se preciso.
pub fn open(item: &Selected, widget: &impl IsA<gtk::Widget>) {
    let uri = item.file.uri().to_string();
    if !OPENING.with(|o| o.borrow_mut().insert(uri.clone())) {
        return;
    }
    let widget: gtk::Widget = widget.as_ref().clone();
    let file = item.file.clone();
    let name = item.info.display_name().to_string();
    glib::MainContext::default().spawn_local(async move {
        let result = resolve(&file, &widget).await;
        OPENING.with(|o| o.borrow_mut().remove(&uri));
        match result {
            Ok(place) => {
                util::activate_action(&widget, "go-to-uri", Some(&place.uri().to_string().to_variant()))
            }
            Err(Failure::Cancelled) => {}
            Err(Failure::Error(message)) => util::show_error(
                parent(&widget).as_ref(),
                &tr!("Não foi possível abrir “{}”", name),
                &message,
            ),
        }
    });
}

fn parent(widget: &gtk::Widget) -> Option<gtk::Window> {
    widget.toplevel().and_then(|w| w.downcast::<gtk::Window>().ok())
}

fn mount_operation(widget: &gtk::Widget) -> gtk::MountOperation {
    gtk::MountOperation::new(parent(widget).as_ref())
}

fn failure(err: glib::Error) -> Failure {
    if err.matches(gio::IOErrorEnum::FailedHandled) || err.matches(gio::IOErrorEnum::Cancelled) {
        Failure::Cancelled
    } else {
        Failure::Error(err.message().to_string())
    }
}

const ATTRS: &str = "standard::type,standard::target-uri,mountable::can-mount,mountable::can-unmount,\
mountable::can-eject,mountable::unix-device-file";

async fn query(file: &gio::File) -> Result<gio::FileInfo, Failure> {
    file.query_info_future(ATTRS, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
        .await
        .map_err(failure)
}

fn target_of(info: &gio::FileInfo) -> Option<gio::File> {
    info.attribute_string("standard::target-uri")
        .filter(|t| !t.is_empty())
        .map(|t| gio::File::for_uri(&t))
}

async fn resolve(file: &gio::File, widget: &gtk::Widget) -> Result<gio::File, Failure> {
    let info = query(file).await?;
    if let Some(target) = target_of(&info) {
        return reach(target, widget).await;
    }
    if let Some(device) = info.attribute_string("mountable::unix-device-file") {
        if let Some(dir) = mounted_partition(&device, &location::current_mounts()) {
            return Ok(gio::File::for_path(dir));
        }
    }
    if info.boolean("mountable::can-mount") {
        let op = mount_operation(widget);
        let mounted = file
            .mount_mountable_future(gio::MountMountFlags::NONE, Some(&op))
            .await
            .map_err(failure)?;
        // Montado, o item passa a apontar para o lugar onde o disco ficou.
        if let Some(target) = query(file).await.ok().as_ref().and_then(target_of) {
            return reach(target, widget).await;
        }
        if is_place(&mounted, file) {
            return Ok(mounted);
        }
    }
    Err(Failure::Error(
        tr!("Este item não tem um local que o Colunas possa abrir.").to_string(),
    ))
}

/// Por que um endereço digitado não pôde ser aberto.
#[derive(Debug, PartialEq, Eq)]
pub enum LocationError {
    /// O usuário cancelou a janela de senha.
    Cancelled,
    /// Não existe (provável erro de digitação).
    NotFound(String),
    Other(String),
}

/// O tipo do item num endereço digitado (barra de endereço). Se o local
/// ainda não estiver montado (admin://, smb://, sftp://...), monta antes,
/// com a janela de senha do GTK. Não trava a interface.
pub async fn query_location(file: &gio::File, widget: &gtk::Widget) -> Result<gio::FileType, LocationError> {
    let query = || file.query_info_future("standard::type", gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT);
    match query().await {
        Ok(info) => return Ok(info.file_type()),
        Err(err) if !err.matches(gio::IOErrorEnum::NotMounted) => return Err(location_error(err)),
        Err(_) => {}
    }
    let op = mount_operation(widget);
    match file
        .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
        .await
    {
        Ok(()) => {}
        Err(err) if err.matches(gio::IOErrorEnum::AlreadyMounted) => {}
        Err(err) => return Err(location_error(err)),
    }
    query().await.map(|info| info.file_type()).map_err(location_error)
}

fn location_error(err: glib::Error) -> LocationError {
    if err.matches(gio::IOErrorEnum::FailedHandled) || err.matches(gio::IOErrorEnum::Cancelled) {
        LocationError::Cancelled
    } else if err.matches(gio::IOErrorEnum::NotFound) {
        LocationError::NotFound(err.message().to_string())
    } else {
        LocationError::Other(err.message().to_string())
    }
}

/// Montar, desmontar ou ejetar um disco de computer:///.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiskAction {
    Mount,
    Unmount,
    Eject,
}

impl DiskAction {
    fn attribute(self) -> &'static str {
        match self {
            DiskAction::Mount => "mountable::can-mount",
            DiskAction::Unmount => "mountable::can-unmount",
            DiskAction::Eject => "mountable::can-eject",
        }
    }
}

/// O item permite esta ação agora (pelo que a listagem informou)?
pub fn can(info: &gio::FileInfo, action: DiskAction) -> bool {
    is_virtual(info) && info.boolean(action.attribute())
}

/// Monta, desmonta ou ejeta. Relê o estado do item antes (pode ter mudado
/// desde que a lista foi lida). Nunca força: um disco em uso não é
/// desmontado, e o GTK mostra quem o está usando.
pub fn run(action: DiskAction, item: &Selected, widget: &impl IsA<gtk::Widget>) {
    let uri = item.file.uri().to_string();
    if !OPENING.with(|o| o.borrow_mut().insert(uri.clone())) {
        return;
    }
    let widget: gtk::Widget = widget.as_ref().clone();
    let file = item.file.clone();
    let name = item.info.display_name().to_string();
    glib::MainContext::default().spawn_local(async move {
        let result = run_now(action, &file, &widget).await;
        OPENING.with(|o| o.borrow_mut().remove(&uri));
        let title = match action {
            DiskAction::Mount => tr!("Não foi possível montar “{}”", name),
            DiskAction::Unmount => tr!("Não foi possível desmontar “{}”", name),
            DiskAction::Eject => tr!("Não foi possível ejetar “{}”", name),
        };
        if let Err(Failure::Error(message)) = result {
            util::show_error(parent(&widget).as_ref(), &title, &message);
        }
    });
}

async fn run_now(action: DiskAction, file: &gio::File, widget: &gtk::Widget) -> Result<(), Failure> {
    let info = query(file).await?;
    if !is_virtual(&info) || !info.boolean(action.attribute()) {
        return Err(Failure::Error(
            match action {
                DiskAction::Mount => tr!("O disco já está montado ou não pode ser montado por aqui."),
                DiskAction::Unmount => tr!("O disco não está montado ou não pode ser desmontado por aqui."),
                DiskAction::Eject => tr!("Este disco não pode ser ejetado."),
            }
            .to_string(),
        ));
    }
    let op = mount_operation(widget);
    let flags = gio::MountUnmountFlags::NONE;
    match action {
        DiskAction::Mount => file
            .mount_mountable_future(gio::MountMountFlags::NONE, Some(&op))
            .await
            .map(|_| ()),
        DiskAction::Unmount => file.unmount_mountable_with_operation_future(flags, Some(&op)).await,
        DiskAction::Eject => file.eject_mountable_with_operation_future(flags, Some(&op)).await,
    }
    .map_err(failure)
}

/// Onde o disco está montado agora (para as Propriedades), se estiver.
pub async fn mounted_location(file: &gio::File) -> Option<gio::File> {
    let info = query(file).await.ok()?;
    if let Some(target) = target_of(&info) {
        return Some(target);
    }
    let device = info.attribute_string("mountable::unix-device-file")?;
    mounted_partition(&device, &location::current_mounts()).map(gio::File::for_path)
}

/// Um endereço onde dá para entrar (e não o próprio item de novo).
fn is_place(mounted: &gio::File, item: &gio::File) -> bool {
    let scheme = mounted.uri_scheme().map(|s| s.to_string()).unwrap_or_default();
    !mounted.equal(item) && !matches!(scheme.as_str(), "computer" | "network" | "")
}

/// Chega ao alvo: locais deste computador já estão lá; os remotos são
/// montados antes, se ainda não estiverem.
async fn reach(target: gio::File, widget: &gtk::Widget) -> Result<gio::File, Failure> {
    if target.is_native() {
        return Ok(target);
    }
    let op = mount_operation(widget);
    match target
        .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&op))
        .await
    {
        Ok(()) => Ok(target),
        // Já montado, ou um local que não se monta (ex.: network:///): entra direto.
        Err(err)
            if err.matches(gio::IOErrorEnum::AlreadyMounted)
                || err.matches(gio::IOErrorEnum::NotSupported) =>
        {
            Ok(target)
        }
        Err(err) => Err(failure(err)),
    }
}

/// `device` é uma partição do disco `disk`? ("/dev/sda" → "/dev/sda1";
/// "/dev/nvme0n1" → "/dev/nvme0n1p2"; "/dev/mmcblk0" → "/dev/mmcblk0p1").
fn is_partition_of(device: &str, disk: &str) -> bool {
    let Some(rest) = device.strip_prefix(disk) else { return false };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(rest) || rest.strip_prefix('p').map(digits).unwrap_or(false)
}

/// Onde o disco já está montado, se estiver: o próprio disco ou uma das
/// partições dele. Prefere "/" (disco do sistema); senão, o caminho mais curto.
fn mounted_partition(disk: &str, mounts: &[MountPoint]) -> Option<PathBuf> {
    if disk.is_empty() {
        return None;
    }
    mounts
        .iter()
        .filter(|m| m.device == disk || is_partition_of(&m.device, disk))
        .map(|m| m.dir.clone())
        .min_by_key(|dir| (dir != &PathBuf::from("/"), dir.as_os_str().len(), dir.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_montaveis_e_atalhos_sao_virtuais() {
        assert!(is_virtual_type(gio::FileType::Mountable));
        assert!(is_virtual_type(gio::FileType::Shortcut));
        for kind in [gio::FileType::Regular, gio::FileType::Directory, gio::FileType::SymbolicLink, gio::FileType::Unknown] {
            assert!(!is_virtual_type(kind), "{kind:?}");
        }
    }

    #[test]
    fn menu_do_disco_segue_o_que_ele_permite() {
        let info = |kind: gio::FileType, mount: bool, unmount: bool, eject: bool| {
            let i = gio::FileInfo::new();
            i.set_file_type(kind);
            i.set_attribute_boolean("mountable::can-mount", mount);
            i.set_attribute_boolean("mountable::can-unmount", unmount);
            i.set_attribute_boolean("mountable::can-eject", eject);
            i
        };
        use DiskAction::*;
        // Disco montado (PNY/ST500): só desmontar.
        let mounted = info(gio::FileType::Mountable, false, true, false);
        assert!(!can(&mounted, Mount) && can(&mounted, Unmount) && !can(&mounted, Eject));
        // Pendrive desmontado: montar e ejetar.
        let pen = info(gio::FileType::Mountable, true, false, true);
        assert!(can(&pen, Mount) && !can(&pen, Unmount) && can(&pen, Eject));
        // Disco do sistema (KINGSTON) e "Sistema de arquivos": nada de desmontar.
        let system = info(gio::FileType::Mountable, true, false, false);
        assert!(!can(&system, Unmount) && !can(&system, Eject));
        let root_link = info(gio::FileType::Mountable, false, false, false);
        assert!(!can(&root_link, Mount) && !can(&root_link, Unmount) && !can(&root_link, Eject));
        // Sem os atributos (lista antiga): nada.
        let empty = gio::FileInfo::new();
        empty.set_file_type(gio::FileType::Mountable);
        assert!(!can(&empty, Mount) && !can(&empty, Unmount));
        // Um arquivo comum nunca, mesmo com atributos estranhos.
        let file = info(gio::FileType::Regular, true, true, true);
        assert!(!can(&file, Mount) && !can(&file, Unmount) && !can(&file, Eject));
    }

    #[test]
    fn particoes_de_um_disco() {
        assert!(is_partition_of("/dev/sda1", "/dev/sda"));
        assert!(is_partition_of("/dev/sda12", "/dev/sda"));
        assert!(is_partition_of("/dev/nvme0n1p2", "/dev/nvme0n1"));
        assert!(is_partition_of("/dev/mmcblk0p1", "/dev/mmcblk0"));
        // Outro disco com nome parecido não é partição.
        assert!(!is_partition_of("/dev/sdab1", "/dev/sda"));
        assert!(!is_partition_of("/dev/nvme0n10p1", "/dev/nvme0n1"));
        assert!(!is_partition_of("/dev/sda", "/dev/sda"));
        assert!(!is_partition_of("/dev/sdap", "/dev/sda"));
        assert!(!is_partition_of("tmpfs", "/dev/sda"));
    }

    #[test]
    fn disco_ja_montado() {
        let mounts = location::parse_mounts(
            b"/dev/nvme0n1p2 / ext4 rw 0 0\n\
              /dev/nvme0n1p1 /boot/efi vfat rw 0 0\n\
              /dev/sda1 /media/u/Backup ext4 rw 0 0\n\
              /dev/sdb2 /media/u/Dados\\040Extra ext4 rw 0 0\n\
              /dev/sdb1 /media/u/B ext4 rw 0 0\n\
              /dev/sr0 /media/u/CD iso9660 ro 0 0\n\
              tmpfs /tmp tmpfs rw 0 0\n",
        );
        // Disco do sistema: abre "/", e não /boot/efi.
        assert_eq!(mounted_partition("/dev/nvme0n1", &mounts), Some(PathBuf::from("/")));
        assert_eq!(mounted_partition("/dev/sda", &mounts), Some(PathBuf::from("/media/u/Backup")));
        // Duas partições montadas: a de caminho mais curto.
        assert_eq!(mounted_partition("/dev/sdb", &mounts), Some(PathBuf::from("/media/u/B")));
        // Disco sem partições (CD): ele mesmo.
        assert_eq!(mounted_partition("/dev/sr0", &mounts), Some(PathBuf::from("/media/u/CD")));
        // Nada montado: segue para montar (ou explica).
        assert_eq!(mounted_partition("/dev/sdc", &mounts), None);
        assert_eq!(mounted_partition("", &mounts), None);
    }

    #[test]
    fn resultado_da_montagem_precisa_ser_um_lugar() {
        let item = gio::File::for_uri("computer:///Pen.drive");
        assert!(is_place(&gio::File::for_uri("file:///media/u/PEN"), &item));
        assert!(is_place(&gio::File::for_uri("smb://servidor/pasta"), &item));
        assert!(!is_place(&item, &item));
        assert!(!is_place(&gio::File::for_uri("computer:///"), &item));
        assert!(!is_place(&gio::File::for_uri("network:///x"), &item));
    }
}
