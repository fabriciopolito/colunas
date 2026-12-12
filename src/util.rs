//! Funções auxiliares: ordenação natural, formatação de datas e tamanhos,
//! abertura de arquivos no aplicativo padrão e diálogos de erro.

use std::cmp::Ordering;

use gtk::prelude::*;
use gtk::{gio, glib};

/// Atributos pedidos ao GIO ao listar uma pasta (leves, para ser rápido).
pub const LIST_ATTRS: &str = "standard::name,standard::display-name,standard::type,\
standard::icon,standard::is-hidden,standard::is-backup,standard::is-symlink,standard::size,\
standard::fast-content-type,standard::target-uri,time::modified,\
xattr::xdg.origin.url,xattr::xdg.tags,\
mountable::can-mount,mountable::can-unmount,mountable::can-eject";

/// Ícone de um item nas visualizações: o do tema e, se o item for um atalho
/// que funciona, com a seta de atalho no canto (`emblem-symbolic-link`,
/// como no Nemo). Mantém o ícone do destino (pasta, foto, PDF...): a seta
/// só diz que é um atalho. O atalho quebrado já tem ícone próprio.
pub fn item_icon(info: &gio::FileInfo) -> gio::Icon {
    let icon = info.icon().unwrap_or_else(|| gio::ThemedIcon::new("text-x-generic").upcast());
    // Sem o atributo (listas montadas de outro jeito), fica o ícone normal.
    let is_link = info.has_attribute("standard::is-symlink") && info.is_symlink();
    if is_link && info.file_type() != gio::FileType::SymbolicLink {
        let emblem = gio::Emblem::new(&gio::ThemedIcon::new("emblem-symbolic-link"));
        return gio::EmblemedIcon::new(&icon, Some(&emblem)).upcast();
    }
    icon
}

/// Atributos completos usados no painel de pré-visualização.
pub const PREVIEW_ATTRS: &str = "standard::*,time::modified,time::created,\
thumbnail::path,thumbnail::is-valid,xattr::xdg.origin.url,xattr::xdg.referrer.url,\
xattr::xdg.tags,unix::mode,unix::uid,unix::gid,owner::user,owner::user-real,owner::group";

/// Troca letras acentuadas pela letra sem acento, para que "Ácaro" fique
/// junto de "abacate" na ordenação (pensado para português).
fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        other => other,
    }
}

fn normalize(s: &str) -> Vec<char> {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(fold_char)
        .collect()
}

/// Texto em minúsculas e sem acentos, para comparar na busca.
pub fn fold_for_search(s: &str) -> String {
    normalize(s).into_iter().collect()
}

/// Chave de ordenação natural pré-calculada: comparar duas chaves como
/// texto dá o mesmo resultado que `natural_cmp`, mas muito mais rápido
/// (sem refazer minúsculas, acentos e números a cada comparação).
/// Números viram 20 dígitos com zeros à esquerda: "arquivo2" →
/// "arquivo00000000000000000002".
pub fn natural_key(s: &str) -> String {
    let chars = normalize(s);
    let mut out = String::with_capacity(chars.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let digits: String = chars[start..i].iter().collect();
            let trimmed = digits.trim_start_matches('0');
            if trimmed.len() < 20 {
                out.extend(std::iter::repeat('0').take(20 - trimmed.len()));
            }
            out.push_str(trimmed);
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Ordenação natural, sem diferenciar maiúsculas e acentos:
/// "arquivo2" vem antes de "arquivo10".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a_chars = normalize(a);
    let b_chars = normalize(b);
    let (mut i, mut j) = (0usize, 0usize);

    while i < a_chars.len() && j < b_chars.len() {
        let ca = a_chars[i];
        let cb = b_chars[j];

        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let start_i = i;
            while i < a_chars.len() && a_chars[i].is_ascii_digit() {
                i += 1;
            }
            let start_j = j;
            while j < b_chars.len() && b_chars[j].is_ascii_digit() {
                j += 1;
            }
            let num_a: String = a_chars[start_i..i].iter().collect();
            let num_b: String = b_chars[start_j..j].iter().collect();
            let ta = num_a.trim_start_matches('0');
            let tb = num_b.trim_start_matches('0');
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            if ca != cb {
                return ca.cmp(&cb);
            }
            i += 1;
            j += 1;
        }
    }

    (a_chars.len() - i)
        .cmp(&(b_chars.len() - j))
        .then_with(|| a.cmp(b))
}

/// Data e hora no idioma escolhido: "21/11/2026 às 14:05" ou
/// "Nov 21, 2026 at 2:05 PM".
pub fn format_date(dt: &glib::DateTime) -> String {
    let local = dt.to_local().unwrap_or_else(|_| dt.clone());
    crate::i18n::format_date_time(&local)
}

/// Fuso horário local e o "hoje"/"ontem", guardados para não reler a
/// configuração do sistema a cada linha da lista (era um gargalo).
struct DateCache {
    tz: glib::TimeZone,
    today: (i32, i32),
    yesterday: (i32, i32),
    checked_at: i64,
}

thread_local! {
    static DATE_CACHE: std::cell::RefCell<Option<DateCache>> = const { std::cell::RefCell::new(None) };
    static TYPE_NAMES: std::cell::RefCell<std::collections::HashMap<(crate::i18n::Lang, String), String>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn with_date_cache<R>(f: impl FnOnce(&DateCache) -> R) -> R {
    DATE_CACHE.with(|c| {
        let now_us = glib::monotonic_time();
        let mut cache = c.borrow_mut();
        // Revalida a cada minuto (o dia pode virar com o programa aberto).
        let stale = cache.as_ref().map(|d| now_us - d.checked_at > 60_000_000).unwrap_or(true);
        if stale {
            let tz = glib::TimeZone::local();
            let now = glib::DateTime::now(&tz).ok();
            let day = |d: Option<glib::DateTime>| d.map(|d| (d.year(), d.day_of_year())).unwrap_or((0, 0));
            let yesterday = now.as_ref().and_then(|n| n.add_days(-1).ok());
            *cache = Some(DateCache {
                today: day(now.clone()),
                yesterday: day(yesterday),
                tz,
                checked_at: now_us,
            });
        }
        f(cache.as_ref().unwrap())
    })
}

/// "Hoje às 14:05" ou "Ontem às 09:30"; `None` para outros dias.
pub fn format_date_relative(dt: &glib::DateTime) -> Option<String> {
    with_date_cache(|cache| {
        let local = dt.to_timezone(&cache.tz).unwrap_or_else(|_| dt.clone());
        let day = (local.year(), local.day_of_year());
        let time = crate::i18n::format_time(&local);
        if day == cache.today {
            Some(tr!("Hoje às {}", time))
        } else if day == cache.yesterday {
            Some(tr!("Ontem às {}", time))
        } else {
            None
        }
    })
}

/// Data curta para a visualização em Lista: "Hoje às 14:05",
/// "Ontem às 09:30" ou "21/11/2026" (no idioma escolhido).
pub fn format_date_short(dt: &glib::DateTime) -> String {
    format_date_relative(dt).unwrap_or_else(|| {
        let tz = with_date_cache(|cache| cache.tz.clone());
        let local = dt.to_timezone(&tz).unwrap_or_else(|_| dt.clone());
        crate::i18n::format_date_only(&local)
    })
}

/// Tamanho legível (ex.: "2,3 MB" ou "2.3 MB", conforme o idioma), com as
/// mesmas unidades do GLib.
pub fn format_size(size: u64) -> String {
    crate::i18n::format_size(size)
}

/// Descrição do tipo de arquivo ("Imagem PNG", "Documento PDF"...), no
/// idioma escolhido.
pub fn type_description(info: &gio::FileInfo) -> String {
    if info.file_type() == gio::FileType::Directory {
        return tr!("Pasta").to_string();
    }
    match content_type(info) {
        Some(ct) => content_type_description(&ct),
        None => tr!("Arquivo").to_string(),
    }
}

/// Descrição de um tipo MIME no idioma escolhido ("Imagem PNG" / "PNG image").
pub fn content_type_description(ct: &str) -> String {
    // Guardado por tipo: numa pasta grande o mesmo tipo se repete muito.
    let lang = crate::i18n::current();
    TYPE_NAMES.with(|names| {
        names
            .borrow_mut()
            .entry((lang, ct.to_string()))
            .or_insert_with(|| {
                crate::i18n::mime_description(ct)
                    .unwrap_or_else(|| gio::content_type_get_description(ct).to_string())
            })
            .clone()
    })
}

/// Tipo MIME do arquivo, usando o tipo exato se já foi lido ou o rápido
/// (baseado na extensão) caso contrário.
pub fn content_type(info: &gio::FileInfo) -> Option<String> {
    for attr in ["standard::content-type", "standard::fast-content-type"] {
        if info.has_attribute(attr) {
            if let Some(ct) = info.attribute_string(attr) {
                return Some(ct.to_string());
            }
        }
    }
    None
}

/// Nome amigável de uma pasta para o título da janela.
/// Nome e ícone dos lugares especiais do GVfs (a raiz de cada um), como
/// aparecem na barra de caminho e nos títulos.
pub fn special_place(uri: &str) -> Option<(&'static str, &'static str)> {
    match uri {
        "trash:///" => Some((tr!("Lixeira"), "user-trash")),
        "recent:///" => Some((tr!("Recentes"), "document-open-recent")),
        "computer:///" => Some((tr!("Computador"), "computer")),
        "network:///" => Some((tr!("Rede"), "network-workgroup")),
        "admin:///" => Some((tr!("Sistema de arquivos (administrador)"), "dialog-password")),
        _ => None,
    }
}

pub fn friendly_dir_name(file: &gio::File) -> String {
    if let Some((name, _)) = special_place(&file.uri()) {
        return name.to_string();
    }
    if let Some(path) = file.path() {
        if path == glib::home_dir() {
            return tr!("Pasta pessoal").to_string();
        }
        if path.as_os_str() == "/" {
            return tr!("Sistema de arquivos").to_string();
        }
    }
    file.basename()
        .map(|b| b.to_string_lossy().to_string())
        .unwrap_or_else(|| file.uri().to_string())
}

/// Mostra uma janela de erro simples.
pub fn show_error(parent: Option<&gtk::Window>, primary: &str, secondary: &str) {
    let parent = live_parent(parent);
    let dialog = gtk::MessageDialog::new(
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Error,
        gtk::ButtonsType::Close,
        primary,
    );
    dialog.set_secondary_text(Some(secondary));
    dialog.connect_response(|d, _| d.close());
    dialog.show();
}

/// A janela só serve de "mãe" de uma mensagem se ainda estiver aberta. Uma
/// operação que termina depois de a janela ser fechada (o Colunas
/// continuando em segundo plano) mostra a mensagem sozinha; presa a uma
/// janela já destruída, ela sumiria junto.
pub fn live_parent(parent: Option<&gtk::Window>) -> Option<&gtk::Window> {
    parent.filter(|p| p.is_visible())
}

/// Mostra um aviso informativo simples.
pub fn show_info(parent: Option<&gtk::Window>, primary: &str, secondary: &str) {
    let parent = live_parent(parent);
    let dialog = gtk::MessageDialog::new(
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Info,
        gtk::ButtonsType::Close,
        primary,
    );
    dialog.set_secondary_text(Some(secondary));
    dialog.connect_response(|d, _| d.close());
    dialog.show();
}

/// Abre um arquivo no aplicativo padrão do sistema (sem travar a interface).
pub fn open_with_default_app(file: &gio::File, widget: &impl IsA<gtk::Widget>) {
    let uri = file.uri().to_string();
    let display = widget.as_ref().display();
    let ctx = display.app_launch_context();
    if let Some(ctx) = &ctx {
        crate::i18n::prepare_launch_context(ctx);
    }
    let parent = widget
        .as_ref()
        .toplevel()
        .and_then(|w| w.downcast::<gtk::Window>().ok());
    let name = file
        .basename()
        .map(|b| b.to_string_lossy().to_string())
        .unwrap_or_default();

    // Entra na lista de "Recentes" do sistema (como faz o Nemo).
    if let Some(recent) = gtk::RecentManager::default() {
        recent.add_item(&uri);
    }
    let file = file.clone();
    glib::MainContext::default().spawn_local(async move {
        // Programa nativo com permissão de execução roda direto; o resto
        // segue para o aplicativo padrão, como sempre. Se não der para ler
        // o tipo, também vai para o aplicativo padrão.
        let activation = match file
            .query_info_future(
                "standard::content-type,access::can-execute",
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await
        {
            Ok(info) => {
                let path = if file.is_native() { file.path() } else { None };
                let content_type = info.content_type().unwrap_or_default();
                let can_execute = info.boolean("access::can-execute");
                match activation_for(path.as_deref(), &content_type, can_execute) {
                    Activation::Run => Some(Ok(path.unwrap_or_default())),
                    Activation::NoExecPermission => Some(Err(())),
                    Activation::DefaultApp => None,
                }
            }
            Err(_) => None,
        };
        match activation {
            Some(Ok(path)) => {
                let failure = match run_program(&path) {
                    Ok(child) => gio::spawn_blocking(move || watch_start(child)).await.unwrap_or(None),
                    Err(err) => Some(spawn_error_text(&err)),
                };
                if let Some(text) = failure {
                    show_error(parent.as_ref(), &tr!("Não foi possível executar “{}”", name), &text);
                }
            }
            Some(Err(())) => show_error(
                parent.as_ref(),
                &tr!("Não foi possível executar “{}”", name),
                &tr!("O arquivo não tem permissão de execução. Para executá-lo, marque “Permitir executar como programa” em Propriedades › Permissões."),
            ),
            None => {
                if let Err(err) = gio::AppInfo::launch_default_for_uri_future(&uri, ctx.as_ref()).await {
                    show_error(
                        parent.as_ref(),
                        &tr!("Não foi possível abrir “{}”", name),
                        err.message(),
                    );
                }
            }
        }
    });
}

/// Programas nativos (ELF e AppImage) que abrir executa direto quando têm
/// permissão de execução: o "+x" é a confirmação. Scripts,
/// textos, atalhos `.desktop` e bibliotecas (`x-sharedlib`) ficam de fora
/// de propósito e seguem para o aplicativo padrão.
const NATIVE_PROGRAM_TYPES: &[&str] = &[
    "application/x-executable",
    "application/x-pie-executable",
    "application/vnd.appimage",
    "application/x-iso9660-appimage",
];

/// Binários ELF: sem aplicativo padrão no sistema, então sem "+x" o melhor
/// é explicar o que falta. O AppImage sem "+x" continua indo para o
/// aplicativo padrão dele (Gear Lever etc.), com o aviso que ele mostrar.
const ELF_TYPES: &[&str] = &["application/x-executable", "application/x-pie-executable"];

#[derive(Debug, PartialEq)]
enum Activation {
    /// Executar o programa direto.
    Run,
    /// Binário sem permissão de execução: explicar como liberar.
    NoExecPermission,
    /// Abrir no aplicativo padrão (o comportamento de sempre).
    DefaultApp,
}

/// O que fazer ao abrir um arquivo. `path` só vem para arquivos locais (no
/// próprio disco); em servidores e locais virtuais nada é executado.
fn activation_for(path: Option<&std::path::Path>, content_type: &str, can_execute: bool) -> Activation {
    if !path.is_some_and(|p| p.is_absolute()) || !NATIVE_PROGRAM_TYPES.contains(&content_type) {
        Activation::DefaultApp
    } else if can_execute {
        Activation::Run
    } else if ELF_TYPES.contains(&content_type) {
        Activation::NoExecPermission
    } else {
        Activation::DefaultApp
    }
}

/// Inicia o programa solto do Colunas: caminho passado direto (sem shell,
/// então espaços, acentos e símbolos no nome não importam), pasta de
/// trabalho = a do arquivo, grupo de processos próprio (um Ctrl+C no
/// terminal que abriu o Colunas não derruba o programa).
fn run_program(path: &std::path::Path) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(path);
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    crate::i18n::prepare_command(&mut cmd);
    cmd.spawn()
}

/// Quanto tempo esperar para ver se o programa fechou logo com erro.
const START_WATCH: std::time::Duration = std::time::Duration::from_secs(3);

/// Acompanha o início do programa (roda fora da interface). Se ele fechar
/// com erro logo ao abrir (AppImage sem FUSE, faltando biblioteca...),
/// devolve o texto para o usuário. Depois disso, o programa segue sozinho:
/// uma thread recolhe o processo quando ele terminar (sem deixar zumbi) e
/// outra continua lendo a saída de erro (para ele nunca travar escrevendo).
fn watch_start(mut child: std::process::Child) -> Option<String> {
    use std::io::Read;
    use std::sync::{Arc, Mutex};
    const KEEP: usize = 4096;
    let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
    let reader = child.stderr.take().map(|mut stderr| {
        let tail = tail.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                // Guarda só o final: é onde fica a explicação do erro.
                t.extend_from_slice(&buf[..n]);
                let excess = t.len().saturating_sub(KEEP);
                t.drain(..excess);
            }
        })
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < START_WATCH => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            // Ainda rodando (ou sem como saber): está tudo bem.
            _ => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return None;
            }
        }
    };
    if status.success() {
        return None;
    }
    // Fechou com erro: espera um instante pelo resto da mensagem dele. Se
    // algum processo filho ficou com a saída aberta, não espera para sempre.
    if let Some(reader) = reader {
        let limit = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while !reader.is_finished() && std::time::Instant::now() < limit {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    let text = String::from_utf8_lossy(&tail.lock().unwrap_or_else(|e| e.into_inner())).trim().to_string();
    let reason = match status.code() {
        Some(code) => tr!("O programa fechou logo ao abrir (código {}).", code),
        None => tr!("O programa foi interrompido logo ao abrir.").to_string(),
    };
    if text.is_empty() {
        Some(reason)
    } else {
        // As últimas linhas costumam ser as que explicam o erro.
        let lines: Vec<&str> = text.lines().collect();
        let last = lines[lines.len().saturating_sub(8)..].join("\n");
        Some(format!("{reason}\n\n{last}"))
    }
}

/// Explica em palavras simples por que o programa não chegou a iniciar.
fn spawn_error_text(err: &std::io::Error) -> String {
    match err.raw_os_error() {
        Some(libc::ENOEXEC) => tr!("O arquivo não é um programa compatível com este computador.").to_string(),
        Some(libc::EACCES) | Some(libc::EPERM) => tr!(
            "O sistema não permitiu executar o programa. O disco ou a pasta onde ele está pode estar montado sem permissão de execução."
        )
        .to_string(),
        Some(libc::ENOENT) => tr!(
            "O arquivo não foi encontrado, ou falta algum componente de que o programa precisa para rodar."
        )
        .to_string(),
        _ => err.to_string(),
    }
}

/// Ativa uma ação da janela ("win.copy", etc.) a partir de qualquer widget
/// dentro dela. É assim que as visualizações pedem operações à janela.
pub fn activate_action(widget: &impl IsA<gtk::Widget>, name: &str, param: Option<&glib::Variant>) {
    let Some(window) = widget
        .as_ref()
        .toplevel()
        .and_then(|w| w.downcast::<gtk::ApplicationWindow>().ok())
    else {
        return;
    };
    if let Some(action) = window.lookup_action(name) {
        if action.is_enabled() {
            action.activate(param);
        }
    }
}

/// Janela que contém o widget (para usar como "pai" de diálogos).
/// Liga uma opção de liga/desliga da janela (ex.: "show-hidden"), só se
/// estiver desligada: ativar a ação alterna, e ela nunca deve desligar aqui.
pub fn turn_on_toggle_action(widget: &impl IsA<gtk::Widget>, name: &str) {
    let Some(window) = widget
        .as_ref()
        .toplevel()
        .and_then(|w| w.downcast::<gtk::ApplicationWindow>().ok())
    else {
        return;
    };
    if let Some(action) = window.lookup_action(name) {
        let on = action.state().and_then(|s| s.get::<bool>()).unwrap_or(true);
        if !on && action.is_enabled() {
            action.activate(None);
        }
    }
}

pub fn parent_window(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Window> {
    widget
        .as_ref()
        .toplevel()
        .and_then(|w| w.downcast::<gtk::Window>().ok())
}

/// Nome do arquivo (o nome real no disco, não o de exibição).
/// Renomeia sem nunca sobrescrever: se `to` já existir (mesmo que tenha
/// aparecido um instante antes), falha com "já existe" e nada muda. O
/// `std::fs::rename` comum troca o que estiver lá sem avisar.
///
/// Usa `renameat2(RENAME_NOREPLACE)`, que confere e renomeia de uma vez
/// só. Em sistemas de arquivos que não o aceitam, confere antes e renomeia
/// (com um instante de corrida, como antes).
pub fn rename_noreplace(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let f = CString::new(from.as_os_str().as_bytes())?;
    let t = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: os dois caminhos são CStrings válidas até o fim da chamada.
    let r = unsafe {
        libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE)
    };
    if r == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => {
            if std::fs::symlink_metadata(to).is_ok() {
                return Err(std::io::Error::from_raw_os_error(libc::EEXIST));
            }
            std::fs::rename(from, to)
        }
        _ => Err(err),
    }
}

/// Grava no disco tudo o que ainda está só na memória no sistema de
/// arquivos onde fica `path` (antes de apagar a origem de um "mover").
pub fn sync_filesystem(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let dir = std::fs::File::open(path)?;
    // SAFETY: o descritor é válido enquanto `dir` existir.
    if unsafe { libc::syncfs(dir.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Apaga uma árvore provisória que nós mesmos criamos, mesmo que ela tenha
/// pastas só de leitura (vindas da cópia ou de um arquivo comprimido).
pub fn remove_own_tree(path: &std::path::Path) {
    fn unlock(dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                // file_type() não segue atalhos.
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    unlock(&e.path());
                }
            }
        }
    }
    // Só desbloqueia se for mesmo uma pasta (não um atalho).
    if std::fs::symlink_metadata(path).map(|m| m.is_dir()).unwrap_or(false) {
        unlock(path);
    }
    // remove_dir_all não segue atalhos (nem troca de pasta por atalho no meio).
    let _ = std::fs::remove_dir_all(path);
}

pub fn file_name(file: &gio::File) -> String {
    file.basename()
        .map(|b| b.to_string_lossy().to_string())
        .unwrap_or_else(|| file.uri().to_string())
}

/// Por onde começar as colunas para revelar `target` (ex.: pasta aberta
/// pelo terminal ou reaberta da última sessão). A base é a mesma da barra
/// de caminho: a Pasta pessoal (`home`), a raiz de um disco/pendrive
/// (`mount_roots`) ou o Sistema de arquivos; vale a mais próxima de
/// `target`. Os nomes vão da base até `target`, um por coluna.
///
/// Endereços remotos ou especiais (sftp://, trash://, recent://...) dão
/// `None`: neles as colunas começam no próprio local, como antes.
///
/// Não consulta o disco: se um nome do caminho não aparecer na coluna
/// (oculto, sem permissão), quem usa isto é que se ajusta.
pub fn reveal_chain(
    target: &gio::File,
    home: &gio::File,
    mount_roots: &[gio::File],
) -> Option<(gio::File, Vec<String>)> {
    if !target.is_native() || target.path().is_none() {
        return None;
    }
    let mut names = Vec::new();
    let mut current = target.clone();
    while !current.equal(home) && !mount_roots.iter().any(|r| r.equal(&current)) {
        // Sem pai: chegou ao Sistema de arquivos ("/").
        let Some(parent) = current.parent() else { break };
        names.push(file_name(&current));
        current = parent;
    }
    names.reverse();
    Some((current, names))
}

/// Separa "foto.final.jpg" em ("foto.final", ".jpg"). Pastas e arquivos
/// começando com ponto sem outra extensão não têm extensão. Trata ".tar.gz",
/// ".tar.xz" etc. como uma extensão só.
pub fn split_extension(name: &str, is_dir: bool) -> (String, String) {
    if is_dir {
        return (name.to_string(), String::new());
    }
    for double in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"] {
        if name.len() > double.len() && name.to_lowercase().ends_with(double) {
            let cut = name.len() - double.len();
            return (name[..cut].to_string(), name[cut..].to_string());
        }
    }
    match name.rfind('.') {
        Some(0) | None => (name.to_string(), String::new()),
        Some(i) => (name[..i].to_string(), name[i..].to_string()),
    }
}

/// Primeiro nome livre na pasta. `first` é o primeiro candidato; os
/// seguintes são gerados por `numbered(n)` (n = 2, 3, ...).
pub fn unique_child(dir: &gio::File, first: &str, numbered: impl Fn(u32) -> String) -> gio::File {
    let candidate = dir.child(first);
    if !candidate.query_exists(gio::Cancellable::NONE) {
        return candidate;
    }
    let mut n = 2;
    loop {
        let candidate = dir.child(numbered(n));
        if !candidate.query_exists(gio::Cancellable::NONE) || n > 9999 {
            return candidate;
        }
        n += 1;
    }
}

/// Quantos caracteres selecionar ao renomear (o nome sem a extensão).
pub fn stem_char_count(name: &str, is_dir: bool) -> i32 {
    split_extension(name, is_dir).0.chars().count() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Só programa nativo, local e com "+x" roda direto. Scripts, textos,
    /// bibliotecas e arquivos fora do disco seguem para o aplicativo padrão.
    #[test]
    fn decide_quando_executar() {
        use std::path::Path;
        let local = Some(Path::new("/home/u/meu programa ç.bin"));
        let run = |ct: &str, x: bool| activation_for(local, ct, x);
        assert_eq!(run("application/x-executable", true), Activation::Run);
        assert_eq!(run("application/x-pie-executable", true), Activation::Run);
        assert_eq!(run("application/vnd.appimage", true), Activation::Run);
        assert_eq!(run("application/x-iso9660-appimage", true), Activation::Run);
        // Sem "+x": binário explica, AppImage vai para o aplicativo padrão.
        assert_eq!(run("application/x-executable", false), Activation::NoExecPermission);
        assert_eq!(run("application/x-pie-executable", false), Activation::NoExecPermission);
        assert_eq!(run("application/vnd.appimage", false), Activation::DefaultApp);
        assert_eq!(run("application/x-iso9660-appimage", false), Activation::DefaultApp);
        // Nada disso é executado, mesmo com "+x".
        for ct in [
            "application/x-shellscript",
            "text/x-python",
            "text/plain",
            "application/x-desktop",
            "application/x-sharedlib",
            "application/octet-stream",
            "application/pdf",
            "",
        ] {
            assert_eq!(run(ct, true), Activation::DefaultApp, "{ct}");
            assert_eq!(run(ct, false), Activation::DefaultApp, "{ct}");
        }
        // Fora do disco local (servidor, lixeira...) ou caminho relativo.
        assert_eq!(activation_for(None, "application/x-executable", true), Activation::DefaultApp);
        let rel = Some(Path::new("programa"));
        assert_eq!(activation_for(rel, "application/x-executable", true), Activation::DefaultApp);
    }

    fn pasta_exec(nome: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-exec-{nome}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Um binário de verdade, com espaço, acento e símbolos no nome (e na
    /// pasta): o GIO o reconhece como programa, ele roda na pasta dele e,
    /// terminando bem, não gera mensagem nenhuma.
    #[test]
    fn executa_binario_com_nome_dificil() {
        use std::os::unix::fs::PermissionsExt;
        let dir = pasta_exec("nome difícil ç 'aspas' $x");
        let bin = dir.join("meu programa é ç & (1) 'x'.bin");
        std::fs::copy("/usr/bin/pwd", &bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let info = gio::File::for_path(&bin)
            .query_info("standard::content-type,access::can-execute", gio::FileQueryInfoFlags::NONE, None::<&gio::Cancellable>)
            .unwrap();
        let ct = info.content_type().unwrap();
        assert_eq!(activation_for(Some(&bin), &ct, info.boolean("access::can-execute")), Activation::Run, "{ct}");

        // A pasta de trabalho é a do arquivo (o pwd confirma).
        let out = std::process::Command::new(&bin).current_dir(&dir).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), dir.to_string_lossy());
        let child = run_program(&bin).unwrap();
        assert_eq!(watch_start(child), None);

        // Sem "+x", não roda: o usuário recebe a explicação.
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        let info = gio::File::for_path(&bin)
            .query_info("standard::content-type,access::can-execute", gio::FileQueryInfoFlags::NONE, None::<&gio::Cancellable>)
            .unwrap();
        let ct = info.content_type().unwrap();
        assert_eq!(activation_for(Some(&bin), &ct, info.boolean("access::can-execute")), Activation::NoExecPermission);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Script com "+x" não é executado ao abrir: vai para o aplicativo padrão.
    #[test]
    fn script_executavel_nao_roda() {
        use std::os::unix::fs::PermissionsExt;
        let dir = pasta_exec("script");
        let sh = dir.join("rodar.sh");
        std::fs::write(&sh, "#!/bin/sh\ntouch criado\n").unwrap();
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let info = gio::File::for_path(&sh)
            .query_info("standard::content-type,access::can-execute", gio::FileQueryInfoFlags::NONE, None::<&gio::Cancellable>)
            .unwrap();
        assert!(info.boolean("access::can-execute"));
        let ct = info.content_type().unwrap();
        assert_eq!(activation_for(Some(&sh), &ct, true), Activation::DefaultApp, "{ct}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Programa que fecha logo com erro: a mensagem diz o código e mostra
    /// o que ele escreveu (as últimas linhas). Programa que segue rodando
    /// não gera mensagem.
    #[test]
    fn falha_ao_iniciar_vira_mensagem() {
        use std::os::unix::fs::PermissionsExt;
        let dir = pasta_exec("falha");
        let prog = dir.join("quebra");
        std::fs::write(&prog, "#!/bin/sh\necho 'dlopen(): error loading libfuse.so.2' >&2\nexit 127\n").unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        let msg = watch_start(run_program(&prog).unwrap()).unwrap();
        assert!(msg.contains("127"), "{msg}");
        assert!(msg.contains("libfuse.so.2"), "{msg}");

        let lento = dir.join("lento");
        std::fs::write(&lento, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&lento, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(watch_start(run_program(&lento).unwrap()), None);

        // Não é um programa (texto com "+x", sem "#!"): erro claro, sem travar.
        let falso = dir.join("falso.bin");
        std::fs::write(&falso, "isto não é um programa").unwrap();
        std::fs::set_permissions(&falso, std::fs::Permissions::from_mode(0o755)).unwrap();
        match run_program(&falso) {
            Err(err) => assert_eq!(err.raw_os_error(), Some(libc::ENOEXEC)),
            // Alguns sistemas passam para o /bin/sh; então ele fecha com erro.
            Ok(child) => assert!(watch_start(child).is_some()),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A seta de atalho só nos atalhos que funcionam; o ícone de baixo
    /// continua sendo o do destino.
    #[test]
    fn lugares_especiais_tem_nome() {
        let name = |uri: &str| friendly_dir_name(&gio::File::for_uri(uri));
        assert_eq!(name("computer:///"), "Computador");
        assert_eq!(name("network:///"), "Rede");
        assert_eq!(name("recent:///"), "Recentes");
        assert_eq!(name("trash:///"), "Lixeira");
        assert_eq!(name("admin:///"), "Sistema de arquivos (administrador)");
        // Dentro deles, o nome do próprio item.
        assert_eq!(name("admin:///etc"), "etc");
        assert_eq!(name("trash:///foto.jpg"), "foto.jpg");
        // Lugares comuns não mudam.
        assert!(special_place("file:///").is_none());
        assert!(special_place("smb://servidor/").is_none());
        assert!(special_place("computer:///Pen.drive").is_none());
    }

    #[test]
    fn seta_de_atalho_no_icone() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-icone-atalho-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pasta")).unwrap();
        std::fs::write(dir.join("nota.txt"), "oi").unwrap();
        std::os::unix::fs::symlink(dir.join("pasta"), dir.join("atalho-pasta")).unwrap();
        std::os::unix::fs::symlink(dir.join("nota.txt"), dir.join("atalho-nota")).unwrap();
        std::os::unix::fs::symlink(dir.join("nao-existe"), dir.join("quebrado")).unwrap();
        // Lido como a listagem lê: com LIST_ATTRS, seguindo atalhos.
        let info = |n: &str| {
            gio::File::for_path(dir.join(n))
                .query_info(LIST_ATTRS, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
                .unwrap()
        };
        let emblems = |icon: &gio::Icon| -> Option<(gio::Icon, Vec<String>)> {
            let e = icon.downcast_ref::<gio::EmblemedIcon>()?;
            let names = e
                .emblems()
                .iter()
                .filter_map(|em| em.icon().downcast::<gio::ThemedIcon>().ok())
                .flat_map(|t| t.names().iter().map(|n| n.to_string()).collect::<Vec<_>>())
                .collect();
            Some((e.icon(), names))
        };

        for (link, real) in [("atalho-pasta", "pasta"), ("atalho-nota", "nota.txt")] {
            let icon = item_icon(&info(link));
            let (base, names) = emblems(&icon).unwrap_or_else(|| panic!("{link}: sem a seta"));
            // (O GLib acrescenta sozinho a variante "-symbolic" como alternativa.)
            assert_eq!(names.first().map(String::as_str), Some("emblem-symbolic-link"), "{link}: {names:?}");
            // Por baixo, o mesmo ícone do item de verdade (pasta, texto).
            assert!(base.equal(Some(&info(real).icon().unwrap())), "{link}: ícone de baixo trocado");
        }
        for plain in ["pasta", "nota.txt", "quebrado"] {
            let icon = item_icon(&info(plain));
            assert!(emblems(&icon).is_none(), "{plain}: não devia ter seta");
            assert!(icon.equal(Some(&info(plain).icon().unwrap())), "{plain}: ícone mudou");
        }
        // Informação sem o atributo de atalho: ícone normal, sem reclamar.
        let partial = gio::File::for_path(dir.join("atalho-pasta"))
            .query_info("standard::icon,standard::type", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
            .unwrap();
        assert!(emblems(&item_icon(&partial)).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Base e nomes para revelar uma pasta nas colunas.
    #[test]
    fn cadeia_para_revelar() {
        let p = |s: &str| gio::File::for_path(s);
        let home = p("/home/u");
        let pen = p("/media/u/PEN");
        let disco_na_home = p("/home/u/mnt/disco");
        let mounts = [pen.clone(), disco_na_home.clone()];
        let cadeia = |alvo: &gio::File| {
            let (base, nomes) = reveal_chain(alvo, &home, &mounts).expect("local devia ter cadeia");
            (base.path().unwrap().to_string_lossy().to_string(), nomes)
        };
        let v = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // Dentro da Pasta pessoal: começa nela.
        assert_eq!(
            cadeia(&p("/home/u/Documentos/Projetos/site")),
            ("/home/u".into(), v(&["Documentos", "Projetos", "site"]))
        );
        // A própria Pasta pessoal: uma coluna só.
        assert_eq!(cadeia(&home), ("/home/u".into(), v(&[])));
        // Fora dela: começa no Sistema de arquivos.
        assert_eq!(cadeia(&p("/etc/nginx")), ("/".into(), v(&["etc", "nginx"])));
        assert_eq!(cadeia(&p("/")), ("/".into(), v(&[])));
        // Pendrive: começa na raiz dele.
        assert_eq!(cadeia(&p("/media/u/PEN/fotos/2024")), ("/media/u/PEN".into(), v(&["fotos", "2024"])));
        // Disco montado dentro da Pasta pessoal: vale a base mais próxima.
        assert_eq!(cadeia(&p("/home/u/mnt/disco/x")), ("/home/u/mnt/disco".into(), v(&["x"])));
        // Ocultos, espaços e acentos passam como estão.
        assert_eq!(
            cadeia(&p("/home/u/.config/Área de Trabalho")),
            ("/home/u".into(), v(&[".config", "Área de Trabalho"]))
        );
        // "..", "." e barra no fim já chegam resolvidos pelo GIO.
        assert_eq!(cadeia(&p("/home/u/Documentos/../Downloads/./")), ("/home/u".into(), v(&["Downloads"])));

        // Remotos e especiais: sem cadeia (ficam como antes).
        for uri in ["sftp://servidor/home/u/site", "trash:///", "recent:///"] {
            assert!(reveal_chain(&gio::File::for_uri(uri), &home, &mounts).is_none(), "{uri}");
        }
    }

    /// O que a revelação nas colunas supõe do `has_prefix` do GIO: a raiz é
    /// ancestral de tudo, uma pasta não é ancestral de si mesma (exceto a
    /// raiz! por isso o código testa a igualdade antes) e um nome que só
    /// começa igual ("u2" e "u") não conta.
    #[test]
    fn prefixo_de_pasta_no_gio() {
        let p = |s: &str| gio::File::for_path(s);
        assert!(p("/etc/nginx").has_prefix(&p("/")));
        assert!(p("/home/u/Documentos").has_prefix(&p("/home/u")));
        assert!(p("/").has_prefix(&p("/")), "exceção da raiz");
        assert!(!p("/home/u").has_prefix(&p("/home/u")));
        assert!(!p("/home/u2").has_prefix(&p("/home/u")));
        assert!(!p("/home").has_prefix(&p("/home/u")));
    }

    #[test]
    fn chave_natural_igual_a_comparacao() {
        let mut nomes = vec!["arquivo10", "Arquivo2", "arquivo1", "Ácaro", "abacate", "zebra", "a0010", "a9"];
        let mut por_chave = nomes.clone();
        nomes.sort_by(|a, b| natural_cmp(a, b));
        por_chave.sort_by_key(|n| natural_key(n));
        assert_eq!(nomes, por_chave);
    }

    #[test]
    fn extensoes() {
        assert_eq!(split_extension("foto.jpg", false), ("foto".into(), ".jpg".into()));
        assert_eq!(split_extension("pacote.tar.gz", false), ("pacote".into(), ".tar.gz".into()));
        assert_eq!(split_extension(".bashrc", false), (".bashrc".into(), "".into()));
        assert_eq!(split_extension("pasta.v2", true), ("pasta.v2".into(), "".into()));
    }

    #[test]
    fn ordem_natural() {
        let mut v = vec!["arquivo10", "Arquivo2", "arquivo1", "Ácaro", "abacate", "zebra"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            vec!["abacate", "Ácaro", "arquivo1", "Arquivo2", "arquivo10", "zebra"]
        );
    }
}
