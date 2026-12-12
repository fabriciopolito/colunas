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

// ----------------------------------------------------------------------
// Ordenação (a mesma em Colunas, Lista, Ícones e Galeria)
// ----------------------------------------------------------------------

/// Como os itens de uma pasta são ordenados. Só muda a exibição.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    /// Ordem natural do nome (o padrão).
    #[default]
    Name,
    /// Pela descrição do tipo ("Imagem PNG", "Documento PDF"...).
    Type,
    /// Maiores primeiro.
    Size,
    /// Data de modificação, mais recentes primeiro.
    MtimeNewest,
    /// Data de modificação, mais antigos primeiro.
    MtimeOldest,
}

impl SortBy {
    pub const ALL: [SortBy; 5] =
        [SortBy::Name, SortBy::Type, SortBy::Size, SortBy::MtimeNewest, SortBy::MtimeOldest];

    /// Identificador gravado em pastas.ini e usado nas ações do menu.
    pub fn id(self) -> &'static str {
        match self {
            SortBy::Name => "name",
            SortBy::Type => "type",
            SortBy::Size => "size",
            SortBy::MtimeNewest => "mtime-desc",
            SortBy::MtimeOldest => "mtime-asc",
        }
    }

    pub fn from_id(id: &str) -> Option<SortBy> {
        SortBy::ALL.into_iter().find(|s| s.id() == id)
    }
}

/// O que a comparação precisa saber de um item. `key` é
/// `util::natural_key` do nome exibido; `size` e `mtime` são `None` quando
/// não puderam ser lidos.
#[derive(Clone, Copy, Debug)]
pub struct SortFields<'a> {
    pub is_dir: bool,
    pub key: &'a str,
    pub name: &'a str,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub kind: &'a str,
}

/// Compara dois valores que podem faltar: quem não tem valor vai para o
/// fim, nas duas direções.
fn cmp_value(a: Option<i64>, b: Option<i64>, largest_first: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Some(x), Some(y)) if largest_first => y.cmp(&x),
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// A função única de ordenação de todas as visualizações.
///
/// - `folders_first`: pastas antes dos arquivos, em qualquer critério.
/// - Tamanho: o das pastas não conta (é calculado depois, à parte). Com
///   `folders_first` desligado, as pastas vão para o fim, por nome.
/// - Sem data ou tamanho: fim, nas duas direções.
/// - Empate: ordem natural do nome e, por último, os bytes do nome.
pub fn compare(a: &SortFields, b: &SortFields, by: SortBy, folders_first: bool) -> std::cmp::Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return b.is_dir.cmp(&a.is_dir);
    }
    let tie = || a.key.cmp(b.key).then_with(|| a.name.as_bytes().cmp(b.name.as_bytes()));
    match by {
        SortBy::Name => tie(),
        SortBy::Type => util::natural_cmp(a.kind, b.kind).then_with(tie),
        SortBy::Size => {
            let size = |f: &SortFields| if f.is_dir { None } else { f.size };
            // Arquivos com tamanho, arquivos sem tamanho, pastas.
            a.is_dir
                .cmp(&b.is_dir)
                .then_with(|| cmp_value(size(a), size(b), true))
                .then_with(tie)
        }
        SortBy::MtimeNewest => cmp_value(a.mtime, b.mtime, true).then_with(tie),
        SortBy::MtimeOldest => cmp_value(a.mtime, b.mtime, false).then_with(tie),
    }
}

/// Ordem de uma pasta sem escolha do usuário: Nome; em Recentes, a data
/// (mais recentes primeiro), como sempre foi.
pub fn default_sort(dir: &gio::File) -> SortBy {
    if is_recent(dir) {
        SortBy::MtimeNewest
    } else {
        SortBy::Name
    }
}

/// Ordem lembrada para a pasta (ou a padrão dela).
pub fn saved_sort(dir: &gio::File) -> SortBy {
    crate::settings::folder_sort(&dir.uri()).unwrap_or_else(|| default_sort(dir))
}

/// Lembra a ordem escolhida para a pasta (vale em todos os modos).
pub fn remember_sort(dir: &gio::File, by: SortBy) {
    crate::settings::set_folder_sort(&dir.uri(), by, default_sort(dir));
}

/// Tamanho lido do item; `None` se o GIO não informou.
pub fn info_size(info: &gio::FileInfo) -> Option<i64> {
    info.has_attribute("standard::size").then(|| info.size())
}

/// Data de modificação (segundos); `None` se não houver.
pub fn info_mtime(info: &gio::FileInfo) -> Option<i64> {
    info.modification_date_time().map(|d| d.to_unix())
}

/// Campos de ordenação de um item, guardados (para ordenar listas de
/// `FileInfo`, como as colunas).
struct OwnedFields {
    is_dir: bool,
    key: String,
    name: String,
    size: Option<i64>,
    mtime: Option<i64>,
    kind: String,
}

impl OwnedFields {
    fn new(info: &gio::FileInfo, by: SortBy) -> Self {
        let name = info.display_name().to_string();
        Self {
            is_dir: is_dir(info),
            key: util::natural_key(&name),
            name,
            size: info_size(info),
            mtime: info_mtime(info),
            // A descrição do tipo só é calculada quando é usada.
            kind: if by == SortBy::Type { util::type_description(info) } else { String::new() },
        }
    }

    fn fields(&self) -> SortFields<'_> {
        SortFields {
            is_dir: self.is_dir,
            key: &self.key,
            name: &self.name,
            size: self.size,
            mtime: self.mtime,
            kind: &self.kind,
        }
    }
}

/// Ordena itens lidos de uma pasta (modo Colunas).
pub fn sort_entries(entries: &mut Vec<gio::FileInfo>, by: SortBy, folders_first: bool) {
    let mut keyed: Vec<(OwnedFields, gio::FileInfo)> =
        entries.drain(..).map(|info| (OwnedFields::new(&info, by), info)).collect();
    keyed.sort_by(|(a, _), (b, _)| compare(&a.fields(), &b.fields(), by, folders_first));
    entries.extend(keyed.into_iter().map(|(_, info)| info));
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

/// Nome que a listagem esconde quando os ocultos estão desligados: começa
/// com "." ou é cópia de segurança (termina com "~").
fn hidden_by_name(name: &str) -> bool {
    name.starts_with('.') || name.ends_with('~')
}

/// Algum passo de `path` (pastas do caminho ou o próprio item) seria
/// escondido pela listagem? Vale o nome e o ".hidden" de cada pasta-mãe.
/// Lê arquivos do disco: chamar fora da thread da interface.
pub fn path_has_hidden_part(path: &std::path::Path) -> bool {
    path.ancestors().any(|p| {
        let (Some(name), Some(parent)) = (p.file_name(), p.parent()) else { return false };
        let name = name.to_string_lossy();
        hidden_by_name(&name)
            || std::fs::read_to_string(parent.join(".hidden"))
                .is_ok_and(|text| text.lines().any(|l| l.trim_end_matches('\r') == name))
    })
}

/// Como `path_has_hidden_part`, só pelos nomes (sem ler nada): para locais
/// remotos, onde ler o ".hidden" de cada pasta poderia demorar.
pub fn names_have_hidden_part(file: &gio::File) -> bool {
    let mut step = Some(file.clone());
    while let Some(f) = step {
        let parent = f.parent();
        if parent.is_some() && hidden_by_name(&util::file_name(&f)) {
            return true;
        }
        step = parent;
    }
    false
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

    /// Item de teste: (nome, é pasta, tamanho, data, tipo).
    type Item = (&'static str, bool, Option<i64>, Option<i64>, &'static str);

    fn ordenar(items: &[Item], by: SortBy, folders_first: bool) -> Vec<&'static str> {
        let keys: Vec<String> = items.iter().map(|i| util::natural_key(i.0)).collect();
        let mut idx: Vec<usize> = (0..items.len()).collect();
        let f = |i: usize| SortFields {
            is_dir: items[i].1,
            key: &keys[i],
            name: items[i].0,
            size: items[i].2,
            mtime: items[i].3,
            kind: items[i].4,
        };
        idx.sort_by(|&a, &b| compare(&f(a), &f(b), by, folders_first));
        idx.into_iter().map(|i| items[i].0).collect()
    }

    const ITENS: &[Item] = &[
        ("zeta", true, None, Some(300), "Pasta"),
        ("Alfa", true, None, Some(100), "Pasta"),
        ("b.txt", false, Some(50), Some(200), "Texto"),
        ("a.png", false, Some(900), Some(50), "Imagem PNG"),
        ("c.pdf", false, Some(900), None, "Documento PDF"),
        ("quebrado", false, None, None, "Arquivo"),
    ];

    #[test]
    fn ordem_por_nome_com_pastas_primeiro_e_a_de_hoje() {
        assert_eq!(
            ordenar(ITENS, SortBy::Name, true),
            ["Alfa", "zeta", "a.png", "b.txt", "c.pdf", "quebrado"]
        );
        assert_eq!(
            ordenar(ITENS, SortBy::Name, false),
            ["a.png", "Alfa", "b.txt", "c.pdf", "quebrado", "zeta"]
        );
    }

    #[test]
    fn ordem_por_nome_igual_a_de_antes() {
        // A ordem antiga das colunas: pastas, depois natural_cmp.
        let nomes = [
            "arquivo10", "Arquivo2", "arquivo1", "Ácaro", "abacate", "zebra", "a0010", "a9",
            "foto 1.jpg", "foto 10.jpg", "foto 2.jpg", "Ñandu", "ação", "acao", "🎵 música",
            "#notas", ".oculto", "nome com  espaços", "x", "X",
        ];
        let mut antiga: Vec<&str> = nomes.to_vec();
        antiga.sort_by(|a, b| util::natural_cmp(a, b));
        let items: Vec<Item> = nomes.iter().map(|n| (*n, false, None, None, "")).collect();
        assert_eq!(ordenar(&items, SortBy::Name, true), antiga);
    }

    #[test]
    fn ordem_por_tamanho() {
        // Pastas primeiro: pastas por nome, depois maiores; sem tamanho no fim.
        assert_eq!(
            ordenar(ITENS, SortBy::Size, true),
            ["Alfa", "zeta", "a.png", "c.pdf", "b.txt", "quebrado"]
        );
        // Misturado: pastas no fim, por nome.
        assert_eq!(
            ordenar(ITENS, SortBy::Size, false),
            ["a.png", "c.pdf", "b.txt", "quebrado", "Alfa", "zeta"]
        );
        // O tamanho calculado de uma pasta não muda o lugar dela.
        let mut com_tamanho = ITENS.to_vec();
        com_tamanho[0].2 = Some(1_000_000);
        assert_eq!(ordenar(&com_tamanho, SortBy::Size, false), ordenar(ITENS, SortBy::Size, false));
        assert_eq!(ordenar(&com_tamanho, SortBy::Size, true), ordenar(ITENS, SortBy::Size, true));
    }

    #[test]
    fn ordem_por_data_sem_data_no_fim_nas_duas_direcoes() {
        assert_eq!(
            ordenar(ITENS, SortBy::MtimeNewest, true),
            ["zeta", "Alfa", "b.txt", "a.png", "c.pdf", "quebrado"]
        );
        assert_eq!(
            ordenar(ITENS, SortBy::MtimeOldest, true),
            ["Alfa", "zeta", "a.png", "b.txt", "c.pdf", "quebrado"]
        );
        assert_eq!(
            ordenar(ITENS, SortBy::MtimeNewest, false),
            ["zeta", "b.txt", "Alfa", "a.png", "c.pdf", "quebrado"]
        );
        assert_eq!(
            ordenar(ITENS, SortBy::MtimeOldest, false),
            ["a.png", "Alfa", "b.txt", "zeta", "c.pdf", "quebrado"]
        );
    }

    #[test]
    fn ordem_por_tipo() {
        assert_eq!(
            ordenar(ITENS, SortBy::Type, true),
            ["Alfa", "zeta", "quebrado", "c.pdf", "a.png", "b.txt"]
        );
        assert_eq!(
            ordenar(ITENS, SortBy::Type, false),
            ["quebrado", "c.pdf", "a.png", "Alfa", "zeta", "b.txt"]
        );
    }

    #[test]
    fn empate_decidido_pelos_bytes_do_nome() {
        // "x" e "X" têm a mesma chave natural: o desempate é fixo, em
        // qualquer ordem de entrada.
        let a: &[Item] = &[("x", false, Some(1), Some(1), "T"), ("X", false, Some(1), Some(1), "T")];
        let b: &[Item] = &[("X", false, Some(1), Some(1), "T"), ("x", false, Some(1), Some(1), "T")];
        for by in SortBy::ALL {
            for ff in [true, false] {
                assert_eq!(ordenar(a, by, ff), ["X", "x"]);
                assert_eq!(ordenar(b, by, ff), ["X", "x"]);
            }
        }
    }

    #[test]
    fn pasta_vazia_e_um_item() {
        for by in SortBy::ALL {
            assert!(ordenar(&[], by, true).is_empty());
            assert_eq!(ordenar(&ITENS[5..], by, false), ["quebrado"]);
        }
    }

    #[test]
    fn ordem_padrao_da_pasta() {
        assert_eq!(default_sort(&gio::File::for_uri("recent:///")), SortBy::MtimeNewest);
        assert_eq!(default_sort(&gio::File::for_path("/home")), SortBy::Name);
        assert_eq!(default_sort(&gio::File::for_uri("sftp://servidor/pasta")), SortBy::Name);
    }

    #[test]
    fn ordena_file_infos_sem_atributos() {
        // Item sem tamanho nem data (como um atalho quebrado ou sem
        // permissão): não dá erro e vai para o fim.
        let novo = |name: &str, size: Option<i64>, secs: Option<i64>, dir: bool| {
            let info = gio::FileInfo::new();
            info.set_name(name);
            info.set_display_name(name);
            info.set_file_type(if dir { gio::FileType::Directory } else { gio::FileType::Regular });
            if let Some(s) = size {
                info.set_size(s);
            }
            if let Some(t) = secs {
                info.set_modification_date_time(&glib::DateTime::from_unix_utc(t).unwrap());
            }
            info
        };
        let mut v = vec![
            novo("sem nada", None, None, false),
            novo("grande", Some(10), Some(5), false),
            novo("pasta", None, Some(1), true),
            novo("pequeno", Some(1), Some(9), false),
        ];
        let nomes = |v: &Vec<gio::FileInfo>| v.iter().map(|i| i.display_name().to_string()).collect::<Vec<_>>();
        sort_entries(&mut v, SortBy::Size, true);
        assert_eq!(nomes(&v), ["pasta", "grande", "pequeno", "sem nada"]);
        sort_entries(&mut v, SortBy::MtimeOldest, false);
        assert_eq!(nomes(&v), ["pasta", "grande", "pequeno", "sem nada"]);
        sort_entries(&mut v, SortBy::MtimeNewest, false);
        assert_eq!(nomes(&v), ["pequeno", "grande", "pasta", "sem nada"]);
        sort_entries(&mut v, SortBy::Name, true);
        assert_eq!(nomes(&v), ["pasta", "grande", "pequeno", "sem nada"]);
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

    #[test]
    fn tem_parte_oculta_no_caminho() {
        let base = std::env::temp_dir().join(format!("colunas-teste-ocultos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("normal/escondida/dentro")).unwrap();
        std::fs::create_dir_all(base.join(".config/app")).unwrap();
        std::fs::write(base.join("normal/.hidden"), "escondida\r\noutra\n").unwrap();

        // Nada oculto no caminho.
        assert!(!path_has_hidden_part(&base.join("normal")));
        assert!(!path_has_hidden_part(&base.join("normal/arquivo.txt")));
        // Começa com ".": a pasta, algo dentro dela ou um arquivo.
        assert!(path_has_hidden_part(&base.join(".config")));
        assert!(path_has_hidden_part(&base.join(".config/app")));
        assert!(path_has_hidden_part(&base.join("normal/.bashrc")));
        // Cópia de segurança.
        assert!(path_has_hidden_part(&base.join("normal/notas.txt~")));
        // Listada no ".hidden" da pasta-mãe (com fim de linha do Windows).
        assert!(path_has_hidden_part(&base.join("normal/escondida")));
        assert!(path_has_hidden_part(&base.join("normal/escondida/dentro")));
        assert!(!path_has_hidden_part(&base.join("normal/escondid")));
        // A raiz não tem nome: não conta.
        assert!(!path_has_hidden_part(std::path::Path::new("/")));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tem_parte_oculta_so_pelos_nomes_em_remotos() {
        let f = |uri: &str| names_have_hidden_part(&gio::File::for_uri(uri));
        assert!(!f("sftp://servidor/home/ana/docs"));
        assert!(f("sftp://servidor/home/ana/.ssh"));
        assert!(f("sftp://servidor/home/ana/.ssh/config"));
        assert!(f("smb://servidor/pasta/rascunho~"));
        assert!(!f("sftp://servidor/"));
    }
}
