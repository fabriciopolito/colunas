//! Leitura do conteúdo de pastas, compartilhada por todas as visualizações.

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::util;

/// Lista o conteúdo de uma pasta em lotes, sem travar a interface.
/// `alive` é consultada entre os lotes: se retornar `false`, a leitura para
/// (por exemplo, porque o usuário já foi para outra pasta).
pub async fn list_directory(
    dir: &gio::File,
    show_hidden: bool,
    alive: impl Fn() -> bool,
) -> Result<Vec<gio::FileInfo>, glib::Error> {
    let enumerator = dir
        .enumerate_children_future(
            util::LIST_ATTRS,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await?;

    // Nomes listados no arquivo ".hidden" da pasta (padrão do Nemo). Lemos
    // nós mesmos, para que "Ocultar"/"Deixar de ocultar" valham na hora.
    let dot_hidden = read_dot_hidden(dir);
    let local = dir.is_native();

    let mut out = Vec::new();
    // Itens com etiquetas, para acertar o índice de etiquetas no fim.
    let mut tagged = Vec::new();
    let mut complete = false;
    loop {
        if !alive() {
            break;
        }
        let batch = enumerator
            .next_files_future(256, glib::Priority::DEFAULT)
            .await?;
        if batch.is_empty() {
            complete = true;
            break;
        }
        for info in batch {
            if local {
                let tags = crate::tags::of_info(&info);
                if !tags.is_empty() {
                    tagged.push((info.name().to_string_lossy().to_string(), tags));
                }
            }
            if local {
                let name = info.name().to_string_lossy().to_string();
                let hidden = name.starts_with('.') || dot_hidden.contains(&name);
                info.set_is_hidden(hidden);
            }
            if !show_hidden && (info.is_hidden() || info.is_backup()) {
                continue;
            }
            out.push(info);
        }
    }
    let _ = enumerator.close_future(glib::Priority::DEFAULT).await;
    if complete {
        if let Some(path) = dir.path().filter(|_| local) {
            crate::tags::index_reconcile(&path, tagged);
        }
    }
    Ok(out)
}

/// Pastas antes de arquivos, depois ordem natural pelo nome.
pub fn sort_entries(entries: &mut [gio::FileInfo]) {
    entries.sort_by(|a, b| {
        let a_dir = is_dir(a);
        let b_dir = is_dir(b);
        b_dir
            .cmp(&a_dir)
            .then_with(|| util::natural_cmp(&a.display_name(), &b.display_name()))
    });
}

pub fn is_dir(info: &gio::FileInfo) -> bool {
    info.file_type() == gio::FileType::Directory
}

/// Mensagem amigável para erros ao abrir uma pasta.
pub fn error_message(err: &glib::Error) -> String {
    if err.matches(gio::IOErrorEnum::PermissionDenied) {
        tr!("Você não tem permissão para ver o conteúdo desta pasta.").to_string()
    } else if err.matches(gio::IOErrorEnum::NotFound) {
        tr!("Esta pasta não existe mais.").to_string()
    } else {
        tr!("Não foi possível abrir a pasta.\n{}", err.message())
    }
}

/// Nomes escondidos pelo arquivo ".hidden" da pasta (um por linha).
pub fn read_dot_hidden(dir: &gio::File) -> std::collections::HashSet<String> {
    dir.path()
        .and_then(|p| std::fs::read_to_string(p.join(".hidden")).ok())
        .map(|text| {
            text.lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// O arquivo correspondente a um item listado. Em "Recentes" cada item
/// aponta para o arquivo verdadeiro, e é ele que queremos abrir, copiar etc.
pub fn child_file(dir: &gio::File, info: &gio::FileInfo) -> gio::File {
    if dir.uri_scheme().as_deref() == Some("recent") {
        if let Some(target) = info.attribute_string("standard::target-uri") {
            return gio::File::for_uri(&target);
        }
    }
    dir.child(info.name())
}

/// Pasta virtual do GVfs (computer:///, network:///): montar e desmontar
/// um disco chega como "mudou" (`Changed`), e a lista precisa ser relida.
pub fn refresh_on_change(dir: &gio::File) -> bool {
    matches!(dir.uri_scheme().as_deref(), Some("computer" | "network"))
}

/// Endereços a tirar da lista de recentes: o do arquivo verdadeiro de cada
/// item listado em Recentes (é assim que a lista guarda cada um). Itens de
/// outros lugares, ou sem arquivo verdadeiro conhecido, não entram.
pub fn recent_uris_to_forget(items: &[crate::item_view::Selected]) -> Vec<String> {
    items
        .iter()
        .filter(|s| s.listed.uri_scheme().as_deref() == Some("recent"))
        .filter(|s| !matches!(s.file.uri_scheme().as_deref(), Some("recent") | None))
        .map(|s| s.file.uri().to_string())
        .collect()
}

/// Tira os itens da lista de recentes do sistema. Só mexe na lista
/// (recently-used.xbel); o arquivo verdadeiro não é tocado. Devolve os
/// erros, um por item que não pôde sair.
pub fn forget_recent(items: &[crate::item_view::Selected]) -> Vec<String> {
    let Some(manager) = gtk::RecentManager::default() else {
        return vec![tr!("A lista de recentes não está disponível.").to_string()];
    };
    recent_uris_to_forget(items)
        .into_iter()
        .filter_map(|uri| manager.remove_item(&uri).err().map(|e| e.message().to_string()))
        .collect()
}

/// É "Recentes"?
pub fn is_recent(dir: &gio::File) -> bool {
    dir.uri_scheme().as_deref() == Some("recent")
}

/// Soma o tamanho de uma pasta (bytes, itens), sem seguir atalhos.
/// Para assim que `cancel` for marcado. Roda numa thread.
pub fn folder_size(dir: &gio::File, cancel: &std::sync::atomic::AtomicBool) -> (u64, u64) {
    use std::sync::atomic::Ordering;
    let mut bytes = 0u64;
    let mut items = 0u64;
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(en) = d.enumerate_children(
            "standard::name,standard::type,standard::size",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        while let Ok(Some(info)) = en.next_file(gio::Cancellable::NONE) {
            items += 1;
            if info.file_type() == gio::FileType::Directory {
                stack.push(d.child(info.name()));
            } else {
                bytes += info.size().max(0) as u64;
            }
        }
    }
    (bytes, items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_view::Selected;

    fn recent_item(target: &str) -> Selected {
        let info = gio::FileInfo::new();
        info.set_name("abc123");
        info.set_attribute_string("standard::target-uri", target);
        Selected::in_dir(&gio::File::for_uri("recent:///"), info)
    }

    #[test]
    fn remover_de_recentes_so_tira_da_lista() {
        let item = recent_item("file:///home/u/Documentos/nota.txt");
        // O item aponta para o arquivo verdadeiro, mas veio da lista.
        assert_eq!(item.file.uri(), "file:///home/u/Documentos/nota.txt");
        assert_eq!(item.listed.uri_scheme().as_deref(), Some("recent"));
        assert_eq!(recent_uris_to_forget(&[item]), vec!["file:///home/u/Documentos/nota.txt".to_string()]);

        // Arquivo comum (fora de Recentes): nada sai da lista.
        let local = Selected::new(gio::File::for_path("/home/u/nota.txt"), gio::FileInfo::new());
        assert!(recent_uris_to_forget(&[local]).is_empty());

        // Item de Recentes sem arquivo verdadeiro conhecido: não entra.
        let info = gio::FileInfo::new();
        info.set_name("abc123");
        let orphan = Selected::in_dir(&gio::File::for_uri("recent:///"), info);
        assert!(recent_uris_to_forget(&[orphan]).is_empty());
    }
}
