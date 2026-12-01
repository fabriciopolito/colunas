//! Lixeira no padrão freedesktop (a mesma do Nemo): "Colocar de volta",
//! desfazer uma ida para a Lixeira e esvaziar.
//!
//! Cada item apagado fica em `<Lixeira>/files/NOME` com um
//! `<Lixeira>/info/NOME.trashinfo` que guarda o local original. A Lixeira
//! da pasta pessoal é ~/.local/share/Trash; pendrives e outras partições têm
//! a sua própria (`.Trash-UID` na raiz do disco).
//!
//! Estas funções são síncronas: rodam na thread de operações de arquivo.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};

fn error(code: gio::IOErrorEnum, message: &str) -> glib::Error {
    glib::Error::new(code, message)
}

fn uid() -> u32 {
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000)
}

/// Pasta mais alta do mesmo disco que `path` (a "raiz" do pendrive).
fn mount_top(path: &Path) -> Option<PathBuf> {
    let dev = std::fs::symlink_metadata(path).ok()?.dev();
    let mut top = path.to_path_buf();
    while let Some(parent) = top.parent() {
        match std::fs::metadata(parent) {
            Ok(m) if m.dev() == dev => top = parent.to_path_buf(),
            _ => break,
        }
    }
    Some(top)
}

/// Lixeiras onde um item com esse caminho original pode estar.
fn trash_dirs_for(orig: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![glib::user_data_dir().join("Trash")];
    let probe = orig.parent().unwrap_or(orig);
    if let Some(top) = mount_top(probe) {
        dirs.push(top.join(format!(".Trash-{}", uid())));
        dirs.push(top.join(".Trash").join(uid().to_string()));
    }
    dirs
}

/// Lê "Path=" e "DeletionDate=" de um .trashinfo.
fn read_trashinfo(info: &Path, trash_dir: &Path) -> Option<(PathBuf, String)> {
    let text = std::fs::read_to_string(info).ok()?;
    let mut path = None;
    let mut date = String::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("Path=") {
            let decoded = glib::Uri::unescape_string(v, None::<&str>)
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.to_string());
            let p = PathBuf::from(decoded);
            // Em pendrives o caminho é relativo à raiz do disco.
            path = Some(if p.is_absolute() {
                p
            } else {
                trash_dir.parent().map(|top| top.join(&p)).unwrap_or(p)
            });
        } else if let Some(v) = line.strip_prefix("DeletionDate=") {
            date = v.to_string();
        }
    }
    path.map(|p| (p, date))
}

/// Acha na Lixeira o item que veio de `orig` (o mais recente, se houver
/// vários). Retorna (arquivo dentro da Lixeira, arquivo .trashinfo).
fn find_by_original(orig: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut best: Option<(PathBuf, PathBuf, String)> = None;
    for dir in trash_dirs_for(orig) {
        let Ok(entries) = std::fs::read_dir(dir.join("info")) else { continue };
        for entry in entries.flatten() {
            let info = entry.path();
            if info.extension().and_then(|e| e.to_str()) != Some("trashinfo") {
                continue;
            }
            let Some((path, date)) = read_trashinfo(&info, &dir) else { continue };
            if path != orig {
                continue;
            }
            let Some(stem) = info.file_stem() else { continue };
            let item = dir.join("files").join(stem);
            if std::fs::symlink_metadata(&item).is_err() {
                continue;
            }
            if best.as_ref().map(|(_, _, d)| date > *d).unwrap_or(true) {
                best = Some((item, info, date));
            }
        }
    }
    best.map(|(item, info, _)| (item, info))
}

/// A partir do arquivo real em `<Lixeira>/files/NOME`, acha o .trashinfo.
fn info_for_item(item: &Path) -> Option<PathBuf> {
    let files_dir = item.parent()?;
    let trash_dir = files_dir.parent()?;
    let name = item.file_name()?.to_string_lossy().to_string();
    Some(trash_dir.join("info").join(format!("{name}.trashinfo")))
}

/// Devolve um item ao lugar original. `file` pode ser um item da Lixeira
/// (trash:///...) ou o caminho original de algo que foi para a Lixeira.
pub fn restore(file: &gio::File, c: &gio::Cancellable) -> Result<(), glib::Error> {
    let (item, info, orig) = if file.uri_scheme().as_deref() == Some("trash") {
        // O item da Lixeira aponta para o arquivo real.
        let attrs = file.query_info(
            "standard::target-uri,trash::orig-path",
            gio::FileQueryInfoFlags::NONE,
            Some(c),
        )?;
        let real = attrs
            .attribute_string("standard::target-uri")
            .and_then(|u| gio::File::for_uri(&u).path());
        let orig = attrs
            .attribute_byte_string("trash::orig-path")
            .map(|p| PathBuf::from(p.as_str()));
        match (real, orig) {
            (Some(real), Some(orig)) => {
                let info = info_for_item(&real);
                (real, info, orig)
            }
            (None, Some(orig)) => match find_by_original(&orig) {
                Some((item, info)) => (item, Some(info), orig),
                None => return Err(error(gio::IOErrorEnum::NotFound, tr!("Item não encontrado na Lixeira."))),
            },
            _ => return Err(error(gio::IOErrorEnum::NotFound, tr!("Não se sabe de onde este item veio."))),
        }
    } else {
        let Some(orig) = file.path() else {
            return Err(error(gio::IOErrorEnum::NotSupported, tr!("Local não suportado.")));
        };
        match find_by_original(&orig) {
            Some((item, info)) => (item, Some(info), orig),
            None => return Err(error(gio::IOErrorEnum::NotFound, tr!("Item não encontrado na Lixeira."))),
        }
    };

    if std::fs::symlink_metadata(&orig).is_ok() {
        return Err(error(
            gio::IOErrorEnum::Exists,
            &tr!("Já existe um item em “{}”.", orig.display()),
        ));
    }
    if let Some(parent) = orig.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let src = gio::File::for_path(&item);
    let dst = gio::File::for_path(&orig);
    src.move_(
        &dst,
        gio::FileCopyFlags::NOFOLLOW_SYMLINKS | gio::FileCopyFlags::ALL_METADATA,
        Some(c),
        None,
    )?;
    if let Some(info) = info {
        let _ = std::fs::remove_file(info);
    }
    Ok(())
}

/// Apaga permanentemente tudo o que está na Lixeira.
pub fn empty(c: &gio::Cancellable) -> Result<(), glib::Error> {
    // Com o gvfs (sempre presente no Mint) isso cobre todos os discos.
    let root = gio::File::for_uri("trash:///");
    if let Ok(en) = root.enumerate_children("standard::name", gio::FileQueryInfoFlags::NONE, Some(c)) {
        while let Some(info) = en.next_file(Some(c))? {
            root.child(info.name()).delete(Some(c))?;
        }
        return Ok(());
    }
    // Sem gvfs: esvazia a Lixeira da pasta pessoal diretamente.
    let home_trash = glib::user_data_dir().join("Trash");
    for sub in ["files", "info"] {
        let dir = home_trash.join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let result = if p.is_dir() && !p.is_symlink() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
                result.map_err(|e| error(gio::IOErrorEnum::Failed, &e.to_string()))?;
            }
        }
    }
    Ok(())
}

/// O local está dentro da Lixeira?
pub fn is_trash(file: &gio::File) -> bool {
    file.uri_scheme().as_deref() == Some("trash")
}
